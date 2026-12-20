use super::*;

impl ArtStorm {
    pub(super) fn git_browser(&self, theme: Palette, cx: &mut Context<Self>) -> Div {
        let b = self.git.as_ref().unwrap().browser.as_ref().unwrap();
        let branches = b.view == View::Branches;
        let focus = self.input_surface() == InputSurface::GitList;
        let entity = cx.entity();
        let revisions = uniform_list("git-revisions", b.rows.len(), move |range, _, cx| {
            let Some(b) = entity
                .read(cx)
                .git
                .as_ref()
                .and_then(|p| p.browser.as_ref())
            else {
                return vec![];
            };
            range
                .filter_map(|index| {
                    let item = b.rows.get(index)?;
                    let entity = entity.clone();
                    let selected = b.selected == index;
                    let marker = if branches && index == b.base {
                        "Из · "
                    } else if branches && selected {
                        "В · "
                    } else {
                        ""
                    };
                    let detail = item.description.lines().next().unwrap_or("");
                    Some(
                        div()
                            .id(("revision", index))
                            .h(px(43.))
                            .w_full()
                            .px_2()
                            .flex()
                            .flex_col()
                            .justify_center()
                            .cursor_pointer()
                            .border_l_2()
                            .border_color(if selected && focus && !b.files_focused {
                                theme.accent
                            } else {
                                theme.sidebar
                            })
                            .when(selected, |row| row.bg(theme.selection))
                            .hover(move |s| s.bg(theme.hover))
                            .child(div().truncate().child(format!("{marker}{}", item.name)))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(11.))
                                    .text_color(theme.muted)
                                    .child(format!("{} · {detail}", item.short_id())),
                            )
                            .on_click(move |_, window, cx| {
                                entity.update(cx, |view, cx| {
                                    view.focus_git(InputSurface::GitList, window, cx);
                                    if let Some(b) =
                                        view.git.as_mut().and_then(|p| p.browser.as_mut())
                                    {
                                        b.files_focused = false;
                                    }
                                    view.select_revision(index, window, cx);
                                })
                            }),
                    )
                })
                .collect()
        })
        .flex_1()
        .min_h_0()
        .w_full()
        .track_scroll(&b.scroll);
        let entity = cx.entity();
        let files = uniform_list("git-revision-files", b.file_count(), move |range, _, cx| {
            let Some(b) = entity
                .read(cx)
                .git
                .as_ref()
                .and_then(|p| p.browser.as_ref())
            else {
                return vec![];
            };
            range
                .filter_map(|index| {
                    let file = b.comparison.as_ref()?.files.get(index)?;
                    let entity = entity.clone();
                    let selected = index == b.file;
                    Some(
                        div()
                            .id(("revision-file", index))
                            .h(px(27.))
                            .w_full()
                            .px_2()
                            .flex()
                            .gap_2()
                            .items_center()
                            .cursor_pointer()
                            .border_l_2()
                            .border_color(if selected && focus && b.files_focused {
                                theme.accent
                            } else {
                                theme.sidebar
                            })
                            .when(selected, |row| row.bg(theme.selection))
                            .hover(move |s| s.bg(theme.hover))
                            .child(div().text_color(theme.warning).child(file.status.clone()))
                            .child(div().truncate().child(file.path.display().to_string()))
                            .on_click(move |_, window, cx| {
                                entity.update(cx, |view, cx| {
                                    view.focus_git(InputSurface::GitList, window, cx);
                                    if let Some(b) =
                                        view.git.as_mut().and_then(|p| p.browser.as_mut())
                                    {
                                        b.files_focused = true;
                                    }
                                    view.select_revision_file(index, window, cx);
                                })
                            }),
                    )
                })
                .collect()
        })
        .flex_1()
        .min_h_0()
        .w_full()
        .track_scroll(&b.file_scroll);
        let column = |width| {
            div()
                .flex()
                .flex_col()
                .flex_none()
                .min_h_0()
                .w(relative(width))
                .overflow_hidden()
                .border_r_1()
                .border_color(theme.border)
        };
        let path = b
            .comparison
            .as_ref()
            .and_then(|delta| delta.files.get(b.file))
            .map(|file| file.path.as_path());
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(
                div()
                    .flex()
                    .items_center()
                    .px_2()
                    .py_1()
                    .gap_2()
                    .flex_none()
                    .bg(theme.panel)
                    .child(
                        div()
                            .id("git-detail")
                            .flex_1()
                            .min_w_0()
                            .max_h(px(62.))
                            .overflow_y_scroll()
                            .child(
                                b.comparison.as_ref().map_or_else(
                                    || b.status.clone(),
                                    |delta| delta.summary.clone(),
                                ),
                            ),
                    )
                    .when(branches && b.rows.len() > 1, |bar| {
                        bar.child(
                            button("swap-branches", "Поменять местами", "", theme).on_click(
                                cx.listener(|view, _, window, cx| {
                                    if let Some(b) =
                                        view.git.as_ref().and_then(|p| p.browser.as_ref())
                                    {
                                        view.select_revision(b.base, window, cx);
                                    }
                                }),
                            ),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(
                        column(0.31)
                            .child(
                                div()
                                    .px_2()
                                    .h(px(24.))
                                    .flex_none()
                                    .text_color(theme.muted)
                                    .truncate()
                                    .child(if branches {
                                        "Ветки"
                                    } else {
                                        "Коммиты · HEAD"
                                    }),
                            )
                            .child(revisions)
                            .when(b.more, |col| {
                                col.child(button("git-older", "Ещё 100", "", theme).on_click(
                                    cx.listener(|view, _, window, cx| {
                                        view.load_revisions(true, window, cx)
                                    }),
                                ))
                            }),
                    )
                    .child(
                        column(0.23)
                            .child(
                                div()
                                    .px_2()
                                    .h(px(24.))
                                    .flex_none()
                                    .text_color(theme.muted)
                                    .truncate()
                                    .child(format!("Файлы · {}", b.file_count())),
                            )
                            .child(files),
                    )
                    .when(b.file_count() > 0, |row| {
                        row.child(self.git_diff(path, theme, cx))
                    })
                    .when(b.file_count() == 0 && b.comparison.is_some(), |row| {
                        row.child(
                            div()
                                .flex_1()
                                .p_3()
                                .text_color(theme.muted)
                                .child(b.status.clone()),
                        )
                    }),
            )
    }
}
