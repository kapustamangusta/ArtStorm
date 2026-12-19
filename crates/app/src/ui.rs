use std::path::Path;

use editor_language::{HighlightKind, SymbolKind};
use gpui::{
    Context, Div, FontWeight, Hsla, ListHorizontalSizingBehavior, MouseButton, MouseDownEvent,
    PromptLevel, Render, Stateful, Window, div, img, prelude::*, px, relative, rgb, uniform_list,
};

use crate::{
    ArtStorm, PickerMode, PickerResult,
    editor::{self, Command, InputSurface},
    find::{FindBar, FindField},
    menu::MenuItem,
    pane::{Pane, SplitDirection},
    project::basename,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum BottomTool {
    Git,
    Terminal,
    Runs,
    Diagnostics,
    Tests,
    Debugger,
}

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
    pub(crate) editor: Hsla,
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
            text: choose(0xe1e6f4, 0x25283e),
            muted: choose(0xa5aec8, 0x555e7d),
            accent: choose(0xc3b7ff, 0x5c3cbc),
            error: choose(0xff8f87, 0xaa2d2b),
            warning: choose(0xf5bc78, 0x87561f),
            current_line: choose(0x1d2539, 0xeeeffa),
            selection: choose(0x37345d, 0xe7dfff),
            find_match: choose(0x4e3f2a, 0xf6e9bf),
            find_current: choose(0x75532d, 0xf3d38c),
            editor: choose(0x151b2a, 0xfcfcff),
            toolbar: choose(0x21283d, 0xeaebf6),
            sidebar: choose(0x1b2234, 0xf4f4fb),
            panel: choose(0x262e45, 0xffffff),
            border: choose(0x37415a, 0xcdd1e5),
            hover: choose(0x2c3550, 0xe3e6f6),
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
            .bg(theme.toolbar)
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
                    .pr_2()
                    .child(self.tool_rail(theme, cx))
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .rounded_md()
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.editor)
                            .when(self.project_visible, |body| {
                                body.child(self.sidebar(theme, cx))
                            })
                            .child(self.main_panel(theme, cx)),
                    ),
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
        let project = self
            .root
            .as_deref()
            .map_or_else(|| "Открыть проект".to_owned(), basename);
        div()
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .h(px(46.))
            .flex_none()
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|view, event: &MouseDownEvent, _, cx| {
                    view.open_workspace_menu(event.position, cx)
                }),
            )
            .child(img(self.icon.clone()).size(px(23.)).flex_none())
            .child(
                button("workspace-menu", "Меню", "", theme).on_click(cx.listener(
                    |view, event: &gpui::ClickEvent, _, cx| {
                        view.open_workspace_menu(gpui::point(event.position().x, px(46.)), cx);
                    },
                )),
            )
            .child(div().w(px(1.)).h(px(18.)).flex_none().bg(theme.border))
            .child(
                button("open-project", "", "", theme)
                    .flex_1()
                    .min_w_0()
                    .max_w(px(280.))
                    .child(
                        div()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(project),
                    )
                    .child(div().flex_none().text_color(theme.muted).child("▾"))
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.command(Command::OpenFolder, window, cx)
                    })),
            )
            .child(div().flex_1().min_w_0())
            .when(self.root.is_some(), |bar| {
                bar.child(self.run_toolbar(theme, cx)).child(
                    button("quick-open", "Найти файл", "", theme).on_click(
                        cx.listener(|view, _, window, cx| {
                            view.command(Command::Picker, window, cx)
                        }),
                    ),
                )
            })
            .child(button("commands", "Команды", "", theme).on_click(
                cx.listener(|view, _, window, cx| {
                    view.command(Command::CommandPalette, window, cx)
                }),
            ))
    }

    fn run_toolbar(&self, theme: Palette, cx: &mut Context<Self>) -> Div {
        let current = self.run_configurations.current();
        let target = self.runs.toolbar_target(current);
        let id = target.map(|r| r.id);
        let phase = target.map(|r| r.phase(cx));
        let node = matches!(current, Some(crate::run_config::Configuration::Node(_)));
        let label = current.map_or("Конфигурации".to_owned(), |config| {
            if node {
                format!("Node.js · {}", config.name())
            } else {
                config.name().to_owned()
            }
        });
        div()
            .flex()
            .items_center()
            .min_w_0()
            .gap_1()
            .child(
                button("run-configuration", "", "", theme)
                    .flex_shrink_1()
                    .min_w_0()
                    .max_w(px(174.))
                    .bg(theme.selection)
                    .text_color(theme.accent)
                    .aria_label(format!("Конфигурация запуска · {label}"))
                    .child(div().truncate().child(label.to_owned()))
                    .child(div().flex_none().child("▾"))
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.command(Command::SelectRunConfiguration, window, cx)
                    })),
            )
            .child(
                run_button(
                    "run-start",
                    "▶",
                    if node {
                        "Отладить выбранную конфигурацию Node.js"
                    } else {
                        "Запустить выбранную конфигурацию"
                    },
                    self.run_config_task.is_none(),
                    theme,
                )
                .on_click(cx.listener(|view, _, window, cx| {
                    view.command(Command::RunConfiguration, window, cx)
                })),
            )
            .child(
                run_button(
                    "run-stop",
                    "■",
                    "Остановить запуск выбранной конфигурации",
                    phase.is_some_and(crate::runs::Phase::can_stop),
                    theme,
                )
                .on_click(cx.listener(move |view, _, _, cx| {
                    if let Some(id) = id {
                        view.stop_run(id, cx);
                    }
                })),
            )
            .child(
                run_button(
                    "run-restart",
                    "↻",
                    "Перезапустить выбранную конфигурацию с прежними параметрами",
                    phase.is_some_and(|p| p != crate::runs::Phase::Stopping),
                    theme,
                )
                .on_click(cx.listener(move |view, _, window, cx| {
                    if let Some(id) = id {
                        view.restart_run(id, window, cx);
                    }
                })),
            )
    }

    fn tool_rail(&self, theme: Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        let problems = self.tab().map_or(0, |tab| tab.diagnostics.len());
        let diagnostics_label = if problems == 0 {
            "Проблемы".to_owned()
        } else {
            format!("Проблемы {problems}")
        };
        div()
            .id("tool-rail")
            .flex()
            .flex_col()
            .gap_1()
            .px_1()
            .w(px(84.))
            .flex_none()
            .overflow_y_scroll()
            .child(
                tool_button("project-tool", "▣", "Проект", self.project_visible, theme).on_click(
                    cx.listener(|view, _, window, cx| view.command(Command::Project, window, cx)),
                ),
            )
            .child(div().flex_1().min_h_0())
            .when(self.root.is_some(), |rail| {
                rail.child(
                    tool_button(
                        "git-tool",
                        "⑂",
                        "Git",
                        self.bottom_tool == Some(BottomTool::Git),
                        theme,
                    )
                    .on_click(
                        cx.listener(|view, _, window, cx| view.command(Command::Git, window, cx)),
                    ),
                )
                .child(
                    tool_button(
                        "tests-tool",
                        "✓",
                        "Тесты",
                        self.bottom_tool == Some(BottomTool::Tests),
                        theme,
                    )
                    .on_click(
                        cx.listener(|view, _, window, cx| view.command(Command::Tests, window, cx)),
                    ),
                )
            })
            .when(
                self.tab().is_some() || self.bottom_tool == Some(BottomTool::Diagnostics),
                |rail| {
                    rail.child(
                        tool_button(
                            "problems-tool",
                            "!",
                            &diagnostics_label,
                            self.bottom_tool == Some(BottomTool::Diagnostics),
                            theme,
                        )
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.command(Command::Diagnostics, window, cx)
                        })),
                    )
                },
            )
            .when(self.root.is_some() || self.tab().is_some(), |rail| {
                rail.child(
                    tool_button(
                        "debug-tool",
                        "●",
                        "Отладка",
                        self.bottom_tool == Some(BottomTool::Debugger),
                        theme,
                    )
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.command(Command::Debugger, window, cx)
                    })),
                )
            })
            .when(
                self.root.is_some() || self.tab().is_some() || self.runs.selected().is_some(),
                |rail| {
                    let active = self.runs.active_count(cx);
                    let label = if active > 0 {
                        format!("Запуски {active}")
                    } else {
                        "Запуски".into()
                    };
                    rail.child(
                        tool_button(
                            "runs-tool",
                            "▶",
                            &label,
                            self.bottom_tool == Some(BottomTool::Runs),
                            theme,
                        )
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.command(Command::Runs, window, cx)
                        })),
                    )
                },
            )
            .when(self.root.is_some(), |rail| {
                rail.child(
                    tool_button(
                        "terminal-tool",
                        ">_",
                        "Терминал",
                        self.bottom_tool == Some(BottomTool::Terminal),
                        theme,
                    )
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.command(Command::Terminal, window, cx)
                    })),
                )
            })
    }

    pub(crate) fn toggle_bottom_tool(
        &mut self,
        tool: BottomTool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let terminal_focused = self.terminal_focused(window, cx);
        self.bottom_tool = (self.bottom_tool != Some(tool)).then_some(tool);
        if terminal_focused {
            self.focus.focus(window, cx);
        }
        cx.notify();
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
                        ""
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
                            .h(px(24.))
                            .pl(px(9.0 + row.depth.min(10) as f32 * 13.))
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
                            .child(if row.directory {
                                div().flex_none().w(px(20.)).child(
                                    div()
                                        .w(px(14.))
                                        .h(px(10.))
                                        .rounded_sm()
                                        .border_1()
                                        .border_color(theme.muted),
                                )
                            } else {
                                file_marker(&row.path, theme)
                            })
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
        .w_full()
        .track_scroll(&self.project_scroll);
        div()
            .flex()
            .flex_col()
            .w(relative(0.26))
            .min_w(px(168.))
            .max_w(px(272.))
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
                    .h(px(36.))
                    .flex_none()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Проект"),
                    )
                    .when(self.root.is_some(), |element| {
                        element.child(button("refresh", "↻", "", theme).on_click(cx.listener(
                            |view, _, window, cx| view.command(Command::Index, window, cx),
                        )))
                    })
                    .child(button("hide-project", "−", "", theme).on_click(cx.listener(
                        |view, _, window, cx| view.command(Command::Project, window, cx),
                    ))),
            )
            .when_some(self.root.as_deref(), |element, root| {
                element.child(
                    div()
                        .mx_2()
                        .mt_2()
                        .mb_1()
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .bg(theme.panel)
                        .font_weight(FontWeight::SEMIBOLD)
                        .truncate()
                        .child(basename(root)),
                )
            })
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
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .when_some(self.find.as_ref(), |panel, find| {
                panel.child(self.find_panel(find, theme, cx))
            })
            .child(editors)
            .children(match self.bottom_tool {
                Some(BottomTool::Git) => Some(self.git_panel(theme, cx)),
                Some(BottomTool::Diagnostics) => Some(self.diagnostics_panel(theme, cx)),
                Some(BottomTool::Terminal) => self.terminal_panel(theme, cx),
                Some(BottomTool::Runs) => Some(self.runs_panel(theme, cx)),
                Some(BottomTool::Tests) => Some(self.tests_panel(theme, cx)),
                Some(BottomTool::Debugger) => Some(self.debugger_panel(theme, cx)),
                None => None,
            })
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
                    .border_b_2()
                    .border_color(if active && focused {
                        theme.accent
                    } else if active {
                        theme.muted
                    } else {
                        theme.toolbar
                    })
                    .text_color(if active { theme.text } else { theme.muted })
                    .rounded_t_sm()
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
                    .child(file_marker(&tab.file.path, theme))
                    .child(div().max_w(px(174.)).truncate().child(title))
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
            .h_full()
            .flex_1()
            .min_w_0()
            .gap_1()
            .px_1()
            .pt_1()
            .overflow_x_scroll()
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |view, event: &MouseDownEvent, window, cx| {
                    view.focus_pane(pane_id, window, cx);
                    view.open_workspace_menu(event.position, cx);
                }),
            )
            .children(tabs);
        let (layout_id, layout_label, layout_command) = if self.panes.len() == 1 {
            (
                "split-editor",
                "Разделить",
                Command::Split(SplitDirection::Right),
            )
        } else {
            ("merge-editors", "Объединить", Command::MergePanes)
        };
        let header = div()
            .flex()
            .items_center()
            .h(px(36.))
            .pr_1()
            .flex_none()
            .bg(theme.toolbar)
            .border_b_1()
            .border_color(
                if focused && pane.selected.is_none() && self.panes.len() > 1 {
                    theme.accent
                } else {
                    theme.border
                },
            )
            .child(strip)
            .child(
                button(layout_id, layout_label, "", theme).on_click(cx.listener(
                    move |view, _, window, cx| {
                        if view.active_pane != pane_id {
                            view.focus_pane(pane_id, window, cx);
                        }
                        view.command(layout_command, window, cx);
                    },
                )),
            );
        let mut main = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .child(header);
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
            format!("{}:{}     UTF-8", line + 1, column + 1)
        });
        let trail = self.tab().map(|tab| {
            let path = &tab.file.path;
            if let Some((root, relative)) = self.root.as_deref().and_then(|root| {
                path.strip_prefix(root)
                    .ok()
                    .map(|relative| (root, relative))
            }) {
                std::iter::once(basename(root))
                    .chain(
                        relative
                            .iter()
                            .map(|part| part.to_string_lossy().into_owned()),
                    )
                    .collect::<Vec<_>>()
                    .join("  ›  ")
            } else {
                path.display().to_string()
            }
        });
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
            .h(px(28.))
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
            .when_some(trail, |bar, path| {
                bar.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(theme.text)
                        .child(path),
                )
            })
            .child(div().flex_1().truncate().min_w_0().child(text.to_owned()))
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
                    .when(self.breakpoints.error.is_some(), |bar| {
                        bar.child(
                            button("breakpoint-error", "Ошибка точек останова", "", theme)
                                .text_color(theme.error)
                                .on_click(cx.listener(|view, _, window, cx| {
                                    let _ = window.prompt(
                                        PromptLevel::Warning,
                                        "Точки останова",
                                        view.breakpoints.error.take().as_deref(),
                                        &["Закрыть"],
                                        cx,
                                    );
                                    cx.notify();
                                })),
                        )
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
            PickerMode::RunConfigurations => "Конфигурации запуска".to_owned(),
            PickerMode::NodeConfiguration => "Конфигурация отладки Node.js".to_owned(),
            PickerMode::LocalEnvironment => "Локальные переменные окружения".to_owned(),
            PickerMode::AttachDebugger => "Node.js Inspector · Порт на 127.0.0.1".to_owned(),
            PickerMode::References(_) => {
                format!("Использования символа ({})", picker.references.len())
            }
            PickerMode::Rename => "Новое имя символа".to_owned(),
        };
        let show_query = picker.rename.is_none() && picker.node_form.is_none();
        let show_empty =
            picker.results.is_empty() && picker.node_form.is_none() && picker.local_form.is_none();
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
                        PickerResult::RunConfiguration(config) => {
                            (config.name().to_owned(), config.detail())
                        }
                        PickerResult::NewRunConfiguration(config) => (
                            config.name.clone(),
                            format!("Сохранить · {}", config.detail()),
                        ),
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
                                    .when(picker.mode == PickerMode::RunConfigurations, |row| {
                                        row.child(self.node_form_actions(
                                            picker.selected_node().is_some(),
                                            matches!(picker.results.get(picker.selected), Some(PickerResult::RunConfiguration(_))),
                                            theme,
                                            cx,
                                        ))
                                    })
                                    .when(picker.mode == PickerMode::AttachDebugger, |row| {
                                        row.child(button("attach-confirm", "Подключиться", "Enter", theme)
                                            .text_color(theme.accent)
                                            .on_click(cx.listener(|view, _, window, cx| {
                                                view.submit_attach_debugger(window, cx);
                                            })))
                                    })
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
                    .when_some(picker.node_form.as_deref(), |panel, form| {
                        panel.child(self.node_form_fields(form, theme, cx))
                    })
                    .when_some(picker.local_form.as_ref(), |panel, form| panel.child(form.heading(theme)))
                    .when(show_query, |panel| {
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
                    .when_some(picker.local_form.as_ref(), |panel, form| panel.child(form.controls(theme, cx)))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .py_2()
                            .children(results)
                            .when(show_empty, |element| {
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
                                } else if matches!(
                                    picker.mode,
                                    PickerMode::NpmScripts | PickerMode::RunConfigurations
                                ) {
                                    if picker.task.is_some() {
                                        "Поиск npm-скриптов…"
                                    } else if picker.mode == PickerMode::RunConfigurations
                                        && picker.query.is_empty()
                                    {
                                        "Создайте конфигурацию с помощью кнопки «+ Node.js»"
                                    } else if picker.mode == PickerMode::NpmScripts
                                        && picker.npm_scripts.is_empty()
                                    {
                                        "В проекте нет доступных npm-скриптов"
                                    } else {
                                        "Нет совпадений"
                                    }
                                } else if picker.mode == PickerMode::AttachDebugger {
                                    if crate::debugger::inspector_port(&picker.query.snapshot().text()).is_some() {
                                        "Запустите процесс с --inspect или --inspect-brk и укажите его порт"
                                    } else {
                                        "Укажите номер порта от 1 до 65535"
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
                            .when_some(
                                self.run_config_error
                                    .as_ref()
                                    .filter(|_| picker.mode == PickerMode::RunConfigurations),
                                |panel, error| {
                                    panel.child(
                                        div()
                                            .px_3()
                                            .py_1()
                                            .text_color(theme.error)
                                            .child(error.clone()),
                                    )
                                },
                            )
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
            .h(relative(0.35))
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
            .h(relative(0.35))
            .bg(theme.sidebar)
            .border_t_1()
            .border_color(theme.border)
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|view, event: &MouseDownEvent, _, cx| {
                    let close = MenuItem::new(
                        "Закрыть диагностику",
                        |view, window, cx| view.toggle_diagnostics(window, cx),
                    )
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
                    .child(button("hide-diagnostics", "×", "", theme).on_click(
                        cx.listener(|view, _, window, cx| view.toggle_diagnostics(window, cx)),
                    )),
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

struct RunTooltip(&'static str, Palette);

impl Render for RunTooltip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded_sm()
            .border_1()
            .border_color(self.1.border)
            .bg(self.1.panel)
            .text_color(self.1.text)
            .child(self.0)
    }
}

fn run_button(
    id: &'static str,
    icon: &'static str,
    label: &'static str,
    enabled: bool,
    theme: Palette,
) -> Stateful<Div> {
    button(id, icon, "", theme)
        .w(px(26.))
        .justify_center()
        .px_0()
        .text_size(px(15.))
        .aria_label(label)
        .when(!enabled, |button| button.opacity(0.45).cursor_default())
        .tooltip(move |_, cx| cx.new(|_| RunTooltip(label, theme)).into())
}

fn tool_button(
    id: &'static str,
    icon: &'static str,
    label: &str,
    active: bool,
    theme: Palette,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .h(px(45.))
        .flex_none()
        .rounded_md()
        .cursor_pointer()
        .text_color(if active { theme.accent } else { theme.muted })
        .when(active, |button| button.bg(theme.selection))
        .hover(move |style| style.bg(theme.hover).text_color(theme.text))
        .child(div().text_size(px(16.)).child(icon))
        .child(div().text_size(px(11.)).child(label.to_owned()))
}

fn file_marker(path: &Path, theme: Palette) -> Div {
    let (label, color) = match path.extension().and_then(|ext| ext.to_str()) {
        Some("ts" | "mts" | "cts" | "tsx") => ("TS", theme.syntax(HighlightKind::Function)),
        Some("js" | "mjs" | "cjs" | "jsx") => ("JS", theme.warning),
        Some("rs") => ("Rs", theme.warning),
        Some("py" | "pyi" | "pyw") => ("Py", theme.syntax(HighlightKind::Type)),
        Some("css" | "scss") => ("#", theme.syntax(HighlightKind::Keyword)),
        Some("html" | "htm") => ("<>", theme.syntax(HighlightKind::String)),
        Some("json" | "toml" | "yaml" | "yml") => ("{}", theme.syntax(HighlightKind::Constant)),
        Some("md") => ("M", theme.muted),
        _ => ("◇", theme.muted),
    };
    div()
        .flex()
        .justify_center()
        .items_center()
        .w(px(20.))
        .h(px(18.))
        .flex_none()
        .rounded_sm()
        .bg(theme.panel)
        .text_size(px(10.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(color)
        .child(label)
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
        .when(!label.is_empty(), |element| element.child(label.to_owned()))
        .when(!shortcut.is_empty(), |element| {
            element.child(
                div()
                    .text_color(theme.muted)
                    .text_size(px(11.))
                    .child(shortcut.to_owned()),
            )
        })
}
