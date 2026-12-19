use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, ensure};
use sha2::{Digest, Sha256};

use super::{Configuration, NodeConfiguration, NpmConfiguration};
use crate::settings::{MAX_CONFIG_BYTES, state_dir};

type Values = BTreeMap<String, String>;
type Changes = BTreeMap<String, Option<String>>;

// Keep secrets out of the serializable configurations, picker results and
// terminal history. Each child (including a rerun) resolves its own values.
#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct RunEnvironment {
    shared: Values,
    local: Option<LocalKey>,
}

impl RunEnvironment {
    pub(crate) fn resolve(&self) -> Result<Values> {
        let Some(key) = &self.local else {
            return Ok(self.shared.clone());
        };
        let local = key
            .read(&key.path()?)
            .context("Не удалось прочитать локальное окружение")?;
        Ok(merge(self.shared.clone(), local))
    }
}

impl NodeConfiguration {
    pub(crate) fn environment(&self, root: &Path) -> RunEnvironment {
        RunEnvironment {
            shared: self.env.clone(),
            local: Some(LocalKey::new(root, &["node", &self.name, &self.entry])),
        }
    }
}

impl NpmConfiguration {
    pub(super) fn environment(&self, root: &Path) -> RunEnvironment {
        RunEnvironment {
            shared: self.env.clone(),
            local: Some(LocalKey::new(
                root,
                &["npm", &self.name, &self.package, &self.script],
            )),
        }
    }
}

pub(super) fn validate(values: &Values) -> Result<()> {
    let mut keys = HashSet::new();
    for (key, value) in values {
        ensure!(
            !key.trim().is_empty()
                && !key.contains(['=', '\0', '\n', '\r'])
                && !value.contains('\0'),
            "Проверьте имена и значения переменных окружения"
        );
        ensure!(
            !key.to_ascii_uppercase().starts_with("ARTSTORM_DEBUG_"),
            "Префикс ARTSTORM_DEBUG_ зарезервирован для отладчика"
        );
        ensure!(
            keys.insert(identity(key)),
            "Повторяется имя переменной окружения"
        );
    }
    Ok(())
}

fn identity(key: &str) -> String {
    if cfg!(windows) {
        key.to_uppercase()
    } else {
        key.to_owned()
    }
}

fn merge(mut shared: Values, local: Values) -> Values {
    let overridden: HashSet<_> = local.keys().map(|k| identity(k)).collect();
    shared.retain(|key, _| !overridden.contains(&identity(key)));
    shared.extend(local);
    shared
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct LocalKey([u8; 32]);

impl LocalKey {
    fn new(root: &Path, parts: &[&str]) -> Self {
        // No project-controlled strings become path components.
        let mut hash = Sha256::new();
        hash.update(root.as_os_str().as_encoded_bytes());
        for part in parts {
            hash.update([0]);
            hash.update(part.as_bytes());
        }
        Self(hash.finalize().into())
    }

    pub(super) fn for_config(root: &Path, config: &Configuration) -> Self {
        match config {
            Configuration::Node(c) => c.environment(root),
            Configuration::Npm(c) => c.environment(root),
        }
        .local
        .expect("saved configuration has a local key")
    }

    fn path(&self) -> Result<PathBuf> {
        let name: String = self.0.iter().map(|byte| format!("{byte:02x}")).collect();
        Ok(state_dir()?.join("run-env").join(name))
    }

    fn read(&self, path: &Path) -> Result<Values> {
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Values::new()),
            Err(error) => return Err(error.into()),
        };
        let mut bytes = Vec::new();
        file.take(MAX_CONFIG_BYTES * 2 + 1)
            .read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 <= MAX_CONFIG_BYTES * 2,
            "Слишком большой файл окружения"
        );
        #[cfg(windows)]
        let bytes = self.dpapi(&bytes, false)?;
        let values = serde_json::from_slice(&bytes)
            .map_err(|_| anyhow::anyhow!("Повреждён файл локального окружения"))?;
        validate(&values)?;
        Ok(values)
    }

    pub(super) fn names(&self) -> Result<Vec<String>> {
        Ok(self.read(&self.path()?)?.into_keys().collect())
    }

    pub(super) fn save(&self, changes: Changes) -> Result<()> {
        self.update(&self.path()?, changes)
    }

    fn update(&self, path: &Path, changes: Changes) -> Result<()> {
        let directory = path.parent().context("Нет папки локального окружения")?;
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(directory)?;
        let lock = File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(directory.join("edit.lock"))?;
        lock.try_lock()
            .context("Локальное окружение изменяется в другом окне")?;
        let mut values = self.read(path)?;
        let changed: HashSet<_> = changes.keys().map(|k| identity(k)).collect();
        values.retain(|key, _| !changed.contains(&identity(key)));
        values.extend(changes.into_iter().filter_map(|(k, v)| v.map(|v| (k, v))));
        validate(&values)?;
        if values.is_empty() {
            return match fs::remove_file(path) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                result => Ok(result?),
            };
        }
        let bytes = serde_json::to_vec(&values)?;
        ensure!(
            bytes.len() as u64 <= MAX_CONFIG_BYTES,
            "Локальное окружение превышает 64 КиБ"
        );
        #[cfg(windows)]
        let bytes = self.dpapi(&bytes, true)?;
        let mut file = tempfile::NamedTempFile::new_in(directory)?;
        #[cfg(unix)]
        file.as_file()
            .set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
        file.write_all(&bytes)?;
        file.as_file().sync_all()?;
        file.persist(path)?;
        Ok(())
    }

    #[cfg(windows)]
    fn dpapi(&self, bytes: &[u8], protect: bool) -> Result<Vec<u8>> {
        use std::ptr::{null, null_mut};
        use windows_sys::Win32::{
            Foundation::LocalFree,
            Security::Cryptography::{
                CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
            },
        };
        let blob = |data: &[u8]| CRYPT_INTEGER_BLOB {
            cbData: data.len() as u32,
            pbData: data.as_ptr().cast_mut(),
        };
        let input = blob(bytes);
        let entropy = blob(&self.0);
        let mut output = CRYPT_INTEGER_BLOB::default();
        // DPAPI reads both buffers synchronously. Its output belongs to the
        // caller and must be released with LocalFree, not Rust's allocator.
        unsafe {
            let ok = if protect {
                CryptProtectData(
                    &input,
                    null(),
                    &entropy,
                    null(),
                    null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut output,
                )
            } else {
                CryptUnprotectData(
                    &input,
                    null_mut(),
                    &entropy,
                    null(),
                    null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut output,
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error()).context("Windows DPAPI");
            }
            ensure!(!output.pbData.is_null(), "Пустой ответ Windows DPAPI");
            let buffer = std::slice::from_raw_parts_mut(output.pbData, output.cbData as usize);
            let result = buffer.to_vec();
            buffer.fill(0);
            LocalFree(output.pbData.cast());
            Ok(result)
        }
    }
}

pub(super) fn parse_changes(text: &str) -> Result<Changes> {
    // serde_json errors can contain the offending input. Never propagate
    // them into a status message or a log for this field.
    let changes: Changes = serde_json::from_str(text)
        .map_err(|_| anyhow::anyhow!("Введите объект JSON со строковыми значениями или null"))?;
    ensure!(!changes.is_empty(), "Укажите хотя бы одну переменную");
    validate(
        &changes
            .iter()
            .map(|(key, value)| (key.clone(), value.clone().unwrap_or_default()))
            .collect(),
    )?;
    Ok(changes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run_config::{Choice, RunConfigurations};

    #[test]
    fn local_patch_overrides_shared_without_changing_project_or_other_keys() -> Result<()> {
        let project = tempfile::tempdir()?;
        let state = tempfile::tempdir()?;
        let root = project.path();
        let mut configs: RunConfigurations = serde_json::from_str(
            r#"{
            "selected": "api", "entries": [
                {"name":"api","entry":"src/api.ts","env":{"MODE":"dev","KEEP":"yes"}},
                {"name":"dev","package":".","script":"start","env":{"MODE":"npm"}}
            ]
        }"#,
        )?;
        configs.save(root)?;
        let shared = fs::read(RunConfigurations::path(root))?;
        let key = LocalKey::for_config(root, configs.current().unwrap());
        let path = state.path().join("run-env").join("local");
        let Configuration::Node(node) = &configs.entries[0] else {
            panic!()
        };
        let environment = node.environment(root);
        assert!(environment.local.as_ref() == Some(&key));
        key.update(
            &path,
            parse_changes(r#"{"TOKEN":"test-only-secret","MODE":"с пробелом","EMPTY":""}"#)?,
        )?;
        let local = key.read(&path)?;
        let merged = merge(environment.shared.clone(), local);
        assert_eq!(merged["TOKEN"], "test-only-secret");
        assert_eq!(merged["MODE"], "с пробелом");
        assert_eq!(merged["KEEP"], "yes");
        assert_eq!(merged["EMPTY"], "");
        assert_eq!(fs::read(RunConfigurations::path(root))?, shared);
        #[cfg(windows)]
        {
            assert!(!String::from_utf8_lossy(&fs::read(&path)?).contains("test-only-secret"));
            let other = LocalKey::for_config(root, &configs.entries[1]);
            assert!(other.read(&path).is_err());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
        }
        key.update(&path, parse_changes(r#"{"MODE":null,"TOKEN":"updated"}"#)?)?;
        let merged = merge(environment.shared, key.read(&path)?);
        assert_eq!(merged["MODE"], "dev");
        assert_eq!(merged["TOKEN"], "updated");
        assert_eq!(merged["EMPTY"], "");
        configs.choose(Choice::Saved("dev".into()))?;
        configs.save(root)?;
        let json = fs::read_to_string(RunConfigurations::path(root))?;
        assert!(!json.contains("TOKEN") && !json.contains("updated") && !json.contains("EMPTY"));
        let Configuration::Npm(npm) = configs.current().unwrap() else {
            panic!()
        };
        let script = npm.to_script(root);
        assert_eq!(script.environment.shared["MODE"], "npm");
        assert!(
            script.environment.local
                == Some(LocalKey::for_config(root, configs.current().unwrap()))
        );
        key.update(&path, parse_changes(r#"{"EMPTY":null,"TOKEN":null}"#)?)?;
        assert!(!path.exists());
        Ok(())
    }

    #[test]
    fn scopes_are_distinct_and_local_values_are_not_reused_for_another_target() {
        let root = Path::new("one");
        let scope = LocalKey::new(root, &["node", "api", "server.ts"]);
        assert!(scope != LocalKey::new(Path::new("two"), &["node", "api", "server.ts"]));
        assert!(scope != LocalKey::new(root, &["node", "test", "server.ts"]));
        assert!(scope != LocalKey::new(root, &["node", "api", "other.ts"]));
        assert!(scope != LocalKey::new(root, &["npm", "api", ".", "dev"]));
        let merged = merge(
            Values::from([("MODE".into(), "base".into())]),
            Values::from([("mode".into(), "override".into())]),
        );
        assert_eq!(merged.contains_key("MODE"), !cfg!(windows));
        assert_eq!(merged["mode"], "override");
    }

    #[test]
    fn invalid_changes_and_corrupt_storage_do_not_disclose_values() -> Result<()> {
        for input in [
            r#"{"X":"private-example""#,
            r#"{"X":["private-example"]}"#,
            r#"{"ARTSTORM_DEBUG_GATE":"private-example"}"#,
            r#"{"A=B":"private-example"}"#,
            r#"{"X":"private-example\u0000"}"#,
            "{}",
            "[]",
        ] {
            let error = parse_changes(input).unwrap_err();
            assert!(!format!("{error:#}").contains("private-example"));
        }
        let dir = tempfile::tempdir()?;
        let key = LocalKey::new(dir.path(), &["test"]);
        let path = dir.path().join("broken");
        fs::write(&path, b"private-example")?;
        let error = key
            .update(&path, parse_changes(r#"{"X":"ok"}"#)?)
            .unwrap_err();
        assert!(!format!("{error:#}").contains("private-example"));
        assert_eq!(fs::read(&path)?, b"private-example");
        Ok(())
    }
}
