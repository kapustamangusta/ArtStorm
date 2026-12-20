use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum View {
    History,
    Branches,
}

#[derive(Clone)]
pub struct Revision {
    pub name: String,
    pub description: String,
    pub id: String,
    parent: Option<String>,
}

impl Revision {
    pub fn short_id(&self) -> &str {
        &self.id[..8]
    }
}

fn oid(bytes: &[u8]) -> Result<String> {
    if !matches!(bytes.len(), 40 | 64) || !bytes.iter().all(u8::is_ascii_hexdigit) {
        bail!("Некорректный идентификатор коммита");
    }
    Ok(String::from_utf8(bytes.to_vec())?)
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).trim_end().to_owned()
}

pub fn list(root: &Path, view: View, limit: usize) -> Result<Vec<Revision>> {
    let head = command(root)
        .args(["rev-parse", "--show-prefix", "--verify", "--quiet", "HEAD"])
        .output()?;
    if head.status.code() == Some(1) {
        return Ok(Vec::new());
    }
    check(&head, false)?;
    let head = head.stdout.trim_ascii_end();
    let split = head
        .iter()
        .rposition(|&b| b == b'\n')
        .context("Нет префикса Git")?;
    let id = oid(&head[split + 1..])?;
    let mut rows = Vec::new();
    match view {
        View::History => {
            let mut log = command(root);
            log.args([
                "log",
                "--no-show-signature",
                "--no-notes",
                "--no-decorate",
                "--no-color",
                "-z",
                "--format=%H%x00%P%x00%an%x00%as%x00%s%x00%b",
            ])
            .arg(format!("--max-count={limit}"))
            .args([&id, "--"]);
            // A path filter at the repository root would hide empty commits
            // and simplify merges out of the log.
            if split != 0 {
                log.arg(".");
            }
            let output = log.output()?;
            check(&output, false)?;
            let fields: Vec<_> = output.stdout.split(|&b| b == 0).collect();
            for record in fields.chunks_exact(6) {
                let parents = record[1].split(|&b| b == b' ').next().unwrap_or_default();
                let parent = (!parents.is_empty()).then(|| oid(parents)).transpose()?;
                let description = format!(
                    "{} · {}\n{}",
                    text(record[2]),
                    text(record[3]),
                    text(record[5])
                );
                rows.push(Revision {
                    id: oid(record[0])?,
                    parent,
                    name: text(record[4]),
                    description: description.trim_end().to_owned(),
                });
            }
        }
        View::Branches => {
            let output = command(root)
                .args([
                    "for-each-ref",
                    "--sort=refname",
                    "--format=%(objectname)%00%(refname:short)%00%(symref)%00%(HEAD)%00%(subject)",
                    "refs/heads",
                    "refs/remotes",
                ])
                .output()?;
            check(&output, false)?;
            let mut head = Revision {
                id,
                name: "HEAD".into(),
                description: String::new(),
                parent: None,
            };
            for row in output
                .stdout
                .split(|&b| b == b'\n')
                .filter(|row| !row.is_empty())
            {
                let fields: Vec<_> = row.splitn(5, |&b| b == 0).collect();
                if fields.len() != 5 || !fields[2].is_empty() {
                    continue;
                }
                let revision = Revision {
                    id: oid(fields[0])?,
                    name: text(fields[1]),
                    description: text(fields[4]),
                    parent: None,
                };
                if fields[3] == b"*" {
                    head.name = format!("HEAD · {}", revision.name);
                    head.description = revision.description;
                } else {
                    rows.push(revision);
                }
            }
            rows.insert(0, head);
        }
    }
    Ok(rows)
}

pub struct File {
    pub path: PathBuf,
    pub status: String,
}

#[derive(Clone)]
pub struct Range {
    from: Option<String>,
    to: String,
}

pub struct Comparison {
    pub range: Range,
    pub summary: String,
    pub files: Vec<File>,
}

impl Range {
    fn command(&self, root: &Path, patch: bool) -> Command {
        let mut git = command(root);
        git.args([
            "diff-tree",
            "-r",
            "--root",
            "--no-commit-id",
            "--relative",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
        ]);
        if patch {
            git.arg("--patch");
        } else {
            git.args(["--name-status", "-z"]);
        }
        if let Some(from) = &self.from {
            git.arg(from);
        }
        git.arg(&self.to).arg("--");
        git
    }

    pub fn diff(&self, root: &Path, path: &Path) -> Result<Diff> {
        let output = self.command(root, true).arg(path).output()?;
        check(&output, false)?;
        let mut diff = Diff::default();
        diff.push("Изменения файла", &output.stdout);
        Ok(diff)
    }
}

// Pin both endpoints to the objects shown in the list. A background fetch
// cannot silently switch the selected file to a different comparison.
pub fn compare(root: &Path, base: Option<&Revision>, target: &Revision) -> Result<Comparison> {
    let (from, summary) = if let Some(base) = base {
        let output = command(root)
            .args(["rev-list", "--left-right", "--count"])
            .arg(format!("{}...{}", base.id, target.id))
            .arg("--")
            .output()?;
        check(&output, false)?;
        let counts = text(&output.stdout);
        let (left, right) = counts.split_once('\t').context("Нет статистики веток")?;
        (
            Some(base.id.clone()),
            format!(
                "{} → {}   ·   Уникальные коммиты слева {left}, справа {right}",
                base.name, target.name
            ),
        )
    } else {
        let label = target
            .parent
            .as_ref()
            .map_or_else(|| "Пустое дерево".to_owned(), |id| id[..8].to_owned());
        (
            target.parent.clone(),
            format!(
                "{label} → {}   ·   {}\n{}",
                target.short_id(),
                target.name,
                target.description
            ),
        )
    };
    let range = Range {
        from,
        to: target.id.clone(),
    };
    let output = range.command(root, false).arg(".").output()?;
    check(&output, false)?;
    let mut files = Vec::new();
    let mut fields = output.stdout.split(|&b| b == 0);
    while let Some(state) = fields.next().filter(|s| !s.is_empty()) {
        let path = fields
            .next()
            .filter(|p| !p.is_empty())
            .context("Git не вернул путь файла")?;
        files.push(File {
            path: git_path(path)?,
            status: text(state),
        });
    }
    Ok(Comparison {
        range,
        summary,
        files,
    })
}
