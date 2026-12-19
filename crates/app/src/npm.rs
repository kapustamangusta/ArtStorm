use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use editor_workspace::package_manifests;
use gpui::{Context, Window};
use serde::Deserialize;
use serde_json::{Value, value::RawValue};

use crate::{ArtStorm, Buffer, Picker, PickerResult};

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Script {
    pub name: String,
    pub directory: PathBuf,
    pub package: String,
    pub args: Vec<String>,
    pub environment: crate::run_config::RunEnvironment,
}

impl Script {
    pub fn npm_args(&self) -> impl Iterator<Item = &str> {
        ["run", "--", self.name.as_str()]
            .into_iter()
            .chain(self.args.iter().map(String::as_str))
    }
}

fn valid_script_name(name: &str) -> bool {
    !name.is_empty() && !name.contains('\0')
}

fn package_path(directory: &Path, root: Option<&Path>) -> String {
    let path = root
        .and_then(|root| directory.strip_prefix(root).ok())
        .unwrap_or(directory);
    if path.as_os_str().is_empty() {
        ".".into()
    } else {
        path.display().to_string()
    }
}

#[derive(Default)]
pub(crate) struct Scripts {
    pub(crate) entries: Vec<Script>,
    pub unreadable: usize,
}

impl Scripts {
    fn discover(root: &Path, cancelled: impl Fn() -> bool) -> Self {
        let mut scripts = Self::default();
        for manifest in package_manifests(root, &cancelled) {
            if cancelled() {
                break;
            }
            let package = fs::read(&manifest).ok().and_then(|bytes| {
                serde_json::from_slice::<Value>(
                    bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes),
                )
                .ok()
            });
            let Some(package) = package.filter(Value::is_object) else {
                scripts.unreadable += 1;
                continue;
            };
            let Some(commands) = package.get("scripts").and_then(Value::as_object) else {
                continue;
            };
            let directory = manifest.parent().unwrap();
            let path = package_path(directory, Some(root));
            let package = match package.get("name").and_then(Value::as_str) {
                Some(name) if !name.is_empty() => format!("{name} · {path}"),
                _ => path,
            };
            scripts
                .entries
                .extend(commands.iter().filter_map(|(name, command)| {
                    (valid_script_name(name) && command.is_string()).then(|| Script {
                        name: name.clone(),
                        directory: directory.to_owned(),
                        package: package.clone(),
                        args: Vec::new(),
                        environment: Default::default(),
                    })
                }));
        }
        scripts
            .entries
            .sort_unstable_by(|a, b| a.directory.cmp(&b.directory).then(a.name.cmp(&b.name)));
        scripts
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[derive(Deserialize)]
struct Manifest<'a> {
    #[serde(borrow)]
    scripts: Option<&'a RawValue>,
}

fn script_locations(text: &str) -> Option<Vec<(usize, String)>> {
    let manifest =
        serde_json::from_str::<Manifest>(text.strip_prefix('\u{feff}').unwrap_or(text)).ok()?;
    let mut remaining = manifest.scripts?.get().strip_prefix('{')?.trim_start();
    let mut scripts = HashMap::new();
    while !remaining.starts_with('}') {
        // RawValue borrows the original manifest, so the subslice gives the key's byte offset.
        let offset = remaining.as_ptr() as usize - text.as_ptr() as usize;
        let mut key = serde_json::Deserializer::from_str(remaining).into_iter::<String>();
        let name = key.next()?.ok()?;
        remaining = remaining[key.byte_offset()..]
            .trim_start()
            .strip_prefix(':')?
            .trim_start();
        let mut value = serde_json::Deserializer::from_str(remaining).into_iter::<&RawValue>();
        let command = value.next()?.ok()?;
        if command.get().starts_with('"') && valid_script_name(&name) {
            scripts.insert(name, offset);
        } else {
            scripts.remove(&name);
        }
        remaining = remaining[value.byte_offset()..].trim_start();
        let Some(rest) = remaining.strip_prefix(',') else {
            break;
        };
        remaining = rest.trim_start();
    }
    let mut scripts: Vec<_> = scripts
        .into_iter()
        .map(|(name, offset)| (offset, name))
        .collect();
    scripts.sort_unstable_by_key(|(offset, _)| *offset);
    Some(scripts)
}

impl Buffer {
    pub(crate) fn analyze_npm_gutter(&mut self, window: &Window, cx: &mut Context<ArtStorm>) {
        let id = self.id;
        let snapshot = self.file.document.snapshot();
        let executor = cx.background_executor().clone();
        self.analysis = Some(cx.spawn_in(window, async move |view, cx| {
            executor.timer(Duration::from_millis(65)).await;
            let version = snapshot.version;
            let scripts = executor
                .spawn(async move { script_locations(&snapshot.text()).unwrap_or_default() })
                .await;
            let _ = view.update_in(cx, |view, _, cx| {
                if let Some(tab) = view.buffer_mut(id)
                    && tab.file.document.version() == version
                {
                    tab.npm_gutter = Some((version, scripts));
                    cx.notify();
                }
            });
        }));
    }
}

impl Picker {
    pub(crate) fn filter_npm_scripts(&mut self) {
        let previous = match self.results.get(self.selected) {
            Some(PickerResult::NpmScript(script)) => Some(script.clone()),
            _ => None,
        };
        let query = self.query.snapshot().text().to_lowercase();
        self.results = self
            .npm_scripts
            .entries
            .iter()
            .filter(|script| {
                let name = script.name.to_lowercase();
                let package = script.package.to_lowercase();
                query
                    .split_whitespace()
                    .all(|word| name.contains(word) || package.contains(word))
            })
            .cloned()
            .map(PickerResult::NpmScript)
            .collect();
        self.selected = previous
            .and_then(|previous| {
                self.results.iter().position(|result| {
                matches!(result, PickerResult::NpmScript(script) if *script == previous)
            })
            })
            .unwrap_or(0);
    }
}

impl ArtStorm {
    pub(crate) fn run_npm_from_manifest(
        &mut self,
        id: u64,
        version: u64,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.buffer(id) else { return };
        if tab.file.document.version() != version {
            return;
        }
        let Some(directory) = tab.file.path.parent().map(Path::to_owned) else {
            return;
        };
        let root = self.root.clone();
        let script = Script {
            name,
            package: package_path(&directory, root.as_deref()),
            directory,
            args: Vec::new(),
            environment: Default::default(),
        };
        if tab.saving {
            self.report("Дождитесь сохранения package.json", cx);
        } else if let Some(save) = self.save_tab_task(id, window, cx) {
            cx.spawn_in(window, async move |view, cx| {
                if save.await {
                    let _ = view.update_in(cx, |view, window, cx| {
                        if view.root == root
                            && view
                                .buffer(id)
                                .is_some_and(|tab| tab.file.document.version() == version)
                        {
                            view.run_npm_script(script, window, cx);
                        }
                    });
                }
            })
            .detach();
        } else {
            self.run_npm_script(script, window, cx);
        }
    }

    pub(crate) fn load_npm_scripts(&mut self, window: &Window, cx: &mut Context<Self>) {
        let (Some(root), Some(picker)) = (self.root.clone(), &mut self.picker) else {
            return;
        };
        let token = Arc::downgrade(&picker.search_token);
        let scan_token = token.clone();
        let scan = cx
            .background_executor()
            .spawn(async move { Scripts::discover(&root, || scan_token.strong_count() == 0) });
        picker.task = Some(cx.spawn_in(window, async move |view, cx| {
            let scripts = scan.await;
            let _ = view.update_in(cx, |view, window, cx| {
                if token.strong_count() > 0
                    && let Some(picker) = &mut view.picker
                {
                    picker.npm_scripts = scripts;
                    picker.task = None;
                    view.search_picker(window, cx);
                    cx.notify();
                }
            });
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gutter_targets_script_keys_even_with_escaped_names_and_multiline_values() {
        let text = r#"{
  "other": {"scripts": {"nested": "skip"}},
  "scripts": {
    "dev\u003afast":
      "node dev.js",
    "bad": {"fake": "skip"},
    "build": "node build.js", "test": "node test.js"
  }
}"#;
        let scripts = script_locations(text).unwrap();
        let at = |key| text.find(key).unwrap();
        assert_eq!(
            scripts,
            [
                (at("\"dev\\u003afast\""), "dev:fast".into()),
                (at("\"build\""), "build".into()),
                (at("\"test\""), "test".into()),
            ]
        );
    }

    #[test]
    fn discovers_distinct_packages_from_disk_and_skips_dependencies() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        for folder in ["", "packages/web app", "node_modules/vendor"] {
            let directory = root.join(folder);
            fs::create_dir_all(&directory).unwrap();
            fs::write(
                directory.join("package.json"),
                r#"{"scripts":{"dev":"node dev.cjs"}}"#,
            )
            .unwrap();
        }
        let web = root.join("packages/web app");
        let found = Scripts::discover(root, || false);
        assert_eq!(found.entries.len(), 2);
        assert_eq!(found.entries[0].directory, root);
        assert_eq!(found.entries[1].directory, web);
        assert_eq!(found.entries[0].name, found.entries[1].name);
        fs::write(
            web.join("package.json"),
            r#"{"scripts":{"build":"node build.cjs"}}"#,
        )
        .unwrap();
        assert_eq!(Scripts::discover(root, || false).entries[1].name, "build");
    }
}
