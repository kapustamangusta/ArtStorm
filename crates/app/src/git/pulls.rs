mod api;
mod model;
#[cfg(test)]
mod tests;

use super::*;
use crate::editor::{Command, Motion};
use api::{Api, Github};
use gpui::{PromptLevel, ScrollStrategy, UniformListScrollHandle};
pub(crate) use model::*;
use std::collections::HashMap;

#[derive(Default)]
pub(crate) struct Panel {
    pub active: bool,
    pub repo: String,
    pub closed: bool,
    pub page: usize,
    pub list: Vec<Pull>,
    pub cursor: usize,
    pub details: Option<Details>,
    pub patch: Option<Patch>,
    pub code_only: bool,
    pub anchor: Option<usize>,
    pub target: Target,
    pub draft: FieldInput,
    pub status: String,
    pub failed: bool,
    pub scroll: UniformListScrollHandle,
    pub files: UniformListScrollHandle,
    pub lines: UniformListScrollHandle,
    drafts: HashMap<(String, u64, Target), FieldInput>,
}

impl Panel {
    fn switch_target(&mut self, target: Target) {
        let Some(details) = &self.details else { return };
        if target == self.target {
            return;
        }
        let key = |target| (self.repo.clone(), details.pr.number, target);
        if !self.draft.document.is_empty() {
            self.drafts
                .insert(key(self.target.clone()), std::mem::take(&mut self.draft));
        }
        self.draft = self.drafts.remove(&key(target.clone())).unwrap_or_default();
        self.target = target;
    }

    fn clear_details(&mut self) {
        if let Some(details) = self.details.take()
            && !self.draft.document.is_empty()
        {
            self.drafts.insert(
                (self.repo.clone(), details.pr.number, self.target.clone()),
                std::mem::take(&mut self.draft),
            );
        }
        self.target = Target::General;
        self.draft = Default::default();
        self.patch = None;
        self.code_only = false;
        self.anchor = None;
        self.lines = Default::default();
        self.files = Default::default();
    }

    fn show_patch(&mut self, patch: Patch) {
        self.lines = Default::default();
        if let Some(i) = patch.selected {
            self.lines.scroll_to_item(i, ScrollStrategy::Center);
        }
        if let Some(i) = patch.file {
            self.files.scroll_to_item(i, ScrollStrategy::Nearest);
        }
        self.patch = Some(patch);
    }

    pub fn can_send(&self) -> bool {
        self.details.is_some() && !self.draft.document.snapshot().text().trim().is_empty()
    }

    pub fn target_label(&self) -> String {
        if let Target::Reply(id) = self.target
            && let Some(n) = self
                .details
                .as_ref()
                .and_then(|d| d.notes.iter().find(|n| n.path.is_some() && n.id == id))
        {
            let author = n.user.as_ref().map_or("ghost", |u| u.login.as_str());
            let excerpt: String = n
                .body
                .as_deref()
                .unwrap_or_default()
                .lines()
                .find(|s| !s.trim().is_empty() && !s.trim().starts_with("```"))
                .unwrap_or_default()
                .chars()
                .take(100)
                .collect();
            return format!("Ответ @{author} · {excerpt}");
        }
        self.target.label()
    }

    pub fn login_hint(&self) -> &'static str {
        if api::authenticated() {
            "Напишите комментарий"
        } else {
            "Для отправки задайте GH_TOKEN или GITHUB_TOKEN"
        }
    }
}

impl ArtStorm {
    pub(crate) fn show_pulls(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.root.is_none() {
            self.report("Откройте репозиторий GitHub", cx);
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
        panel.browser = None;
        panel.branches = None;
        panel.diff_task = None;
        panel.diff = None;
        panel.pulls.active = true;
        self.focus_git(InputSurface::GitList, window, cx);
        self.refresh_pulls(window, cx);
    }

    pub(super) fn refresh_pulls(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(p) = self.git.as_ref().map(|g| &g.pulls) else {
            return;
        };
        self.pull_page(p.closed, p.page.max(1), true, window, cx)
    }

    pub(crate) fn pull_page(
        &mut self,
        closed: bool,
        page: usize,
        refresh: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(root), Some(g)) = (self.root.clone(), &mut self.git) else {
            return;
        };
        if g.operation.is_some() || !g.pulls.active {
            return;
        }
        let p = &mut g.pulls;
        let old = refresh
            .then(|| p.details.as_ref().map(|d| (p.repo.clone(), d.pr.number)))
            .flatten();
        p.status = "Загрузка Pull Requests…".into();
        p.failed = false;
        if !refresh {
            p.clear_details();
            g.focus = Some(InputSurface::GitList);
        }
        p.closed = closed;
        p.page = page;
        let task = cx.background_executor().spawn(async move {
            let repo = api::repository(&root)?;
            let list = Github(repo.clone()).list(closed, page)?;
            Ok::<_, anyhow::Error>((repo, list))
        });
        g.status_task = Some(cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |view, window, cx| {
                let Some(g) = &mut view.git else { return };
                g.status_task = None;
                let p = &mut g.pulls;
                match result {
                    Ok((repo, list)) => {
                        let selected = old.and_then(|(r, n)| {
                            list.iter().position(|pr| r == repo && n == pr.number)
                        });
                        if selected.is_none() {
                            p.clear_details();
                            if g.focus.is_some() {
                                g.focus = Some(InputSurface::GitList);
                            }
                        }
                        p.repo = repo;
                        p.list = list;
                        p.cursor = selected.unwrap_or(0);
                        p.scroll.scroll_to_item(p.cursor, ScrollStrategy::Nearest);
                        p.status = if p.list.is_empty() {
                            "На этой странице нет Pull Requests".into()
                        } else {
                            String::new()
                        };
                        if let Some(i) = selected {
                            view.select_pull(i, window, cx)
                        }
                    }
                    Err(e) => {
                        p.failed = true;
                        p.status = format!("{e:#}");
                        if !refresh {
                            p.list.clear()
                        }
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(crate) fn select_pull(&mut self, index: usize, window: &Window, cx: &mut Context<Self>) {
        self.load_pull(index, false, window, cx);
    }

    fn load_pull(&mut self, index: usize, posted: bool, window: &Window, cx: &mut Context<Self>) {
        let Some(g) = &mut self.git else { return };
        if g.busy() || !g.pulls.active {
            return;
        }
        let p = &mut g.pulls;
        let Some(number) = p.list.get(index).map(|pr| pr.number) else {
            return;
        };
        if p.details.as_ref().is_some_and(|d| d.pr.number != number) {
            p.clear_details();
        }
        p.cursor = index;
        p.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
        p.status = if posted {
            "Комментарий опубликован. Обновление обсуждения…".into()
        } else {
            format!("Загрузка #{number} · обсуждение и файлы…")
        };
        p.failed = false;
        let api = Github(p.repo.clone());
        let task = cx
            .background_executor()
            .spawn(async move { api.details(number) });
        g.status_task = Some(cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |view, cx| {
                let Some(g) = &mut view.git else { return };
                g.status_task = None;
                let p = &mut g.pulls;
                match result {
                    Ok(details) => {
                        if p.details.is_none() {
                            p.draft = p
                                .drafts
                                .remove(&(p.repo.clone(), number, Target::General))
                                .unwrap_or_default();
                        }
                        p.status = if posted {
                            "Комментарий опубликован на GitHub".into()
                        } else if details.files.len() >= 3000 || details.notes.len() >= 3000 {
                            "Большой PR · показаны первые 3000 записей каждого типа".into()
                        } else {
                            String::new()
                        };
                        if let Some(row) = p.list.get_mut(index) {
                            *row = details.pr.clone()
                        }
                        p.patch = None;
                        p.anchor = None;
                        p.code_only &= details.notes.iter().any(|n| n.path.is_some());
                        p.details = Some(details);
                    }
                    Err(e) => {
                        p.failed = true;
                        p.status = if posted {
                            format!(
                                "Комментарий опубликован. Не удалось обновить обсуждение. {e:#}"
                            )
                        } else {
                            format!("{e:#}")
                        };
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(crate) fn pull_action(
        &mut self,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.finish_input_composition(window, cx);
        let Some(g) = &mut self.git else { return };
        if !g.pulls.active || g.busy() {
            return;
        }
        let p = &mut g.pulls;
        let Some(d) = &p.details else { return };
        let mut focus = InputSurface::GitList;
        match action {
            Action::Discussion(code_only) => {
                p.patch = None;
                p.code_only = code_only;
                p.switch_target(Target::General);
            }
            Action::Jump(index) => {
                let Some(n) = d.notes.get(index) else { return };
                let patch = d.jump(n);
                let target = Target::Reply(n.in_reply_to_id.unwrap_or(n.id));
                p.anchor = Some(index);
                p.show_patch(patch);
                p.switch_target(target);
            }
            Action::File(i) => {
                if i >= d.files.len() {
                    return;
                }
                p.show_patch(d.file(i));
                p.switch_target(Target::General);
            }
            Action::Compose(target) => {
                p.switch_target(target);
                focus = InputSurface::GitMessage;
            }
            Action::Line(i) => {
                let Some(patch) = &mut p.patch else { return };
                if patch.file.is_none() {
                    return;
                }
                let Some((side, line)) = patch.rows.get(i).and_then(Row::anchor) else {
                    return;
                };
                patch.selected = Some(i);
                let target = Target::Line {
                    head: d.pr.head.sha.clone(),
                    base: d.pr.base.sha.clone(),
                    path: patch.path.clone(),
                    side,
                    line,
                };
                p.switch_target(target);
                focus = InputSurface::GitMessage;
            }
        }
        self.focus_git(focus, window, cx);
    }

    pub(crate) fn send_pull_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_input_composition(window, cx);
        let (Some(root), Some(g)) = (self.root.clone(), &mut self.git) else {
            return;
        };
        if !g.pulls.active || g.busy() || !g.pulls.can_send() {
            return;
        }
        let p = &mut g.pulls;
        if !api::authenticated() {
            p.failed = true;
            p.status = "Задайте GH_TOKEN или GITHUB_TOKEN и перезапустите ArtStorm".into();
            cx.notify();
            return;
        }
        let repo = p.repo.clone();
        let pr = p.details.as_ref().unwrap().pr.clone();
        let target = p.target.clone();
        let text = p.draft.document.snapshot().text();
        let version = p.draft.document.version();
        let description = format!(
            "{} #{}\n{}\n\n{}",
            repo,
            pr.number,
            p.target_label(),
            text.chars().take(500).collect::<String>()
        );
        let answer = window.prompt(
            PromptLevel::Warning,
            "Опубликовать на GitHub?",
            Some(&description),
            &["Отмена", "Опубликовать"],
            cx,
        );
        let executor = cx.background_executor().clone();
        g.operation = Some(cx.spawn_in(window, async move |view, cx| {
            if answer.await != Ok(1) {
                let _ = view.update(cx, |view, cx| {
                    if let Some(g) = &mut view.git {
                        g.operation = None;
                    }
                    cx.notify();
                });
                return;
            }
            let _ = view.update(cx, |view, cx| {
                if let Some(g) = &mut view.git {
                    g.pulls.status = "Отправка…".into();
                    g.pulls.failed = false;
                }
                cx.notify();
            });
            let result = executor
                .spawn(async move {
                    if api::repository(&root)? != repo {
                        anyhow::bail!("Изменился origin. Обновите список PR")
                    }
                    Github(repo).publish(&pr, &target, &text)
                })
                .await;
            let _ = view.update_in(cx, |view, window, cx| {
                let Some(g) = &mut view.git else { return };
                g.operation = None;
                let p = &mut g.pulls;
                match result {
                    Ok(()) => {
                        if version == p.draft.document.version() {
                            p.draft = FieldInput::default();
                            p.switch_target(Target::General);
                        }
                        let index = p.cursor;
                        view.load_pull(index, true, window, cx);
                    }
                    Err(e) => {
                        p.failed = true;
                        p.status = format!("{e:#}. Перед повтором проверьте обсуждение.");
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(crate) fn pull_key(
        &mut self,
        command: Command,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let surface = self.input_surface();
        let Some(g) = self.git.as_mut().filter(|g| g.pulls.active) else {
            return false;
        };
        let busy = g.busy();
        let p = &mut g.pulls;
        match (surface, command) {
            (_, Command::MoveHunk(step)) => {
                if let Some(d) = &p.details {
                    let anchors: Vec<_> = d
                        .notes
                        .iter()
                        .enumerate()
                        .filter(|(_, n)| n.path.is_some() && n.in_reply_to_id.is_none())
                        .map(|(i, _)| i)
                        .collect();
                    if !anchors.is_empty() {
                        let pos = p
                            .anchor
                            .and_then(|selected| anchors.iter().position(|&i| i == selected))
                            .map(|i| {
                                (i as isize + step).rem_euclid(anchors.len() as isize) as usize
                            })
                            .unwrap_or(if step < 0 { anchors.len() - 1 } else { 0 });
                        self.pull_action(Action::Jump(anchors[pos]), window, cx);
                    }
                }
            }
            (_, Command::Commit) => self.send_pull_comment(window, cx),
            (InputSurface::GitList, Command::Move(Motion::Lines(d), false)) => {
                if !busy && !p.list.is_empty() {
                    let next = p.cursor.saturating_add_signed(d).min(p.list.len() - 1);
                    if next != p.cursor {
                        p.clear_details();
                        p.cursor = next;
                        p.scroll.scroll_to_item(next, ScrollStrategy::Nearest);
                        p.status.clear();
                        cx.notify();
                    }
                }
            }
            (InputSurface::GitList, Command::Enter) if p.details.is_none() => {
                let index = p.cursor;
                self.select_pull(index, window, cx)
            }
            (InputSurface::GitList, Command::Tab | Command::PreviousField)
                if p.details.is_none() =>
            {
                return true;
            }
            _ => return false,
        }
        true
    }
}

#[derive(Clone)]
pub(crate) enum Action {
    Discussion(bool),
    Jump(usize),
    File(usize),
    Compose(Target),
    Line(usize),
}
