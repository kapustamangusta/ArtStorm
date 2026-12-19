use anyhow::{Context as _, Result};
use editor_core::{Document, Selection};
use gpui::{Context, Div, Window, div, prelude::*, px};

use super::{Choice, Configuration, NodeConfiguration};
use crate::{
    ArtStorm, Picker, PickerMode, PickerResult, debugger,
    editor::{Command, InputSurface},
    ui::{Palette, button},
};

const LABELS: [&str; 5] = [
    "Имя",
    "Входной файл",
    "Рабочая папка",
    "Аргументы",
    "Общие (env)",
];

pub(crate) struct NodeForm {
    original: Option<Configuration>,
    fields: [Document; LABELS.len()],
    active: usize,
    pub error: Option<String>,
    pub saving: bool,
}

impl NodeForm {
    fn new(original: Option<NodeConfiguration>, entry: &str) -> Self {
        let values = if let Some(config) = &original {
            [
                config.name.clone(),
                config.entry.clone(),
                config.cwd.clone(),
                serde_json::to_string(&config.args).unwrap(),
                serde_json::to_string(&config.env).unwrap(),
            ]
        } else {
            [
                entry.into(),
                entry.into(),
                ".".into(),
                "[]".into(),
                "{}".into(),
            ]
        };
        Self {
            original: original.map(Configuration::Node),
            fields: values.map(|text| {
                let mut field = Document::new(&text);
                field.select(Selection {
                    anchor: 0,
                    head: field.len(),
                });
                field
            }),
            active: 0,
            error: None,
            saving: false,
        }
    }

    fn choice(&self) -> Result<Choice> {
        let [name, entry, cwd, args, env] =
            self.fields.each_ref().map(|field| field.snapshot().text());
        let config = NodeConfiguration {
            name: name.trim().into(),
            entry: entry.trim().replace('\\', "/"),
            cwd: if cwd.trim().is_empty() {
                ".".into()
            } else {
                cwd.trim().replace('\\', "/")
            },
            args: if args.trim().is_empty() {
                Vec::new()
            } else {
                serde_json::from_str(&args).context("Аргументы должны быть массивом строк JSON")?
            },
            env: if env.trim().is_empty() {
                Default::default()
            } else {
                serde_json::from_str(&env)
                    .context("Окружение должно быть объектом JSON со строковыми значениями")?
            },
        };
        config.validate()?;
        Ok(Choice::Node {
            original: self.original.clone(),
            config,
        })
    }
}

impl Picker {
    pub(crate) fn accepts_input(&self) -> bool {
        self.rename.is_none()
            && self.node_form.as_ref().is_none_or(|form| !form.saving)
            && self.local_form.as_ref().is_none_or(|f| !f.saving)
    }

    pub(crate) fn selected_node(&self) -> Option<&NodeConfiguration> {
        match self.results.get(self.selected)? {
            PickerResult::RunConfiguration(Configuration::Node(config)) => Some(config),
            _ => None,
        }
    }

    pub(crate) fn input(&self) -> &Document {
        match &self.node_form {
            Some(form) => &form.fields[form.active],
            None => &self.query,
        }
    }

    pub(crate) fn input_mut(&mut self) -> &mut Document {
        match &mut self.node_form {
            Some(form) => &mut form.fields[form.active],
            None => &mut self.query,
        }
    }
}

impl ArtStorm {
    pub(crate) fn open_node_form(
        &mut self,
        edit: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = &self.root else { return };
        let original = if edit {
            let Some(config) = self.picker.as_ref().and_then(Picker::selected_node) else {
                return;
            };
            Some(config.clone())
        } else {
            None
        };
        let entry = self
            .tab()
            .filter(|tab| debugger::supported(&tab.file.path))
            .and_then(|tab| tab.file.path.strip_prefix(root).ok())
            .and_then(|path| path.to_str())
            .unwrap_or_default()
            .replace('\\', "/");
        let form = NodeForm::new(original, &entry);
        self.show_picker(PickerMode::NodeConfiguration, window, cx);
        self.picker.as_mut().unwrap().node_form = Some(Box::new(form));
    }

    pub(crate) fn cycle_node_field(
        &mut self,
        delta: isize,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(form) = self.picker.as_ref().and_then(|p| p.node_form.as_ref()) {
            let next = (form.active as isize + delta).rem_euclid(LABELS.len() as isize);
            self.focus_node_field(next as usize, window, cx);
        }
    }

    fn focus_node_field(&mut self, index: usize, window: &Window, cx: &mut Context<Self>) {
        self.finish_input_composition(window, cx);
        if let Some(form) = self.picker.as_mut().and_then(|p| p.node_form.as_mut()) {
            form.active = index;
            self.picker_layout = None;
            self.dragging = false;
            cx.notify();
        }
    }

    pub(crate) fn save_node_configuration(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.finish_input_composition(window, cx);
        let Some(form) = self.picker.as_mut().and_then(|p| p.node_form.as_mut()) else {
            return;
        };
        if form.saving {
            return;
        }
        match form.choice() {
            Ok(choice) => self.update_run_configurations(Some(choice), window, cx),
            Err(error) => {
                form.error = Some(error.to_string());
                cx.notify();
            }
        }
    }

    pub(crate) fn node_form_actions(
        &self,
        editable: bool,
        saved: bool,
        theme: Palette,
        cx: &Context<Self>,
    ) -> Div {
        div()
            .flex()
            .gap_1()
            .when(saved, |row| {
                row.child(
                    button("local-env", "Локально", "", theme)
                        .aria_label("Локальные переменные окружения")
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.command(Command::LocalEnvironment, window, cx)
                        })),
                )
            })
            .when(editable, |row| {
                row.child(
                    button("edit-node", "Изменить", "F4", theme).on_click(cx.listener(
                        |view, _, window, cx| {
                            view.command(Command::EditNodeConfiguration, window, cx)
                        },
                    )),
                )
            })
            .child(
                button("new-node", "+ Node.js", "", theme)
                    .text_color(theme.accent)
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.command(Command::NewNodeConfiguration, window, cx)
                    })),
            )
    }

    pub(crate) fn node_form_fields(
        &self,
        form: &NodeForm,
        theme: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let fields = LABELS.into_iter().enumerate().map(|(index, label)| {
            let active = index == form.active;
            let input = div()
                .flex_1()
                .min_w_0()
                .h(px(34.))
                .rounded_md()
                .bg(theme.editor)
                .border_1()
                .border_color(if active { theme.accent } else { theme.border });
            div()
                .flex()
                .gap_2()
                .items_center()
                .child(div().w(px(120.)).flex_none().child(label))
                .child(if active {
                    input.child(self.canvas(InputSurface::Picker, cx))
                } else {
                    input.child(
                        div()
                            .px_2()
                            .line_height(px(32.))
                            .truncate()
                            .child(form.fields[index].snapshot().text()),
                    )
                })
                .id(("node-field", index))
                .when(!active, |row| {
                    row.cursor_text()
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.focus_node_field(index, window, cx)
                        }))
                })
        });
        div()
            .flex()
            .flex_col()
            .gap_2()
            .px_3()
            .py_2()
            .child(
                div()
                    .text_color(theme.muted)
                    .child("Пути от корня проекта через / · Точка означает корень"),
            )
            .children(fields)
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(theme.muted)
                    .child(r#"Пример JSON   ["--port", "3000"]   и   {"NODE_ENV":"development"}"#),
            )
            .child(div().text_size(px(12.)).text_color(theme.muted).child(
                "Общие значения видны в run.json. Секреты добавьте через «Локально» после сохранения.",
            ))
            .when_some(form.error.as_ref(), |panel, error| {
                panel.child(div().text_color(theme.error).child(error.clone()))
            })
            .child(
                div()
                    .flex()
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .text_color(theme.muted)
                            .child("Tab / Shift+Tab · Сменить поле"),
                    )
                    .child(
                        button(
                            "save-node",
                            if form.saving {
                                "Сохранение…"
                            } else {
                                "Сохранить и выбрать"
                            },
                            "Enter",
                            theme,
                        )
                        .bg(theme.selection)
                        .text_color(theme.accent)
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.save_node_configuration(window, cx)
                        })),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn form_converts_paths_and_preserves_json_arguments_and_environment() {
        let mut form = NodeForm::new(None, "src/server.ts");
        form.fields[2] = Document::new(r"packages\web app");
        form.fields[3] = Document::new(r#"["a b","","\""]"#);
        form.fields[4] = Document::new(r#"{"LABEL":"Привет = мир"}"#);
        let Choice::Node {
            config,
            original: None,
        } = form.choice().unwrap()
        else {
            panic!()
        };
        assert_eq!(config.entry, "src/server.ts");
        assert_eq!(config.cwd, "packages/web app");
        assert_eq!(config.args, ["a b", "", "\""]);
        assert_eq!(config.env["LABEL"], "Привет = мир");
        let edited = NodeForm::new(Some(config.clone()), "");
        let Choice::Node {
            config: saved,
            original,
        } = edited.choice().unwrap()
        else {
            panic!()
        };
        assert_eq!(config, saved);
        assert_eq!(original, Some(Configuration::Node(config)));
    }

    #[test]
    fn form_allows_blank_optional_fields_and_rejects_non_string_values() {
        let mut form = NodeForm::new(None, "app.js");
        for field in &mut form.fields[2..] {
            *field = Document::new("");
        }
        let Choice::Node { config, .. } = form.choice().unwrap() else {
            panic!()
        };
        assert_eq!(config.cwd, ".");
        assert!(config.env.is_empty() && config.args.is_empty());
        form.fields[3] = Document::new("[12]");
        assert!(form.choice().is_err());
        form.fields[3] = Document::new("[]");
        form.fields[4] = Document::new(r#"{"PORT":3000}"#);
        assert!(form.choice().is_err());
    }
}
