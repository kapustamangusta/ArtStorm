use std::rc::Rc;

use anyhow::{Context as _, ensure};
use editor_language::lsp;
use gpui::{Context, Window};

use crate::{ArtStorm, ServerKey, menu::MenuItem, refactor::WorkspaceRequest};

pub(crate) enum QuickFixTarget {
    Pointer(usize),
    Diagnostic(usize),
}

pub(crate) struct QuickFixRequest {
    id: u64,
    source: u64,
    version: u64,
    generation: u64,
    workspace: WorkspaceRequest,
}

pub(crate) struct ActiveFix {
    request: Rc<QuickFixRequest>,
    changed: bool,
    applying_command_edit: bool,
    command_error: Option<String>,
}

enum FixContinuation {
    Finish,
    Execute(lsp::ActionCommand),
    Reply(lsp::ActionEditId),
}

impl ArtStorm {
    pub(crate) fn request_quick_fixes(
        &mut self,
        target: QuickFixTarget,
    ) -> Option<Rc<QuickFixRequest>> {
        self.quick_fix_generation += 1;
        let tab = self.tab()?;
        let key = tab.server_key.as_ref()?;
        let uri = tab.uri.as_ref()?;
        let session = self.languages.get(key)?;
        let capabilities = session.capabilities.filter(|item| item.code_actions)?;
        let document = &tab.file.document;
        let diagnostics: Vec<_> = match target {
            QuickFixTarget::Diagnostic(index) => vec![tab.diagnostics.get(index)?],
            QuickFixTarget::Pointer(byte) => tab
                .diagnostics
                .iter()
                .filter(|item| {
                    let range = capabilities.encoding.range(document, item.range);
                    (range.start..=range.end).contains(&byte)
                })
                .collect(),
        };
        let range = diagnostics.first()?.range;
        let request = Rc::new(QuickFixRequest {
            id: self.quick_fix_generation,
            source: tab.id,
            version: document.version(),
            generation: session.generation,
            workspace: WorkspaceRequest::new(self, key),
        });
        self.sync_language_documents(key, session);
        session.client.request(
            uri.clone(),
            document,
            capabilities.encoding,
            lsp::Request::quick_fixes(range, diagnostics),
            request.id,
        );
        Some(request)
    }

    fn quick_fix_is_current(&self, request: &QuickFixRequest) -> bool {
        self.languages
            .get(&request.workspace.key)
            .is_some_and(|session| {
                session.generation == request.generation && session.capabilities.is_some()
            })
            && self.buffer(request.source).is_some_and(|tab| {
                tab.server_key.as_ref() == Some(&request.workspace.key)
                    && tab.file.document.version() == request.version
                    && tab.file.document.marked_range().is_none()
            })
    }

    fn listed_fix(&self, key: &ServerKey, id: Option<u64>) -> Option<Rc<QuickFixRequest>> {
        self.context_menu
            .as_ref()?
            .quick_fixes
            .as_ref()
            .filter(|request| &request.workspace.key == key && id.is_none_or(|id| request.id == id))
            .cloned()
    }

    pub(crate) fn receive_quick_fixes(
        &mut self,
        key: &ServerKey,
        id: u64,
        items: Vec<lsp::CodeAction>,
        cx: &mut Context<Self>,
    ) {
        let Some(request) = self.listed_fix(key, Some(id)) else {
            return;
        };
        if !self.quick_fix_is_current(&request) {
            self.replace_quick_fix_items(vec![fix_notice("Диагностика изменилась")], cx);
            return;
        }
        let can_resolve = self.languages[key]
            .capabilities
            .unwrap()
            .resolve_code_actions;
        let mut actions = Vec::new();
        for action in items {
            let request = request.clone();
            let enabled = action.disabled.is_none() && (!action.needs_resolution() || can_resolve);
            let label = match &action.disabled {
                Some(reason) => format!("{} · {reason}", action.title),
                None => action.title.clone(),
            };
            actions.push(
                MenuItem::new(label, move |view, window, cx| {
                    view.start_quick_fix(request, action, window, cx);
                })
                .enabled(enabled),
            );
        }
        if actions.is_empty() {
            actions.push(fix_notice("Быстрых исправлений нет"));
        }
        self.replace_quick_fix_items(actions, cx);
    }

    fn start_quick_fix(
        &mut self,
        request: Rc<QuickFixRequest>,
        action: lsp::CodeAction,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_fix.is_some() {
            self.report("Уже выполняется быстрое исправление", cx);
            return;
        }
        if !self.quick_fix_is_current(&request) {
            self.report("Диагностика изменилась. Откройте меню снова.", cx);
            return;
        }
        self.active_fix = Some(ActiveFix {
            request: request.clone(),
            changed: false,
            applying_command_edit: false,
            command_error: None,
        });
        self.report("Применение исправления…", cx);
        if action.needs_resolution() {
            self.send_fix_request(&request, lsp::Request::ResolveAction(action));
        } else {
            self.apply_quick_fix(request.id, action, window, cx);
        }
    }

    fn send_fix_request(&self, request: &QuickFixRequest, kind: lsp::Request) {
        let tab = self.buffer(request.source).unwrap();
        let session = &self.languages[&request.workspace.key];
        session.client.request(
            tab.uri.clone().unwrap(),
            &tab.file.document,
            session.capabilities.unwrap().encoding,
            kind,
            request.id,
        );
    }

    pub(crate) fn apply_quick_fix(
        &mut self,
        id: u64,
        action: lsp::CodeAction,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(active) = self.active_fix.as_ref().filter(|fix| fix.request.id == id) else {
            return;
        };
        let request = active.request.clone();
        let (edits, command) = match action.into_application() {
            Ok(application) => application,
            Err(error) => {
                self.finish_quick_fix(id, Some(error.to_string()), cx);
                return;
            }
        };
        let next = command.map_or(FixContinuation::Finish, FixContinuation::Execute);
        self.apply_fix_edits(request, edits, next, window, cx);
    }

    pub(crate) fn apply_quick_fix_command_edit(
        &mut self,
        key: &ServerKey,
        id: u64,
        edit: lsp::ApplyActionEdit,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let (reply, edits) = edit.into_parts();
        let Some(active) = self.active_fix.as_mut().filter(|fix| {
            fix.request.id == id && &fix.request.workspace.key == key && !fix.applying_command_edit
        }) else {
            self.languages[key]
                .client
                .finish_action_edit(reply, Some("Исправление недоступно".into()));
            return;
        };
        active.applying_command_edit = true;
        let request = active.request.clone();
        self.apply_fix_edits(request, edits, FixContinuation::Reply(reply), window, cx);
    }

    fn apply_fix_edits(
        &mut self,
        request: Rc<QuickFixRequest>,
        edits: Vec<lsp::FileEdits>,
        next: FixContinuation,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let task = request.workspace.load(edits, cx);
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |view, window, cx| {
                let id = request.id;
                let key = &request.workspace.key;
                let Some(session) = view
                    .languages
                    .get(key)
                    .filter(|session| session.generation == request.generation)
                else {
                    return;
                };
                let active = view
                    .active_fix
                    .as_ref()
                    .is_some_and(|fix| fix.request.id == id);
                let capabilities = session.capabilities;
                let result = result.and_then(|targets| {
                    ensure!(
                        active && view.quick_fix_is_current(&request),
                        "файл изменился после запроса"
                    );
                    let encoding = capabilities.context("Языковой сервер остановлен")?.encoding;
                    view.apply_workspace_edits(&request.workspace, targets, encoding, window, cx)
                });
                if let Ok(changed) = &result {
                    let fix = view.active_fix.as_mut().unwrap();
                    fix.changed |= !changed.is_empty();
                    if !matches!(next, FixContinuation::Finish) {
                        let version = view.buffer(request.source).unwrap().file.document.version();
                        let workspace = request.workspace.after_edits(view, changed);
                        let updated = Rc::new(QuickFixRequest {
                            version,
                            workspace,
                            ..*request
                        });
                        view.active_fix.as_mut().unwrap().request = updated;
                        view.sync_language_documents(key, &view.languages[key]);
                    }
                }
                let failure = result.err().map(|error| format!("{error:#}"));
                match next {
                    FixContinuation::Execute(command) if failure.is_none() => {
                        let request = &view.active_fix.as_ref().unwrap().request;
                        view.send_fix_request(request, lsp::Request::ExecuteAction(command));
                    }
                    FixContinuation::Reply(reply) => {
                        if let Some(fix) =
                            view.active_fix.as_mut().filter(|fix| fix.request.id == id)
                        {
                            fix.applying_command_edit = false;
                            if failure.is_some() {
                                fix.command_error = failure.clone();
                            }
                        }
                        view.languages[key]
                            .client
                            .finish_action_edit(reply, failure);
                    }
                    _ => view.finish_quick_fix(id, failure, cx),
                }
            });
        })
        .detach();
    }

    pub(crate) fn fail_quick_fix(
        &mut self,
        key: &ServerKey,
        id: Option<u64>,
        message: &str,
        cx: &mut Context<Self>,
    ) {
        if self.listed_fix(key, id).is_some() {
            self.replace_quick_fix_items(vec![fix_notice(message)], cx);
        }
        if let Some(fix) = self.active_fix.as_ref().filter(|fix| {
            &fix.request.workspace.key == key && id.is_none_or(|id| fix.request.id == id)
        }) {
            self.finish_quick_fix(fix.request.id, Some(message.to_owned()), cx);
        }
    }

    pub(crate) fn finish_quick_fix(
        &mut self,
        id: u64,
        error: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(fix) = self.active_fix.take_if(|fix| fix.request.id == id) else {
            return;
        };
        if let Some(error) = error.or(fix.command_error) {
            let mut message = format!("Быстрое исправление: {error}");
            if fix.changed {
                message.push_str(". Часть правок применена в открытых вкладках.");
            }
            self.report(message, cx);
        } else if fix.changed {
            self.report("Исправление применено. Сохраните изменённые вкладки.", cx);
        } else {
            self.report("Быстрое исправление выполнено", cx);
        }
    }
}

fn fix_notice(message: &str) -> MenuItem {
    MenuItem::new(message.to_owned(), |_, _, _| {}).enabled(false)
}
