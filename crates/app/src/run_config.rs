use std::{
    collections::HashSet,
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
pub(crate) struct Configuration {
    pub name: String,
    pub package: String,
    pub script: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
}

impl Configuration {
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
            args: script.args,
        })
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            !self.name.trim().is_empty() && !self.name.contains(['\0', '\n', '\r']),
            "У конфигурации должно быть имя"
        );
        ensure!(
            !self.script.is_empty() && !self.script.contains('\0'),
            "Недопустимое имя npm-скрипта"
        );
        // Store portable paths relative to the project, even when saved from Windows.
        ensure!(
            self.package == "."
                || self.package.split('/').all(|part| {
                    !matches!(part, "" | "." | "..") && !part.contains(['\\', ':', '\0'])
                }),
            "Укажите относительный путь к пакету через /"
        );
        ensure!(
            self.args.iter().all(|arg| !arg.contains('\0')),
            "Недопустимый аргумент npm-скрипта"
        );
        Ok(())
    }

    pub fn detail(&self) -> String {
        format!("npm run {} · {}", self.script, self.package)
    }

    fn to_script(&self, root: &Path) -> Script {
        Script {
            directory: root.join(&self.package),
            name: self.script.clone(),
            package: self.package.clone(),
            args: self.args.clone(),
        }
    }

    fn same_script(&self, other: &Self) -> bool {
        self.package == other.package && self.script == other.script && self.args == other.args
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
            config.validate().with_context(|| config.name.clone())?;
            ensure!(
                names.insert(&config.name),
                "Повторяется имя «{}»",
                config.name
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
            .find(|config| Some(&config.name) == self.selected.as_ref())
            .or_else(|| self.entries.first())
    }

    fn choose(&mut self, choice: Choice) -> Result<()> {
        let name = match choice {
            Choice::Saved(name) => {
                ensure!(
                    self.entries.iter().any(|config| config.name == name),
                    "Конфигурация «{name}» больше не существует"
                );
                name
            }
            Choice::Discovered(mut config) => {
                if let Some(saved) = self.entries.iter().find(|saved| saved.same_script(&config)) {
                    saved.name.clone()
                } else {
                    let base = config.name.clone();
                    for suffix in 2.. {
                        if self.entries.iter().all(|saved| saved.name != config.name) {
                            break;
                        }
                        config.name = format!("{base} ({suffix})");
                    }
                    let name = config.name.clone();
                    self.entries.push(config);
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
    Discovered(Configuration),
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
                        view.run_config_error = Some(error.clone());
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
            .filter(|config| matches(&config.name, &config.detail()))
            .map(|config| PickerResult::RunConfiguration(config.clone()));
        let discovered = picker
            .npm_scripts
            .entries
            .iter()
            .filter(|script| matches(&script.name, &script.package))
            .filter_map(|script| Configuration::from_script(root, script.clone()).ok())
            .filter(|config| !configs.iter().any(|saved| saved.same_script(config)))
            .map(PickerResult::NewRunConfiguration);
        let previous = picker
            .results
            .get(picker.selected)
            .and_then(|result| match result {
                PickerResult::RunConfiguration(config)
                | PickerResult::NewRunConfiguration(config) => Some(config.clone()),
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
                PickerResult::NewRunConfiguration(config) => previous.as_ref() == Some(config),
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
            self.run_npm_script(config.to_script(root), window, cx);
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
            directory,
            name: "dev".into(),
            package: "fixture".into(),
            args: vec!["--mode".into(), "с пробелом".into()],
        };
        let root_config = Configuration::from_script(root, script(root.to_owned())).unwrap();
        let web_config = Configuration::from_script(root, script(package.clone())).unwrap();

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
        assert_eq!(reopened.entries, [root_config.clone(), web_config.clone()]);
        assert_eq!(reopened.current(), Some(&web_config));
        let launch = reopened.current().unwrap().to_script(root);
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
            Some(&root_config)
        );
    }

    #[test]
    fn rejects_nonportable_package_paths_and_duplicate_names() {
        let mut config = Configuration {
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
            entries: vec![config.clone(), config],
        };
        assert!(configs.validate().is_err());
    }
}
