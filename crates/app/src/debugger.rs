mod breakpoints;
mod runner;

pub(crate) use breakpoints::Breakpoints;

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
};

use gpui::{Context, Div, FontWeight, Window, div, prelude::*, px, relative};
use serde::{Deserialize, Serialize};

use crate::{
    ArtStorm, PickerMode,
    editor::Command,
    project::FileTarget,
    run_config::{NodeConfiguration, RunEnvironment},
    runs::{Phase, Process},
    testing::{DebugTest, Framework},
    ui::{BottomTool, Palette, button},
};
use runner::{Action, Event, Frame, Variable};

pub(crate) fn typescript(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|ext| ext.to_str()),
        Some("ts" | "mts" | "cts" | "tsx")
    )
}

pub(crate) fn supports_breakpoint(path: &Path) -> bool {
    // A project test runner may transform JSX even though plain Node cannot launch it.
    supported(path) || path.extension().is_some_and(|ext| ext == "jsx")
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

#[derive(Clone)]
struct Launch {
    entry: PathBuf,
    root: PathBuf,
    cwd: Option<PathBuf>,
    args: Vec<String>,
    env: RunEnvironment,
    test: Option<(Framework, PathBuf)>,
}

impl Launch {
    fn source(&self) -> &Path {
        self.test.as_ref().map_or(&self.entry, |(_, file)| file)
    }

    fn configured(root: &Path, config: NodeConfiguration) -> Self {
        Self {
            env: config.environment(root),
            entry: root.join(config.entry),
            root: root.to_owned(),
            cwd: Some(root.join(config.cwd)),
            args: config.args,
            test: None,
        }
    }
}

pub(crate) fn inspector_port(input: &str) -> Option<u16> {
    let value = input.trim();
    if !value.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    value.parse::<u16>().ok().filter(|port| *port != 0)
}

#[derive(Clone)]
enum Target {
    Launch(Launch),
    Attach(u16),
}

struct Session {
    token: Arc<()>,
    commands: mpsc::Sender<Action>,
    root: Option<PathBuf>,
    attached: bool,
    ready: bool,
}

#[derive(Default)]
pub(crate) struct Debugger {
    verified: BTreeSet<Breakpoint>,
    session: Option<Session>,
    target: Option<Target>,
    root: Option<PathBuf>,
    output_scroll: gpui::ScrollHandle,
    restart: bool,
    failed: bool,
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
    pub(crate) fn is_attach_target(&self) -> bool {
        matches!(self.target, Some(Target::Attach(_)))
    }

    pub(crate) fn phase(&self) -> Phase {
        match &self.session {
            None if self.failed => Phase::Failed,
            None => Phase::Finished,
            Some(_) if self.stopping => Phase::Stopping,
            Some(_) if self.pause.is_some() => Phase::Paused,
            Some(session) if !session.ready => Phase::Starting,
            Some(_) => Phase::Running,
        }
    }

    pub(crate) fn status(&self) -> &str {
        &self.status
    }

    pub(crate) fn stop(&mut self, restart: bool) {
        if !self.running() {
            return;
        }
        self.stopping = true;
        self.restart = restart;
        self.send(Action::Stop);
        self.status = if self.attached() {
            "Отключение…"
        } else if restart {
            "Перезапуск…"
        } else {
            "Остановка…"
        }
        .into();
    }

    pub(crate) fn output_panel(&self, id: usize, theme: Palette) -> gpui::Stateful<Div> {
        let empty = self.output.is_empty();
        let scroll = &self.output_scroll;
        if scroll.offset().y + scroll.max_offset().y <= px(1.) {
            scroll.scroll_to_bottom();
        }
        div()
            .id(("run-output", id))
            .flex_1()
            .min_h_0()
            .px_2()
            .pb_2()
            .overflow_y_scroll()
            .track_scroll(scroll)
            .font_family(crate::editor::code_font())
            .text_color(if empty { theme.muted } else { theme.text })
            .child(if !empty {
                self.output.clone()
            } else if self.is_attach_target() {
                "Вывод остаётся в терминале внешнего процесса".into()
            } else {
                "Вывод пока пуст".into()
            })
    }

    pub fn attached(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| session.attached)
    }

    pub fn running(&self) -> bool {
        self.session.is_some() && !self.stopping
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
        let Some(tab) = self.tab().filter(|tab| supports_breakpoint(&tab.file.path)) else {
            return;
        };
        let point = Breakpoint {
            path: tab.file.path.clone(),
            line,
        };
        self.breakpoints.toggle(point.clone(), cx);
        for debug in self.runs.debuggers_mut() {
            let Some(session) = &mut debug.session else {
                continue;
            };
            if session.root.is_none() {
                session.root = point.path.parent().map(Path::to_owned);
            }
            if let Some(root) = &session.root {
                let _ = session.commands.send(Action::Breakpoints {
                    points: self.breakpoints.for_root(root),
                });
            }
        }
        cx.notify();
    }

    pub(crate) fn open_attach_debugger(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_picker(PickerMode::AttachDebugger, window, cx);
        let query = &mut self.picker.as_mut().unwrap().query;
        *query = editor_core::Document::new(&self.runs.last_port.unwrap_or(9229).to_string());
        query.select(editor_core::Selection {
            anchor: 0,
            head: query.len(),
        });
    }

    pub(crate) fn submit_attach_debugger(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_input_composition(window, cx);
        let Some(picker) = self
            .picker
            .as_ref()
            .filter(|p| p.mode == PickerMode::AttachDebugger)
        else {
            return;
        };
        let Some(port) = inspector_port(&picker.query.snapshot().text()) else {
            return;
        };
        self.close_picker(window, cx);
        if self.bottom_tool != Some(BottomTool::Debugger) {
            self.toggle_bottom_tool(BottomTool::Debugger, window, cx);
        }
        let root = self
            .root
            .clone()
            .or_else(|| self.tab()?.file.path.parent().map(Path::to_owned));
        self.runs.last_port = Some(port);
        self.new_debugger(
            Target::Attach(port),
            root,
            format!("Node.js · 127.0.0.1:{port}"),
            None,
            window,
            cx,
        );
    }

    pub(crate) fn start_debugger(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.bottom_tool != Some(BottomTool::Debugger) {
            self.toggle_bottom_tool(BottomTool::Debugger, window, cx);
        }
        let Some(tab) = self.tab().filter(|tab| supported(&tab.file.path)) else {
            self.report("Откройте файл TypeScript или JavaScript для отладки", cx);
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
                env: RunEnvironment::default(),
                test: None,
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
        let Some(root) = &self.root else { return };
        let name = config.name.clone();
        self.launch_debugger(Launch::configured(root, config), Some(name), window, cx);
    }

    pub(crate) fn debug_test(
        &mut self,
        root: PathBuf,
        test: DebugTest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.bottom_tool != Some(BottomTool::Debugger) {
            self.toggle_bottom_tool(BottomTool::Debugger, window, cx);
        }
        let title = format!("{} · {}", test.framework.label(), test.name);
        let launch = Launch {
            args: test.args(),
            root: root.clone(),
            entry: test.entry,
            cwd: Some(test.package),
            test: Some((test.framework, test.file)),
            env: RunEnvironment::default(),
        };
        self.new_debugger(Target::Launch(launch), Some(root), title, None, window, cx);
    }

    fn launch_debugger(
        &mut self,
        launch: Launch,
        label: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let root = launch.root.clone();
        let entry = launch
            .entry
            .strip_prefix(&root)
            .unwrap_or(&launch.entry)
            .display()
            .to_string();
        let title = format!("Node.js · {entry}");
        self.new_debugger(Target::Launch(launch), Some(root), title, label, window, cx);
    }

    fn new_debugger(
        &mut self,
        target: Target,
        root: Option<PathBuf>,
        title: String,
        config: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let debug = Debugger {
            target: Some(target),
            root,
            label: Some(
                config
                    .clone()
                    .unwrap_or_else(|| title.trim_start_matches("Node.js · ").to_owned()),
            ),
            ..Default::default()
        };
        let id = self
            .runs
            .add(title, config, Process::Node(Box::new(debug)), cx);
        self.restart_debugger(id, window, cx);
    }

    pub(crate) fn show_debugger(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.runs.node != Some(id) {
            return;
        }
        if self.bottom_tool != Some(BottomTool::Debugger) {
            self.toggle_bottom_tool(BottomTool::Debugger, window, cx);
        }
        if self.runs.debugger().pause.is_some() {
            self.select_debug_frame(self.runs.debugger().frame, window, cx);
        }
    }

    pub(crate) fn restart_debugger(
        &mut self,
        id: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(debug) = self.runs.get(id).and_then(|run| run.debug()) else {
            return;
        };
        let Some(target) = debug.target.clone() else {
            return;
        };
        let root = debug.root.clone();
        let error = match &target {
            Target::Launch(launch) if self.buffers.iter().any(|tab| {
                (tab.file.path == launch.source()
                    || cfg!(windows) && tab.file.path.as_os_str().eq_ignore_ascii_case(launch.source().as_os_str()))
                && (tab.file.dirty() || tab.saving)
            }) => Some(format!("Сохраните {} перед запуском отладки", crate::project::basename(launch.source()))),
            Target::Attach(port) if self.runs.debuggers().any(|other|
                !std::ptr::eq(other,debug) && other.session.is_some() &&
                    matches!(other.target, Some(Target::Attach(other_port)) if other_port == *port)
            ) => Some(format!("Отладчик уже подключён к порту {port}")),
            _ => None,
        };
        let debug = self.runs.debug_mut(id).unwrap();
        if let Some(message) = error {
            if debug.session.is_none() {
                debug.failed = true;
                debug.status = message.clone();
            }
            self.report(message, cx);
            return;
        }
        if debug.session.is_some() {
            // Wait for the worker to release the child and its ports before relaunching.
            debug.stop(true);
            cx.notify();
            return;
        }
        let attached = matches!(target, Target::Attach(_));
        let points = root
            .as_deref()
            .map(|root| self.breakpoints.for_root(root))
            .unwrap_or_default();
        let (send, commands) = mpsc::channel();
        let (events, receive) = async_channel::bounded(256);
        let token = Arc::new(());
        debug.session = Some(Session {
            token: token.clone(),
            commands: send,
            root,
            attached,
            ready: false,
        });
        debug.verified.clear();
        debug.clear_pause();
        debug.status = if attached {
            "Подключение к Node.js…"
        } else {
            "Запуск Node.js…"
        }
        .into();
        debug.output.clear();
        debug.output_scroll = Default::default();
        debug.show_output = false;
        debug.stopping = false;
        debug.failed = false;
        debug.restart = false;
        let executor = cx.background_executor().clone();
        let worker = self.run_workers.clone();
        executor
            .clone()
            .spawn(async move {
                runner::execute(target, points, commands, events, executor).await;
                drop(worker);
            })
            .detach();
        cx.spawn_in(window, async move |view, cx| {
            while let Ok(event) = receive.recv().await {
                let keep = view
                    .update_in(cx, |view, window, cx| {
                        let Some(debug) = view.runs.debug_mut(id) else {
                            return false;
                        };
                        if debug
                            .session
                            .as_ref()
                            .is_none_or(|session| !Arc::ptr_eq(&session.token, &token))
                        {
                            return false;
                        }
                        let finished = matches!(&event, Event::Finished { .. });
                        let restart = finished && debug.restart;
                        view.debug_event(id, event, window, cx);
                        if restart {
                            view.restart_debugger(id, window, cx);
                        }
                        cx.notify();
                        !finished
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

    fn debug_event(&mut self, id: usize, event: Event, window: &Window, cx: &mut Context<Self>) {
        let foreground =
            self.runs.node == Some(id) && self.bottom_tool == Some(BottomTool::Debugger);
        let debug = self.runs.debug_mut(id).unwrap();
        match event {
            Event::Ready => {
                if let Some(session) = &mut debug.session {
                    session.ready = true;
                }
                if debug.pause.is_none() && !debug.stopping {
                    debug.status = "Выполняется".into();
                }
            }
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
                            root.as_ref().is_none_or(|root| path.starts_with(root))
                                && !path.iter().any(|part| part == "node_modules")
                        })
                    })
                    .unwrap_or(0);
                debug.frame = index;
                if foreground {
                    self.select_debug_frame(index, window, cx);
                } else {
                    debug.send(Action::Variables {
                        pause,
                        frame: index,
                    });
                }
            }
            Event::Resumed => {
                debug.clear_pause();
                if !debug.stopping {
                    debug.status = "Выполняется".into();
                }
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
            Event::Finished {
                message: status,
                failed,
            } => {
                debug.failed = failed;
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
        let debug = self.runs.current_debug_mut();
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
        let debug = self.runs.current_debug_mut();
        if debug.pause.is_some() && !debug.busy && !debug.stopping {
            debug.busy = true;
            debug.send(action);
            cx.notify();
        }
    }

    pub(crate) fn stop_debugger(&mut self, cx: &mut Context<Self>) {
        self.runs.current_debug_mut().stop(false);
        cx.notify();
    }

    pub(crate) fn debugger_panel(&self, theme: Palette, cx: &mut Context<Self>) -> Div {
        let debug = self.runs.debugger();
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
            "Запустите текущий файл или подключитесь к Node.js с включённым Inspector"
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
                        .child(
                            button("debug-attach", "Подключиться к процессу…", "", theme).on_click(
                                cx.listener(|view, _, window, cx| {
                                    view.command(Command::AttachDebugger, window, cx)
                                }),
                            ),
                        )
                    })
                    .when(
                        debug.attached()
                            && debug.session.as_ref().is_some_and(|s| s.ready)
                            && debug.pause.is_none()
                            && !debug.stopping,
                        |bar| {
                            bar.child(button("debug-pause", "Пауза", "", theme).on_click(
                                cx.listener(|view, _, _, _| {
                                    view.runs.debugger().send(Action::Pause)
                                }),
                            ))
                        },
                    )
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
                            button(
                                "debug-stop",
                                if debug.attached() {
                                    "Отключиться"
                                } else {
                                    "■ Остановить"
                                },
                                "",
                                theme,
                            )
                            .on_click(cx.listener(|view, _, _, cx| view.stop_debugger(cx))),
                        )
                    })
                    .child(div().flex_1())
                    .when_some(self.runs.node, |bar, id| {
                        bar.child(button("debug-runs", "Запуски", "", theme).on_click(
                            cx.listener(move |view, _, window, cx| view.show_run(id, window, cx)),
                        ))
                    })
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
                                                view.runs.current_debug_mut().show_output = false;
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        button("debug-output-tab", "Вывод", "", theme)
                                            .when(debug.show_output, |tab| tab.bg(theme.selection))
                                            .on_click(cx.listener(|view, _, _, cx| {
                                                view.runs.current_debug_mut().show_output = true;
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

#[cfg(test)]
mod tests {
    use super::inspector_port;

    #[test]
    fn only_accepts_a_local_inspector_port() {
        for (text, port) in [(" 9229 ", 9229), ("1", 1), ("65535", 65535)] {
            assert_eq!(inspector_port(text), Some(port));
        }
        for text in [
            "",
            "0",
            "65536",
            "-1",
            "+1",
            "localhost:9229",
            "ws://example.com:9229",
        ] {
            assert_eq!(inspector_port(text), None);
        }
    }
}
