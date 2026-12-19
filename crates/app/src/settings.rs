use std::{
    collections::{BTreeMap, HashMap},
    env, fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, ensure};
use gpui::{Context, Keystroke, Window};
use serde::{Deserialize, Serialize};

use crate::{ArtStorm, editor::DEFAULT_BINDINGS};

pub(crate) const MAX_CONFIG_BYTES: u64 = 64 * 1024;
const DEFAULT_TAB_WIDTH: usize = 4;

pub(crate) fn state_dir() -> Result<PathBuf> {
    let absolute = |name| {
        env::var_os(name)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    let dir = if cfg!(windows) {
        absolute("LOCALAPPDATA").map(|dir| dir.join("ArtStorm"))
    } else {
        absolute("XDG_STATE_HOME")
            .or_else(|| absolute("HOME").map(|home| home.join(".local/state")))
            .map(|dir| dir.join("artstorm"))
    };
    dir.context("Не удалось определить папку состояния ArtStorm")
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum IndentStyle {
    Tabs,
    Spaces,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct ProjectSettings {
    pub tab_width: usize,
    indent_style: Option<IndentStyle>,
    pub auto_indent: bool,
}

impl Default for ProjectSettings {
    fn default() -> Self {
        Self {
            tab_width: DEFAULT_TAB_WIDTH,
            indent_style: None,
            auto_indent: true,
        }
    }
}

impl ProjectSettings {
    fn path(root: &Path) -> PathBuf {
        root.join(".artstorm").join("settings.json")
    }

    pub fn load(root: &Path) -> Result<Self> {
        let path = Self::path(root);
        let settings: Self = read_config(&path)?;
        ensure!(
            (1..=16).contains(&settings.tab_width),
            "{}: tab_width должен быть от 1 до 16",
            path.display()
        );
        Ok(settings)
    }

    pub fn soft_tabs(self) -> bool {
        matches!(self.indent_style, Some(IndentStyle::Spaces))
    }

    pub fn format_with_spaces(self) -> bool {
        !matches!(self.indent_style, Some(IndentStyle::Tabs))
    }
}

#[derive(Default, Deserialize)]
#[serde(transparent)]
pub(crate) struct Keymap(BTreeMap<String, Vec<String>>);

impl Keymap {
    fn path() -> Result<PathBuf> {
        let directory = if cfg!(windows) {
            env::var_os("APPDATA").map(PathBuf::from)
        } else {
            env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        };
        Ok(directory
            .filter(|path| path.is_absolute())
            .context("Не удалось определить папку пользовательских настроек")?
            .join(if cfg!(windows) {
                "ArtStorm"
            } else {
                "artstorm"
            })
            .join("keymap.json"))
    }

    pub fn load() -> Result<Self> {
        let path = Self::path()?;
        let keymap: Self = read_config(&path)?;
        keymap
            .validate()
            .with_context(|| path.display().to_string())?;
        Ok(keymap)
    }

    fn template() -> BTreeMap<&'static str, &'static [&'static str]> {
        DEFAULT_BINDINGS
            .iter()
            .filter(|entry| entry.configurable)
            .map(|entry| (entry.id, entry.keys))
            .collect()
    }

    pub fn keys<'a>(&'a self, id: &str, defaults: &'a [&'a str]) -> impl Iterator<Item = &'a str> {
        let overrides = self.0.get(id);
        overrides.into_iter().flatten().map(String::as_str).chain(
            defaults
                .iter()
                .copied()
                .filter(move |_| overrides.is_none()),
        )
    }

    fn validate(&self) -> Result<()> {
        for id in self.0.keys() {
            ensure!(
                DEFAULT_BINDINGS
                    .iter()
                    .any(|entry| entry.id == id && entry.configurable),
                "Неизвестная или недоступная для переназначения команда «{id}»"
            );
        }
        let mut assigned = HashMap::new();
        for entry in DEFAULT_BINDINGS {
            for key in self.keys(entry.id, entry.keys) {
                let stroke = Keystroke::parse(key)
                    .map_err(|_| anyhow::anyhow!("{}: неверное сочетание «{key}»", entry.id))?;
                if self.0.contains_key(entry.id) {
                    ensure!(
                        valid_shortcut(key, &stroke),
                        "{}: неверное сочетание «{key}»",
                        entry.id
                    );
                }
                if let Some(other) = assigned.insert(stroke, entry.id) {
                    anyhow::bail!(
                        "Сочетание «{key}» повторяется у команд {other} и {}",
                        entry.id
                    );
                }
            }
        }
        Ok(())
    }

    pub fn shortcut(&self, id: &str) -> String {
        DEFAULT_BINDINGS
            .iter()
            .find(|entry| entry.id == id)
            .and_then(|entry| self.keys(id, entry.keys).next())
            .and_then(|key| Keystroke::parse(key).ok())
            .map_or_else(String::new, |stroke| {
                let mut label = String::new();
                for (active, modifier) in [
                    (stroke.modifiers.control, "Ctrl+"),
                    (stroke.modifiers.alt, "Alt+"),
                    (stroke.modifiers.shift, "Shift+"),
                    (stroke.modifiers.platform, "Super+"),
                    (stroke.modifiers.function, "Fn+"),
                ] {
                    if active {
                        label.push_str(modifier);
                    }
                }
                let mut key = stroke.key.chars();
                if let Some(initial) = key.next() {
                    label.push(initial.to_ascii_uppercase());
                    label.push_str(key.as_str());
                }
                label
            })
    }
}

fn valid_shortcut(key: &str, stroke: &Keystroke) -> bool {
    if key.contains(char::is_whitespace) || stroke.key_char.is_some() {
        return false;
    }
    let name = stroke.key.as_str();
    if name == "-"
        && !(key == "-"
            || key.strip_suffix("--").is_some_and(|mods| {
                Keystroke::parse(&format!("{mods}-space")).is_ok_and(|spaced| {
                    spaced.key == "space" && spaced.modifiers == stroke.modifiers
                })
            }))
    {
        return false;
    }
    let function_key = name.strip_prefix('f').is_some_and(|number| {
        !number.starts_with('0')
            && number.bytes().all(|digit| digit.is_ascii_digit())
            && matches!(number.parse::<u8>(), Ok(1..=24))
    });
    let printable = name.len() == 1 && name.as_bytes()[0].is_ascii_graphic();
    let named = matches!(
        name,
        "backspace"
            | "delete"
            | "down"
            | "end"
            | "enter"
            | "escape"
            | "home"
            | "insert"
            | "left"
            | "pagedown"
            | "pageup"
            | "right"
            | "space"
            | "tab"
            | "up"
    );
    function_key
        || ((printable || named)
            && (stroke.modifiers.control
                || stroke.modifiers.alt
                || stroke.modifiers.platform
                || (named && name != "space") && stroke.modifiers.shift))
}

pub(crate) fn read_config<T: Default + for<'a> Deserialize<'a>>(path: &Path) -> Result<T> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(T::default()),
        Err(error) => return Err(error).with_context(|| path.display().to_string()),
    };
    let mut bytes = Vec::new();
    file.take(MAX_CONFIG_BYTES + 1)
        .read_to_end(&mut bytes)
        .with_context(|| path.display().to_string())?;
    ensure!(
        bytes.len() as u64 <= MAX_CONFIG_BYTES,
        "{}: размер файла превышает 64 КиБ",
        path.display()
    );
    let json = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    serde_json::from_slice(json).with_context(|| path.display().to_string())
}

fn open_or_create(path: &Path, template: &impl Serialize) -> Result<PathBuf> {
    if !path.try_exists()? {
        let directory = path
            .parent()
            .context("У файла настроек нет родительской папки")?;
        fs::create_dir_all(directory)?;
        let mut file = tempfile::NamedTempFile::new_in(directory)?;
        serde_json::to_writer_pretty(&mut file, template)?;
        file.write_all(b"\n")?;
        match file.persist_noclobber(path) {
            Ok(_) => {}
            Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(editor_workspace::dunce_path(path)?)
}

impl ArtStorm {
    pub(crate) fn settings_for(&self, tab: &crate::Buffer) -> ProjectSettings {
        if self
            .root
            .as_ref()
            .is_some_and(|root| tab.file.path.starts_with(root))
        {
            self.project_settings
        } else {
            ProjectSettings::default()
        }
    }

    pub(crate) fn open_settings_file(
        &mut self,
        project: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let root = self.root.clone();
        if project && root.is_none() {
            return;
        }
        let pane = self.active_pane;
        let editor = self.active_pane_mut();
        editor.open_generation += 1;
        let generation = editor.open_generation;
        let project_root = if project { root } else { None };
        let task = cx.background_executor().spawn(async move {
            if let Some(root) = project_root {
                open_or_create(&ProjectSettings::path(&root), &ProjectSettings::default())
            } else {
                open_or_create(&Keymap::path()?, &Keymap::template())
            }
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
                    Ok(path) => view.open_file_in(pane, path, None, window, cx),
                    Err(error) => view.report(format!("Настройки: {error:#}"), cx),
                }
            });
        })
        .detach();
    }

    pub(crate) fn update_project_settings(&mut self, result: Result<ProjectSettings>) {
        match result {
            Ok(settings) => {
                self.project_settings = settings;
                self.project_settings_error = None;
            }
            Err(error) => self.project_settings_error = Some(format!("{error:#}")),
        }
    }

    pub(crate) fn reload_settings(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.update_run_configurations(None, window, cx);
        let root = self.root.clone();
        let generation = self.project_settings_generation;
        let task = cx
            .background_executor()
            .spawn(async move { (Keymap::load(), root.as_deref().map(ProjectSettings::load)) });
        self.settings_reload = Some(cx.spawn_in(window, async move |view, cx| {
            let (keymap, project) = task.await;
            let _ = view.update_in(cx, |view, _, cx| {
                match keymap {
                    Ok(keymap) => {
                        crate::editor::bind_keys(&keymap, cx);
                        view.keymap = keymap;
                        view.keymap_error = None;
                    }
                    Err(error) => view.keymap_error = Some(format!("{error:#}")),
                }
                if view.project_settings_generation == generation
                    && let Some(project) = project
                {
                    view.update_project_settings(project);
                }
                let message =
                    if view.keymap_error.is_some() || view.project_settings_error.is_some() {
                        "Проверьте файлы настроек"
                    } else {
                        "Настройки перечитаны"
                    };
                view.report(message, cx);
            });
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keymap(json: &str) -> Keymap {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn created_keymap_round_trips_without_overwriting_custom_bindings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config/keymap.json");
        open_or_create(&path, &Keymap::template()).unwrap();
        let template: Keymap = read_config(&path).unwrap();
        template.validate().unwrap();
        assert_eq!(template.shortcut("Save"), "Ctrl+S");
        assert_eq!(template.shortcut("ZoomOut"), "Ctrl+-");
        fs::write(&path, r#"{"Save":["alt-shift-s", "ctrl-alt-s"],"Undo":[]}"#).unwrap();
        open_or_create(&path, &Keymap::template()).unwrap();
        let changed: Keymap = read_config(&path).unwrap();
        changed.validate().unwrap();
        assert_eq!(changed.shortcut("Save"), "Alt+Shift+S");
        assert_eq!(changed.shortcut("Undo"), "");
        assert_eq!(changed.shortcut("OpenFile"), "Ctrl+O");
        assert_eq!(
            changed.keys("Save", &["ctrl-s"]).collect::<Vec<_>>(),
            ["alt-shift-s", "ctrl-alt-s"]
        );
    }

    #[test]
    fn keymap_validates_the_resulting_bindings_including_defaults_and_reserved_keys() {
        for json in [
            r#"{"Save":["CTRL-o"]}"#,
            r#"{"Save":["ctrl-home"]}"#,
            r#"{"Save":["ctrl-alt-s","alt-ctrl-s"]}"#,
            r#"{"Save":["ctrl-a-"]}"#,
            r#"{"Save":["ctrl-bogus"]}"#,
            r#"{"Save":["ctrl-k ctrl-s"]}"#,
            r#"{"Save":["shift-x"]}"#,
            r#"{"Enter":["ctrl-alt-e"]}"#,
            r#"{"MissingCommand":[]}"#,
        ] {
            assert!(keymap(json).validate().is_err(), "{json}");
        }
        let swapped = keymap(r#"{"Save":["ctrl-o"],"OpenFile":["ctrl-s"]}"#);
        swapped.validate().unwrap();
        assert_eq!(swapped.shortcut("Save"), "Ctrl+O");
    }

    #[test]
    fn project_settings_default_and_validate_independently_for_each_root() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let path = ProjectSettings::path(first.path());
        open_or_create(&path, &ProjectSettings::default()).unwrap();
        fs::write(
            &path,
            b"\xef\xbb\xbf{\"tab_width\":2,\"indent_style\":\"spaces\",\"auto_indent\":false}",
        )
        .unwrap();
        let settings = ProjectSettings::load(first.path()).unwrap();
        assert_eq!(settings.tab_width, 2);
        assert!(settings.soft_tabs());
        assert!(settings.format_with_spaces());
        assert!(!settings.auto_indent);

        fs::write(&path, r#"{"tab_width":0}"#).unwrap();
        assert!(ProjectSettings::load(first.path()).is_err());
        let defaults = ProjectSettings::load(second.path()).unwrap();
        assert_eq!(defaults.tab_width, 4);
        assert!(!defaults.soft_tabs());
        assert!(defaults.format_with_spaces());
        assert!(defaults.auto_indent);

        fs::write(&path, r#"{"indent_style":"tabs"}"#).unwrap();
        assert!(
            !ProjectSettings::load(first.path())
                .unwrap()
                .format_with_spaces()
        );
    }
}
