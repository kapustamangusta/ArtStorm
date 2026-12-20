pub mod branches;
pub mod conflicts;
mod hunks;
pub mod revisions;
pub use hunks::{Hunk, update_hunk};

use std::{
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
    io::{Seek, Write},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

use anyhow::{Context, Result, bail};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub path: PathBuf,
    pub status: String,
    index: Vec<u8>,
    conflict: bool,
    sides: Option<[Option<String>; 2]>,
    submodule: bool,
}

impl Change {
    pub fn staged(&self) -> bool {
        !self.conflict && !matches!(self.status.as_bytes()[0], b' ' | b'?')
    }

    pub fn can_stage(&self) -> bool {
        !self.conflict && !self.submodule && self.status.as_bytes()[1] != b' '
    }

    pub fn conflict(&self) -> bool {
        self.conflict
    }
}

#[derive(Default)]
pub struct Status {
    pub changes: Vec<Change>,
    pub branch: String,
    pub repository: PathBuf,
    pub staged_count: usize,
    merge_head: Vec<u8>,
    head: Vec<u8>,
    outside: bool,
    conflicts: bool,
}

impl Status {
    pub fn merging(&self) -> bool {
        !self.merge_head.is_empty()
    }
    pub fn has_conflicts(&self) -> bool {
        self.conflicts
    }
    pub fn repository_blocker(&self) -> Option<&'static str> {
        if self.conflicts && !self.changes.iter().any(Change::conflict) {
            Some("Есть конфликты вне проекта. Откройте корень репозитория")
        } else if self.conflicts {
            Some("Сначала разрешите конфликты Git")
        } else if self.outside {
            Some("В индексе есть файлы вне проекта. Откройте корень репозитория")
        } else {
            None
        }
    }

    pub fn commit_blocker(&self) -> Option<&'static str> {
        self.repository_blocker().or_else(|| {
            (self.staged_count == 0 && !self.merging())
                .then_some("Добавьте файлы в индекс через Stage")
        })
    }

    fn staged_entries(&self) -> impl Iterator<Item = (&Path, &[u8])> {
        self.changes
            .iter()
            .filter(|c| c.staged())
            .map(|c| (c.path.as_path(), c.index.as_slice()))
    }
}

pub fn status(root: &Path) -> Result<Status> {
    let prefix = command(root)
        .args(["rev-parse", "--show-prefix"])
        .output()
        .context("Не удалось запустить Git")?;
    check(&prefix, false)?;
    let prefix = prefix.stdout.strip_suffix(b"\n").unwrap_or(&prefix.stdout);
    let prefix = prefix.strip_suffix(b"\r").unwrap_or(prefix);

    let output = command(root)
        .args([
            "status",
            "--porcelain=v2",
            "--branch",
            "--no-ahead-behind",
            "--ignore-submodules=none",
            "-z",
            "--no-renames",
            "--untracked-files=all",
        ])
        .output()
        .context("Не удалось получить статус Git")?;
    check(&output, false)?;
    let mut status = parse_status(&output.stdout, prefix)?;
    let merge = command(root)
        .args(["rev-parse", "--verify", "--quiet", "MERGE_HEAD"])
        .output()?;
    if merge.status.code() != Some(1) {
        check(&merge, false)?;
        status.merge_head = merge.stdout;
    }
    status.repository = root
        .ancestors()
        .nth(prefix.iter().filter(|&&b| b == b'/').count())
        .context("Не найден корень Git")?
        .to_owned();
    Ok(status)
}

fn git_path(bytes: &[u8]) -> Result<PathBuf> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Ok(PathBuf::from(std::ffi::OsStr::from_bytes(bytes)))
    }
    #[cfg(not(unix))]
    Ok(PathBuf::from(
        std::str::from_utf8(bytes).context("Путь Git не в UTF-8")?,
    ))
}

fn parse_status(bytes: &[u8], prefix: &[u8]) -> Result<Status> {
    let mut result = Status::default();
    let mut deletions = HashMap::<PathBuf, usize>::new();
    for row in bytes.split(|byte| *byte == 0).filter(|row| !row.is_empty()) {
        if let Some(head) = row.strip_prefix(b"# branch.oid ") {
            result.head = head.to_vec();
            continue;
        }
        if let Some(branch) = row.strip_prefix(b"# branch.head ") {
            result.branch = String::from_utf8_lossy(branch).into_owned();
            continue;
        }
        // Porcelain v2 carries the mode and object ID in the index, even
        // when an external add leaves both status letters unchanged.
        let count = match row[0] {
            b'#' => continue,
            b'1' => 9,
            b'u' => 11,
            b'?' => 2,
            _ => bail!("Неизвестный ответ git status"),
        };
        let fields: Vec<_> = row.splitn(count, |&b| b == b' ').collect();
        if fields.len() != count
            || fields[count - 1].is_empty()
            || (count > 2 && fields[1].len() != 2)
        {
            bail!("Некорректная запись git status");
        }
        let conflict = row[0] == b'u';
        result.conflicts |= conflict;
        let status = if count == 2 {
            "??".to_owned()
        } else {
            String::from_utf8_lossy(fields[1]).replace('.', " ")
        };
        let Some(path) = fields[count - 1].strip_prefix(prefix) else {
            // git commit operates on the whole repository, even from a subdirectory.
            result.outside |= count == 9 && fields[1][0] != b'.';
            continue;
        };
        let path = git_path(path)?;
        // A staged deletion followed by recreating the file produces two
        // records, a tracked deletion and an untracked file at the same path.
        if status == "D " {
            deletions.insert(path.clone(), result.changes.len());
        } else if status == "??"
            && let Some(&index) = deletions.get(&path)
        {
            result.changes[index].status = "D?".to_owned();
            continue;
        }
        let change = Change {
            path,
            status,
            index: if conflict {
                fields[3..10].concat()
            } else if count == 9 {
                [fields[4], fields[7]].concat()
            } else {
                Vec::new()
            },
            conflict,
            sides: (conflict
                && fields[3..6]
                    .iter()
                    .all(|m| matches!(*m, b"000000" | b"100644" | b"100755")))
            .then(|| {
                [8, 9].map(|i| {
                    (!fields[i].iter().all(|&b| b == b'0'))
                        .then(|| String::from_utf8_lossy(fields[i]).into_owned())
                })
            }),
            submodule: count != 2 && fields[2].starts_with(b"S"),
        };
        result.staged_count += usize::from(change.staged());
        result.changes.push(change);
    }
    Ok(result)
}

#[derive(Default)]
pub struct Diff {
    pub conflict: Option<std::sync::Arc<conflicts::Conflict>>,
    pub sections: Vec<(&'static str, String)>,
    pub hunks: Vec<Hunk>,
    pub truncated: bool,
    pub fingerprint: u64,
}

pub fn diff(root: &Path, change: &Change) -> Result<Diff> {
    let mut diff = Diff::default();
    if change.conflict && change.sides.is_some() {
        let conflict = conflicts::read(root, change)?;
        diff.fingerprint = conflict.fingerprint();
        diff.conflict = Some(std::sync::Arc::new(conflict));
        return Ok(diff);
    }
    if change.status != "??" {
        for (staged, label) in [(true, "В индексе"), (false, "В рабочей копии")]
        {
            if !staged && change.status == "D?" {
                continue;
            }
            let mut git = command(root);
            git.args([
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                "--no-relative",
                "--src-prefix=a/",
                "--dst-prefix=b/",
                "--unified=3",
                "--full-index",
                "--no-renames",
            ]);
            if staged {
                git.arg("--cached");
            }
            let output = git.arg("--").arg(&change.path).output()?;
            check(&output, false)?;
            let action = if staged {
                IndexAction::Unstage
            } else {
                IndexAction::Stage
            };
            diff.push_working(label, &output.stdout, change, action);
        }
    }
    if change.status.ends_with('?') {
        let output = command(root)
            .args([
                "diff",
                "--no-index",
                "--full-index",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                "--",
                "/dev/null",
            ])
            .arg(Path::new(".").join(&change.path))
            .output()?;
        check(&output, true)?;
        diff.push_working("Новый файл", &output.stdout, change, IndexAction::Stage);
    }
    if diff.truncated {
        diff.hunks.clear();
    }
    Ok(diff)
}

impl Diff {
    pub fn lines(&self) -> impl Iterator<Item = (&str, bool)> {
        self.sections.iter().flat_map(|(label, text)| {
            std::iter::once((*label, true)).chain(text.lines().map(|line| (line, false)))
        })
    }

    fn push(&mut self, label: &'static str, output: &[u8]) {
        const MAX_BYTES: usize = 256 * 1024;
        const MAX_LINES: usize = 2000;
        if output.is_empty() {
            return;
        }
        let mut hash = DefaultHasher::new();
        (self.fingerprint, label, output).hash(&mut hash);
        self.fingerprint = hash.finish();
        let text = String::from_utf8_lossy(&output[..output.len().min(MAX_BYTES)]);
        let end = text
            .match_indices('\n')
            .nth(MAX_LINES - 1)
            .map_or(text.len(), |(byte, _)| byte + 1);
        self.truncated |= output.len() > MAX_BYTES || end < text.len();
        self.sections.push((label, text[..end].to_owned()));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IndexAction {
    Stage,
    Unstage,
}

pub fn update_index(
    root: &Path,
    change: &Change,
    preview: u64,
    action: IndexAction,
) -> Result<String> {
    let current = status(root)?;
    if !current.changes.contains(change) || diff(root, change)?.fingerprint != preview {
        bail!("Изменения устарели. Проверьте обновлённый diff");
    }
    let file = root.join(&change.path);
    if std::fs::symlink_metadata(&file).is_ok_and(|m| m.is_dir()) {
        bail!("Действие над каталогом недоступно");
    }
    let mut git = command(root);
    match action {
        IndexAction::Stage if change.can_stage() => git.args(["add", "--"]),
        // Path-limited reset also works before the first commit and never writes the worktree.
        IndexAction::Unstage if change.staged() => git.args(["reset", "-q", "--"]),
        _ => bail!("Действие недоступно для выбранного файла"),
    };
    let output = git.arg(&change.path).output()?;
    check(&output, false)?;
    Ok(output_text(&output))
}

pub fn commit(root: &Path, preview: &Status, message: &str) -> Result<String> {
    if message.trim().is_empty() || message.contains('\0') {
        bail!("Введите сообщение коммита");
    }
    if let Some(reason) = preview.commit_blocker() {
        bail!(reason);
    }
    let mut input = tempfile::tempfile()?;
    input.write_all(message.as_bytes())?;
    input.rewind()?;
    let current = status(root)?;
    if current.commit_blocker().is_some()
        || preview.head != current.head
        || preview.merge_head != current.merge_head
        || preview.branch != current.branch
        || preview.repository != current.repository
        || !preview.staged_entries().eq(current.staged_entries())
    {
        bail!("Ветка или индекс изменились. Проверьте состав коммита");
    }
    let output = command(root)
        .args(["commit", "--file=-"])
        .stdin(Stdio::from(input))
        .output()
        .context("Не удалось запустить git commit")?;
    check(&output, false)?;
    Ok(output_text(&output))
}

fn command(root: &Path) -> Command {
    let mut command = Command::new("git");
    command.current_dir(root).args([
        "--no-optional-locks",
        "--literal-pathspecs",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.quotePath=false",
    ]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    command
}

fn check(output: &Output, allow_differences: bool) -> Result<()> {
    if !output.status.success() && !(allow_differences && output.status.code() == Some(1)) {
        bail!("Git ({}): {}", output.status, output_text(output));
    }
    Ok(())
}

fn output_text(output: &Output) -> String {
    [&output.stderr, &output.stdout]
        .map(|bytes| redact_urls(String::from_utf8_lossy(bytes).trim()))
        .join("\n")
        .trim()
        .to_owned()
}

// Remote errors can echo the URL, including embedded credentials.
fn redact_urls(text: &str) -> String {
    let mut result = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once("://") {
        result.push_str(before);
        result.push_str("://");
        let end = after.find(char::is_whitespace).unwrap_or(after.len());
        let (url, tail) = after.split_at(end);
        let host_end = url.find(['/', '?', '#']).unwrap_or(url.len());
        let start = url[..host_end].rfind('@').map_or(0, |i| i + 1);
        let end = url.find(['?', '#']).unwrap_or(url.len());
        result.push_str(&url[start..end]);
        rest = tail;
    }
    result.push_str(rest);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repository() -> Result<tempfile::TempDir> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        check(&command(root).args(["init", "-q"]).output()?, false)?;
        for (key, value) in [
            ("user.name", "Test"),
            ("user.email", "test@example.org"),
            ("commit.gpgsign", "false"),
            ("core.hooksPath", ".git/no-hooks"),
            ("core.autocrlf", "false"),
        ] {
            check(&command(root).args(["config", key, value]).output()?, false)?;
        }
        Ok(dir)
    }

    fn apply(root: &Path, action: IndexAction) -> Result<()> {
        let change = &status(root)?.changes[0];
        update_index(root, change, diff(root, change)?.fingerprint, action)?;
        Ok(())
    }

    #[test]
    fn stages_and_reverses_independent_hunks_in_nested_project() -> Result<()> {
        let dir = repository()?;
        let root = &dir.path().join("вложенная папка");
        std::fs::create_dir(root)?;
        let file = root.join("тест [a].txt");
        let text = |first: &str, last: &str| {
            format!("{first}\r\n1\r\n2\r\n3\r\n4\r\n5\r\n6\r\n7\r\n8\r\n{last}")
        };
        std::fs::write(&file, text("old", "end"))?;
        apply(root, IndexAction::Stage)?;
        commit(root, &status(root)?, "base")?;
        std::fs::write(&file, text("new", "tail"))?;
        let change = &status(root)?.changes[0];
        let before = diff(root, change)?;
        assert_eq!(before.hunks.len(), 2);
        std::fs::write(&file, text("new", "different"))?;
        assert!(update_hunk(root, change, before.fingerprint, 0, IndexAction::Stage).is_err());
        assert_eq!(status(root)?.staged_count, 0);
        std::fs::write(&file, text("new", "tail"))?;
        apply(root, IndexAction::Stage)?;
        let staged = &status(root)?.changes[0];
        let preview = diff(root, staged)?;
        update_hunk(root, staged, preview.fingerprint, 1, IndexAction::Unstage)?;
        let mixed = &status(root)?.changes[0];
        let preview = diff(root, mixed)?;
        assert_eq!(preview.hunks.len(), 2);
        assert!(preview.sections[0].1.contains("+new"));
        assert!(preview.sections[1].1.contains("+tail"));
        assert!(update_hunk(root, staged, before.fingerprint, 0, IndexAction::Unstage).is_err());
        commit(root, &status(root)?, "first")?;
        let last = &status(root)?.changes[0];
        let preview = diff(root, last)?;
        update_hunk(root, last, preview.fingerprint, 0, IndexAction::Stage)?;
        commit(root, &status(root)?, "second")?;
        assert!(status(root)?.changes.is_empty());
        assert_eq!(std::fs::read_to_string(&file)?, text("new", "tail"));
        Ok(())
    }

    #[test]
    fn isolated_hunk_uses_index_coordinates_with_repeated_context() -> Result<()> {
        let dir = repository()?;
        let root = dir.path();
        let file = root.join("repeat.txt");
        let initial = format!("head\n{}", "same\n".repeat(60));
        std::fs::write(&file, &initial)?;
        apply(root, IndexAction::Stage)?;
        commit(root, &status(root)?, "initial")?;
        let tail = format!("{}marker\n{}", "same\n".repeat(20), "same\n".repeat(40));
        let inserted = "prefix\n".repeat(10);
        std::fs::write(&file, format!("{inserted}head\n{tail}"))?;
        let change = &status(root)?.changes[0];
        let preview = diff(root, change)?;
        assert_eq!(preview.hunks.len(), 2);
        update_hunk(root, change, preview.fingerprint, 1, IndexAction::Stage)?;
        let staged = command(root).args(["show", ":repeat.txt"]).output()?;
        assert_eq!(
            String::from_utf8(staged.stdout)?
                .lines()
                .position(|line| line == "marker")
                .unwrap(),
            21
        );
        apply(root, IndexAction::Stage)?;
        let change = &status(root)?.changes[0];
        let preview = diff(root, change)?;
        update_hunk(root, change, preview.fingerprint, 1, IndexAction::Unstage)?;
        let staged = command(root).args(["show", ":repeat.txt"]).output()?;
        assert_eq!(staged.stdout, format!("{inserted}{initial}").as_bytes());

        // Commit the marker, then remove it while also inserting the prefix.
        // Reversing just that deletion must restore it at line 32.
        std::fs::write(&file, format!("head\n{tail}"))?;
        apply(root, IndexAction::Stage)?;
        commit(root, &status(root)?, "marker")?;
        std::fs::write(&file, format!("{inserted}{initial}"))?;
        apply(root, IndexAction::Stage)?;
        let change = &status(root)?.changes[0];
        let preview = diff(root, change)?;
        update_hunk(root, change, preview.fingerprint, 1, IndexAction::Unstage)?;
        let staged = command(root).args(["show", ":repeat.txt"]).output()?;
        assert_eq!(staged.stdout, format!("{inserted}head\n{tail}").as_bytes());
        Ok(())
    }

    #[test]
    fn skips_hunk_actions_for_incomplete_or_binary_previews() -> Result<()> {
        let dir = repository()?;
        let root = dir.path();
        let file = root.join("large.txt");
        std::fs::write(&file, "row\n".repeat(2050))?;
        let change = &status(root)?.changes[0];
        let preview = diff(root, change)?;
        assert!(preview.truncated);
        assert!(preview.hunks.is_empty());
        std::fs::write(&file, b"binary\0data")?;
        assert!(diff(root, change)?.hunks.is_empty());
        Ok(())
    }

    #[test]
    fn history_and_branch_tips_ignore_dirty_worktree() -> Result<()> {
        use revisions::{View, compare, list};
        let dir = repository()?;
        let root = dir.path();
        assert!(list(root, View::History, 10)?.is_empty());
        let nested = root.join("src");
        std::fs::create_dir(&nested)?;
        let file = nested.join("имя файла.txt");
        std::fs::write(&file, "initial\n")?;
        apply(root, IndexAction::Stage)?;
        commit(root, &status(root)?, "Начало")?;
        check(
            &command(root).args(["branch", "feature/test"]).output()?,
            false,
        )?;
        std::fs::write(&file, "next\n")?;
        apply(root, IndexAction::Stage)?;
        commit(root, &status(root)?, "Продолжение\n\nОписание")?;
        std::fs::write(&file, "dirty\n")?;
        let history = list(&nested, View::History, 5)?;
        assert_eq!(history.len(), 2);
        assert!(history[0].description.contains("Описание"));
        let first = compare(&nested, None, &history[1])?;
        assert_eq!(first.files[0].status, "A");
        assert_eq!(first.files[0].path, Path::new("имя файла.txt"));
        assert!(
            first.range.diff(&nested, &first.files[0].path)?.sections[0]
                .1
                .contains("+initial")
        );
        let branches = list(root, View::Branches, 0)?;
        let base = branches.iter().find(|r| r.name == "feature/test").unwrap();
        let delta = compare(&nested, Some(base), &branches[0])?;
        assert_eq!(delta.files.len(), 1);
        let patch = delta.range.diff(&nested, &delta.files[0].path)?;
        assert!(patch.sections[0].1.contains("+next"));
        assert!(!patch.sections[0].1.contains("dirty"));
        assert!(patch.hunks.is_empty());
        let reverse = compare(&nested, Some(&branches[0]), base)?;
        assert!(
            reverse
                .range
                .diff(&nested, &reverse.files[0].path)?
                .sections[0]
                .1
                .contains("-next")
        );
        assert_eq!(std::fs::read_to_string(file)?, "dirty\n");
        check(
            &command(root)
                .args(["commit", "--allow-empty", "-qm", "Empty"])
                .output()?,
            false,
        )?;
        let latest = list(root, View::History, 1)?;
        assert_eq!(latest.len(), 1);
        assert_eq!(latest[0].name, "Empty");
        assert!(compare(root, None, &latest[0])?.files.is_empty());
        Ok(())
    }

    fn branch(root: &Path, kind: branches::Kind, name: &str, input: &str) -> Result<String> {
        let info = branches::load(root)?;
        let selected = info
            .branches
            .iter()
            .position(|b| b.name == name)
            .unwrap_or(usize::MAX);
        let plan = info.plan(kind, selected, input, info.default_remote())?;
        branches::execute(root, &info, &plan)
    }

    fn record(root: &Path, value: &str) -> Result<()> {
        std::fs::write(root.join("файл.txt"), value)?;
        apply(root, IndexAction::Stage)?;
        commit(root, &status(root)?, "change")?;
        Ok(())
    }

    #[test]
    fn remote_messages_hide_url_credentials() {
        assert_eq!(
            redact_urls("To https://user:token@host/repo?secret=1\nFrom ssh://git@host:2222/path"),
            "To https://host/repo\nFrom ssh://host:2222/path"
        );
    }

    #[test]
    fn manual_and_whole_file_resolutions_finish_merge() -> Result<()> {
        use branches::Kind::*;
        use conflicts::{Choice::*, Resolution, resolve};
        let dir = repository()?;
        let root = dir.path();
        let path = root.join("файл.txt");
        record(root, "base\n")?;
        let main = status(root)?.branch;
        branch(root, Create, "", "topic")?;
        record(root, "theirs\n")?;
        branch(root, Switch, &main, "")?;
        record(root, "ours\n")?;
        let snapshot = || -> Result<_> {
            let state = status(root)?;
            assert!(state.has_conflicts());
            Ok(diff(root, &state.changes[0])?.conflict.unwrap())
        };
        assert!(branch(root, Merge, "topic", "").is_err());
        let preview = snapshot()?;
        assert!(resolve(root, &preview, &Resolution::Manual).is_err());
        std::fs::write(&path, "custom\n")?;
        resolve(root, snapshot()?.as_ref(), &Resolution::Manual)?;
        assert_eq!(std::fs::read_to_string(&path)?, "custom\n");
        assert_eq!(status(root)?.staged_count, 1);
        branch(root, Abort, "", "")?;
        assert!(branch(root, Merge, "topic", "").is_err());
        resolve(root, snapshot()?.as_ref(), &Resolution::Whole(Theirs))?;
        assert_eq!(std::fs::read_to_string(&path)?, "theirs\n");
        branch(root, Abort, "", "")?;
        assert!(branch(root, Merge, "topic", "").is_err());
        resolve(root, snapshot()?.as_ref(), &Resolution::Whole(Ours))?;
        let state = status(root)?;
        assert_eq!(state.staged_count, 0);
        assert!(state.merging());
        commit(root, &state, "keep ours")?;
        assert!(!status(root)?.merging());
        assert_eq!(std::fs::read_to_string(&path)?, "ours\n");
        Ok(())
    }

    #[test]
    fn resolve_incoming_deletion_and_reject_stale_plan() -> Result<()> {
        use branches::Kind::*;
        use conflicts::{Choice, Resolution, resolve};
        let dir = repository()?;
        let root = dir.path();
        let path = root.join("файл.txt");
        record(root, "base\n")?;
        let info = branches::load(root)?;
        let plan = info.plan(Create, 0, "stale", 0)?;
        branch(root, Create, "", "remove")?;
        std::fs::remove_file(&path)?;
        apply(root, IndexAction::Stage)?;
        commit(root, &status(root)?, "remove")?;
        branch(root, Switch, &info.current, "")?;
        record(root, "modified\n")?;
        assert!(branches::execute(root, &info, &plan).is_err());
        assert!(branch(root, Merge, "remove", "").is_err());
        let state = status(root)?;
        let preview = diff(root, &state.changes[0])?.conflict.unwrap();
        assert!(preview.deleted(Choice::Theirs));
        resolve(root, &preview, &Resolution::Whole(Choice::Theirs))?;
        assert!(!path.exists());
        assert!(!status(root)?.has_conflicts());
        Ok(())
    }

    #[test]
    fn branch_lifecycle_and_conflict_resolution() -> Result<()> {
        use branches::Kind::*;
        use conflicts::{Choice::*, Resolution, resolve};
        let dir = repository()?;
        let root = dir.path();
        let text = |s: &str| format!("{s}1\n1\n2\n3\n4\n5\n6\n7\n8\n{s}2\n");
        record(root, &text("base"))?;
        let main = status(root)?.branch;
        branch(root, Create, "", "topic")?;
        record(root, &text("theirs"))?;
        branch(root, Rename, "topic", "feature/тест")?;
        branch(root, Switch, &main, "")?;
        assert!(branch(root, Delete, "feature/тест", "").is_err());
        record(root, &text("ours"))?;
        assert!(branch(root, Merge, "feature/тест", "").is_err());
        let state = status(root)?;
        assert!(state.merging() && state.has_conflicts());
        let conflict = diff(root, &state.changes[0])?.conflict.unwrap();
        assert_eq!(conflict.blocks.len(), 2);
        let choices = Resolution::Blocks(vec![Ours, Theirs]);
        let path = root.join("файл.txt");
        let raw = std::fs::read(&path)?;
        std::fs::write(&path, "manual")?;
        assert!(resolve(root, &conflict, &choices).is_err());
        assert_eq!(std::fs::read_to_string(&path)?, "manual");
        std::fs::write(&path, raw)?;
        resolve(root, &conflict, &choices)?;
        assert_eq!(
            std::fs::read_to_string(&path)?,
            text("ours").replace("ours2", "theirs2")
        );
        let state = status(root)?;
        assert!(!state.has_conflicts());
        commit(root, &state, "merge")?;
        branch(root, Delete, "feature/тест", "")?;
        Ok(())
    }

    #[test]
    fn push_fetch_pull_and_abort_conflict_without_force() -> Result<()> {
        use branches::Kind::*;
        let bare = tempfile::tempdir()?;
        check(
            &command(bare.path())
                .args(["init", "--bare", "-q"])
                .output()?,
            false,
        )?;
        let one = repository()?;
        let two = repository()?;
        for dir in [&one, &two] {
            check(
                &command(dir.path())
                    .args(["remote", "add", "origin"])
                    .arg(bare.path())
                    .output()?,
                false,
            )?;
        }
        let root = one.path();
        record(root, "base\n")?;
        let main = status(root)?.branch;
        branch(root, Push, "", "")?;
        let other = two.path();
        branch(other, Fetch, "", "")?;
        branch(other, Switch, &format!("origin/{main}"), "")?;
        record(other, "pushed\n")?;
        branch(other, Push, "", "")?;
        branch(root, Pull, "", "")?;
        assert_eq!(std::fs::read_to_string(root.join("файл.txt"))?, "pushed\n");
        record(root, "ours\n")?;
        record(other, "theirs\n")?;
        branch(other, Push, "", "")?;
        assert!(branch(root, Push, "", "").is_err());
        assert!(branch(root, Pull, "", "").is_err());
        assert!(status(root)?.has_conflicts());
        branch(root, Abort, "", "")?;
        assert_eq!(std::fs::read_to_string(root.join("файл.txt"))?, "ours\n");
        assert!(!status(root)?.merging());
        Ok(())
    }

    #[test]
    fn stage_unstage_and_commit_only_the_index() -> Result<()> {
        let dir = repository()?;
        let root = dir.path();
        let file = root.join("-файл [1].txt");
        std::fs::write(&file, "first\n")?;
        apply(root, IndexAction::Stage)?;
        apply(root, IndexAction::Unstage)?;
        assert_eq!(status(root)?.changes[0].status, "??");
        apply(root, IndexAction::Stage)?;
        commit(root, &status(root)?, "Начало")?;
        std::fs::write(&file, "index\n")?;
        apply(root, IndexAction::Stage)?;
        std::fs::write(&file, "worktree\n")?;
        let preview = status(root)?;
        assert_eq!(preview.changes[0].status, "MM");
        assert!(commit(root, &preview, " \n ").is_err());
        commit(root, &preview, "Заголовок\n\nОписание")?;
        assert_eq!(
            command(root)
                .args(["show", "HEAD:-файл [1].txt"])
                .output()?
                .stdout,
            b"index\n"
        );
        assert_eq!(std::fs::read(&file)?, b"worktree\n");
        assert_eq!(status(root)?.changes[0].status, " M");
        std::fs::remove_file(&file)?;
        apply(root, IndexAction::Stage)?;
        assert_eq!(status(root)?.changes[0].status, "D ");
        apply(root, IndexAction::Unstage)?;
        assert!(!file.exists());
        assert_eq!(status(root)?.changes[0].status, " D");
        Ok(())
    }

    #[test]
    fn recreated_after_staged_deletion_has_one_row_and_two_previews() -> Result<()> {
        let dir = repository()?;
        let root = dir.path();
        let file = root.join("test.txt");
        std::fs::write(&file, "old\n")?;
        apply(root, IndexAction::Stage)?;
        commit(root, &status(root)?, "Initial")?;
        std::fs::remove_file(&file)?;
        apply(root, IndexAction::Stage)?;
        std::fs::write(&file, "new\n")?;
        let snapshot = status(root)?;
        assert_eq!(snapshot.changes.len(), 1);
        assert_eq!(snapshot.staged_count, 1);
        let change = &snapshot.changes[0];
        assert!(change.staged() && change.can_stage());
        let preview = diff(root, change)?;
        assert!(preview.sections[0].1.contains("-old"));
        assert!(preview.sections[1].1.contains("+new"));
        apply(root, IndexAction::Stage)?;
        assert_eq!(status(root)?.changes[0].status, "M ");
        Ok(())
    }

    #[test]
    fn rejects_stale_binary_preview_changed_index_and_hidden_files() -> Result<()> {
        let dir = repository()?;
        let root = dir.path();
        let nested = root.join("src");
        std::fs::create_dir(&nested)?;
        let file = nested.join("image.bin");
        std::fs::write(&file, b"a\0b")?;
        let change = &status(&nested)?.changes[0];
        let preview = diff(&nested, change)?;
        std::fs::write(&file, b"a\0c")?;
        assert!(update_index(&nested, change, preview.fingerprint, IndexAction::Stage).is_err());
        apply(&nested, IndexAction::Stage)?;
        let staged = status(&nested)?;
        let staged_diff = diff(&nested, &staged.changes[0])?;
        std::fs::write(&file, b"a\0d")?;
        apply(&nested, IndexAction::Stage)?;
        assert!(
            update_index(
                &nested,
                &staged.changes[0],
                staged_diff.fingerprint,
                IndexAction::Unstage
            )
            .is_err()
        );
        assert!(commit(&nested, &staged, "stale").is_err());
        std::fs::write(root.join("other"), "outside")?;
        check(&command(root).args(["add", "other"]).output()?, false)?;
        let hidden = status(&nested)?;
        assert_eq!(hidden.changes.len(), 1);
        assert!(hidden.outside);
        assert!(commit(&nested, &hidden, "hidden").is_err());
        assert_eq!(status(root)?.changes.len(), 2);
        Ok(())
    }

    #[test]
    fn parses_index_and_worktree_status_for_nested_paths() {
        let changes = parse_status(
            "1 MM N... 100644 100644 100644 a b src/файл с пробелами.rs\0? src/new.rs\0".as_bytes(),
            b"src/",
        )
        .unwrap()
        .changes;
        assert_eq!(changes[0].path, Path::new("файл с пробелами.rs"));
        assert_eq!(changes[0].status, "MM");
        assert_eq!(changes[1].status, "??");
    }

    #[test]
    fn reads_real_index_worktree_and_untracked_diffs() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        check(&command(root).args(["init", "-q"]).output()?, false)?;
        let nested = root.join("src");
        std::fs::create_dir(&nested)?;
        let tracked = nested.join("с пробелом.rs");
        std::fs::write(&tracked, "index\n")?;
        check(
            &command(root).args(["add", "--"]).arg(&tracked).output()?,
            false,
        )?;
        std::fs::write(&tracked, "worktree\n")?;
        std::fs::write(nested.join("new.txt"), "untracked\n")?;

        let changes = status(&nested)?.changes;
        let tracked = changes.iter().find(|change| change.status == "AM").unwrap();
        assert_eq!(tracked.path, Path::new("с пробелом.rs"));
        let sections = diff(&nested, tracked)?.sections;
        assert_eq!(sections.len(), 2);
        assert!(sections[0].1.contains("+index"));
        assert!(sections[1].1.contains("+worktree"));
        let untracked = changes.iter().find(|change| change.status == "??").unwrap();
        assert!(
            diff(&nested, untracked)?.sections[0]
                .1
                .contains("+untracked")
        );
        Ok(())
    }
}
