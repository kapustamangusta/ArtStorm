use std::path::Path;

use editor_language::HighlightKind;
use gpui::{
    Context, Div, FontWeight, Hsla, Render, Stateful, Window, div, prelude::*, px, rgb,
    uniform_list,
};

use crate::{ArtStorm, editor, project::basename};

#[derive(Clone, Copy)]
pub(crate) struct Palette {
    pub text: Hsla,
    pub muted: Hsla,
    pub accent: Hsla,
    pub error: Hsla,
    pub warning: Hsla,
    pub current_line: Hsla,
    pub selection: Hsla,
    editor: Hsla,
    toolbar: Hsla,
    sidebar: Hsla,
    panel: Hsla,
    border: Hsla,
    hover: Hsla,
    dark: bool,
}

impl Palette {
    pub fn new(dark: bool) -> Self {
        let choose = |night, day| rgb(if dark { night } else { day }).into();
        Self {
            text: choose(0xdce5e5, 0x223532),
            muted: choose(0x91a2a4, 0x536863),
            accent: choose(0x75e0ba, 0x08674f),
            error: choose(0xff8f87, 0xaa2d2b),
            warning: choose(0xf5bc78, 0x87561f),
            current_line: choose(0x1a252a, 0xe8f0eb),
            selection: choose(0x32574f, 0xc9e1d6),
            editor: choose(0x151e22, 0xfafbf7),
            toolbar: choose(0x1d282d, 0xe9efea),
            sidebar: choose(0x1a2429, 0xf0f3ee),
            panel: choose(0x222f34, 0xffffff),
            border: choose(0x354549, 0xcbd9d1),
            hover: choose(0x2b3b40, 0xe0eae3),
            dark,
        }
    }

    pub fn syntax(self, kind: HighlightKind) -> Hsla {
        let (night, day) = match kind {
            HighlightKind::Comment => (0x829ba1, 0x586e70),
            HighlightKind::Keyword => (0xc6aff8, 0x6740a4),
            HighlightKind::String => (0xacd991, 0x376c29),
            HighlightKind::Number => (0xf3b987, 0x995209),
            HighlightKind::Type => (0x7fddd2, 0x006b69),
            HighlightKind::Function => (0x9acbfa, 0x1c5993),
            HighlightKind::Constant => (0xf0b5cd, 0x8e3561),
            HighlightKind::Punctuation => (0xa7bbbe, 0x4d6264),
        };
        rgb(if self.dark { night } else { day }).into()
    }
}

impl Render for ArtStorm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Palette::new(self.dark);
        let root = div()
            .key_context("ArtStorm")
            .track_focus(&self.focus)
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .overflow_hidden()
            .bg(theme.editor)
            .text_color(theme.text)
            .text_size(px(13.))
            .font_family(if cfg!(windows) {
                "Segoe UI"
            } else {
                "DejaVu Sans"
            });
        editor::listen(root, cx)
            .child(self.toolbar(theme, cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .overflow_hidden()
                    .child(self.sidebar(theme, cx))
                    .child(self.main_panel(theme, cx)),
            )
            .child(self.status(theme, cx))
            .when_some(self.picker.as_ref(), |root, _| {
                root.child(self.quick_panel(theme, cx))
            })
    }
}

impl ArtStorm {
    fn toolbar(&self, theme: Palette, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .px_3()
            .h(px(48.))
            .flex_none()
            .bg(theme.toolbar)
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .min_w_0()
                    .overflow_hidden()
                    .child(
                        div()
                            .text_color(theme.accent)
                            .text_size(px(17.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("ArtStorm"),
                    )
                    .child(div().w(px(1.)).h(px(20.)).bg(theme.border))
                    .child(
                        button("open-folder", "Папка", "Ctrl+Shift+O", theme).on_click(
                            cx.listener(|view, _, window, cx| view.choose_path(true, window, cx)),
                        ),
                    )
                    .child(button("open-file", "Файл", "Ctrl+O", theme).on_click(
                        cx.listener(|view, _, window, cx| view.choose_path(false, window, cx)),
                    ))
                    .child(
                        button("quick-open", "Найти файл", "Ctrl+P", theme).on_click(
                            cx.listener(|view, _, window, cx| view.open_picker(window, cx)),
                        ),
                    )
                    .child(
                        button("save", "Сохранить", "Ctrl+S", theme).on_click(
                            cx.listener(|view, _, window, cx| view.save_active(window, cx)),
                        ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .flex_none()
                    .child(
                        button("smaller", "A−", "", theme)
                            .on_click(cx.listener(|view, _, _, cx| view.zoom(-1.0, cx))),
                    )
                    .child(
                        button("larger", "A+", "", theme)
                            .on_click(cx.listener(|view, _, _, cx| view.zoom(1.0, cx))),
                    )
                    .child(
                        button(
                            "theme",
                            if self.dark {
                                "Светлая тема"
                            } else {
                                "Тёмная тема"
                            },
                            "",
                            theme,
                        )
                        .on_click(cx.listener(|view, _, _, cx| view.toggle_theme(cx))),
                    ),
            )
    }

    fn sidebar(&self, theme: Palette, cx: &mut Context<Self>) -> Div {
        let entity = cx.entity();
        let rows = uniform_list("project-tree", self.tree_rows.len(), move |range, _, cx| {
            let view = entity.read(cx);
            range
                .filter_map(|index| {
                    let row = view.tree_rows.get(index)?.clone();
                    let expanded = view.expanded.contains(&row.path);
                    let active = view
                        .tab()
                        .zip(view.root.as_ref())
                        .is_some_and(|(tab, root)| {
                            tab.file.path.strip_prefix(root).ok() == Some(&row.path)
                        });
                    let icon = if row.directory {
                        if expanded { "▾" } else { "▸" }
                    } else {
                        "·"
                    };
                    let name = basename(&row.path);
                    let entity = entity.clone();
                    Some(
                        div()
                            .id(("tree-row", index))
                            .flex()
                            .items_center()
                            .gap_2()
                            .w_full()
                            .h(px(26.))
                            .pl(px(12.0 + row.depth.min(10) as f32 * 13.))
                            .pr_2()
                            .cursor_pointer()
                            .text_color(if active { theme.accent } else { theme.text })
                            .when(active, |element| element.bg(theme.selection))
                            .hover(move |style| style.bg(theme.hover))
                            .child(
                                div()
                                    .w(px(10.))
                                    .flex_none()
                                    .text_color(theme.muted)
                                    .child(icon),
                            )
                            .child(div().truncate().child(name))
                            .on_click(move |_, window, cx| {
                                entity.update(cx, |view, cx| {
                                    view.tree_click(row.clone(), window, cx)
                                });
                            }),
                    )
                })
                .collect()
        })
        .flex_1()
        .min_h_0()
        .w_full();
        let title = self
            .root
            .as_deref()
            .map_or_else(|| "Рабочая папка".to_owned(), basename);
        div()
            .flex()
            .flex_col()
            .w(px(226.))
            .flex_none()
            .h_full()
            .bg(theme.sidebar)
            .border_r_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_1()
                    .px_3()
                    .h(px(39.))
                    .flex_none()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .when(self.root.is_some(), |element| {
                        element.child(button("refresh", "↻", "", theme).on_click(
                            cx.listener(|view, _, window, cx| view.refresh_index(window, cx)),
                        ))
                    }),
            )
            .when(self.tree_rows.is_empty(), |element| {
                let text = if self.root.is_none() {
                    "Папка не открыта"
                } else if self.index.is_none() {
                    "Индексация…"
                } else {
                    "Нет файлов"
                };
                element.child(div().p_3().text_color(theme.muted).child(text))
            })
            .child(rows)
    }

    fn main_panel(&self, theme: Palette, cx: &mut Context<Self>) -> Div {
        let tabs = self.tabs.iter().enumerate().map(|(index, tab)| {
            let title = basename(&tab.file.path);
            let active = self.active == Some(index);
            div()
                .id(("tab", index))
                .flex()
                .items_center()
                .gap_2()
                .h_full()
                .px_3()
                .flex_none()
                .border_r_1()
                .border_b_2()
                .border_color(if active { theme.accent } else { theme.border })
                .text_color(if active { theme.text } else { theme.muted })
                .bg(if active { theme.editor } else { theme.toolbar })
                .cursor_pointer()
                .hover(move |style| style.bg(theme.hover))
                .on_click(
                    cx.listener(move |view, _, window, cx| view.select_tab(index, window, cx)),
                )
                .child(div().max_w(px(182.)).truncate().child(title))
                .when(tab.file.dirty(), |element| {
                    element.child(div().text_color(theme.accent).child("●"))
                })
                .child(
                    div()
                        .id(("close-tab", index))
                        .rounded_sm()
                        .px_1()
                        .text_color(theme.muted)
                        .hover(move |style| style.bg(theme.panel).text_color(theme.text))
                        .child("×")
                        .on_click(cx.listener(move |view, _, window, cx| {
                            cx.stop_propagation();
                            view.close_tab(index, window, cx);
                        })),
                )
        });
        let strip = div()
            .id("tabs")
            .flex()
            .items_center()
            .h(px(39.))
            .w_full()
            .flex_none()
            .overflow_x_scroll()
            .bg(theme.toolbar)
            .border_b_1()
            .border_color(theme.border)
            .children(tabs);
        let mut main = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .child(strip);
        if self.tab().is_some() {
            main = main.child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(self.canvas(false, cx))
                    .when(self.suggestions.is_some(), |editor| {
                        editor.child(self.completion_panel(theme, cx))
                    }),
            );
        } else {
            main = main.child(
                div().flex().flex_1().items_center().justify_center().child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .items_start()
                        .px_4()
                        .child(
                            div()
                                .text_size(px(26.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(if self.root.is_some() {
                                    "Выберите файл"
                                } else {
                                    "Откройте проект"
                                }),
                        )
                        .child(
                            button("welcome-folder", "Открыть папку", "Ctrl+Shift+O", theme)
                                .on_click(cx.listener(|view, _, window, cx| {
                                    view.choose_path(true, window, cx)
                                })),
                        )
                        .child(
                            button("welcome-file", "Открыть файл", "Ctrl+O", theme).on_click(
                                cx.listener(|view, _, window, cx| {
                                    view.choose_path(false, window, cx)
                                }),
                            ),
                        ),
                ),
            );
        }
        if self.show_diagnostics {
            main = main.child(self.diagnostics_panel(theme, cx));
        }
        main
    }

    fn status(&self, theme: Palette, cx: &mut Context<Self>) -> Div {
        let location = self.tab().map(|tab| {
            let doc = &tab.file.document;
            let caret = doc.selection().head;
            let line = doc.line_at(caret);
            let column = doc.utf16_at(caret) - doc.utf16_at(doc.line_start(line));
            format!("Стр. {}, стлб. {}   ·   UTF-8", line + 1, column + 1)
        });
        let problems = self.tab().map_or(0, |tab| tab.diagnostics.len());
        let text = if self.message.is_empty() {
            &self.language_status
        } else {
            &self.message
        };
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .px_3()
            .flex_none()
            .h(px(29.))
            .bg(theme.toolbar)
            .border_t_1()
            .border_color(theme.border)
            .text_color(theme.muted)
            .text_size(px(12.))
            .child(div().truncate().min_w_0().child(text.clone()))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .flex_none()
                    .child(
                        button(
                            "diagnostics",
                            &format!("Диагностика  {problems}"),
                            "",
                            theme,
                        )
                        .on_click(cx.listener(|view, _, _, cx| view.toggle_diagnostics(cx))),
                    )
                    .when_some(location, |element, location| element.child(location)),
            )
    }

    fn quick_panel(&self, theme: Palette, cx: &mut Context<Self>) -> Div {
        let Some(picker) = &self.picker else {
            return div();
        };
        let start = picker.selected.saturating_sub(4);
        let results = picker
            .results
            .iter()
            .enumerate()
            .skip(start)
            .take(9)
            .map(|(index, path)| {
                let name = basename(path);
                let folder = path
                    .parent()
                    .unwrap_or(Path::new(""))
                    .to_string_lossy()
                    .into_owned();
                div()
                    .id(("quick-result", index))
                    .w_full()
                    .h(px(31.))
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_3()
                    .cursor_pointer()
                    .when(index == picker.selected, |row| row.bg(theme.selection))
                    .hover(move |style| style.bg(theme.hover))
                    .child(div().text_color(theme.text).truncate().child(name))
                    .child(
                        div()
                            .text_color(theme.muted)
                            .text_size(px(12.))
                            .truncate()
                            .child(folder),
                    )
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.open_picker_result(index, window, cx)
                    }))
            });
        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .pt(px(68.))
            .flex()
            .justify_center()
            .items_start()
            .bg(gpui::rgba(0x10161a7a))
            .occlude()
            .child(
                div()
                    .w(px(570.))
                    .max_w(gpui::relative(0.89))
                    .flex()
                    .flex_col()
                    .rounded_md()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.panel)
                    .shadow_lg()
                    .overflow_hidden()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .px_3()
                            .h(px(31.))
                            .text_color(theme.muted)
                            .child("Найти файл по имени")
                            .child("Esc"),
                    )
                    .child(
                        div()
                            .mx_2()
                            .h(px(36.))
                            .rounded_md()
                            .bg(theme.editor)
                            .border_1()
                            .border_color(theme.border)
                            .child(self.canvas(true, cx)),
                    )
                    .child(div().flex().flex_col().py_2().children(results).when(
                        picker.results.is_empty(),
                        |element| {
                            element.child(div().px_3().py_1().text_color(theme.muted).child(
                                if self.index.is_some() {
                                    "Нет совпадений"
                                } else {
                                    "Индексация…"
                                },
                            ))
                        },
                    )),
            )
    }

    fn completion_panel(&self, theme: Palette, cx: &mut Context<Self>) -> Div {
        let Some(suggestions) = &self.suggestions else {
            return div();
        };
        let start = suggestions.selected.saturating_sub(4);
        let items = suggestions
            .items
            .iter()
            .enumerate()
            .skip(start)
            .take(9)
            .map(|(index, item)| {
                div()
                    .id(("suggestion", index))
                    .w_full()
                    .px_3()
                    .py_1()
                    .cursor_pointer()
                    .truncate()
                    .when(index == suggestions.selected, |item| {
                        item.bg(theme.selection)
                    })
                    .hover(move |style| style.bg(theme.hover))
                    .child(item.label.clone())
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.accept_completion(index, window, cx)
                    }))
            });
        div()
            .absolute()
            .left(px(54.))
            .bottom(px(12.))
            .w(px(410.))
            .max_w(gpui::relative(0.85))
            .flex()
            .flex_col()
            .occlude()
            .rounded_md()
            .border_1()
            .border_color(theme.border)
            .bg(theme.panel)
            .shadow_lg()
            .overflow_hidden()
            .child(
                div()
                    .px_3()
                    .py_1()
                    .text_color(theme.muted)
                    .child("Дополнение · Enter"),
            )
            .children(items)
    }

    fn diagnostics_panel(&self, theme: Palette, cx: &mut Context<Self>) -> Div {
        let diagnostics = self.tab().into_iter().flat_map(|tab| {
            let encoding = self.encoding.unwrap_or_default();
            tab.diagnostics
                .iter()
                .enumerate()
                .map(move |(index, item)| {
                    let byte = encoding.byte(&tab.file.document, item.range.start);
                    (index, item, byte)
                })
        });
        div()
            .flex()
            .flex_col()
            .flex_none()
            .h(px(150.))
            .bg(theme.sidebar)
            .border_t_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .h(px(30.))
                    .flex_none()
                    .border_b_1()
                    .border_color(theme.border)
                    .child("Диагностика открытого файла")
                    .child(
                        button("hide-diagnostics", "×", "", theme)
                            .on_click(cx.listener(|view, _, _, cx| view.toggle_diagnostics(cx))),
                    ),
            )
            .child(
                div()
                    .id("problem-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(diagnostics.map(|(index, item, byte)| {
                        div()
                            .id(("diagnostic", index))
                            .cursor_pointer()
                            .flex()
                            .gap_2()
                            .px_3()
                            .py_1()
                            .hover(move |style| style.bg(theme.hover))
                            .child(
                                div()
                                    .flex_none()
                                    .text_color(if item.severity == 1 {
                                        theme.error
                                    } else {
                                        theme.warning
                                    })
                                    .child(format!(
                                        "{}:{}",
                                        item.range.start.line + 1,
                                        item.range.start.character + 1
                                    )),
                            )
                            .child(div().min_w_0().child(item.message.clone()))
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.jump_to(byte, window, cx)
                            }))
                    }))
                    .when(
                        self.tab().is_none_or(|tab| tab.diagnostics.is_empty()),
                        |element| {
                            element
                                .child(div().p_3().text_color(theme.muted).child("Нет сообщений"))
                        },
                    ),
            )
    }
}

fn button(id: &'static str, label: &str, shortcut: &str, theme: Palette) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .gap_2()
        .px_2()
        .h(px(25.))
        .rounded_sm()
        .flex_none()
        .cursor_pointer()
        .text_color(theme.text)
        .hover(move |style| style.bg(theme.hover))
        .child(label.to_owned())
        .when(!shortcut.is_empty(), |element| {
            element.child(
                div()
                    .text_color(theme.muted)
                    .text_size(px(11.))
                    .child(shortcut.to_owned()),
            )
        })
}
