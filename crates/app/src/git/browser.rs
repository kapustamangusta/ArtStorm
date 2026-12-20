use super::*;
use editor_workspace::git::revisions::{self, Comparison, Revision, View};
use gpui::{ScrollStrategy, UniformListScrollHandle};

pub(crate) struct Browser {
    pub view: View,
    pub rows: Vec<Revision>,
    pub selected: usize,
    pub base: usize,
    pub files_focused: bool,
    pub file: usize,
    pub comparison: Option<Comparison>,
    pub status: String,
    pub scroll: UniformListScrollHandle,
    pub file_scroll: UniformListScrollHandle,
    pub more: bool,
    limit: usize,
    load: Option<Task<()>>,
    details: Option<Task<()>>,
}

impl Browser {
    fn new(view: View) -> Self {
        Self {
            view,
            rows: vec![],
            selected: 0,
            base: 0,
            file: 0,
            files_focused: false,
            comparison: None,
            status: String::new(),
            scroll: Default::default(),
            file_scroll: Default::default(),
            more: false,
            limit: 100,
            load: None,
            details: None,
        }
    }

    pub fn file_count(&self) -> usize {
        self.comparison.as_ref().map_or(0, |diff| diff.files.len())
    }
}

impl ArtStorm {
    pub(crate) fn git_view(
        &mut self,
        mode: Option<View>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.root.is_none() {
            return;
        }
        if self.bottom_tool != Some(BottomTool::Git) {
            self.toggle_bottom_tool(BottomTool::Git, window, cx);
        }
        self.finish_input_composition(window, cx);
        let panel = self.git.get_or_insert_with(GitPanel::default);
        if panel.operation.is_some() {
            return;
        }
        panel.pulls.active = false;
        panel.branches = None;
        panel.status_task = None;
        panel.diff_task = None;
        panel.diff = None;
        panel.diff_status.clear();
        if panel.browser.as_ref().map(|b| b.view) != mode {
            panel.browser = mode.map(Browser::new);
        }
        self.focus_git(InputSurface::GitList, window, cx);
        self.refresh_git(window, cx);
    }

    pub(crate) fn load_revisions(&mut self, more: bool, window: &Window, cx: &mut Context<Self>) {
        let (Some(root), Some(panel)) = (self.root.clone(), &mut self.git) else {
            return;
        };
        let Some(browser) = &mut panel.browser else {
            return;
        };
        if more {
            browser.limit += 100;
        }
        let mode = browser.view;
        let limit = browser.limit;
        browser.details = None;
        panel.diff_task = None;
        panel.diff = None;
        panel.diff_status.clear();
        browser.status = "Чтение Git…".into();
        browser.comparison = None;
        let key = move |r: &Revision| {
            if mode == View::History {
                r.id.clone()
            } else {
                r.name.clone()
            }
        };
        let selected = browser.rows.get(browser.selected).map(key);
        let base = browser.rows.get(browser.base).map(key);
        let task = cx
            .background_executor()
            .spawn(async move { revisions::list(&root, mode, limit + 1) });
        browser.load = Some(cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |view, window, cx| {
                let Some(b) = view.git.as_mut().and_then(|p| p.browser.as_mut()) else {
                    return;
                };
                b.load = None;
                b.more = false;
                b.rows.clear();
                match result {
                    Ok(mut rows) if !rows.is_empty() => {
                        if mode == View::History && rows.len() > limit {
                            rows.truncate(limit);
                            b.more = true;
                        }
                        let find = |saved: Option<String>| {
                            saved.and_then(|s| rows.iter().position(|row| key(row) == s))
                        };
                        b.base = find(base).unwrap_or(0);
                        let next = if more {
                            limit - 100
                        } else {
                            find(selected)
                                .unwrap_or(usize::from(mode == View::Branches && rows.len() > 1))
                        };
                        b.rows = rows;
                        if mode == View::Branches && b.rows.len() == 1 {
                            b.status = "Нет других веток для сравнения".into();
                            b.selected = 0;
                        } else {
                            let mut index = next.min(b.rows.len() - 1);
                            if mode == View::Branches && index == b.base {
                                index = usize::from(b.base == 0);
                            }
                            view.select_revision(index, window, cx);
                        }
                    }
                    Ok(_) => b.status = "Нет коммитов в этой папке".into(),
                    Err(error) => b.status = format!("{error:#}"),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(crate) fn select_revision(
        &mut self,
        index: usize,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(root), Some(panel)) = (self.root.clone(), &mut self.git) else {
            return;
        };
        let Some(b) = &mut panel.browser else { return };
        if b.load.is_some() || (b.view == View::Branches && b.rows.len() < 2) {
            return;
        }
        let Some(target) = b.rows.get(index).cloned() else {
            return;
        };
        // Selecting the base exchanges endpoints, so either branch can be changed.
        if index == b.base && b.view == View::Branches {
            b.base = b.selected;
        }
        let base = (b.view == View::Branches).then(|| b.rows[b.base].clone());
        b.selected = index;
        b.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
        b.file = 0;
        b.comparison = None;
        b.status = "Чтение изменений…".into();
        panel.diff_task = None;
        panel.diff = None;
        panel.diff_status.clear();
        let task = cx
            .background_executor()
            .spawn(async move { revisions::compare(&root, base.as_ref(), &target) });
        b.details = Some(cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |view, window, cx| {
                let Some(b) = view.git.as_mut().and_then(|p| p.browser.as_mut()) else {
                    return;
                };
                match result {
                    Ok(comparison) => {
                        b.comparison = Some(comparison);
                        if b.file_count() == 0 {
                            b.status = "Нет различий в этой папке".into();
                        } else {
                            b.status.clear();
                            view.select_revision_file(0, window, cx);
                        }
                    }
                    Err(error) => b.status = format!("{error:#}"),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(crate) fn select_revision_file(
        &mut self,
        index: usize,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(root), Some(panel)) = (self.root.clone(), &mut self.git) else {
            return;
        };
        let Some(b) = &mut panel.browser else { return };
        let Some(delta) = &b.comparison else { return };
        let Some(file) = delta.files.get(index) else {
            return;
        };
        let path = file.path.clone();
        let range = delta.range.clone();
        b.file = index;
        b.file_scroll.scroll_to_item(index, ScrollStrategy::Nearest);
        let task = cx
            .background_executor()
            .spawn(async move { range.diff(&root, &path) });
        self.load_git_diff(task, window, cx);
    }

    pub(crate) fn git_browse_key(
        &mut self,
        command: crate::editor::Command,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        use crate::editor::Command::*;
        let Some(b) = self.git.as_mut().and_then(|p| p.browser.as_mut()) else {
            return false;
        };
        match command {
            Tab | PreviousField | Enter => {
                b.files_focused = !b.files_focused;
                cx.notify();
            }
            Move(crate::editor::Motion::Lines(direction), false) => {
                if b.files_focused {
                    let i = b
                        .file
                        .saturating_add_signed(direction)
                        .min(b.file_count().saturating_sub(1));
                    self.select_revision_file(i, window, cx);
                } else {
                    let i = b.selected.saturating_add_signed(direction);
                    if i >= b.rows.len() && b.more {
                        self.load_revisions(true, window, cx);
                    } else if i != b.selected {
                        self.select_revision(i, window, cx);
                    }
                }
            }
            _ => return false,
        }
        true
    }
}
