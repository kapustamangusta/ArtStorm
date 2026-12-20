use super::*;
use editor_workspace::git::conflicts::{Choice, Resolution};

impl ArtStorm {
    pub(super) fn conflict_panel(&self, theme: Palette, cx: &mut Context<Self>) -> Div {
        let p = self.git.as_ref().unwrap();
        let conflict = p.conflict().unwrap();
        let decisions = &p.decisions;
        let index = decisions.index;
        let block = conflict.blocks.get(index);
        let choice = decisions.choices.get(index).copied().flatten();
        let path = conflict.change.path.clone();
        let side = |id: &'static str, title: &'static str, body: &str, selected: bool| {
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .bg(theme.editor)
                .border_1()
                .border_color(if selected { theme.accent } else { theme.border })
                .child(
                    div()
                        .h(px(22.))
                        .flex_none()
                        .px_2()
                        .bg(theme.panel)
                        .text_color(if selected { theme.accent } else { theme.muted })
                        .truncate()
                        .child(title),
                )
                .child(
                    div()
                        .id((id, index))
                        .flex_1()
                        .min_h_0()
                        .overflow_scroll()
                        .px_2()
                        .font_family(if cfg!(windows) {
                            "Consolas"
                        } else {
                            "DejaVu Sans Mono"
                        })
                        .text_size(px(12.))
                        .whitespace_nowrap()
                        .child(if body.is_empty() {
                            "∅".to_owned()
                        } else {
                            body.to_owned()
                        }),
                )
        };
        let choose = |id, label: &'static str, side: Choice, cx: &mut Context<Self>| {
            button(id, label, "", theme)
                .bg(if choice == Some(side) {
                    theme.selection
                } else {
                    theme.panel
                })
                .text_color(theme.accent)
                .on_click(cx.listener(move |view, _, _, cx| view.choose_block(side, cx)))
        };
        let whole = |id, side: Choice, cx: &mut Context<Self>| {
            let label = match (side, conflict.deleted(side)) {
                (Choice::Ours, true) => "Удалить (наша)",
                (Choice::Theirs, true) => "Удалить (входящая)",
                (Choice::Ours, false) => "Весь наш файл",
                _ => "Весь входящий",
            };
            button(id, label, "", theme).on_click(cx.listener(move |view, _, window, cx| {
                view.resolve_conflict(Resolution::Whole(side), window, cx)
            }))
        };
        let done = conflict.manual
            || (!decisions.choices.is_empty() && decisions.choices.iter().all(Option::is_some));
        let row = || {
            div()
                .flex()
                .gap_1()
                .items_center()
                .flex_none()
                .px_1()
                .h(px(29.))
        };
        let mut panel =
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .bg(theme.sidebar)
                .child(
                    row()
                        .child(
                            div()
                                .flex_1()
                                .truncate()
                                .text_color(theme.warning)
                                .child(format!("Конфликт · {}", path.display())),
                        )
                        .when(block.is_some(), |bar| {
                            bar.child(button("prev-conflict", "‹", "", theme).on_click(
                                cx.listener(|view, _, window, cx| {
                                    view.command(Command::MoveHunk(-1), window, cx)
                                }),
                            ))
                            .child(format!("{} / {}", index + 1, conflict.blocks.len()))
                            .child(
                                button("next-conflict", "›", "", theme).on_click(cx.listener(
                                    |view, _, window, cx| {
                                        view.command(Command::MoveHunk(1), window, cx)
                                    },
                                )),
                            )
                        })
                        .child(
                            button("manual", "В редакторе", "", theme).on_click(cx.listener(
                                move |view, _, window, cx| {
                                    if let Some(root) = &view.root {
                                        view.open_file(root.join(&path), None, window, cx);
                                    }
                                },
                            )),
                        ),
                );
        if let Some(block) = block {
            let result = choice.map(|c| block.result(c)).unwrap_or_else(|| {
                block
                    .base
                    .clone()
                    .unwrap_or_else(|| "Выберите версию".into())
            });
            panel =
                panel
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_h_0()
                            .child(side(
                                "ours",
                                "Наша",
                                &block.ours,
                                matches!(choice, Some(Choice::Ours | Choice::Both)),
                            ))
                            .child(side(
                                "result",
                                if choice.is_none() && block.base.is_some() {
                                    "База"
                                } else {
                                    "Результат"
                                },
                                &result,
                                choice.is_some(),
                            ))
                            .child(side(
                                "theirs",
                                "Входящая",
                                &block.theirs,
                                matches!(choice, Some(Choice::Theirs | Choice::Both)),
                            )),
                    )
                    .child(
                        row()
                            .child(choose("ours-block", "Наша", Choice::Ours, cx))
                            .child(choose("both-block", "Обе", Choice::Both, cx))
                            .child(choose("theirs-block", "Входящая", Choice::Theirs, cx))
                            .child(div().flex_1().truncate().text_color(theme.muted).child(
                                format!(
                                    "Осталось · {}",
                                    decisions.choices.iter().filter(|v| v.is_none()).count()
                                ),
                            )),
                    );
        } else {
            panel = panel.child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(side("ours", "Наша", &conflict.ours, false))
                    .child(side("theirs", "Входящая", &conflict.theirs, false)),
            );
        }
        panel.child(
            row()
                .child(whole("ours-file", Choice::Ours, cx))
                .child(whole("theirs-file", Choice::Theirs, cx))
                .child(div().flex_1())
                .child(
                    button(
                        "resolve",
                        if conflict.manual {
                            "Отметить решённым"
                        } else {
                            "Применить"
                        },
                        "",
                        theme,
                    )
                    .when(done && !p.busy(), |s| {
                        s.bg(theme.selection)
                            .text_color(theme.accent)
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.command(Command::ApplyHunk, window, cx)
                            }))
                    })
                    .when(!done || p.busy(), |s| s.opacity(0.5).cursor_default()),
                ),
        )
    }
}
