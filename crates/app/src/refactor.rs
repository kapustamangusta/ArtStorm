use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, bail, ensure};
use editor_language::{Language, lsp};
use editor_workspace::{OpenFile, dunce_path};
use gpui::{Context, Window};

use crate::{ArtStorm, PickerMode, ServerKey, editor::Viewport, pane::TabView};

pub(crate) struct RenameRequest {
    id: u64,
    key: ServerKey,
    open: HashMap<PathBuf, (u64, u64)>,
}

struct RenameTarget {
    change: lsp::FileEdits,
    file: Option<OpenFile>,
}

fn load_targets(
    root: &Path,
    opened: &HashSet<PathBuf>,
    edits: Vec<lsp::FileEdits>,
) -> Result<Vec<RenameTarget>> {
    let mut paths = HashSet::new();
    edits
        .into_iter()
        .filter(|change| !change.edits.is_empty())
        .map(|mut change| {
            change.path = dunce_path(&change.path)
                .with_context(|| format!("Не удалось открыть {}", change.path.display()))?;
            ensure!(
                change.path.starts_with(root),
                "Файл вне проекта: {}",
                change.path.display()
            );
            ensure!(
                paths.insert(change.path.clone()),
                "Повторные правки одного файла"
            );
            let file = if opened.contains(&change.path) {
                None
            } else {
                let file = OpenFile::load(&change.path)?;
                ensure!(
                    file.path == change.path,
                    "Файл перемещён: {}",
                    change.path.display()
                );
                Some(file)
            };
            Ok(RenameTarget { change, file })
        })
        .collect()
}

impl ArtStorm {
    pub(crate) fn start_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tab() else { return };
        let Some(session) = self.language_session(tab) else {
            self.report("Для этого файла нет языкового сервера", cx);
            return;
        };
        match session.capabilities {
            Some(capabilities) if capabilities.rename => {
                self.show_picker(PickerMode::Rename, window, cx);
                self.report("", cx);
            }
            Some(_) => self.report("Языковой сервер не поддерживает переименование", cx),
            None => self.report(session.status.clone(), cx),
        }
    }

    pub(crate) fn submit_rename(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self
            .picker
            .as_ref()
            .is_some_and(|picker| picker.rename.is_some())
        {
            return;
        }
        self.finish_input_composition(window, cx);
        let Some(picker) = &self.picker else { return };
        let input = picker.query.snapshot().text();
        let name = input.trim();
        if name.is_empty() || name.contains(['\n', '\r']) {
            self.rename_error("Введите новое имя символа".to_owned(), cx);
            return;
        }
        self.rename_generation += 1;
        let id = self.rename_generation;
        let Some(tab) = self.tab() else { return };
        let (Some(key), Some(uri), Some(session)) =
            (&tab.server_key, &tab.uri, self.language_session(tab))
        else {
            return;
        };
        let Some(capabilities) = session.capabilities else {
            self.rename_error(session.status.clone(), cx);
            return;
        };
        let request = RenameRequest {
            id,
            key: key.clone(),
            open: self
                .buffers
                .iter()
                .map(|tab| (tab.file.path.clone(), (tab.id, tab.file.document.version())))
                .collect(),
        };
        self.sync_language_documents(key, session);
        session.client.request(
            uri.clone(),
            &tab.file.document,
            capabilities.encoding,
            lsp::Request::Rename(name.to_owned()),
            id,
        );
        let picker = self.picker.as_mut().unwrap();
        picker.rename = Some(request);
        picker.rename_error = None;
        self.report("", cx);
    }

    pub(crate) fn fail_pending_rename(
        &mut self,
        key: &ServerKey,
        id: Option<u64>,
        message: &str,
        cx: &mut Context<Self>,
    ) {
        if let Some(picker) = &mut self.picker
            && picker
                .rename
                .as_ref()
                .is_some_and(|request| &request.key == key && id.is_none_or(|id| request.id == id))
        {
            picker.rename = None;
            self.rename_error(message.to_owned(), cx);
        }
    }

    fn rename_error(&mut self, message: String, cx: &mut Context<Self>) {
        self.picker.as_mut().unwrap().rename_error = Some(message);
        self.report("", cx);
    }

    pub(crate) fn receive_rename(
        &mut self,
        key: &ServerKey,
        id: u64,
        edits: Vec<lsp::FileEdits>,
        encoding: lsp::Encoding,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(request) = self
            .picker
            .as_ref()
            .and_then(|picker| picker.rename.as_ref())
            .filter(|request| request.id == id && &request.key == key)
        else {
            return;
        };
        let opened = request.open.keys().cloned().collect();
        let root = key.root.clone();
        let task = cx
            .background_executor()
            .spawn(async move { load_targets(&root, &opened, edits) });
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |view, window, cx| {
                let Some(request) = view.picker.as_mut().and_then(|picker| {
                    if picker.rename.as_ref().is_some_and(|request| request.id == id) {
                        picker.rename.take()
                    } else {
                        None
                    }
                }) else {
                    return;
                };
                match result.and_then(|targets| view.apply_rename(request, targets, encoding, window, cx)) {
                    Ok(count) => {
                        view.close_picker(window, cx);
                        view.report(if count == 0 {
                            "Нет правок для переименования".to_owned()
                        } else {
                            format!("Переименование затронуло файлов: {count}. Сохраните изменённые вкладки.")
                        }, cx);
                    }
                    Err(error) => view.rename_error(format!("Переименование: {error:#}"), cx),
                }
            });
        }).detach();
    }

    fn apply_rename(
        &mut self,
        request: RenameRequest,
        targets: Vec<RenameTarget>,
        encoding: lsp::Encoding,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Result<usize> {
        let mut prepared = Vec::with_capacity(targets.len());
        for RenameTarget { change, file } in targets {
            let path = &change.path;
            let tab = self.buffers.iter().find(|tab| &tab.file.path == path);
            let document = match (tab, request.open.get(path), file.as_ref()) {
                (Some(tab), Some(&(id, version)), None)
                    if tab.id == id
                        && tab.file.document.version() == version
                        && tab.file.document.marked_range().is_none()
                        && (tab.server_key.as_ref() == Some(&request.key) || !tab.file.dirty())
                        && change
                            .version
                            .is_none_or(|expected| u64::try_from(expected) == Ok(version)) =>
                {
                    &tab.file.document
                }
                (None, None, Some(file)) if change.version.is_none() => &file.document,
                _ => bail!("Файл изменился после запроса: {}", path.display()),
            };
            let edits = lsp::prepare_text_edits(document, encoding, change.edits)
                .with_context(|| path.display().to_string())?;
            prepared.push((tab.map(|tab| tab.id), file, edits));
        }

        let pane = self.active_pane;
        let mut changed = 0;
        for (id, file, edits) in prepared {
            let id = if let Some(id) = id {
                let tab = self.buffer_mut(id).unwrap();
                let doc = &mut tab.file.document;
                let version = doc.version();
                lsp::apply_text_edits(doc, &edits);
                if doc.version() == version {
                    continue;
                }
                tab.diagnostics.clear();
                id
            } else {
                let mut file = file.unwrap();
                lsp::apply_text_edits(&mut file.document, &edits);
                if !file.dirty() {
                    continue;
                }
                let language = Language::from_path(&file.path);
                let id = self.add_buffer(file, language, Some(request.key.root.clone()), pane);
                self.active_pane_mut().tabs.push(TabView {
                    buffer: id,
                    viewport: Viewport::revealing(),
                    folds: Default::default(),
                });
                self.open_language_document(id, window, cx);
                id
            };
            changed += 1;
            self.schedule_analysis(id, window, cx);
        }
        self.selection_changed(cx);
        self.refresh_find(window, cx);
        Ok(changed)
    }
}
