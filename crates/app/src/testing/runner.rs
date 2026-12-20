use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, SystemTime},
};

use anyhow::{Context as _, Result, bail, ensure};
use gpui::BackgroundExecutor;

use super::{
    coverage::Coverage,
    framework::{Framework, Runner},
    report::{self, Report, Row, Status},
};

const LOG_LIMIT: u64 = 128 * 1024;
pub(super) const REPORT_LIMIT: u64 = 32 * 1024 * 1024;

pub(super) struct Target {
    pub package: PathBuf,
    filters: Vec<Filter>,
    coverage: bool,
}

#[derive(Default)]
pub(super) struct Filter {
    file: Option<PathBuf>,
    names: BTreeSet<String>,
}

impl Target {
    pub(super) fn from_source(package: PathBuf, filter: Filter, coverage: bool) -> Self {
        Self {
            package,
            filters: vec![filter],
            coverage,
        }
    }

    pub fn all(package: PathBuf, coverage: bool) -> Self {
        Self::from_source(package, Filter::default(), coverage)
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
            coverage: false,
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
        (!filters.is_empty()).then_some(Self {
            package,
            filters,
            coverage: false,
        })
    }
}

impl Filter {
    pub(super) fn from_call(
        file: &Path,
        calls: &[editor_language::TestCall],
        index: usize,
    ) -> Option<Self> {
        let call = calls.get(index)?;
        let names: BTreeSet<_> = calls[index..]
            .iter()
            .take_while(|child| child.bytes.start < call.bytes.end)
            .filter(|child| !child.suite)
            .map(|child| child.name.clone())
            .collect();
        // An empty filter would run the whole file.
        (!names.is_empty()).then(|| Self {
            file: Some(file.to_owned()),
            names,
        })
    }

    pub(super) fn pattern(&self) -> Option<String> {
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
    pub coverage: Option<Result<Coverage, String>>,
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
        let part = execute_run(root, target, &runner, filter, cancelled, &executor)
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
        if part.stopped || cancelled.load(Ordering::Acquire) {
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
            result.coverage = part.coverage;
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
        result.coverage = None;
    }
    result
}

async fn execute_run(
    root: &Path,
    target: &Target,
    runner: &Runner,
    filter: &Filter,
    cancelled: &AtomicBool,
    executor: &BackgroundExecutor,
) -> Result<Finished> {
    let package = &target.package;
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
    let coverage_dir = work.path().join("coverage");
    if target.coverage {
        framework.configure_coverage(&mut command, &coverage_dir);
    }
    command
        .current_dir(package)
        .stdin(Stdio::null())
        .stdout(log_file.try_clone()?)
        .stderr(log_file);
    if let Some(pattern) = pattern.as_ref().filter(|_| long_pattern.is_none()) {
        command.arg("--testNamePattern").arg(pattern);
    }

    let started = SystemTime::now();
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
            log,
            stopped: true,
            ..Default::default()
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
        Ok(mut report) => {
            let coverage = target.coverage.then(|| {
                Coverage::load(&coverage_dir.join("lcov.info"), root, package, started)
                    .map_err(|error| format!("Покрытие недоступно. {error:#}"))
            });
            // Vitest can write a successful test JSON before checking coverage
            // thresholds. Keep both complete reports and flag the failed run.
            if !status.success() && matches!(coverage, Some(Ok(_))) {
                report.success = false;
            }
            let error = (!status.success() && report.success)
                .then(|| format!("{label} завершился с ошибкой ({status}). Подробности в выводе."));
            Ok(Finished {
                framework: Some(framework),
                report: Some(report),
                coverage,
                log,
                error,
                stopped: false,
            })
        }
        Err(error) => {
            let hint = if target.coverage && framework == Framework::Vitest {
                " Проверьте, установлен ли провайдер покрытия для вашей версии Vitest (по умолчанию @vitest/coverage-v8)."
            } else {
                ""
            };
            Ok(Finished {
                framework: Some(framework),
                log,
                error: Some(format!("Нет отчёта {label} ({status}): {error:#}.{hint}")),
                ..Default::default()
            })
        }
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

    #[test]
    #[ignore = "requires Node.js and ARTSTORM_VITEST_ROOT / ARTSTORM_JEST_ROOT with local runners"]
    fn coverage_with_local_runners() -> Result<()> {
        let platform = gpui_platform::current_platform(true);
        let executor = platform.background_executor();
        for (framework, env, ext, imports) in [
            (
                Framework::Vitest,
                "ARTSTORM_VITEST_ROOT",
                "ts",
                "import { test, expect } from 'vitest'; import { sign } from './math'",
            ),
            (
                Framework::Jest,
                "ARTSTORM_JEST_ROOT",
                "js",
                "const { sign } = require('./math')",
            ),
        ] {
            let root = editor_workspace::dunce_path(Path::new(&std::env::var(env)?))?;
            let temp = tempfile::Builder::new()
                .prefix("coverage test ")
                .tempdir_in(&root)?;
            let package = temp.path();
            fs::write(package.join("package.json"), "{}")?;
            let source = package.join(format!("math.{ext}"));
            let declaration = if framework == Framework::Vitest {
                "export function sign(n: number)"
            } else {
                "exports.sign = function(n)"
            };
            fs::write(
                &source,
                format!("{declaration} {{\n  if (n > 0) {{\n    return 1\n  }}\n  return -1\n}}\n"),
            )?;
            let tests = package.join(format!("math.test.{ext}"));
            fs::write(
                &tests,
                format!(
                    "{imports}\ntest('positive', () => expect(sign(3)).toBe(1))\ntest('failure', () => expect(sign(3)).toBe(0))\n"
                ),
            )?;
            let run = |target: Target| {
                let (progress, _) = async_channel::unbounded();
                platform.foreground_executor().block_on(execute(
                    &root,
                    &target,
                    Some(framework),
                    &AtomicBool::new(false),
                    executor.clone(),
                    progress,
                ))
            };
            let all = run(Target::all(package.to_owned(), true));
            ensure!(all.error.is_none(), "{:?} {}", all.error, all.log);
            assert_eq!(all.report.unwrap().counts.failed, 1);
            let file = editor_workspace::OpenFile::load(&source)?;
            let coverage = all.coverage.unwrap().map_err(anyhow::Error::msg)?;
            let mapped = coverage.source(&file).unwrap();
            assert_eq!(mapped.line(3), Some(crate::testing::CoverageLine::Covered));
            assert_eq!(mapped.line(5), Some(crate::testing::CoverageLine::Missed));
            let filter = Filter {
                file: Some(tests),
                names: BTreeSet::from(["positive".to_owned()]),
            };
            let selected = run(Target::from_source(package.to_owned(), filter, true));
            ensure!(
                selected.error.is_none(),
                "{:?} {}",
                selected.error,
                selected.log
            );
            assert!(selected.report.unwrap().success);
            assert!(selected.coverage.unwrap().is_ok());
            assert!(!package.join("coverage").exists());
            let config = match framework {
                Framework::Vitest => (
                    "vitest.config.mjs",
                    "export default { test: { coverage: { thresholds: { lines: 100 } } } }",
                ),
                Framework::Jest => (
                    "jest.config.cjs",
                    "module.exports = { coverageThreshold: { global: { lines: 100 } } }",
                ),
            };
            fs::write(package.join(config.0), config.1)?;
            fs::write(
                package.join(format!("math.test.{ext}")),
                format!("{imports}\ntest('positive', () => expect(sign(3)).toBe(1))\n"),
            )?;
            let threshold = run(Target::all(package.to_owned(), true));
            ensure!(
                threshold.error.is_none(),
                "{:?} {}",
                threshold.error,
                threshold.log
            );
            let report = threshold.report.unwrap();
            assert!(!report.success);
            assert_eq!(report.counts.passed, 1);
            assert!(threshold.coverage.unwrap().is_ok());
            fs::write(
                package.join(format!("math.test.{ext}")),
                format!(
                    "{imports}\ntest('both', () => {{ expect(sign(3)).toBe(1); expect(sign(0)).toBe(-1) }})\n"
                ),
            )?;
            let fixed = run(Target::all(package.to_owned(), true));
            ensure!(fixed.error.is_none(), "{:?} {}", fixed.error, fixed.log);
            assert!(fixed.report.unwrap().success);
            let fixed = fixed.coverage.unwrap().map_err(anyhow::Error::msg)?;
            assert_eq!(
                fixed.source(&file).unwrap().line(5),
                Some(crate::testing::CoverageLine::Covered)
            );
        }
        Ok(())
    }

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
    fn source_targets_are_exact_even_for_similar_suite_names() {
        let mut syntax =
            editor_language::Syntax::new(editor_language::Language::TypeScript).unwrap();
        syntax.update(
            r#"
            describe('a', () => {
                describe('b', () => { test('x [1]+', fn); it('y|z', fn) });
                describe('b c', () => { test('x [1]+', fn) })
            });
            describe('dynamic', () => { it(variable, fn) });
        "#
            .into(),
        );
        let calls = syntax.test_calls();
        let file = Path::new("pkg/one.test.ts");
        let filter = |index| Filter::from_call(file, &calls, index);
        assert_eq!(
            filter(1).unwrap().pattern().unwrap(),
            r"^(?:a b x \[1\]\+|a b y\|z)$"
        );
        assert_eq!(
            filter(2).unwrap().pattern().unwrap(),
            r"^(?:a b x \[1\]\+)$"
        );
        assert_eq!(filter(2).unwrap().file.as_deref(), Some(file));
        assert!(filter(6).is_none());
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
