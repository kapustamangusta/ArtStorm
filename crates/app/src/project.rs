use std::{
    collections::{BTreeMap, HashSet},
    ffi::OsString,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use editor_core::{Document, Selection};
use editor_language::{RustSyntax, lsp};
use editor_workspace::{FileIndex, OpenFile, SaveJob, SaveOutcome, dunce_path, normalize};
use gpui::{Context, PathPromptOptions, PromptLevel, Window};

use crate::{ArtStorm, Picker, Suggestions, Tab, editor::Viewport};

#[derive(Default)]
pub(crate) struct Folder {
    folders: BTreeMap<OsString, Folder>,
    files: Vec<PathBuf>,
}

#[derive(Clone)]
pub(crate) struct TreeRow {
    pub path: PathBuf,
    pub depth: usize,
    pub directory: bool,
}

impl Folder {
    fn from_index(index: &FileIndex) -> Self {
        let mut tree = Self::default();
        for path in &index.paths {
            let mut folder = &mut tree;
            for component in path.parent().unwrap_or(Path::new("")).components() {
                folder = folder
                    .folders
                    .entry(component.as_os_str().to_owned())
                    .or_default();
            }
            folder.files.push(path.clone());
        }
        tree
    }

    fn rows(
        &self,
        base: &Path,
        depth: usize,
        expanded: &HashSet<PathBuf>,
        rows: &mut Vec<TreeRow>,
    ) {
        for (name, folder) in &self.folders {
            let path = base.join(name);
            rows.push(TreeRow {
                path: path.clone(),
                depth,
                directory: true,
            });
            if expanded.contains(&path) {
                folder.rows(&path, depth + 1, expanded, rows);
            }
        }
        rows.extend(self.files.iter().cloned().map(|path| TreeRow {
            path,
            depth,
            directory: false,
        }));
    }
}

pub(crate) fn basename(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

impl ArtStorm {
    pub fn open_initial(&mut self, path: PathBuf, window: &Window, cx: &mut Context<Self>) {
        let task = cx.background_executor().spawn(async move {
            let path = dunce_path(&path)?;
            Ok::<_, std::io::Error>((path.is_dir(), path))
        });
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |view, window, cx| match result {
                Ok((true, path)) => view.set_root(path, window, cx),
                Ok((false, path)) => view.open_file(path, None, window, cx),
                Err(error) => view.report(format!("Не удалось открыть путь: {error}"), cx),
            });
        })
        .detach();
    }

    pub fn choose_path(&mut self, directories: bool, window: &Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: !directories,
            directories,
            multiple: false,
            prompt: Some(
                if directories {
                    "Открыть папку"
                } else {
                    "Открыть файл"
                }
                .into(),
            ),
        });
        cx.spawn_in(window, async move |view, cx| {
            let result = paths.await;
            let _ = view.update_in(cx, |view, window, cx| match result {
                Ok(Ok(Some(paths))) => {
                    if let Some(path) = paths.into_iter().next() {
                        view.open_initial(path, window, cx);
                    }
                }
                Ok(Err(error)) => view.report(format!("Выбор пути: {error:#}"), cx),
                _ => {}
            });
        })
        .detach();
    }

    fn set_root(&mut self, root: PathBuf, window: &Window, cx: &mut Context<Self>) {
        if self.root.as_ref() != Some(&root) {
            self.open_generation += 1;
            self.root = Some(root);
            self.tree_rows.clear();
            self.expanded.clear();
            self.index = None;
            self.tree = Folder::default();
            self.picker = None;
            self.lsp_root = None;
            self.encoding = None;
            self.language = None;
            self.language_status.clear();
            self.lsp_generation += 1;
            for tab in &mut self.tabs {
                tab.diagnostics.clear();
            }
            self.ensure_language(window, cx);
        }
        self.refresh_index(window, cx);
    }

    pub fn refresh_index(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            return;
        };
        self.root_generation += 1;
        let generation = self.root_generation;
        let task = cx.background_executor().spawn(async move {
            let index = FileIndex::build(&root);
            let tree = Folder::from_index(&index);
            (index, tree)
        });
        self.report("Индексация папки…", cx);
        cx.spawn_in(window, async move |view, cx| {
            let (index, tree) = task.await;
            let _ = view.update_in(cx, |view, window, cx| {
                if view.root_generation != generation {
                    return;
                }
                view.message = if index.warnings == 0 {
                    format!("Файлов в проекте: {}", index.paths.len())
                } else {
                    format!(
                        "Файлов в проекте: {} · ошибки обхода: {}",
                        index.paths.len(),
                        index.warnings
                    )
                };
                view.index = Some(Arc::new(index));
                view.tree = tree;
                view.rebuild_tree();
                view.search_picker(window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn rebuild_tree(&mut self) {
        self.tree_rows.clear();
        self.tree
            .rows(Path::new(""), 0, &self.expanded, &mut self.tree_rows);
    }

    pub fn tree_click(&mut self, row: TreeRow, window: &Window, cx: &mut Context<Self>) {
        if row.directory {
            if !self.expanded.remove(&row.path) {
                self.expanded.insert(row.path);
            }
            self.rebuild_tree();
            cx.notify();
        } else if let Some(root) = &self.root {
            self.open_file(root.join(row.path), None, window, cx);
        }
    }

    pub fn open_file(
        &mut self,
        path: PathBuf,
        target: Option<lsp::Location>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let target = target.map(|target| (self.encoding.unwrap_or_default(), target.position));
        self.open_generation += 1;
        let generation = self.open_generation;
        if let Some(index) = self.tabs.iter().position(|tab| tab.file.path == path) {
            self.select_tab(index, window, cx);
            if let Some((encoding, position)) = target {
                let byte = encoding.byte(&self.tabs[index].file.document, position);
                self.jump_to(byte, window, cx);
            }
            return;
        }
        let task = cx.background_executor().spawn(async move {
            let file = OpenFile::load(&path)?;
            let rust_root = if file.path.extension().is_some_and(|ext| ext == "rs") {
                file.path
                    .ancestors()
                    .skip(1)
                    .find(|dir| dir.join("Cargo.toml").is_file())
                    .map(Path::to_owned)
            } else {
                None
            };
            Ok::<_, anyhow::Error>((file, rust_root))
        });
        self.report("Открытие файла…", cx);
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |view, window, cx| {
                if view.open_generation != generation {
                    return;
                }
                let (file, rust_root) = match result {
                    Ok(result) => result,
                    Err(error) => {
                        view.report(format!("{error:#}"), cx);
                        return;
                    }
                };
                let (index, added) =
                    match view.tabs.iter().position(|tab| tab.file.path == file.path) {
                        Some(index) => (index, false),
                        None => (view.add_tab(file), true),
                    };
                view.select_tab(index, window, cx);
                if let Some((encoding, position)) = target {
                    let byte = encoding.byte(&view.tabs[index].file.document, position);
                    view.jump_to(byte, window, cx);
                }
                let id = view.tabs[index].id;
                let existing_language = view.language.is_some();
                if view.root.is_none() && view.lsp_root.is_none() {
                    view.lsp_root = rust_root.or_else(|| {
                        view.tabs[index].uri.as_ref()?;
                        view.tabs[index].file.path.parent().map(Path::to_owned)
                    });
                }
                view.ensure_language(window, cx);
                if existing_language
                    && let (Some(client), Some(uri)) = (&view.language, &view.tabs[index].uri)
                    && added
                {
                    client.open(uri.clone(), view.tabs[index].file.document.snapshot());
                }
                if added {
                    view.schedule_analysis(id, window, cx);
                }
                view.report("", cx);
            });
        })
        .detach();
    }

    fn add_tab(&mut self, file: OpenFile) -> usize {
        let uri = if file.path.extension().is_some_and(|ext| ext == "rs") {
            lsp::file_uri(&file.path)
        } else {
            None
        };
        self.next_tab_id += 1;
        self.tabs.push(Tab {
            id: self.next_tab_id,
            file,
            uri,
            viewport: Viewport::default(),
            saving: false,
            syntax: Arc::new(Mutex::new(None)),
            analysis: None,
            highlights: Vec::new(),
            highlight_version: None,
            diagnostics: Vec::new(),
        });
        self.tabs.len() - 1
    }

    pub fn select_tab(&mut self, index: usize, _window: &Window, cx: &mut Context<Self>) {
        self.open_generation += 1;
        if let Some(tab) = self.tab_mut() {
            tab.file.document.commit_composition();
        }
        self.active = Some(index);
        self.picker = None;
        self.suggestions = None;
        cx.notify();
    }

    pub fn close_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let tab = &self.tabs[index];
        if tab.saving {
            self.report("Дождитесь сохранения файла", cx);
            return;
        }
        if tab.file.dirty() {
            let id = tab.id;
            let name = basename(&tab.file.path);
            let answer = window.prompt(
                PromptLevel::Warning,
                "Закрыть файл без сохранения?",
                Some(&name),
                &["Отмена", "Закрыть файл"],
                cx,
            );
            cx.spawn_in(window, async move |view, cx| {
                if answer.await == Ok(1) {
                    let _ = view.update_in(cx, |view, _, cx| {
                        if let Some(index) =
                            view.tabs.iter().position(|tab| tab.id == id && !tab.saving)
                        {
                            view.remove_tab(index, cx);
                        }
                    });
                }
            })
            .detach();
        } else {
            self.remove_tab(index, cx);
        }
    }

    fn remove_tab(&mut self, index: usize, cx: &mut Context<Self>) {
        let tab = self.tabs.remove(index);
        if let (Some(client), Some(uri)) = (&self.language, tab.uri) {
            client.close(uri);
        }
        self.active = match self.active {
            _ if self.tabs.is_empty() => None,
            Some(active) if active >= index => Some(
                active
                    .saturating_sub(usize::from(active > index))
                    .min(self.tabs.len() - 1),
            ),
            active => active,
        };
        self.suggestions = None;
        cx.notify();
    }

    pub fn can_close_window(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.tabs.iter().any(|tab| tab.saving) {
            self.report("Дождитесь сохранения файлов", cx);
            return false;
        }
        if self.tabs.iter().all(|tab| !tab.file.dirty()) {
            return true;
        }
        if !self.closing {
            self.closing = true;
            let answer = window.prompt(
                PromptLevel::Warning,
                "Закрыть ArtStorm без сохранения?",
                Some("В открытых вкладках есть несохранённые изменения."),
                &["Отмена", "Выйти"],
                cx,
            );
            cx.spawn_in(window, async move |view, cx| {
                let exit = answer.await == Ok(1);
                let _ = view.update_in(cx, |view, window, _cx| {
                    view.closing = false;
                    if exit && view.tabs.iter().all(|tab| !tab.saving) {
                        window.remove_window();
                    }
                });
            })
            .detach();
        }
        false
    }

    pub fn save_active(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tab_mut() else { return };
        if tab.saving || !tab.file.dirty() {
            return;
        }
        tab.saving = true;
        let id = tab.id;
        let job = tab.file.save_job();
        self.save(id, job, None, window, cx);
    }

    fn save(
        &mut self,
        id: u64,
        job: SaveJob,
        confirmed_disk: Option<Option<Arc<[u8]>>>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let task = cx.background_executor().spawn(async move {
            match confirmed_disk {
                Some(bytes) => job.run_with_expected(bytes),
                None => job.run(),
            }
        });
        self.report("Сохранение…", cx);
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |view, window, cx| {
                let Some(tab) = view.tabs.iter_mut().find(|tab| tab.id == id) else {
                    return;
                };
                match result {
                    Ok(SaveOutcome::Saved(saved)) => {
                        tab.saving = false;
                        tab.file.mark_saved(saved);
                        if let (Some(client), Some(uri)) = (&view.language, &tab.uri) {
                            client.save(uri.clone());
                        }
                        let message = if tab.file.dirty() {
                            "Снимок сохранён · есть новые правки"
                        } else {
                            "Файл сохранён"
                        };
                        view.report(message, cx);
                    }
                    Ok(SaveOutcome::Conflict(bytes)) => view.save_conflict(id, bytes, window, cx),
                    Err(error) => {
                        tab.saving = false;
                        view.report(format!("Сохранение: {error:#}"), cx);
                    }
                }
            });
        })
        .detach();
    }

    fn save_conflict(
        &mut self,
        id: u64,
        bytes: Option<Arc<[u8]>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.iter().find(|tab| tab.id == id) else {
            return;
        };
        let path = tab.file.path.to_string_lossy();
        let answer = window.prompt(
            PromptLevel::Warning,
            if bytes.is_some() {
                "Файл изменился на диске"
            } else {
                "Файл удалён с диска"
            },
            Some(&path),
            &["Отмена", "Записать версию редактора"],
            cx,
        );
        cx.spawn_in(window, async move |view, cx| {
            let overwrite = answer.await == Ok(1);
            let _ = view.update_in(cx, |view, window, cx| {
                let Some(tab) = view.tabs.iter_mut().find(|tab| tab.id == id) else {
                    return;
                };
                if overwrite {
                    let job = tab.file.save_job();
                    view.save(id, job, Some(bytes), window, cx);
                } else {
                    tab.saving = false;
                    view.report("Сохранение отменено", cx);
                }
            });
        })
        .detach();
    }

    pub fn open_picker(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.root.is_none() {
            self.choose_path(true, window, cx);
            return;
        }
        if let Some(tab) = self.tab_mut() {
            tab.file.document.commit_composition();
        }
        self.suggestions = None;
        self.picker = Some(Picker {
            query: Document::new(""),
            results: Vec::new(),
            selected: 0,
            task: None,
        });
        self.search_picker(window, cx);
        cx.notify();
    }

    pub fn search_picker(&mut self, window: &Window, cx: &mut Context<Self>) {
        let (Some(picker), Some(index)) = (&mut self.picker, &self.index) else {
            return;
        };
        let query = picker.query.snapshot().text();
        picker.results.clear();
        picker.selected = 0;
        let index = index.clone();
        let task = cx.background_executor().spawn(async move {
            index
                .search(&query, 100)
                .into_iter()
                .map(Path::to_owned)
                .collect::<Vec<_>>()
        });
        picker.task = Some(cx.spawn_in(window, async move |view, cx| {
            let results = task.await;
            let _ = view.update_in(cx, |view, _, cx| {
                if let Some(picker) = &mut view.picker {
                    picker.results = results;
                    cx.notify();
                }
            });
        }));
    }

    pub fn open_picker_result(&mut self, index: usize, window: &Window, cx: &mut Context<Self>) {
        let Some(result) = self
            .picker
            .as_ref()
            .and_then(|picker| picker.results.get(index))
        else {
            return;
        };
        if let Some(root) = &self.root {
            let path = root.join(result);
            self.picker = None;
            self.open_file(path, None, window, cx);
        }
    }

    fn ensure_language(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.language.is_some() || !self.tabs.iter().any(|tab| tab.uri.is_some()) {
            return;
        }
        let Some(root) = self.root.clone().or_else(|| self.lsp_root.clone()) else {
            return;
        };
        self.lsp_generation += 1;
        let generation = self.lsp_generation;
        let (client, events) = lsp::Client::start(root);
        for tab in &self.tabs {
            if let Some(uri) = &tab.uri {
                client.open(uri.clone(), tab.file.document.snapshot());
            }
        }
        self.language = Some(client);
        self.language_status = "Запуск rust-analyzer…".to_owned();
        cx.spawn_in(window, async move |view, cx| {
            while let Ok(event) = events.recv().await {
                let keep = view.update_in(cx, |view, window, cx| {
                    if view.lsp_generation != generation {
                        return false;
                    }
                    view.receive_language(event, window, cx);
                    true
                });
                if !matches!(keep, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    pub fn schedule_analysis(&mut self, id: u64, window: &Window, cx: &mut Context<Self>) {
        let Some(tab) = self
            .tabs
            .iter_mut()
            .find(|tab| tab.id == id && tab.uri.is_some())
        else {
            return;
        };
        let syntax = tab.syntax.clone();
        let snapshot = tab.file.document.snapshot();
        let version = snapshot.version;
        let executor = cx.background_executor().clone();
        tab.analysis = Some(cx.spawn_in(window, async move |view, cx| {
            executor.timer(Duration::from_millis(65)).await;
            let send = view.update_in(cx, |view, _, _| {
                if let Some(tab) = view.tabs.iter().find(|tab| tab.id == id)
                    && tab.file.document.version() == version
                    && let (Some(client), Some(uri)) = (&view.language, &tab.uri)
                {
                    client.change(uri.clone(), snapshot.clone());
                }
            });
            if send.is_err() {
                return;
            }
            let highlights = executor
                .spawn(async move {
                    let mut syntax = syntax.lock().ok()?;
                    if syntax.is_none() {
                        *syntax = RustSyntax::new().ok();
                    }
                    Some(syntax.as_mut()?.update(snapshot.text()))
                })
                .await;
            let _ = view.update_in(cx, |view, _, cx| {
                if let Some(tab) = view
                    .tabs
                    .iter_mut()
                    .find(|tab| tab.id == id && tab.file.document.version() == version)
                    && let Some(highlights) = highlights
                {
                    tab.highlights = highlights;
                    tab.highlight_version = Some(version);
                    cx.notify();
                }
            });
        }));
    }

    pub fn language_request(&mut self, kind: lsp::Request, cx: &mut Context<Self>) {
        let Some(tab) = self.tab() else { return };
        let Some(uri) = &tab.uri else { return };
        let (Some(client), Some(encoding)) = (&self.language, self.encoding) else {
            self.report(self.language_status.clone(), cx);
            return;
        };
        client.change(uri.clone(), tab.file.document.snapshot());
        client.request(uri.clone(), &tab.file.document, encoding, kind);
        self.report("Запрос к rust-analyzer…", cx);
    }

    fn query_is_current(&self, uri: &str, version: u64, caret: usize) -> bool {
        self.picker.is_none()
            && self.tab().is_some_and(|tab| {
                tab.uri.as_deref() == Some(uri)
                    && tab.file.document.version() == version
                    && tab.file.document.selection().head == caret
            })
    }

    fn receive_language(&mut self, event: lsp::Event, window: &Window, cx: &mut Context<Self>) {
        match event {
            lsp::Event::Ready(encoding) => {
                self.encoding = Some(encoding);
                self.language_status = "rust-analyzer".to_owned();
            }
            lsp::Event::Failed(error) => {
                self.encoding = None;
                self.language_status = error;
            }
            lsp::Event::Diagnostics {
                uri,
                version,
                items,
            } => {
                if let Some(tab) = self.tabs.iter_mut().find(|tab| {
                    tab.uri.as_deref() == Some(&uri) && tab.file.document.version() == version
                }) {
                    tab.diagnostics = items;
                }
            }
            lsp::Event::Definition {
                uri,
                version,
                caret,
                target,
            } if self.query_is_current(&uri, version, caret) => {
                if let Some(target) = target {
                    self.open_file(target.path.clone(), Some(target), window, cx);
                } else {
                    self.message = "Определение не найдено".to_owned();
                }
            }
            lsp::Event::Completion {
                uri,
                version,
                caret,
                items,
            } if self.query_is_current(&uri, version, caret) => {
                self.message = if items.is_empty() {
                    "Нет вариантов".to_owned()
                } else {
                    String::new()
                };
                self.suggestions =
                    (!items.is_empty()).then_some(Suggestions { items, selected: 0 });
            }
            lsp::Event::RequestError {
                uri,
                version,
                caret,
                message,
            } if self.query_is_current(&uri, version, caret) => {
                self.message = message;
            }
            _ => {}
        }
        cx.notify();
    }

    pub fn accept_completion(&mut self, index: usize, window: &Window, cx: &mut Context<Self>) {
        let (Some(suggestions), Some(encoding)) = (self.suggestions.take(), self.encoding) else {
            return;
        };
        let Some(completion) = suggestions.items.into_iter().nth(index) else {
            return;
        };
        let Some(tab) = self.tab_mut() else { return };
        let document = &mut tab.file.document;
        let selection = document.selection();
        let primary = completion.range.map_or_else(
            || {
                let start = document.line_start(document.line_at(selection.head));
                let prefix = document.slice(start..selection.head);
                let token_bytes = prefix
                    .chars()
                    .rev()
                    .take_while(|ch| ch.is_alphanumeric() || *ch == '_')
                    .map(char::len_utf8)
                    .sum::<usize>();
                selection.head - token_bytes..selection.head
            },
            |range| encoding.range(document, range),
        );
        let mut edits = completion
            .additional_edits
            .into_iter()
            .map(|(range, text)| {
                (
                    encoding.range(document, range),
                    normalize(&text).into_owned(),
                    false,
                )
            })
            .collect::<Vec<_>>();
        edits.push((primary, normalize(&completion.text).into_owned(), true));
        edits.sort_by_key(|(range, _, _)| (range.start, range.end));
        let start = edits[0].0.start;
        let mut end = start;
        let mut replacement = String::new();
        let mut caret = start;
        for (range, text, primary) in edits {
            if range.start < end {
                self.report("Пересекающиеся правки автодополнения", cx);
                return;
            }
            replacement.push_str(&document.slice(end..range.start));
            replacement.push_str(&text);
            end = range.end;
            if primary {
                caret = start + replacement.len();
            }
        }
        document.replace_and_select(start..end, &replacement, Selection::caret(caret));
        self.changed(window, cx);
    }

    pub fn report(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        self.message = message.into();
        cx.notify();
    }
}
