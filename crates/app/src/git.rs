mod browser;
mod operations;
pub(crate) mod pulls;

use std::{path::PathBuf, sync::Arc};

use editor_workspace::git::{self, Change, Diff, IndexAction, Status};
use gpui::{Context, Task, Window};

use crate::{ArtStorm, editor::InputSurface, find::FieldInput, ui::BottomTool};

#[derive(Default)]
pub(crate) struct GitPanel {
    pub pulls: pulls::Panel,
    pub branches: Option<operations::BranchPanel>,
    pub decisions: operations::Decisions,
    drafts: std::collections::HashMap<PathBuf, (u64, operations::Decisions)>,
    pub writing: bool,
    pub browser: Option<browser::Browser>,
    pub hunk: Option<usize>,
    pub diff_scroll: gpui::UniformListScrollHandle,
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
    pub fn posting_comment(&self) -> bool {
        self.pulls.active && self.operation.is_some()
    }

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
        self.operation.is_some() || self.loading()
    }

    pub fn loading(&self) -> bool {
        self.status_task.is_some()
    }

    pub fn can_update(&self, action: IndexAction) -> bool {
        if self.pulls.active
            || self.branches.is_some()
            || self.browser.is_some()
            || self.busy()
            || self.diff.is_none()
        {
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
        if self.pulls.active || self.branches.is_some() || self.browser.is_some() {
            return Some("Откройте изменения");
        }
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
        if surface == InputSurface::GitMessage
            && self.git.as_ref().is_some_and(|p| p.conflict().is_some())
        {
            self.report("Сначала разрешите конфликт", cx);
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
        if self
            .git
            .as_ref()
            .is_some_and(|p| p.pulls.active || p.browser.is_some() || p.branches.is_some())
        {
            self.git_view(None, window, cx);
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

    pub(crate) fn move_hunk(&mut self, step: isize, cx: &mut Context<Self>) {
        let Some(panel) = &mut self.git else { return };
        let Some(diff) = &panel.diff else { return };
        if diff.hunks.is_empty() || panel.busy() {
            return;
        }
        let index = match panel.hunk {
            Some(i) => (i as isize + step).rem_euclid(diff.hunks.len() as isize) as usize,
            None if step < 0 => diff.hunks.len() - 1,
            None => 0,
        };
        panel.hunk = Some(index);
        panel
            .diff_scroll
            .scroll_to_item(diff.hunks[index].row, gpui::ScrollStrategy::Top);
        cx.notify();
    }

    pub(crate) fn apply_hunk(&mut self, index: usize, window: &Window, cx: &mut Context<Self>) {
        let Some(hunk) = self
            .git
            .as_ref()
            .and_then(|p| p.diff.as_ref())
            .and_then(|d| d.hunks.get(index))
        else {
            return;
        };
        self.run_git(Some(hunk.action), Some(index), window, cx);
    }

    pub(crate) fn run_git(
        &mut self,
        action: Option<IndexAction>,
        hunk: Option<usize>,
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
        if panel.busy() || panel.pulls.active || panel.browser.is_some() || panel.branches.is_some()
        {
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
                format!(
                    "{name}{} · {}",
                    if hunk.is_some() {
                        " фрагмента"
                    } else {
                        ""
                    },
                    change.path.display()
                ),
                cx.background_executor().spawn(async move {
                    if let Some(index) = hunk {
                        git::update_hunk(&root, &change, preview, index, action)
                    } else {
                        git::update_index(&root, &change, preview, action)
                    }
                }),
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
        if self.git.as_ref().is_some_and(|p| p.pulls.active) {
            if self.bottom_tool == Some(BottomTool::Git) {
                self.refresh_pulls(window, cx);
            }
            return;
        }
        if self.git.as_ref().is_some_and(|p| p.branches.is_some()) {
            self.load_branches(None, window, cx);
            return;
        }
        if self.git.as_ref().is_some_and(|p| p.browser.is_some()) {
            self.load_revisions(false, window, cx);
            return;
        }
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
                        panel.drafts.retain(|path, _| {
                            changes
                                .iter()
                                .any(|change| change.conflict() && change.path == *path)
                        });
                        panel.status = if changes.is_empty() {
                            "Нет изменений".to_owned()
                        } else {
                            String::new()
                        };
                        let preferred = preferred
                            .and_then(|path| changes.iter().position(|change| change.path == path));
                        let selected = preferred
                            .filter(|&i| changes[i].conflict())
                            .or_else(|| changes.iter().position(Change::conflict))
                            .or(preferred)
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
        let diff = cx
            .background_executor()
            .spawn(async move { git::diff(&root, &change) });
        self.load_git_diff(diff, window, cx);
    }

    fn load_git_diff(
        &mut self,
        diff: Task<anyhow::Result<Diff>>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = &mut self.git else { return };
        panel.diff = None;
        panel.hunk = None;
        panel.diff_scroll = Default::default();
        panel.diff_status = "Чтение diff…".to_owned();
        panel.diff_task = Some(cx.spawn_in(window, async move |view, cx| {
            let result = diff.await;
            let _ = view.update_in(cx, |view, _, cx| {
                let Some(panel) = &mut view.git else { return };
                match result {
                    Ok(diff) => {
                        panel.decisions = operations::Decisions::default();
                        if let Some(conflict) = &diff.conflict {
                            if panel.focus.is_some() {
                                panel.focus = Some(InputSurface::GitList);
                            }
                            panel.decisions = panel
                                .drafts
                                .get(&conflict.change.path)
                                .filter(|(fingerprint, _)| *fingerprint == diff.fingerprint)
                                .map(|(_, draft)| draft.clone())
                                .unwrap_or_else(|| operations::Decisions {
                                    index: 0,
                                    choices: vec![None; conflict.blocks.len()],
                                });
                        }
                        panel.diff_status = if diff.sections.is_empty() && diff.conflict.is_none() {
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
