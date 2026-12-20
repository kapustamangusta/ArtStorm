use super::*;
use editor_workspace::git::branches::Kind;

impl ArtStorm {
    pub(super) fn branch_panel(&self, theme: Palette, cx: &mut Context<Self>) -> Div {
        let p = self.git.as_ref().unwrap();
        let b = p.branches.as_ref().unwrap();
        let info = &b.info;
        let entity = cx.entity();
        let focus = self.input_surface();
        let rows = uniform_list("branches-list", info.branches.len(), move |range, _, cx| {
            let Some(b) = entity
                .read(cx)
                .git
                .as_ref()
                .and_then(|p| p.branches.as_ref())
            else {
                return vec![];
            };
            range
                .filter_map(|index| {
                    let branch = b.info.branches.get(index)?;
                    let active = !branch.remote && branch.name == b.info.current;
                    let selected = index == b.selected;
                    let entity = entity.clone();
                    let label = if active {
                        "Текущая"
                    } else if branch.remote {
                        "Удалённая"
                    } else {
                        "Локальная"
                    };
                    Some(
                        div()
                            .id(("branch", index))
                            .h(px(42.))
                            .w_full()
                            .px_2()
                            .flex()
                            .flex_col()
                            .justify_center()
                            .cursor_pointer()
                            .border_l_2()
                            .border_color(if selected && focus == InputSurface::GitList {
                                theme.accent
                            } else {
                                theme.sidebar
                            })
                            .when(selected, |s| s.bg(theme.selection))
                            .hover(move |s| s.bg(theme.hover))
                            .child(
                                div()
                                    .truncate()
                                    .text_color(if active { theme.accent } else { theme.text })
                                    .child(branch.name.clone()),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_color(theme.muted)
                                    .text_size(px(11.))
                                    .child(format!(
                                        "{label} · {}  {}",
                                        &branch.tip[..8],
                                        branch.tracking
                                    )),
                            )
                            .on_click(move |_, window, cx| {
                                entity.update(cx, |view, cx| {
                                    view.focus_git(InputSurface::GitList, window, cx);
                                    if let Some(b) =
                                        view.git.as_mut().and_then(|p| p.branches.as_mut())
                                    {
                                        b.selected = index;
                                    }
                                    cx.notify();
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
        let selected = info.branches.get(b.selected);
        let remote = info.remotes.get(b.remote);
        let name = b.name.document.snapshot().text();
        let action = |id, label: &'static str, kind, cx: &mut Context<Self>| {
            let enabled = !p.busy() && info.plan(kind, b.selected, &name, b.remote).is_ok();
            button(id, label, "", theme)
                .when(enabled, |s| {
                    s.bg(theme.panel).text_color(theme.accent).on_click(
                        cx.listener(move |view, _, window, cx| {
                            view.branch_action(kind, window, cx)
                        }),
                    )
                })
                .when(!enabled, |s| s.opacity(0.5).cursor_default())
        };
        let row = || div().flex().items_center().gap_1().flex_none().min_w_0();
        let current = if info.current.is_empty() {
            "Ветки Git".to_owned()
        } else {
            format!("Текущая ветка · {}", info.current)
        };
        let output = if p.loading() {
            "Обновление веток…".to_owned()
        } else if !p.output.is_empty() {
            p.output.clone()
        } else if info.merging {
            "Завершите слияние в «Изменениях» или отмените его.".into()
        } else {
            "Стрелки выбирают ветку. Enter переключает ветку, Tab переводит фокус в поле имени."
                .into()
        };
        let remote_button = button(
            "select-remote",
            remote.map_or("Нет удалённых", String::as_str),
            if info.remotes.len() > 1 { "▾" } else { "" },
            theme,
        )
        .when(info.remotes.len() > 1, |s| {
            s.on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, event: &MouseDownEvent, _, cx| {
                    let Some(b) = view.git.as_ref().and_then(|p| p.branches.as_ref()) else {
                        return;
                    };
                    let items = b
                        .info
                        .remotes
                        .iter()
                        .enumerate()
                        .map(|(index, name)| {
                            MenuItem::new(name.clone(), move |view, _, cx| {
                                if let Some(b) = view.git.as_mut().and_then(|p| p.branches.as_mut())
                                {
                                    b.remote = index;
                                }
                                cx.notify();
                            })
                        })
                        .collect();
                    view.show_context_menu(event.position, vec![items], cx);
                }),
            )
        });
        let field = div()
            .flex_1()
            .min_w_0()
            .relative()
            .h(px(29.))
            .rounded_sm()
            .bg(theme.panel)
            .border_1()
            .border_color(if focus == InputSurface::GitMessage {
                theme.accent
            } else {
                theme.border
            })
            .when(name.is_empty(), |field| {
                field.child(
                    div()
                        .absolute()
                        .left(px(12.))
                        .top(px(3.))
                        .truncate()
                        .text_color(theme.muted)
                        .child("Новое имя ветки"),
                )
            })
            .child(self.canvas(InputSurface::GitMessage, cx));
        let controls = div()
            .id("branch-controls")
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_2()
            .px_3()
            .py_2()
            .bg(theme.editor)
            .overflow_scroll()
            .child(
                row()
                    .child(
                        div()
                            .flex_1()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(current),
                    )
                    .when(info.merging, |r| {
                        r.child(action("abort-merge", "Отменить слияние", Kind::Abort, cx))
                    }),
            )
            .child(
                row()
                    .child(remote_button)
                    .child(div().flex_1().truncate().text_color(theme.muted).child(
                        remote.map_or(String::new(), |r| format!("/ {}", info.destination(r))),
                    ))
                    .child(action("fetch", "Fetch", Kind::Fetch, cx))
                    .child(action("pull", "Pull", Kind::Pull, cx))
                    .child(action("push", "Push", Kind::Push, cx)),
            )
            .child(
                div()
                    .flex_none()
                    .border_t_1()
                    .border_color(theme.border)
                    .pt_1()
                    .truncate()
                    .child(selected.map_or_else(
                        || "Нет веток · создайте первый коммит".into(),
                        |s| format!("Выбрана · {}", s.name),
                    )),
            )
            .child(
                row()
                    .child(action("switch", "Переключиться", Kind::Switch, cx))
                    .child(action("merge", "Слить в текущую", Kind::Merge, cx))
                    .child(action("delete", "Удалить", Kind::Delete, cx)),
            )
            .child(
                row()
                    .child(field)
                    .child(action("create", "Создать и перейти", Kind::Create, cx))
                    .child(action("rename", "Переименовать", Kind::Rename, cx)),
            );
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .w(relative(0.32))
                            .flex_none()
                            .flex()
                            .flex_col()
                            .border_r_1()
                            .border_color(theme.border)
                            .child(
                                div()
                                    .px_2()
                                    .h(px(24.))
                                    .text_color(theme.muted)
                                    .truncate()
                                    .child(format!("Ветки · {}", info.branches.len())),
                            )
                            .child(rows),
                    )
                    .child(controls),
            )
            .child(
                div()
                    .id("branch-output")
                    .max_h(px(60.))
                    .flex_none()
                    .overflow_y_scroll()
                    .border_t_1()
                    .border_color(theme.border)
                    .px_3()
                    .py_1()
                    .text_size(px(12.))
                    .text_color(if p.failed { theme.error } else { theme.muted })
                    .child(output),
            )
    }
}
