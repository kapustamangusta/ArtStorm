use super::*;
use crate::git::pulls::{Action, Details, Panel, Patch, Target, User};

fn author(user: &Option<User>) -> String {
    user.as_ref()
        .map(|u| format!("@{}", u.login))
        .unwrap_or_else(|| "ghost".into())
}

fn row() -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap_1()
        .px_2()
        .h(px(30.))
}

fn column() -> Div {
    div().flex().flex_col().flex_1().min_w_0().min_h_0()
}

impl ArtStorm {
    pub(super) fn pulls_panel(&self, theme: Palette, cx: &mut Context<Self>) -> Div {
        let g = self.git.as_ref().unwrap();
        let p = &g.pulls;
        let entity = cx.entity();
        let list = uniform_list("pull-list", p.list.len(), move |range, _, cx| {
            let Some(g) = &entity.read(cx).git else {
                return vec![];
            };
            let p = &g.pulls;
            range
                .filter_map(|index| {
                    let pr = p.list.get(index)?;
                    let entity = entity.clone();
                    Some(
                        div()
                            .id(("pull", index))
                            .h(px(63.))
                            .flex()
                            .flex_col()
                            .justify_center()
                            .border_b_1()
                            .border_color(theme.border)
                            .px_2()
                            .cursor_pointer()
                            .when(index == p.cursor, |s| s.bg(theme.selection))
                            .hover(move |s| s.bg(theme.hover))
                            .child(
                                div()
                                    .truncate()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(pr.title.clone()),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(12.))
                                    .text_color(theme.accent)
                                    .child(format!(
                                        "#{}  ·  {}  ·  {}",
                                        pr.number,
                                        author(&pr.user),
                                        pr.status()
                                    )),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(11.))
                                    .text_color(theme.muted)
                                    .child(format!("{} → {}", pr.head.name, pr.base.name)),
                            )
                            .on_click(move |_, window, cx| {
                                entity.update(cx, |v, cx| {
                                    v.focus_git(InputSurface::GitList, window, cx);
                                    v.select_pull(index, window, cx)
                                })
                            }),
                    )
                })
                .collect()
        })
        .track_scroll(&p.scroll)
        .flex_1()
        .min_h_0()
        .w_full();
        let page = p.page;
        let closed = p.closed;
        let page_button = |id,
                           label: &'static str,
                           filter: bool,
                           page: usize,
                           enabled: bool,
                           cx: &mut Context<Self>| {
            button(id, label, "", theme)
                .when(enabled && !g.busy(), |b| {
                    b.on_click(cx.listener(move |v, _, window, cx| {
                        v.finish_input_composition(window, cx);
                        v.pull_page(filter, page, false, window, cx);
                    }))
                })
                .when(!enabled || g.busy(), |b| b.opacity(0.55).cursor_default())
        };
        let sidebar = div()
            .flex()
            .flex_col()
            .flex_none()
            .w(relative(0.29))
            .min_w(px(185.))
            .border_r_1()
            .border_color(theme.border)
            .child(
                row()
                    .child(
                        page_button("pull-open", "Открытые", false, 1, true, cx)
                            .when(!closed, |b| b.bg(theme.selection).text_color(theme.accent)),
                    )
                    .child(
                        page_button("pull-closed", "Закрытые", true, 1, true, cx)
                            .when(closed, |b| b.bg(theme.selection).text_color(theme.accent)),
                    ),
            )
            .child(list)
            .child(
                row()
                    .child(page_button(
                        "pull-prev",
                        "‹",
                        closed,
                        page.saturating_sub(1),
                        page > 1,
                        cx,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .text_center()
                            .text_color(theme.muted)
                            .child(format!("Страница {page}")),
                    )
                    .child(page_button(
                        "pull-next",
                        "›",
                        closed,
                        page + 1,
                        p.list.len() == crate::git::pulls::PAGE_SIZE,
                        cx,
                    )),
            );
        let mut main = column().bg(theme.editor);
        if let Some(d) = &p.details {
            let url = format!("https://github.com/{}/pull/{}", p.repo, d.pr.number);
            let files = format!("Файлы · {}", d.files.len());
            let discussion = format!("Обсуждение · {}", d.notes.len());
            let inline = d.notes.iter().filter(|n| n.path.is_some()).count();
            main = main
                .child(
                    row()
                        .child(
                            div()
                                .flex_1()
                                .truncate()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(format!("#{}  {}", d.pr.number, d.pr.title)),
                        )
                        .child(
                            button("pull-github", "GitHub ↗", "", theme)
                                .on_click(move |_, _, cx| cx.open_url(&url)),
                        ),
                )
                .child(
                    row()
                        .bg(theme.panel)
                        .child(
                            button("pull-discussion", &discussion, "", theme)
                                .when(p.patch.is_none() && !p.code_only, |s| {
                                    s.bg(theme.selection).text_color(theme.accent)
                                })
                                .on_click(cx.listener(|v, _, w, cx| {
                                    v.pull_action(Action::Discussion(false), w, cx)
                                })),
                        )
                        .when(inline > 0, |r| {
                            r.child(
                                button("pull-inline", &format!("К коду · {inline}"), "", theme)
                                    .when(p.patch.is_none() && p.code_only, |s| {
                                        s.bg(theme.selection).text_color(theme.accent)
                                    })
                                    .on_click(cx.listener(|v, _, w, cx| {
                                        v.pull_action(Action::Discussion(true), w, cx)
                                    })),
                            )
                        })
                        .child(
                            button("pull-files", &files, "", theme)
                                .when(p.patch.is_some(), |s| {
                                    s.bg(theme.selection).text_color(theme.accent)
                                })
                                .when(!d.files.is_empty(), |s| {
                                    s.on_click(cx.listener(|v, _, w, cx| {
                                        v.pull_action(Action::File(0), w, cx)
                                    }))
                                }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .truncate()
                                .text_color(theme.muted)
                                .child(format!("{} → {}", d.pr.head.name, d.pr.base.name)),
                        ),
                );
            main = if let Some(patch) = &p.patch {
                main.child(self.pull_patch(p, d, patch, theme, cx))
            } else {
                main.child(self.pull_discussion(d, p.code_only, theme, cx))
            };
            let ready = p.can_send() && !g.busy();
            let field = div()
                .relative()
                .flex_1()
                .min_w_0()
                .h(px(48.))
                .border_1()
                .border_color(if self.input_surface() == InputSurface::GitMessage {
                    theme.accent
                } else {
                    theme.border
                })
                .rounded_sm()
                .bg(theme.editor)
                .when(p.draft.document.is_empty(), |f| {
                    f.child(
                        div()
                            .absolute()
                            .left(px(12.))
                            .top(px(2.))
                            .text_color(theme.muted)
                            .truncate()
                            .child(p.login_hint()),
                    )
                })
                .child(self.canvas(InputSurface::GitMessage, cx));
            main = main.child(
                div()
                    .flex_none()
                    .bg(theme.sidebar)
                    .border_t_1()
                    .border_color(theme.border)
                    .when(p.target != Target::General, |s| {
                        s.child(
                            row()
                                .child(
                                    div()
                                        .flex_1()
                                        .truncate()
                                        .text_color(theme.accent)
                                        .child(p.target_label()),
                                )
                                .child(button("pull-clear-target", "× Общий", "", theme).on_click(
                                    cx.listener(|v, _, w, cx| {
                                        v.pull_action(Action::Compose(Target::General), w, cx)
                                    }),
                                )),
                        )
                    })
                    .child(
                        row().h(px(58.)).child(field).child(
                            button(
                                "pull-send",
                                "Отправить",
                                &self.shortcut(Command::Commit),
                                theme,
                            )
                            .when(ready, |b| {
                                b.bg(theme.selection)
                                    .text_color(theme.accent)
                                    .on_click(cx.listener(|v, _, w, cx| v.send_pull_comment(w, cx)))
                            })
                            .when(!ready, |b| b.opacity(0.5).cursor_default()),
                        ),
                    ),
            );
        } else {
            main = main.child(
                column()
                    .justify_center()
                    .items_center()
                    .text_color(theme.muted)
                    .child(if p.list.is_empty() {
                        "Pull Requests"
                    } else {
                        "Выберите PR слева или нажмите Enter"
                    }),
            );
        }
        column()
            .child(div().flex().flex_1().min_h_0().child(sidebar).child(main))
            .when(!p.status.is_empty(), |s| {
                s.child(
                    div()
                        .id("pull-status")
                        .flex_none()
                        .max_h(px(55.))
                        .overflow_y_scroll()
                        .border_t_1()
                        .border_color(theme.border)
                        .px_3()
                        .py_1()
                        .text_size(px(12.))
                        .text_color(if p.failed { theme.error } else { theme.muted })
                        .child(p.status.clone()),
                )
            })
    }

    fn pull_discussion(
        &self,
        d: &Details,
        code_only: bool,
        theme: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let feed = div()
            .id((
                if code_only {
                    "pull-inline-feed"
                } else {
                    "pull-feed"
                },
                d.pr.number as usize,
            ))
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .when(!code_only, |s| {
                s.child(
                    div()
                        .p_3()
                        .border_b_1()
                        .border_color(theme.border)
                        .child(div().text_color(theme.accent).child(format!(
                            "{}  ·  {}",
                            author(&d.pr.user),
                            d.pr.status()
                        )))
                        .child(
                            d.pr.body
                                .as_deref()
                                .filter(|s| !s.is_empty())
                                .unwrap_or("Нет описания")
                                .to_owned(),
                        ),
                )
            })
            .children(
                d.notes
                    .iter()
                    .enumerate()
                    .filter(|(_, n)| !code_only || n.path.is_some())
                    .map(|(index, n)| {
                        let date = n.date().get(..16).unwrap_or_default().replace('T', " ");
                        let thread = n.in_reply_to_id.unwrap_or(n.id);
                        let label = match n.state.as_deref() {
                            Some("APPROVED") => " · Одобрено",
                            Some("CHANGES_REQUESTED") => " · Нужны правки",
                            Some("DISMISSED") => " · Отозвано",
                            Some(_) => " · Ревью",
                            _ => "",
                        };
                        div()
                            .px_2()
                            .py_1()
                            .border_b_1()
                            .border_color(theme.border)
                            .when(n.in_reply_to_id.is_some(), |s| {
                                s.ml_5().border_l_2().border_color(theme.selection)
                            })
                            .child(
                                row()
                                    .px_1()
                                    .child(div().text_color(theme.accent).child(author(&n.user)))
                                    .child(
                                        div()
                                            .flex_1()
                                            .truncate()
                                            .text_color(theme.muted)
                                            .text_size(px(11.))
                                            .child(format!("{date}{label}")),
                                    )
                                    .when(n.path.is_some(), |s| {
                                        s.child(
                                            div()
                                                .id(("pull-reply", index))
                                                .px_2()
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(theme.hover))
                                                .child("Ответить")
                                                .on_click(cx.listener(move |v, _, w, cx| {
                                                    v.pull_action(
                                                        Action::Compose(Target::Reply(thread)),
                                                        w,
                                                        cx,
                                                    )
                                                })),
                                        )
                                    }),
                            )
                            .when(n.path.is_some(), |s| {
                                s.child(
                                    div()
                                        .id(("pull-anchor", index))
                                        .bg(theme.panel)
                                        .rounded_sm()
                                        .px_2()
                                        .py_1()
                                        .text_color(theme.accent)
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(theme.selection))
                                        .child(format!("↗  {}", n.label()))
                                        .on_click(cx.listener(move |v, _, w, cx| {
                                            v.pull_action(Action::Jump(index), w, cx)
                                        })),
                                )
                            })
                            .when_some(n.body.clone().filter(|b| !b.is_empty()), |s, body| {
                                s.child(div().px_1().py_1().child(body))
                            })
                    }),
            );
        column().child(feed)
    }

    fn pull_patch(
        &self,
        p: &Panel,
        d: &Details,
        patch: &Patch,
        theme: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let entity = cx.entity();
        let files = uniform_list("pull-file-list", d.files.len(), move |range, _, cx| {
            let Some(p) = entity.read(cx).git.as_ref().map(|g| &g.pulls) else {
                return vec![];
            };
            let Some(d) = &p.details else { return vec![] };
            range
                .filter_map(|i| {
                    let file = d.files.get(i)?;
                    let selected = p.patch.as_ref().and_then(|v| v.file) == Some(i);
                    let entity = entity.clone();
                    Some(
                        div()
                            .id(("pr-file", i))
                            .h(px(42.))
                            .px_2()
                            .cursor_pointer()
                            .when(selected, |s| s.bg(theme.selection))
                            .hover(move |s| s.bg(theme.hover))
                            .child(
                                div().truncate().child(
                                    file.filename
                                        .rsplit('/')
                                        .next()
                                        .unwrap_or_default()
                                        .to_owned(),
                                ),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .truncate()
                                    .text_color(theme.muted)
                                    .child(format!(
                                        "+{}  −{}  {}",
                                        file.additions, file.deletions, file.filename
                                    )),
                            )
                            .on_click(move |_, w, cx| {
                                entity.update(cx, |v, cx| v.pull_action(Action::File(i), w, cx))
                            }),
                    )
                })
                .collect()
        })
        .track_scroll(&p.files)
        .size_full();
        let entity = cx.entity();
        let lines = uniform_list("pull-lines", patch.rows.len(), move |range, _, cx| {
            let Some(patch) = entity
                .read(cx)
                .git
                .as_ref()
                .and_then(|g| g.pulls.patch.as_ref())
            else {
                return vec![];
            };
            range
                .filter_map(|i| {
                    let row = patch.rows.get(i)?;
                    let entity = entity.clone();
                    let color = match (row.old, row.new) {
                        (Some(_), None) => theme.error,
                        (None, Some(_)) => theme.accent,
                        (None, None) => theme.warning,
                        _ => theme.text,
                    };
                    let num = |n: Option<usize>| n.map(|n| n.to_string()).unwrap_or_default();
                    Some(
                        div()
                            .id(("pr-code", i))
                            .h(px(21.))
                            .px_2()
                            .whitespace_nowrap()
                            .font_family(if cfg!(windows) {
                                "Consolas"
                            } else {
                                "DejaVu Sans Mono"
                            })
                            .text_size(px(13.))
                            .text_color(color)
                            .when(patch.selected == Some(i), |s| {
                                s.bg(theme.selection)
                                    .border_l_2()
                                    .border_color(theme.accent)
                            })
                            .when(row.anchor().is_some() && patch.file.is_some(), |s| {
                                s.cursor_pointer()
                                    .hover(move |s| s.bg(theme.hover))
                                    .on_click(move |_, w, cx| {
                                        entity.update(cx, |v, cx| {
                                            v.pull_action(Action::Line(i), w, cx)
                                        })
                                    })
                            })
                            .child(format!(
                                "{:>4} {:>4}  {}",
                                num(row.old),
                                num(row.new),
                                row.text
                            )),
                    )
                })
                .collect()
        })
        .with_width_from_item(patch.widest)
        .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
        .track_scroll(&p.lines)
        .size_full();
        let header = if patch.file.is_none() {
            format!("Исходный фрагмент · {}", patch.path)
        } else {
            patch.path.clone()
        };
        div()
            .flex()
            .flex_1()
            .min_h_0()
            .child(
                div()
                    .w(relative(0.28))
                    .flex_none()
                    .border_r_1()
                    .border_color(theme.border)
                    .child(files),
            )
            .child(
                column()
                    .child(
                        div()
                            .flex_none()
                            .px_2()
                            .py_1()
                            .text_size(px(12.))
                            .truncate()
                            .text_color(if patch.file.is_none() {
                                theme.warning
                            } else {
                                theme.muted
                            })
                            .child(header),
                    )
                    .when(patch.rows.is_empty(), |s| {
                        s.child(
                            div()
                                .p_2()
                                .child("Нет текстового diff. Откройте PR на GitHub."),
                        )
                    })
                    .when(!patch.rows.is_empty(), |s| s.child(column().child(lines)))
                    .when(patch.file.is_some(), |s| {
                        s.child(
                            div()
                                .flex_none()
                                .px_2()
                                .truncate()
                                .text_color(theme.muted)
                                .text_size(px(11.))
                                .child("Нажмите строку для комментария"),
                        )
                    }),
            )
    }
}
