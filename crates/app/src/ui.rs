use std::path::Path;

use editor_language::{HighlightKind, SymbolKind};
use gpui::{
    Context, Div, FontWeight, Hsla, ListHorizontalSizingBehavior, MouseButton, MouseDownEvent,
    PromptLevel, Render, Stateful, Window, div, img, prelude::*, px, rgb, uniform_list,
};

use crate::{
    ArtStorm, PickerMode, PickerResult,
    editor::{self, Command, InputSurface},
    find::{FindBar, FindField},
    menu::MenuItem,
    pane::{Pane, SplitDirection},
    project::basename,
};

#[derive(Clone, Copy)]
pub(crate) struct Palette {
    pub text: Hsla,
    pub muted: Hsla,
    pub accent: Hsla,
    pub error: Hsla,
    pub warning: Hsla,
    pub current_line: Hsla,
    pub selection: Hsla,
    pub find_match: Hsla,
    pub find_current: Hsla,
    editor: Hsla,
    toolbar: Hsla,
    sidebar: Hsla,
    pub(crate) panel: Hsla,
    pub(crate) border: Hsla,
    pub(crate) hover: Hsla,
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
            find_match: choose(0x4e3f2a, 0xf6e9bf),
            find_current: choose(0x75532d, 0xf3d38c),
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
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Palette::new(self.dark);
        let root = div()
            .key_context(if self.terminal_focused(window, cx) {
                "ArtStorm"
            } else {
                self.input_surface().key_context()
            })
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
            .children(self.context_menu_overlay(theme, window, cx))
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
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|view, event: &MouseDownEvent, _, cx| {
                    view.open_workspace_menu(event.position, cx)
                }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .min_w_0()
                    .overflow_hidden()
                    .child(img(self.icon.clone()).size(px(32.)).flex_none())
                    .child(
                        button("workspace-menu", "Меню", "", theme).on_click(cx.listener(
                            |view, event: &gpui::ClickEvent, _, cx| {
                                view.open_workspace_menu(
                                    gpui::point(event.position().x, px(48.)),
                                    cx,
                                );
                            },
                        )),
                    )
                    .child(div().w(px(1.)).h(px(20.)).bg(theme.border))
                    .child(
                        button(
                            "open-folder",
                            "Папка",
                            &self.shortcut(Command::OpenFolder),
                            theme,
                        )
                        .on_click(
                            cx.listener(|view, _, window, cx| view.choose_path(true, window, cx)),
                        ),
                    )
                    .child(
                        button(
                            "open-file",
                            "Файл",
                            &self.shortcut(Command::OpenFile),
                            theme,
                        )
                        .on_click(
                            cx.listener(|view, _, window, cx| view.choose_path(false, window, cx)),
                        ),
                    )
                    .child(
                        button(
                            "quick-open",
                            "Найти файл",
                            &self.shortcut(Command::Picker),
                            theme,
                        )
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.open_picker(PickerMode::Files, window, cx)
                        })),
                    )
                    .child(
                        button("search-text", "Поиск по тексту", "", theme).on_click(cx.listener(
                            |view, _, window, cx| view.open_picker(PickerMode::Text, window, cx),
                        )),
                    )
                    .child(
                        button("save", "Сохранить", &self.shortcut(Command::Save), theme).on_click(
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
                    .child(if self.panes.len() == 1 {
                        button("split-editor", "Разделить", "", theme).on_click(cx.listener(
                            |view, _, window, cx| view.split(SplitDirection::Right, window, cx),
                        ))
                    } else {
                        button("merge-editors", "Объединить", "", theme).on_click(
                            cx.listener(|view, _, window, cx| view.merge_panes(window, cx)),
                        )
                    })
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
                    let menu_entity = entity.clone();
                    let menu_row = row.clone();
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
                            .on_mouse_down(MouseButton::Right, move |event, _, cx| {
                                cx.stop_propagation();
                                menu_entity.update(cx, |view, cx| {
                                    view.open_project_menu(
                                        Some(menu_row.clone()),
                                        event.position,
                                        cx,
                                    );
                                });
                            })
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
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|view, event: &MouseDownEvent, _, cx| {
                    view.open_project_menu(None, event.position, cx)
                }),
            )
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
        let mut editors = div().flex().flex_1().min_w_0().min_h_0().overflow_hidden();
        if self.split_direction == SplitDirection::Down {
            editors = editors.flex_col();
        }
        for (index, pane) in self.panes.iter().enumerate() {
            if index != 0 {
                let separator = div().flex_none().bg(theme.border);
                editors = editors.child(if self.split_direction == SplitDirection::Right {
                    separator.w(px(1.))
                } else {
                    separator.h(px(1.))
                });
            }
            editors = editors.child(self.editor_pane(pane, theme, cx));
        }
        let mut main = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .when_some(self.find.as_ref(), |panel, find| {
                panel.child(self.find_panel(find, theme, cx))
            })
            .child(editors);
        if self.git.is_some() {
            main = main.child(self.git_panel(theme, cx));
        } else if self.show_diagnostics {
            main = main.child(self.diagnostics_panel(theme, cx));
        }
        main.children(self.terminal_panel(theme, cx))
    }

    fn editor_pane(&self, pane: &Pane, theme: Palette, cx: &mut Context<Self>) -> Div {
        let pane_id = pane.id;
        let focused = pane_id == self.active_pane;
        let tabs = pane.tabs.iter().filter_map(|view| {
            let id = view.buffer;
            let tab = self.buffer(id)?;
            let title = basename(&tab.file.path);
            let active = pane.selected == Some(id);
            Some(
                div()
                    .id(("tab", id))
                    .flex()
                    .items_center()
                    .gap_2()
                    .h_full()
                    .px_3()
                    .flex_none()
                    .border_r_1()
                    .border_b_2()
                    .border_color(if active && focused {
                        theme.accent
                    } else if active {
                        theme.muted
                    } else {
                        theme.border
                    })
                    .text_color(if active { theme.text } else { theme.muted })
                    .bg(if active { theme.editor } else { theme.toolbar })
                    .cursor_pointer()
                    .hover(move |style| style.bg(theme.hover))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |view, event: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            view.open_tab_menu(pane_id, id, event.position, cx);
                        }),
                    )
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.select_tab(pane_id, id, window, cx);
                    }))
                    .child(div().max_w(px(182.)).truncate().child(title))
                    .when(tab.file.dirty(), |element| {
                        element.child(div().text_color(theme.accent).child("●"))
                    })
                    .child(
                        div()
                            .id(("close-tab", id))
                            .rounded_sm()
                            .px_1()
                            .text_color(theme.muted)
                            .hover(move |style| style.bg(theme.panel).text_color(theme.text))
                            .child("×")
                            .on_click(cx.listener(move |view, _, window, cx| {
                                cx.stop_propagation();
                                view.close_tab(pane_id, id, window, cx);
                            })),
                    ),
            )
        });
        let strip = div()
            .id(("tabs", pane_id))
            .flex()
            .items_center()
            .h(px(39.))
            .w_full()
            .flex_none()
            .overflow_x_scroll()
            .bg(theme.toolbar)
            .border_b_1()
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |view, event: &MouseDownEvent, window, cx| {
                    view.focus_pane(pane_id, window, cx);
                    view.open_workspace_menu(event.position, cx);
                }),
            )
            .border_color(
                if focused && pane.selected.is_none() && self.panes.len() > 1 {
                    theme.accent
                } else {
                    theme.border
                },
            )
            .children(tabs);
        let mut main = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .child(strip);
        if pane.selected.is_some() {
            main = main.child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(self.canvas(InputSurface::Editor(pane_id), cx))
                    .when(focused && self.suggestions.is_some(), |editor| {
                        editor.child(self.completion_panel(theme, cx))
                    }),
            );
        } else {
            main = main.child(
                div()
                    .flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, window, cx| {
                            view.focus_pane(pane_id, window, cx);
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |view, event: &MouseDownEvent, window, cx| {
                            view.focus_pane(pane_id, window, cx);
                            view.open_workspace_menu(event.position, cx);
                        }),
                    )
                    .child(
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
                                    .child(if self.root.is_some() || self.panes.len() > 1 {
                                        "Выберите файл"
                                    } else {
                                        "Откройте проект"
                                    }),
                            )
                            .child(
                                button(
                                    "welcome-folder",
                                    "Открыть папку",
                                    &self.shortcut(Command::OpenFolder),
                                    theme,
                                )
                                .on_click(cx.listener(
                                    move |view, _, window, cx| {
                                        view.focus_pane(pane_id, window, cx);
                                        view.choose_path(true, window, cx);
                                    },
                                )),
                            )
                            .child(
                                button(
                                    "welcome-file",
                                    "Открыть файл",
                                    &self.shortcut(Command::OpenFile),
                                    theme,
                                )
                                .on_click(cx.listener(
                                    move |view, _, window, cx| {
                                        view.focus_pane(pane_id, window, cx);
                                        view.choose_path(false, window, cx);
                                    },
                                )),
                            ),
                    ),
            );
        }
        main
    }

    fn find_panel(&self, find: &FindBar, theme: Palette, cx: &mut Context<Self>) -> Div {
        let has_matches = find
            .matches
            .as_ref()
            .is_some_and(|matches| matches.len() > 0);
        let row = || div().flex().items_center().gap_1().px_3().py_1();
        let input = |field, label| {
            div()
                .flex()
                .items_center()
                .flex_1()
                .min_w_0()
                .gap_2()
                .child(
                    div()
                        .w(px(90.))
                        .flex_none()
                        .text_color(theme.muted)
                        .child(label),
                )
                .child(
                    div()
                        .h(px(29.))
                        .flex_1()
                        .min_w_0()
                        .rounded_sm()
                        .bg(theme.editor)
                        .border_1()
                        .border_color(if self.input_surface() == InputSurface::Find(field) {
                            theme.accent
                        } else {
                            theme.border
                        })
                        .child(self.canvas(InputSurface::Find(field), cx)),
                )
        };
        div()
            .flex()
            .flex_col()
            .flex_none()
            .bg(theme.panel)
            .border_b_1()
            .border_color(theme.border)
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|view, event: &MouseDownEvent, _, cx| {
                    view.show_context_menu(event.position, vec![view.find_menu_actions()], cx);
                }),
            )
            .child(
                row()
                    .child(input(FindField::Query, "Найти"))
                    .child(
                        div()
                            .w(px(98.))
                            .flex_none()
                            .px_2()
                            .text_color(theme.muted)
                            .truncate()
                            .child(find.caption()),
                    )
                    .child(
                        button("previous-find-match", "↑", "Shift+Enter", theme)
                            .when(!has_matches, |button| button.opacity(0.45))
                            .on_click(cx.listener(|view, _, _, cx| view.navigate_find(true, cx))),
                    )
                    .child(
                        button("next-find-match", "↓", "Enter", theme)
                            .when(!has_matches, |button| button.opacity(0.45))
                            .on_click(cx.listener(|view, _, _, cx| view.navigate_find(false, cx))),
                    )
                    .child(
                        button("close-find", "Закрыть", "Esc", theme).on_click(cx.listener(
                            |view, _, window, cx| {
                                view.close_find(window, cx);
                            },
                        )),
                    ),
            )
            .when(find.replace, |panel| {
                panel.child(
                    row()
                        .child(input(FindField::Replacement, "Заменить на"))
                        .child(
                            button("replace-find-match", "Заменить", "", theme)
                                .when(!has_matches, |button| button.opacity(0.45))
                                .on_click(cx.listener(|view, _, window, cx| {
                                    view.replace_matches(false, window, cx)
                                })),
                        )
                        .child(
                            button("replace-all-find-matches", "Заменить все", "", theme)
                                .when(!has_matches, |button| button.opacity(0.45))
                                .on_click(cx.listener(|view, _, window, cx| {
                                    view.replace_matches(true, window, cx)
                                })),
                        ),
                )
            })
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
            self.tab()
                .and_then(|tab| self.language_session(tab))
                .map_or("", |session| session.status.as_str())
        } else {
            self.message.as_str()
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
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|view, event: &MouseDownEvent, _, cx| {
                    use editor::Command::*;
                    let info = view.menu_commands(&[Format, Terminal, Git, Diagnostics], false);
                    let mut status = Vec::new();
                    if !view.message.is_empty() {
                        status.push(MenuItem::copy("Копировать сообщение", view.message.clone()));
                    }
                    view.show_context_menu(event.position, vec![info, status], cx);
                }),
            )
            .child(div().truncate().min_w_0().child(text.to_owned()))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .flex_none()
                    .when(
                        self.project_settings_error.is_some() || self.keymap_error.is_some(),
                        |bar| {
                            bar.child(
                                button("settings-error", "Ошибка настроек", "", theme)
                                    .text_color(theme.error)
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        let details = [
                                            view.project_settings_error.as_deref(),
                                            view.keymap_error.as_deref(),
                                        ]
                                        .into_iter()
                                        .flatten()
                                        .collect::<Vec<_>>()
                                        .join("\n\n");
                                        let _ = window.prompt(
                                            PromptLevel::Warning,
                                            "Ошибка настроек",
                                            Some(&details),
                                            &["Закрыть"],
                                            cx,
                                        );
                                    })),
                            )
                        },
                    )
                    .when(self.tab().is_some_and(|tab| self.can_format(tab)), |bar| {
                        bar.child(button("format", "Форматировать", "", theme).on_click(
                            cx.listener(|view, _, window, cx| {
                                view.request_formatting(window, cx);
                            }),
                        ))
                    })
                    .when(self.recovery.error.is_some(), |bar| {
                        bar.child(
                            button("recovery-error", "Журнал правок", "", theme)
                                .text_color(theme.error)
                                .on_click(cx.listener(|view, _, window, cx| {
                                    let _ = window.prompt(
                                        PromptLevel::Warning,
                                        "Журнал правок",
                                        view.recovery.error.as_deref(),
                                        &["Закрыть"],
                                        cx,
                                    );
                                })),
                        )
                    })
                    .when(self.root.is_some() || self.npm_terminal.is_some(), |bar| {
                        bar.child(button("terminal", "Терминал", "", theme).on_click(
                            cx.listener(|view, _, window, cx| view.toggle_terminal(window, cx)),
                        ))
                    })
                    .child(
                        button("toggle-git", "Git", "", theme).on_click(
                            cx.listener(|view, _, window, cx| view.toggle_git(window, cx)),
                        ),
                    )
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
        let title = match picker.mode {
            PickerMode::Commands => "Палитра команд".to_owned(),
            PickerMode::Files => "Найти файл по имени".to_owned(),
            PickerMode::Symbols => "Перейти к символу в текущем файле".to_owned(),
            PickerMode::Text => "Поиск по тексту в проекте".to_owned(),
            PickerMode::NpmScripts => "Запустить npm-скрипт".to_owned(),
            PickerMode::References(_) => {
                format!("Использования символа ({})", picker.references.len())
            }
            PickerMode::Rename => "Новое имя символа".to_owned(),
        };
        let fixed_detail = matches!(picker.mode, PickerMode::Commands | PickerMode::Symbols);
        let project_root = self.root.as_deref().or_else(|| {
            self.tab()?
                .server_key
                .as_ref()
                .map(|key| key.root.as_path())
        });
        let start = picker.selected.saturating_sub(4);
        let results =
            picker
                .results
                .iter()
                .enumerate()
                .skip(start)
                .take(9)
                .map(|(index, result)| {
                    let (name, detail) = match result {
                        PickerResult::Command(entry) => {
                            (entry.name.to_owned(), entry.shortcut(&self.keymap))
                        }
                        PickerResult::NpmScript(script) => {
                            (script.name.clone(), script.package.clone())
                        }
                        PickerResult::File(path) => (
                            basename(path),
                            path.parent()
                                .unwrap_or(Path::new(""))
                                .to_string_lossy()
                                .into_owned(),
                        ),
                        PickerResult::Symbol(symbol) => {
                            let kind = match symbol.kind {
                                SymbolKind::Function => "Функция",
                                SymbolKind::Method => "Метод",
                                SymbolKind::Module => "Модуль",
                                SymbolKind::Struct => "Структура",
                                SymbolKind::Class => "Класс",
                                SymbolKind::Interface => "Интерфейс",
                                SymbolKind::Enum => "Перечисление",
                                SymbolKind::Variant => "Вариант",
                                SymbolKind::Union => "Объединение",
                                SymbolKind::Trait => "Трейт",
                                SymbolKind::Type => "Тип",
                                SymbolKind::Constant => "Константа",
                                SymbolKind::Static => "Статическая переменная",
                                SymbolKind::Macro => "Макрос",
                            };
                            (
                                symbol.name.clone(),
                                format!("{kind} · строка {}", symbol.line + 1),
                            )
                        }
                        PickerResult::Text(hit) => (
                            format!("{}:{}", hit.path.display(), hit.line + 1),
                            hit.preview.clone(),
                        ),
                        PickerResult::Reference(reference, _) => {
                            let path = project_root
                                .and_then(|root| reference.path.strip_prefix(root).ok())
                                .unwrap_or(&reference.path);
                            (
                                format!("{}:{}", path.display(), reference.range.start.line + 1),
                                format!("столбец {}", reference.range.start.character + 1),
                            )
                        }
                    };
                    let row = div()
                        .id(("quick-result", index))
                        .w_full()
                        .flex()
                        .px_3()
                        .cursor_pointer()
                        .when(index == picker.selected, |row| row.bg(theme.selection))
                        .hover(move |style| style.bg(theme.hover))
                        .when(picker.mode == PickerMode::Text, |row| {
                            row.flex_col().justify_center().h(px(43.))
                        })
                        .when(picker.mode != PickerMode::Text, |row| {
                            row.items_center().gap_3().h(px(31.))
                        })
                        .child(
                            div()
                                .text_color(theme.text)
                                .truncate()
                                .when(fixed_detail, |name| name.flex_1().min_w_0())
                                .child(name),
                        )
                        .child(
                            div()
                                .text_color(theme.muted)
                                .text_size(px(12.))
                                .truncate()
                                .when(fixed_detail, |detail| detail.flex_none())
                                .child(detail),
                        )
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.open_picker_result(index, window, cx)
                        }))
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |view, event: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                let actions = view.picker_result_menu_actions(index);
                                view.show_context_menu(event.position, vec![actions], cx);
                            }),
                        );
                    row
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
                    .id("quick-picker-backdrop")
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.close_picker(window, cx);
                    })),
            )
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
                    .occlude()
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|view, event: &MouseDownEvent, _, cx| {
                            view.show_context_menu(
                                event.position,
                                vec![view.picker_menu_actions()],
                                cx,
                            );
                        }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .px_3()
                            .h(px(31.))
                            .text_color(theme.muted)
                            .child(title)
                            .child(
                                div()
                                    .flex()
                                    .gap_1()
                                    .when(
                                        picker.mode == PickerMode::Rename
                                            && picker.rename.is_none(),
                                        |row| {
                                            row.child(
                                                button("apply-rename", "Переименовать", "", theme)
                                                    .when(picker.query.is_empty(), |button| {
                                                        button.opacity(0.55)
                                                    })
                                                    .on_click(cx.listener(
                                                        |view, _, window, cx| {
                                                            view.submit_rename(window, cx);
                                                        },
                                                    )),
                                            )
                                        },
                                    )
                                    .child(
                                        button("close-quick-picker", "Закрыть", "Esc", theme)
                                            .on_click(cx.listener(|view, _, window, cx| {
                                                view.close_picker(window, cx);
                                            })),
                                    ),
                            ),
                    )
                    .when(picker.rename.is_none(), |panel| {
                        panel.child(
                            div()
                                .mx_2()
                                .h(px(36.))
                                .rounded_md()
                                .bg(theme.editor)
                                .border_1()
                                .border_color(theme.border)
                                .child(self.canvas(InputSurface::Picker, cx)),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .py_2()
                            .children(results)
                            .when(picker.results.is_empty(), |element| {
                                let message = if picker.mode == PickerMode::Commands {
                                    "Нет команд с таким названием"
                                } else if picker.mode == PickerMode::Symbols {
                                    if picker.task.is_some() {
                                        "Чтение символов…"
                                    } else {
                                        "Нет совпадений"
                                    }
                                } else if matches!(picker.mode, PickerMode::References(_)) {
                                    "Нет совпадений"
                                } else if picker.mode == PickerMode::NpmScripts {
                                    if picker.task.is_some() {
                                        "Поиск npm-скриптов…"
                                    } else if picker.npm_scripts.is_empty() {
                                        "В проекте нет доступных npm-скриптов"
                                    } else {
                                        "Нет совпадений"
                                    }
                                } else if picker.mode == PickerMode::Rename {
                                    if picker.rename.is_some() {
                                        "Переименование…"
                                    } else {
                                        picker
                                            .rename_error
                                            .as_deref()
                                            .unwrap_or("Enter — переименовать")
                                    }
                                } else if self.index.is_none() {
                                    "Индексация…"
                                } else if picker.mode == PickerMode::Text && picker.query.is_empty()
                                {
                                    "Введите текст с учётом регистра"
                                } else if picker.task.is_some() {
                                    "Поиск…"
                                } else {
                                    "Нет совпадений"
                                };
                                element.child(
                                    div()
                                        .px_3()
                                        .py_1()
                                        .text_color(theme.muted)
                                        .child(message.to_owned()),
                                )
                            })
                            .when(picker.npm_scripts.unreadable > 0, |element| {
                                element.child(div().px_3().py_1().text_color(theme.muted).child(
                                    format!(
                                        "Не удалось прочитать package.json: {}",
                                        picker.npm_scripts.unreadable
                                    ),
                                ))
                            })
                            .when(picker.truncated, |element| {
                                element.child(
                                    div()
                                        .px_3()
                                        .py_1()
                                        .text_color(theme.muted)
                                        .child("Показано 100 совпадений. Уточните запрос."),
                                )
                            }),
                    ),
            )
    }

    fn git_panel(&self, theme: Palette, cx: &mut Context<Self>) -> Div {
        let panel = self.git.as_ref().unwrap();
        let rows = panel.changes.iter().enumerate().map(|(index, change)| {
            let path = change.path.clone();
            div()
                .id(("git-change", index))
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .h(px(27.))
                .flex_none()
                .cursor_pointer()
                .hover(move |style| style.bg(theme.hover))
                .when(panel.selected.as_ref() == Some(&change.path), |row| {
                    row.bg(theme.selection)
                })
                .child(
                    div()
                        .w(px(25.))
                        .flex_none()
                        .text_color(theme.warning)
                        .child(change.status.clone()),
                )
                .child(
                    div()
                        .truncate()
                        .child(change.path.to_string_lossy().into_owned()),
                )
                .on_click(
                    cx.listener(move |view, _, window, cx| {
                        view.select_git_change(index, window, cx)
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |view, event: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        let Some(root) = &view.root else { return };
                        let file = root.join(&path);
                        let items = vec![
                            MenuItem::new(
                                "Показать изменения файла",
                                move |view, window, cx| view.select_git_change(index, window, cx),
                            ),
                            MenuItem::copy("Копировать путь", file.to_string_lossy().into_owned()),
                            MenuItem::new("Открыть файл", move |view, window, cx| {
                                view.open_file(file, None, window, cx)
                            }),
                        ];
                        view.show_context_menu(event.position, vec![items], cx);
                    }),
                )
        });
        let entity = cx.entity();
        let count = panel.diff.as_ref().map_or(0, |diff| diff.lines().count());
        let widest = panel.diff.as_ref().and_then(|diff| {
            diff.lines()
                .enumerate()
                .max_by_key(|(_, (line, _))| {
                    line.chars()
                        .map(|ch| if ch == '\t' { 4 } else { 1 })
                        .sum::<usize>()
                })
                .map(|(index, _)| index)
        });
        let diff_rows = uniform_list("git-diff-lines", count, move |range, _, cx| {
            let Some(diff) = entity
                .read(cx)
                .git
                .as_ref()
                .and_then(|panel| panel.diff.as_ref())
            else {
                return vec![];
            };
            diff.lines()
                .skip(range.start)
                .take(range.len())
                .map(|(line, heading)| {
                    let color = match line.as_bytes().first() {
                        Some(b'+') => theme.accent,
                        Some(b'-') => theme.error,
                        Some(b'@') => theme.warning,
                        _ if heading => theme.muted,
                        _ => theme.text,
                    };
                    div()
                        .h(px(19.))
                        .px_3()
                        .whitespace_nowrap()
                        .text_color(color)
                        .child(line.replace('\t', "    "))
                })
                .collect()
        })
        .with_width_from_item(widest)
        .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
        .size_full();
        let note = if self.tab().is_some_and(|tab| tab.file.dirty()) {
            "Сохраните файл, чтобы увидеть правки вкладки в diff"
        } else {
            "Индекс и рабочая копия"
        };
        div()
            .flex()
            .flex_col()
            .h(px(235.))
            .flex_shrink_0()
            .border_t_1()
            .border_color(theme.border)
            .bg(theme.sidebar)
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|view, event: &MouseDownEvent, _, cx| {
                    let mut actions = Vec::new();
                    if let Some(diff) = view.git.as_ref().and_then(|panel| panel.diff.as_ref()) {
                        let text = diff
                            .lines()
                            .map(|(line, _)| line)
                            .collect::<Vec<_>>()
                            .join("\n");
                        actions.push(MenuItem::copy("Копировать показанный diff", text));
                    }
                    actions.extend([
                        MenuItem::new("Обновить статус Git", |view, window, cx| {
                            view.refresh_git(window, cx)
                        })
                        .shortcut(view.shortcut(Command::Index)),
                        MenuItem::new("Закрыть панель Git", |view, window, cx| {
                            view.toggle_git(window, cx)
                        })
                        .shortcut(view.shortcut(Command::Git)),
                    ]);
                    view.show_context_menu(event.position, vec![actions], cx);
                }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .h(px(34.))
                    .flex_none()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("Git"))
                    .child(
                        div()
                            .flex_1()
                            .truncate()
                            .text_color(theme.muted)
                            .child(note),
                    )
                    .child(
                        button(
                            "refresh-git",
                            "Обновить",
                            &self.shortcut(Command::Index),
                            theme,
                        )
                        .on_click(cx.listener(|view, _, window, cx| view.refresh_git(window, cx))),
                    )
                    .child(
                        button("close-git", "×", "", theme).on_click(
                            cx.listener(|view, _, window, cx| view.toggle_git(window, cx)),
                        ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .id("git-changes")
                            .w(px(249.))
                            .flex_none()
                            .flex()
                            .flex_col()
                            .overflow_y_scroll()
                            .border_r_1()
                            .border_color(theme.border)
                            .children(rows)
                            .when(!panel.status.is_empty(), |list| {
                                list.child(
                                    div()
                                        .px_3()
                                        .py_2()
                                        .text_color(theme.muted)
                                        .child(panel.status.clone()),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .bg(theme.editor)
                            .when(!panel.diff_status.is_empty(), |pane| {
                                pane.child(
                                    div()
                                        .px_3()
                                        .py_2()
                                        .text_color(theme.muted)
                                        .child(panel.diff_status.clone()),
                                )
                            })
                            .when(
                                panel.diff.as_ref().is_some_and(|diff| diff.truncated),
                                |pane| {
                                    pane.child(
                                        div()
                                            .px_3()
                                            .text_color(theme.warning)
                                            .child("Большой diff показан частично"),
                                    )
                                },
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_h_0()
                                    .font_family(if cfg!(windows) {
                                        "Consolas"
                                    } else {
                                        "DejaVu Sans Mono"
                                    })
                                    .text_size(px(12.))
                                    .child(diff_rows),
                            ),
                    ),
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
                let label = item.label.clone();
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
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |view, event: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            let actions = vec![
                                MenuItem::new(
                                    "Вставить дополнение",
                                    move |view, window, cx| {
                                        view.accept_completion(index, window, cx)
                                    },
                                ),
                                MenuItem::copy("Копировать название", label.clone()),
                            ];
                            view.show_context_menu(event.position, vec![actions], cx);
                        }),
                    )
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
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|view, event: &MouseDownEvent, _, cx| {
                            let close = MenuItem::new(
                                "Закрыть дополнения",
                                |view, _, cx| {
                                    view.suggestions = None;
                                    cx.notify();
                                },
                            )
                            .shortcut("Esc");
                            view.show_context_menu(event.position, vec![vec![close]], cx);
                        }),
                    )
                    .child("Дополнение · Enter"),
            )
            .children(items)
    }

    fn diagnostics_panel(&self, theme: Palette, cx: &mut Context<Self>) -> Div {
        let diagnostics = self.tab().into_iter().flat_map(|tab| {
            let encoding = self.language_encoding(tab);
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
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|view, event: &MouseDownEvent, _, cx| {
                    let close =
                        MenuItem::new("Закрыть диагностику", |view, _, cx| {
                            view.toggle_diagnostics(cx)
                        })
                        .shortcut(view.shortcut(Command::Diagnostics));
                    view.show_context_menu(event.position, vec![vec![close]], cx);
                }),
            )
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
                        let message = item.message.clone();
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
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(move |view, event: &MouseDownEvent, _, cx| {
                                    cx.stop_propagation();
                                    let actions = vec![
                                        MenuItem::new(
                                            "Перейти к строке",
                                            move |view, window, cx| view.jump_to(byte, window, cx),
                                        ),
                                        MenuItem::copy("Копировать сообщение", message.clone()),
                                    ];
                                    view.show_menu_with_quick_fixes(
                                        event.position,
                                        vec![actions],
                                        Some(crate::quick_fix::QuickFixTarget::Diagnostic(index)),
                                        cx,
                                    );
                                }),
                            )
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

pub(crate) fn button(
    id: &'static str,
    label: &str,
    shortcut: &str,
    theme: Palette,
) -> Stateful<Div> {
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
