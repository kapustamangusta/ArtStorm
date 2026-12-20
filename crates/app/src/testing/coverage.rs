use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    time::SystemTime,
};

use anyhow::{Context as _, Result, ensure};
use editor_workspace::{OpenFile, content_fingerprint};
use gpui::{Context, Div, Hsla, div, prelude::*, px, uniform_list};

use crate::{
    ArtStorm,
    editor::Command,
    project::FileTarget,
    ui::{Palette, button},
};

use super::report::{resolve_path, workspace_file};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Line {
    Covered,
    Partial,
    Missed,
}

impl Line {
    pub(crate) fn color(self, theme: Palette) -> Hsla {
        match self {
            Self::Covered => theme.syntax(editor_language::HighlightKind::String),
            Self::Partial => theme.warning,
            Self::Missed => theme.error,
        }
    }
}

#[derive(Default)]
struct Counts {
    hit: usize,
    total: usize,
}

impl Counts {
    fn label(&self) -> String {
        format!(
            "{:.1}% · {}/{}",
            100. * self.hit as f64 / self.total as f64,
            self.hit,
            self.total
        )
    }
}

pub(super) struct Coverage {
    pub files: Vec<Source>,
    totals: Counts,
}

pub(crate) struct Source {
    pub(super) path: PathBuf,
    fingerprint: Option<u64>,
    target: usize,
    lines: BTreeMap<usize, Line>,
    counts: Counts,
}

impl Source {
    pub(crate) fn line(&self, number: usize) -> Option<Line> {
        self.lines.get(&number).copied()
    }

    pub(super) fn matches(&self, file: &OpenFile) -> bool {
        self.fingerprint
            .is_some_and(|hash| file.matches_disk_snapshot(hash))
    }

    pub(super) fn label(&self) -> String {
        self.counts.label()
    }
}

impl Coverage {
    pub(super) fn label(&self) -> String {
        self.totals.label()
    }

    pub(super) fn source(&self, file: &OpenFile) -> Option<&Source> {
        let index = self
            .files
            .binary_search_by(|source| source.path.cmp(&file.path))
            .ok()?;
        let source = &self.files[index];
        source.matches(file).then_some(source)
    }

    pub(super) fn load(
        path: &Path,
        root: &Path,
        package: &Path,
        started: SystemTime,
    ) -> Result<Self> {
        let mut data = String::new();
        File::open(path)
            .context("Нет файла lcov.info")?
            .take(super::runner::REPORT_LIMIT + 1)
            .read_to_string(&mut data)?;
        ensure!(
            data.len() as u64 <= super::runner::REPORT_LIMIT,
            "Отчёт покрытия превышает 32 МиБ"
        );
        Self::parse(&data, root, package, started)
    }

    fn parse(data: &str, root: &Path, package: &Path, started: SystemTime) -> Result<Self> {
        let mut files = BTreeMap::<PathBuf, Record>::new();
        let mut current = None;
        let mut in_record = false;
        for field in data.lines() {
            if let Some(name) = field.strip_prefix("SF:") {
                ensure!(!in_record, "Отчёт LCOV обрывается внутри файла");
                in_record = true;
                current = resolve_path(name, package)
                    .and_then(|path| workspace_file(&path, root))
                    .map(|path| files.entry(path).or_default());
            } else if field == "end_of_record" {
                current = None;
                in_record = false;
            } else if let Some(record) = current.as_deref_mut() {
                record.read(field).context("Неверные данные строки LCOV")?;
            }
        }
        ensure!(!in_record, "Отчёт LCOV не завершён");
        let mut totals = Counts::default();
        let mut sources = Vec::new();
        for (path, record) in files {
            if record.hits.is_empty() {
                continue;
            }
            let counts = Counts {
                total: record.hits.len(),
                hit: record.hits.values().filter(|&&hit| hit).count(),
            };
            totals.total += counts.total;
            totals.hit += counts.hit;
            let lines: BTreeMap<_, _> = record
                .hits
                .into_iter()
                .map(|(number, hit)| {
                    let state = if !hit {
                        Line::Missed
                    } else if record.missing_branches.contains(&number) {
                        Line::Partial
                    } else {
                        Line::Covered
                    };
                    (number, state)
                })
                .collect();
            let target = lines
                .iter()
                .find(|(_, state)| **state == Line::Missed)
                .or_else(|| lines.iter().find(|(_, state)| **state == Line::Partial))
                .or_else(|| lines.first_key_value())
                .map_or(1, |(&number, _)| number);
            let fingerprint = snapshot(&path, started);
            sources.push(Source {
                path,
                lines,
                fingerprint,
                target,
                counts,
            });
        }
        ensure!(
            !sources.is_empty(),
            "В отчёте нет исполняемых строк проекта. Проверьте настройки покрытия."
        );
        Ok(Self {
            files: sources,
            totals,
        })
    }
}

#[derive(Default)]
struct Record {
    hits: BTreeMap<usize, bool>,
    missing_branches: BTreeSet<usize>,
}

impl Record {
    fn read(&mut self, field: &str) -> Result<()> {
        if let Some(data) = field.strip_prefix("DA:") {
            // DA:line,hits[,checksum]. Lines are one-based in both runners.
            let mut values = data.split(',');
            let number = values.next().unwrap().parse::<usize>()?;
            ensure!(number > 0, "Нулевая строка LCOV");
            let hit = values.next().unwrap_or_default().parse::<u64>()? > 0;
            *self.hits.entry(number).or_default() |= hit;
        } else if let Some(data) = field.strip_prefix("BRDA:") {
            let mut values = data.split(',');
            let number = values.next().unwrap().parse::<usize>()?;
            if matches!(values.nth(2), Some("0" | "-")) {
                self.missing_branches.insert(number);
            }
        }
        Ok(())
    }
}

// A file modified while the tests were running may already have different
// line numbers. Keep the runner's counts, but don't paint that snapshot.
fn snapshot(path: &Path, started: SystemTime) -> Option<u64> {
    let file = File::open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if metadata.modified().ok()? > started || metadata.len() > super::runner::REPORT_LIMIT {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(metadata.len() + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 == metadata.len()).then(|| content_fingerprint(&bytes))
}

impl ArtStorm {
    pub(super) fn coverage_details(&self, theme: Palette, cx: &mut Context<Self>) -> Div {
        let pane = div().flex().flex_col().flex_1().min_h_0();
        let coverage = match self
            .tests
            .result
            .as_ref()
            .and_then(|result| result.coverage.as_ref())
        {
            Some(Ok(coverage)) => coverage,
            Some(Err(message)) => {
                return pane.p_2().text_color(theme.warning).child(message.clone());
            }
            None => return pane,
        };
        let entity = cx.entity();
        let files = uniform_list(
            "coverage-files",
            coverage.files.len(),
            move |range, _, cx| {
                let view = entity.read(cx);
                let Some(data) = view.tests.coverage() else {
                    return Vec::new();
                };
                range
                    .filter_map(|index| {
                        let source = data.files.get(index)?;
                        let path = source.path.clone();
                        let name = path
                            .strip_prefix(view.root.as_ref()?)
                            .unwrap_or(&path)
                            .display()
                            .to_string();
                        let stale = source.fingerprint.is_none()
                            || view
                                .buffers
                                .iter()
                                .any(|tab| tab.file.path == path && !source.matches(&tab.file));
                        let line = source.target;
                        let label = source.label();
                        let entity = entity.clone();
                        Some(
                            div()
                                .id(("coverage-file", index))
                                .flex()
                                .w_full()
                                .items_center()
                                .h(px(25.))
                                .px_2()
                                .gap_2()
                                .cursor_pointer()
                                .hover(move |style| style.bg(theme.hover))
                                .aria_label(format!("{name} · {label}"))
                                .child(div().min_w_0().flex_1().truncate().child(name))
                                .when(stale, |row| {
                                    row.child(div().text_color(theme.warning).child("Файл изменён"))
                                })
                                .child(div().flex_none().text_color(theme.muted).child(label))
                                .on_click(move |_, window, cx| {
                                    entity.update(cx, |view, cx| {
                                        view.open_file(
                                            path.clone(),
                                            (!stale).then_some(FileTarget::LineColumn {
                                                line,
                                                column: 1,
                                            }),
                                            window,
                                            cx,
                                        );
                                    });
                                }),
                        )
                    })
                    .collect()
            },
        )
        .flex_1()
        .min_h_0()
        .w_full();
        let toggle = if self.tests.hide_coverage {
            "Показать подсветку"
        } else {
            "Скрыть подсветку"
        };
        pane.child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .px_2()
                .py_1()
                .child(
                    div()
                        .text_color(Line::Covered.color(theme))
                        .child("Покрыто"),
                )
                .child(
                    div()
                        .text_color(Line::Partial.color(theme))
                        .child("Часть веток"),
                )
                .child(
                    div()
                        .text_color(Line::Missed.color(theme))
                        .child("Не покрыто"),
                )
                .child(
                    button("coverage-toggle", toggle, "", theme).on_click(cx.listener(
                        |view, _, window, cx| {
                            view.command(Command::ToggleCoverage, window, cx);
                        },
                    )),
                ),
        )
        .child(files)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use editor_workspace::{SaveOutcome, dunce_path};
    use std::fs;

    #[test]
    fn maps_package_paths_and_branches_and_counts_each_line_once() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = dunce_path(temp.path())?.join("project");
        let package = root.join("packages/shop");
        fs::create_dir_all(package.join("node_modules"))?;
        fs::write(package.join("node_modules/lib.js"), "excluded")?;
        fs::write(temp.path().join("outside.ts"), "excluded")?;
        let first = package.join("мой код.ts");
        fs::write(&first, "a\nb\nc\nd\n")?;
        let second = root.join("shared.ts");
        fs::write(&second, "e\n")?;
        let data = format!(
            "TN:\r\nSF:мой код.ts\r\nDA:1,1\r\nDA:2,3,hash\r\nDA:4,0\r\nBRDA:2,0,1,0\r\nBRDA:4,1,0,-\r\nend_of_record\r\n\
             SF:мой код.ts\nDA:1,0\nend_of_record\n\
             SF:{}\nDA:1,0\nend_of_record\n\
             SF:node_modules/lib.js\nDA:1,1\nend_of_record\n\
             SF:../../../outside.ts\nDA:1,1\nend_of_record\n",
            second.display()
        );
        let coverage = Coverage::parse(&data, &root, &package, SystemTime::now())?;
        assert_eq!(coverage.files.len(), 2);
        assert_eq!(coverage.label(), "50.0% · 2/4");
        let file = OpenFile::load(&first)?;
        let source = coverage.source(&file).unwrap();
        assert_eq!(source.label(), "66.7% · 2/3");
        assert_eq!(source.line(1), Some(Line::Covered));
        assert_eq!(source.line(2), Some(Line::Partial));
        assert_eq!(source.line(3), None);
        assert_eq!(source.line(4), Some(Line::Missed));
        assert_eq!(source.target, 4);
        Ok(())
    }

    #[test]
    fn suppresses_changed_buffers_after_edit_save_reopen_and_during_run() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = dunce_path(temp.path())?;
        let path = root.join("code.ts");
        fs::write(&path, "\u{feff}a\r\n")?;
        let data = "SF:code.ts\nDA:1,1\nend_of_record\n";
        let mut file = OpenFile::load(&path)?;
        let stale = Coverage::parse(data, &root, &root, SystemTime::UNIX_EPOCH)?;
        assert!(stale.source(&file).is_none());
        let coverage = Coverage::parse(data, &root, &root, SystemTime::now())?;
        assert!(coverage.source(&file).is_some());
        file.document
            .replace_and_select(0..0, "x\n", editor_core::Selection::caret(2));
        assert!(coverage.source(&file).is_none());
        let SaveOutcome::Saved(saved) = file.save_job().run()? else {
            panic!()
        };
        file.mark_saved(saved);
        assert!(!file.dirty());
        assert!(coverage.source(&file).is_none());
        assert!(coverage.source(&OpenFile::load(&path)?).is_none());
        Ok(())
    }

    #[test]
    fn rejects_empty_invalid_and_incomplete_records() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = dunce_path(temp.path())?;
        fs::write(root.join("x.ts"), "x")?;
        for data in [
            "",
            "SF:x.ts\nDA:1,1",
            "SF:x.ts\nDA:0,1\nend_of_record",
            "SF:x.ts\nDA:1,?\nend_of_record",
            "SF:x.ts\nend_of_record",
        ] {
            assert!(Coverage::parse(data, &root, &root, SystemTime::now()).is_err());
        }
        Ok(())
    }
}
