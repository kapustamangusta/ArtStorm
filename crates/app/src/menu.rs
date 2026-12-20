use gpui::{
    ClipboardItem, Context, Pixels, Point, ScrollHandle, Window, anchored, deferred, div,
    prelude::*, px,
};
use std::rc::Rc;

use crate::{
    ArtStorm, PickerMode, PickerResult,
    editor::{Command, InputSurface},
    pane::{PaneId, SplitDirection},
    project::TreeRow,
    quick_fix::{QuickFixRequest, QuickFixTarget},
    ui::Palette,
};

type MenuAction = Box<dyn FnOnce(&mut ArtStorm, &mut Window, &mut Context<ArtStorm>)>;

pub(crate) struct MenuItem {
    label: gpui::SharedString,
    shortcut: String,
    enabled: bool,
    action: MenuAction,
}

impl MenuItem {
    pub fn new(
        label: impl Into<gpui::SharedString>,
        action: impl FnOnce(&mut ArtStorm, &mut Window, &mut Context<ArtStorm>) + 'static,
    ) -> Self {
        Self {
            label: label.into(),
            shortcut: String::new(),
            enabled: true,
            action: Box::new(action),
        }
    }

    pub fn shortcut(mut self, shortcut: impl Into<String>) -> Self {
        self.shortcut = shortcut.into();
        self
    }

    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    pub fn copy(label: &'static str, text: String) -> Self {
        Self::new(label, move |_, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(text))
        })
    }
}

pub(crate) struct ContextMenu {
    position: Point<Pixels>,
    items: Vec<(bool, MenuItem)>,
    pub selected: Option<usize>,
    scroll: ScrollHandle,
    pub(crate) quick_fixes: Option<Rc<QuickFixRequest>>,
}

impl ArtStorm {
    pub(crate) fn show_context_menu(
        &mut self,
        position: Point<Pixels>,
        groups: Vec<Vec<MenuItem>>,
        cx: &mut Context<Self>,
    ) {
        let items: Vec<_> = groups
            .into_iter()
            .filter(|group| !group.is_empty())
            .enumerate()
            .flat_map(|(group, items)| {
                items
                    .into_iter()
                    .enumerate()
                    .map(move |(index, item)| (group > 0 && index == 0, item))
            })
            .collect();
        self.dragging = false;
        self.context_menu = (!items.is_empty()).then(|| ContextMenu {
            position,
            items,
            selected: None,
            scroll: ScrollHandle::new(),
            quick_fixes: None,
        });
        cx.notify();
    }

    pub(crate) fn show_menu_with_quick_fixes(
        &mut self,
        position: Point<Pixels>,
        mut groups: Vec<Vec<MenuItem>>,
        target: Option<QuickFixTarget>,
        cx: &mut Context<Self>,
    ) {
        let request = target.and_then(|target| self.request_quick_fixes(target));
        if request.is_some() {
            groups.insert(
                0,
                vec![MenuItem::new("Поиск быстрых исправлений…", |_, _, _| {}).enabled(false)],
            );
        }
        self.show_context_menu(position, groups, cx);
        if let Some(menu) = &mut self.context_menu {
            menu.quick_fixes = request;
        }
    }

    pub(crate) fn replace_quick_fix_items(&mut self, items: Vec<MenuItem>, cx: &mut Context<Self>) {
        let menu = self.context_menu.as_mut().unwrap();
        menu.quick_fixes = None;
        let count = items.len();
        menu.items
            .splice(0..1, items.into_iter().map(|item| (false, item)));
        if let Some((divider, _)) = menu.items.get_mut(count) {
            *divider = true;
        }
        menu.selected = menu.selected.map(|index| index.saturating_sub(1) + count);
        cx.notify();
    }

    pub(crate) fn dismiss_context_menu(&mut self, cx: &mut Context<Self>) {
        if self.context_menu.take().is_some() {
            cx.notify();
        }
    }

    pub(crate) fn move_context_menu_selection(&mut self, direction: isize, cx: &mut Context<Self>) {
        let Some(menu) = &mut self.context_menu else {
            return;
        };
        let count = menu.items.len() as isize;
        let start = menu
            .selected
            .map_or(if direction < 0 { 0 } else { -1 }, |index| index as isize);
        menu.selected = (1..=count)
            .map(|step| (start + step * direction).rem_euclid(count) as usize)
            .find(|&index| menu.items[index].1.enabled);
        if let Some(selected) = menu.selected {
            menu.scroll.scroll_to_item(selected);
        }
        cx.notify();
    }

    pub(crate) fn run_context_menu_item(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .context_menu
            .as_ref()
            .and_then(|menu| menu.items.get(index))
            .is_some_and(|(_, item)| item.enabled)
        {
            let menu = self.context_menu.take().unwrap();
            if let Some((_, item)) = menu.items.into_iter().nth(index) {
                (item.action)(self, window, cx);
            }
            cx.notify();
        }
    }

    pub(crate) fn context_menu_overlay(
        &self,
        theme: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let menu = self.context_menu.as_ref()?;
        let items = menu
            .items
            .iter()
            .enumerate()
            .map(|(index, (divider, item))| {
                let row = div()
                    .id(("context-action", index))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_2()
                    .h(px(26.))
                    .rounded_sm()
                    .text_color(if item.enabled {
                        theme.text
                    } else {
                        theme.muted
                    })
                    .when(menu.selected == Some(index), |row| row.bg(theme.selection))
                    .when(item.enabled, |row| {
                        row.cursor_pointer()
                            .hover(move |style| style.bg(theme.hover))
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.run_context_menu_item(index, window, cx);
                            }))
                    })
                    .child(div().truncate().child(item.label.clone()))
                    .when(!item.shortcut.is_empty(), |row| {
                        row.child(
                            div()
                                .flex_none()
                                .text_color(theme.muted)
                                .text_size(px(11.))
                                .child(item.shortcut.clone()),
                        )
                    });
                div()
                    .flex_none()
                    .px_1()
                    .when(*divider, |group| {
                        group.child(div().mx_2().my_1().h(px(1.)).bg(theme.border))
                    })
                    .child(row)
            })
            .collect::<Vec<_>>();
        Some(
            deferred(
                anchored()
                    .position(menu.position)
                    .snap_to_window_with_margin(px(5.))
                    .child(
                        div()
                            .id("context-menu")
                            .w(px(332.).min((window.viewport_size().width - px(10.)).max(px(1.))))
                            .max_h(
                                px(610.).min((window.viewport_size().height - px(10.)).max(px(1.))),
                            )
                            .flex()
                            .flex_col()
                            .py_1()
                            .overflow_y_scroll()
                            .track_scroll(&menu.scroll)
                            .occlude()
                            .rounded_md()
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.panel)
                            .shadow_lg()
                            .on_mouse_down_out(
                                cx.listener(|view, _, _, cx| view.dismiss_context_menu(cx)),
                            )
                            .children(items),
                    ),
            )
            .priority(1),
        )
    }

    pub(crate) fn open_input_menu(
        &mut self,
        surface: InputSurface,
        position: Point<Pixels>,
        byte: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        use Command::*;
        let has_selection = self.input().is_some_and(|document| {
            document
                .selections()
                .entries()
                .iter()
                .any(|cursor| !cursor.selection.range().is_empty())
        });
        let mut editing = self
            .menu_commands(&[Cut, Copy], true)
            .into_iter()
            .map(|item| item.enabled(has_selection))
            .collect::<Vec<_>>();
        editing.extend(self.menu_commands(&[Paste, SelectAll], true));
        let mut groups = vec![self.menu_commands(&[Undo, Redo], true), editing];
        match surface {
            InputSurface::Editor(_) => {
                groups.push(self.menu_commands(
                    &[
                        FindInFile,
                        ReplaceInFile,
                        SelectOccurrences(false),
                        SelectOccurrences(true),
                        AddCursor(-1),
                        AddCursor(1),
                    ],
                    false,
                ));
                groups.push(self.menu_commands(
                    &[
                        Definition,
                        FindReferences,
                        RenameSymbol,
                        FindSymbol,
                        Complete,
                        Format,
                        ToggleFold,
                    ],
                    false,
                ));
                groups.push(self.menu_commands(&[Save, Diagnostics], false));
            }
            InputSurface::GitMessage | InputSurface::GitList => {}
            InputSurface::Find(_) => groups.push(self.find_menu_actions()),
            InputSurface::Picker => groups.push(self.picker_menu_actions()),
        }
        let target = match surface {
            InputSurface::Editor(_) => byte.map(QuickFixTarget::Pointer),
            _ => None,
        };
        self.show_menu_with_quick_fixes(position, groups, target, cx);
    }

    pub(crate) fn open_project_menu(
        &mut self,
        row: Option<TreeRow>,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        use Command::*;
        let project_commands = if row.is_some() {
            &[Picker, FindText, Index, Git][..]
        } else {
            &[
                OpenFolder,
                OpenFile,
                Picker,
                FindText,
                Index,
                Git,
                ProjectSettings,
            ][..]
        };
        let mut item_group = Vec::new();
        if let Some(row) = row
            && let Some(root) = &self.root
        {
            let path = root.join(&row.path);
            let relative = row.path.to_string_lossy().into_owned();
            let label = if !row.directory {
                "Открыть файл"
            } else if self.expanded.contains(&row.path) {
                "Свернуть папку"
            } else {
                "Развернуть папку"
            };
            item_group.push(MenuItem::new(label, move |view, window, cx| {
                view.tree_click(row, window, cx);
            }));
            item_group.push(MenuItem::copy(
                "Копировать путь",
                path.to_string_lossy().into_owned(),
            ));
            item_group.push(MenuItem::copy("Копировать относительный путь", relative));
        }
        self.show_context_menu(
            position,
            vec![item_group, self.menu_commands(project_commands, false)],
            cx,
        );
    }

    pub(crate) fn open_tab_menu(
        &mut self,
        pane: PaneId,
        id: u64,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.buffer(id) else { return };
        let mut tab_items = vec![
            MenuItem::new("Сохранить файл", move |view, window, cx| {
                view.save_tab(id, window, cx)
            })
            .shortcut(self.shortcut(Command::Save))
            .enabled(tab.file.dirty() && !tab.saving),
            MenuItem::new("Закрыть вкладку", move |view, window, cx| {
                view.close_tab(pane, id, window, cx)
            })
            .shortcut(self.shortcut(Command::CloseTab)),
            MenuItem::copy(
                "Копировать путь",
                tab.file.path.to_string_lossy().into_owned(),
            ),
        ];
        if let Some(relative) = self
            .root
            .as_ref()
            .and_then(|root| tab.file.path.strip_prefix(root).ok())
        {
            tab_items.push(MenuItem::copy(
                "Копировать относительный путь",
                relative.to_string_lossy().into_owned(),
            ));
        }
        let layouts = if self.panes.len() == 1 {
            [
                (SplitDirection::Right, "Разделить редактор вправо"),
                (SplitDirection::Down, "Разделить редактор вниз"),
            ]
            .into_iter()
            .map(|(direction, label)| {
                MenuItem::new(label, move |view, window, cx| {
                    view.select_tab(pane, id, window, cx);
                    view.split(direction, window, cx);
                })
                .shortcut(self.shortcut(Command::Split(direction)))
            })
            .collect()
        } else {
            self.menu_commands(&[Command::NextPane, Command::MergePanes], false)
        };
        self.show_context_menu(position, vec![tab_items, layouts], cx);
    }

    pub(crate) fn open_workspace_menu(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        use Command::*;
        let layouts = if self.panes.len() == 1 {
            self.menu_commands(
                &[Split(SplitDirection::Right), Split(SplitDirection::Down)],
                false,
            )
        } else {
            self.menu_commands(&[NextPane, MergePanes], false)
        };
        self.show_context_menu(
            position,
            vec![
                vec![
                    MenuItem::new("Палитра команд", |view, window, cx| {
                        view.open_picker(PickerMode::Commands, window, cx)
                    })
                    .shortcut(self.shortcut(CommandPalette)),
                ],
                self.menu_commands(
                    &[OpenFolder, OpenFile, Picker, FindText, Save, Index],
                    false,
                ),
                layouts,
                self.menu_commands(&[ProjectSettings, KeymapSettings, ReloadSettings], false),
                self.menu_commands(
                    &[
                        Terminal,
                        Runs,
                        Project,
                        Git,
                        Diagnostics,
                        Tests,
                        RunTests,
                        RunTestsWithCoverage,
                        ToggleCoverage,
                        RerunFailedTests,
                        Debugger,
                        StartDebugger,
                        AttachDebugger,
                        SelectRunConfiguration,
                        RunNpmScript,
                        Theme,
                        Zoom(1.0),
                        Zoom(-1.0),
                        ResetZoom,
                    ],
                    false,
                ),
            ],
            cx,
        );
    }

    pub(crate) fn find_menu_actions(&self) -> Vec<MenuItem> {
        let Some(find) = &self.find else {
            return Vec::new();
        };
        let has_matches = find
            .matches
            .as_ref()
            .is_some_and(|matches| matches.len() > 0);
        let mut actions = vec![
            MenuItem::new("Следующее совпадение", |view, _, cx| {
                view.navigate_find(false, cx)
            })
            .shortcut("Enter")
            .enabled(has_matches),
            MenuItem::new(
                "Предыдущее совпадение",
                |view, _, cx| view.navigate_find(true, cx),
            )
            .shortcut("Shift+Enter")
            .enabled(has_matches),
        ];
        if find.replace {
            actions.extend([
                MenuItem::new(
                    "Заменить совпадение",
                    |view, window, cx| view.replace_matches(false, window, cx),
                )
                .enabled(has_matches),
                MenuItem::new(
                    "Заменить все совпадения",
                    |view, window, cx| view.replace_matches(true, window, cx),
                )
                .enabled(has_matches),
            ]);
        }
        actions.push(
            MenuItem::new("Закрыть поиск", |view, window, cx| {
                view.close_find(window, cx);
            })
            .shortcut("Esc"),
        );
        actions
    }

    pub(crate) fn picker_menu_actions(&self) -> Vec<MenuItem> {
        let mut actions = Vec::new();
        if let Some(picker) = &self.picker
            && picker.mode == PickerMode::Rename
        {
            actions.push(
                MenuItem::new("Переименовать", |view, window, cx| {
                    view.submit_rename(window, cx)
                })
                .shortcut("Enter")
                .enabled(picker.rename.is_none() && !picker.query.is_empty()),
            );
        }
        actions.push(
            MenuItem::new("Закрыть окно", |view, window, cx| {
                view.close_picker(window, cx);
            })
            .shortcut("Esc"),
        );
        actions
    }

    pub(crate) fn picker_result_menu_actions(&self, index: usize) -> Vec<MenuItem> {
        let Some(result) = self
            .picker
            .as_ref()
            .and_then(|picker| picker.results.get(index))
        else {
            return Vec::new();
        };
        let mut actions = vec![
            MenuItem::new(
                if matches!(result, PickerResult::Command(_)) {
                    "Выполнить команду"
                } else if matches!(result, PickerResult::RunConfiguration(_)) {
                    "Выбрать конфигурацию"
                } else if matches!(result, PickerResult::NewRunConfiguration(_)) {
                    "Сохранить и выбрать конфигурацию"
                } else {
                    "Перейти к результату"
                },
                move |view, window, cx| view.open_picker_result(index, window, cx),
            )
            .shortcut("Enter"),
        ];
        if matches!(
            result,
            PickerResult::RunConfiguration(crate::run_config::Configuration::Node(_))
        ) {
            actions.push(
                MenuItem::new(
                    "Изменить конфигурацию Node.js",
                    move |view, window, cx| {
                        if let Some(picker) = &mut view.picker {
                            picker.selected = index;
                            view.command(Command::EditNodeConfiguration, window, cx);
                        }
                    },
                )
                .shortcut("F4"),
            );
        }
        if matches!(result, PickerResult::RunConfiguration(_)) {
            actions.push(MenuItem::new(
                "Локальные переменные окружения",
                move |view, window, cx| {
                    if let Some(picker) = &mut view.picker {
                        picker.selected = index;
                        view.command(Command::LocalEnvironment, window, cx);
                    }
                },
            ));
        }
        let path = match result {
            PickerResult::File(path) => self.root.as_ref().map(|root| root.join(path)),
            PickerResult::Text(hit) => self.root.as_ref().map(|root| root.join(&hit.path)),
            PickerResult::Reference(reference, _) => Some(reference.path.clone()),
            _ => None,
        };
        if let Some(path) = path {
            actions.push(MenuItem::copy(
                "Копировать путь",
                path.to_string_lossy().into_owned(),
            ));
        }
        actions
    }
}
