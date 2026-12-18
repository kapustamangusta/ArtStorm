use std::{
    env, fs, io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::{Path, PathBuf},
    ptr,
};

use anyhow::{Context as _, Result, bail};
use portable_pty::{Child, CommandBuilder};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};

use crate::npm::Script;

// Wait until ArtStorm assigns Node to a Job Object before allowing it to spawn children.
const BOOTSTRAP: &str = r#"
const [gate, npm, ...args] = process.argv.slice(1);
const ready = setInterval(() => {
    if (!require('node:fs').existsSync(gate)) return;
    clearInterval(ready);
    if (npm.toLowerCase().endsWith('.exe')) {
        const result = require('node:child_process').spawnSync(npm, args, { stdio: 'inherit' });
        if (result.error) console.error(result.error.message);
        process.exitCode = result.status ?? 1;
    } else {
        process.argv = [process.execPath, npm, ...args];
        require(npm);
    }
}, 10);
"#;

pub(super) struct NpmJob {
    job: OwnedHandle,
    gate: PathBuf,
    _directory: tempfile::TempDir,
}

impl NpmJob {
    pub fn prepare(script: &Script) -> Result<(Self, CommandBuilder)> {
        let (node, npm) = npm_on_path()?;
        let directory = tempfile::tempdir()?;
        let gate = directory.path().join("start");
        let mut command = CommandBuilder::new(node);
        command.args(["-e", BOOTSTRAP, "--"]);
        command.arg(&gate);
        command.arg(npm);
        command.args(["run", "--", &script.name]);

        // The job's only handle is owned here, so drop also cleans up on errors.
        let job = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
        if job.is_null() {
            return Err(io::Error::last_os_error()).context("создание группы процессов npm");
        }
        let job = unsafe { OwnedHandle::from_raw_handle(job) };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                ptr::from_ref(&limits).cast(),
                size_of_val(&limits) as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error()).context("настройка группы процессов npm");
        }
        Ok((
            Self {
                job,
                gate,
                _directory: directory,
            },
            command,
        ))
    }

    pub fn start(&self, child: &dyn Child) -> Result<()> {
        let process = child.as_raw_handle().context("дескриптор процесса npm")?;
        if unsafe { AssignProcessToJobObject(self.job.as_raw_handle(), process) } == 0 {
            return Err(io::Error::last_os_error()).context("подключение процесса npm к группе");
        }
        fs::File::create(&self.gate).context("разрешение запуска npm")?;
        Ok(())
    }
}

fn npm_on_path() -> Result<(PathBuf, PathBuf)> {
    let path = env::var_os("PATH").unwrap_or_default();
    let folders: Vec<_> = env::split_paths(&path)
        .filter(|path| path.is_absolute())
        .collect();
    for folder in &folders {
        let executable = folder.join("npm.exe");
        let entry = if executable.is_file() {
            Some(executable)
        } else if folder.join("npm.cmd").is_file() {
            // The Node.js and Corepack wrappers forward to these JavaScript entry points.
            [
                "node_modules/npm/bin/npm-cli.js",
                "node_modules/corepack/dist/npm.js",
            ]
            .into_iter()
            .map(|entry| folder.join(entry))
            .find(|entry| entry.is_file())
        } else {
            None
        };
        if let Some(entry) = entry {
            let node = find_node(folder, &folders).context("node.exe не найден в PATH")?;
            return Ok((node, entry));
        }
    }
    bail!("npm не найден в PATH. Проверьте установку Node.js и npm");
}

fn find_node(npm_folder: &Path, folders: &[PathBuf]) -> Option<PathBuf> {
    std::iter::once(npm_folder)
        .chain(folders.iter().map(PathBuf::as_path))
        .map(|folder| folder.join("node.exe"))
        .find(|node| node.is_file())
}
