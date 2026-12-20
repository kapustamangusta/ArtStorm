use super::*;
use crate::editor::{Command, Motion};
use editor_workspace::{
    OpenFile,
    git::{
        branches::{self, Info, Kind, Plan},
        conflicts::{self, Choice, Conflict, Resolution},
    },
};
use gpui::PromptLevel;

#[derive(Default)]
pub(crate) struct BranchPanel {
    pub info: Arc<Info>,
    pub selected: usize,
    pub remote: usize,
    pub name: FieldInput,
    pub scroll: gpui::UniformListScrollHandle,
}

#[derive(Clone, Default)]
pub(crate) struct Decisions {
    pub index: usize,
    pub choices: Vec<Option<Choice>>,
}

impl GitPanel {
    pub fn field(&self) -> &FieldInput {
        if self.pulls.active {
            return &self.pulls.draft;
        }
        self.branches.as_ref().map_or(&self.message, |p| &p.name)
    }
    pub fn field_mut(&mut self) -> &mut FieldInput {
        if self.pulls.active {
            return &mut self.pulls.draft;
        }
        self.branches
            .as_mut()
            .map_or(&mut self.message, |p| &mut p.name)
    }
    pub fn conflict(&self) -> Option<&Arc<Conflict>> {
        self.diff.as_ref()?.conflict.as_ref()
    }
}

enum Job {
    Branch(Arc<Info>, Plan),
    Resolve(Arc<Conflict>, Resolution),
}

impl ArtStorm {
    pub(crate) fn show_branches(
        &mut self,
        action: Option<Kind>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.root.is_none() {
            self.report("Откройте репозиторий", cx);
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
        panel.browser = None;
        panel.diff = None;
        panel.diff_task = None;
        if panel.branches.is_none() {
            panel.branches = Some(BranchPanel::default());
            panel.output.clear();
            panel.failed = false;
        }
        self.focus_git(InputSurface::GitList, window, cx);
        self.load_branches(action, window, cx);
    }

    pub(super) fn load_branches(
        &mut self,
        action: Option<Kind>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(root), Some(panel)) = (self.root.clone(), &mut self.git) else {
            return;
        };
        if panel.operation.is_some() {
            return;
        }
        let task = cx
            .background_executor()
            .spawn(async move { branches::load(&root) });
        panel.status_task = Some(cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |view, window, cx| {
                let Some(panel) = &mut view.git else { return };
                panel.status_task = None;
                let Some(b) = &mut panel.branches else { return };
                match result {
                    Ok(info) => {
                        let previous = b.info.branches.get(b.selected);
                        let same_branch = b.info.current == info.current;
                        b.selected = previous
                            .filter(|_| same_branch)
                            .and_then(|old| {
                                info.branches.iter().position(|row| {
                                    old.name == row.name && old.remote == row.remote
                                })
                            })
                            .or_else(|| {
                                info.branches
                                    .iter()
                                    .position(|row| !row.remote && row.name == info.current)
                            })
                            .unwrap_or(0);
                        b.remote = b
                            .info
                            .remotes
                            .get(b.remote)
                            .filter(|_| same_branch)
                            .and_then(|r| info.remotes.iter().position(|v| v == r))
                            .unwrap_or_else(|| info.default_remote());
                        b.info = Arc::new(info);
                        b.scroll
                            .scroll_to_item(b.selected, gpui::ScrollStrategy::Nearest);
                        if let Some(kind) = action {
                            view.branch_action(kind, window, cx);
                        }
                    }
                    Err(error) => {
                        b.info = Default::default();
                        panel.failed = true;
                        panel.output = format!("{error:#}");
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(crate) fn branch_action(
        &mut self,
        kind: Kind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.bottom_tool != Some(BottomTool::Git)
            || self.git.as_ref().is_none_or(|p| p.branches.is_none())
        {
            self.show_branches(Some(kind), window, cx);
            return;
        }
        self.finish_input_composition(window, cx);
        let Some(panel) = &mut self.git else { return };
        if panel.busy() {
            return;
        }
        let Some(b) = &panel.branches else { return };
        let name = b.name.document.snapshot().text();
        match b.info.plan(kind, b.selected, &name, b.remote) {
            Ok(plan) => {
                let info = b.info.clone();
                self.confirm_job(Job::Branch(info, plan), window, cx);
            }
            Err(error) => {
                panel.failed = true;
                panel.output = format!("{error:#}");
                cx.notify();
            }
        }
    }

    pub(crate) fn branch_key(
        &mut self,
        command: Command,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let surface = self.input_surface();
        let Some(b) = self.git.as_mut().and_then(|p| p.branches.as_mut()) else {
            return false;
        };
        match (surface, command) {
            (InputSurface::GitList, Command::Move(Motion::Lines(d), false)) => {
                b.selected = b
                    .selected
                    .saturating_add_signed(d)
                    .min(b.info.branches.len().saturating_sub(1));
                b.scroll
                    .scroll_to_item(b.selected, gpui::ScrollStrategy::Nearest);
                cx.notify();
            }
            (InputSurface::GitList, Command::Enter) => self.branch_action(Kind::Switch, window, cx),
            (InputSurface::GitMessage, Command::Enter) => {
                self.branch_action(Kind::Create, window, cx)
            }
            _ => return false,
        }
        true
    }

    pub(crate) fn choose_block(&mut self, choice: Choice, cx: &mut Context<Self>) {
        if let Some(p) = &mut self.git
            && !p.busy()
            && let Some(diff) = &p.diff
            && let Some(conflict) = &diff.conflict
            && let Some(slot) = p.decisions.choices.get_mut(p.decisions.index)
        {
            *slot = Some(choice);
            p.drafts.insert(
                conflict.change.path.clone(),
                (diff.fingerprint, p.decisions.clone()),
            );
            cx.notify();
        }
    }

    pub(crate) fn resolve_conflict(
        &mut self,
        resolution: Resolution,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(conflict) = self.git.as_ref().and_then(GitPanel::conflict).cloned() else {
            return;
        };
        self.confirm_job(Job::Resolve(conflict, resolution), window, cx);
    }

    fn confirm_job(&mut self, job: Job, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(root), Some(panel)) = (self.root.clone(), &mut self.git) else {
            return;
        };
        if panel.busy() {
            return;
        }
        let (title, details, reload, only) = match &job {
            Job::Branch(_, plan) => (
                plan.kind.label(),
                plan.detail.clone(),
                plan.kind.writes_files(),
                None,
            ),
            Job::Resolve(conflict, resolution) => {
                let details = match resolution {
                    Resolution::Blocks(_) => {
                        "Записать выбранные блоки и добавить результат в индекс"
                    }
                    Resolution::Manual => "Добавить сохранённую версию файла в индекс",
                    Resolution::Whole(choice) if conflict.deleted(*choice) => {
                        "Удалить файл и подготовить удаление в индексе"
                    }
                    Resolution::Whole(Choice::Ours) => {
                        "Заменить весь файл нашей версией и добавить в индекс"
                    }
                    Resolution::Whole(_) => {
                        "Заменить весь файл входящей версией и добавить в индекс"
                    }
                };
                (
                    "Разрешить конфликт",
                    format!("{}\n{details}", conflict.change.path.display()),
                    true,
                    Some(root.join(&conflict.change.path)),
                )
            }
        };
        let repository = match &job {
            Job::Branch(info, _) => info.repository.clone(),
            Job::Resolve(_, _) => root.clone(),
        };
        let name_before = match &job {
            Job::Branch(_, plan) if matches!(plan.kind, Kind::Create | Kind::Rename) => panel
                .branches
                .as_ref()
                .map(|b| b.name.document.snapshot().text()),
            _ => None,
        };
        let answer = window.prompt(
            PromptLevel::Warning,
            title,
            Some(&format!("{}\n{details}", repository.display())),
            &["Отмена", title],
            cx,
        );
        let executor = cx.background_executor().clone();
        panel.operation = Some(cx.spawn_in(window, async move |view, cx| {
            let ok = answer.await == Ok(1);
            let Ok(Some(files)) = view.update_in(cx, |view, _, cx| {
                let panel = view.git.as_mut()?;
                if !ok {
                    panel.operation = None;
                    cx.notify();
                    return None;
                }
                let mut files = Vec::new();
                if reload {
                    for buffer in &view.buffers {
                        if !buffer.file.path.starts_with(&repository)
                            || only.as_ref().is_some_and(|path| *path != buffer.file.path)
                        {
                            continue;
                        }
                        if buffer.saving || buffer.file.dirty() {
                            panel.failed = true;
                            panel.output =
                                format!("Сначала сохраните {}", buffer.file.path.display());
                            panel.operation = None;
                            cx.notify();
                            return None;
                        }
                        files.push((
                            buffer.id,
                            buffer.file.path.clone(),
                            buffer.file.disk_fingerprint(),
                        ));
                    }
                }
                panel.output = format!("{title}…");
                panel.writing = reload;
                panel.failed = false;
                cx.notify();
                Some(files)
            }) else {
                return;
            };
            let job_kind = match &job {
                Job::Branch(_, plan) => Some(plan.kind),
                _ => None,
            };
            let (result, changed, conflicted) = executor
                .spawn(async move {
                    let result = match &job {
                        Job::Branch(info, plan) => branches::execute(&root, info, plan),
                        Job::Resolve(conflict, resolution) => {
                            conflicts::resolve(&root, conflict, resolution)
                        }
                    };
                    let conflicted = reload && git::status(&root).is_ok_and(|s| s.has_conflicts());
                    let mut changed = Vec::new();
                    for (id, path, old) in files {
                        match OpenFile::load(&path) {
                            Ok(file) if file.path == path && !file.matches_disk_snapshot(old) => {
                                changed.push((id, Some(file)))
                            }
                            Err(_) if !path.exists() => changed.push((id, None)),
                            _ => {}
                        }
                    }
                    (result, changed, conflicted)
                })
                .await;
            let _ = view.update_in(cx, |view, window, cx| {
                let Some(panel) = &mut view.git else { return };
                panel.operation = None;
                panel.writing = false;
                panel.failed = result.is_err();
                if job_kind == Some(Kind::Abort) && !panel.failed {
                    panel.drafts.clear();
                }
                panel.output = match result {
                    Ok(output) => {
                        if output.is_empty() {
                            format!("{title} · Готово")
                        } else {
                            format!("{title} · {output}")
                        }
                    }
                    Err(error) => format!("{title} · {error:#}"),
                };
                if let Some(name) = name_before
                    && !panel.failed
                    && let Some(b) = &mut panel.branches
                    && b.name.document.snapshot().text() == name
                {
                    b.name = Default::default()
                }
                if conflicted && panel.branches.is_some() {
                    // A merge which stopped for conflicts has its own instructions.
                    // Keep the full Git output available from the context menu.
                    if matches!(job_kind, Some(Kind::Pull | Kind::Merge)) {
                        panel.failed = false;
                    }
                    panel.focus = Some(InputSurface::GitList);
                    panel.branches = None;
                    panel.selected = None;
                }
                if reload {
                    view.reload_git_buffers(changed, window, cx);
                    view.refresh_index(window, cx);
                    view.update_run_configurations(None, window, cx);
                }
                view.refresh_git(window, cx);
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn reload_git_buffers(
        &mut self,
        files: Vec<(u64, Option<OpenFile>)>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        for (id, file) in files {
            let Some(index) = self.buffers.iter().position(|b| b.id == id) else {
                continue;
            };
            let buffer = &self.buffers[index];
            if buffer.saving || buffer.file.dirty() {
                continue;
            }
            let old = self.buffers.remove(index);
            if let Some(session) = old.server_key.as_ref().and_then(|k| self.languages.get(k))
                && let Some(uri) = old.uri
            {
                session.client.close(uri);
            }
            let Some(mut file) = file else {
                for pane in &mut self.panes {
                    pane.remove(id)
                }
                continue;
            };
            let pos = old
                .file
                .document
                .utf16_at(old.file.document.selection().head);
            file.document.select(editor_core::Selection::caret(
                file.document.byte_at_utf16(pos),
            ));
            if old.file.document.secondary_selections().is_some() {
                file.document
                    .set_secondary_selections(Some(file.document.selections().clone()));
            }
            let next = self.add_buffer(file, old.language, old.language_root, old.selection_pane);
            for pane in &mut self.panes {
                for tab in &mut pane.tabs {
                    if tab.buffer == id {
                        tab.buffer = next;
                        tab.folds = Default::default();
                    }
                }
                if pane.selected == Some(id) {
                    pane.selected = Some(next);
                    pane.layout = None;
                }
            }
            self.open_language_document(next, window, cx);
            self.schedule_analysis(next, window, cx);
        }
        self.sync_editor_context(window, cx);
    }
}
