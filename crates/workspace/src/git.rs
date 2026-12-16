use std::{
    path::{Path, PathBuf},
    process::{Command, Output},
};

use anyhow::{Context, Result, bail};

#[derive(Clone, Debug)]
pub struct Change {
    pub path: PathBuf,
    pub status: String,
}

pub fn status(root: &Path) -> Result<Vec<Change>> {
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
            "--porcelain=v1",
            "-z",
            "--no-renames",
            "--untracked-files=all",
            "--",
            ".",
        ])
        .output()
        .context("Не удалось получить статус Git")?;
    check(&output, false)?;
    parse_status(&output.stdout, prefix)
}

fn parse_status(bytes: &[u8], prefix: &[u8]) -> Result<Vec<Change>> {
    bytes
        .split(|byte| *byte == 0)
        .filter(|row| !row.is_empty())
        .map(|row| {
            let Some((state, tail)) = row.split_at_checked(3) else {
                bail!("Некорректный ответ git status");
            };
            let Some(path) = tail.strip_prefix(prefix) else {
                bail!("Git вернул путь вне рабочей папки");
            };
            if state[2] != b' ' || path.is_empty() {
                bail!("Некорректная запись git status");
            }
            #[cfg(unix)]
            let path = {
                use std::os::unix::ffi::OsStrExt;
                PathBuf::from(std::ffi::OsStr::from_bytes(path))
            };
            #[cfg(not(unix))]
            let path = PathBuf::from(std::str::from_utf8(path).context("Путь Git не в UTF-8")?);
            Ok(Change {
                path,
                status: String::from_utf8_lossy(&state[..2]).into_owned(),
            })
        })
        .collect()
}

#[derive(Default)]
pub struct Diff {
    pub sections: Vec<(&'static str, String)>,
    pub truncated: bool,
}

pub fn diff(root: &Path, change: &Change) -> Result<Diff> {
    let mut diff = Diff::default();
    if change.status == "??" {
        let output = command(root)
            .args([
                "diff",
                "--no-index",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                "--",
                "/dev/null",
            ])
            .arg(root.join(&change.path))
            .output()?;
        check(&output, true)?;
        diff.push("Новый файл", &output.stdout);
    } else {
        for (staged, label) in [(true, "В индексе"), (false, "В рабочей копии")]
        {
            let mut git = command(root);
            git.args([
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                "--relative",
            ]);
            if staged {
                git.arg("--cached");
            }
            let output = git.arg("--").arg(&change.path).output()?;
            check(&output, false)?;
            diff.push(label, &output.stdout);
        }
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
        let text = String::from_utf8_lossy(&output[..output.len().min(MAX_BYTES)]);
        let end = text
            .match_indices('\n')
            .nth(MAX_LINES - 1)
            .map_or(text.len(), |(byte, _)| byte + 1);
        self.truncated |= output.len() > MAX_BYTES || end < text.len();
        self.sections.push((label, text[..end].to_owned()));
    }
}

fn command(root: &Path) -> Command {
    let mut command = Command::new("git");
    command.current_dir(root).args([
        "--no-optional-locks",
        "--literal-pathspecs",
        "-c",
        "core.fsmonitor=false",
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
        bail!("Git: {}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_index_and_worktree_status_for_nested_paths() {
        let changes = parse_status(
            "MM src/файл с пробелами.rs\0?? src/new.rs\0".as_bytes(),
            b"src/",
        )
        .unwrap();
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

        let changes = status(&nested)?;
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
