use std::{
    collections::{BTreeMap, HashSet},
    ffi::OsString,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use editor_core::{Document, Selection};
use editor_language::{RustSyntax, lsp};
use editor_workspace::{FileIndex, OpenFile, SaveJob, SaveOutcome, dunce_path, normalize, search};
use gpui::{Context, PathPromptOptions, PromptLevel, Window};

use crate::{ArtStorm, Buffer, Picker, PickerMode, PickerResult, Suggestions, pane::PaneId};

impl Picker {
    fn filter_symbols(&mut self) {
        let query = self.query.snapshot().text();
        let query = query.trim().to_lowercase();
        self.results = self
            .symbols
            .iter()
            .filter(|symbol| query.is_empty() || symbol.name.to_lowercase().contains(&query))
            .cloned()
            .map(PickerResult::Symbol)
            .collect();
        self.selected = 0;
    }
}

pub(crate) enum FileTarget {
    Definition(lsp::Location),
    Match {
        hit: search::TextMatch,
        query: String,
    },
}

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
        self.open_path_in(self.active_pane, path, window, cx);
    }

    fn open_path_in(
        &mut self,
        pane: PaneId,
        path: PathBuf,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let task = cx.background_executor().spawn(async move {
            let path = dunce_path(&path)?;
            Ok::<_, std::io::Error>((path.is_dir(), path))
        });
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |view, window, cx| match result {
                Ok((true, path)) => view.set_root(path, window, cx),
                Ok((false, path)) => view.open_file_in(pane, path, None, window, cx),
                Err(error) => view.report(format!("Не удалось открыть путь: {error}"), cx),
            });
        })
        .detach();
    }

    pub fn choose_path(&mut self, directories: bool, window: &Window, cx: &mut Context<Self>) {
        let pane = self.active_pane;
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
                        view.open_path_in(pane, path, window, cx);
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
            for pane in &mut self.panes {
                pane.open_generation += 1;
            }
            self.root = Some(root);
            self.tree_rows.clear();
            self.expanded.clear();
            self.index = None;
            self.tree = Folder::default();
            self.picker = None;
            if self.git.is_some() {
                self.git = Some(crate::git::GitPanel::default());
            }
            self.lsp_root = None;
            self.encoding = None;
            self.language = None;
            self.language_status.clear();
            self.lsp_generation += 1;
            for tab in &mut self.buffers {
                tab.diagnostics.clear();
            }
            self.ensure_language(window, cx);
            self.refresh_git(window, cx);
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
                if view.picker.as_ref().is_some_and(|picker| {
                    matches!(picker.mode, PickerMode::Files | PickerMode::Text)
                }) {
                    view.search_picker(window, cx);
                }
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
        target: Option<FileTarget>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.open_file_in(self.active_pane, path, target, window, cx);
    }

    fn open_file_in(
        &mut self,
        pane: PaneId,
        path: PathBuf,
        target: Option<FileTarget>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.pane_mut(pane) else {
            return;
        };
        editor.open_generation += 1;
        let generation = editor.open_generation;
        if let Some(id) = self
            .buffers
            .iter()
            .find(|tab| tab.file.path == path)
            .map(|tab| tab.id)
        {
            self.show_tab(pane, id, window, cx);
            if let Some(target) = target {
                self.select_target(pane, id, target, cx);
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
                if view
                    .pane(pane)
                    .is_none_or(|editor| editor.open_generation != generation)
                {
                    return;
                }
                let (file, rust_root) = match result {
                    Ok(result) => result,
                    Err(error) => {
                        view.report(format!("{error:#}"), cx);
                        return;
                    }
                };
                let (id, added) = match view.buffers.iter().find(|tab| tab.file.path == file.path) {
                    Some(tab) => (tab.id, false),
                    None => (view.add_buffer(file, pane), true),
                };
                view.show_tab(pane, id, window, cx);
                if let Some(target) = target {
                    view.select_target(pane, id, target, cx);
                }
                let existing_language = view.language.is_some();
                let tab = view.buffer(id).unwrap();
                if view.root.is_none() && view.lsp_root.is_none() {
                    view.lsp_root = rust_root.or_else(|| {
                        tab.uri.as_ref()?;
                        tab.file.path.parent().map(Path::to_owned)
                    });
                }
                view.ensure_language(window, cx);
                let tab = view.buffer(id).unwrap();
                if existing_language
                    && let (Some(client), Some(uri)) = (&view.language, &tab.uri)
                    && added
                {
                    client.open(uri.clone(), tab.file.document.snapshot());
                }
                if added {
                    view.schedule_analysis(id, window, cx);
                }
                view.report("", cx);
            });
        })
        .detach();
    }

    fn select_target(&mut self, pane: PaneId, id: u64, target: FileTarget, cx: &mut Context<Self>) {
        let encoding = self.encoding.unwrap_or_default();
        let tab = self.buffer_mut(id).unwrap();
        let doc = &tab.file.document;
        let selection = match target {
            FileTarget::Definition(target) => Selection::caret(encoding.byte(doc, target.position)),
            FileTarget::Match { hit, query } => {
                let line = hit.line.min(doc.line_count() - 1);
                let start = doc.line_start(line);
                let text = doc.line(line);
                if text.get(hit.columns.clone()) == Some(query.as_str()) {
                    Selection {
                        anchor: start + hit.columns.start,
                        head: start + hit.columns.end,
                    }
                } else {
                    Selection::caret(start)
                }
            }
        };
        tab.select_in(pane, selection);
        if pane == self.active_pane {
            self.selection_changed(cx);
        } else {
            self.pane_mut(pane)
                .unwrap()
                .selected_view_mut()
                .unwrap()
                .viewport
                .reveal_caret();
            cx.notify();
        }
    }

    fn add_buffer(&mut self, file: OpenFile, pane: PaneId) -> u64 {
        let uri = if file.path.extension().is_some_and(|ext| ext == "rs") {
            lsp::file_uri(&file.path)
        } else {
            None
        };
        self.next_tab_id += 1;
        self.buffers.push(Buffer {
            id: self.next_tab_id,
            file,
            uri,
            selection_pane: pane,
            saving: false,
            syntax: Arc::new(Mutex::new(None)),
            analysis: None,
            highlights: Vec::new(),
            blocks: Vec::new(),
            highlight_version: None,
            diagnostics: Vec::new(),
        });
        self.next_tab_id
    }

    pub fn close_tab(
        &mut self,
        pane: PaneId,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.other_pane_with_buffer(pane, id).is_some() {
            self.remove_tab(pane, id, window, cx);
            return;
        }
        let Some(tab) = self.buffer(id) else { return };
        if tab.saving {
            self.report("Дождитесь сохранения файла", cx);
            return;
        }
        if tab.file.dirty() || tab.file.document.marked_range().is_some() {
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
                    let _ = view.update_in(cx, |view, window, cx| {
                        if view.buffer(id).is_some_and(|tab| !tab.saving)
                            || view.other_pane_with_buffer(pane, id).is_some()
                        {
                            view.remove_tab(pane, id, window, cx);
                        }
                    });
                }
            })
            .detach();
        } else {
            self.remove_tab(pane, id, window, cx);
        }
    }

    fn other_pane_with_buffer(&self, pane: PaneId, id: u64) -> Option<PaneId> {
        self.panes
            .iter()
            .find(|other| other.id != pane && other.tabs.iter().any(|view| view.buffer == id))
            .map(|other| other.id)
    }

    fn remove_tab(&mut self, pane: PaneId, id: u64, window: &Window, cx: &mut Context<Self>) {
        let Some(editor) = self.pane(pane) else {
            return;
        };
        if !editor.tabs.iter().any(|view| view.buffer == id) {
            return;
        }
        let active = pane == self.active_pane && editor.selected == Some(id);
        if active {
            self.release_input(window, cx);
        } else if self.active_pane().selected == Some(id) {
            self.finish_input_composition(window, cx);
        }
        let editor = self.pane_mut(pane).unwrap();
        editor.remove(id);
        if let Some(other) = self.other_pane_with_buffer(pane, id) {
            self.buffer_mut(id).unwrap().keep_selection(other);
        } else if let Some(index) = self.buffers.iter().position(|tab| tab.id == id) {
            let tab = self.buffers.remove(index);
            if let (Some(client), Some(uri)) = (&self.language, tab.uri) {
                client.close(uri);
            }
        }
        if active {
            self.sync_editor_context(window, cx);
        }
        cx.notify();
    }

    pub fn can_close_window(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.finish_input_composition(window, cx);
        if self.buffers.iter().any(|tab| tab.saving) {
            self.report("Дождитесь сохранения файлов", cx);
            return false;
        }
        if self.buffers.iter().all(|tab| !tab.file.dirty()) {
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
                    if exit && view.buffers.iter().all(|tab| !tab.saving) {
                        window.remove_window();
                    }
                });
            })
            .detach();
        }
        false
    }

    pub fn save_active(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.finish_input_composition(window, cx);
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
                let Some(tab) = view.buffers.iter_mut().find(|tab| tab.id == id) else {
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
                        view.refresh_git(window, cx);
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
        let Some(tab) = self.buffers.iter().find(|tab| tab.id == id) else {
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
                let Some(tab) = view.buffers.iter_mut().find(|tab| tab.id == id) else {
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

    pub fn open_picker(&mut self, mode: PickerMode, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .picker
            .as_ref()
            .is_some_and(|picker| picker.mode == mode)
        {
            self.close_picker(window, cx);
            return;
        }
        if matches!(mode, PickerMode::Files | PickerMode::Text) && self.root.is_none() {
            self.choose_path(true, window, cx);
            return;
        }
        if mode == PickerMode::Symbols && !self.tab().is_some_and(|tab| tab.uri.is_some()) {
            self.report("Откройте файл Rust для перехода к символу", cx);
            return;
        }
        self.finish_input_composition(window, cx);
        if mode != PickerMode::Commands {
            self.close_find(window, cx);
        }
        self.dragging = false;
        self.picker_layout = None;
        self.suggestions = None;
        self.picker = Some(Picker {
            query: Document::new(""),
            mode,
            results: Vec::new(),
            symbols: Vec::new(),
            selected: 0,
            truncated: false,
            search_token: Arc::new(()),
            task: None,
        });
        self.focus.focus(window, cx);
        if mode == PickerMode::Symbols {
            self.load_symbols(window, cx);
        } else {
            self.search_picker(window, cx);
        }
        cx.notify();
    }

    pub fn close_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.picker.take().is_none() {
            return false;
        }
        self.dragging = false;
        self.picker_layout = None;
        self.focus.focus(window, cx);
        cx.notify();
        true
    }

    fn load_symbols(&mut self, window: &Window, cx: &mut Context<Self>) {
        let tab = self
            .tab()
            .expect("symbol picker requires an active Rust tab");
        let snapshot = tab.file.document.snapshot();
        let syntax = Arc::clone(&tab.syntax);
        let picker = self.picker.as_mut().expect("symbol picker is open");
        let token = Arc::downgrade(&picker.search_token);
        let parse = cx.background_executor().spawn(async move {
            let mut syntax = syntax.lock().ok()?;
            if syntax.is_none() {
                *syntax = RustSyntax::new().ok();
            }
            Some(syntax.as_mut()?.symbols(snapshot.text()))
        });
        picker.task = Some(cx.spawn_in(window, async move |view, cx| {
            let symbols = parse.await.unwrap_or_default();
            let _ = view.update_in(cx, |view, _, cx| {
                if token.strong_count() > 0
                    && let Some(picker) = &mut view.picker
                {
                    picker.symbols = symbols;
                    picker.task = None;
                    picker.filter_symbols();
                    cx.notify();
                }
            });
        }));
    }

    pub fn search_picker(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(picker) = &mut self.picker else {
            return;
        };
        match picker.mode {
            PickerMode::Commands => return self.search_commands(),
            PickerMode::Symbols => return picker.filter_symbols(),
            PickerMode::Files | PickerMode::Text => {}
        }
        let (Some(index), Some(root)) = (&self.index, &self.root) else {
            return;
        };
        let query = picker.query.snapshot().text();
        let mode = picker.mode;
        picker.results.clear();
        picker.selected = 0;
        picker.truncated = false;
        picker.search_token = Arc::new(());
        picker.task = None;
        if mode == PickerMode::Text && query.is_empty() {
            return;
        }
        let token = Arc::downgrade(&picker.search_token);
        let scan_token = token.clone();
        let index = index.clone();
        let root = root.clone();
        let buffers = if mode == PickerMode::Text {
            self.buffers
                .iter()
                .filter_map(|tab| {
                    let path = tab.file.path.strip_prefix(&root).ok()?;
                    Some((path.to_owned(), tab.file.document.snapshot()))
                })
                .collect()
        } else {
            Default::default()
        };
        let executor = cx.background_executor().clone();
        picker.task = Some(cx.spawn_in(window, async move |view, cx| {
            if mode == PickerMode::Text {
                executor.timer(Duration::from_millis(120)).await;
            }
            let (results, truncated) = executor
                .spawn(async move {
                    if mode == PickerMode::Text {
                        let results = search::search_text(&index, &root, &buffers, &query, || {
                            scan_token.strong_count() == 0
                        });
                        (
                            results
                                .matches
                                .into_iter()
                                .map(PickerResult::Text)
                                .collect(),
                            results.truncated,
                        )
                    } else {
                        (
                            index
                                .search(&query, 100)
                                .into_iter()
                                .map(|path| PickerResult::File(path.to_owned()))
                                .collect(),
                            false,
                        )
                    }
                })
                .await;
            let _ = view.update_in(cx, |view, _, cx| {
                if token.strong_count() > 0
                    && let Some(picker) = &mut view.picker
                {
                    picker.results = results;
                    picker.truncated = truncated;
                    picker.task = None;
                    cx.notify();
                }
            });
        }));
    }

    pub fn open_picker_result(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(picker) = &mut self.picker else {
            return;
        };
        if index >= picker.results.len() {
            return;
        }
        let (path, target) = match picker.results.swap_remove(index) {
            PickerResult::Command(entry) => {
                self.run_palette_command(entry, window, cx);
                return;
            }
            PickerResult::Symbol(symbol) => {
                self.close_picker(window, cx);
                self.jump_to(symbol.byte, window, cx);
                return;
            }
            PickerResult::File(path) => (path, None),
            PickerResult::Text(hit) => (
                hit.path.clone(),
                Some(FileTarget::Match {
                    hit,
                    query: picker.query.snapshot().text(),
                }),
            ),
        };
        let Some(root) = &self.root else {
            return;
        };
        let path = root.join(path);
        self.picker = None;
        self.open_file(path, target, window, cx);
    }

    fn ensure_language(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.language.is_some() || !self.buffers.iter().any(|tab| tab.uri.is_some()) {
            return;
        }
        let Some(root) = self.root.clone().or_else(|| self.lsp_root.clone()) else {
            return;
        };
        self.lsp_generation += 1;
        let generation = self.lsp_generation;
        let (client, events) = lsp::Client::start(root);
        for tab in &self.buffers {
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
            .buffers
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
                if let Some(tab) = view.buffers.iter().find(|tab| tab.id == id)
                    && tab.file.document.version() == version
                    && let (Some(client), Some(uri)) = (&view.language, &tab.uri)
                {
                    client.change(uri.clone(), snapshot.clone());
                }
            });
            if send.is_err() {
                return;
            }
            let analysis = executor
                .spawn(async move {
                    let mut syntax = syntax.lock().ok()?;
                    if syntax.is_none() {
                        *syntax = RustSyntax::new().ok();
                    }
                    let syntax = syntax.as_mut()?;
                    let highlights = syntax.update(snapshot.text());
                    Some((highlights, syntax.blocks()))
                })
                .await;
            let _ = view.update_in(cx, |view, _, cx| {
                if let Some(tab) = view
                    .buffers
                    .iter_mut()
                    .find(|tab| tab.id == id && tab.file.document.version() == version)
                    && let Some((highlights, blocks)) = analysis
                {
                    tab.highlights = highlights;
                    tab.blocks = blocks;
                    tab.highlight_version = Some(version);
                    for pane in &mut view.panes {
                        if let Some(editor) =
                            pane.tabs.iter_mut().find(|editor| editor.buffer == id)
                        {
                            editor.folds.reconcile(&tab.file.document, &tab.blocks);
                        }
                    }
                    cx.notify();
                }
            });
        }));
    }

    pub fn language_request(
        &mut self,
        kind: lsp::Request,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if kind == lsp::Request::Formatting {
            if self.picker.is_some() {
                return;
            }
            self.finish_input_composition(window, cx);
        }
        let Some(tab) = self.tab() else { return };
        if kind == lsp::Request::Completion && tab.file.document.selections().entries().len() > 1 {
            self.report("Автодополнение доступно с одним курсором", cx);
            return;
        }
        let Some(uri) = &tab.uri else {
            if kind == lsp::Request::Formatting {
                self.report("Форматирование доступно для файлов Rust", cx);
            }
            return;
        };
        let (Some(client), Some(encoding)) = (&self.language, self.encoding) else {
            self.report(self.language_status.clone(), cx);
            return;
        };
        client.change(uri.clone(), tab.file.document.snapshot());
        client.request(
            uri.clone(),
            &tab.file.document,
            encoding,
            kind,
            self.active_pane,
        );
        self.report("Запрос к rust-analyzer…", cx);
    }

    fn query_is_current(&self, uri: &str, version: u64, caret: usize, pane: PaneId) -> bool {
        self.active_pane == pane
            && self.picker.is_none()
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
                if let Some(tab) = self.buffers.iter_mut().find(|tab| {
                    tab.uri.as_deref() == Some(&uri) && tab.file.document.version() == version
                }) {
                    tab.diagnostics = items;
                }
            }
            lsp::Event::Definition {
                uri,
                version,
                caret,
                context,
                target,
            } if self.query_is_current(&uri, version, caret, context) => {
                if let Some(target) = target {
                    self.open_file(
                        target.path.clone(),
                        Some(FileTarget::Definition(target)),
                        window,
                        cx,
                    );
                } else {
                    self.message = "Определение не найдено".to_owned();
                }
            }
            lsp::Event::Completion {
                uri,
                version,
                caret,
                context,
                items,
            } if self.query_is_current(&uri, version, caret, context)
                && self
                    .tab()
                    .is_some_and(|tab| tab.file.document.selections().entries().len() == 1) =>
            {
                self.message = if items.is_empty() {
                    "Нет вариантов".to_owned()
                } else {
                    String::new()
                };
                self.suggestions =
                    (!items.is_empty()).then_some(Suggestions { items, selected: 0 });
            }
            lsp::Event::Formatting {
                uri,
                version,
                edits,
            } if self.formatting_is_current(&uri, version) => {
                let encoding = self.encoding.unwrap_or_default();
                let tab = self.tab_mut().unwrap();
                match lsp::apply_formatting(&mut tab.file.document, encoding, edits) {
                    Ok(true) => {
                        self.document_changed(window, cx);
                        self.message = "Файл отформатирован".to_owned();
                    }
                    Ok(false) => self.message = "Форматирование не требуется".to_owned(),
                    Err(error) => self.message = error.to_string(),
                }
            }
            lsp::Event::RequestError {
                uri,
                version,
                caret,
                context,
                kind,
                message,
            } if if kind == lsp::Request::Formatting {
                self.formatting_is_current(&uri, version)
            } else {
                self.query_is_current(&uri, version, caret, context)
            } =>
            {
                self.message = message;
            }
            _ => {}
        }
        cx.notify();
    }

    fn formatting_is_current(&self, uri: &str, version: u64) -> bool {
        self.picker.is_none()
            && self.tab().is_some_and(|tab| {
                tab.uri.as_deref() == Some(uri)
                    && tab.file.document.version() == version
                    && tab.file.document.marked_range().is_none()
            })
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
        if document.selections().entries().len() != 1 {
            return;
        }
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
        self.document_changed(window, cx);
    }

    pub fn report(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        self.message = message.into();
        cx.notify();
    }
}
