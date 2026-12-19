mod runner;

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
};

use gpui::{Context, Div, FontWeight, Window, div, prelude::*, px, relative};
use serde::{Deserialize, Serialize};

use crate::{
    ArtStorm,
    editor::Command,
    project::FileTarget,
    run_config::NodeConfiguration,
    ui::{BottomTool, Palette, button},
};
use runner::{Action, Event, Frame, Variable};

pub(crate) fn typescript(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|ext| ext.to_str()),
        Some("ts" | "mts" | "cts" | "tsx")
    )
}

pub(crate) fn supported(path: &Path) -> bool {
    typescript(path)
        || matches!(
            path.extension().and_then(|ext| ext.to_str()),
            Some("js" | "mjs" | "cjs")
        )
}

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub(super) struct Breakpoint {
    path: PathBuf,
    line: usize,
}

struct Launch {
    entry: PathBuf,
    root: PathBuf,
    cwd: Option<PathBuf>,
    args: Vec<String>,
    env: BTreeMap<String, String>,
}

impl Launch {
    fn configured(root: &Path, config: NodeConfiguration) -> Self {
        Self {
            entry: root.join(config.entry),
            root: root.to_owned(),
            cwd: Some(root.join(config.cwd)),
            args: config.args,
            env: config.env,
        }
    }
}

struct Session {
    token: Arc<()>,
    commands: mpsc::Sender<Action>,
    root: PathBuf,
}

#[derive(Default)]
pub(crate) struct Debugger {
    breakpoints: BTreeSet<Breakpoint>,
    verified: BTreeSet<Breakpoint>,
    session: Option<Session>,
    frames: Vec<Frame>,
    variables: Vec<Variable>,
    pause: Option<u64>,
    frame: usize,
    busy: bool,
    stopping: bool,
    label: Option<String>,
    status: String,
    output: String,
    show_output: bool,
}

impl Debugger {
    pub fn running(&self) -> bool {
        self.session.is_some() && !self.stopping
    }

    pub fn marker(&self, path: &Path, line: usize) -> Option<bool> {
        let point = Breakpoint {
            path: path.into(),
            line,
        };
        self.breakpoints
            .contains(&point)
            .then(|| self.session.is_none() || self.verified.contains(&point))
    }

    pub fn paused_line(&self, path: &Path) -> Option<usize> {
        let frame = self.frames.get(self.frame)?;
        (frame.path.as_deref() == Some(path))
            .then_some(frame.line)
            .flatten()
    }

    fn send(&self, action: Action) {
        if let Some(session) = &self.session {
            let _ = session.commands.send(action);
        }
    }

    fn clear_pause(&mut self) {
        self.pause = None;
        self.frames.clear();
        self.variables.clear();
        self.busy = false;
        self.frame = 0;
    }
}

impl ArtStorm {
    pub(crate) fn toggle_breakpoint_at(&mut self, line: usize, cx: &mut Context<Self>) {
        let Some(tab) = self.tab().filter(|tab| supported(&tab.file.path)) else {
            return;
        };
        let point = Breakpoint {
            path: tab.file.path.clone(),
            line,
        };
        if !self.debugger.breakpoints.remove(&point) {
            self.debugger.breakpoints.insert(point);
        }
        self.debugger.send(Action::Breakpoints {
            points: self.debugger.breakpoints.iter().cloned().collect(),
        });
        cx.notify();
    }

    pub(crate) fn start_debugger(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.bottom_tool != Some(BottomTool::Debugger) {
            self.toggle_bottom_tool(BottomTool::Debugger, window, cx);
        }
        if self.debugger.session.is_some() {
            return;
        }
        let Some(tab) = self.tab().filter(|tab| supported(&tab.file.path)) else {
            self.debugger.label = None;
            self.debugger.status = "Откройте файл TypeScript или JavaScript для отладки".into();
            cx.notify();
            return;
        };
        let entry = tab.file.path.clone();
        let root = self
            .root
            .as_ref()
            .filter(|root| entry.starts_with(root))
            .cloned()
            .or_else(|| entry.parent().map(Path::to_owned))
            .unwrap();
        self.launch_debugger(
            Launch {
                entry,
                root,
                cwd: None,
                args: Vec::new(),
                env: BTreeMap::new(),
            },
            None,
            window,
            cx,
        );
    }

    pub(crate) fn debug_configuration(
        &mut self,
        config: NodeConfiguration,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.bottom_tool != Some(BottomTool::Debugger) {
            self.toggle_bottom_tool(BottomTool::Debugger, window, cx);
        }
        if self.debugger.session.is_some() {
            self.report(
                "Остановите текущую отладку перед запуском другой конфигурации",
                cx,
            );
            return;
        }
        let Some(root) = &self.root else { return };
        let name = config.name.clone();
        self.launch_debugger(Launch::configured(root, config), Some(name), window, cx);
    }

    fn launch_debugger(
        &mut self,
        launch: Launch,
        label: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.debugger.label = label;
        self.debugger.output.clear();
        self.debugger.show_output = false;
        if self.buffers.iter().any(|tab| {
            (tab.file.path == launch.entry
                || cfg!(windows)
                    && tab
                        .file
                        .path
                        .as_os_str()
                        .eq_ignore_ascii_case(launch.entry.as_os_str()))
                && (tab.file.dirty() || tab.saving)
        }) {
            self.debugger.status = format!(
                "Сохраните {} перед запуском отладки",
                crate::project::basename(&launch.entry)
            );
            cx.notify();
            return;
        }
        let points = self.debugger.breakpoints.iter().cloned().collect();
        let (send, commands) = mpsc::channel();
        let (events, receive) = async_channel::bounded(256);
        let token = Arc::new(());
        self.debugger.session = Some(Session {
            token: token.clone(),
            commands: send,
            root: launch.root.clone(),
        });
        self.debugger.verified.clear();
        self.debugger.clear_pause();
        self.debugger.status = "Запуск Node.js…".into();
        self.debugger.stopping = false;
        let executor = cx.background_executor().clone();
        executor
            .clone()
            .spawn(runner::execute(launch, points, commands, events, executor))
            .detach();
        cx.spawn_in(window, async move |view, cx| {
            while let Ok(event) = receive.recv().await {
                let keep = view
                    .update_in(cx, |view, window, cx| {
                        if view
                            .debugger
                            .session
                            .as_ref()
                            .is_none_or(|session| !Arc::ptr_eq(&session.token, &token))
                        {
                            return false;
                        }
                        view.debug_event(event, window, cx);
                        cx.notify();
                        view.debugger.session.is_some()
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    fn debug_event(&mut self, event: Event, window: &Window, cx: &mut Context<Self>) {
        let debug = &mut self.debugger;
        match event {
            Event::Ready => debug.status = "Выполняется".into(),
            Event::Verified { points } => debug.verified = points.into_iter().collect(),
            Event::Paused { pause, frames } => {
                if debug.stopping {
                    return;
                }
                debug.pause = Some(pause);
                debug.frames = frames;
                debug.busy = false;
                debug.show_output = false;
                debug.status = "На паузе".into();
                let root = &debug.session.as_ref().unwrap().root;
                let index = debug
                    .frames
                    .iter()
                    .position(|frame| {
                        frame.path.as_ref().is_some_and(|path| {
                            path.strip_prefix(root).is_ok_and(|relative| {
                                !relative.iter().any(|part| part == "node_modules")
                            })
                        })
                    })
                    .unwrap_or(0);
                self.select_debug_frame(index, window, cx);
            }
            Event::Resumed => {
                debug.clear_pause();
                debug.status = "Выполняется".into();
            }
            Event::Variables {
                pause,
                frame,
                items,
            } if debug.pause == Some(pause) && debug.frame == frame => {
                debug.variables = items;
            }
            Event::Variables { .. } => {}
            Event::Note { text } => {
                debug.busy = false;
                debug.status = text;
            }
            Event::Output(text) => {
                debug.output.push_str(&text);
                let start = debug
                    .output
                    .floor_char_boundary(debug.output.len().saturating_sub(64 * 1024));
                if start > 0 {
                    debug.output.drain(..start);
                }
            }
            Event::Finished(status) => {
                debug.session = None;
                debug.verified.clear();
                debug.clear_pause();
                debug.status = status;
                debug.show_output = !debug.output.is_empty();
                debug.stopping = false;
            }
        }
    }

    fn select_debug_frame(&mut self, index: usize, window: &Window, cx: &mut Context<Self>) {
        let debug = &mut self.debugger;
        let Some(pause) = debug.pause else { return };
        let Some(frame) = debug.frames.get(index).cloned() else {
            return;
        };
        debug.frame = index;
        debug.variables.clear();
        debug.send(Action::Variables {
            pause,
            frame: index,
        });
        if let (Some(path), Some(line)) = (frame.path, frame.line) {
            self.open_file(
                path,
                Some(FileTarget::LineColumn {
                    line,
                    column: frame.column.unwrap_or(1),
                }),
                window,
                cx,
            );
        }
        cx.notify();
    }

    pub(crate) fn continue_debugger(&mut self, cx: &mut Context<Self>) {
        self.debug_step(Action::Continue, cx);
    }

    fn debug_step(&mut self, action: Action, cx: &mut Context<Self>) {
        if self.debugger.pause.is_some() && !self.debugger.busy && !self.debugger.stopping {
            self.debugger.busy = true;
            self.debugger.send(action);
            cx.notify();
        }
    }

    pub(crate) fn stop_debugger(&mut self, cx: &mut Context<Self>) {
        if !self.debugger.running() {
            return;
        }
        self.debugger.stopping = true;
        self.debugger.send(Action::Stop);
        self.debugger.status = "Остановка…".into();
        cx.notify();
    }

    pub(crate) fn debugger_panel(&self, theme: Palette, cx: &mut Context<Self>) -> Div {
        let debug = &self.debugger;
        let frames = debug.frames.iter().enumerate().map(|(index, frame)| {
            let detail = frame.path.as_deref().map_or_else(
                || "Node.js".into(),
                |path| {
                    format!(
                        "{}:{}",
                        crate::project::basename(path),
                        frame.line.unwrap_or(1)
                    )
                },
            );
            div()
                .id(("debug-frame", index))
                .flex()
                .items_center()
                .gap_2()
                .px_2()
                .h(px(26.))
                .cursor_pointer()
                .when(index == debug.frame, |row| row.bg(theme.selection))
                .hover(move |style| style.bg(theme.hover))
                .child(div().truncate().child(frame.name.clone()))
                .child(div().truncate().text_color(theme.muted).child(detail))
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.select_debug_frame(index, window, cx)
                }))
        });

        let phase = if debug.status.is_empty() {
            "Поставьте точку останова и запустите текущий файл"
        } else {
            debug.status.as_str()
        };
        div()
            .flex()
            .flex_col()
            .flex_none()
            .h(relative(0.39))
            .overflow_hidden()
            .border_t_1()
            .border_color(theme.border)
            .bg(theme.panel)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .min_h(px(33.))
                    .flex_none()
                    .child(
                        div()
                            .px_1()
                            .font_weight(FontWeight::SEMIBOLD)
                            .max_w(px(210.))
                            .truncate()
                            .child(debug.label.as_ref().map_or_else(
                                || "Node.js".to_owned(),
                                |name| format!("Node.js · {name}"),
                            )),
                    )
                    .when(debug.session.is_none(), |bar| {
                        bar.child(
                            button("debug-run", "▶ Отладить файл", "", theme)
                                .bg(theme.selection)
                                .on_click(cx.listener(|view, _, window, cx| {
                                    view.command(Command::StartDebugger, window, cx)
                                })),
                        )
                    })
                    .when(
                        debug.pause.is_some() && !debug.busy && !debug.stopping,
                        |bar| {
                            bar.child(
                                button("debug-resume", "▶ Продолжить", "", theme).on_click(
                                    cx.listener(|view, _, _, cx| view.continue_debugger(cx)),
                                ),
                            )
                            .child(button("debug-step-over", "Шаг", "", theme).on_click(
                                cx.listener(|view, _, _, cx| view.debug_step(Action::StepOver, cx)),
                            ))
                            .child(button("debug-step-into", "Войти", "", theme).on_click(
                                cx.listener(|view, _, _, cx| view.debug_step(Action::StepInto, cx)),
                            ))
                            .child(
                                button("debug-step-out", "Выйти", "", theme).on_click(cx.listener(
                                    |view, _, _, cx| view.debug_step(Action::StepOut, cx),
                                )),
                            )
                        },
                    )
                    .when(debug.session.is_some() && !debug.stopping, |bar| {
                        bar.child(
                            button("debug-stop", "■ Остановить", "", theme)
                                .on_click(cx.listener(|view, _, _, cx| view.stop_debugger(cx))),
                        )
                    })
                    .child(div().flex_1())
                    .child(
                        button("debug-hide", "Скрыть", "", theme).on_click(cx.listener(
                            |view, _, window, cx| view.command(Command::Debugger, window, cx),
                        )),
                    ),
            )
            .child(
                div()
                    .px_3()
                    .pb_1()
                    .flex_none()
                    .border_b_1()
                    .border_color(theme.border)
                    .text_color(theme.muted)
                    .truncate()
                    .child(phase.to_owned()),
            )
            .child(
                div()
                    .flex()
                    .min_h_0()
                    .flex_1()
                    .child(
                        div()
                            .id("debug-frames")
                            .w(relative(0.42))
                            .min_w(px(130.))
                            .border_r_1()
                            .border_color(theme.border)
                            .overflow_y_scroll()
                            .child(
                                div()
                                    .px_2()
                                    .py_1()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Стек вызовов"),
                            )
                            .children(frames),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .child(
                                div()
                                    .flex()
                                    .flex_none()
                                    .items_center()
                                    .gap_1()
                                    .px_1()
                                    .child(
                                        button("debug-vars-tab", "Переменные", "", theme)
                                            .when(!debug.show_output, |tab| tab.bg(theme.selection))
                                            .on_click(cx.listener(|view, _, _, cx| {
                                                view.debugger.show_output = false;
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        button("debug-output-tab", "Вывод", "", theme)
                                            .when(debug.show_output, |tab| tab.bg(theme.selection))
                                            .on_click(cx.listener(|view, _, _, cx| {
                                                view.debugger.show_output = true;
                                                cx.notify();
                                            })),
                                    ),
                            )
                            .child(
                                div()
                                    .id("debug-details")
                                    .flex_1()
                                    .min_h_0()
                                    .overflow_y_scroll()
                                    .px_2()
                                    .when(debug.show_output, |details| {
                                        details.child(debug.output.clone())
                                    })
                                    .when(!debug.show_output, |details| {
                                        details.children(debug.variables.iter().map(|var| {
                                            let scope = match var.scope.as_str() {
                                                "module" => "модуль",
                                                "closure" => "замыкание",
                                                _ => "локальная",
                                            };
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap_2()
                                                .min_h(px(24.))
                                                .child(
                                                    div()
                                                        .flex_none()
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .child(var.name.clone()),
                                                )
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .truncate()
                                                        .child(var.value.clone()),
                                                )
                                                .child(
                                                    div()
                                                        .flex_none()
                                                        .text_color(theme.muted)
                                                        .child(scope),
                                                )
                                        }))
                                    }),
                            ),
                    ),
            )
    }
}
