use std::{
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use anyhow::{Context as _, Result, bail, ensure};
use gpui::BackgroundExecutor;

use super::report::{self, Report};

const LOG_LIMIT: u64 = 128 * 1024;
const REPORT_LIMIT: u64 = 32 * 1024 * 1024;

#[derive(Clone)]
pub(super) struct Target {
    pub package: PathBuf,
    pub file: Option<PathBuf>,
    pub name: Option<String>,
}

impl Target {
    pub fn all(package: PathBuf) -> Self {
        Self {
            package,
            file: None,
            name: None,
        }
    }

    fn add_filters(&self, command: &mut Command) {
        if let Some(file) = &self.file {
            command.arg(file.to_string_lossy().replace('\\', "/"));
        }
        if let Some(name) = &self.name {
            let mut pattern = String::from("^");
            for ch in name.chars() {
                if r"\^$.*+?()[]{}|".contains(ch) {
                    pattern.push('\\');
                }
                pattern.push(ch);
            }
            pattern.push('$');
            command.arg("--testNamePattern").arg(pattern);
        }
    }
}

pub(super) struct Finished {
    pub report: Option<Report>,
    pub log: String,
    pub error: Option<String>,
    pub stopped: bool,
}

fn find_runner(root: &Path, package: &Path) -> Result<PathBuf> {
    package.ancestors()
        .take_while(|path| path.starts_with(root))
        .map(|path| path.join("node_modules/vitest/vitest.mjs"))
        .find(|path| path.is_file())
        .with_context(|| format!(
            "Vitest не найден для {}. Установите зависимости проекта или добавьте Vitest в пакет.",
            package.display()
        ))
}

pub(super) async fn execute(
    root: &Path,
    target: &Target,
    cancelled: &AtomicBool,
    executor: BackgroundExecutor,
) -> Finished {
    let result = execute_run(root, target, cancelled, executor).await;
    result.unwrap_or_else(|error| Finished {
        report: None,
        log: String::new(),
        error: Some(format!("{error:#}")),
        stopped: false,
    })
}

async fn execute_run(
    root: &Path,
    target: &Target,
    cancelled: &AtomicBool,
    executor: BackgroundExecutor,
) -> Result<Finished> {
    let runner = find_runner(root, &target.package)?;
    let work = tempfile::tempdir()?;
    let report_path = work.path().join("report.json");
    let log_path = work.path().join("vitest.log");
    let log_file = File::create(&log_path)?;
    let mut command = Command::new(if cfg!(windows) { "node.exe" } else { "node" });
    #[cfg(windows)]
    let job = {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let job = crate::process_job::ProcessJob::new()?;
        // Vitest can start worker processes immediately. Wait for job assignment first.
        command
            .creation_flags(CREATE_NO_WINDOW)
            .args([
                "-e",
                r#"
const { existsSync } = require('node:fs');
const { pathToFileURL } = require('node:url');
const gate = process.argv.splice(1, 1)[0];
const ready = setInterval(() => {
    if (!existsSync(gate)) return;
    clearInterval(ready);
    import(pathToFileURL(process.argv[1]).href).catch(error => {
        console.error(error);
        process.exitCode = 1;
    });
}, 10);
"#,
                "--",
            ])
            .arg(job.gate());
        job
    };
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    command
        .arg(runner)
        .args([
            "run",
            "--reporter=default",
            "--reporter=json",
            "--outputFile.json",
        ])
        .arg(&report_path)
        .args(["--includeTaskLocation", "--no-color", "--no-watch"])
        .current_dir(&target.package)
        .stdin(Stdio::null())
        .stdout(log_file.try_clone()?)
        .stderr(log_file);
    target.add_filters(&mut command);

    let status = if cancelled.load(Ordering::Acquire) {
        None
    } else {
        let mut process = TestProcess {
            child: command
                .spawn()
                .context("Не удалось запустить Node.js из PATH")?,
            #[cfg(windows)]
            job: Some(job),
        };
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            process
                .job
                .as_ref()
                .unwrap()
                .start(process.child.as_raw_handle())?;
        }
        let status = loop {
            if cancelled.load(Ordering::Acquire) {
                break None;
            }
            if let Some(status) = process.child.try_wait()? {
                break Some(status);
            }
            executor.timer(Duration::from_millis(40)).await;
        };
        drop(process);
        status
    };
    let log = read_log(&log_path).unwrap_or_default();
    let Some(status) = status else {
        return Ok(Finished {
            report: None,
            log,
            error: None,
            stopped: true,
        });
    };
    match load_report(&report_path, root, &target.package, status) {
        Ok(report) => {
            let error = (!status.success() && report.success)
                .then(|| format!("Vitest завершился с ошибкой ({status}). Подробности в выводе."));
            Ok(Finished {
                report: Some(report),
                log,
                error,
                stopped: false,
            })
        }
        Err(error) => Ok(Finished {
            report: None,
            log,
            error: Some(format!("Нет отчёта Vitest ({status}): {error:#}")),
            stopped: false,
        }),
    }
}

fn load_report(path: &Path, root: &Path, package: &Path, status: ExitStatus) -> Result<Report> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(REPORT_LIMIT + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= REPORT_LIMIT, "Отчёт превышает 32 МиБ");
    if !status.success() && bytes.is_empty() {
        bail!("Запуск завершился до записи результатов");
    }
    report::parse(&bytes, root, package)
}

fn read_log(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path)?;
    let size = file.metadata()?.len();
    file.seek(SeekFrom::Start(size.saturating_sub(LOG_LIMIT)))?;
    let mut bytes = Vec::new();
    file.take(LOG_LIMIT).read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    Ok(if size > LOG_LIMIT {
        format!("…\n{text}")
    } else {
        text.into_owned()
    })
}

struct TestProcess {
    child: Child,
    #[cfg(windows)]
    job: Option<crate::process_job::ProcessJob>,
}

impl Drop for TestProcess {
    fn drop(&mut self) {
        #[cfg(windows)]
        drop(self.job.take());
        #[cfg(unix)]
        unsafe {
            // The child is the leader of its own process group.
            libc::kill(-(self.child.id() as libc::pid_t), libc::SIGKILL);
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
