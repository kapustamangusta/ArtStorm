use std::sync::Arc;

use editor_core::{Document, Selection};
use gpui::{Context, Div, Window, div, prelude::*, px};

use super::environment::{LocalKey, parse_changes};
use crate::{
    ArtStorm, PickerMode, PickerResult,
    ui::{Palette, button},
};

pub(crate) struct LocalForm {
    name: String,
    key: LocalKey,
    names: Option<Vec<String>>,
    pub error: Option<String>,
    pub saving: bool,
    pub reveal: bool,
}

impl LocalForm {
    // The canvas and selections use UTF-8 byte offsets. Substitute a glyph
    // of the same encoded length for each character of a value, including
    // unfinished strings while typing. Keys and delimiters remain editable.
    pub fn masked_input(text: &str) -> String {
        let mut key = false;
        let mut quoted = false;
        let mut escape = false;
        text.chars()
            .map(|ch| {
                if quoted && escape {
                    escape = false;
                } else if ch == '"' {
                    quoted = !quoted;
                    return ch;
                } else if quoted && ch == '\\' {
                    escape = true;
                } else if !quoted && matches!(ch, '{' | ',' | ':') {
                    key = ch != ':';
                    return ch;
                } else if !quoted && (ch == '}' || ch.is_whitespace()) {
                    return ch;
                }
                if key && quoted {
                    ch
                } else {
                    match ch.len_utf8() {
                        1 => '*',
                        2 => '·',
                        3 => '•',
                        _ => '🔒',
                    }
                }
            })
            .collect()
    }

    pub fn heading(&self, theme: Palette) -> Div {
        let summary = match &self.names {
            None if self.error.is_some() => "Список локальных переменных недоступен".to_owned(),
            None => "Чтение локальных переменных…".to_owned(),
            Some(names) if names.is_empty() => "Локальных переменных пока нет".to_owned(),
            Some(names) => format!("Сохранены только на этом компьютере · {}", names.join(", ")),
        };
        div()
            .flex()
            .flex_col()
            .gap_1()
            .px_3()
            .py_2()
            .child(
                div()
                    .truncate()
                    .text_color(theme.accent)
                    .child(self.name.clone()),
            )
            .child(
                div()
                    .id("local-env-names")
                    .max_h(px(64.))
                    .overflow_y_scroll()
                    .text_color(theme.muted)
                    .child(summary),
            )
            .child("Введите только изменения. При запуске локальные значения заменят общие.")
    }

    pub fn controls(&self, theme: Palette, cx: &Context<ArtStorm>) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_2()
            .px_3()
            .pt_2()
            .child(
                div()
                    .text_color(theme.muted)
                    .text_size(px(12.))
                    .child(r#"Задать  {"PORT":"3001"}     Удалить  {"PORT":null}"#),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(theme.muted)
                    .child("Если секрет уже записан в run.json, удалите его оттуда отдельно."),
            )
            .when_some(self.error.as_ref(), |row, error| {
                row.child(div().text_color(theme.error).child(error.clone()))
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        button(
                            "reveal-local-env",
                            if self.reveal {
                                "Скрыть ввод"
                            } else {
                                "Показать ввод"
                            },
                            "",
                            theme,
                        )
                        .on_click(cx.listener(|view, _, _, cx| {
                            if let Some(form) = view
                                .picker
                                .as_mut()
                                .and_then(|picker| picker.local_form.as_mut())
                            {
                                form.reveal = !form.reveal;
                                cx.notify();
                            }
                        })),
                    )
                    .child(
                        button(
                            "apply-local-env",
                            if self.saving {
                                "Сохранение…"
                            } else {
                                "Сохранить локально"
                            },
                            "Enter",
                            theme,
                        )
                        .bg(theme.selection)
                        .text_color(theme.accent)
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.save_local_environment(window, cx)
                        })),
                    ),
            )
    }
}

impl ArtStorm {
    pub(crate) fn open_local_environment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = &self.root else { return };
        let config = match &self.picker {
            Some(picker) if picker.mode == PickerMode::RunConfigurations => {
                match picker.results.get(picker.selected) {
                    Some(PickerResult::RunConfiguration(config)) => Some(config),
                    _ => None,
                }
            }
            _ => self.run_configurations.current(),
        };
        let Some(config) = config else {
            self.report("Сначала сохраните конфигурацию запуска", cx);
            return;
        };
        let key = LocalKey::for_config(root, config);
        let name = config.name().to_owned();
        self.show_picker(PickerMode::LocalEnvironment, window, cx);
        let picker = self.picker.as_mut().unwrap();
        picker.query = Document::new("{}");
        picker.query.select(Selection { anchor: 0, head: 2 });
        picker.local_form = Some(LocalForm {
            name,
            key: key.clone(),
            names: None,
            error: None,
            saving: false,
            reveal: false,
        });
        let token = Arc::downgrade(&picker.search_token);
        let work = cx.background_executor().spawn(async move { key.names() });
        picker.task = Some(cx.spawn_in(window, async move |view, cx| {
            let result = work.await;
            let _ = view.update_in(cx, |view, _, cx| {
                if token.strong_count() > 0
                    && let Some(form) = view.picker.as_mut().and_then(|p| p.local_form.as_mut())
                {
                    match result {
                        Ok(names) => form.names = Some(names),
                        Err(error) => {
                            form.names = None;
                            form.error = Some(format!("Не удалось прочитать окружение. {error:#}"));
                        }
                    }
                    cx.notify();
                }
            });
        }));
    }

    pub(crate) fn save_local_environment(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.finish_input_composition(window, cx);
        let Some(picker) = &mut self.picker else {
            return;
        };
        let Some(form) = &mut picker.local_form else {
            return;
        };
        if form.saving {
            return;
        }
        let changes = match parse_changes(&picker.query.snapshot().text()) {
            Ok(changes) => changes,
            Err(error) => {
                form.error = Some(error.to_string());
                cx.notify();
                return;
            }
        };
        let key = form.key.clone();
        form.saving = true;
        form.error = None;
        let token = Arc::downgrade(&picker.search_token);
        let work = cx
            .background_executor()
            .spawn(async move { key.save(changes) });
        picker.task = Some(cx.spawn_in(window, async move |view, cx| {
            let result = work.await;
            let _ = view.update_in(cx, |view, window, cx| {
                if token.strong_count() == 0 { return; }
                match result {
                    Ok(()) => {
                        view.close_picker(window, cx);
                        view.report("Локальные переменные сохранены. Изменения вступят в силу при следующем запуске", cx);
                    }
                    Err(error) => {
                        if let Some(form) = view.picker.as_mut().and_then(|p| p.local_form.as_mut()) {
                            form.saving = false;
                            form.error = Some(format!("Не удалось сохранить окружение. {error:#}"));
                        }
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::LocalForm;

    #[test]
    fn masking_preserves_keys_and_caret_offsets_while_typing() {
        let text = r#"{"TOKEN":"test-\"value,🔥秘я","PORT":"3001"}"#;
        let masked = LocalForm::masked_input(text);
        assert!(masked.starts_with(r#"{"TOKEN":"#));
        assert!(masked.ends_with(r#","PORT":"****"}"#));
        assert!(!masked.contains("test"));
        assert!(!masked.contains("value"));
        assert!(!masked.contains(['🔥', '秘', 'я']));
        assert_eq!(text.len(), masked.len());
        assert!(
            text.char_indices()
                .map(|(i, _)| i)
                .eq(masked.char_indices().map(|(i, _)| i))
        );
        assert_eq!(LocalForm::masked_input(r#"{"KEY":"abc"#), r#"{"KEY":"***"#);
        assert_eq!(LocalForm::masked_input(r#""abc""#), r#""***""#);
    }
}
