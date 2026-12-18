use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use editor_language::lsp;
use editor_workspace::dunce_path;
use serde::Deserialize;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Status {
    Passed,
    Failed,
    Skipped,
    Pending,
}

impl Status {
    fn from_report(value: &str) -> Self {
        match value {
            "passed" => Self::Passed,
            "failed" => Self::Failed,
            "skipped" | "todo" | "disabled" => Self::Skipped,
            _ => Self::Pending,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Passed => "Пройден",
            Self::Failed => "Упал",
            Self::Skipped => "Пропущен",
            Self::Pending => "Не завершён",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Source {
    pub path: PathBuf,
    pub line: usize,
    pub column: usize,
}

pub(super) struct Row {
    pub file: PathBuf,
    pub name: Option<String>,
    pub title: String,
    pub status: Status,
    pub duration: Option<f64>,
    pub location: Option<Source>,
    pub failure: String,
}

#[derive(Default)]
pub(super) struct Counts {
    pub passed: usize,
    pub failed: usize,
    pub skipped: usize,
    pub pending: usize,
}

pub(super) struct Report {
    pub success: bool,
    pub rows: Vec<Row>,
    pub counts: Counts,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct JsonReport {
    success: bool,
    test_results: Vec<JsonFile>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct JsonFile {
    name: String,
    status: String,
    #[serde(default)]
    message: String,
    assertion_results: Vec<JsonTest>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct JsonTest {
    full_name: String,
    title: String,
    #[serde(default)]
    ancestor_titles: Vec<String>,
    status: String,
    duration: Option<f64>,
    failure_messages: Option<Vec<String>>,
    location: Option<Position>,
}

#[derive(Deserialize)]
struct Position {
    line: usize,
    column: usize,
}

pub(super) fn parse(bytes: &[u8], root: &Path, package: &Path) -> Result<Report> {
    let raw: JsonReport = serde_json::from_slice(bytes).context("Чтение JSON-отчёта Vitest")?;
    let mut report = Report {
        success: raw.success,
        rows: Vec::new(),
        counts: Counts::default(),
    };
    for file in raw.test_results {
        let path = resolve_path(&file.name, package).unwrap_or_else(|| package.join(&file.name));
        let display = path.strip_prefix(root).unwrap_or(&path);
        let default_location = workspace_file(&path, root).map(|path| Source {
            path,
            line: 1,
            column: 1,
        });
        let mut file_row = Row {
            file: path.clone(),
            name: None,
            title: display.to_string_lossy().into_owned(),
            status: Status::from_report(&file.status),
            duration: None,
            location: stack_source(&file.message, root, package)
                .or_else(|| default_location.clone()),
            failure: file.message,
        };
        if file_row.status == Status::Passed
            && !file.assertion_results.is_empty()
            && file
                .assertion_results
                .iter()
                .all(|test| Status::from_report(&test.status) == Status::Skipped)
        {
            file_row.status = Status::Skipped;
        }
        report.rows.push(file_row);
        for test in file.assertion_results {
            let status = Status::from_report(&test.status);
            match status {
                Status::Passed => report.counts.passed += 1,
                Status::Failed => report.counts.failed += 1,
                Status::Skipped => report.counts.skipped += 1,
                Status::Pending => report.counts.pending += 1,
            }
            let failure = test.failure_messages.unwrap_or_default().join("\n\n");
            let location = stack_source(&failure, root, package).or_else(|| {
                default_location.clone().map(|mut source| {
                    if let Some(position) = test.location {
                        source.line = position.line.max(1);
                        source.column = position.column.max(1);
                    }
                    source
                })
            });
            let title = test
                .ancestor_titles
                .into_iter()
                .filter(|name| !name.is_empty())
                .chain([test.title])
                .collect::<Vec<_>>()
                .join(" › ");
            report.rows.push(Row {
                file: path.clone(),
                name: Some(test.full_name.trim_start().to_owned()),
                title,
                status,
                duration: test.duration,
                location,
                failure,
            });
        }
    }
    Ok(report)
}

fn resolve_path(file: &str, package: &Path) -> Option<PathBuf> {
    if file.starts_with("file:") {
        lsp::uri_path(file)
    } else {
        let path = Path::new(file);
        Some(if path.is_absolute() {
            path.to_owned()
        } else {
            package.join(path)
        })
    }
}

fn workspace_file(path: &Path, root: &Path) -> Option<PathBuf> {
    let path = dunce_path(path).ok()?;
    let relative = path.strip_prefix(root).ok()?;
    (!relative.iter().any(|part| part == "node_modules") && path.is_file()).then_some(path)
}

fn stack_source(message: &str, root: &Path, package: &Path) -> Option<Source> {
    message.lines().find_map(|line| {
        let frame = line.trim().strip_prefix("at ")?;
        let location = frame
            .rsplit_once(" (")
            .and_then(|(_, location)| location.strip_suffix(')'))
            .unwrap_or(frame);
        let (location, column) = location.rsplit_once(':')?;
        let (file, line) = location.rsplit_once(':')?;
        let line = line.parse::<usize>().ok()?.max(1);
        let column = column.parse::<usize>().ok()?.max(1);
        let path = workspace_file(&resolve_path(file, package)?, root)?;
        Some(Source { path, line, column })
    })
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn failed_test_prefers_the_workspace_stack_frame_and_keeps_other_statuses() {
        let temp = tempfile::tempdir().unwrap();
        let root = dunce_path(temp.path()).unwrap();
        for file in ["helper.ts", "suite.test.ts", "node_modules/runner.js"] {
            let path = root.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "").unwrap();
        }
        let uri = lsp::file_uri(&root.join("helper.ts")).unwrap();
        let input = serde_json::json!({
            "success": false,
            "testResults": [{
                "name": "suite.test.ts", "status": "failed",
                "assertionResults": [
                    {"fullName":"s ok", "title":"ok", "status":"passed"},
                    {"fullName":"s failed", "title":"failed", "status":"failed",
                     "location":{"line":3,"column":1},
                     "failureMessages":[format!("AssertionError\n at node_modules/runner.js:1:2\n at check ({uri}:12:5)")]},
                    {"fullName":"s skipped", "title":"skipped", "status":"skipped"},
                    {"fullName":"s fallback", "title":"fallback", "status":"failed",
                     "location":{"line":7,"column":2}, "failureMessages":["No stack"]},
                ]
            }]
        });
        let report = parse(&serde_json::to_vec(&input).unwrap(), &root, &root).unwrap();
        assert_eq!(
            (
                report.counts.passed,
                report.counts.failed,
                report.counts.skipped
            ),
            (1, 2, 1)
        );
        assert_eq!(
            report.rows[2].location,
            Some(Source {
                path: root.join("helper.ts"),
                line: 12,
                column: 5
            })
        );
        assert_eq!(
            report.rows[4].location,
            Some(Source {
                path: root.join("suite.test.ts"),
                line: 7,
                column: 2
            })
        );
    }
}
