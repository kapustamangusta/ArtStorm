mod report;
mod runner;

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use gpui::{Context, Div, FontWeight, Hsla, Window, div, prelude::*, px, relative, uniform_list};

use crate::{
    ArtStorm,
    editor::Command,
    project::FileTarget,
    ui::{BottomTool, Palette, button},
};
use report::{Row, Status};
use runner::{Finished, Target};

#[derive(Default)]
pub(crate) struct TestPanel {
    running: Option<Arc<AtomicBool>>,
    result: Option<Finished>,
    target: Option<Target>,
    selected: Option<usize>,
    failed_only: bool,
    show_log: bool,
}

impl Drop for TestPanel {
    fn drop(&mut self) {
        self.stop();
    }
}

impl TestPanel {
    fn stop(&self) {
        if let Some(cancelled) = &self.running {
            cancelled.store(true, Ordering::Release);
        }
    }

    fn rows(&self) -> &[Row] {
        self.result
            .as_ref()
            .and_then(|finished| finished.report.as_ref())
            .map_or(&[], |report| report.rows.as_slice())
    }

    fn select_default(&mut self) {
        self.selected = self
            .rows()
            .iter()
            .position(|row| row.status == Status::Failed && row.name.is_some())
            .or_else(|| {
                self.rows()
                    .iter()
                    .position(|row| row.status == Status::Failed)
            })
            .or_else(|| (!self.failed_only && !self.rows().is_empty()).then_some(0));
    }

    fn summary(&self) -> String {
        if let Some(cancelled) = &self.running {
            return if cancelled.load(Ordering::Acquire) {
                "Остановка…"
            } else {
                "Выполняется…"
            }
            .into();
        }
        let Some(finished) = &self.result else {
            return "Тесты ещё не запускались".into();
        };
        if finished.stopped {
            return "Запуск остановлен".into();
        }
        let Some(report) = &finished.report else {
            return "Сбой запуска".into();
        };
        if report.rows.is_empty() {
            return "Тесты не найдены".into();
        }
        let counts = &report.counts;
        if counts.passed + counts.failed + counts.pending + counts.skipped == 0 && !report.success {
            return "Ошибка сбора тестов".into();
        }
        let mut summary = format!(
            "Пройдено {} · Упало {} · Пропущено {}",
            counts.passed, counts.failed, counts.skipped,
        );
        if counts.pending > 0 {
            summary.push_str(&format!(" · Не завершено {}", counts.pending));
        }
        summary
    }
}

impl ArtStorm {
    pub(crate) fn run_tests(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.start_tests(None, window, cx);
    }

    fn start_tests(&mut self, target: Option<Target>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            return;
        };
        if self.bottom_tool != Some(BottomTool::Tests) {
            self.toggle_bottom_tool(BottomTool::Tests, window, cx);
        }
        if self.tests.running.is_some() {
            return;
        }
        let directory = self
            .tab()
            .and_then(|tab| tab.file.path.parent())
            .filter(|path| path.starts_with(&root))
            .map_or_else(
                || {
                    self.run_configurations
                        .current()
                        .map_or_else(|| root.clone(), |config| root.join(&config.package))
                },
                |path| path.to_owned(),
            );
        let cancelled = Arc::new(AtomicBool::new(false));
        let selection = self
            .tests
            .selected
            .and_then(|index| self.tests.rows().get(index))
            .map(|row| (row.file.clone(), row.name.clone()));
        self.tests.running = Some(cancelled.clone());
        self.tests.result = None;
        self.tests.selected = None;
        self.tests.show_log = false;
        let stop = cancelled.clone();
        let executor = cx.background_executor().clone();
        let work = executor.clone().spawn(async move {
            let target = target
                .unwrap_or_else(|| Target::all(crate::project::node_package(&root, &directory)));
            let outcome = runner::execute(&root, &target, &stop, executor).await;
            (target, outcome)
        });
        cx.spawn_in(window, async move |view, cx| {
            let (target, outcome) = work.await;
            let _ = view.update_in(cx, |view, _, cx| {
                let panel = &mut view.tests;
                if panel
                    .running
                    .as_ref()
                    .is_none_or(|active| !Arc::ptr_eq(active, &cancelled))
                {
                    return;
                }
                panel.running = None;
                panel.target = Some(target);
                panel.show_log = outcome.report.is_none() || outcome.error.is_some();
                panel.result = Some(outcome);
                panel.selected = selection.and_then(|(file, name)| {
                    panel.rows().iter().position(|row| {
                        row.file == file
                            && row.name == name
                            && (!panel.failed_only || row.status == Status::Failed)
                    })
                });
                if panel.selected.is_none() {
                    panel.select_default();
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn rerun_selected_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let panel = &self.tests;
        let Some(row) = panel.selected.and_then(|index| panel.rows().get(index)) else {
            return;
        };
        let Some(target) = &panel.target else { return };
        self.start_tests(
            Some(Target {
                package: target.package.clone(),
                file: Some(row.file.clone()),
                name: row.name.clone(),
            }),
            window,
            cx,
        );
    }

    fn open_test_source(&mut self, window: &Window, cx: &mut Context<Self>) {
        if let Some(source) = self
            .tests
            .selected
            .and_then(|index| self.tests.rows().get(index))
            .and_then(|row| row.location.clone())
        {
            self.open_file(
                source.path,
                Some(FileTarget::LineColumn {
                    line: source.line,
                    column: source.column,
                }),
                window,
                cx,
            );
        }
    }

    pub(crate) fn tests_panel(&self, theme: Palette, cx: &mut Context<Self>) -> Div {
        let panel = &self.tests;
        let entity = cx.entity();
        let indices: Vec<_> = panel
            .rows()
            .iter()
            .enumerate()
            .filter(|(_, row)| !panel.failed_only || row.status == Status::Failed)
            .map(|(index, _)| index)
            .collect();
        let empty = indices.is_empty();
        let results = uniform_list("vitest-results", indices.len(), move |range, _, cx| {
            let view = entity.read(cx);
            range
                .map(|item| {
                    let index = indices[item];
                    let row = &view.tests.rows()[index];
                    let entity = entity.clone();
                    div()
                        .id(("vitest-result", index))
                        .flex()
                        .items_center()
                        .gap_2()
                        .h(px(26.))
                        .pl(px(if row.name.is_some() { 22. } else { 8. }))
                        .pr_2()
                        .cursor_pointer()
                        .aria_label(format!("{} · {}", row.status.label(), row.title))
                        .when(view.tests.selected == Some(index), |line| {
                            line.bg(theme.selection)
                        })
                        .hover(move |style| style.bg(theme.hover))
                        .child(
                            div()
                                .w(px(14.))
                                .flex_none()
                                .text_color(test_color(row.status, theme))
                                .child(match row.status {
                                    Status::Passed => "✓",
                                    Status::Failed => "×",
                                    Status::Skipped => "–",
                                    Status::Pending => "○",
                                }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .when(row.name.is_none(), |label| {
                                    label.font_weight(FontWeight::SEMIBOLD)
                                })
                                .child(row.title.clone()),
                        )
                        .when_some(row.duration, |line, duration| {
                            line.child(
                                div()
                                    .flex_none()
                                    .text_color(theme.muted)
                                    .child(format!("{duration:.0} мс")),
                            )
                        })
                        .on_click(move |event, window, cx| {
                            entity.update(cx, |view, cx| {
                                view.tests.selected = Some(index);
                                view.tests.show_log = false;
                                if event.click_count() == 2 {
                                    view.open_test_source(window, cx);
                                }
                                cx.notify();
                            });
                        })
                })
                .collect()
        })
        .flex_1()
        .min_h_0()
        .w_full();

        let running = panel.running.is_some();
        let actions = div()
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
                    .child("Vitest"),
            )
            .child(if running {
                button("vitest-stop", "■ Остановить", "", theme).on_click(cx.listener(
                    |view, _, _, cx| {
                        view.tests.stop();
                        cx.notify();
                    },
                ))
            } else {
                button("vitest-run", "▶ Запустить", "", theme)
                    .bg(theme.selection)
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.command(Command::RunTests, window, cx)
                    }))
            })
            .when(!running && panel.selected.is_some(), |bar| {
                bar.child(
                    button("vitest-rerun", "Повторить выбор", "", theme).on_click(
                        cx.listener(|view, _, window, cx| view.rerun_selected_test(window, cx)),
                    ),
                )
            })
            .when(!panel.rows().is_empty(), |bar| {
                bar.child(
                    button("vitest-failures", "Только ошибки", "", theme)
                        .when(panel.failed_only, |button| button.bg(theme.selection))
                        .on_click(cx.listener(|view, _, _, cx| {
                            let panel = &mut view.tests;
                            panel.failed_only = !panel.failed_only;
                            if panel
                                .selected
                                .is_none_or(|index| panel.rows()[index].status != Status::Failed)
                            {
                                panel.select_default();
                            }
                            cx.notify();
                        })),
                )
            })
            .child(div().flex_1().min_w_0())
            .child(button("vitest-hide", "Скрыть", "", theme).on_click(
                cx.listener(|view, _, window, cx| view.command(Command::Tests, window, cx)),
            ));

        div()
            .flex()
            .flex_col()
            .flex_none()
            .h(relative(0.39))
            .overflow_hidden()
            .border_t_1()
            .border_color(theme.border)
            .bg(theme.panel)
            .child(actions)
            .child(
                div()
                    .px_3()
                    .pb_1()
                    .flex_none()
                    .border_b_1()
                    .border_color(theme.border)
                    .text_color(theme.muted)
                    .truncate()
                    .child(panel.summary()),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .w(relative(0.43))
                            .min_w(px(125.))
                            .min_h_0()
                            .border_r_1()
                            .border_color(theme.border)
                            .when(empty, |list| {
                                let text = if !panel.rows().is_empty() {
                                    "Нет ошибок в результатах."
                                } else if running {
                                    "Vitest выполняет тесты…"
                                } else {
                                    "Здесь появятся результаты тестов."
                                };
                                list.child(div().p_3().text_color(theme.muted).child(text))
                            })
                            .child(results),
                    )
                    .child(self.test_details(theme, cx)),
            )
    }

    fn test_details(&self, theme: Palette, cx: &mut Context<Self>) -> Div {
        let panel = &self.tests;
        let selected = panel.selected.and_then(|index| panel.rows().get(index));
        let output = panel
            .result
            .as_ref()
            .map_or("", |finished| finished.log.as_str());
        let (text, color) = if panel.show_log {
            (
                if output.trim().is_empty() {
                    "Нет вывода Vitest."
                } else {
                    output
                },
                theme.text,
            )
        } else if let Some(row) = selected {
            let text = if row.failure.is_empty() {
                row.status.label()
            } else {
                row.failure.as_str()
            };
            (text, test_color(row.status, theme))
        } else if panel.result.is_none() && panel.running.is_none() {
            (
                "Запустите Vitest в открытом проекте. Тесты читают сохранённые файлы.",
                theme.muted,
            )
        } else {
            ("", theme.text)
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .when(panel.result.is_some(), |pane| {
                pane.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .px_1()
                        .gap_1()
                        .flex_none()
                        .child(
                            button("vitest-details-tab", "Результат", "", theme)
                                .when(!panel.show_log, |button| button.bg(theme.selection))
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.tests.show_log = false;
                                    cx.notify();
                                })),
                        )
                        .child(
                            button("vitest-output-tab", "Вывод", "", theme)
                                .when(panel.show_log, |button| button.bg(theme.selection))
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.tests.show_log = true;
                                    cx.notify();
                                })),
                        )
                        .when_some(
                            selected.and_then(|row| row.location.as_ref()),
                            |header, source| {
                                let label = format!(
                                    "{}:{}:{}",
                                    crate::project::basename(&source.path),
                                    source.line,
                                    source.column,
                                );
                                header.child(
                                    button("vitest-source", &label, "", theme)
                                        .text_color(theme.accent)
                                        .aria_label(format!("Открыть исходник {label}"))
                                        .on_click(cx.listener(|view, _, window, cx| {
                                            view.open_test_source(window, cx)
                                        })),
                                )
                            },
                        ),
                )
            })
            .child(
                div()
                    .id("vitest-details")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_2()
                    .text_color(color)
                    .when_some(
                        panel
                            .result
                            .as_ref()
                            .and_then(|finished| finished.error.as_ref()),
                        |details, error| {
                            details.child(div().mb_1().text_color(theme.error).child(error.clone()))
                        },
                    )
                    .child(div().child(text.to_owned())),
            )
    }
}

fn test_color(status: Status, theme: Palette) -> Hsla {
    match status {
        Status::Passed => theme.syntax(editor_language::HighlightKind::String),
        Status::Failed => theme.error,
        Status::Skipped | Status::Pending => theme.muted,
    }
}
