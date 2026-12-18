use std::path::PathBuf;

use editor_workspace::git::{self, Change, Diff};
use gpui::{Context, Task, Window};

use crate::{ArtStorm, ui::BottomTool};

#[derive(Default)]
pub(crate) struct GitPanel {
    pub changes: Vec<Change>,
    pub selected: Option<PathBuf>,
    pub diff: Option<Diff>,
    pub status: String,
    pub diff_status: String,
    status_task: Option<Task<()>>,
    diff_task: Option<Task<()>>,
}

impl ArtStorm {
    pub fn toggle_git(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.root.is_none() {
            self.report("Откройте рабочую папку Git", cx);
            return;
        }
        self.toggle_bottom_tool(BottomTool::Git, window, cx);
        if self.bottom_tool == Some(BottomTool::Git) {
            self.git.get_or_insert_with(GitPanel::default);
            self.refresh_git(window, cx);
        }
    }

    pub fn refresh_git(&mut self, window: &Window, cx: &mut Context<Self>) {
        let selected = self.active_pane().selected;
        let (Some(root), Some(panel)) = (self.root.clone(), &mut self.git) else {
            return;
        };
        panel.diff_task = None;
        panel.changes.clear();
        panel.diff = None;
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
                match result {
                    Ok(changes) => {
                        panel.status = if changes.is_empty() {
                            "Нет изменений".to_owned()
                        } else {
                            String::new()
                        };
                        let selected = preferred
                            .and_then(|path| changes.iter().position(|change| change.path == path))
                            .or_else(|| (!changes.is_empty()).then_some(0));
                        panel.changes = changes;
                        if let Some(index) = selected {
                            view.select_git_change(index, window, cx);
                        } else {
                            panel.selected = None;
                        }
                    }
                    Err(error) => {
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
        let Some(change) = panel.changes.get(index).cloned() else {
            return;
        };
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
                    Ok(diff) if !diff.sections.is_empty() => {
                        panel.diff_status.clear();
                        panel.diff = Some(diff);
                    }
                    Ok(_) => panel.diff_status = "Нет текстовых изменений для показа".to_owned(),
                    Err(error) => panel.diff_status = format!("{error:#}"),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }
}
