mod session;

use std::{ops::Range, time::Duration};

use gpui::{
    Bounds, Context, Div, ElementInputHandler, Entity, EntityInputHandler, FocusHandle,
    KeyDownEvent, MouseButton, Pixels, Point, Task, TextAlign, TextRun, UTF16Selection, Window,
    canvas, div, fill, font, point, prelude::*, px, relative, size,
};
use portable_pty::PtySize;

use crate::{
    ArtStorm,
    editor::{Command, code_font},
    npm::Script,
    ui::{BottomTool, Palette, button},
};
use session::{INITIAL_SIZE, Launch, Session, Status};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tab {
    Shell,
    Npm,
}

pub(crate) struct Terminal {
    session: Session,
    focus: FocusHandle,
    size: PtySize,
    _updates: Task<()>,
}

impl ArtStorm {
    pub(crate) fn toggle_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.bottom_tool == Some(BottomTool::Terminal) {
            self.hide_terminal(window, cx);
        } else if self.terminal_tab == Tab::Npm {
            self.show_terminal_tab(Tab::Npm, window, cx);
        } else {
            self.show_shell(window, cx);
        }
    }

    fn show_shell(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            return;
        };
        if self.terminal.is_none() {
            self.terminal = self.create_terminal(Launch::Shell(root), cx);
        }
        self.show_terminal_tab(Tab::Shell, window, cx);
    }

    pub(crate) fn run_npm_script(
        &mut self,
        script: Script,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(terminal) = &self.npm_terminal {
            terminal.read(cx).session.run_script(script);
        } else {
            self.npm_terminal = self.create_terminal(Launch::Npm(script), cx);
            if self.npm_terminal.is_none() {
                return;
            }
        }
        self.show_terminal_tab(Tab::Npm, window, cx);
    }

    pub(crate) fn npm_script_running(&self, cx: &Context<Self>) -> bool {
        self.npm_terminal.as_ref().is_some_and(|terminal| {
            matches!(
                terminal.read(cx).session.screen.lock().unwrap().status,
                Status::Starting | Status::Running
            )
        })
    }

    pub(crate) fn stop_npm_script(&mut self, cx: &mut Context<Self>) {
        if let Some(terminal) = &self.npm_terminal {
            terminal.read(cx).session.stop_script();
        }
    }

    pub(crate) fn restart_npm_script(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(terminal) = &self.npm_terminal {
            terminal.read(cx).session.restart_script();
            self.show_terminal_tab(Tab::Npm, window, cx);
        }
    }

    fn create_terminal(
        &mut self,
        launch: Launch,
        cx: &mut Context<Self>,
    ) -> Option<Entity<Terminal>> {
        let (sender, receiver) = async_channel::bounded(1);
        let session = match Session::spawn(launch, sender) {
            Ok(session) => session,
            Err(error) => {
                self.report(format!("Не удалось открыть терминал: {error}"), cx);
                return None;
            }
        };
        let executor = cx.background_executor().clone();
        let updates = cx.spawn(async move |view, cx| {
            while receiver.recv().await.is_ok() {
                executor.timer(Duration::from_millis(16)).await;
                let _ = receiver.try_recv();
                if view.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });
        let focus = cx.focus_handle();
        Some(cx.new(|_| Terminal {
            session,
            focus,
            size: INITIAL_SIZE,
            _updates: updates,
        }))
    }

    fn active_terminal(&self) -> Option<&Entity<Terminal>> {
        if self.bottom_tool != Some(BottomTool::Terminal) {
            return None;
        }
        match self.terminal_tab {
            Tab::Shell => self.terminal.as_ref(),
            Tab::Npm => self.npm_terminal.as_ref(),
        }
    }

    fn show_terminal_tab(&mut self, tab: Tab, window: &mut Window, cx: &mut Context<Self>) {
        let terminal = match tab {
            Tab::Shell => &self.terminal,
            Tab::Npm => &self.npm_terminal,
        };
        if let Some(terminal) = terminal {
            let focus = terminal.read(cx).focus.clone();
            self.terminal_tab = tab;
            self.bottom_tool = Some(BottomTool::Terminal);
            self.focus_terminal(&focus, window, cx);
        }
    }

    fn hide_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.bottom_tool == Some(BottomTool::Terminal) {
            self.toggle_bottom_tool(BottomTool::Terminal, window, cx);
        }
    }

    fn close_shell(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.hide_terminal(window, cx);
        self.terminal = None;
        if self.npm_terminal.is_some() {
            self.show_terminal_tab(Tab::Npm, window, cx);
        }
    }

    pub(crate) fn reset_terminals(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.hide_terminal(window, cx);
        self.terminal = None;
        self.npm_terminal = None;
        self.terminal_tab = Tab::Shell;
    }

    pub(crate) fn terminal_focused(&self, window: &Window, cx: &Context<Self>) -> bool {
        self.active_terminal()
            .is_some_and(|terminal| terminal.read(cx).focus.is_focused(window))
    }

    pub(crate) fn active_terminal_focus(&self, cx: &Context<Self>) -> Option<FocusHandle> {
        self.active_terminal()
            .map(|terminal| terminal.read(cx).focus.clone())
    }

    pub(crate) fn terminal_panel(&self, theme: Palette, cx: &mut Context<Self>) -> Option<Div> {
        let terminal = self.active_terminal()?.clone();
        let selected = self.terminal_tab;
        let tabs = div()
            .flex()
            .items_center()
            .gap_1()
            .when(self.root.is_some(), |tabs| {
                tabs.child(
                    button("shell-tab", "Оболочка", "", theme)
                        .when(selected == Tab::Shell, |tab| tab.bg(theme.selection))
                        .on_click(cx.listener(|view, _, window, cx| view.show_shell(window, cx))),
                )
            })
            .when(self.npm_terminal.is_some(), |tabs| {
                tabs.child(
                    button("npm-tab", "npm", "", theme)
                        .when(selected == Tab::Npm, |tab| tab.bg(theme.selection))
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.show_terminal_tab(Tab::Npm, window, cx);
                        })),
                )
            });
        Some(Terminal::panel(terminal, tabs, self, theme, cx))
    }

    fn focus_terminal(&mut self, focus: &FocusHandle, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_input_composition(window, cx);
        self.close_picker(window, cx);
        self.dismiss_context_menu(cx);
        self.suggestions = None;
        self.dragging = false;
        if let Some(find) = &mut self.find {
            find.focused = None;
        }
        focus.focus(window, cx);
        cx.notify();
    }
}

impl Terminal {
    pub(crate) fn panel(
        terminal: Entity<Self>,
        tabs: Div,
        app: &ArtStorm,
        theme: Palette,
        cx: &mut Context<ArtStorm>,
    ) -> Div {
        let view = terminal.read(cx);
        let focus = view.focus.clone();
        let paint_focus = focus.clone();
        let (script, status, can_stop) = {
            let screen = view.session.screen.lock().unwrap();
            let npm = screen.script.is_some();
            let status = match &screen.status {
                Status::Starting if npm => "Запуск npm…".to_string(),
                Status::Starting => "Запуск оболочки…".to_string(),
                Status::Running if npm => "Выполняется".to_string(),
                Status::Running => String::new(),
                Status::Stopping => "Остановка…".to_string(),
                Status::Done(message) => message.clone(),
            };
            (
                screen.script.clone(),
                status,
                matches!(screen.status, Status::Running | Status::Starting),
            )
        };
        let layout = terminal.clone();
        let input = terminal.clone();
        let scroll = terminal.clone();
        let font_size = px(app.font_size);
        let line_height = font_size * 1.35;
        let surface = canvas(
            move |bounds, window, cx| {
                let font = font(code_font());
                let shape = |text: String| {
                    let run = TextRun {
                        len: text.len(),
                        font: font.clone(),
                        color: theme.text,
                        ..Default::default()
                    };
                    window
                        .text_system()
                        .shape_line(text.into(), font_size, &[run], None)
                };
                let cell_width = shape("M".into()).width;
                let cols = (f32::from(bounds.size.width / cell_width) as u16).clamp(2, 500);
                let rows = (f32::from(bounds.size.height / line_height) as u16).clamp(2, 100);
                let (lines, caret) = layout.update(cx, |terminal, _| {
                    let new_size = PtySize {
                        rows,
                        cols,
                        pixel_width: 0,
                        pixel_height: 0,
                    };
                    if terminal.size != new_size {
                        terminal.size = new_size;
                        terminal.session.resize(new_size);
                    }
                    let state = terminal.session.screen.lock().unwrap();
                    let screen = state.parser.screen();
                    let lines: Vec<_> = screen.rows(0, screen.size().1).take(rows.into()).collect();
                    let caret = (matches!(state.status, Status::Running)
                        && screen.scrollback() == 0
                        && !screen.hide_cursor())
                    .then(|| screen.cursor_position());
                    (lines, caret)
                });
                let lines = lines.into_iter().map(shape).collect::<Vec<_>>();
                (lines, caret, cell_width)
            },
            move |bounds, (lines, caret, cell_width), window, cx| {
                let focused = paint_focus.is_focused(window);
                if focused {
                    window.handle_input(
                        &paint_focus,
                        ElementInputHandler::new(bounds, terminal.clone()),
                        cx,
                    );
                }
                for (row, line) in lines.into_iter().enumerate() {
                    let origin = bounds.origin + point(px(0.), line_height * row as f32);
                    let _ = line.paint(origin, line_height, TextAlign::Left, None, window, cx);
                }
                if focused && let Some((row, col)) = caret {
                    let origin = bounds.origin
                        + point(cell_width * f32::from(col), line_height * f32::from(row));
                    window.paint_quad(fill(
                        Bounds::new(origin, size(px(2.), line_height)),
                        theme.accent,
                    ));
                }
            },
        )
        .size_full();

        div()
            .flex()
            .flex_col()
            .flex_none()
            .h(relative(0.35))
            .border_t_1()
            .border_color(theme.border)
            .bg(theme.panel)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_2()
                    .min_h(px(32.))
                    .flex_wrap()
                    .flex_none()
                    .child(tabs)
                    .child(div().flex_1().min_w_0())
                    .when(script.is_some(), |header| {
                        header
                            .when(can_stop, |header| {
                                header.child(
                                    button(
                                        "stop-npm",
                                        "Остановить",
                                        &app.shortcut(Command::StopNpmScript),
                                        theme,
                                    )
                                    .on_click(cx.listener(
                                        |view, _, window, cx| {
                                            view.command(Command::StopNpmScript, window, cx)
                                        },
                                    )),
                                )
                            })
                            .child(
                                button(
                                    "restart-npm",
                                    "Запустить снова",
                                    &app.shortcut(Command::RestartNpmScript),
                                    theme,
                                )
                                .on_click(cx.listener(
                                    |view, _, window, cx| {
                                        view.command(Command::RestartNpmScript, window, cx)
                                    },
                                )),
                            )
                    })
                    .when(script.is_none(), |header| {
                        header.child(
                            button("close-shell", "Закрыть оболочку", "", theme).on_click(
                                cx.listener(|view, _, window, cx| view.close_shell(window, cx)),
                            ),
                        )
                    })
                    .child(button("hide-terminal", "Скрыть", "", theme).on_click(
                        cx.listener(|view, _, window, cx| view.hide_terminal(window, cx)),
                    )),
            )
            .when(script.is_some() || !status.is_empty(), |panel| {
                let info = match script {
                    Some(script) => {
                        format!("npm run {} · {} · {status}", script.name, script.package)
                    }
                    None => status,
                };
                panel.child(
                    div()
                        .px_2()
                        .pb_1()
                        .truncate()
                        .text_color(theme.muted)
                        .child(info),
                )
            })
            .child(
                div()
                    .track_focus(&focus)
                    .flex_1()
                    .min_h_0()
                    .mx_2()
                    .mb_2()
                    .overflow_hidden()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, window, cx| {
                            view.focus_terminal(&focus, window, cx);
                        }),
                    )
                    .on_key_down(cx.listener(move |_, event, window, cx| {
                        input.update(cx, |terminal, cx| terminal.key_down(event, window, cx));
                    }))
                    .on_scroll_wheel(cx.listener(
                        move |_, event: &gpui::ScrollWheelEvent, _, cx| {
                            let rows =
                                f32::from(event.delta.pixel_delta(line_height).y / line_height);
                            scroll.read(cx).scroll(rows.round() as isize);
                            cx.notify();
                        },
                    ))
                    .child(surface),
            )
    }

    fn scroll(&self, rows: isize) {
        let mut state = self.session.screen.lock().unwrap();
        let screen = state.parser.screen_mut();
        screen.set_scrollback(screen.scrollback().saturating_add_signed(rows));
    }

    fn paste(&self, text: &str) {
        let bracketed = self
            .session
            .screen
            .lock()
            .unwrap()
            .parser
            .screen()
            .bracketed_paste();
        let text = text.replace("\r\n", "\n");
        let bytes = if bracketed {
            format!("\x1b[200~{text}\x1b[201~").into_bytes()
        } else {
            text.replace('\n', "\r").into_bytes()
        };
        self.session.write(bytes);
    }

    fn key_down(&self, event: &KeyDownEvent, window: &Window, cx: &mut Context<Self>) {
        if !self.focus.is_focused(window) {
            return;
        }
        let key = event.keystroke.key.as_str();
        let modifiers = event.keystroke.modifiers;
        if modifiers.control && modifiers.shift && key.eq_ignore_ascii_case("v") {
            if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                self.paste(&text);
            }
            cx.stop_propagation();
            return;
        }
        let bytes = if modifiers.control
            && !modifiers.alt
            && !modifiers.platform
            && let [letter] = key.as_bytes()
            && letter.is_ascii_alphabetic()
        {
            Some(vec![letter.to_ascii_lowercase() - b'a' + 1])
        } else if !modifiers.control && !modifiers.platform && !modifiers.alt {
            let application_cursor = self
                .session
                .screen
                .lock()
                .unwrap()
                .parser
                .screen()
                .application_cursor();
            match key {
                "enter" => Some(b"\r".to_vec()),
                "tab" if modifiers.shift => Some(b"\x1b[Z".to_vec()),
                "tab" => Some(b"\t".to_vec()),
                "backspace" => Some(b"\x7f".to_vec()),
                "delete" => Some(b"\x1b[3~".to_vec()),
                "escape" => Some(b"\x1b".to_vec()),
                "pageup" => Some(b"\x1b[5~".to_vec()),
                "pagedown" => Some(b"\x1b[6~".to_vec()),
                "up" | "down" | "right" | "left" | "home" | "end" => {
                    let suffix = match key {
                        "up" => b'A',
                        "down" => b'B',
                        "right" => b'C',
                        "left" => b'D',
                        "home" => b'H',
                        _ => b'F',
                    };
                    Some(vec![
                        0x1b,
                        if application_cursor { b'O' } else { b'[' },
                        suffix,
                    ])
                }
                _ => None,
            }
        } else {
            None
        };
        if let Some(bytes) = bytes {
            self.session.write(bytes);
            cx.stop_propagation();
        }
    }
}

impl EntityInputHandler for Terminal {
    fn text_for_range(
        &mut self,
        _: Range<usize>,
        _: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: 0..0,
            reversed: false,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        None
    }

    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {}

    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
        self.session.write(text.as_bytes().to_vec());
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        _: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
    }

    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        Some(bounds)
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}
