mod coverage;
mod framework;
mod gutter;
pub(crate) use gutter::DebugTest;
mod report;
mod runner;

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::{collections::HashSet, path::PathBuf};

use gpui::{Context, Div, FontWeight, Hsla, Window, div, prelude::*, px, relative, uniform_list};

use crate::{
    ArtStorm,
    editor::Command,
    project::FileTarget,
    ui::{BottomTool, Palette, button},
};
pub(crate) use coverage::Line as CoverageLine;
pub(crate) use framework::Framework;
use report::{Row, Status};
use runner::{Finished, Target};

enum Plan {
    Package { coverage: bool },
    Selection(Target),
}

#[derive(Default, PartialEq, Eq)]
enum Details {
    #[default]
    Result,
    Log,
    Coverage,
}

#[derive(Default)]
pub(crate) struct TestPanel {
    running: Option<Arc<AtomicBool>>,
    result: Option<Finished>,
    package: Option<PathBuf>,
    preferred: Option<Framework>,
    progress: Option<(Framework, usize, usize)>,
    collapsed: HashSet<usize>,
    scroll: gpui::UniformListScrollHandle,
    selected: Option<usize>,
    failed_only: bool,
    details: Details,
    hide_coverage: bool,
}

impl Drop for TestPanel {
    fn drop(&mut self) {
        self.stop();
    }
}

impl TestPanel {
    fn coverage(&self) -> Option<&coverage::Coverage> {
        self.result.as_ref()?.coverage.as_ref()?.as_ref().ok()
    }

    pub(crate) fn coverage_for(
        &self,
        file: &editor_workspace::OpenFile,
    ) -> Option<&coverage::Source> {
        if self.hide_coverage {
            return None;
        }
        self.coverage()?.source(file)
    }

    pub(crate) fn has_coverage(&self) -> bool {
        self.coverage().is_some()
    }

    pub(crate) fn toggle_coverage(&mut self) {
        self.hide_coverage = !self.hide_coverage;
    }

    fn choose_framework(&mut self, choice: Option<Framework>) {
        if self.running.is_some() || self.preferred == choice {
            return;
        }
        if choice.is_some()
            && self
                .result
                .as_ref()
                .is_some_and(|last| last.framework != choice)
        {
            *self = Self::default();
        }
        self.preferred = choice;
    }

    fn requested_for(&self, repeat: bool) -> Option<Framework> {
        if repeat {
            self.result.as_ref().and_then(|result| result.framework)
        } else {
            self.preferred
        }
    }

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

    pub(crate) fn can_rerun_failed(&self) -> bool {
        self.running.is_none()
            && self
                .result
                .as_ref()
                .and_then(|r| r.report.as_ref())
                .is_some_and(|report| report.counts.failed > 0 || report.collection_errors > 0)
    }

    fn visible_indices(&self) -> Vec<usize> {
        let mut hidden_below = None;
        let mut indices = Vec::new();
        for (index, row) in self.rows().iter().enumerate() {
            if hidden_below.is_some_and(|depth| row.depth > depth) {
                continue;
            }
            hidden_below = None;
            if self.failed_only && row.status != Status::Failed {
                continue;
            }
            indices.push(index);
            if self.collapsed.contains(&index) {
                hidden_below = Some(row.depth);
            }
        }
        indices
    }

    fn toggle_group(&mut self, index: usize) {
        if self.collapsed.remove(&index) {
            return;
        }
        self.collapsed.insert(index);
        if self.selected.is_some_and(|selected| {
            selected > index
                && self.rows()[index + 1..=selected]
                    .iter()
                    .all(|row| row.depth > self.rows()[index].depth)
        }) {
            self.selected = Some(index);
        }
    }

    fn reveal_selected(&self) {
        if let Some(selected) = self.selected
            && let Some(index) = self.visible_indices().iter().position(|&i| i == selected)
        {
            // Keep some of the path above the selected failure visible.
            self.scroll
                .scroll_to_item(index, gpui::ScrollStrategy::Center);
        }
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
            if !cancelled.load(Ordering::Acquire)
                && let Some((_, index, total)) = self.progress
                && total > 1
            {
                return format!("Повтор упавших · Файл {index} из {total}");
            }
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
        if finished.report.is_some() && (finished.stopped || finished.error.is_some()) {
            let reason = if finished.stopped {
                "Остановлено"
            } else {
                "Сбой запуска"
            };
            return format!("{reason} · Показаны предыдущие результаты");
        }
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
        if report.collection_errors > 0 {
            summary.push_str(&format!(" · Ошибок сбора {}", report.collection_errors));
        }
        if counts.pending > 0 {
            summary.push_str(&format!(" · Не завершено {}", counts.pending));
        }
        if !report.success && counts.failed == 0 && report.collection_errors == 0 {
            summary = format!("Ошибка запуска · См. вывод · {summary}");
        }
        summary
    }
}

impl ArtStorm {
    pub(crate) fn run_tests(
        &mut self,
        framework: Option<Framework>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if framework.is_some() {
            self.tests.choose_framework(framework);
        }
        self.start_tests(
            Plan::Package { coverage: false },
            self.tests.requested_for(false),
            window,
            cx,
        );
    }

    pub(crate) fn run_coverage(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.start_tests(
            Plan::Package { coverage: true },
            self.tests.requested_for(false),
            window,
            cx,
        );
    }

    fn start_tests(
        &mut self,
        plan: Plan,
        requested: Option<Framework>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
                        .map_or_else(|| root.clone(), |config| config.directory(&root))
                },
                |path| path.to_owned(),
            );
        let cancelled = Arc::new(AtomicBool::new(false));
        let selection = self
            .tests
            .selected
            .and_then(|index| self.tests.rows().get(index))
            .filter(|row| row.name.is_some())
            .map(|row| (row.file.clone(), row.name.clone()));
        self.tests.running = Some(cancelled.clone());
        self.tests.progress = None;
        self.tests.details = Details::Result;
        let stop = cancelled.clone();
        let executor = cx.background_executor().clone();
        let (progress, updates) = async_channel::unbounded();
        let work = executor.clone().spawn(async move {
            let target = match plan {
                Plan::Package { coverage } => {
                    Target::all(crate::project::node_package(&root, &directory), coverage)
                }
                Plan::Selection(target) => target,
            };
            let outcome =
                runner::execute(&root, &target, requested, &stop, executor, progress).await;
            (target.package, outcome)
        });
        cx.spawn_in(window, async move |view, cx| {
            while let Ok(progress) = updates.recv().await {
                let _ = view.update_in(cx, |view, _, cx| {
                    let panel = &mut view.tests;
                    if panel
                        .running
                        .as_ref()
                        .is_some_and(|active| Arc::ptr_eq(active, &cancelled))
                    {
                        panel.progress = Some(progress);
                        cx.notify();
                    }
                });
            }
            let (package, mut outcome) = work.await;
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
                panel.progress = None;
                panel.details = if outcome.report.is_none() || outcome.error.is_some() {
                    Details::Log
                } else if outcome.coverage.is_some() {
                    Details::Coverage
                } else {
                    Details::Result
                };
                if outcome.report.is_none() {
                    // A stopped or incomplete retry must leave the previous
                    // tree and its original package available for another try.
                    if let Some(previous) = panel
                        .result
                        .take()
                        .filter(|previous| previous.report.is_some())
                    {
                        outcome.framework = previous.framework;
                        outcome.report = previous.report;
                        outcome.coverage = previous.coverage;
                    }
                    panel.result = Some(outcome);
                    cx.notify();
                    return;
                }
                panel.package = Some(package);
                panel.hide_coverage = false;
                panel.result = Some(outcome);
                panel.collapsed.clear();
                panel.scroll = Default::default();
                if !panel.can_rerun_failed() {
                    panel.failed_only = false;
                }
                panel.selected = selection.and_then(|(file, name)| {
                    panel.rows().iter().position(|row| {
                        row.file == file
                            && row.name == name
                            && (!panel.can_rerun_failed() || row.status == Status::Failed)
                    })
                });
                if panel.selected.is_none() {
                    panel.select_default();
                }
                panel.reveal_selected();
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn rerun_failed_tests(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let panel = &self.tests;
        if panel.can_rerun_failed()
            && let Some(package) = &panel.package
            && let Some(target) = Target::failed(package.clone(), panel.rows())
        {
            self.start_tests(
                Plan::Selection(target),
                self.tests.requested_for(true),
                window,
                cx,
            );
        }
    }

    fn rerun_selected_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let panel = &self.tests;
        if let (Some(package), Some(index)) = (&panel.package, panel.selected)
            && let Some(target) = Target::selected(package.clone(), panel.rows(), index)
        {
            self.start_tests(
                Plan::Selection(target),
                self.tests.requested_for(true),
                window,
                cx,
            );
        }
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
        let indices = panel.visible_indices();
        let empty = indices.is_empty();
        let results = uniform_list("tests-results", indices.len(), move |range, _, cx| {
            let view = entity.read(cx);
            range
                .map(|item| {
                    let index = indices[item];
                    let row = &view.tests.rows()[index];
                    let entity = entity.clone();
                    let toggle = entity.clone();
                    let collapsed = view.tests.collapsed.contains(&index);
                    let group = row.name.is_none() && row.tests > 0;
                    let row_is_suite = row.depth > 0;
                    div()
                        .id(("tests-result", index))
                        .flex()
                        .items_center()
                        .w_full()
                        .h(px(26.))
                        .pl(px(6. + row.depth.min(8) as f32 * 13.))
                        .gap_1()
                        .pr_2()
                        .cursor_pointer()
                        .aria_label(format!("{} · {}", row.status.label(), row.title))
                        .when(view.tests.selected == Some(index), |line| {
                            line.bg(theme.selection)
                        })
                        .hover(move |style| style.bg(theme.hover))
                        .when(group, |line| {
                            line.child(
                                div()
                                    .id(("tests-expand", index))
                                    .w(px(15.))
                                    .h_full()
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .aria_label(if collapsed {
                                        "Развернуть"
                                    } else {
                                        "Свернуть"
                                    })
                                    .text_color(theme.muted)
                                    .child(if collapsed { "▸" } else { "▾" })
                                    .on_click(move |_, _, cx| {
                                        cx.stop_propagation();
                                        toggle.update(cx, |view, cx| {
                                            view.tests.toggle_group(index);
                                            cx.notify();
                                        });
                                    }),
                            )
                        })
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
                        .when(group, |line| {
                            line.child(
                                div()
                                    .flex_none()
                                    .text_color(theme.muted)
                                    .text_size(px(11.))
                                    .child(format!("({})", row.tests)),
                            )
                        })
                        .when_some(row.duration.filter(|_| !group), |line, duration| {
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
                                view.tests.details = Details::Result;
                                if event.click_count() == 2 {
                                    if group && row_is_suite {
                                        view.tests.toggle_group(index);
                                    } else {
                                        view.open_test_source(window, cx);
                                    }
                                }
                                cx.notify();
                            });
                        })
                })
                .collect()
        })
        .flex_1()
        .min_h_0()
        .w_full()
        .track_scroll(&panel.scroll);

        let running = panel.running.is_some();
        let active = if running {
            panel
                .progress
                .map(|(framework, _, _)| framework)
                .or(panel.preferred)
        } else {
            panel.result.as_ref().and_then(|result| result.framework)
        };
        let summary = match active {
            Some(framework) => format!("{} · {}", framework.label(), panel.summary()),
            None => panel.summary(),
        };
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
                    .child("Тесты"),
            )
            .child(if running {
                button("tests-stop", "■ Остановить", "", theme).on_click(cx.listener(
                    |view, _, _, cx| {
                        view.tests.stop();
                        cx.notify();
                    },
                ))
            } else {
                button("tests-run", "▶ Запустить", "", theme)
                    .bg(theme.selection)
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.command(Command::RunTests, window, cx)
                    }))
            })
            .when(!running, |bar| {
                bar.child(
                    button("tests-coverage", "С покрытием", "", theme)
                        .aria_label("Запустить тесты пакета с покрытием")
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.command(Command::RunTestsWithCoverage, window, cx)
                        })),
                )
            })
            .when(panel.can_rerun_failed(), |bar| {
                bar.child(
                    button("tests-rerun-failed", "↻ Повторить упавшие", "", theme)
                        .aria_label("Повторить все упавшие тесты")
                        .text_color(theme.error)
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.command(Command::RerunFailedTests, window, cx)
                        })),
                )
            })
            .when(!running && panel.selected.is_some(), |bar| {
                bar.child(
                    button("tests-rerun", "Повторить выбор", "", theme).on_click(
                        cx.listener(|view, _, window, cx| view.rerun_selected_test(window, cx)),
                    ),
                )
            })
            .when(!panel.rows().is_empty(), |bar| {
                bar.child(
                    button("tests-failures", "Только ошибки", "", theme)
                        .when(panel.failed_only, |button| button.bg(theme.selection))
                        .on_click(cx.listener(|view, _, _, cx| {
                            let panel = &mut view.tests;
                            panel.failed_only = !panel.failed_only;
                            panel.collapsed.clear();
                            panel.scroll = Default::default();
                            if panel
                                .selected
                                .is_none_or(|index| panel.rows()[index].status != Status::Failed)
                            {
                                panel.select_default();
                            }
                            panel.reveal_selected();
                            cx.notify();
                        })),
                )
            })
            .child(div().flex_1().min_w_0())
            .child(button("tests-hide", "Скрыть", "", theme).on_click(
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
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .pb_1()
                    .flex_none()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .px_1()
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .text_color(theme.muted)
                            .child(summary),
                    )
                    .children(
                        [
                            ("tests-auto", "Авто", None),
                            ("tests-vitest", "Vitest", Some(Framework::Vitest)),
                            ("tests-jest", "Jest", Some(Framework::Jest)),
                        ]
                        .into_iter()
                        .map(|(id, label, choice)| {
                            button(id, label, "", theme)
                                .h(px(21.))
                                .text_size(px(12.))
                                .aria_label(format!("Тесты · {label}"))
                                .when(panel.preferred == choice, |b| {
                                    b.bg(theme.selection).text_color(theme.accent)
                                })
                                .when(running, |b| b.cursor_default().opacity(0.65))
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.tests.choose_framework(choice);
                                    cx.notify();
                                }))
                        }),
                    ),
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
                                    "Выполняются тесты…"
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
        let (text, color) = if panel.details == Details::Log {
            (
                if output.trim().is_empty() {
                    "Нет вывода тестов."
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
                "В режиме «Авто» ArtStorm выберет Vitest или Jest по настройкам пакета. Сохраните изменения перед запуском.",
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
                            button("tests-details-tab", "Результат", "", theme)
                                .when(panel.details == Details::Result, |button| {
                                    button.bg(theme.selection)
                                })
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.tests.details = Details::Result;
                                    cx.notify();
                                })),
                        )
                        .child(
                            button("tests-output-tab", "Вывод", "", theme)
                                .when(panel.details == Details::Log, |button| {
                                    button.bg(theme.selection)
                                })
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.tests.details = Details::Log;
                                    cx.notify();
                                })),
                        )
                        .when_some(
                            panel
                                .result
                                .as_ref()
                                .and_then(|result| result.coverage.as_ref()),
                            |header, coverage| {
                                let label = match coverage {
                                    Ok(data) => format!("Покрытие {}", data.label()),
                                    Err(_) => "Покрытие".to_owned(),
                                };
                                header.child(
                                    button("tests-coverage-tab", &label, "", theme)
                                        .when(panel.details == Details::Coverage, |b| {
                                            b.bg(theme.selection)
                                        })
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.tests.details = Details::Coverage;
                                            cx.notify();
                                        })),
                                )
                            },
                        )
                        .when_some(
                            selected
                                .filter(|_| panel.details == Details::Result)
                                .and_then(|row| row.location.as_ref()),
                            |header, source| {
                                let label = format!(
                                    "{}:{}:{}",
                                    crate::project::basename(&source.path),
                                    source.line,
                                    source.column,
                                );
                                header.child(
                                    button("tests-source", &label, "", theme)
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
            .map(|pane| {
                if panel.details == Details::Coverage {
                    return pane.child(self.coverage_details(theme, cx));
                }
                pane.child(
                    div()
                        .id("tests-details")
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
                                details.child(
                                    div().mb_1().text_color(theme.error).child(error.clone()),
                                )
                            },
                        )
                        .when_some(
                            selected.filter(|_| panel.details == Details::Result),
                            |details, row| {
                                let label = if let Some(name) = &row.name {
                                    name.clone()
                                } else {
                                    format!("{} · Тестов {}", row.title, row.tests)
                                };
                                details.child(
                                    div()
                                        .mb_1()
                                        .text_color(theme.text)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(label),
                                )
                            },
                        )
                        .child(div().child(text.to_owned())),
                )
            })
    }
}

fn test_color(status: Status, theme: Palette) -> Hsla {
    match status {
        Status::Passed => theme.syntax(editor_language::HighlightKind::String),
        Status::Failed => theme.error,
        Status::Skipped | Status::Pending => theme.muted,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::BTreeSet, path::Path};

    fn panel() -> TestPanel {
        let data = serde_json::json!({"success": false, "testResults": [{
            "name": "cart.test.ts", "status": "failed", "assertionResults":[
                {"ancestorTitles":["cart","tax"],"title":"USD","fullName":"cart tax USD","status":"passed","duration":2},
                {"ancestorTitles":["cart","tax"],"title":"EUR","fullName":"cart tax EUR","status":"failed","duration":3},
                {"ancestorTitles":["cart","order"],"title":"USD","fullName":"cart order USD","status":"skipped"},
                {"title":"plain","fullName":"plain","status":"passed"}
            ]
        }]});
        let root = Path::new("pkg");
        let report = report::parse(
            &serde_json::to_vec(&data).unwrap(),
            root,
            root,
            &BTreeSet::new(),
            Framework::Vitest,
        )
        .unwrap();
        let mut panel = TestPanel::default();
        panel.result = Some(Finished {
            report: Some(report),
            ..Default::default()
        });
        panel
    }

    #[test]
    fn auto_pins_the_original_runner_for_retries_and_switching_clears_stale_results() {
        let mut panel = panel();
        panel.result.as_mut().unwrap().framework = Some(Framework::Jest);
        assert_eq!(panel.requested_for(false), None);
        assert_eq!(panel.requested_for(true), Some(Framework::Jest));
        panel.choose_framework(Some(Framework::Jest));
        assert!(panel.can_rerun_failed());
        panel.running = Some(Arc::new(AtomicBool::new(false)));
        panel.choose_framework(Some(Framework::Vitest));
        assert_eq!(panel.preferred, Some(Framework::Jest));
        panel.running = None;
        panel.choose_framework(Some(Framework::Vitest));
        assert_eq!(panel.requested_for(false), Some(Framework::Vitest));
        assert!(panel.rows().is_empty());
        assert!(!panel.can_rerun_failed());
    }

    #[test]
    fn tree_counts_leaves_only_and_keeps_failed_ancestors() {
        let mut panel = panel();
        let rows = panel.rows();
        assert_eq!(
            rows.iter().map(|r| r.depth).collect::<Vec<_>>(),
            [0, 1, 2, 3, 3, 2, 3, 1]
        );
        assert_eq!((rows[0].tests, rows[1].tests, rows[2].tests), (4, 3, 2));
        assert_eq!(rows[1].duration, Some(5.));
        assert!(rows[5].status == Status::Skipped);
        assert!(panel.can_rerun_failed());
        assert_eq!(panel.summary(), "Пройдено 2 · Упало 1 · Пропущено 1");
        panel.failed_only = true;
        panel.select_default();
        assert_eq!(panel.visible_indices(), [0, 1, 2, 4]);
        assert_eq!(panel.selected, Some(4));
        panel.toggle_group(2);
        assert_eq!(panel.selected, Some(2));
        assert_eq!(panel.visible_indices(), [0, 1, 2]);
        assert!(panel.can_rerun_failed());
        panel.toggle_group(0);
        assert_eq!(panel.visible_indices(), [0]);
        panel.toggle_group(0);
        panel.failed_only = false;
        assert_eq!(panel.visible_indices(), [0, 1, 2, 5, 6, 7]);
    }

    #[test]
    fn filtered_report_excludes_unrequested_skips_and_combines_files() {
        let root = Path::new("pkg");
        let parse = |file: &str, name: &str| {
            let data = serde_json::json!({"success": true, "testResults": [{
                "name":file, "status":"passed", "assertionResults":[
                    {"title":"fix","fullName":"fix","status":"passed"},
                    {"title":"skip","fullName":"skip","status":"skipped"}
                ]
            }]});
            report::parse(
                &serde_json::to_vec(&data).unwrap(),
                root,
                root,
                &BTreeSet::from([name.into()]),
                Framework::Vitest,
            )
        };
        let mut report = parse("one.ts", "fix").unwrap();
        report.append(parse("two.ts", "skip").unwrap());
        assert_eq!(report.rows.len(), 4);
        assert_eq!((report.counts.passed, report.counts.skipped), (1, 1));
        assert!(report.rows[2].status == Status::Skipped);
        assert!(parse("one.ts", "removed").is_err());
    }
}
