use std::{
    env,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, bail};
use portable_pty::CommandBuilder;

use crate::{npm::Script, process_job::ProcessJob};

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

pub(super) fn npm_command(script: &Script) -> Result<(ProcessJob, CommandBuilder)> {
    let (node, npm) = npm_on_path()?;
    let job = ProcessJob::new()?;
    let mut command = CommandBuilder::new(node);
    command.args(["-e", BOOTSTRAP, "--"]);
    command.arg(job.gate());
    command.arg(npm);
    command.args(script.npm_args());
    Ok((job, command))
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
