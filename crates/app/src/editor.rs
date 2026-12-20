use std::ops::Range;

use editor_core::{Cursor, Document, Selection};
use editor_language::{BlockRange, Highlight, Language, lsp};
use editor_workspace::{
    git::{
        IndexAction,
        branches::Kind as BranchOp,
        conflicts::{Choice, Resolution},
    },
    normalize,
};
use gpui::{
    App, Bounds, ClipboardItem, ContentMask, Context, CursorStyle, Div, ElementInputHandler,
    EntityInputHandler, Font, HitboxBehavior, Hsla, KeyBinding, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, ScrollWheelEvent, ShapedLine, TextAlign, TextRun,
    UTF16Selection, Window, canvas, div, fill, font, point, prelude::*, px, size,
};
use unicode_segmentation::UnicodeSegmentation;

use crate::{
    ArtStorm, PickerMode, PickerResult,
    find::FindField,
    fold::VisibleRows,
    multicursor,
    pane::{PaneId, SplitDirection},
    settings::{Keymap, ProjectSettings},
    ui::Palette,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum InputSurface {
    Editor(PaneId),
    Picker,
    Find(FindField),
    GitList,
    GitMessage,
}

impl InputSurface {
    pub(crate) fn key_context(self) -> &'static str {
        match self {
            Self::GitList | Self::GitMessage => "ArtStorm WorkspaceInput GitInput",
            Self::Find(_) => "ArtStorm WorkspaceInput FindInput",
            Self::Editor(_) => "ArtStorm WorkspaceInput EditorInput",
            Self::Picker => "ArtStorm WorkspaceInput PickerInput",
        }
    }

    fn adds_cursor(self, event: &MouseDownEvent) -> bool {
        matches!(self, Self::Editor(_)) && event.modifiers.control
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Viewport {
    y: f32,
    x: f32,
    reveal: bool,
}

impl Viewport {
    pub fn revealing() -> Self {
        Self {
            reveal: true,
            ..Self::default()
        }
    }

    pub fn reveal_caret(&mut self) {
        self.reveal = true;
    }
}

pub(crate) struct EditorLayout {
    bounds: Bounds<Pixels>,
    text_left: Pixels,
    fold_left: Pixels,
    run_left: Pixels,
    x: f32,
    y: f32,
    row_height: Pixels,
    rows: Vec<Row>,
    primary_line: usize,
    version: u64,
    tab_id: Option<u64>,
    breakpoint_gutter: bool,
    paused_line: Option<usize>,
}

struct Row {
    line: usize,
    display_row: usize,
    start: usize,
    source_len: usize,
    tabs: Vec<(usize, usize)>,
    shaped: ShapedLine,
    number: Option<ShapedLine>,
    fold: Option<FoldControl>,
    run_button: Option<RunControl>,
    breakpoint: Option<bool>,
    coverage: Option<crate::testing::CoverageLine>,
    selections: Vec<(Pixels, Pixels)>,
    carets: Vec<Pixels>,
    matches: Vec<(Pixels, Pixels, bool)>,
    marks: Vec<(Pixels, Pixels, Hsla)>,
}

struct FoldControl {
    block: BlockRange,
    arrow: ShapedLine,
    ellipsis: Option<ShapedLine>,
}

#[derive(Clone)]
enum RunAction {
    Npm(Vec<String>),
    Tests(Range<usize>),
}

struct RunControl {
    action: RunAction,
    icon: ShapedLine,
}

impl Row {
    fn x_at(&self, byte: usize) -> Pixels {
        let offset = byte.saturating_sub(self.start).min(self.source_len);
        self.shaped.x_for_index(display_offset(&self.tabs, offset))
    }

    fn byte_at(&self, x: Pixels) -> usize {
        let display = self.shaped.closest_index_for_x(x);
        let mut extra = 0;
        for &(source, width) in &self.tabs {
            let start = source + extra;
            if display < start {
                break;
            }
            if display < start + width {
                return self.start + source + usize::from((display - start) * 2 >= width);
            }
            extra += width - 1;
        }
        self.start + display.saturating_sub(extra).min(self.source_len)
    }
}

impl EditorLayout {
    fn origin(&self, row: &Row) -> Point<Pixels> {
        point(
            self.text_left - px(self.x),
            self.bounds.top() + self.row_height * row.display_row as f32 - px(self.y),
        )
    }

    fn bounds_for(&self, document: &Document, range: Range<usize>) -> Option<Bounds<Pixels>> {
        let row = self
            .rows
            .iter()
            .find(|row| row.line == document.line_at(range.start))?;
        let origin = self.origin(row);
        let first = row.x_at(range.start);
        let last = row.x_at(range.end);
        Some(Bounds::new(
            point(origin.x + first.min(last), origin.y),
            size((last - first).abs().max(px(1.0)), self.row_height),
        ))
    }

    fn row_at(&self, point: Point<Pixels>) -> Option<&Row> {
        let local = f32::from(point.y - self.bounds.top()) + self.y;
        let first = self.rows.first()?.display_row;
        let index = (local / f32::from(self.row_height)).floor().max(0.0) as usize;
        self.rows
            .get(index.saturating_sub(first).min(self.rows.len() - 1))
    }

    fn breakpoint_at(&self, point: Point<Pixels>) -> Option<usize> {
        if !self.breakpoint_gutter
            || !(self.bounds.left()..self.bounds.left() + px(17.)).contains(&point.x)
        {
            return None;
        }
        let row = self.row_at(point)?;
        let top = self.origin(row).y;
        (top..top + self.row_height)
            .contains(&point.y)
            .then_some(row.line + 1)
    }

    fn index_at(&self, point: Point<Pixels>) -> Option<usize> {
        let row = self.row_at(point)?;
        Some(row.byte_at(point.x - self.origin(row).x))
    }

    fn fold_at(&self, point: Point<Pixels>) -> Option<BlockRange> {
        let row = self.row_at(point)?;
        let fold = row.fold.as_ref()?;
        let origin = self.origin(row);
        let end = origin.x + row.shaped.width;
        let over_gutter = (self.fold_left..self.text_left - px(3.)).contains(&point.x);
        let over_ellipsis = fold.ellipsis.as_ref().is_some_and(|ellipsis| {
            point.x >= self.text_left && (end..end + ellipsis.width).contains(&point.x)
        });
        ((over_gutter || over_ellipsis)
            && (origin.y..origin.y + self.row_height).contains(&point.y))
        .then_some(fold.block)
    }

    fn run_button_bounds(&self, row: &Row) -> Bounds<Pixels> {
        Bounds::new(
            point(self.run_left, self.origin(row).y),
            size(self.text_left - self.fold_left - px(3.), self.row_height),
        )
    }

    fn run_at(&self, point: Point<Pixels>) -> Option<(u64, u64, RunAction)> {
        let row = self.row_at(point)?;
        let button = row.run_button.as_ref()?;
        self.run_button_bounds(row)
            .contains(&point)
            .then(|| (self.tab_id.unwrap(), self.version, button.action.clone()))
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Motion {
    Left,
    Right,
    Home,
    End,
    Start,
    Finish,
    Lines(isize),
    Page(isize),
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Command {
    Move(Motion, bool),
    AddCursor(isize),
    SelectOccurrences(bool),
    Backspace,
    Delete,
    SelectAll,
    Cut,
    Copy,
    Paste,
    Undo,
    Redo,
    Enter,
    Tab,
    Escape,
    Save,
    OpenFile,
    OpenFolder,
    CloseTab,
    NextTab,
    PreviousTab,
    Split(SplitDirection),
    NextPane,
    MergePanes,
    ToggleFold,
    CommandPalette,
    Picker,
    FindSymbol,
    FindText,
    FindInFile,
    ReplaceInFile,
    PreviousMatch,
    Format,
    Project,
    Git,
    OpenCommit,
    GitHistory,
    GitBranches,
    GitChanges,
    PullRequests,
    ManageBranches,
    Branch(BranchOp),
    ResolveBlock(Choice),
    MoveHunk(isize),
    ApplyHunk,
    Stage,
    Unstage,
    Commit,
    Terminal,
    Runs,
    CycleRun(isize),
    StopSelectedRun,
    RestartSelectedRun,
    SelectRunConfiguration,
    NewNodeConfiguration,
    EditNodeConfiguration,
    LocalEnvironment,
    PreviousField,
    RunConfiguration,
    RunNpmScript,
    StopNpmScript,
    RestartNpmScript,
    Index,
    ProjectSettings,
    KeymapSettings,
    ReloadSettings,
    Definition,
    FindReferences,
    RenameSymbol,
    Complete,
    Diagnostics,
    Tests,
    RunTests,
    RunTestsWithCoverage,
    ToggleCoverage,
    RunVitest,
    RunJest,
    RerunFailedTests,
    Debugger,
    StartDebugger,
    AttachDebugger,
    ToggleBreakpoint,
    ContinueDebugger,
    Theme,
    Zoom(f32),
    ResetZoom,
}

#[derive(Clone, Copy)]
enum CommandScope {
    Global,
    BranchTools,
    Conflict,
    Hunks,
    Stage,
    Unstage,
    Commit,
    File,
    Syntax,
    LanguageServer,
    Formatting,
    References,
    Rename,
    Folding,
    Project,
    Split,
    FailedTests,
    Coverage,
    RunningNpm,
    PreviousNpm,
    HasRuns,
    RunningSelection,
    RestartableSelection,
}

#[derive(Default)]
struct CommandContext {
    branch_tools: bool,
    conflict: bool,
    hunks: bool,
    stage: bool,
    unstage: bool,
    commit: bool,
    file: bool,
    language: Option<Language>,
    server: bool,
    formatting: bool,
    references: bool,
    rename: bool,
    project: bool,
    split: bool,
    failed_tests: bool,
    coverage: bool,
    running_npm: bool,
    previous_npm: bool,
    has_runs: bool,
    running_selection: bool,
    restartable_selection: bool,
}

pub(crate) struct PaletteCommand {
    pub name: &'static str,
    id: &'static str,
    command: Command,
    scope: CommandScope,
}

impl PaletteCommand {
    fn is_available(&self, context: &CommandContext) -> bool {
        match self.scope {
            CommandScope::Global => true,
            CommandScope::BranchTools => context.branch_tools,
            CommandScope::Conflict => context.conflict,
            CommandScope::Hunks => context.hunks,
            CommandScope::Stage => context.stage,
            CommandScope::Unstage => context.unstage,
            CommandScope::Commit => context.commit,
            CommandScope::File => context.file,
            CommandScope::Syntax => context.language.is_some(),
            CommandScope::LanguageServer => context.server,
            CommandScope::Formatting => context.formatting,
            CommandScope::References => context.references,
            CommandScope::Rename => context.rename,
            CommandScope::Folding => context.language.is_some_and(Language::folds_braces),
            CommandScope::Project => context.project,
            CommandScope::Split => context.split,
            CommandScope::FailedTests => context.failed_tests,
            CommandScope::Coverage => context.coverage,
            CommandScope::RunningNpm => context.running_npm,
            CommandScope::PreviousNpm => context.previous_npm,
            CommandScope::HasRuns => context.has_runs,
            CommandScope::RunningSelection => context.running_selection,
            CommandScope::RestartableSelection => context.restartable_selection,
        }
    }

    pub fn shortcut(&self, keymap: &Keymap) -> String {
        keymap.shortcut(self.id)
    }
}

fn palette_commands(
    context: &CommandContext,
    query: &str,
) -> impl Iterator<Item = &'static PaletteCommand> {
    let query = query.to_lowercase();
    PALETTE_COMMANDS.iter().filter(move |entry| {
        entry.command != Command::CommandPalette && entry.is_available(context) && {
            let name = entry.name.to_lowercase();
            query.split_whitespace().all(|word| name.contains(word))
        }
    })
}

pub(crate) struct BindingDefaults {
    pub id: &'static str,
    pub keys: &'static [&'static str],
    pub configurable: bool,
}

macro_rules! commands {
    ($( $action:ident => [$($key:literal),*] $(in $context:literal)?
        => $command:expr $(; $name:literal, $scope:ident)? ),+ $(,)?) => {
        gpui::actions!(artstorm, [$($action),+]);

        const PALETTE_COMMANDS: &[PaletteCommand] = &[
            $($(PaletteCommand {
                name: $name,
                id: stringify!($action),
                command: $command,
                scope: CommandScope::$scope,
            },)?)+
        ];

        pub(crate) const DEFAULT_BINDINGS: &[BindingDefaults] = &[
            $(BindingDefaults {
                id: stringify!($action),
                keys: &[$($key),*],
                configurable: commands!(@configurable $($name)?),
            },)+
        ];

        fn key_bindings(keymap: &Keymap) -> Vec<KeyBinding> {
            let mut bindings = Vec::new();
            $({
                let context = commands!(@context $($context)?);
                bindings.extend(
                    keymap.keys(stringify!($action), &[$($key),*])
                        .map(|key| KeyBinding::new(key, $action, Some(context))),
                );
            })+
            bindings
        }

        pub(crate) fn listen(root: Div, cx: &mut Context<ArtStorm>) -> Div {
            root
                $(.on_action(cx.listener(|view, _: &$action, window, cx| {
                    view.command($command, window, cx);
                })))+
        }
    };
    (@context $context:literal) => { $context };
    (@context) => { "ArtStorm && WorkspaceInput" };
    (@configurable $name:literal) => { true };
    (@configurable) => { false };
}

commands! {
    CommandPalette => ["ctrl-shift-p"] in "ArtStorm" => Command::CommandPalette; "Палитра команд", Global,
    OpenFile => ["ctrl-o"] => Command::OpenFile; "Открыть файл", Global,
    OpenFolder => ["ctrl-shift-o"] => Command::OpenFolder; "Открыть папку", Global,
    Picker => ["ctrl-p"] => Command::Picker; "Найти файл по имени", Project,
    FindSymbol => ["ctrl-r"] => Command::FindSymbol; "Перейти к символу в текущем файле", Syntax,
    FindText => ["ctrl-shift-f"] => Command::FindText; "Поиск по тексту в проекте", Project,
    FindInFile => ["ctrl-f"] => Command::FindInFile; "Поиск в текущем файле", File,
    ReplaceInFile => ["ctrl-h"] => Command::ReplaceInFile; "Поиск и замена в текущем файле", File,
    Format => ["ctrl-shift-i"] => Command::Format; "Форматировать файл", Formatting,
    Project => ["alt-1"] in "ArtStorm" => Command::Project; "Переключить панель проекта", Global,
    OpenCommit => ["ctrl-k"] in "ArtStorm && WorkspaceInput && !PickerInput" => Command::OpenCommit; "Git · Подготовить коммит", Project,
    ManageBranches => ["ctrl-alt-v"] in "ArtStorm && WorkspaceInput && !PickerInput" => Command::ManageBranches; "Git · Управление ветками", Project,
    PullRequests => ["ctrl-alt-p"] in "ArtStorm && WorkspaceInput && !PickerInput" => Command::PullRequests; "Git · Pull Requests GitHub", Project,
    GitPush => ["ctrl-shift-k"] in "ArtStorm && WorkspaceInput && !PickerInput" => Command::Branch(BranchOp::Push); "Git · Push текущей ветки", Project,
    GitPull => ["ctrl-t"] in "ArtStorm && WorkspaceInput && !PickerInput" => Command::Branch(BranchOp::Pull); "Git · Pull текущей ветки", Project,
    GitFetch => [] => Command::Branch(BranchOp::Fetch); "Git · Fetch", Project,
    GitCreate => [] => Command::Branch(BranchOp::Create); "Git · Создать ветку и перейти", BranchTools,
    GitSwitch => [] => Command::Branch(BranchOp::Switch); "Git · Переключиться на ветку", BranchTools,
    GitRename => [] => Command::Branch(BranchOp::Rename); "Git · Переименовать ветку", BranchTools,
    GitDelete => [] => Command::Branch(BranchOp::Delete); "Git · Удалить ветку", BranchTools,
    GitMerge => [] => Command::Branch(BranchOp::Merge); "Git · Слить ветку с текущей", BranchTools,
    GitAbort => [] => Command::Branch(BranchOp::Abort); "Git · Отменить слияние", BranchTools,
    TakeOurs => ["alt-o"] in "ArtStorm && GitInput" => Command::ResolveBlock(Choice::Ours); "Git · Выбрать наш блок", Conflict,
    TakeTheirs => ["alt-i"] in "ArtStorm && GitInput" => Command::ResolveBlock(Choice::Theirs); "Git · Выбрать входящий блок", Conflict,
    TakeBoth => ["alt-b"] in "ArtStorm && GitInput" => Command::ResolveBlock(Choice::Both); "Git · Выбрать оба блока", Conflict,
    GitChanges => ["ctrl-alt-g"] in "ArtStorm && WorkspaceInput && !PickerInput" => Command::GitChanges; "Git · Изменения", Project,
    GitHistory => ["ctrl-alt-h"] in "ArtStorm && WorkspaceInput && !PickerInput" => Command::GitHistory; "Git · История коммитов", Project,
    GitBranches => ["ctrl-alt-b"] in "ArtStorm && WorkspaceInput && !PickerInput" => Command::GitBranches; "Git · Сравнить ветки", Project,
    PreviousHunk => ["alt-up"] in "ArtStorm && GitInput" => Command::MoveHunk(-1); "Git · Предыдущий фрагмент", Hunks,
    NextHunk => ["alt-down"] in "ArtStorm && GitInput" => Command::MoveHunk(1); "Git · Следующий фрагмент", Hunks,
    ApplyHunk => ["ctrl-alt-enter"] in "ArtStorm && GitInput" => Command::ApplyHunk; "Git · Stage или Unstage выбранного фрагмента", Hunks,
    Stage => ["ctrl-alt-a"] in "ArtStorm && GitInput" => Command::Stage; "Git · Stage файла", Stage,
    Unstage => ["ctrl-alt-u"] in "ArtStorm && GitInput" => Command::Unstage; "Git · Unstage файла", Unstage,
    Commit => ["ctrl-enter"] in "ArtStorm && GitInput" => Command::Commit; "Git · Commit индекса", Commit,
    Git => ["ctrl-shift-g"] in "ArtStorm" => Command::Git; "Переключить панель Git", Project,
    Terminal => ["ctrl-shift-j"] in "ArtStorm" => Command::Terminal; "Переключить встроенный терминал", Project,
    Runs => ["ctrl-shift-u"] in "ArtStorm" => Command::Runs; "Переключить панель запусков", Global,
    PreviousRun => ["alt-pageup"] in "ArtStorm && !PickerInput" => Command::CycleRun(-1); "Предыдущий запуск в списке", HasRuns,
    NextRun => ["alt-pagedown"] in "ArtStorm && !PickerInput" => Command::CycleRun(1); "Следующий запуск в списке", HasRuns,
    StopSelectedRun => [] in "ArtStorm" => Command::StopSelectedRun; "Остановить выбранный запуск или отключить отладчик", RunningSelection,
    RestartSelectedRun => [] in "ArtStorm" => Command::RestartSelectedRun; "Перезапустить выбранный запуск или подключиться снова", RestartableSelection,
    SelectRunConfiguration => [] in "ArtStorm" => Command::SelectRunConfiguration; "Выбрать конфигурацию запуска", Project,
    NewNodeConfiguration => [] in "ArtStorm" => Command::NewNodeConfiguration; "Создать конфигурацию отладки Node.js", Project,
    EditNodeConfiguration => ["f4"] in "ArtStorm && PickerInput" => Command::EditNodeConfiguration,
    LocalEnvironment => [] in "ArtStorm" => Command::LocalEnvironment; "Локальные переменные окружения конфигурации", Project,
    PreviousField => ["shift-tab"] in "ArtStorm && (PickerInput || GitInput)" => Command::PreviousField,
    RunConfiguration => [] in "ArtStorm" => Command::RunConfiguration; "Запустить выбранную конфигурацию", Project,
    RunNpmScript => [] in "ArtStorm" => Command::RunNpmScript; "Запустить npm-скрипт", Project,
    StopNpmScript => [] in "ArtStorm" => Command::StopNpmScript; "Остановить npm-скрипт", RunningNpm,
    RestartNpmScript => [] in "ArtStorm" => Command::RestartNpmScript; "Запустить npm-скрипт снова", PreviousNpm,
    Refresh => ["f5"] => Command::Index; "Обновить дерево файлов и Git", Project,
    OpenProjectSettings => [] => Command::ProjectSettings; "Настройки проекта", Project,
    OpenKeymap => [] => Command::KeymapSettings; "Сочетания клавиш", Global,
    ReloadSettings => [] => Command::ReloadSettings; "Перечитать настройки", Global,
    Save => ["ctrl-s"] => Command::Save; "Сохранить файл", File,
    CloseTab => ["ctrl-w"] => Command::CloseTab; "Закрыть вкладку", File,
    NextTab => ["ctrl-tab"] => Command::NextTab; "Следующая вкладка", File,
    PreviousTab => ["ctrl-shift-tab"] => Command::PreviousTab; "Предыдущая вкладка", File,
    SplitRight => ["ctrl-f2"] => Command::Split(SplitDirection::Right); "Разделить редактор вправо", Global,
    SplitDown => ["ctrl-shift-f2"] => Command::Split(SplitDirection::Down); "Разделить редактор вниз", Global,
    NextPane => ["ctrl-f3"] => Command::NextPane; "Переключить область редактора", Split,
    MergePanes => ["ctrl-shift-f3"] => Command::MergePanes; "Объединить области редактора", Split,
    ToggleFold => ["ctrl-f4"] in "ArtStorm && EditorInput" => Command::ToggleFold; "Свернуть или развернуть блок", Folding,
    Diagnostics => ["ctrl-shift-m"] in "ArtStorm" => Command::Diagnostics; "Диагностика текущего файла", File,
    Tests => [] in "ArtStorm" => Command::Tests; "Переключить панель тестов", Project,
    RunTests => [] in "ArtStorm" => Command::RunTests; "Запустить тесты пакета", Project,
    RunTestsWithCoverage => [] in "ArtStorm" => Command::RunTestsWithCoverage; "Запустить тесты пакета с покрытием", Project,
    ToggleCoverage => [] in "ArtStorm" => Command::ToggleCoverage; "Переключить подсветку покрытия строк", Coverage,
    RunVitest => [] in "ArtStorm" => Command::RunVitest; "Запустить Vitest", Project,
    RunJest => [] in "ArtStorm" => Command::RunJest; "Запустить Jest", Project,
    RerunFailedTests => [] in "ArtStorm" => Command::RerunFailedTests; "Повторить все упавшие тесты", FailedTests,
    Debugger => [] in "ArtStorm" => Command::Debugger; "Переключить панель отладки Node.js", Global,
    StartDebugger => ["shift-f9"] in "ArtStorm" => Command::StartDebugger; "Отладить текущий файл в Node.js", File,
    AttachDebugger => [] in "ArtStorm" => Command::AttachDebugger; "Подключиться к процессу Node.js (Attach to Process)", Global,
    ToggleBreakpoint => ["ctrl-f8"] in "ArtStorm && EditorInput" => Command::ToggleBreakpoint; "Переключить точку останова", File,
    ContinueDebugger => ["f9"] in "ArtStorm" => Command::ContinueDebugger; "Продолжить отладку Node.js", Global,
    Definition => ["f12"] => Command::Definition; "Перейти к определению", LanguageServer,
    FindReferences => ["shift-f12"] in "ArtStorm && EditorInput" => Command::FindReferences; "Найти использования символа", References,
    RenameSymbol => ["f2"] in "ArtStorm && EditorInput" => Command::RenameSymbol; "Переименовать символ", Rename,
    Completion => ["ctrl-space"] => Command::Complete; "Показать дополнения кода", LanguageServer,
    Theme => ["ctrl-shift-t"] => Command::Theme; "Переключить светлую и тёмную тему", Global,
    ZoomIn => ["ctrl-=", "ctrl-+"] => Command::Zoom(1.0); "Увеличить размер шрифта", Global,
    ZoomOut => ["ctrl--"] => Command::Zoom(-1.0); "Уменьшить размер шрифта", Global,
    ResetZoom => ["ctrl-0"] => Command::ResetZoom; "Сбросить размер шрифта", Global,
    SelectAll => ["ctrl-a"] => Command::SelectAll; "Выделить всё", File,
    Cut => ["ctrl-x"] => Command::Cut; "Вырезать", File,
    Copy => ["ctrl-c"] => Command::Copy; "Копировать", File,
    Paste => ["ctrl-v"] => Command::Paste; "Вставить", File,
    Undo => ["ctrl-z"] => Command::Undo; "Отменить правку", File,
    Redo => ["ctrl-y", "ctrl-shift-z"] => Command::Redo; "Повторить правку", File,
    AddCursorAbove => ["ctrl-shift-up"] in "ArtStorm && EditorInput" => Command::AddCursor(-1); "Добавить курсор выше", File,
    AddCursorBelow => ["ctrl-shift-down"] in "ArtStorm && EditorInput" => Command::AddCursor(1); "Добавить курсор ниже", File,
    SelectNextOccurrence => ["ctrl-d"] in "ArtStorm && EditorInput" => Command::SelectOccurrences(false); "Выделить следующее совпадение", File,
    SelectAllOccurrences => ["ctrl-shift-l"] in "ArtStorm && EditorInput" => Command::SelectOccurrences(true); "Выделить все совпадения", File,
    Left => ["left"] => Command::Move(Motion::Left, false),
    Right => ["right"] => Command::Move(Motion::Right, false),
    Up => ["up"] => Command::Move(Motion::Lines(-1), false),
    Down => ["down"] => Command::Move(Motion::Lines(1), false),
    Home => ["home"] => Command::Move(Motion::Home, false),
    End => ["end"] => Command::Move(Motion::End, false),
    FileStart => ["ctrl-home"] => Command::Move(Motion::Start, false),
    FileEnd => ["ctrl-end"] => Command::Move(Motion::Finish, false),
    PageUp => ["pageup"] => Command::Move(Motion::Page(-1), false),
    PageDown => ["pagedown"] => Command::Move(Motion::Page(1), false),
    SelectLeft => ["shift-left"] => Command::Move(Motion::Left, true),
    SelectRight => ["shift-right"] => Command::Move(Motion::Right, true),
    SelectUp => ["shift-up"] => Command::Move(Motion::Lines(-1), true),
    SelectDown => ["shift-down"] => Command::Move(Motion::Lines(1), true),
    SelectHome => ["shift-home"] => Command::Move(Motion::Home, true),
    SelectEnd => ["shift-end"] => Command::Move(Motion::End, true),
    SelectFileStart => ["ctrl-shift-home"] => Command::Move(Motion::Start, true),
    SelectFileEnd => ["ctrl-shift-end"] => Command::Move(Motion::Finish, true),
    SelectPageUp => ["shift-pageup"] => Command::Move(Motion::Page(-1), true),
    SelectPageDown => ["shift-pagedown"] => Command::Move(Motion::Page(1), true),
    Backspace => ["backspace"] => Command::Backspace,
    Delete => ["delete"] => Command::Delete,
    Enter => ["enter"] => Command::Enter,
    TabKey => ["tab"] => Command::Tab,
    Escape => ["escape"] => Command::Escape,
    PreviousMatch => ["shift-enter"] in "ArtStorm && FindInput" => Command::PreviousMatch,
}

pub(crate) fn bind_keys(keymap: &Keymap, cx: &mut App) {
    let bindings = key_bindings(keymap);
    cx.clear_key_bindings();
    cx.bind_keys(bindings);
}

impl ArtStorm {
    pub(crate) fn shortcut(&self, command: Command) -> String {
        PALETTE_COMMANDS
            .iter()
            .find(|entry| entry.command == command)
            .map_or_else(String::new, |entry| entry.shortcut(&self.keymap))
    }

    fn command_context(&self) -> CommandContext {
        let tab = self.tab();
        let capabilities = tab.and_then(|tab| self.language_session(tab)?.capabilities);
        let git = self
            .git
            .as_ref()
            .filter(|_| self.bottom_tool == Some(crate::ui::BottomTool::Git));
        CommandContext {
            branch_tools: git.is_some_and(|p| p.branches.is_some() && !p.busy()),
            conflict: git.is_some_and(|p| {
                p.conflict().is_some() && !p.decisions.choices.is_empty() && !p.busy()
            }),
            hunks: git.is_some_and(|p| {
                !p.busy() && p.diff.as_ref().is_some_and(|diff| !diff.hunks.is_empty())
            }),
            stage: git.is_some_and(|p| p.can_update(IndexAction::Stage)),
            unstage: git.is_some_and(|p| p.can_update(IndexAction::Unstage)),
            commit: git.is_some_and(|p| !p.busy() && p.commit_blocker().is_none()),
            file: tab.is_some(),
            language: tab.and_then(|tab| tab.language),
            server: tab.is_some_and(|tab| tab.server_key.is_some()),
            formatting: tab.is_some_and(|tab| self.can_format(tab)),
            references: capabilities.is_some_and(|capabilities| capabilities.references),
            rename: capabilities.is_some_and(|capabilities| capabilities.rename),
            project: self.root.is_some(),
            split: self.panes.len() > 1,
            failed_tests: self.tests.can_rerun_failed(),
            coverage: self.tests.has_coverage(),
            running_npm: false,
            previous_npm: self.runs.npm.is_some(),
            has_runs: self.runs.selected().is_some(),
            running_selection: false,
            restartable_selection: false,
        }
    }

    pub fn search_commands(&mut self, cx: &Context<Self>) {
        let context = self.palette_context(cx);
        let Some(picker) = &mut self.picker else {
            return;
        };
        let query = picker.query.snapshot().text();
        picker.results = palette_commands(&context, &query)
            .map(PickerResult::Command)
            .collect();
        picker.selected = 0;
    }

    fn palette_context(&self, cx: &Context<Self>) -> CommandContext {
        let phase = self.runs.selected().map(|run| run.phase(cx));
        CommandContext {
            running_selection: phase.is_some_and(crate::runs::Phase::can_stop),
            restartable_selection: phase.is_some_and(|phase| phase != crate::runs::Phase::Stopping),
            running_npm: self.npm_script_running(cx),
            ..self.command_context()
        }
    }

    pub(crate) fn menu_commands(
        &self,
        commands: &[Command],
        text_field: bool,
    ) -> Vec<crate::menu::MenuItem> {
        let context = self.command_context();
        commands
            .iter()
            .filter_map(|&command| {
                let entry = PALETTE_COMMANDS
                    .iter()
                    .find(|entry| entry.command == command)?;
                (text_field || entry.is_available(&context)).then(|| {
                    crate::menu::MenuItem::new(entry.name, move |view, window, cx| {
                        if text_field {
                            view.command(command, window, cx);
                        } else {
                            view.run_palette_command(entry, window, cx);
                        }
                    })
                    .shortcut(entry.shortcut(&self.keymap))
                })
            })
            .collect()
    }

    pub fn run_palette_command(
        &mut self,
        entry: &PaletteCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !entry.is_available(&self.palette_context(cx)) {
            self.search_commands(cx);
            cx.notify();
            return;
        }
        self.close_picker(window, cx);
        if matches!(
            entry.scope,
            CommandScope::File
                | CommandScope::Syntax
                | CommandScope::LanguageServer
                | CommandScope::Formatting
                | CommandScope::References
                | CommandScope::Rename
                | CommandScope::Folding
        ) && let Some(find) = &mut self.find
        {
            find.focused = None;
        }
        self.command(entry.command, window, cx);
    }

    pub(crate) fn command(
        &mut self,
        command: Command,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.context_menu.is_some() {
            match command {
                Command::Move(Motion::Lines(direction), false) => {
                    self.move_context_menu_selection(direction, cx);
                    return;
                }
                Command::Enter => {
                    if let Some(selected) =
                        self.context_menu.as_ref().and_then(|menu| menu.selected)
                    {
                        self.run_context_menu_item(selected, window, cx);
                    }
                    return;
                }
                Command::Escape | Command::Tab => {
                    self.dismiss_context_menu(cx);
                    return;
                }
                _ => self.dismiss_context_menu(cx),
            }
        }
        let surface = self.input_surface();
        if matches!(surface, InputSurface::GitList | InputSurface::GitMessage)
            && (self.pull_key(command, window, cx) || self.branch_key(command, window, cx))
        {
            return;
        }
        if surface == InputSurface::GitList && self.git_browse_key(command, window, cx) {
            return;
        }
        match command {
            Command::Move(Motion::Lines(direction), false) if surface == InputSurface::GitList => {
                self.move_git_selection(direction, window, cx);
            }
            Command::Tab | Command::PreviousField
                if matches!(surface, InputSurface::GitList | InputSurface::GitMessage) =>
            {
                self.focus_git(
                    if surface == InputSurface::GitList {
                        InputSurface::GitMessage
                    } else {
                        InputSurface::GitList
                    },
                    window,
                    cx,
                );
            }
            Command::Enter if surface == InputSurface::GitList => {
                self.focus_git(InputSurface::GitMessage, window, cx);
            }
            Command::Enter if surface == InputSurface::GitMessage => {
                self.paste_text("\n", window, cx);
            }
            Command::Move(Motion::Lines(direction), false)
                if self.picker.is_some() || self.suggestions.is_some() =>
            {
                if let Some(picker) = &mut self.picker {
                    picker.selected =
                        shift_choice(picker.selected, picker.results.len(), direction);
                } else if let Some(suggestions) = &mut self.suggestions {
                    suggestions.selected =
                        shift_choice(suggestions.selected, suggestions.items.len(), direction);
                }
                cx.notify();
            }
            Command::Move(motion, extend) => self.move_carets(motion, extend, window, cx),
            Command::AddCursor(_) | Command::SelectOccurrences(_) => {
                if matches!(surface, InputSurface::Editor(_)) {
                    self.finish_input_composition(window, cx);
                    let rows = self.input_rows();
                    if let Some(document) = self.input_mut()
                        && match command {
                            Command::AddCursor(direction) => {
                                multicursor::add_vertical(document, direction, &rows)
                            }
                            Command::SelectOccurrences(all) => {
                                multicursor::select_occurrences(document, all)
                            }
                            _ => unreachable!(),
                        }
                    {
                        self.input_selection_changed(cx);
                    }
                }
            }
            Command::Backspace | Command::Delete => {
                if let Some(document) = self.input_mut() {
                    let version = document.version();
                    document.delete_selections(matches!(command, Command::Backspace));
                    if document.version() != version {
                        self.input_changed(window, cx);
                    }
                }
            }
            Command::SelectAll => {
                self.finish_input_composition(window, cx);
                if let Some(document) = self.input_mut() {
                    document.select(Selection {
                        anchor: 0,
                        head: document.len(),
                    });
                    self.input_selection_changed(cx);
                }
            }
            Command::Cut | Command::Copy => {
                self.finish_input_composition(window, cx);
                if let Some(document) = self.input_mut() {
                    let parts: Vec<_> = document
                        .selections()
                        .entries()
                        .iter()
                        .map(|cursor| cursor.selection.range())
                        .filter(|range| !range.is_empty())
                        .map(|range| document.slice(range))
                        .collect();
                    if !parts.is_empty() {
                        cx.write_to_clipboard(ClipboardItem::new_string(parts.join("\n")));
                        if matches!(command, Command::Cut) {
                            document.replace_selections(|_| "");
                            self.input_changed(window, cx);
                        }
                    }
                }
            }
            Command::Paste => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    self.paste_text(&text, window, cx);
                }
            }
            Command::Undo | Command::Redo => {
                if let Some(document) = self.input_mut() {
                    let version = document.version();
                    if matches!(command, Command::Undo) {
                        document.undo()
                    } else {
                        document.redo()
                    }
                    if version != document.version() {
                        self.input_changed(window, cx)
                    }
                }
            }
            Command::PreviousField => self.cycle_node_field(-1, window, cx),
            Command::Tab if self.picker.as_ref().is_some_and(|p| p.node_form.is_some()) => {
                self.cycle_node_field(1, window, cx);
            }
            Command::Enter | Command::Tab => {
                if let InputSurface::Find(field) = surface {
                    if matches!(command, Command::Enter) {
                        self.navigate_find(false, cx);
                    } else if self.find.as_ref().is_some_and(|find| find.replace) {
                        let next = match field {
                            FindField::Query => FindField::Replacement,
                            FindField::Replacement => FindField::Query,
                        };
                        self.focus_find_field(next, window, cx);
                    }
                } else if let Some(picker) = &self.picker {
                    if matches!(picker.mode, PickerMode::Files | PickerMode::Text)
                        || matches!(command, Command::Enter)
                    {
                        self.open_picker_result(picker.selected, window, cx);
                    }
                } else if let Some(suggestions) = &self.suggestions {
                    self.accept_completion(suggestions.selected, window, cx);
                } else {
                    let settings = self
                        .tab()
                        .map_or_else(ProjectSettings::default, |tab| self.settings_for(tab));
                    self.finish_input_composition(window, cx);
                    if matches!(command, Command::Enter) {
                        self.start_input_trace();
                        if let Some(document) = self.input_mut() {
                            if settings.auto_indent {
                                document.insert_newline_with_indent();
                            } else {
                                document.replace_selections(|_| "\n");
                            }
                            self.input_changed(window, cx);
                        }
                    } else if settings.soft_tabs() {
                        self.insert_soft_tab(settings.tab_width, window, cx);
                    } else {
                        self.replace_text_in_range(None, "\t", window, cx);
                    }
                }
            }
            Command::Escape => {
                if let Some(document) = self.input_mut()
                    && document.marked_range().is_some()
                {
                    document.cancel_composition();
                    self.input_changed(window, cx);
                    return;
                }
                if matches!(surface, InputSurface::GitList | InputSurface::GitMessage) {
                    self.release_input(window, cx);
                    cx.notify();
                    return;
                }
                let dismissing_suggestions = self.suggestions.take().is_some();
                if !self.close_picker(window, cx) {
                    if !self.close_find(window, cx)
                        && !dismissing_suggestions
                        && let Some(document) = self.input_mut()
                        && document.selections().entries().len() > 1
                    {
                        document.select(document.selection());
                        self.input_selection_changed(cx);
                    }
                }
                cx.notify();
            }
            Command::Save if self.picker.as_ref().is_some_and(|p| p.local_form.is_some()) => {
                self.save_local_environment(window, cx)
            }
            Command::Save if self.picker.as_ref().is_some_and(|p| p.node_form.is_some()) => {
                self.save_node_configuration(window, cx)
            }
            Command::Save => self.save_active(window, cx),
            Command::OpenFile => self.choose_path(false, window, cx),
            Command::OpenFolder => self.choose_path(true, window, cx),
            Command::CloseTab => {
                if !self.close_picker(window, cx)
                    && let Some(id) = self.active_pane().selected
                {
                    self.close_tab(self.active_pane, id, window, cx);
                }
            }
            Command::NextTab | Command::PreviousTab => {
                let pane = self.active_pane();
                if let Some(index) = pane
                    .tabs
                    .iter()
                    .position(|tab| Some(tab.buffer) == pane.selected)
                {
                    let count = pane.tabs.len();
                    let offset = if matches!(command, Command::NextTab) {
                        1
                    } else {
                        count - 1
                    };
                    self.select_tab(
                        pane.id,
                        pane.tabs[(index + offset) % count].buffer,
                        window,
                        cx,
                    );
                }
            }
            Command::Split(direction) => self.split(direction, window, cx),
            Command::NextPane => self.next_pane(window, cx),
            Command::MergePanes => self.merge_panes(window, cx),
            Command::ToggleFold => {
                self.finish_input_composition(window, cx);
                if let Some(block) = self.block_at_caret() {
                    self.toggle_fold(block, true, cx);
                }
            }
            Command::CommandPalette => self.open_picker(PickerMode::Commands, window, cx),
            Command::Picker => self.open_picker(PickerMode::Files, window, cx),
            Command::FindSymbol => self.open_picker(PickerMode::Symbols, window, cx),
            Command::FindText => self.open_picker(PickerMode::Text, window, cx),
            Command::FindInFile => self.open_find(false, window, cx),
            Command::ReplaceInFile => self.open_find(true, window, cx),
            Command::PreviousMatch => self.navigate_find(true, cx),
            Command::Format => self.request_formatting(window, cx),
            Command::Project => {
                self.project_visible = !self.project_visible;
                cx.notify();
            }
            Command::Git => self.toggle_git(window, cx),
            Command::OpenCommit => self.open_commit(window, cx),
            Command::GitHistory => self.git_view(
                Some(editor_workspace::git::revisions::View::History),
                window,
                cx,
            ),
            Command::GitBranches => self.git_view(
                Some(editor_workspace::git::revisions::View::Branches),
                window,
                cx,
            ),
            Command::ManageBranches => self.show_branches(None, window, cx),
            Command::PullRequests => self.show_pulls(window, cx),
            Command::Branch(kind) => self.branch_action(kind, window, cx),
            Command::ResolveBlock(choice) => self.choose_block(choice, cx),
            Command::GitChanges => self.git_view(None, window, cx),
            Command::MoveHunk(step) => {
                if let Some(p) = &mut self.git
                    && !p.decisions.choices.is_empty()
                    && p.conflict().is_some()
                {
                    p.decisions.index = p
                        .decisions
                        .index
                        .saturating_add_signed(step)
                        .min(p.decisions.choices.len() - 1);
                    cx.notify();
                } else {
                    self.move_hunk(step, cx)
                }
            }
            Command::ApplyHunk => {
                if let Some(p) = &self.git
                    && let Some(conflict) = p.conflict()
                {
                    if conflict.manual {
                        self.resolve_conflict(Resolution::Manual, window, cx);
                    } else if !p.decisions.choices.is_empty()
                        && let Some(choices) = p.decisions.choices.iter().copied().collect()
                    {
                        self.resolve_conflict(Resolution::Blocks(choices), window, cx);
                    } else {
                        self.report("Выберите результат для каждого блока", cx);
                    }
                    return;
                }
                if let Some(index) = self.git.as_ref().and_then(|p| p.hunk) {
                    self.apply_hunk(index, window, cx);
                } else {
                    self.move_hunk(1, cx);
                }
            }
            Command::Stage => self.run_git(Some(IndexAction::Stage), None, window, cx),
            Command::Unstage => self.run_git(Some(IndexAction::Unstage), None, window, cx),
            Command::Commit => self.run_git(None, None, window, cx),
            Command::Terminal => self.toggle_terminal(window, cx),
            Command::Runs => self.toggle_runs(window, cx),
            Command::CycleRun(direction) => {
                if let Some(id) = self.runs.neighbor(direction) {
                    self.show_run(id, window, cx);
                }
            }
            Command::StopSelectedRun => {
                if let Some(run) = self.runs.selected() {
                    self.stop_run(run.id, cx);
                }
            }
            Command::RestartSelectedRun => {
                if let Some(run) = self.runs.selected() {
                    self.restart_run(run.id, window, cx);
                }
            }
            Command::SelectRunConfiguration => {
                self.open_picker(PickerMode::RunConfigurations, window, cx)
            }
            Command::NewNodeConfiguration => self.open_node_form(false, window, cx),
            Command::EditNodeConfiguration => self.open_node_form(true, window, cx),
            Command::LocalEnvironment => self.open_local_environment(window, cx),
            Command::RunConfiguration => self.launch_run_configuration(window, cx),
            Command::RunNpmScript => self.open_picker(PickerMode::NpmScripts, window, cx),
            Command::StopNpmScript => self.stop_npm_script(cx),
            Command::RestartNpmScript => self.restart_npm_script(window, cx),
            Command::Index => {
                self.refresh_index(window, cx);
                self.refresh_git(window, cx);
            }
            Command::ProjectSettings => self.open_settings_file(true, window, cx),
            Command::KeymapSettings => self.open_settings_file(false, window, cx),
            Command::ReloadSettings => self.reload_settings(window, cx),
            Command::Definition if matches!(surface, InputSurface::Editor(_)) => {
                self.language_request(lsp::Request::Definition, window, cx)
            }
            Command::Complete if matches!(surface, InputSurface::Editor(_)) => {
                self.language_request(lsp::Request::Completion, window, cx)
            }
            Command::FindReferences if matches!(surface, InputSurface::Editor(_)) => {
                self.language_request(lsp::Request::References, window, cx)
            }
            Command::RenameSymbol if matches!(surface, InputSurface::Editor(_)) => {
                self.start_rename(window, cx);
            }
            Command::Definition
            | Command::Complete
            | Command::FindReferences
            | Command::RenameSymbol => {}
            Command::Diagnostics => self.toggle_diagnostics(window, cx),
            Command::Tests if self.root.is_some() => {
                self.toggle_bottom_tool(crate::ui::BottomTool::Tests, window, cx);
            }
            Command::Tests => {}
            Command::RunTests => self.run_tests(None, window, cx),
            Command::RunTestsWithCoverage => self.run_coverage(window, cx),
            Command::ToggleCoverage => {
                self.tests.toggle_coverage();
                cx.notify();
            }
            Command::RunVitest => {
                self.run_tests(Some(crate::testing::Framework::Vitest), window, cx)
            }
            Command::RunJest => self.run_tests(Some(crate::testing::Framework::Jest), window, cx),
            Command::RerunFailedTests => self.rerun_failed_tests(window, cx),
            Command::Debugger => {
                self.toggle_bottom_tool(crate::ui::BottomTool::Debugger, window, cx)
            }
            Command::StartDebugger => self.start_debugger(window, cx),
            Command::AttachDebugger => self.open_attach_debugger(window, cx),
            Command::ToggleBreakpoint => {
                if let Some(tab) = self.tab() {
                    let doc = &tab.file.document;
                    self.toggle_breakpoint_at(doc.line_at(doc.selection().head) + 1, cx);
                }
            }
            Command::ContinueDebugger => self.continue_debugger(cx),
            Command::Theme => self.toggle_theme(cx),
            Command::Zoom(amount) => self.zoom(amount, cx),
            Command::ResetZoom => self.zoom(14.0 - self.font_size, cx),
        }
    }

    fn insert_soft_tab(&mut self, tab_width: usize, window: &Window, cx: &mut Context<Self>) {
        self.start_input_trace();
        let Some(document) = self.input_mut() else {
            return;
        };
        insert_soft_tabs(document, tab_width);
        self.input_changed(window, cx);
    }

    pub fn zoom(&mut self, amount: f32, cx: &mut Context<Self>) {
        let old_height = self.font_size + 8.0;
        self.font_size = (self.font_size + amount).clamp(9.0, 32.0);
        let ratio = (self.font_size + 8.0) / old_height;
        for pane in &mut self.panes {
            for tab in &mut pane.tabs {
                tab.viewport.y *= ratio;
            }
            if let Some(tab) = pane.selected_view_mut() {
                tab.viewport.reveal = true;
            }
        }
        cx.notify();
    }

    pub fn toggle_theme(&mut self, cx: &mut Context<Self>) {
        self.dark = !self.dark;
        cx.notify();
    }

    pub fn toggle_diagnostics(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_bottom_tool(crate::ui::BottomTool::Diagnostics, window, cx);
    }

    fn block_at_caret(&self) -> Option<BlockRange> {
        let tab = self.tab()?;
        let document = &tab.file.document;
        let line = document.line_at(document.selection().head);
        let collapsed = self
            .active_pane()
            .selected_view()?
            .folds
            .collapsed(document);
        let blocks = if tab.highlight_version == Some(document.version()) {
            &tab.blocks
        } else {
            &collapsed
        };
        collapsed
            .iter()
            .find(|block| block.start_line == line)
            .or_else(|| blocks.iter().find(|block| block.start_line == line))
            .or_else(|| collapsed.iter().find(|block| block.end_line == line))
            .or_else(|| {
                blocks
                    .iter()
                    .rev()
                    .find(|block| block.start_line < line && line <= block.end_line)
            })
            .copied()
    }

    fn toggle_fold(&mut self, block: BlockRange, reveal_caret: bool, cx: &mut Context<Self>) {
        let pane = self
            .panes
            .iter_mut()
            .find(|pane| pane.id == self.active_pane)
            .unwrap();
        let Some(view) = pane.selected_view_mut() else {
            return;
        };
        let tab = self
            .buffers
            .iter_mut()
            .find(|tab| tab.id == view.buffer)
            .unwrap();
        let document = &mut tab.file.document;
        let valid = tab.highlight_version == Some(document.version())
            && tab
                .blocks
                .binary_search_by_key(&block.open, |block| block.open)
                .is_ok_and(|index| tab.blocks[index] == block);
        if !valid && !view.folds.collapsed(document).contains(&block) {
            return;
        }
        if view.folds.toggle(document, block) {
            let selections = document.selections();
            let header_end =
                document.line_start(block.start_line) + document.line(block.start_line).len();
            let hidden =
                document.line_start(block.start_line + 1)..document.line_start(block.end_line);
            let move_to_header = |byte| {
                if hidden.contains(&byte) {
                    header_end
                } else {
                    byte
                }
            };
            let mut entries = selections.entries().to_vec();
            for cursor in &mut entries {
                let selection = Selection {
                    anchor: move_to_header(cursor.selection.anchor),
                    head: move_to_header(cursor.selection.head),
                };
                if selection != cursor.selection {
                    *cursor = selection.into();
                }
            }
            document.set_selections(entries, selections.primary_index());
        }
        if reveal_caret {
            view.viewport.reveal_caret();
        }
        pane.layout = None;
        self.suggestions = None;
        cx.notify();
    }

    fn input_rows(&self) -> VisibleRows {
        if let InputSurface::Editor(_) = self.input_surface()
            && let (Some(view), Some(tab)) = (self.active_pane().selected_view(), self.tab())
        {
            return VisibleRows::new(&view.folds.collapsed(&tab.file.document));
        }
        VisibleRows::default()
    }

    fn move_carets(
        &mut self,
        motion: Motion,
        extend: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let page = self.active_pane().layout.as_ref().map_or(20, |layout| {
            (f32::from(layout.bounds.size.height) / f32::from(layout.row_height))
                .floor()
                .max(1.0) as isize
        });
        self.finish_input_composition(window, cx);
        let rows = self.input_rows();
        let Some(document) = self.input_mut() else {
            return;
        };
        let selections = document.selections();
        let entries = selections
            .entries()
            .iter()
            .map(|&cursor| move_cursor(document, cursor, motion, extend, page, &rows))
            .collect();
        document.set_selections(entries, selections.primary_index());
        self.input_selection_changed(cx);
    }

    pub fn jump_to(&mut self, byte: usize, window: &Window, cx: &mut Context<Self>) {
        self.finish_input_composition(window, cx);
        if let Some(tab) = self.tab_mut() {
            tab.file.document.select(Selection::caret(byte));
            self.selection_changed(cx);
        }
    }

    pub(crate) fn selection_changed(&mut self, cx: &mut Context<Self>) {
        self.suggestions = None;
        let pane = self
            .panes
            .iter_mut()
            .find(|pane| pane.id == self.active_pane)
            .unwrap();
        if let Some(view) = pane.selected_view_mut() {
            let tab = self
                .buffers
                .iter()
                .find(|tab| tab.id == view.buffer)
                .unwrap();
            let document = &tab.file.document;
            view.viewport.reveal_caret();
            if view.folds.reveal(document, document.selections()) {
                pane.layout = None;
            }
        }
        cx.notify();
    }

    fn input_selection_changed(&mut self, cx: &mut Context<Self>) {
        if matches!(self.input_surface(), InputSurface::Editor(_)) {
            self.selection_changed(cx);
        } else {
            cx.notify();
        }
    }

    pub(crate) fn finish_input_composition(&mut self, window: &Window, cx: &mut Context<Self>) {
        if let Some(document) = self.input_mut()
            && document.marked_range().is_some()
        {
            document.commit_composition();
            self.input_changed(window, cx);
        }
    }

    fn input_changed(&mut self, window: &Window, cx: &mut Context<Self>) {
        match self.input_surface() {
            InputSurface::Editor(_) => self.document_changed(window, cx),
            InputSurface::Picker => self.search_picker(window, cx),
            InputSurface::Find(FindField::Query) => self.refresh_find(window, cx),
            InputSurface::Find(FindField::Replacement)
            | InputSurface::GitMessage
            | InputSurface::GitList => {}
        }
        cx.notify();
    }

    pub(crate) fn document_changed(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.selection_changed(cx);
        if let Some(tab) = self.tab_mut() {
            tab.diagnostics.clear();
            let id = tab.id;
            if self.trace_input {
                self.edit_started
                    .get_or_insert((id, std::time::Instant::now()));
            }
            self.checkpoint(id, window, cx);
            self.schedule_analysis(id, window, cx);
        }
        self.refresh_find(window, cx);
    }

    fn valid_layout(&self) -> Option<&EditorLayout> {
        self.layout_for(self.input_surface())
    }

    fn layout_for(&self, surface: InputSurface) -> Option<&EditorLayout> {
        match surface {
            InputSurface::Picker => self
                .picker_layout
                .as_ref()
                .filter(|layout| layout.version == self.picker.as_ref().unwrap().input().version()),
            InputSurface::GitList => None,
            InputSurface::GitMessage | InputSurface::Find(_) => {
                let field = match surface {
                    InputSurface::Find(field) => self.find.as_ref()?.field(field),
                    _ => self.git.as_ref()?.field(),
                };
                field
                    .layout
                    .as_ref()
                    .filter(|layout| layout.version == field.document.version())
            }
            InputSurface::Editor(pane) => {
                let pane = self.pane(pane)?;
                let tab = self.buffer(pane.selected?)?;
                pane.layout.as_ref().filter(|layout| {
                    layout.version == tab.file.document.version() && layout.tab_id == Some(tab.id)
                })
            }
        }
    }

    fn mouse_down(
        &mut self,
        surface: InputSurface,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let context_click = event.button == MouseButton::Right;
        let current = self.input_surface();
        let shares_input = current == surface
            || matches!((current, surface), (InputSurface::Editor(_), InputSurface::Editor(pane))
                if self.active_pane().selected == self.pane(pane).and_then(|pane| pane.selected));
        let mut byte = self
            .layout_for(surface)
            .and_then(|layout| layout.index_at(event.position));
        let fold = self
            .layout_for(surface)
            .and_then(|layout| layout.fold_at(event.position));
        let action = (!context_click)
            .then(|| self.layout_for(surface)?.run_at(event.position))
            .flatten();
        let breakpoint = (!context_click)
            .then(|| self.layout_for(surface)?.breakpoint_at(event.position))
            .flatten();
        if shares_input
            && let Some(byte) = &mut byte
            && let Some(document) = self.input_mut()
            && document.marked_range().is_some()
        {
            let mut target = Selection::caret(*byte);
            document.commit_composition_tracking(Some(&mut target));
            *byte = target.head;
            self.input_changed(window, cx);
        }
        if let InputSurface::Editor(pane) = surface {
            self.focus_pane(pane, window, cx);
        }
        if self.input_surface() != surface {
            self.finish_input_composition(window, cx);
            if let Some(find) = &mut self.find {
                find.focused = match surface {
                    InputSurface::Find(field) => Some(field),
                    _ => None,
                };
            }
            if let Some(panel) = &mut self.git {
                panel.focus = (surface == InputSurface::GitMessage).then_some(surface);
            }
            self.suggestions = None;
            cx.notify();
        }
        if self.input_surface() != surface {
            return;
        }
        self.focus.focus(window, cx);
        self.finish_input_composition(window, cx);
        if context_click {
            self.dragging = false;
            self.suggestions = None;
            if let Some(byte) = byte
                && let Some(document) = self.input()
                && !document.selections().entries().iter().any(|cursor| {
                    let range = cursor.selection.range();
                    !range.is_empty() && (range.start..=range.end).contains(&byte)
                })
            {
                self.pointer_select(byte, false, 1, cx);
            }
            self.open_input_menu(surface, event.position, byte, cx);
            return;
        }
        if let Some(line) = breakpoint {
            self.dragging = false;
            self.toggle_breakpoint_at(line, cx);
            return;
        }
        if let Some(block) = fold {
            self.dragging = false;
            self.toggle_fold(block, false, cx);
            return;
        }
        if let Some((id, version, RunAction::Tests(indices))) = action {
            self.dragging = false;
            self.open_test_menu(id, version, indices, event.position, cx);
            return;
        }
        if let Some((id, version, RunAction::Npm(names))) = action {
            self.dragging = false;
            if let [name] = names.as_slice() {
                self.run_npm_from_manifest(id, version, name.clone(), window, cx);
            } else {
                let items = names
                    .into_iter()
                    .map(|name| {
                        crate::menu::MenuItem::new(
                            format!("Запустить {name}"),
                            move |view, window, cx| {
                                view.run_npm_from_manifest(id, version, name.clone(), window, cx)
                            },
                        )
                    })
                    .collect();
                self.show_context_menu(event.position, vec![items], cx);
            }
            return;
        }
        if surface.adds_cursor(event) {
            self.dragging = false;
            if let Some(byte) = byte
                && let Some(document) = self.input_mut()
                && multicursor::add_cursor(document, byte, None)
            {
                self.input_selection_changed(cx);
            }
            return;
        }
        self.dragging = true;
        if let Some(byte) = byte {
            self.pointer_select(byte, event.modifiers.shift, event.click_count, cx);
        }
    }

    fn mouse_move(
        &mut self,
        surface: InputSurface,
        event: &MouseMoveEvent,
        cx: &mut Context<Self>,
    ) {
        if self.dragging
            && self.input_surface() == surface
            && event.pressed_button == Some(MouseButton::Left)
            && let Some(byte) = self
                .valid_layout()
                .and_then(|layout| layout.index_at(event.position))
        {
            self.pointer_select(byte, true, 1, cx);
        }
    }

    fn mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.dragging = false;
    }

    fn pointer_select(&mut self, byte: usize, extend: bool, clicks: usize, cx: &mut Context<Self>) {
        let Some(document) = self.input_mut() else {
            return;
        };
        let byte = document.floor_boundary(byte);
        let line = document.line_at(byte);
        let start = document.line_start(line);
        let selection = if extend {
            Selection {
                anchor: document.selection().anchor,
                head: byte,
            }
        } else if clicks >= 3 {
            Selection {
                anchor: start,
                head: document.line_start(line + 1),
            }
        } else if clicks == 2 {
            let line_text = document.line(line);
            line_text
                .split_word_bound_indices()
                .find(|(offset, text)| start + offset <= byte && byte < start + offset + text.len())
                .map_or(Selection::caret(byte), |(offset, text)| Selection {
                    anchor: start + offset,
                    head: start + offset + text.len(),
                })
        } else {
            Selection::caret(byte)
        };
        document.select(selection);
        self.input_selection_changed(cx);
    }

    fn scroll(&mut self, pane: PaneId, event: &ScrollWheelEvent, cx: &mut Context<Self>) {
        let height = self.font_size + 8.0;
        let Some(editor) = self.pane(pane) else {
            return;
        };
        let line_count = editor
            .selected_view()
            .and_then(|view| {
                let document = &self.buffer(view.buffer)?.file.document;
                Some(VisibleRows::new(&view.folds.collapsed(document)).count(document.line_count()))
            })
            .unwrap_or(0);
        let visible_height = editor
            .layout
            .as_ref()
            .map_or(0.0, |layout| f32::from(layout.bounds.size.height));
        let delta = event.delta.pixel_delta(px(height));
        if let Some(tab) = self
            .pane_mut(pane)
            .and_then(|editor| editor.selected_view_mut())
        {
            if event.modifiers.shift {
                tab.viewport.x = (tab.viewport.x - f32::from(delta.x + delta.y)).max(0.0);
            } else {
                tab.viewport.x = (tab.viewport.x - f32::from(delta.x)).max(0.0);
                let max_y = (height * line_count as f32 - visible_height).max(0.0);
                tab.viewport.y = (tab.viewport.y - f32::from(delta.y)).clamp(0.0, max_y);
            }
            tab.viewport.reveal = false;
            cx.notify();
        }
    }

    pub fn canvas(&self, surface: InputSurface, cx: &Context<Self>) -> Div {
        let view = cx.entity();
        let paint_view = view.clone();
        let theme = Palette::new(self.dark);
        let focus = self.focus.clone();
        let input_active = surface == self.input_surface() && self.input().is_some();
        let input = canvas(
            move |bounds, window, cx| {
                let layout = view.update(cx, |view, _| {
                    view.prepare_layout(surface, bounds, window, theme)
                });
                let run_buttons = layout
                    .as_ref()
                    .map(|layout| {
                        layout
                            .rows
                            .iter()
                            .filter(|row| row.run_button.is_some())
                            .map(|row| {
                                window.insert_hitbox(
                                    layout.run_button_bounds(row),
                                    HitboxBehavior::Normal,
                                )
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                (layout, run_buttons)
            },
            move |bounds, (layout, run_buttons), window, cx| {
                for button in &run_buttons {
                    window.set_cursor_style(CursorStyle::PointingHand, button);
                }
                if input_active {
                    window.handle_input(
                        &focus,
                        ElementInputHandler::new(bounds, paint_view.clone()),
                        cx,
                    );
                }
                if let Some(layout) = layout {
                    paint_layout(
                        &layout,
                        theme,
                        input_active && focus.is_focused(window),
                        window,
                        cx,
                    );
                    paint_view.update(cx, |view, _| match surface {
                        InputSurface::Picker => view.picker_layout = Some(layout),
                        InputSurface::GitList => {}
                        InputSurface::GitMessage => {
                            if let Some(panel) = &mut view.git {
                                panel.field_mut().layout = Some(layout);
                            }
                        }
                        InputSurface::Find(field) => {
                            if let Some(find) = &mut view.find {
                                find.field_mut(field).layout = Some(layout);
                            }
                        }
                        InputSurface::Editor(pane) => {
                            if pane == view.active_pane
                                && view
                                    .edit_started
                                    .is_some_and(|(tab_id, _)| layout.tab_id == Some(tab_id))
                                && let Some((_, started)) = view.edit_started.take()
                            {
                                eprintln!(
                                    "edit to paint: {:.2} ms",
                                    started.elapsed().as_secs_f64() * 1000.0
                                );
                            }
                            if let Some(editor) = view.pane_mut(pane) {
                                editor.layout = Some(layout);
                            }
                        }
                    });
                }
            },
        )
        .size_full();
        let mut panel = div()
            .relative()
            .size_full()
            .overflow_hidden()
            .cursor(CursorStyle::IBeam)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, event, window, cx| {
                    view.mouse_down(surface, event, window, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |view, event, window, cx| {
                    cx.stop_propagation();
                    view.mouse_down(surface, event, window, cx);
                }),
            )
            .on_mouse_move(
                cx.listener(move |view, event, _, cx| view.mouse_move(surface, event, cx)),
            )
            .on_mouse_up(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::mouse_up))
            .child(input);
        if let InputSurface::Editor(pane) = surface {
            panel = panel.on_scroll_wheel(cx.listener(move |view, event, _, cx| {
                view.scroll(pane, event, cx);
            }));
        }
        panel
    }

    fn prepare_layout(
        &mut self,
        surface: InputSurface,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        theme: Palette,
    ) -> Option<EditorLayout> {
        let single_line = !matches!(surface, InputSurface::Editor(_));
        let mask_local = surface == InputSurface::Picker
            && self
                .picker
                .as_ref()
                .and_then(|picker| picker.local_form.as_ref())
                .is_some_and(|form| !form.reveal);
        let font_size = if single_line { 14.0 } else { self.font_size };
        let row_height = if surface == InputSurface::GitMessage {
            px(21.)
        } else if single_line {
            bounds.size.height.max(px(24.0))
        } else {
            px(font_size + 8.0)
        };
        let selected = if let InputSurface::Editor(pane) = surface {
            self.pane(pane).and_then(|pane| pane.selected)
        } else {
            None
        };
        let buffer = selected.and_then(|id| self.buffers.iter().find(|tab| tab.id == id));
        let coverage = buffer.and_then(|tab| self.tests.coverage_for(&tab.file));
        let debug_path = buffer
            .map(|tab| tab.file.path.as_path())
            .filter(|path| crate::debugger::supports_breakpoint(path));
        let encoding =
            buffer.map_or_else(lsp::Encoding::default, |tab| self.language_encoding(tab));
        let tab_width = buffer
            .map_or_else(ProjectSettings::default, |tab| self.settings_for(tab))
            .tab_width;
        let test_calls = buffer
            .filter(|tab| tab.highlight_version == Some(tab.file.document.version()))
            .filter(|tab| {
                self.root
                    .as_ref()
                    .is_some_and(|root| tab.file.path.starts_with(root))
            })
            .map(|tab| tab.test_calls.as_slice())
            .unwrap_or_default();
        let npm_scripts = buffer
            .and_then(|tab| {
                let (version, scripts) = tab.npm_gutter.as_ref()?;
                (*version == tab.file.document.version()).then_some(scripts.as_slice())
            })
            .unwrap_or_default();
        let mut field_viewport = Viewport {
            reveal: true,
            ..Default::default()
        };
        let find_matches = (surface == InputSurface::Editor(self.active_pane))
            .then(|| self.find.as_ref()?.matches.as_ref())
            .flatten();
        let (document, selections, tab_id, viewport, highlights, diagnostics, blocks, collapsed) =
            match surface {
                InputSurface::Picker => (
                    self.picker.as_ref()?.input(),
                    self.picker.as_ref()?.input().selections(),
                    None,
                    &mut field_viewport,
                    &[][..],
                    &[][..],
                    &[][..],
                    Vec::new(),
                ),
                InputSurface::GitList => return None,
                InputSurface::GitMessage | InputSurface::Find(_) => {
                    let field = match surface {
                        InputSurface::Find(field) => self.find.as_ref()?.field(field),
                        _ => self.git.as_ref()?.field(),
                    };
                    (
                        &field.document,
                        field.document.selections(),
                        None,
                        &mut field_viewport,
                        &[][..],
                        &[][..],
                        &[][..],
                        Vec::new(),
                    )
                }
                InputSurface::Editor(pane) => {
                    let editor = self.panes.iter_mut().find(|editor| editor.id == pane)?;
                    let view = editor.selected_view_mut()?;
                    let tab = self.buffers.iter().find(|tab| tab.id == view.buffer)?;
                    let text = &tab.file.document;
                    let selections = tab.selections_in(pane);
                    if view.folds.reveal(text, selections) {
                        view.viewport.reveal_caret();
                    }
                    let (spans, blocks) = if tab.highlight_version == Some(text.version()) {
                        (&tab.highlights[..], &tab.blocks[..])
                    } else {
                        (&[][..], &[][..])
                    };
                    (
                        text,
                        selections,
                        Some(tab.id),
                        &mut view.viewport,
                        spans,
                        &tab.diagnostics[..],
                        blocks,
                        view.folds.collapsed(text),
                    )
                }
            };
        let font = font(if single_line {
            ".SystemUIFont"
        } else {
            code_font()
        });
        let primary = selections.primary().selection;
        let caret_line = document.line_at(primary.head);
        let visible = VisibleRows::new(&collapsed);
        let row_count = visible.count(document.line_count());
        // Keep the text column stable while a new version is being parsed.
        let test_width = if buffer.is_none_or(|tab| tab.test_calls.is_empty()) {
            px(0.)
        } else {
            px(font_size + 6.)
        };
        let gutter = if single_line {
            px(12.0)
        } else {
            let digits = document.line_count().to_string().len().max(3);
            px(digits as f32 * font_size * 0.65 + font_size + 22.0)
                + test_width
                + if debug_path.is_some() {
                    px(17.)
                } else {
                    px(0.)
                }
        };
        let row_px = f32::from(row_height);
        let height = f32::from(bounds.size.height);
        let max_y = (row_px * row_count as f32 - height).max(0.0);
        if viewport.reveal {
            let top = visible.row(caret_line) as f32 * row_px;
            if top < viewport.y {
                viewport.y = top
            }
            if top + row_px > viewport.y + height {
                viewport.y = top + row_px - height
            }
        }
        viewport.y = viewport.y.clamp(0.0, max_y);
        let first = (viewport.y / row_px).floor() as usize;
        let end = (((viewport.y + height) / row_px).ceil() as usize).min(row_count);
        let first_line = visible.line(first);
        let last_line = visible.line(end.saturating_sub(1));
        let mut rows = Vec::new();
        let marked = document.marked_range();
        let entries = selections.entries();
        let mut selection_start = entries.partition_point(|cursor| {
            cursor.selection.range().end < document.line_start(first_line)
        });
        let mut highlight_start = 0;
        let mut npm_start =
            npm_scripts.partition_point(|(offset, _)| *offset < document.line_start(first_line));
        let mut layout = EditorLayout {
            bounds,
            text_left: bounds.left() + gutter,
            fold_left: bounds.left() + gutter - px(font_size + 6.0),
            run_left: bounds.left() + gutter - px(font_size + 6.0) - test_width,
            x: viewport.x,
            y: viewport.y,
            row_height,
            rows: Vec::new(),
            primary_line: caret_line,
            version: document.version(),
            tab_id,
            breakpoint_gutter: debug_path.is_some(),
            paused_line: debug_path.and_then(|path| self.runs.debugger().paused_line(path)),
        };
        let diagnostics = diagnostics
            .iter()
            .filter(|diagnostic| {
                diagnostic.range.start.line as usize <= last_line
                    && diagnostic.range.end.line as usize >= first_line
            })
            .map(|diagnostic| {
                let color = if diagnostic.severity == 1 {
                    theme.error
                } else {
                    theme.warning
                };
                (encoding.range(document, diagnostic.range), color)
            })
            .collect::<Vec<_>>();
        for display_row in first..end {
            let line = visible.line(display_row);
            let start = document.line_start(line);
            let text = document.line(line);
            let (mut display, tabs) = expand_tabs(&text, tab_width);
            if mask_local {
                display = crate::run_config::LocalForm::masked_input(&display);
            }
            while highlights
                .get(highlight_start)
                .is_some_and(|span| span.range.end <= start)
            {
                highlight_start += 1;
            }
            let runs = text_runs(
                &display,
                &tabs,
                start..start + text.len(),
                &highlights[highlight_start..],
                &font,
                theme,
            );
            let shaped =
                window
                    .text_system()
                    .shape_line(display.into(), px(font_size), &runs, None);
            let number = (!single_line).then(|| {
                let number = (line + 1).to_string();
                let run = run(
                    number.len(),
                    &font,
                    if line == caret_line {
                        theme.text
                    } else {
                        theme.muted
                    },
                );
                window
                    .text_system()
                    .shape_line(number.into(), px(font_size - 1.), &[run], None)
            });
            let folded = block_starting_on(&collapsed, line);
            let fold = folded
                .or_else(|| block_starting_on(blocks, line))
                .map(|block| {
                    let shape_marker = |label: &str, color| {
                        window.text_system().shape_line(
                            label.to_owned().into(),
                            px(font_size),
                            &[run(label.len(), &font, color)],
                            None,
                        )
                    };
                    FoldControl {
                        block,
                        arrow: if folded.is_some() {
                            shape_marker("▸", theme.accent)
                        } else {
                            shape_marker("▾", theme.muted)
                        },
                        ellipsis: folded.map(|_| shape_marker(" …", theme.muted)),
                    }
                });
            npm_start += npm_scripts[npm_start..].partition_point(|(offset, _)| *offset < start);
            let npm_end = npm_start
                + npm_scripts[npm_start..]
                    .partition_point(|(offset, _)| *offset < start + text.len());
            let test_start = test_calls.partition_point(|call| call.bytes.start < start);
            let test_end = test_calls.partition_point(|call| call.bytes.start < start + text.len());
            let action = if test_start < test_end {
                Some(RunAction::Tests(test_start..test_end))
            } else if npm_start < npm_end {
                let names = npm_scripts[npm_start..npm_end]
                    .iter()
                    .map(|(_, name)| name.clone())
                    .collect();
                Some(RunAction::Npm(names))
            } else {
                None
            };
            let run_button = action.map(|action| {
                let label = "▶";
                let icon = window.text_system().shape_line(
                    label.into(),
                    px(font_size),
                    &[run(label.len(), &font, theme.accent)],
                    None,
                );
                RunControl { action, icon }
            });
            npm_start = npm_end;
            let mut row = Row {
                line,
                display_row,
                start,
                source_len: text.len(),
                tabs,
                shaped,
                number,
                fold,
                run_button,
                coverage: coverage.and_then(|source| source.line(line + 1)),
                breakpoint: debug_path.and_then(|path| {
                    self.breakpoints
                        .marker(path, line + 1, self.runs.debugger())
                }),
                selections: Vec::new(),
                carets: Vec::new(),
                matches: Vec::new(),
                marks: Vec::new(),
            };
            let line_end = start + text.len();
            if !single_line && let Some(matches) = find_matches {
                row.matches = matches
                    .in_line(start, line_end)
                    .map(|(range, active)| (row.x_at(range.start), row.x_at(range.end), active))
                    .collect();
            }
            while entries
                .get(selection_start)
                .is_some_and(|cursor| cursor.selection.range().end < start)
            {
                selection_start += 1;
            }
            for cursor in &entries[selection_start..] {
                let selection = cursor.selection;
                let selected = selection.range();
                if selected.start > line_end {
                    break;
                }
                if !selected.is_empty() && selected.end > start {
                    let left = row.x_at(selected.start.max(start));
                    let right = row.x_at(selected.end.min(line_end))
                        + if selected.end > line_end {
                            px(font_size * 0.6)
                        } else {
                            px(0.0)
                        };
                    row.selections.push((left, right));
                }
                if (start..=line_end).contains(&selection.head) {
                    row.carets.push(row.x_at(selection.head));
                }
            }
            for (range, color) in diagnostics
                .iter()
                .map(|(range, color)| (range, *color))
                .chain(marked.iter().map(|range| (range, theme.accent)))
            {
                if range.start <= line_end && range.end >= start {
                    let left = row.x_at(range.start.max(start));
                    let right = row.x_at(range.end.min(line_end));
                    row.marks.push((left, right, color));
                }
            }
            if viewport.reveal && line == caret_line {
                let x = f32::from(row.x_at(primary.head));
                let usable = f32::from(bounds.size.width - gutter).max(20.0) - 12.0;
                if x < viewport.x {
                    viewport.x = x.max(0.0)
                }
                if x > viewport.x + usable {
                    viewport.x = (x - usable).max(0.0)
                }
                layout.x = viewport.x;
            }
            rows.push(row);
        }
        viewport.reveal = false;
        layout.rows = rows;
        Some(layout)
    }
}

fn block_starting_on(blocks: &[BlockRange], line: usize) -> Option<BlockRange> {
    let index = blocks.partition_point(|block| block.start_line < line);
    blocks
        .get(index)
        .copied()
        .filter(|block| block.start_line == line)
}

fn move_cursor(
    document: &Document,
    cursor: Cursor,
    motion: Motion,
    extend: bool,
    page: isize,
    rows: &VisibleRows,
) -> Cursor {
    let Selection { anchor, head } = cursor.selection;
    let line = document.line_at(head);
    let mut goal_column = None;
    let byte = match motion {
        Motion::Left if !extend && anchor != head => anchor.min(head),
        Motion::Right if !extend && anchor != head => anchor.max(head),
        Motion::Left => document.previous_grapheme(head),
        Motion::Right => document.next_grapheme(head),
        Motion::Home => document.line_start(line),
        Motion::End => document.line_start(line) + document.line(line).len(),
        Motion::Start => 0,
        Motion::Finish => document.len(),
        Motion::Lines(direction) | Motion::Page(direction) => {
            let step = if matches!(motion, Motion::Page(_)) {
                direction * page
            } else {
                direction
            };
            let target = rows
                .row(line)
                .saturating_add_signed(step)
                .min(rows.count(document.line_count()) - 1);
            let column = cursor
                .goal_column
                .unwrap_or_else(|| multicursor::column_at(document, head));
            goal_column = Some(column);
            multicursor::byte_at_column(document, rows.line(target), column)
        }
    };
    let target_line = document.line_at(byte);
    let target_row = rows.row(target_line);
    let visible_line = rows.line(target_row);
    let byte = if target_line == visible_line {
        byte
    } else if matches!(motion, Motion::Right) {
        document.line_start(rows.line(target_row + 1))
    } else {
        document.line_start(visible_line) + document.line(visible_line).len()
    };
    Cursor {
        selection: Selection {
            anchor: if extend { anchor } else { byte },
            head: byte,
        },
        goal_column,
    }
}

fn shift_choice(selected: usize, count: usize, direction: isize) -> usize {
    selected
        .saturating_add_signed(direction)
        .min(count.saturating_sub(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remapped_shortcuts_resolve_in_the_original_context() {
        let configured: Keymap = serde_json::from_str(
            r#"{"Save":["alt-s"],"Undo":[],"ToggleFold":["ctrl-alt-f"],"Unstage":["alt-u"]}"#,
        )
        .unwrap();
        let bindings = gpui::Keymap::new(key_bindings(&configured));
        let matching_actions = |surface: InputSurface, key: &str| {
            let stroke = gpui::Keystroke::parse(key).unwrap();
            let context = gpui::KeyContext::parse(surface.key_context()).unwrap();
            let (matches, pending) = bindings.bindings_for_input(&[stroke], &[context]);
            assert!(!pending);
            matches
                .iter()
                .map(|binding| binding.action().name())
                .collect::<Vec<_>>()
        };
        let editor = InputSurface::Editor(0);
        assert_eq!(
            matching_actions(editor, "ctrl-alt-h"),
            ["artstorm::GitHistory"]
        );
        assert_eq!(
            matching_actions(editor, "ctrl-alt-b"),
            ["artstorm::GitBranches"]
        );
        for (key, action) in [
            ("ctrl-alt-v", "artstorm::ManageBranches"),
            ("ctrl-alt-p", "artstorm::PullRequests"),
            ("ctrl-shift-k", "artstorm::GitPush"),
            ("ctrl-t", "artstorm::GitPull"),
        ] {
            assert_eq!(matching_actions(editor, key), [action]);
            assert!(matching_actions(InputSurface::Picker, key).is_empty());
        }
        for (key, action) in [
            ("alt-o", "artstorm::TakeOurs"),
            ("alt-i", "artstorm::TakeTheirs"),
            ("alt-b", "artstorm::TakeBoth"),
        ] {
            assert_eq!(matching_actions(InputSurface::GitList, key), [action]);
            assert!(matching_actions(editor, key).is_empty());
        }
        assert!(matching_actions(InputSurface::Picker, "ctrl-alt-g").is_empty());
        assert!(matching_actions(editor, "ctrl-alt-enter").is_empty());
        assert_eq!(
            matching_actions(InputSurface::GitList, "ctrl-alt-enter"),
            ["artstorm::ApplyHunk"]
        );
        assert_eq!(matching_actions(editor, "ctrl-k"), ["artstorm::OpenCommit"]);
        assert!(matching_actions(InputSurface::Picker, "ctrl-k").is_empty());
        assert!(matching_actions(editor, "ctrl-enter").is_empty());
        assert_eq!(
            matching_actions(InputSurface::GitMessage, "ctrl-enter"),
            ["artstorm::Commit"]
        );
        assert_eq!(
            matching_actions(InputSurface::GitList, "ctrl-alt-a"),
            ["artstorm::Stage"]
        );
        assert!(matching_actions(InputSurface::GitList, "ctrl-alt-u").is_empty());
        assert_eq!(
            matching_actions(InputSurface::GitList, "alt-u"),
            ["artstorm::Unstage"]
        );
        assert!(matching_actions(InputSurface::Picker, "alt-u").is_empty());
        assert_eq!(matching_actions(editor, "alt-s"), ["artstorm::Save"]);
        assert_eq!(matching_actions(editor, "ctrl-shift-u"), ["artstorm::Runs"]);
        assert_eq!(
            matching_actions(editor, "alt-pagedown"),
            ["artstorm::NextRun"]
        );
        assert!(matching_actions(InputSurface::Picker, "alt-pagedown").is_empty());
        assert!(matching_actions(editor, "ctrl-s").is_empty());
        assert!(matching_actions(editor, "ctrl-z").is_empty());
        assert_eq!(
            matching_actions(editor, "ctrl-alt-f"),
            ["artstorm::ToggleFold"]
        );
        assert!(matching_actions(InputSurface::Picker, "ctrl-alt-f").is_empty());
        assert_eq!(
            matching_actions(InputSurface::Picker, "enter"),
            ["artstorm::Enter"]
        );
    }

    #[test]
    fn soft_tabs_use_each_caret_column_and_undo_together() {
        let original = "\tab\nяx";
        let mut document = Document::new(original);
        document.set_selections(
            vec![
                Selection::caret(2).into(),
                Selection::caret(original.len()).into(),
            ],
            0,
        );
        insert_soft_tabs(&mut document, 4);
        assert_eq!(document.snapshot().text(), "\ta   b\nяx  ");
        document.undo();
        assert_eq!(document.snapshot().text(), original);
    }

    #[test]
    fn cursor_moves_between_visible_lines_at_a_fold() {
        let document = Document::new("{\n    hidden();\n}\nnext();");
        let close = document.line_start(2);
        let rows = VisibleRows::new(&[BlockRange {
            open: 0,
            close,
            start_line: 0,
            end_line: 2,
        }]);
        let header_end = Selection::caret(1).into();
        let close_start = Selection::caret(close).into();
        assert_eq!(
            move_cursor(&document, header_end, Motion::Right, false, 1, &rows),
            close_start
        );
        assert_eq!(
            move_cursor(&document, close_start, Motion::Left, false, 1, &rows),
            header_end
        );
        assert_eq!(
            move_cursor(&document, header_end, Motion::Lines(1), false, 1, &rows)
                .selection
                .head,
            close + 1
        );
    }

    #[test]
    fn control_click_adds_a_primary_cursor_only_in_the_editor() {
        let mut event = MouseDownEvent::default();
        assert!(!InputSurface::Editor(0).adds_cursor(&event));
        event.modifiers.control = true;
        assert!(InputSurface::Editor(0).adds_cursor(&event));
        assert!(!InputSurface::Find(FindField::Query).adds_cursor(&event));
        assert!(!InputSurface::Picker.adds_cursor(&event));

        let mut document = Document::new("abcd");
        assert!(multicursor::add_cursor(&mut document, 3, None));
        assert!(!multicursor::add_cursor(&mut document, 0, None));
        assert_eq!(document.selections().entries().len(), 2);
        assert_eq!(document.selection(), Selection::caret(3));
    }

    #[test]
    fn multicursor_shortcuts_never_match_the_search_or_picker_context() {
        let predicate = gpui::KeyBindingContextPredicate::parse("ArtStorm && EditorInput").unwrap();
        for surface in [
            InputSurface::Find(FindField::Query),
            InputSurface::Find(FindField::Replacement),
            InputSurface::Picker,
        ] {
            let context = gpui::KeyContext::parse(surface.key_context()).unwrap();
            assert!(!predicate.eval(&[context]));
        }
        let context = gpui::KeyContext::parse(InputSurface::Editor(0).key_context()).unwrap();
        assert!(predicate.eval(&[context]));
    }

    #[test]
    fn palette_filters_by_name_and_current_context() {
        let empty = CommandContext::default();
        assert!(palette_commands(&empty, "  ОТКРЫТЬ ФАЙЛ ").any(|entry| {
            matches!(entry.command, Command::OpenFile)
                && entry.shortcut(&Keymap::default()) == "Ctrl+O"
        }));
        assert_eq!(palette_commands(&empty, "поиск").count(), 0);
        assert_eq!(palette_commands(&empty, "git").count(), 0);

        let file = CommandContext {
            file: true,
            ..CommandContext::default()
        };
        assert_eq!(palette_commands(&file, "ПОИСК ФАЙЛЕ").count(), 2);
        assert_eq!(palette_commands(&file, "формат").count(), 0);
        assert_eq!(palette_commands(&file, "символ").count(), 0);

        let rust = CommandContext {
            language: Some(Language::Rust),
            server: true,
            formatting: true,
            ..file
        };
        assert!(palette_commands(&rust, "ФОРМАТ").any(|entry| {
            matches!(entry.command, Command::Format)
                && entry.shortcut(&Keymap::default()) == "Ctrl+Shift+I"
        }));
        assert!(palette_commands(&rust, "символ").any(|entry| {
            matches!(entry.command, Command::FindSymbol)
                && entry.shortcut(&Keymap::default()) == "Ctrl+R"
        }));

        let project = CommandContext {
            project: true,
            ..CommandContext::default()
        };
        assert!(palette_commands(&project, "git").any(|entry| {
            matches!(entry.command, Command::Git)
                && entry.shortcut(&Keymap::default()) == "Ctrl+Shift+G"
        }));
        assert!(palette_commands(&project, "поиск проекте").any(|entry| {
            matches!(entry.command, Command::FindText)
                && entry.shortcut(&Keymap::default()) == "Ctrl+Shift+F"
        }));
        assert_eq!(palette_commands(&project, "поиск файле").count(), 0);
        assert!(
            palette_commands(&project, "с покрытием")
                .any(|entry| entry.command == Command::RunTestsWithCoverage)
        );
        assert_eq!(palette_commands(&project, "подсветку покрытия").count(), 0);
        let covered = CommandContext {
            coverage: true,
            ..project
        };
        assert!(
            palette_commands(&covered, "подсветку покрытия")
                .any(|entry| entry.command == Command::ToggleCoverage)
        );
    }

    #[test]
    fn palette_formats_special_shortcut_keys() {
        let context = CommandContext {
            file: true,
            language: Some(Language::Rust),
            server: true,
            formatting: true,
            references: true,
            rename: true,
            project: true,
            split: true,
            ..Default::default()
        };
        for (query, expected) in [
            ("уменьшить", "Ctrl+-"),
            ("увеличить", "Ctrl+="),
            ("обновить", "F5"),
            ("следующая вкладка", "Ctrl+Tab"),
            ("дополнения", "Ctrl+Space"),
            ("найти использования", "Shift+F12"),
            ("переименовать символ", "F2"),
            ("разделить вниз", "Ctrl+Shift+F2"),
            ("объединить области", "Ctrl+Shift+F3"),
        ] {
            let entry = palette_commands(&context, query).next().unwrap();
            assert_eq!(entry.shortcut(&Keymap::default()), expected);
        }
    }

    #[test]
    fn palette_offers_pane_commands_for_the_current_layout() {
        let single = CommandContext::default();
        assert_eq!(palette_commands(&single, "разделить редактор").count(), 2);
        assert_eq!(palette_commands(&single, "объединить области").count(), 0);
        let split = CommandContext {
            split: true,
            ..single
        };
        assert_eq!(palette_commands(&split, "объединить области").count(), 1);
        assert_eq!(palette_commands(&split, "переключить область").count(), 1);
    }
}

pub(crate) fn code_font() -> &'static str {
    if cfg!(windows) {
        "Consolas"
    } else {
        "DejaVu Sans Mono"
    }
}

fn tab_spaces(column: usize, width: usize) -> usize {
    width - column % width
}

fn insert_soft_tabs(document: &mut Document, tab_width: usize) {
    let widths: Vec<_> = document
        .selections()
        .entries()
        .iter()
        .map(|cursor| {
            let start = cursor.selection.range().start;
            let line = document.line_start(document.line_at(start));
            let column = document.slice(line..start).chars().fold(0, |column, ch| {
                if ch == '\t' {
                    column + tab_spaces(column, tab_width)
                } else {
                    column + 1
                }
            });
            tab_spaces(column, tab_width)
        })
        .collect();
    let spaces = " ".repeat(tab_width);
    document.replace_selections(|index| &spaces[..widths[index]]);
}

fn expand_tabs(text: &str, tab_width: usize) -> (String, Vec<(usize, usize)>) {
    let mut display = String::with_capacity(text.len());
    let mut tabs = Vec::new();
    let mut column = 0;
    for (source, ch) in text.char_indices() {
        if ch == '\t' {
            let width = tab_spaces(column, tab_width);
            display.extend(std::iter::repeat_n(' ', width));
            tabs.push((source, width));
            column += width;
        } else {
            display.push(ch);
            column += 1;
        }
    }
    (display, tabs)
}

fn display_offset(tabs: &[(usize, usize)], offset: usize) -> usize {
    offset
        + tabs
            .iter()
            .take_while(|(byte, _)| *byte < offset)
            .map(|(_, width)| width - 1)
            .sum::<usize>()
}

fn run(len: usize, font: &Font, color: Hsla) -> TextRun {
    TextRun {
        len,
        font: font.clone(),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    }
}

fn text_runs(
    display: &str,
    tabs: &[(usize, usize)],
    line: Range<usize>,
    highlights: &[Highlight],
    font: &Font,
    theme: Palette,
) -> Vec<TextRun> {
    let spans = highlights
        .iter()
        .take_while(|span| span.range.start < line.end)
        .filter(|span| span.range.end > line.start)
        .collect::<Vec<_>>();
    if spans.is_empty() {
        return vec![run(display.len(), font, theme.text)];
    }
    let mut points = vec![(0, false, usize::MAX), (display.len(), false, usize::MAX)];
    for (index, highlight) in spans.iter().enumerate() {
        let start = display_offset(tabs, highlight.range.start.max(line.start) - line.start);
        let end = display_offset(tabs, highlight.range.end.min(line.end) - line.start);
        if start < end {
            points.push((start, true, index));
            points.push((end, false, index));
        }
    }
    points.sort_unstable();
    let mut runs = Vec::new();
    let mut active = std::collections::BTreeSet::new();
    let mut prev = 0;
    for (position, start, span) in points {
        if position > prev {
            let color = active
                .iter()
                .next_back()
                .map_or(theme.text, |&index: &usize| theme.syntax(spans[index].kind));
            runs.push(run(position - prev, font, color));
            prev = position;
        }
        if start {
            active.insert(span);
        } else {
            active.remove(&span);
        }
    }
    runs
}

fn paint_layout(
    layout: &EditorLayout,
    theme: Palette,
    focused: bool,
    window: &mut Window,
    cx: &mut App,
) {
    for row in &layout.rows {
        let origin = layout.origin(row);
        if let Some(state) = row.coverage {
            // Reserve no extra space and keep the breakpoint hit area clear.
            let segments = match state {
                crate::testing::CoverageLine::Covered => 1,
                crate::testing::CoverageLine::Partial => 2,
                crate::testing::CoverageLine::Missed => 3,
            };
            let step = layout.row_height / segments as f32;
            for index in 0..segments {
                let marker = Bounds::new(
                    point(layout.bounds.left(), origin.y + step * index as f32),
                    size(px(3.), if segments == 1 { step } else { step - px(2.) }),
                );
                window.paint_quad(fill(marker, state.color(theme)));
            }
        }
        if let Some(verified) = row.breakpoint {
            let dot = Bounds::new(
                point(
                    layout.bounds.left() + px(4.),
                    origin.y + (layout.row_height - px(9.)) / 2.,
                ),
                size(px(9.), px(9.)),
            );
            window.paint_quad(fill(dot, theme.error).corner_radii(px(5.)));
            if !verified {
                let center = Bounds::new(dot.origin + point(px(2.), px(2.)), size(px(5.), px(5.)));
                window.paint_quad(fill(center, theme.current_line).corner_radii(px(3.)));
            }
        }
        if let Some(number) = &row.number {
            let at = point(layout.run_left - px(4.) - number.width, origin.y);
            let _ = number.paint(at, layout.row_height, TextAlign::Left, None, window, cx);
        }
        if let Some(fold) = &row.fold {
            let at = point(layout.fold_left, origin.y);
            let _ = fold
                .arrow
                .paint(at, layout.row_height, TextAlign::Left, None, window, cx);
        }
        if let Some(button) = &row.run_button {
            let at = point(layout.run_left, origin.y);
            let _ = button
                .icon
                .paint(at, layout.row_height, TextAlign::Left, None, window, cx);
        }
    }
    let left = layout.text_left - px(3.);
    let clip = Bounds::new(
        point(left, layout.bounds.top()),
        size(
            (layout.bounds.right() - left).max(px(0.0)),
            layout.bounds.size.height,
        ),
    );
    window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
        for row in &layout.rows {
            let origin = layout.origin(row);
            let paused = Some(row.line + 1) == layout.paused_line;
            let line_bounds = Bounds::new(
                point(left, origin.y),
                size(clip.size.width, layout.row_height),
            );
            if paused || (row.line == layout.primary_line && layout.tab_id.is_some()) {
                window.paint_quad(fill(
                    line_bounds,
                    if paused {
                        theme.find_match
                    } else {
                        theme.current_line
                    },
                ));
            }
            if !paused && let Some(state) = row.coverage {
                let mut tint = state.color(theme);
                tint.a = 0.09;
                window.paint_quad(fill(line_bounds, tint));
            }
            for &(a, b) in &row.selections {
                let bounds = Bounds::new(
                    point(origin.x + a.min(b), origin.y),
                    size((b - a).abs(), layout.row_height),
                );
                window.paint_quad(fill(bounds, theme.selection));
            }
            for &(a, b, active) in &row.matches {
                let bounds = Bounds::new(
                    point(origin.x + a.min(b), origin.y),
                    size((b - a).abs().max(px(1.0)), layout.row_height),
                );
                window.paint_quad(fill(
                    bounds,
                    if active {
                        theme.find_current
                    } else {
                        theme.find_match
                    },
                ));
            }
            let _ = row
                .shaped
                .paint(origin, layout.row_height, TextAlign::Left, None, window, cx);
            if let Some(ellipsis) = row.fold.as_ref().and_then(|fold| fold.ellipsis.as_ref()) {
                let at = point(origin.x + row.shaped.width, origin.y);
                let _ = ellipsis.paint(at, layout.row_height, TextAlign::Left, None, window, cx);
            }
            for &(a, b, color) in &row.marks {
                let bounds = Bounds::new(
                    point(origin.x + a.min(b), origin.y + layout.row_height - px(3.0)),
                    size((b - a).abs().max(px(3.0)), px(1.5)),
                );
                window.paint_quad(fill(bounds, color));
            }
            if focused || layout.tab_id.is_some() {
                let color = if focused { theme.accent } else { theme.muted };
                for &x in &row.carets {
                    let bounds = Bounds::new(
                        point(origin.x + x, origin.y + px(3.0)),
                        size(px(1.5), layout.row_height - px(6.0)),
                    );
                    window.paint_quad(fill(bounds, color));
                }
            }
        }
    });
}

impl EntityInputHandler for ArtStorm {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let document = self.input()?;
        let range = document.byte_range(range);
        *actual = Some(document.utf16_range(range.clone()));
        Some(document.slice(range))
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let document = self.input()?;
        let selection = document.selection();
        Some(UTF16Selection {
            range: document.utf16_range(selection.range()),
            reversed: selection.head < selection.anchor,
        })
    }

    fn set_selected_text_range(
        &mut self,
        range: Range<usize>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(document) = self.input_mut() {
            let range = document.byte_range(range);
            let set = document.selections();
            let index = set.primary_index();
            let mut entries = set.entries().to_vec();
            entries[index] = Selection {
                anchor: range.start,
                head: range.end,
            }
            .into();
            document.set_selections(entries, index);
            self.input_selection_changed(cx);
        }
    }

    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        self.input()
            .map(|document| document.utf16_at(document.len()))
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        let document = self.input()?;
        document
            .marked_range()
            .map(|range| document.utf16_range(range))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_input_composition(window, cx);
    }

    fn paste(&mut self, item: ClipboardItem, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = item.text() {
            self.paste_text(&text, window, cx);
        }
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = self.input_text(text);
        // Windows can signal an empty composition before any text has been marked.
        if range.is_none()
            && text.is_empty()
            && self
                .input()
                .is_none_or(|document| document.marked_range().is_none())
        {
            return;
        }
        self.dismiss_context_menu(cx);
        self.start_input_trace();
        if let Some(document) = self.input_mut() {
            let range = range.map(|range| document.byte_range(range));
            let marked = document.marked_range();
            if marked.is_some() && (range.is_none() || range == marked) {
                document.confirm_composition(&text);
            } else if let Some(range) = range {
                document.replace_at_primary(range, &text);
            } else {
                document.replace_selections(|_| &text);
            }
            self.input_changed(window, cx);
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_context_menu(cx);
        let text = self.input_text(text);
        if let Some(document) = self.input_mut() {
            let range = range
                .map(|range| document.byte_range(range))
                .or_else(|| document.marked_range())
                .unwrap_or_else(|| document.selection().range());
            document.update_composition(range, &text, selected);
            self.input_changed(window, cx);
        }
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let document = self.input()?;
        self.valid_layout()?
            .bounds_for(document, document.byte_range(range))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        self.valid_layout()?
            .index_at(point)
            .map(|byte| self.input().unwrap().utf16_at(byte))
    }
}

impl ArtStorm {
    fn start_input_trace(&mut self) {
        if self.trace_input
            && matches!(self.input_surface(), InputSurface::Editor(_))
            && let Some(id) = self.tab().map(|tab| tab.id)
        {
            self.edit_started
                .get_or_insert((id, std::time::Instant::now()));
        }
    }

    fn paste_text(&mut self, text: &str, window: &Window, cx: &mut Context<Self>) {
        self.finish_input_composition(window, cx);
        self.start_input_trace();
        let text = self.input_text(text);
        if let Some(document) = self.input_mut() {
            multicursor::paste(document, &text);
            self.input_changed(window, cx);
        }
    }
    fn input_text<'a>(&self, text: &'a str) -> std::borrow::Cow<'a, str> {
        let text = normalize(text);
        match self.input_surface() {
            InputSurface::GitMessage
                if self.git.as_ref().is_some_and(|p| p.branches.is_some())
                    && text.contains(['\n', '\t']) =>
            {
                text.replace(['\n', '\t'], " ").into()
            }
            InputSurface::Picker if text.contains(['\n', '\t']) => {
                text.replace(['\n', '\t'], " ").into()
            }
            InputSurface::Find(_) if text.contains('\n') => text.replace('\n', " ").into(),
            _ => text,
        }
    }
}
