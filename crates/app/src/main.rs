#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod debugger;
mod editor;
mod find;
mod fold;
mod git;
mod menu;
mod multicursor;
mod npm;
mod pane;
#[cfg(windows)]
mod process_job;
mod project;
mod quick_fix;
mod recovery;
mod refactor;
mod run_config;
mod runs;
mod settings;
mod terminal;
mod testing;
mod ui;
#[cfg(all(target_arch = "x86_64", any(windows, target_os = "linux")))]
mod update;

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex},
};

use editor_core::Document;
use editor_language::{BlockRange, Highlight, Language, Symbol, Syntax, lsp};
use editor_workspace::{FileIndex, OpenFile, search::TextMatch};
use gpui::{
    App, AppContext, Bounds, Context, FocusHandle, Image, ImageFormat, Task, WindowBounds,
    WindowOptions, px, size,
};

use editor::{EditorLayout, InputSurface, PaletteCommand};
use find::FindBar;
use pane::{Pane, PaneId, SplitDirection};
use project::{Folder, TreeRow};
use settings::{Keymap, ProjectSettings};

const APP_ICON: &[u8] = include_bytes!("../../../assets/artstorm-256.png");

struct Buffer {
    id: u64,
    file: OpenFile,
    uri: Option<String>,
    language: Option<Language>,
    language_root: Option<PathBuf>,
    server_key: Option<ServerKey>,
    selection_pane: PaneId,
    saving: bool,
    recovery: Option<Arc<recovery::Entry>>,
    syntax: Arc<Mutex<Option<Syntax>>>,
    analysis: Option<Task<()>>,
    highlights: Vec<Highlight>,
    blocks: Vec<BlockRange>,
    test_calls: Vec<editor_language::TestCall>,
    highlight_version: Option<u64>,
    npm_gutter: Option<(u64, Vec<(usize, String)>)>,
    diagnostics: Vec<lsp::Diagnostic>,
}

#[derive(Clone, Eq, Hash, PartialEq)]
struct ServerKey {
    server: lsp::Server,
    root: PathBuf,
}

struct LanguageSession {
    client: lsp::Client,
    generation: u64,
    capabilities: Option<lsp::Capabilities>,
    status: String,
}

struct Picker {
    query: Document,
    mode: PickerMode,
    results: Vec<PickerResult>,
    symbols: Vec<Symbol>,
    references: Vec<lsp::Reference>,
    npm_scripts: npm::Scripts,
    node_form: Option<Box<run_config::NodeForm>>,
    local_form: Option<run_config::LocalForm>,
    rename: Option<refactor::RenameRequest>,
    rename_error: Option<String>,
    selected: usize,
    truncated: bool,
    return_to_terminal: bool,
    search_token: Arc<()>,
    task: Option<Task<()>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PickerMode {
    Commands,
    Files,
    Symbols,
    Text,
    References(lsp::Encoding),
    NpmScripts,
    RunConfigurations,
    NodeConfiguration,
    LocalEnvironment,
    AttachDebugger,
    Rename,
}

enum PickerResult {
    Command(&'static PaletteCommand),
    File(PathBuf),
    Symbol(Symbol),
    Text(TextMatch),
    Reference(lsp::Reference, lsp::Encoding),
    NpmScript(npm::Script),
    RunConfiguration(run_config::Configuration),
    NewRunConfiguration(run_config::NpmConfiguration),
}

struct Suggestions {
    items: Vec<lsp::Completion>,
    selected: usize,
}

struct ArtStorm {
    focus: FocusHandle,
    icon: Arc<Image>,
    buffers: Vec<Buffer>,
    panes: Vec<Pane>,
    active_pane: PaneId,
    next_pane_id: PaneId,
    split_direction: SplitDirection,
    next_tab_id: u64,
    root: Option<PathBuf>,
    project_settings: ProjectSettings,
    project_settings_generation: u64,
    project_settings_error: Option<String>,
    keymap: Keymap,
    keymap_error: Option<String>,
    settings_reload: Option<Task<()>>,
    run_configurations: run_config::RunConfigurations,
    run_config_error: Option<String>,
    run_config_task: Option<Task<()>>,
    index: Option<Arc<FileIndex>>,
    root_generation: u64,
    tree: Folder,
    tree_rows: Vec<TreeRow>,
    expanded: HashSet<PathBuf>,
    project_visible: bool,
    project_scroll: gpui::UniformListScrollHandle,
    picker: Option<Picker>,
    context_menu: Option<menu::ContextMenu>,
    find: Option<FindBar>,
    git: Option<git::GitPanel>,
    terminal: Option<gpui::Entity<terminal::Terminal>>,
    runs: runs::Runs,
    run_workers: async_channel::Sender<()>,
    bottom_tool: Option<ui::BottomTool>,
    tests: testing::TestPanel,
    breakpoints: debugger::Breakpoints,
    suggestions: Option<Suggestions>,
    languages: HashMap<ServerKey, LanguageSession>,
    lsp_generation: u64,
    rename_generation: u64,
    quick_fix_generation: u64,
    active_fix: Option<quick_fix::ActiveFix>,
    recovery: recovery::Recovery,
    message: String,
    closing: bool,
    dark: bool,
    font_size: f32,
    picker_layout: Option<EditorLayout>,
    dragging: bool,
    trace_input: bool,
    edit_started: Option<(u64, std::time::Instant)>,
}

impl ArtStorm {
    fn new(
        keymap: Keymap,
        keymap_error: Option<String>,
        breakpoints: debugger::Breakpoints,
        cx: &mut Context<Self>,
    ) -> Self {
        // Dropping the window disconnects the command channels. Let workers
        // finish reaping their process groups within GPUI's shutdown timeout.
        let (run_workers, done) = async_channel::bounded(1);
        gpui::App::on_app_quit(cx, move |_| {
            let done = done.clone();
            async move {
                let _ = done.recv().await;
            }
        })
        .detach();
        Self {
            run_workers,
            focus: cx.focus_handle(),
            icon: Arc::new(Image::from_bytes(ImageFormat::Png, APP_ICON.to_vec())),
            buffers: Vec::new(),
            panes: vec![Pane::new(0)],
            active_pane: 0,
            next_pane_id: 0,
            split_direction: SplitDirection::Right,
            next_tab_id: 0,
            root: None,
            project_settings: ProjectSettings::default(),
            project_settings_generation: 0,
            project_settings_error: None,
            keymap,
            keymap_error,
            settings_reload: None,
            run_configurations: run_config::RunConfigurations::default(),
            run_config_error: None,
            run_config_task: None,
            index: None,
            root_generation: 0,
            tree: Folder::default(),
            tree_rows: Vec::new(),
            expanded: HashSet::new(),
            project_visible: true,
            project_scroll: gpui::UniformListScrollHandle::new(),
            picker: None,
            context_menu: None,
            find: None,
            git: None,
            terminal: None,
            runs: Default::default(),
            bottom_tool: None,
            tests: testing::TestPanel::default(),
            breakpoints,
            suggestions: None,
            languages: HashMap::new(),
            lsp_generation: 0,
            rename_generation: 0,
            quick_fix_generation: 0,
            active_fix: None,
            recovery: recovery::Recovery::default(),
            message: String::new(),
            closing: false,
            dark: true,
            font_size: 14.0,
            picker_layout: None,
            dragging: false,
            trace_input: std::env::var_os("ARTSTORM_TRACE_INPUT").is_some(),
            edit_started: None,
        }
    }

    fn tab(&self) -> Option<&Buffer> {
        self.buffer(self.active_pane().selected?)
    }

    fn tab_mut(&mut self) -> Option<&mut Buffer> {
        let id = self.active_pane().selected?;
        self.buffer_mut(id)
    }

    fn input(&self) -> Option<&Document> {
        match self.input_surface() {
            InputSurface::GitList => None,
            InputSurface::GitMessage => Some(&self.git.as_ref()?.field().document),
            InputSurface::Editor(_) => self.tab().map(|tab| &tab.file.document),
            InputSurface::Picker => self
                .picker
                .as_ref()
                .filter(|picker| picker.accepts_input())
                .map(Picker::input),
            InputSurface::Find(field) => self.find.as_ref().map(|find| &find.field(field).document),
        }
    }

    fn input_mut(&mut self) -> Option<&mut Document> {
        match self.input_surface() {
            InputSurface::GitList => None,
            InputSurface::GitMessage => Some(&mut self.git.as_mut()?.field_mut().document),
            InputSurface::Editor(_) => self.tab_mut().map(|tab| &mut tab.file.document),
            InputSurface::Picker => self
                .picker
                .as_mut()
                .filter(|picker| picker.accepts_input())
                .map(Picker::input_mut),
            InputSurface::Find(field) => self
                .find
                .as_mut()
                .map(|find| &mut find.field_mut(field).document),
        }
    }

    fn input_surface(&self) -> InputSurface {
        if self.picker.is_some() {
            InputSurface::Picker
        } else if self.bottom_tool == Some(ui::BottomTool::Git)
            && let Some(surface) = self.git.as_ref().and_then(|git| git.focus)
        {
            surface
        } else if let Some(field) = self.find.as_ref().and_then(|find| find.focused) {
            InputSurface::Find(field)
        } else {
            InputSurface::Editor(self.active_pane)
        }
    }
}

fn main() {
    let mut arguments = std::env::args_os().skip(1);
    let first = arguments.next();
    if first.as_deref() == Some(std::ffi::OsStr::new("--version")) {
        println!("ArtStorm {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if first.as_deref() == Some(std::ffi::OsStr::new("--measure-open")) {
        if let Some(path) = arguments.next() {
            let start = std::time::Instant::now();
            match OpenFile::load(&PathBuf::from(path)) {
                Ok(file) => println!(
                    "{} lines, {} UTF-8 bytes, {:.2} ms",
                    file.document.line_count(),
                    file.document.len(),
                    start.elapsed().as_secs_f64() * 1000.0
                ),
                Err(error) => {
                    eprintln!("{error:#}");
                    std::process::exit(1);
                }
            }
        } else {
            eprintln!("Usage: artstorm --measure-open FILE");
            std::process::exit(2);
        }
        return;
    }
    let initial = first.map(PathBuf::from);
    let (keymap, keymap_error) = match Keymap::load() {
        Ok(keymap) => (keymap, None),
        Err(error) => (Keymap::default(), Some(format!("{error:#}"))),
    };
    let breakpoints = debugger::Breakpoints::load();
    gpui_platform::application().run(move |cx: &mut App| {
        editor::bind_keys(&keymap, cx);
        let bounds = Bounds::centered(None, size(px(1200.), px(790.)), cx);
        let result = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                app_id: Some("artstorm".to_owned()),
                #[cfg(target_os = "linux")]
                icon: Some(Arc::new(
                    image::load_from_memory_with_format(APP_ICON, image::ImageFormat::Png)
                        .expect("decode the embedded ArtStorm icon")
                        .into_rgba8(),
                )),
                ..Default::default()
            },
            move |window, cx| {
                window.set_window_title("ArtStorm");
                let view = cx.new(|cx| ArtStorm::new(keymap, keymap_error, breakpoints, cx));
                let weak = view.downgrade();
                window.on_window_should_close(cx, move |window, cx| {
                    weak.update(cx, |view, cx| view.can_close_window(window, cx))
                        .unwrap_or(true)
                });
                view.update(cx, |view, cx| {
                    view.focus.focus(window, cx);
                    view.start_recovery(initial, window, cx);
                });
                view
            },
        );
        match result {
            Ok(_) => cx.activate(true),
            Err(error) => {
                eprintln!("ArtStorm: {error:#}");
                cx.quit();
            }
        }
    });
}
