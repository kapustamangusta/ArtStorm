use std::{
    collections::{BTreeMap, HashSet},
    ffi::OsString,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use editor_core::{Document, Selection};
use editor_language::{Language, Syntax, lsp};
use editor_workspace::{FileIndex, OpenFile, SaveOutcome, dunce_path, normalize, search};
use gpui::{Context, PathPromptOptions, PromptLevel, Task, Window};

use crate::{
    ArtStorm, Buffer, LanguageSession, Picker, PickerMode, PickerResult, ServerKey, Suggestions,
    pane::PaneId, settings::ProjectSettings,
};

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
    LineColumn {
        line: usize,
        column: usize,
    },
    Definition(lsp::Location, lsp::Encoding),
    Reference(lsp::Reference, lsp::Encoding),
    Match {
        hit: search::TextMatch,
        query: String,
    },
}

pub(crate) fn node_package(root: &Path, directory: &Path) -> PathBuf {
    directory
        .ancestors()
        .take_while(|path| path.starts_with(root))
        .find(|path| path.join("package.json").is_file())
        .unwrap_or(root)
        .to_owned()
}

impl Buffer {
    fn use_workspace_root(&mut self, root: Option<&Path>) {
        self.server_key = self
            .language
            .zip(self.uri.as_ref())
            .and_then(|(language, _)| {
                let root = root
                    .filter(|root| self.file.path.starts_with(root))
                    .or(self.language_root.as_deref())?;
                Some(ServerKey {
                    server: language.server(),
                    root: root.to_owned(),
                })
            });
    }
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
        let Some(editor) = self.pane_mut(pane) else {
            return;
        };
        editor.open_generation += 1;
        let generation = editor.open_generation;
        let task = cx.background_executor().spawn(async move {
            let path = dunce_path(&path)?;
            let settings = path.is_dir().then(|| ProjectSettings::load(&path));
            Ok::<_, std::io::Error>((path, settings))
        });
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |view, window, cx| {
                if view
                    .pane(pane)
                    .is_none_or(|pane| pane.open_generation != generation)
                {
                    return;
                }
                match result {
                    Ok((path, Some(settings))) => view.set_root(path, settings, window, cx),
                    Ok((path, None)) => view.open_file_in(pane, path, None, window, cx),
                    Err(error) => view.report(format!("Не удалось открыть путь: {error}"), cx),
                }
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

    fn set_root(
        &mut self,
        root: PathBuf,
        settings: anyhow::Result<ProjectSettings>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .git
            .as_ref()
            .is_some_and(|p| p.writing || p.posting_comment())
        {
            self.report("Дождитесь завершения операции Git", cx);
            return;
        }
        if self.root.as_ref() != Some(&root) {
            self.project_settings = ProjectSettings::default();
            self.reset_terminals(window, cx);
            self.tests = Default::default();

            for pane in &mut self.panes {
                pane.open_generation += 1;
            }
            self.root = Some(root);
            self.run_configurations = Default::default();
            self.run_config_error = None;
            self.run_config_task = None;
            self.update_run_configurations(None, window, cx);
            self.project_visible = true;
            self.project_scroll = gpui::UniformListScrollHandle::new();
            self.tree_rows.clear();
            self.expanded.clear();
            self.index = None;
            self.tree = Folder::default();
            self.picker = None;
            if self.git.is_some() {
                self.git = Some(crate::git::GitPanel::default());
            }
            self.languages.clear();
            self.active_fix = None;
            self.dismiss_context_menu(cx);
            for tab in &mut self.buffers {
                tab.diagnostics.clear();
                tab.use_workspace_root(self.root.as_deref());
            }
            let tabs: Vec<_> = self.buffers.iter().map(|tab| tab.id).collect();
            for id in tabs {
                self.open_language_document(id, window, cx);
            }
            self.refresh_git(window, cx);
        }
        self.project_settings_generation += 1;
        self.update_project_settings(settings);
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

    pub(crate) fn open_file_in(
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
            let language = Language::from_path(&file.path);
            let root = language.and_then(|language| language.project_root(&file.path));
            Ok::<_, anyhow::Error>((file, language, root))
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
                let (file, language, root) = match result {
                    Ok(result) => result,
                    Err(error) => {
                        view.report(format!("{error:#}"), cx);
                        return;
                    }
                };
                let (id, added) = match view.buffers.iter().find(|tab| tab.file.path == file.path) {
                    Some(tab) => (tab.id, false),
                    None => (view.add_buffer(file, language, root, pane), true),
                };
                view.show_tab(pane, id, window, cx);
                if let Some(target) = target {
                    view.select_target(pane, id, target, cx);
                }
                if added {
                    view.open_language_document(id, window, cx);
                    view.schedule_analysis(id, window, cx);
                }
                view.report("", cx);
            });
        })
        .detach();
    }

    fn select_target(&mut self, pane: PaneId, id: u64, target: FileTarget, cx: &mut Context<Self>) {
        let tab = self.buffer_mut(id).unwrap();
        let doc = &tab.file.document;
        let selection = match target {
            FileTarget::LineColumn { line, column } => {
                let line = line.saturating_sub(1).min(doc.line_count() - 1);
                let start = doc.utf16_at(doc.line_start(line));
                let limit = doc
                    .line(line)
                    .trim_end_matches(['\n', '\r'])
                    .encode_utf16()
                    .count();
                Selection::caret(doc.byte_at_utf16(start + column.saturating_sub(1).min(limit)))
            }
            FileTarget::Definition(target, encoding) => {
                Selection::caret(encoding.byte(doc, target.position))
            }
            FileTarget::Reference(target, encoding) => {
                let range = encoding.range(doc, target.range);
                Selection {
                    anchor: range.end,
                    head: range.start,
                }
            }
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

    pub(crate) fn add_buffer(
        &mut self,
        file: OpenFile,
        language: Option<Language>,
        language_root: Option<PathBuf>,
        pane: PaneId,
    ) -> u64 {
        let uri = language.and_then(|_| lsp::file_uri(&file.path));
        self.next_tab_id += 1;
        let mut buffer = Buffer {
            id: self.next_tab_id,
            file,
            uri,
            language,
            language_root,
            server_key: None,
            selection_pane: pane,
            saving: false,
            recovery: None,
            syntax: Arc::new(Mutex::new(None)),
            analysis: None,
            highlights: Vec::new(),
            blocks: Vec::new(),
            test_calls: Vec::new(),
            highlight_version: None,
            npm_gutter: None,
            diagnostics: Vec::new(),
        };
        buffer.use_workspace_root(self.root.as_deref());
        self.buffers.push(buffer);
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
        let other_pane = self.other_pane_with_buffer(pane, id);
        if other_pane.is_none() && !self.remove_checkpoint(id, cx) {
            return;
        }
        let editor = self.pane_mut(pane).unwrap();
        editor.remove(id);
        if let Some(other) = other_pane {
            self.buffer_mut(id).unwrap().keep_selection(other);
        } else if let Some(index) = self.buffers.iter().position(|tab| tab.id == id) {
            let tab = self.buffers.remove(index);
            if let Some(key) = tab.server_key {
                if let (Some(session), Some(uri)) = (self.languages.get(&key), tab.uri) {
                    session.client.close(uri);
                }
                if !self
                    .buffers
                    .iter()
                    .any(|tab| tab.server_key.as_ref() == Some(&key))
                {
                    self.languages.remove(&key);
                    self.fail_quick_fix(&key, None, "Языковой сервер остановлен", cx);
                }
            }
        }
        if active {
            self.sync_editor_context(window, cx);
        }
        cx.notify();
    }

    pub fn can_close_window(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.closing {
            return false;
        }
        self.finish_input_composition(window, cx);
        if self.buffers.iter().any(|tab| tab.saving) {
            self.report("Дождитесь сохранения файлов", cx);
            return false;
        }
        if self.buffers.iter().all(|tab| !tab.file.dirty()) {
            return self.remove_checkpoints(window, cx);
        }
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
            let _ = view.update_in(cx, |view, window, cx| {
                view.closing = false;
                if exit
                    && view.buffers.iter().all(|tab| !tab.saving)
                    && view.remove_checkpoints(window, cx)
                {
                    window.remove_window();
                }
            });
        })
        .detach();
        false
    }

    pub(crate) fn remove_checkpoints(&mut self, window: &Window, cx: &mut Context<Self>) -> bool {
        let ids: Vec<_> = self.buffers.iter().map(|tab| tab.id).collect();
        let mut removed = true;
        for &id in &ids {
            removed &= self.remove_checkpoint(id, cx);
        }
        if removed {
            self.breakpoints.flush(cx);
        } else {
            for id in ids {
                self.checkpoint(id, window, cx);
            }
        }
        removed
    }

    pub fn save_active(&mut self, window: &Window, cx: &mut Context<Self>) {
        if let Some(id) = self.active_pane().selected {
            self.save_tab(id, window, cx);
        }
    }

    pub(crate) fn save_tab(&mut self, id: u64, window: &Window, cx: &mut Context<Self>) {
        if let Some(task) = self.save_tab_task(id, window, cx) {
            task.detach();
        }
    }

    pub(crate) fn save_tab_task(
        &mut self,
        id: u64,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Task<bool>> {
        if self.active_pane().selected == Some(id) {
            self.finish_input_composition(window, cx);
        }
        if self.git.as_ref().is_some_and(|p| p.writing) {
            self.report("Дождитесь завершения операции Git перед сохранением", cx);
            return None;
        }
        let tab = self.buffer_mut(id)?;
        if tab.saving || !tab.file.dirty() {
            return None;
        }
        tab.saving = true;
        let job = tab.file.save_job();
        let executor = cx.background_executor().clone();
        self.report("Сохранение…", cx);
        Some(cx.spawn_in(window, async move |view, cx| {
            let mut result = executor.spawn(async move { job.run() }).await;
            while let Ok(SaveOutcome::Conflict(bytes)) = result {
                let Ok(answer) = view.update_in(cx, |view, window, cx| {
                    let tab = view.buffer(id)?;
                    Some(window.prompt(
                        PromptLevel::Warning,
                        if bytes.is_some() {
                            "Файл изменился на диске"
                        } else {
                            "Файл удалён с диска"
                        },
                        Some(&tab.file.path.to_string_lossy()),
                        &["Отмена", "Записать версию редактора"],
                        cx,
                    ))
                }) else {
                    return false;
                };
                let Some(answer) = answer else { return false };
                if answer.await != Ok(1) {
                    let _ = view.update_in(cx, |view, _, cx| {
                        if let Some(tab) = view.buffer_mut(id) {
                            tab.saving = false;
                            view.report("Сохранение отменено", cx);
                        }
                    });
                    return false;
                }
                let Ok(Some(retry)) = view.update_in(cx, |view, _, _| {
                    view.buffer_mut(id).map(|tab| tab.file.save_job())
                }) else {
                    return false;
                };
                let task = executor.spawn(async move { retry.run_with_expected(bytes) });
                let _ = view.update_in(cx, |view, _, cx| view.report("Сохранение…", cx));
                result = task.await;
            }
            view.update_in(cx, |view, window, cx| {
                let Some(tab) = view.buffers.iter_mut().find(|tab| tab.id == id) else {
                    return false;
                };
                tab.saving = false;
                match result {
                    Ok(SaveOutcome::Saved(saved)) => {
                        tab.file.mark_saved(saved);
                        let run_config_saved = view.root.as_deref().is_some_and(|root| {
                            tab.file.path == crate::run_config::RunConfigurations::path(root)
                        });
                        let clean = !tab.file.dirty();
                        if let Some(uri) = &tab.uri
                            && let Some(session) = tab
                                .server_key
                                .as_ref()
                                .and_then(|key| view.languages.get(key))
                        {
                            session.client.save(uri.clone());
                        }
                        let message = if clean {
                            "Файл сохранён"
                        } else {
                            "Снимок сохранён · есть новые правки"
                        };
                        view.report(message, cx);
                        view.checkpoint(id, window, cx);
                        // Local saves do not change GitHub's review or the selected diff.
                        if !view.git.as_ref().is_some_and(|g| g.pulls.active) {
                            view.refresh_git(window, cx);
                        }
                        if run_config_saved {
                            view.update_run_configurations(None, window, cx);
                        }
                        clean
                    }
                    Ok(SaveOutcome::Conflict(_)) => unreachable!(),
                    Err(error) => {
                        view.report(format!("Сохранение: {error:#}"), cx);
                        false
                    }
                }
            })
            .unwrap_or(false)
        }))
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
        if matches!(
            mode,
            PickerMode::Files
                | PickerMode::Text
                | PickerMode::NpmScripts
                | PickerMode::RunConfigurations
        ) && self.root.is_none()
        {
            self.choose_path(true, window, cx);
            return;
        }
        if mode == PickerMode::Symbols && !self.tab().is_some_and(|tab| tab.language.is_some()) {
            self.report(
                "Откройте файл поддерживаемого языка для перехода к символу",
                cx,
            );
            return;
        }
        self.show_picker(mode, window, cx);
    }

    pub(crate) fn show_picker(
        &mut self,
        mode: PickerMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let return_to_terminal = self.terminal_focused(window, cx);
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
            references: Vec::new(),
            npm_scripts: Default::default(),
            node_form: None,
            local_form: None,
            rename: None,
            rename_error: None,
            selected: 0,
            truncated: false,
            return_to_terminal,
            search_token: Arc::new(()),
            task: None,
        });
        self.focus.focus(window, cx);
        match mode {
            PickerMode::Symbols => self.load_symbols(window, cx),
            PickerMode::NpmScripts => self.load_npm_scripts(window, cx),
            PickerMode::RunConfigurations => {
                self.filter_run_configurations();
                self.load_npm_scripts(window, cx);
            }
            _ => self.search_picker(window, cx),
        }
        cx.notify();
    }

    pub fn close_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(picker) = self.picker.take() else {
            return false;
        };
        self.dragging = false;
        self.picker_layout = None;
        let focus = picker
            .return_to_terminal
            .then(|| self.active_terminal_focus(cx))
            .flatten()
            .unwrap_or_else(|| self.focus.clone());
        focus.focus(window, cx);
        cx.notify();
        true
    }

    fn load_symbols(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tab() else { return };
        let Some(language) = tab.language else { return };
        let snapshot = tab.file.document.snapshot();
        let syntax = Arc::clone(&tab.syntax);
        let picker = self.picker.as_mut().expect("symbol picker is open");
        let token = Arc::downgrade(&picker.search_token);
        let parse = cx.background_executor().spawn(async move {
            let mut syntax = syntax.lock().ok()?;
            if syntax.is_none() {
                *syntax = Syntax::new(language).ok();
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
            PickerMode::Commands => return self.search_commands(cx),
            PickerMode::Symbols => return picker.filter_symbols(),
            PickerMode::NpmScripts => return picker.filter_npm_scripts(),
            PickerMode::RunConfigurations => return self.filter_run_configurations(),
            PickerMode::AttachDebugger => return,
            PickerMode::LocalEnvironment => {
                if let Some(form) = &mut picker.local_form {
                    form.error = None;
                }
                return;
            }
            PickerMode::NodeConfiguration => {
                if let Some(form) = &mut picker.node_form {
                    form.error = None;
                }
                return;
            }
            PickerMode::Rename => {
                picker.rename_error = None;
                return;
            }
            PickerMode::References(encoding) => {
                let query = picker.query.snapshot().text().to_lowercase();
                picker.results = picker
                    .references
                    .iter()
                    .filter(|reference| {
                        reference
                            .path
                            .to_string_lossy()
                            .to_lowercase()
                            .contains(query.trim())
                    })
                    .cloned()
                    .map(|reference| PickerResult::Reference(reference, encoding))
                    .collect();
                picker.selected = 0;
                return;
            }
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
        if picker.mode == PickerMode::LocalEnvironment {
            self.save_local_environment(window, cx);
            return;
        }
        if picker.mode == PickerMode::AttachDebugger {
            self.submit_attach_debugger(window, cx);
            return;
        }
        if picker.mode == PickerMode::NodeConfiguration {
            self.save_node_configuration(window, cx);
            return;
        }
        if picker.mode == PickerMode::Rename {
            self.submit_rename(window, cx);
            return;
        }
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
            PickerResult::NpmScript(script) => {
                self.run_npm_script(script, window, cx);
                return;
            }
            PickerResult::RunConfiguration(config) => {
                self.close_picker(window, cx);
                self.update_run_configurations(
                    Some(crate::run_config::Choice::Saved(config.name().to_owned())),
                    window,
                    cx,
                );
                return;
            }
            PickerResult::NewRunConfiguration(config) => {
                self.close_picker(window, cx);
                self.update_run_configurations(
                    Some(crate::run_config::Choice::Discovered(config)),
                    window,
                    cx,
                );
                return;
            }
            PickerResult::Reference(reference, encoding) => {
                self.close_picker(window, cx);
                self.open_file(
                    reference.path.clone(),
                    Some(FileTarget::Reference(reference, encoding)),
                    window,
                    cx,
                );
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

    pub(crate) fn language_session(&self, tab: &Buffer) -> Option<&LanguageSession> {
        self.languages.get(tab.server_key.as_ref()?)
    }

    pub(crate) fn language_encoding(&self, tab: &Buffer) -> lsp::Encoding {
        self.language_session(tab)
            .and_then(|session| session.capabilities)
            .map_or_else(lsp::Encoding::default, |capabilities| capabilities.encoding)
    }

    pub(crate) fn can_format(&self, tab: &Buffer) -> bool {
        self.language_session(tab)
            .and_then(|session| session.capabilities)
            .map_or_else(
                || {
                    tab.server_key
                        .as_ref()
                        .is_some_and(|key| key.server != lsp::Server::Pyright)
                },
                |capabilities| capabilities.formatting,
            )
    }

    pub(crate) fn open_language_document(
        &mut self,
        id: u64,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.buffer(id) else { return };
        let (Some(key), Some(uri), Some(language)) = (&tab.server_key, &tab.uri, tab.language)
        else {
            return;
        };
        let snapshot = tab.file.document.snapshot();
        if let Some(session) = self.languages.get(key) {
            session.client.open(uri.clone(), language, snapshot);
            return;
        }
        let key = key.clone();
        let uri = uri.clone();
        self.lsp_generation += 1;
        let generation = self.lsp_generation;
        let (client, events) = lsp::Client::start(key.root.clone(), key.server);
        client.open(uri, language, snapshot);
        self.languages.insert(
            key.clone(),
            LanguageSession {
                client,
                generation,
                capabilities: None,
                status: format!("Запуск {}…", key.server.name()),
            },
        );
        cx.spawn_in(window, async move |view, cx| {
            while let Ok(event) = events.recv().await {
                let keep = view.update_in(cx, |view, window, cx| {
                    if !view
                        .languages
                        .get(&key)
                        .is_some_and(|session| session.generation == generation)
                    {
                        return false;
                    }
                    view.receive_language(&key, event, window, cx);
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
        let Some(tab) = self.buffers.iter_mut().find(|tab| tab.id == id) else {
            return;
        };
        if tab
            .file
            .path
            .file_name()
            .is_some_and(|name| name == "package.json")
        {
            tab.analyze_npm_gutter(window, cx);
            return;
        }
        let Some(language) = tab.language else { return };
        let syntax = tab.syntax.clone();
        let snapshot = tab.file.document.snapshot();
        let version = snapshot.version;
        let executor = cx.background_executor().clone();
        tab.analysis = Some(cx.spawn_in(window, async move |view, cx| {
            executor.timer(Duration::from_millis(65)).await;
            let send = view.update_in(cx, |view, _, _| {
                if let Some(tab) = view.buffers.iter().find(|tab| tab.id == id)
                    && tab.file.document.version() == version
                    && let (Some(session), Some(uri)) = (view.language_session(tab), &tab.uri)
                {
                    session.client.change(uri.clone(), snapshot.clone());
                }
            });
            if send.is_err() {
                return;
            }
            let analysis = executor
                .spawn(async move {
                    let mut syntax = syntax.lock().ok()?;
                    if syntax.is_none() {
                        *syntax = Syntax::new(language).ok();
                    }
                    let syntax = syntax.as_mut()?;
                    let highlights = syntax.update(snapshot.text());
                    Some((highlights, syntax.blocks(), syntax.test_calls()))
                })
                .await;
            let _ = view.update_in(cx, |view, _, cx| {
                if let Some(tab) = view
                    .buffers
                    .iter_mut()
                    .find(|tab| tab.id == id && tab.file.document.version() == version)
                    && let Some((highlights, blocks, calls)) = analysis
                {
                    tab.highlights = highlights;
                    tab.blocks = blocks;
                    tab.test_calls = calls;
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

    pub(crate) fn request_formatting(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tab() else { return };
        let settings = self.settings_for(tab);
        self.language_request(
            lsp::Request::Formatting(lsp::FormattingOptions {
                tab_width: settings.tab_width,
                insert_spaces: settings.format_with_spaces(),
            }),
            window,
            cx,
        );
    }

    pub fn language_request(
        &mut self,
        kind: lsp::Request,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(kind, lsp::Request::Formatting(_) | lsp::Request::References) {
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
        let (Some(uri), Some(session), Some(key)) =
            (&tab.uri, self.language_session(tab), &tab.server_key)
        else {
            self.report("Для этого файла нет языкового сервера", cx);
            return;
        };
        let Some(capabilities) = session.capabilities else {
            self.report(session.status.clone(), cx);
            return;
        };
        if matches!(kind, lsp::Request::Formatting(_)) && !capabilities.formatting {
            self.report(
                format!("{} не поддерживает форматирование", key.server.name()),
                cx,
            );
            return;
        }
        if kind == lsp::Request::References {
            if !capabilities.references {
                self.report(
                    format!("{} не поддерживает поиск использований", key.server.name()),
                    cx,
                );
                return;
            }
            self.sync_language_documents(key, session);
        } else {
            session
                .client
                .change(uri.clone(), tab.file.document.snapshot());
        }
        session.client.request(
            uri.clone(),
            &tab.file.document,
            capabilities.encoding,
            kind,
            self.active_pane,
        );
        self.report(format!("Запрос к {}…", key.server.name()), cx);
    }

    pub(crate) fn sync_language_documents(&self, key: &ServerKey, session: &LanguageSession) {
        for tab in self
            .buffers
            .iter()
            .filter(|tab| tab.server_key.as_ref() == Some(key))
        {
            if let Some(uri) = &tab.uri {
                session
                    .client
                    .change(uri.clone(), tab.file.document.snapshot());
            }
        }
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

    fn receive_language(
        &mut self,
        key: &ServerKey,
        event: lsp::Event,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let session = self.languages.get_mut(key).unwrap();
        let encoding = session
            .capabilities
            .map_or_else(lsp::Encoding::default, |capabilities| capabilities.encoding);
        match event {
            lsp::Event::Ready(capabilities) => {
                session.capabilities = Some(capabilities);
                session.status = key.server.name().to_owned();
            }
            lsp::Event::Failed(error) => {
                session.capabilities = None;
                session.status = error;
                for tab in self
                    .buffers
                    .iter_mut()
                    .filter(|tab| tab.server_key.as_ref() == Some(key))
                {
                    tab.diagnostics.clear();
                }
                self.fail_pending_rename(key, None, "Языковой сервер остановлен", cx);
                self.fail_quick_fix(key, None, "Языковой сервер остановлен", cx);
            }
            lsp::Event::Diagnostics {
                uri,
                version,
                items,
            } => {
                if let Some(tab) = self.buffers.iter_mut().find(|tab| {
                    tab.server_key.as_ref() == Some(key)
                        && tab.uri.as_deref() == Some(&uri)
                        && tab.file.document.version() == version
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
                        Some(FileTarget::Definition(target, encoding)),
                        window,
                        cx,
                    );
                } else {
                    self.message = "Определение не найдено".to_owned();
                }
            }
            lsp::Event::References {
                uri,
                version,
                caret,
                context,
                items,
            } if self.query_is_current(&uri, version, caret, context) => {
                if items.is_empty() {
                    self.report("Использования не найдены", cx);
                } else {
                    self.show_picker(PickerMode::References(encoding), window, cx);
                    self.picker.as_mut().unwrap().references = items;
                    self.search_picker(window, cx);
                    self.report("", cx);
                }
            }
            lsp::Event::Rename { context, edits } => {
                self.receive_rename(key, context, edits, encoding, window, cx);
            }
            lsp::Event::CodeActions { context, items } => {
                self.receive_quick_fixes(key, context, items, cx);
            }
            lsp::Event::ActionResolved { context, action } => {
                self.apply_quick_fix(context, action, window, cx);
            }
            lsp::Event::ActionExecuted { context } => self.finish_quick_fix(context, None, cx),
            lsp::Event::ApplyActionEdit { context, request } => {
                self.apply_quick_fix_command_edit(key, context, request, window, cx);
            }
            lsp::Event::RequestError {
                context,
                kind:
                    lsp::Request::CodeActions(..)
                    | lsp::Request::ResolveAction(_)
                    | lsp::Request::ExecuteAction(_),
                message,
                ..
            } => self.fail_quick_fix(key, Some(context), &message, cx),
            lsp::Event::RequestError {
                context,
                kind: lsp::Request::Rename(_),
                message,
                ..
            } => {
                self.fail_pending_rename(key, Some(context), &message, cx);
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
            } if if matches!(kind, lsp::Request::Formatting(_)) {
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
        let Some(suggestions) = self.suggestions.take() else {
            return;
        };
        let Some(tab) = self.tab() else { return };
        let encoding = self.language_encoding(tab);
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
