use std::{path::PathBuf, sync::Arc};

use editor_workspace::git::{self, Change, Diff, IndexAction, Status};
use gpui::{Context, Task, Window};

use crate::{ArtStorm, editor::InputSurface, find::FieldInput, ui::BottomTool};

#[derive(Default)]
pub(crate) struct GitPanel {
    pub snapshot: Arc<Status>,
    pub focus: Option<InputSurface>,
    pub message: FieldInput,
    pub scroll: gpui::UniformListScrollHandle,
    pub output: String,
    pub failed: bool,
    operation: Option<Task<()>>,
    pub selected: Option<PathBuf>,
    pub diff: Option<Diff>,
    pub status: String,
    pub diff_status: String,
    status_task: Option<Task<()>>,
    diff_task: Option<Task<()>>,
}

impl GitPanel {
    pub fn changes(&self) -> &[Change] {
        &self.snapshot.changes
    }

    pub fn selected_index(&self) -> Option<usize> {
        let path = self.selected.as_ref()?;
        self.changes()
            .iter()
            .position(|change| &change.path == path)
    }

    pub fn busy(&self) -> bool {
        self.operation.is_some() || self.status_task.is_some()
    }

    pub fn can_update(&self, action: IndexAction) -> bool {
        if self.busy() || self.diff.is_none() {
            return false;
        }
        let Some(index) = self.selected_index() else {
            return false;
        };
        let change = &self.changes()[index];
        match action {
            IndexAction::Stage => change.can_stage(),
            IndexAction::Unstage => change.staged(),
        }
    }

    pub fn commit_blocker(&self) -> Option<&'static str> {
        self.snapshot.commit_blocker().or_else(|| {
            self.message
                .document
                .snapshot()
                .text()
                .trim()
                .is_empty()
                .then_some("Введите сообщение коммита")
        })
    }
}

impl ArtStorm {
    pub(crate) fn focus_git(
        &mut self,
        surface: InputSurface,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.bottom_tool != Some(BottomTool::Git) {
            return;
        }
        self.release_input(window, cx);
        self.suggestions = None;
        if let Some(panel) = &mut self.git {
            panel.focus = Some(surface);
        }
        self.focus.focus(window, cx);
        cx.notify();
    }

    pub(crate) fn open_commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.bottom_tool != Some(BottomTool::Git) {
            self.toggle_git(window, cx);
        }
        self.focus_git(InputSurface::GitMessage, window, cx);
    }

    pub(crate) fn move_git_selection(
        &mut self,
        direction: isize,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = &self.git else { return };
        let Some(index) = panel.selected_index() else {
            return;
        };
        let next = index
            .saturating_add_signed(direction)
            .min(panel.changes().len() - 1);
        if index != next {
            self.select_git_change(next, window, cx);
        }
    }

    pub(crate) fn run_git(
        &mut self,
        action: Option<IndexAction>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.bottom_tool != Some(BottomTool::Git) {
            return;
        }
        self.finish_input_composition(window, cx);
        let (Some(root), Some(panel)) = (self.root.clone(), &mut self.git) else {
            return;
        };
        if panel.busy() {
            return;
        }
        let (label, task) = if let Some(action) = action {
            if !panel.can_update(action) {
                return;
            }
            let change = panel.changes()[panel.selected_index().unwrap()].clone();
            let preview = panel.diff.as_ref().unwrap().fingerprint;
            let name = if action == IndexAction::Stage {
                "Stage"
            } else {
                "Unstage"
            };
            (
                format!("{name} · {}", change.path.display()),
                cx.background_executor()
                    .spawn(async move { git::update_index(&root, &change, preview, action) }),
            )
        } else {
            if let Some(reason) = panel.commit_blocker() {
                panel.failed = true;
                panel.output = reason.to_owned();
                cx.notify();
                return;
            }
            let snapshot = panel.snapshot.clone();
            let message = panel.message.document.snapshot().text();
            (
                "Commit".to_owned(),
                cx.background_executor()
                    .spawn(async move { git::commit(&root, &snapshot, &message) }),
            )
        };
        let version = panel.message.document.version();
        panel.output = format!("{label}…");
        panel.failed = false;
        panel.operation = Some(cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |view, window, cx| {
                let Some(panel) = &mut view.git else { return };
                panel.operation = None;
                panel.failed = result.is_err();
                panel.output = match result {
                    Ok(output) => {
                        if action.is_none() && panel.message.document.version() == version {
                            panel.message = FieldInput::default();
                        }
                        if output.is_empty() {
                            format!("{label} · Готово")
                        } else {
                            format!("{label} · {output}")
                        }
                    }
                    Err(error) => format!("{label} · {error:#}"),
                };
                view.refresh_git(window, cx);
            });
        }));
        cx.notify();
    }

    pub fn toggle_git(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.root.is_none() {
            self.report("Откройте рабочую папку Git", cx);
            return;
        }
        self.toggle_bottom_tool(BottomTool::Git, window, cx);
        if self.bottom_tool == Some(BottomTool::Git) {
            self.git.get_or_insert_with(GitPanel::default);
            self.focus_git(InputSurface::GitList, window, cx);
            self.refresh_git(window, cx);
        }
    }

    pub fn refresh_git(&mut self, window: &Window, cx: &mut Context<Self>) {
        let selected = self.active_pane().selected;
        let (Some(root), Some(panel)) = (self.root.clone(), &mut self.git) else {
            return;
        };
        if panel.operation.is_some() {
            return;
        }
        panel.diff_task = None;
        panel.status = "Чтение статуса Git…".to_owned();
        panel.diff_status.clear();
        let preferred = panel.selected.clone().or_else(|| {
            self.buffers
                .iter()
                .find(|tab| Some(tab.id) == selected)?
                .file
                .path
                .strip_prefix(&root)
                .ok()
                .map(PathBuf::from)
        });
        let status = cx
            .background_executor()
            .spawn(async move { git::status(&root) });
        panel.status_task = Some(cx.spawn_in(window, async move |view, cx| {
            let result = status.await;
            let _ = view.update_in(cx, |view, window, cx| {
                let Some(panel) = &mut view.git else { return };
                panel.status_task = None;
                panel.diff_task = None;
                panel.diff = None;
                panel.diff_status.clear();
                match result {
                    Ok(snapshot) => {
                        let changes = &snapshot.changes;
                        panel.status = if changes.is_empty() {
                            "Нет изменений".to_owned()
                        } else {
                            String::new()
                        };
                        let selected = preferred
                            .and_then(|path| changes.iter().position(|change| change.path == path))
                            .or_else(|| (!changes.is_empty()).then_some(0));
                        panel.snapshot = Arc::new(snapshot);
                        if let Some(index) = selected {
                            view.select_git_change(index, window, cx);
                        } else {
                            panel.selected = None;
                        }
                    }
                    Err(error) => {
                        panel.snapshot = Arc::default();
                        panel.selected = None;
                        panel.status = format!("{error:#}");
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub fn select_git_change(&mut self, index: usize, window: &Window, cx: &mut Context<Self>) {
        let (Some(root), Some(panel)) = (self.root.clone(), &mut self.git) else {
            return;
        };
        let Some(change) = panel.changes().get(index).cloned() else {
            return;
        };
        panel
            .scroll
            .scroll_to_item(index, gpui::ScrollStrategy::Nearest);
        panel.selected = Some(change.path.clone());
        panel.diff = None;
        panel.diff_status = "Чтение diff…".to_owned();
        let diff = cx
            .background_executor()
            .spawn(async move { git::diff(&root, &change) });
        panel.diff_task = Some(cx.spawn_in(window, async move |view, cx| {
            let result = diff.await;
            let _ = view.update_in(cx, |view, _, cx| {
                let Some(panel) = &mut view.git else { return };
                match result {
                    Ok(diff) => {
                        panel.diff_status = if diff.sections.is_empty() {
                            "Нет текстовых изменений для показа".to_owned()
                        } else {
                            String::new()
                        };
                        panel.diff = Some(diff);
                    }
                    Err(error) => panel.diff_status = format!("{error:#}"),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }
}
