use gpui::{
    App, Context, Div, Entity, FontWeight, Hsla, ScrollHandle, Window, div, prelude::*, px,
    relative,
};

use crate::{
    ArtStorm,
    debugger::Debugger,
    editor::Command,
    run_config::Configuration,
    terminal::Terminal,
    ui::{BottomTool, Palette, button},
};

pub(crate) fn exit_message(code: impl std::fmt::Display, success: bool) -> String {
    let result = if success {
        "Готово"
    } else {
        "Ошибка"
    };
    format!("{result} · код {code}")
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Phase {
    Starting,
    Running,
    Paused,
    Stopping,
    Finished,
    Failed,
}

impl Phase {
    fn active(self) -> bool {
        !matches!(self, Self::Finished | Self::Failed)
    }

    pub fn can_stop(self) -> bool {
        self.active() && self != Self::Stopping
    }

    fn color(self, theme: Palette) -> Hsla {
        match self {
            Self::Starting | Self::Paused | Self::Stopping => theme.warning,
            Self::Running => theme.syntax(editor_language::HighlightKind::String),
            Self::Finished => theme.muted,
            Self::Failed => theme.error,
        }
    }
}

pub(crate) enum Process {
    Npm(Entity<Terminal>),
    Node(Box<Debugger>),
}

pub(crate) struct Run {
    pub id: usize,
    title: String,
    config: Option<String>,
    process: Process,
}

impl Run {
    pub fn terminal(&self) -> Option<&Entity<Terminal>> {
        match &self.process {
            Process::Npm(terminal) => Some(terminal),
            _ => None,
        }
    }

    pub fn debug(&self) -> Option<&Debugger> {
        match &self.process {
            Process::Node(debug) => Some(debug),
            _ => None,
        }
    }

    fn debug_mut(&mut self) -> Option<&mut Debugger> {
        match &mut self.process {
            Process::Node(debug) => Some(debug),
            _ => None,
        }
    }

    pub fn phase(&self, cx: &App) -> Phase {
        match &self.process {
            Process::Npm(terminal) => terminal.read(cx).phase(),
            Process::Node(debug) => debug.phase(),
        }
    }

    fn status(&self, cx: &App) -> (Phase, String) {
        match &self.process {
            Process::Npm(terminal) => terminal.read(cx).status(),
            Process::Node(debug) => (debug.phase(), debug.status().to_owned()),
        }
    }
}

#[derive(Default)]
pub(crate) struct Runs {
    entries: Vec<Run>,
    next_id: usize,
    selected: Option<usize>,
    pub node: Option<usize>,
    pub last_port: Option<u16>,
    pub npm: Option<usize>,
    idle: Debugger,
    scroll: ScrollHandle,
}

impl Runs {
    pub fn get(&self, id: usize) -> Option<&Run> {
        self.entries.iter().find(|r| r.id == id)
    }

    pub fn selected(&self) -> Option<&Run> {
        self.get(self.selected?)
    }

    pub fn debugger(&self) -> &Debugger {
        self.node
            .and_then(|id| self.get(id)?.debug())
            .unwrap_or(&self.idle)
    }

    pub fn debug_mut(&mut self, id: usize) -> Option<&mut Debugger> {
        self.entries.iter_mut().find(|r| r.id == id)?.debug_mut()
    }

    pub fn current_debug_mut(&mut self) -> &mut Debugger {
        self.entries
            .iter_mut()
            .find(|r| Some(r.id) == self.node)
            .and_then(Run::debug_mut)
            .unwrap_or(&mut self.idle)
    }

    pub fn debuggers_mut(&mut self) -> impl Iterator<Item = &mut Debugger> {
        self.entries.iter_mut().filter_map(Run::debug_mut)
    }

    pub fn debuggers(&self) -> impl Iterator<Item = &Debugger> {
        self.entries.iter().filter_map(Run::debug)
    }

    pub fn active_count(&self, cx: &App) -> usize {
        self.entries.iter().filter(|r| r.phase(cx).active()).count()
    }

    pub fn toolbar_target(&self, config: Option<&Configuration>) -> Option<&Run> {
        let Some(config) = config else {
            return self.get(self.npm?);
        };
        let matches = |run: &&Run| {
            run.config.as_deref() == Some(config.name())
                && run.debug().is_some() == matches!(config, Configuration::Node(_))
        };
        self.selected()
            .filter(matches)
            .or_else(|| self.entries.iter().rev().find(matches))
    }

    pub fn neighbor(&self, direction: isize) -> Option<usize> {
        let index = self
            .entries
            .iter()
            .position(|run| Some(run.id) == self.selected)?;
        // The list shows the most recently created run first.
        let next = (index as isize - direction).rem_euclid(self.entries.len() as isize);
        Some(self.entries[next as usize].id)
    }

    fn select(&mut self, id: usize) {
        let Some(index) = self.entries.iter().rev().position(|r| r.id == id) else {
            return;
        };
        self.selected = Some(id);
        if self.get(id).unwrap().debug().is_some() {
            self.node = Some(id);
        } else {
            self.npm = Some(id);
        }
        self.scroll.scroll_to_item(index);
    }

    pub fn add(
        &mut self,
        title: String,
        config: Option<String>,
        process: Process,
        cx: &App,
    ) -> usize {
        // A completed PTY still owns scrollback and a worker waiting for restart.
        // Never evict a live process, even when there are many simultaneous runs.
        let finished = self
            .entries
            .iter()
            .rev()
            .filter(|r| !r.phase(cx).active())
            .skip(20)
            .map(|r| r.id)
            .collect::<Vec<_>>();
        for id in finished {
            self.remove(id);
        }
        self.next_id += 1;
        let id = self.next_id;
        self.entries.push(Run {
            id,
            title,
            config,
            process,
        });
        self.select(id);
        id
    }

    fn remove(&mut self, id: usize) {
        self.entries.retain(|r| r.id != id);
        if self.node == Some(id) {
            self.node = self
                .entries
                .iter()
                .rev()
                .find(|r| r.debug().is_some())
                .map(|r| r.id);
        }
        if self.npm == Some(id) {
            self.npm = self
                .entries
                .iter()
                .rev()
                .find(|r| r.terminal().is_some())
                .map(|r| r.id);
        }
        if self.selected == Some(id) {
            self.selected = self.entries.last().map(|r| r.id);
        }
    }
}

impl ArtStorm {
    pub(crate) fn toggle_runs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.bottom_tool != Some(BottomTool::Runs)
            && let Some(id) = self.runs.selected
        {
            self.show_run(id, window, cx);
        } else {
            self.toggle_bottom_tool(BottomTool::Runs, window, cx);
        }
    }

    pub(crate) fn show_run(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(run) = self.runs.get(id) else { return };
        let focus = run.terminal().map(|t| t.read(cx).focus_handle());
        self.runs.select(id);
        self.bottom_tool = Some(BottomTool::Runs);
        if let Some(focus) = focus {
            self.focus_terminal(&focus, window, cx);
        } else {
            self.focus.focus(window, cx);
            cx.notify();
        }
    }

    fn close_run(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.runs.get(id).is_none_or(|run| run.phase(cx).active()) {
            return;
        }
        self.runs.remove(id);
        if let Some(id) = self.runs.selected {
            self.show_run(id, window, cx);
        } else {
            self.focus.focus(window, cx);
            cx.notify();
        }
    }

    pub(crate) fn stop_run(&mut self, id: usize, cx: &mut Context<Self>) {
        let Some(run) = self.runs.get(id) else { return };
        if !run.phase(cx).can_stop() {
            return;
        }
        match &run.process {
            Process::Npm(t) => t.read(cx).stop(),
            Process::Node(_) => self.runs.debug_mut(id).unwrap().stop(false),
        }
        cx.notify();
    }

    pub(crate) fn restart_run(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(run) = self.runs.get(id) else { return };
        if run.phase(cx) == Phase::Stopping {
            return;
        }
        match &run.process {
            Process::Npm(t) => t.read(cx).restart(),
            Process::Node(_) => self.restart_debugger(id, window, cx),
        }
        self.show_run(id, window, cx);
    }

    pub(crate) fn npm_script_running(&self, cx: &Context<Self>) -> bool {
        self.runs
            .npm
            .and_then(|id| self.runs.get(id))
            .is_some_and(|run| run.phase(cx).can_stop())
    }

    pub(crate) fn stop_npm_script(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.runs.npm {
            self.stop_run(id, cx);
        }
    }

    pub(crate) fn restart_npm_script(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.runs.npm {
            self.restart_run(id, window, cx);
        }
    }

    pub(crate) fn runs_panel(&self, theme: Palette, cx: &mut Context<Self>) -> Div {
        let count = self.runs.active_count(cx);
        let selected = self.runs.selected();
        let panel = div()
            .flex()
            .flex_col()
            .flex_none()
            .h(relative(0.39))
            .border_t_1()
            .border_color(theme.border)
            .bg(theme.panel)
            .overflow_hidden();
        let mut header = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .px_2()
            .min_h(px(34.))
            .border_b_1()
            .border_color(theme.border)
            .flex_wrap()
            .child(
                div()
                    .px_1()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Запуски"),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(theme.muted)
                    .child(format!("Активно · {count}")),
            )
            .child(div().flex_1().min_w_0());
        if let Some(run) = selected {
            let id = run.id;
            let phase = run.phase(cx);
            let attached = run.debug().is_some_and(Debugger::is_attach_target);
            header = header
                .when(run.debug().is_some(), |bar| {
                    bar.child(button("open-run-debug", "Отладка", "", theme).on_click(
                        cx.listener(move |view, _, window, cx| view.show_debugger(id, window, cx)),
                    ))
                })
                .when(phase.can_stop(), |bar| {
                    bar.child(
                        button(
                            "stop-run",
                            if attached {
                                "Отключиться"
                            } else {
                                "■ Остановить"
                            },
                            "",
                            theme,
                        )
                        .text_color(theme.error)
                        .on_click(cx.listener(move |view, _, _, cx| view.stop_run(id, cx))),
                    )
                })
                .when(phase != Phase::Stopping, |bar| {
                    bar.child(
                        button(
                            "restart-run",
                            if attached {
                                "Подключиться снова"
                            } else {
                                "↻ Перезапустить"
                            },
                            "",
                            theme,
                        )
                        .bg(theme.selection)
                        .text_color(theme.accent)
                        .on_click(
                            cx.listener(move |view, _, window, cx| {
                                view.restart_run(id, window, cx)
                            }),
                        ),
                    )
                })
                .when(!phase.active(), |bar| {
                    bar.child(button("close-run", "Убрать", "", theme).on_click(
                        cx.listener(move |view, _, window, cx| view.close_run(id, window, cx)),
                    ))
                });
        }
        let panel = panel.child(
            header.child(
                button("hide-runs", "Скрыть", "", theme)
                    .on_click(cx.listener(|view, _, window, cx| view.toggle_runs(window, cx))),
            ),
        );
        let Some(selected) = selected else {
            return panel.child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .child("Запусков пока нет")
                    .child(
                        div()
                            .text_color(theme.muted)
                            .child("Запустите конфигурацию Node.js или скрипт npm."),
                    )
                    .when(self.root.is_some(), |empty| {
                        empty.child(
                            button("choose-run", "Выбрать конфигурацию", "", theme)
                                .bg(theme.selection)
                                .on_click(cx.listener(|view, _, window, cx| {
                                    view.command(Command::SelectRunConfiguration, window, cx)
                                })),
                        )
                    }),
            );
        };
        let rows = self
            .runs
            .entries
            .iter()
            .rev()
            .map(|run| {
                let id = run.id;
                let (phase, message) = run.status(cx);
                let name = run.config.as_ref().unwrap_or(&run.title);
                div()
                    .id(("run-row", id))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .h(px(46.))
                    .flex_none()
                    .cursor_pointer()
                    .border_l_2()
                    .border_color(if selected.id == id {
                        theme.accent
                    } else {
                        theme.panel
                    })
                    .when(selected.id == id, |row| row.bg(theme.selection))
                    .hover(move |style| style.bg(theme.hover))
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(phase.color(theme))
                            .child(if phase.active() { "●" } else { "○" }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(div().truncate().child(name.clone()))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(11.))
                                    .text_color(phase.color(theme))
                                    .child(message),
                            ),
                    )
                    .child(
                        div()
                            .text_color(theme.muted)
                            .text_size(px(11.))
                            .child(format!("#{id}")),
                    )
                    .on_click(cx.listener(move |view, _, window, cx| view.show_run(id, window, cx)))
            })
            .collect::<Vec<_>>();
        let (phase, message) = selected.status(cx);
        let details = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .bg(theme.editor)
            .child(
                div()
                    .px_2()
                    .py_1()
                    .flex_none()
                    .text_size(px(12.))
                    .text_color(phase.color(theme))
                    .child(format!("{}  ·  {message}", selected.title)),
            );
        let details = match &selected.process {
            Process::Npm(t) => details.child(Terminal::surface(t.clone(), self, theme, cx)),
            Process::Node(debug) => details.child(debug.output_panel(selected.id, theme)),
        };
        panel.child(
            div()
                .flex()
                .flex_1()
                .min_h_0()
                .child(
                    div()
                        .id("runs-list")
                        .flex_none()
                        .w(relative(0.29))
                        .min_w(px(155.))
                        .max_w(px(290.))
                        .border_r_1()
                        .border_color(theme.border)
                        .overflow_y_scroll()
                        .track_scroll(&self.runs.scroll)
                        .children(rows),
                )
                .child(details),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_survives_duplicate_names_and_gaps_in_run_ids() {
        let config: Configuration =
            serde_json::from_str(r#"{"name":"api","entry":"api.js"}"#).unwrap();
        let mut runs = Runs::default();
        assert_eq!(runs.neighbor(1), None);
        for (id, name) in [(1, "api"), (3, "web"), (4, "api")] {
            runs.entries.push(Run {
                id,
                title: name.into(),
                config: Some(name.into()),
                process: Process::Node(Default::default()),
            });
        }
        runs.select(1);
        assert_eq!(runs.toolbar_target(Some(&config)).unwrap().id, 1);
        assert_eq!(runs.neighbor(1), Some(4));
        assert_eq!(runs.neighbor(-1), Some(3));
        runs.select(3);
        assert_eq!(runs.toolbar_target(Some(&config)).unwrap().id, 4);
        runs.remove(4);
        assert_eq!(runs.selected().unwrap().id, 3);
        assert_eq!(runs.toolbar_target(Some(&config)).unwrap().id, 1);
        runs.remove(3);
        assert_eq!(runs.node, Some(1));
        runs.remove(1);
        assert!(runs.selected().is_none() && runs.node.is_none());
    }

    #[test]
    fn stopping_is_still_active_but_cannot_be_stopped_twice() {
        assert!(Phase::Stopping.active());
        assert!(!Phase::Stopping.can_stop());
        assert!(Phase::Paused.can_stop() && Phase::Starting.can_stop());
        assert!(!Phase::Failed.active() && !Phase::Finished.active());
    }
}
