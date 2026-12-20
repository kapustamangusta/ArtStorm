use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use super::framework::Framework;
use anyhow::{Context as _, Result, ensure};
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
    fn from_report(value: &str, framework: Framework) -> Self {
        match value {
            // Jest marks a successful file with excluded tests as focused.
            "focused" if framework == Framework::Jest => Self::Passed,
            "pending" if framework == Framework::Jest => Self::Skipped,
            "passed" => Self::Passed,
            "failed" => Self::Failed,
            "skipped" | "todo" | "disabled" => Self::Skipped,
            _ => Self::Pending,
        }
    }

    fn include(&mut self, status: Self) {
        *self = match (*self, status) {
            (Self::Failed, _) | (_, Self::Failed) => Self::Failed,
            (Self::Pending, _) | (_, Self::Pending) => Self::Pending,
            (Self::Passed, _) | (_, Self::Passed) => Self::Passed,
            _ => Self::Skipped,
        };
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

// Preorder: a file has depth zero, a suite has no test name, and its
// subtree ends at the next row with the same or a smaller depth.
pub(super) struct Row {
    pub depth: usize,
    pub tests: usize,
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

impl Row {
    pub fn children<'a>(&self, following: &'a [Row]) -> impl Iterator<Item = &'a Row> {
        let depth = self.depth;
        following.iter().take_while(move |row| row.depth > depth)
    }
}

pub(super) struct Report {
    pub success: bool,
    pub rows: Vec<Row>,
    pub counts: Counts,
    pub collection_errors: usize,
}

impl Report {
    pub fn append(&mut self, other: Self) {
        self.success &= other.success;
        self.counts.passed += other.counts.passed;
        self.counts.failed += other.counts.failed;
        self.counts.skipped += other.counts.skipped;
        self.counts.pending += other.counts.pending;
        self.collection_errors += other.collection_errors;
        self.rows.extend(other.rows);
    }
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

pub(super) fn parse(
    bytes: &[u8],
    root: &Path,
    package: &Path,
    names: &BTreeSet<String>,
    framework: Framework,
) -> Result<Report> {
    let label = framework.label();
    let raw: JsonReport =
        serde_json::from_slice(bytes).with_context(|| format!("Чтение JSON-отчёта {label}"))?;
    let mut report = Report {
        success: raw.success,
        rows: Vec::new(),
        counts: Counts::default(),
        collection_errors: 0,
    };
    let mut matched = BTreeSet::new();
    for mut file in raw.test_results {
        let collection_failed = file.status == "failed" && file.assertion_results.is_empty();
        // Both runners list tests excluded by --testNamePattern as skipped.
        // Keep only the requested results, including genuinely skipped tests.
        if !names.is_empty() {
            file.assertion_results.retain(|test| {
                if names.contains(&test.full_name) {
                    matched.insert(test.full_name.clone());
                    true
                } else {
                    false
                }
            });
        }
        let path = resolve_path(&file.name, package).unwrap_or_else(|| package.join(&file.name));
        let display = path.strip_prefix(root).unwrap_or(&path);
        let default_location = workspace_file(&path, root).map(|path| Source {
            path,
            line: 1,
            column: 1,
        });
        let file_index = report.rows.len();
        let mut file_row = Row {
            depth: 0,
            tests: file.assertion_results.len(),
            file: path.clone(),
            name: None,
            title: display.to_string_lossy().into_owned(),
            status: Status::from_report(&file.status, framework),
            duration: None,
            location: stack_source(&file.message, root, package)
                .or_else(|| default_location.clone()),
            failure: file.message,
        };
        if collection_failed {
            report.collection_errors += 1;
        }
        if file_row.status == Status::Passed && !file.assertion_results.is_empty() {
            file_row.status = Status::Skipped;
        }
        report.rows.push(file_row);
        let mut ancestors: Vec<usize> = Vec::new();
        for test in file.assertion_results {
            let status = Status::from_report(&test.status, framework);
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
            report.rows[file_index].status.include(status);
            // The JSON reporter emits tests in suite order. Keep the common
            // prefix of the previous test's ancestor stack, scoped to this file.
            let common = ancestors
                .iter()
                .zip(&test.ancestor_titles)
                .take_while(|(index, title)| report.rows[**index].title == **title)
                .count();
            ancestors.truncate(common);
            for title in test.ancestor_titles.into_iter().skip(common) {
                let index = report.rows.len();
                report.rows.push(Row {
                    depth: ancestors.len() + 1,
                    tests: 0,
                    file: path.clone(),
                    name: None,
                    title,
                    status: Status::Skipped,
                    duration: None,
                    location: None,
                    failure: String::new(),
                });
                ancestors.push(index);
            }
            for &index in &ancestors {
                let suite = &mut report.rows[index];
                suite.status.include(status);
                suite.tests += 1;
                if let Some(duration) = test.duration {
                    *suite.duration.get_or_insert(0.) += duration;
                }
            }
            report.rows.push(Row {
                depth: ancestors.len() + 1,
                tests: 1,
                file: path.clone(),
                name: Some(test.full_name),
                title: test.title,
                status,
                duration: test.duration,
                location,
                failure,
            });
        }
    }
    ensure!(
        matched.len() == names.len() || report.collection_errors > 0,
        "{label} не нашёл часть выбранных тестов. Обновите результаты полным запуском."
    );
    Ok(report)
}

pub(super) fn resolve_path(file: &str, package: &Path) -> Option<PathBuf> {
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

pub(super) fn workspace_file(path: &Path, root: &Path) -> Option<PathBuf> {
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
    fn successful_jest_file_with_a_name_filter_is_complete() {
        let data = serde_json::json!({"success": true, "testResults": [{
            "name": "a.test.js", "status": "focused", "assertionResults": [
                {"fullName":"selected","title":"selected","status":"passed"},
                {"fullName":"other","title":"other","status":"pending"}
            ]
        }]});
        let root = Path::new("pkg");
        let report = parse(
            &serde_json::to_vec(&data).unwrap(),
            root,
            root,
            &BTreeSet::from(["selected".into()]),
            Framework::Jest,
        )
        .unwrap();
        assert!(report.rows[0].status == Status::Passed);
        assert_eq!(report.rows[0].tests, 1);
    }

    #[test]
    fn jest_pending_and_todo_are_skipped_and_locations_survive() {
        let temp = tempfile::tempdir().unwrap();
        let root = dunce_path(temp.path()).unwrap();
        let file = root.join("example.test.js");
        fs::write(&file, "").unwrap();
        let data = serde_json::json!({"success": false, "testResults": [{
            "name": file, "status": "failed",
            "assertionResults": [
                {"ancestorTitles":["cart"],"fullName":"cart tax","title":"tax","status":"failed","failureMessages":["Error\n at check (example.test.js:7:5)"]},
                {"ancestorTitles":["cart"],"fullName":"cart later","title":"later","status":"pending","duration":null,"location":{"line":12,"column":3}},
                {"fullName":"later","title":"later","status":"todo"}
            ]
        }]});
        let report = parse(
            &serde_json::to_vec(&data).unwrap(),
            &root,
            &root,
            &BTreeSet::new(),
            Framework::Jest,
        )
        .unwrap();
        assert_eq!(
            (
                report.counts.failed,
                report.counts.skipped,
                report.counts.pending
            ),
            (1, 2, 0)
        );
        assert_eq!(report.rows[2].location.as_ref().unwrap().line, 7);
        assert_eq!(report.rows[3].location.as_ref().unwrap().line, 12);
        assert!(Status::from_report("pending", Framework::Vitest) == Status::Pending);
    }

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
        let report = parse(
            &serde_json::to_vec(&input).unwrap(),
            &root,
            &root,
            &BTreeSet::new(),
            Framework::Vitest,
        )
        .unwrap();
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
