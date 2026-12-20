use super::{ArtStorm, Command, InputSurface, MenuItem, Palette, basename, button};
use editor_workspace::git::{IndexAction, revisions::View};
mod branches;
mod browser;
mod conflicts;
mod pulls;
use gpui::{
    Context, Div, FontWeight, ListHorizontalSizingBehavior, MouseButton, MouseDownEvent, div,
    prelude::*, px, relative, uniform_list,
};

impl ArtStorm {
    pub(super) fn git_panel(&self, theme: Palette, cx: &mut Context<Self>) -> Div {
        let panel = self.git.as_ref().unwrap();
        let container = self.git_container(theme, cx);
        if panel.pulls.active {
            return container.child(self.pulls_panel(theme, cx));
        }
        if panel.branches.is_some() {
            return container.child(self.branch_panel(theme, cx));
        }
        if panel.browser.is_some() {
            return container.child(self.git_browser(theme, cx));
        }
        let staged = panel.snapshot.staged_count;
        let focused = self.input_surface();
        let entity = cx.entity();
        let rows = uniform_list("git-changes", panel.changes().len(), move |range, _, cx| {
            let view = entity.read(cx);
            let Some(panel) = &view.git else {
                return vec![];
            };
            range
                .filter_map(|index| {
                    let change = panel.changes().get(index)?;
                    let selected = panel.selected.as_ref() == Some(&change.path);
                    let path = change.path.clone();
                    let can_stage = change.can_stage();
                    let can_unstage = change.staged();
                    let click = entity.clone();
                    let menu = entity.clone();
                    let badge = if change.conflict() {
                        "Конфликт"
                    } else if change.staged() && change.can_stage() {
                        "Индекс + диск"
                    } else if change.staged() {
                        "Индекс"
                    } else if change.status == "??" {
                        "Новый"
                    } else {
                        "Диск"
                    };
                    Some(
                        div()
                            .id(("git-change", index))
                            .flex()
                            .items_center()
                            .gap_1()
                            .px_2()
                            .h(px(27.))
                            .w_full()
                            .cursor_pointer()
                            .border_l_2()
                            .border_color(if selected && focused == InputSurface::GitList {
                                theme.accent
                            } else {
                                theme.sidebar
                            })
                            .when(selected, |row| row.bg(theme.selection))
                            .hover(move |style| style.bg(theme.hover))
                            .child(
                                div()
                                    .w(px(27.))
                                    .whitespace_nowrap()
                                    .flex_none()
                                    .text_color(theme.warning)
                                    .child(change.status.trim().to_owned()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .child(path.to_string_lossy().into_owned()),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(px(11.))
                                    .text_color(if change.staged() {
                                        theme.accent
                                    } else {
                                        theme.muted
                                    })
                                    .child(badge),
                            )
                            .on_click(move |_, window, cx| {
                                click.update(cx, |view, cx| {
                                    view.focus_git(InputSurface::GitList, window, cx);
                                    view.select_git_change(index, window, cx);
                                });
                            })
                            .on_mouse_down(MouseButton::Right, move |event, window, cx| {
                                cx.stop_propagation();
                                menu.update(cx, |view, cx| {
                                    let Some(root) = &view.root else { return };
                                    let file = root.join(&path);
                                    view.focus_git(InputSurface::GitList, window, cx);
                                    if !selected {
                                        view.select_git_change(index, window, cx);
                                    }
                                    let mut items = Vec::new();
                                    for (available, name, command) in [
                                        (can_stage, "Stage", Command::Stage),
                                        (can_unstage, "Unstage", Command::Unstage),
                                    ] {
                                        if !available {
                                            continue;
                                        }
                                        let target = path.clone();
                                        items.push(
                                            MenuItem::new(name, move |view, window, cx| {
                                                if view.git.as_ref().is_some_and(|panel| {
                                                    panel.selected.as_ref() == Some(&target)
                                                        && panel.diff.is_some()
                                                        && !panel.busy()
                                                }) {
                                                    view.command(command, window, cx);
                                                } else {
                                                    view.report(
                                                        "Дождитесь загрузки и проверьте diff файла",
                                                        cx,
                                                    );
                                                }
                                            })
                                            .shortcut(view.shortcut(command)),
                                        );
                                    }
                                    items.extend([
                                        MenuItem::copy(
                                            "Копировать путь",
                                            file.to_string_lossy().into_owned(),
                                        ),
                                        MenuItem::new(
                                            "Открыть файл",
                                            move |view, window, cx| {
                                                view.open_file(file, None, window, cx)
                                            },
                                        ),
                                    ]);
                                    view.show_context_menu(event.position, vec![items], cx);
                                });
                            }),
                    )
                })
                .collect()
        })
        .flex_1()
        .min_h_0()
        .w_full()
        .track_scroll(&panel.scroll);

        let ready = !panel.busy() && panel.commit_blocker().is_none();
        let dirty = self.buffers.iter().any(|buffer| buffer.file.dirty());
        let hint = if panel.failed || panel.busy() && !panel.output.is_empty() {
            panel.output.clone()
        } else if panel.conflict().is_some() {
            "Выберите результат каждого блока или исправьте файл в редакторе и сохраните."
                .to_owned()
        } else if panel.snapshot.merging() && !panel.snapshot.has_conflicts() {
            "Слияние продолжается. Проверьте индекс и создайте коммит.".to_owned()
        } else if let Some(reason) = panel.snapshot.repository_blocker() {
            reason.to_owned()
        } else if dirty {
            "Stage читает с диска. Сохраните правки вкладок перед добавлением.".to_owned()
        } else if !panel.output.is_empty() {
            panel.output.clone()
        } else {
            panel
                .commit_blocker()
                .unwrap_or("В коммит попадёт только индекс")
                .to_owned()
        };
        container
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .w(relative(if panel.conflict().is_some() {
                                0.27
                            } else {
                                0.38
                            }))
                            .max_w(px(360.))
                            .flex_none()
                            .flex()
                            .flex_col()
                            .overflow_hidden()
                            .border_r_1()
                            .border_color(theme.border)
                            .child(
                                div()
                                    .flex_none()
                                    .px_2()
                                    .h(px(24.))
                                    .text_color(theme.muted)
                                    .truncate()
                                    .child(format!(
                                        "Файлы · {}     В индексе · {}",
                                        panel.changes().len(),
                                        staged
                                    )),
                            )
                            .when(!panel.changes().is_empty(), |list| list.child(rows))
                            .when(
                                panel.changes().is_empty() && !panel.status.is_empty(),
                                |list| {
                                    list.child(
                                        div()
                                            .px_3()
                                            .py_2()
                                            .text_color(theme.muted)
                                            .child(panel.status.clone()),
                                    )
                                },
                            ),
                    )
                    .child(if panel.conflict().is_some() {
                        self.conflict_panel(theme, cx)
                    } else {
                        self.git_diff(panel.selected.as_deref(), theme, cx)
                    }),
            )
            .when(panel.conflict().is_none(), |container| {
                container.child(
                    div()
                        .flex_none()
                        .flex()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .items_center()
                        .border_t_1()
                        .border_color(theme.border)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .h(px(46.))
                                .relative()
                                .rounded_sm()
                                .bg(theme.editor)
                                .border_1()
                                .border_color(if focused == InputSurface::GitMessage {
                                    theme.accent
                                } else {
                                    theme.border
                                })
                                .when(panel.message.document.is_empty(), |field| {
                                    field.child(
                                        div()
                                            .absolute()
                                            .left(px(12.))
                                            .top(px(2.))
                                            .text_color(theme.muted)
                                            .truncate()
                                            .child("Сообщение коммита"),
                                    )
                                })
                                .child(self.canvas(InputSurface::GitMessage, cx)),
                        )
                        .child(
                            button(
                                "git-commit",
                                &if panel.snapshot.merging() {
                                    format!("Merge ({staged})")
                                } else {
                                    format!("Commit ({staged})")
                                },
                                &self.shortcut(Command::Commit),
                                theme,
                            )
                            .when(ready, |b| {
                                b.bg(theme.selection)
                                    .text_color(theme.accent)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.command(Command::Commit, window, cx)
                                    }))
                            })
                            .when(!ready, |b| b.bg(theme.panel).opacity(0.65).cursor_default()),
                        ),
                )
            })
            .child(
                div()
                    .id("git-output")
                    .flex_none()
                    .max_h(px(52.))
                    .overflow_y_scroll()
                    .px_3()
                    .text_size(px(12.))
                    .text_color(if panel.failed {
                        theme.error
                    } else {
                        theme.muted
                    })
                    .child(hint),
            )
    }

    fn git_container(&self, theme: Palette, cx: &mut Context<Self>) -> Div {
        let panel = self.git.as_ref().unwrap();
        let repo = &panel.snapshot.repository;
        let note = if panel.pulls.active {
            panel.pulls.repo.clone()
        } else if panel.branches.is_some() || panel.browser.is_some() {
            self.root.as_deref().map(basename).unwrap_or_default()
        } else if repo.as_os_str().is_empty() || panel.busy() && !panel.status.is_empty() {
            panel.status.clone()
        } else {
            format!("{}  /  {}", basename(repo), panel.snapshot.branch)
        };
        let index_button = |id, label: &'static str, action, command, cx: &mut Context<Self>| {
            let enabled = panel.can_update(action);
            button(id, label, "", theme)
                .when(enabled, |b| {
                    b.bg(theme.panel).on_click(
                        cx.listener(move |view, _, window, cx| view.command(command, window, cx)),
                    )
                })
                .when(!enabled, |b| b.opacity(0.5).cursor_default())
        };

        div()
            .flex()
            .flex_col()
            .h(relative(if panel.pulls.active { 0.64 } else { 0.46 }))
            .min_h(px(205.))
            .flex_shrink_0()
            .border_t_1()
            .border_color(theme.border)
            .bg(theme.sidebar)
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|view, event: &MouseDownEvent, _, cx| {
                    let mut actions = Vec::new();
                    if let Some(panel) = &view.git {
                        if let Some(row) =
                            panel.browser.as_ref().and_then(|b| b.rows.get(b.selected))
                        {
                            actions.push(MenuItem::copy("Копировать хеш коммита", row.id.clone()));
                            actions.push(MenuItem::copy(
                                "Копировать описание",
                                format!("{}\n{}", row.name, row.description),
                            ));
                        }
                        if !panel.output.is_empty()
                            && panel.browser.is_none()
                            && !panel.pulls.active
                        {
                            actions
                                .push(MenuItem::copy("Копировать вывод Git", panel.output.clone()));
                        }
                        if !panel.snapshot.repository.as_os_str().is_empty() {
                            actions.push(MenuItem::copy(
                                "Копировать корень Git",
                                panel.snapshot.repository.display().to_string(),
                            ));
                        }
                    }
                    if let Some(diff) = view.git.as_ref().and_then(|panel| panel.diff.as_ref()) {
                        let text = diff
                            .lines()
                            .map(|(line, _)| line)
                            .collect::<Vec<_>>()
                            .join("\n");
                        actions.push(MenuItem::copy("Копировать показанный diff", text));
                    }
                    actions.extend([
                        MenuItem::new("Обновить Git", |view, window, cx| {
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
                    .children(
                        [
                            ("git-changes-tab", "Изменения", None, Command::GitChanges),
                            ("git-manage-tab", "Ветки", None, Command::ManageBranches),
                            ("git-pulls-tab", "PR", None, Command::PullRequests),
                            (
                                "git-history-tab",
                                "История",
                                Some(View::History),
                                Command::GitHistory,
                            ),
                            (
                                "git-branches-tab",
                                "Сравнить",
                                Some(View::Branches),
                                Command::GitBranches,
                            ),
                        ]
                        .map(|(id, label, view, command)| {
                            button(id, label, "", theme)
                                .when(
                                    if panel.pulls.active {
                                        command == Command::PullRequests
                                    } else if panel.branches.is_some() {
                                        command == Command::ManageBranches
                                    } else {
                                        command != Command::ManageBranches
                                            && command != Command::PullRequests
                                            && panel.browser.as_ref().map(|b| b.view) == view
                                    },
                                    |tab| tab.bg(theme.selection).text_color(theme.accent),
                                )
                                .on_click(cx.listener(move |view, _, window, cx| {
                                    view.command(command, window, cx)
                                }))
                        }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .truncate()
                            .text_color(theme.muted)
                            .child(note),
                    )
                    .when(
                        panel.browser.is_none()
                            && !panel.pulls.active
                            && panel.branches.is_none()
                            && panel.conflict().is_none(),
                        |bar| {
                            bar.child(index_button(
                                "stage-file",
                                "Stage",
                                IndexAction::Stage,
                                Command::Stage,
                                cx,
                            ))
                            .child(index_button(
                                "unstage-file",
                                "Unstage",
                                IndexAction::Unstage,
                                Command::Unstage,
                                cx,
                            ))
                        },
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
    }

    fn git_diff(
        &self,
        path: Option<&std::path::Path>,
        theme: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let panel = self.git.as_ref().unwrap();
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
            let Some(panel) = &entity.read(cx).git else {
                return vec![];
            };
            let Some(diff) = panel.diff.as_ref() else {
                return vec![];
            };
            diff.lines()
                .enumerate()
                .skip(range.start)
                .take(range.len())
                .map(|(row, (line, heading))| {
                    let color = match line.as_bytes().first() {
                        Some(b'+') => theme.accent,
                        Some(b'-') => theme.error,
                        Some(b'@') => theme.warning,
                        _ if heading => theme.muted,
                        _ => theme.text,
                    };
                    let action = diff.hunks.binary_search_by_key(&row, |h| h.row).ok();
                    div()
                        .id(("git-line", row))
                        .flex()
                        .items_center()
                        .when_some(action, |line, index| {
                            let name = match diff.hunks[index].action {
                                IndexAction::Stage => "+ Stage",
                                IndexAction::Unstage => "− Unstage",
                            };
                            let entity = entity.clone();
                            let fingerprint = diff.fingerprint;
                            line.bg(if panel.hunk == Some(index) {
                                theme.selection
                            } else {
                                theme.current_line
                            })
                            .child(
                                div()
                                    .id(("git-hunk", index))
                                    .mr_2()
                                    .px_1()
                                    .rounded_sm()
                                    .flex_none()
                                    .text_color(theme.accent)
                                    .bg(theme.panel)
                                    .child(name)
                                    .when(!panel.busy(), |b| {
                                        b.cursor_pointer()
                                            .hover(move |s| s.bg(theme.hover))
                                            .on_click(move |_, window, cx| {
                                                entity.update(cx, |view, cx| {
                                                    if view
                                                        .git
                                                        .as_ref()
                                                        .and_then(|p| p.diff.as_ref())
                                                        .is_some_and(|d| {
                                                            d.fingerprint == fingerprint
                                                        })
                                                    {
                                                        view.focus_git(
                                                            InputSurface::GitList,
                                                            window,
                                                            cx,
                                                        );
                                                        view.apply_hunk(index, window, cx);
                                                    }
                                                })
                                            })
                                    }),
                            )
                        })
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
        .track_scroll(&panel.diff_scroll)
        .size_full();
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .bg(theme.editor)
            .when_some(path, |pane, path| {
                let count = panel.diff.as_ref().map_or(0, |diff| diff.hunks.len());
                pane.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .flex_none()
                        .px_3()
                        .h(px(24.))
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .truncate()
                                .text_color(theme.accent)
                                .child(path.display().to_string()),
                        )
                        .when(count > 0, |header| {
                            let hint = if let Some(index) = panel.hunk {
                                format!(
                                    "{}/{}  {}",
                                    index + 1,
                                    count,
                                    self.shortcut(Command::ApplyHunk)
                                )
                            } else {
                                format!(
                                    "Фрагменты · {count}  {}",
                                    self.shortcut(Command::MoveHunk(1))
                                )
                            };
                            header.child(
                                div()
                                    .flex_none()
                                    .text_size(px(11.))
                                    .text_color(theme.muted)
                                    .child(hint),
                            )
                        }),
                )
            })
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
            )
    }
}
