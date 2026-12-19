use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use anyhow::{Context as _, Result, bail, ensure};
use gpui::BackgroundExecutor;

use super::{
    framework::{Framework, Runner},
    report::{self, Report, Row, Status},
};

const LOG_LIMIT: u64 = 128 * 1024;
const REPORT_LIMIT: u64 = 32 * 1024 * 1024;

pub(super) struct Target {
    pub package: PathBuf,
    filters: Vec<Filter>,
}

#[derive(Default)]
struct Filter {
    file: Option<PathBuf>,
    names: BTreeSet<String>,
}

impl Target {
    pub fn all(package: PathBuf) -> Self {
        Self {
            package,
            filters: vec![Filter::default()],
        }
    }

    pub fn selected(package: PathBuf, rows: &[Row], index: usize) -> Option<Self> {
        let row = rows.get(index)?;
        let names = match &row.name {
            Some(name) => BTreeSet::from([name.clone()]),
            None if row.depth == 0 => BTreeSet::new(),
            None => row
                .children(&rows[index + 1..])
                .filter_map(|test| test.name.clone())
                .collect(),
        };
        Some(Self {
            package,
            filters: vec![Filter {
                file: Some(row.file.clone()),
                names,
            }],
        })
    }

    pub fn failed(package: PathBuf, rows: &[Row]) -> Option<Self> {
        // A single global pattern would also execute passing tests with a
        // matching name in other files. Scope each pattern to just one file.
        let mut files = BTreeMap::<PathBuf, BTreeSet<String>>::new();
        for row in rows.iter().filter(|row| row.status == Status::Failed) {
            if let Some(name) = &row.name {
                files
                    .entry(row.file.clone())
                    .or_default()
                    .insert(name.clone());
            } else if row.depth == 0 && row.tests == 0 {
                // Collection failed before the runner could report any test names.
                files.entry(row.file.clone()).or_default();
            }
        }
        let filters = files
            .into_iter()
            .map(|(file, names)| Filter {
                file: Some(file),
                names,
            })
            .collect::<Vec<_>>();
        (!filters.is_empty()).then_some(Self { package, filters })
    }
}

impl Filter {
    fn pattern(&self) -> Option<String> {
        if self.names.is_empty() {
            return None;
        }
        let mut pattern = String::from("^(?:");
        for (index, name) in self.names.iter().enumerate() {
            if index != 0 {
                pattern.push('|');
            }
            for ch in name.chars() {
                if ch == '\0' {
                    pattern.push_str(r"\x00");
                    continue;
                }
                if r"\^$.*+?()[]{}|".contains(ch) {
                    pattern.push('\\');
                }
                pattern.push(ch);
            }
        }
        pattern.push_str(")$");
        Some(pattern)
    }
}

#[derive(Default)]
pub(super) struct Finished {
    pub framework: Option<Framework>,
    pub report: Option<Report>,
    pub log: String,
    pub error: Option<String>,
    pub stopped: bool,
}

pub(super) async fn execute(
    root: &Path,
    target: &Target,
    requested: Option<Framework>,
    cancelled: &AtomicBool,
    executor: BackgroundExecutor,
    progress: async_channel::Sender<(Framework, usize, usize)>,
) -> Finished {
    let runner = match Runner::find(root, &target.package, requested) {
        Ok(runner) => runner,
        Err(error) => {
            return Finished {
                framework: requested,
                error: Some(format!("{error:#}")),
                ..Default::default()
            };
        }
    };
    let mut result = Finished {
        framework: Some(runner.framework),
        ..Default::default()
    };
    let mut errors = Vec::new();
    for (index, filter) in target.filters.iter().enumerate() {
        if cancelled.load(Ordering::Acquire) {
            result.stopped = true;
            break;
        }
        let _ = progress.try_send((runner.framework, index + 1, target.filters.len()));
        let part = execute_run(root, &target.package, &runner, filter, cancelled, &executor)
            .await
            .unwrap_or_else(|error| Finished {
                error: Some(format!("{error:#}")),
                ..Default::default()
            });
        let file = filter
            .file
            .as_deref()
            .and_then(|path| path.strip_prefix(root).ok())
            .or(filter.file.as_deref());
        if let Some(file) = file {
            result
                .log
                .push_str(&format!("\n── {} ──\n", file.display()));
        }
        result.log.push_str(&part.log);
        if result.log.len() > LOG_LIMIT as usize {
            let start = result
                .log
                .ceil_char_boundary(result.log.len() - LOG_LIMIT as usize);
            result.log.replace_range(..start, "…\n");
        }
        if part.stopped {
            result.stopped = true;
            break;
        }
        if let Some(error) = part.error {
            errors.push(match file {
                Some(file) => format!("{} · {error}", file.display()),
                None => error,
            });
        }
        if let Some(report) = part.report {
            if let Some(combined) = &mut result.report {
                combined.append(report);
            } else {
                result.report = Some(report);
            }
        }
    }
    if !errors.is_empty() {
        result.error = Some(errors.join("\n"));
    }
    if result.stopped || result.error.is_some() {
        // A partial batch must not silently remove outstanding failures.
        result.report = None;
    }
    result
}

async fn execute_run(
    root: &Path,
    package: &Path,
    runner: &Runner,
    filter: &Filter,
    cancelled: &AtomicBool,
    executor: &BackgroundExecutor,
) -> Result<Finished> {
    let framework = runner.framework;
    let label = framework.label();
    let work = tempfile::tempdir()?;
    let report_path = work.path().join("report.json");
    let log_path = work.path().join("tests.log");
    let log_file = File::create(&log_path)?;
    let mut command = Command::new(if cfg!(windows) { "node.exe" } else { "node" });
    let pattern = filter.pattern();
    // Do not put the launch gate in node -e or --import: forked Jest
    // workers inherit process.execArgv and would run the gate themselves.
    let long_pattern = pattern.as_ref().filter(|p| p.len() > 12_000);
    if cfg!(windows) || long_pattern.is_some() {
        let loader = work.path().join("start.mjs");
        if let Some(pattern) = long_pattern {
            fs::write(work.path().join("pattern.txt"), pattern)?;
        }
        fs::write(
            &loader,
            r#"import { existsSync, readFileSync } from 'node:fs';
import { pathToFileURL } from 'node:url';
import { setTimeout } from 'node:timers/promises';
const [, gate] = process.argv.splice(1, 2);
while (gate && !existsSync(gate)) await setTimeout(10);
const pattern = new URL('./pattern.txt', import.meta.url);
if (existsSync(pattern)) process.argv.push('--testNamePattern', readFileSync(pattern, 'utf8'));
await import(pathToFileURL(process.argv[1]).href);
"#,
        )?;
        command.arg(loader);
    }
    #[cfg(windows)]
    let job = {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let job = crate::process_job::ProcessJob::new()?;
        command.creation_flags(CREATE_NO_WINDOW).arg(job.gate());
        job
    };
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
        if long_pattern.is_some() {
            command.arg("");
        }
    }
    command.arg(&runner.path);
    framework.configure(&mut command, &report_path, filter.file.as_deref());
    command
        .current_dir(package)
        .stdin(Stdio::null())
        .stdout(log_file.try_clone()?)
        .stderr(log_file);
    if let Some(pattern) = pattern.as_ref().filter(|_| long_pattern.is_none()) {
        command.arg("--testNamePattern").arg(pattern);
    }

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
            framework: Some(framework),
            report: None,
            log,
            error: None,
            stopped: true,
        });
    };
    match load_report(
        &report_path,
        root,
        package,
        status,
        &filter.names,
        framework,
    ) {
        Ok(report) => {
            let error = (!status.success() && report.success)
                .then(|| format!("{label} завершился с ошибкой ({status}). Подробности в выводе."));
            Ok(Finished {
                framework: Some(framework),
                report: Some(report),
                log,
                error,
                stopped: false,
            })
        }
        Err(error) => Ok(Finished {
            framework: Some(framework),
            report: None,
            log,
            error: Some(format!("Нет отчёта {label} ({status}): {error:#}")),
            stopped: false,
        }),
    }
}

fn load_report(
    path: &Path,
    root: &Path,
    package: &Path,
    status: ExitStatus,
    names: &BTreeSet<String>,
    framework: Framework,
) -> Result<Report> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(REPORT_LIMIT + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= REPORT_LIMIT, "Отчёт превышает 32 МиБ");
    if !status.success() && bytes.is_empty() {
        bail!("Запуск завершился до записи результатов");
    }
    report::parse(&bytes, root, package, names, framework)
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture() -> Report {
        let tests = |file: &str, first: &str, second: &str| {
            json!({
                "name": file, "status": "failed",
                "assertionResults": [
                    {"ancestorTitles":["a","b"], "title":"x [1]+", "fullName":"a b x [1]+", "status":first},
                    {"ancestorTitles":["a","b"], "title":"y|z", "fullName":"a b y|z", "status":second},
                    {"ancestorTitles":["a","c"], "title":"x [1]+", "fullName":"a c x [1]+", "status":"passed"},
                    {"title":"x [1]+", "fullName":"x [1]+", "status":"skipped"}
                ]
            })
        };
        let json = json!({"success": false, "testResults":[
            tests("one.test.ts", "failed", "failed"),
            tests("two.test.ts", "passed", "failed"),
            {"name":"invalid.test.ts","status":"failed","message":"SyntaxError","assertionResults":[]}
        ]});
        let root = Path::new("pkg");
        report::parse(
            &serde_json::to_vec(&json).unwrap(),
            root,
            root,
            &BTreeSet::new(),
            Framework::Vitest,
        )
        .unwrap()
    }

    #[test]
    fn failed_plan_is_file_specific_and_escapes_literal_full_names() {
        let report = fixture();
        let target = Target::failed("pkg".into(), &report.rows).unwrap();
        assert_eq!(target.filters.len(), 3);
        let filter = |file: &str| {
            target
                .filters
                .iter()
                .find(|f| f.file.as_deref() == Some(Path::new("pkg").join(file).as_path()))
                .unwrap()
                .pattern()
        };
        assert_eq!(
            filter("one.test.ts").as_deref(),
            Some(r"^(?:a b x \[1\]\+|a b y\|z)$")
        );
        assert_eq!(filter("two.test.ts").as_deref(), Some(r"^(?:a b y\|z)$"));
        assert_eq!(filter("invalid.test.ts"), None);
        assert!(Target::failed("pkg".into(), &[]).is_none());
    }

    #[test]
    fn selection_is_limited_to_the_subtree_including_nested_suites() {
        let report = fixture();
        let names = |index| {
            let t = Target::selected("pkg".into(), &report.rows, index).unwrap();
            t.filters[0].names.iter().cloned().collect::<Vec<_>>()
        };
        assert!(names(0).is_empty());
        assert_eq!(names(1), ["a b x [1]+", "a b y|z", "a c x [1]+"]);
        assert_eq!(names(2), ["a b x [1]+", "a b y|z"]);
        assert_eq!(names(3), ["a b x [1]+"]);
        assert_eq!(names(5), ["a c x [1]+"]);
    }
}
