mod environment;
mod form;
mod local_form;
pub(crate) use environment::RunEnvironment;
pub(crate) use form::NodeForm;
pub(crate) use local_form::LocalForm;

use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::Write as _,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, ensure};
use gpui::{Context, Window};
use serde::{Deserialize, Serialize};

use crate::{ArtStorm, PickerMode, PickerResult, npm::Script, settings};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NpmConfiguration {
    pub name: String,
    pub package: String,
    pub script: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
}

impl NpmConfiguration {
    pub fn from_script(root: &Path, script: Script) -> Result<Self> {
        let package = script
            .directory
            .strip_prefix(root)?
            .iter()
            .map(|part| part.to_str().context("Путь к пакету должен быть в UTF-8"))
            .collect::<Result<Vec<_>>>()?
            .join("/");
        let (name, package) = if package.is_empty() {
            (script.name.clone(), ".".into())
        } else {
            (format!("{} · {package}", script.name), package)
        };
        Ok(Self {
            name,
            package,
            script: script.name,
            env: BTreeMap::new(),
            args: script.args,
        })
    }

    fn validate(&self) -> Result<()> {
        validate_name(&self.name)?;
        ensure!(
            !self.script.is_empty() && !self.script.contains('\0'),
            "Недопустимое имя npm-скрипта"
        );
        // Store portable paths relative to the project, even when saved from Windows.
        ensure!(
            portable_path(&self.package),
            "Укажите относительный путь к пакету через /"
        );
        ensure!(
            self.args.iter().all(|arg| !arg.contains('\0')),
            "Недопустимый аргумент npm-скрипта"
        );
        environment::validate(&self.env)
    }

    pub fn detail(&self) -> String {
        format!("npm run {} · {}", self.script, self.package)
    }

    fn to_script(&self, root: &Path) -> Script {
        Script {
            directory: root.join(&self.package),
            environment: self.environment(root),
            name: self.script.clone(),
            package: self.package.clone(),
            args: self.args.clone(),
        }
    }

    fn same_script(&self, other: &Self) -> bool {
        self.package == other.package
            && self.script == other.script
            && self.args == other.args
            && self.env == other.env
    }
}

fn validate_name(name: &str) -> Result<()> {
    ensure!(
        !name.trim().is_empty() && !name.contains(['\0', '\n', '\r']),
        "У конфигурации должно быть имя"
    );
    Ok(())
}

fn portable_path(path: &str) -> bool {
    path == "."
        || path.split('/').all(|part| {
            !matches!(part, "" | "." | "..") && !part.contains(['\\', ':', '\0', '\n', '\r'])
        })
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NodeConfiguration {
    pub name: String,
    pub entry: String,
    #[serde(default = "project_root")]
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
}

fn project_root() -> String {
    ".".into()
}

impl NodeConfiguration {
    fn validate(&self) -> Result<()> {
        validate_name(&self.name)?;
        ensure!(
            portable_path(&self.entry) && crate::debugger::supported(Path::new(&self.entry)),
            "Укажите путь к файлу JavaScript или TypeScript от корня проекта через /"
        );
        ensure!(
            portable_path(&self.cwd),
            "Укажите рабочую папку от корня проекта через / или точку"
        );
        ensure!(
            self.args.iter().all(|arg| !arg.contains('\0')),
            "Аргумент содержит нулевой байт"
        );
        environment::validate(&self.env)
    }
}

// Existing npm entries have no type tag. The two strict shapes are disjoint.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(untagged)]
pub(crate) enum Configuration {
    Npm(NpmConfiguration),
    Node(NodeConfiguration),
}

impl Configuration {
    pub fn name(&self) -> &str {
        match self {
            Self::Npm(config) => &config.name,
            Self::Node(config) => &config.name,
        }
    }

    pub fn detail(&self) -> String {
        match self {
            Self::Npm(config) => config.detail(),
            Self::Node(config) => format!("Node.js · {} · {}", config.entry, config.cwd),
        }
    }

    pub fn directory(&self, root: &Path) -> PathBuf {
        match self {
            Self::Npm(config) => root.join(&config.package),
            Self::Node(config) => root.join(&config.cwd),
        }
    }

    fn same_script(&self, other: &NpmConfiguration) -> bool {
        matches!(self, Self::Npm(saved) if saved.same_script(other))
    }
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RunConfigurations {
    selected: Option<String>,
    pub entries: Vec<Configuration>,
}

impl RunConfigurations {
    pub fn path(root: &Path) -> PathBuf {
        root.join(".artstorm/run.json")
    }

    fn load(root: &Path) -> Result<Self> {
        let path = Self::path(root);
        let configs: Self = settings::read_config(&path)?;
        configs
            .validate()
            .with_context(|| path.display().to_string())?;
        Ok(configs)
    }

    fn validate(&self) -> Result<()> {
        let mut names = HashSet::new();
        for config in &self.entries {
            match config {
                Configuration::Npm(c) => c.validate(),
                Configuration::Node(c) => c.validate(),
            }
            .with_context(|| config.name().to_owned())?;
            ensure!(
                names.insert(config.name()),
                "Повторяется имя «{}»",
                config.name()
            );
        }
        Ok(())
    }

    fn save(&self, root: &Path) -> Result<()> {
        self.validate()?;
        let bytes = serde_json::to_vec_pretty(self)?;
        ensure!(
            bytes.len() < settings::MAX_CONFIG_BYTES as usize,
            "Размер файла конфигураций превышает 64 КиБ"
        );
        let path = Self::path(root);
        let directory = path.parent().unwrap();
        fs::create_dir_all(directory)?;
        let mut file = tempfile::NamedTempFile::new_in(directory)?;
        file.write_all(&bytes)?;
        file.write_all(b"\n")?;
        file.as_file().sync_all()?;
        file.persist(path)?;
        Ok(())
    }

    pub fn current(&self) -> Option<&Configuration> {
        self.entries
            .iter()
            .find(|config| Some(config.name()) == self.selected.as_deref())
            .or_else(|| self.entries.first())
    }

    fn choose(&mut self, choice: Choice) -> Result<()> {
        let name = match choice {
            Choice::Saved(name) => {
                ensure!(
                    self.entries.iter().any(|config| config.name() == name),
                    "Конфигурация «{name}» больше не существует"
                );
                name
            }
            Choice::Node { original, config } => {
                config.validate()?;
                let name = config.name.clone();
                let index = original
                    .map(|original| {
                        self.entries
                            .iter()
                            .position(|saved| *saved == original)
                            .context("Конфигурация изменилась на диске. Откройте её заново")
                    })
                    .transpose()?;
                ensure!(
                    self.entries
                        .iter()
                        .enumerate()
                        .all(|(i, saved)| Some(i) == index || saved.name() != name),
                    "Имя «{name}» уже занято"
                );
                if let Some(index) = index {
                    self.entries[index] = Configuration::Node(config);
                } else {
                    self.entries.push(Configuration::Node(config));
                }
                name
            }
            Choice::Discovered(mut config) => {
                if let Some(saved) = self.entries.iter().find(|saved| saved.same_script(&config)) {
                    saved.name().to_owned()
                } else {
                    let base = config.name.clone();
                    for suffix in 2.. {
                        if self.entries.iter().all(|saved| saved.name() != config.name) {
                            break;
                        }
                        config.name = format!("{base} ({suffix})");
                    }
                    let name = config.name.clone();
                    self.entries.push(Configuration::Npm(config));
                    name
                }
            }
        };
        self.selected = Some(name);
        Ok(())
    }
}

pub(crate) enum Choice {
    Saved(String),
    Discovered(NpmConfiguration),
    Node {
        original: Option<Configuration>,
        config: NodeConfiguration,
    },
}

impl ArtStorm {
    pub(crate) fn update_run_configurations(
        &mut self,
        choice: Option<Choice>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.root.clone() else {
            return;
        };
        if self.run_config_task.is_some() {
            if choice.is_some() {
                self.report("Подождите, пока файл конфигураций обновится", cx);
            }
            return;
        }
        let saving = choice.is_some();
        if saving
            && self.buffers.iter().any(|tab| {
                tab.file.path == RunConfigurations::path(&root) && (tab.saving || tab.file.dirty())
            })
        {
            self.report(
                "Сохраните .artstorm/run.json перед выбором конфигурации",
                cx,
            );
            return;
        }
        let editing = matches!(choice, Some(Choice::Node { .. }));
        if editing && let Some(form) = self.picker.as_mut().and_then(|p| p.node_form.as_mut()) {
            form.saving = true;
        }
        let directory = root.clone();
        let work = cx.background_executor().spawn(async move {
            let mut configs = RunConfigurations::load(&directory)?;
            let mut created = false;
            if let Some(choice) = choice {
                created = !RunConfigurations::path(&directory).try_exists()?;
                configs.choose(choice)?;
                configs.save(&directory)?;
            }
            Ok::<_, anyhow::Error>((configs, created))
        });
        self.run_config_task = Some(cx.spawn_in(window, async move |view, cx| {
            let result = work.await;
            let _ = view.update_in(cx, |view, window, cx| {
                if view.root.as_ref() != Some(&root) {
                    return;
                }
                view.run_config_task = None;
                let form = view
                    .picker
                    .as_mut()
                    .and_then(|p| p.node_form.as_mut())
                    .filter(|f| f.saving && editing);
                if let Some(form) = form {
                    match &result {
                        Ok(_) => {
                            view.close_picker(window, cx);
                        }
                        Err(error) => {
                            form.saving = false;
                            form.error = Some(format!("{error:#}"));
                        }
                    }
                }
                match result {
                    Ok((configs, created)) => {
                        view.run_configurations = configs;
                        view.run_config_error = None;
                        if saving {
                            view.report("Конфигурация запуска выбрана", cx);
                        }
                        if created {
                            view.refresh_index(window, cx);
                        }
                    }
                    Err(error) => {
                        let error = format!("Конфигурации запуска: {error:#}");
                        if !editing {
                            view.run_config_error = Some(error.clone());
                        }
                        view.report(error, cx);
                    }
                }
                view.filter_run_configurations();
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(crate) fn filter_run_configurations(&mut self) {
        let (Some(root), Some(picker)) = (self.root.as_deref(), &mut self.picker) else {
            return;
        };
        if picker.mode != PickerMode::RunConfigurations {
            return;
        }
        let query = picker.query.snapshot().text().to_lowercase();
        let matches = |name: &str, detail: &str| {
            let name = name.to_lowercase();
            let detail = detail.to_lowercase();
            query
                .split_whitespace()
                .all(|word| name.contains(word) || detail.contains(word))
        };
        let configs = &self.run_configurations.entries;
        let current = self.run_configurations.current();
        let saved = configs
            .iter()
            .filter(|config| matches(config.name(), &config.detail()))
            .map(|config| PickerResult::RunConfiguration(config.clone()));
        let discovered = picker
            .npm_scripts
            .entries
            .iter()
            .filter(|script| matches(&script.name, &script.package))
            .filter_map(|script| NpmConfiguration::from_script(root, script.clone()).ok())
            .filter(|config| !configs.iter().any(|saved| saved.same_script(config)))
            .map(PickerResult::NewRunConfiguration);
        let previous = picker
            .results
            .get(picker.selected)
            .and_then(|result| match result {
                PickerResult::RunConfiguration(config) => Some(config.clone()),
                PickerResult::NewRunConfiguration(config) => {
                    Some(Configuration::Npm(config.clone()))
                }
                _ => None,
            });
        picker.results = saved.chain(discovered).collect();
        picker.selected = picker
            .results
            .iter()
            .position(|result| match result {
                PickerResult::RunConfiguration(config) => {
                    previous.as_ref().or(current) == Some(config)
                }
                PickerResult::NewRunConfiguration(config) => previous
                    .as_ref()
                    .is_some_and(|prev| prev.same_script(config)),
                _ => false,
            })
            .unwrap_or(0);
    }

    pub(crate) fn launch_run_configuration(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.run_config_task.is_some() {
            return;
        }
        if let (Some(root), Some(config)) =
            (self.root.as_deref(), self.run_configurations.current())
        {
            match config {
                Configuration::Npm(config) => self.launch_npm(
                    config.to_script(root),
                    Some(config.name.clone()),
                    window,
                    cx,
                ),
                Configuration::Node(config) => self.debug_configuration(config.clone(), window, cx),
            }
        } else {
            self.open_picker(PickerMode::RunConfigurations, window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restores_selected_package_and_arguments_after_reopening() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        let package = root.join("packages/web app");
        let script = |directory| Script {
            environment: Default::default(),
            directory,
            name: "dev".into(),
            package: "fixture".into(),
            args: vec!["--mode".into(), "с пробелом".into()],
        };
        let root_config = NpmConfiguration::from_script(root, script(root.to_owned())).unwrap();
        let web_config = NpmConfiguration::from_script(root, script(package.clone())).unwrap();

        let mut configs = RunConfigurations::load(root).unwrap();
        configs
            .choose(Choice::Discovered(root_config.clone()))
            .unwrap();
        configs
            .choose(Choice::Discovered(web_config.clone()))
            .unwrap();
        configs
            .choose(Choice::Discovered(web_config.clone()))
            .unwrap();
        configs.save(root).unwrap();

        let mut reopened = RunConfigurations::load(root).unwrap();
        assert_eq!(
            reopened.entries,
            [
                Configuration::Npm(root_config.clone()),
                Configuration::Npm(web_config.clone())
            ]
        );
        assert_eq!(
            reopened.current(),
            Some(&Configuration::Npm(web_config.clone()))
        );
        let Configuration::Npm(saved) = reopened.current().unwrap() else {
            panic!()
        };
        let launch = saved.to_script(root);
        assert_eq!(launch.directory, package);
        assert_eq!(
            launch.npm_args().collect::<Vec<_>>(),
            ["run", "--", "dev", "--mode", "с пробелом"]
        );

        reopened
            .choose(Choice::Saved(root_config.name.clone()))
            .unwrap();
        reopened.save(root).unwrap();
        assert_eq!(
            RunConfigurations::load(root).unwrap().current(),
            Some(&Configuration::Npm(root_config))
        );
    }

    #[test]
    fn node_and_legacy_npm_can_be_selected_edited_and_reopened_together() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        let mut configs: RunConfigurations =
            serde_json::from_str(r#"{"entries":[{"name":"dev","package":".","script":"start"}]}"#)
                .unwrap();
        let mut node: NodeConfiguration = serde_json::from_str(
            r#"{"name":"API","entry":"src/api.ts","cwd":"web app","args":["--test","с пробелом",""],"env":{"MODE":"dev=1","EMPTY":""}}"#
        ).unwrap();
        configs
            .choose(Choice::Node {
                original: None,
                config: node.clone(),
            })
            .unwrap();
        configs.save(root).unwrap();
        let mut reopened = RunConfigurations::load(root).unwrap();
        let original = reopened.current().cloned();
        assert_eq!(original, Some(Configuration::Node(node.clone())));
        assert!(
            reopened
                .choose(Choice::Node {
                    original: None,
                    config: node.clone()
                })
                .is_err()
        );
        node.name = "dev".into();
        assert!(
            reopened
                .choose(Choice::Node {
                    original: original.clone(),
                    config: node.clone()
                })
                .is_err()
        );
        node.name = "Server".into();
        reopened
            .choose(Choice::Node {
                original: original.clone(),
                config: node.clone(),
            })
            .unwrap();
        assert!(
            reopened
                .choose(Choice::Node {
                    original,
                    config: node.clone()
                })
                .is_err()
        );
        assert_eq!(reopened.current(), Some(&Configuration::Node(node)));
        reopened.choose(Choice::Saved("dev".into())).unwrap();
        reopened.save(root).unwrap();
        let again = RunConfigurations::load(root).unwrap();
        assert_eq!(again.entries, reopened.entries);
        assert!(matches!(again.current(), Some(Configuration::Npm(_))));
    }

    #[test]
    fn rejects_invalid_node_paths_environment_and_ambiguous_entries() {
        let minimal: NodeConfiguration =
            serde_json::from_str(r#"{"name":"A","entry":"app.mjs"}"#).unwrap();
        assert_eq!(minimal.cwd, ".");
        minimal.validate().unwrap();
        for entry in ["", "file.json", "../app.js", "/app.js", "C:/app.ts"] {
            let config = NodeConfiguration {
                entry: entry.into(),
                ..minimal.clone()
            };
            assert!(config.validate().is_err());
        }
        for (key, value) in [
            ("", "v"),
            ("A=B", "v"),
            ("A", "\0"),
            ("artstorm_debug_gate", "file"),
        ] {
            let config = NodeConfiguration {
                env: BTreeMap::from([(key.into(), value.into())]),
                ..minimal.clone()
            };
            assert!(config.validate().is_err());
        }
        let config = NodeConfiguration {
            cwd: "src/..".into(),
            ..minimal
        };
        assert!(config.validate().is_err());
        assert!(
            serde_json::from_str::<Configuration>(
                r#"{"name":"A","entry":"app.mjs","package":".","script":"dev"}"#
            )
            .is_err()
        );
    }

    #[test]
    fn rejects_nonportable_package_paths_and_duplicate_names() {
        let mut config = NpmConfiguration {
            env: Default::default(),
            name: "dev".into(),
            package: ".".into(),
            script: "dev".into(),
            args: Vec::new(),
        };
        for path in [
            "../other",
            "app/../other",
            "/tmp/app",
            "C:/app",
            "packages\\app",
        ] {
            config.package = path.into();
            assert!(config.validate().is_err(), "{path}");
        }
        config.package = "packages/web".into();
        assert!(config.validate().is_ok());
        let configs = RunConfigurations {
            selected: None,
            entries: vec![
                Configuration::Npm(config.clone()),
                Configuration::Npm(config),
            ],
        };
        assert!(configs.validate().is_err());
    }
}
