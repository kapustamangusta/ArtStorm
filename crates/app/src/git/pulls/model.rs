use anyhow::{Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};

pub const PAGE_SIZE: usize = 30;

#[derive(Clone, Deserialize)]
pub struct User {
    pub login: String,
}

#[derive(Clone, Deserialize)]
pub struct Branch {
    pub sha: String,
    #[serde(rename = "ref")]
    pub name: String,
}

#[derive(Clone, Deserialize)]
pub struct Pull {
    pub number: u64,
    pub title: String,
    pub user: Option<User>,
    pub body: Option<String>,
    pub head: Branch,
    pub base: Branch,
    #[serde(default)]
    pub draft: bool,
    pub merged_at: Option<String>,
    pub state: String,
}
impl Pull {
    pub fn status(&self) -> &'static str {
        if self.merged_at.is_some() {
            "Слит"
        } else if self.state == "closed" {
            "Закрыт"
        } else if self.draft {
            "Черновик"
        } else {
            "Открыт"
        }
    }
}

#[derive(Deserialize)]
pub struct File {
    pub filename: String,
    pub previous_filename: Option<String>,
    pub additions: usize,
    pub deletions: usize,
    pub patch: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "UPPERCASE")]
pub enum Side {
    Left,
    Right,
}

#[derive(Deserialize)]
pub struct Note {
    pub id: u64,
    pub user: Option<User>,
    pub body: Option<String>,
    pub created_at: Option<String>,
    pub submitted_at: Option<String>,
    pub state: Option<String>,
    pub in_reply_to_id: Option<u64>,
    pub path: Option<String>,
    pub side: Option<Side>,
    pub line: Option<usize>,
    pub original_line: Option<usize>,
    pub diff_hunk: Option<String>,
}

impl Note {
    pub fn date(&self) -> &str {
        self.created_at
            .as_deref()
            .or(self.submitted_at.as_deref())
            .unwrap_or_default()
    }

    pub fn label(&self) -> String {
        let path = self.path.as_deref().unwrap_or_default();
        let sign = if self.side == Some(Side::Left) {
            "−"
        } else {
            "+"
        };
        match (self.line, self.original_line) {
            (Some(line), _) => format!("{path} · {sign}{line}"),
            (None, Some(old)) => format!("{path} · {sign}{old} · устарело"),
            _ => path.to_owned(),
        }
    }
}

pub struct Details {
    pub pr: Pull,
    pub files: Vec<File>,
    pub notes: Vec<Note>,
}

impl Details {
    pub fn new(pr: Pull, files: Vec<File>, mut notes: Vec<Note>) -> Self {
        notes.sort_by(|a, b| a.date().cmp(b.date()));
        // Replies point at the first review comment, even when replying to another reply.
        let mut replies = std::collections::HashMap::<u64, Vec<Note>>::new();
        let mut roots = vec![];
        for n in notes {
            if let Some(id) = n.in_reply_to_id {
                replies.entry(id).or_default().push(n)
            } else {
                roots.push(n)
            }
        }
        let mut notes = Vec::new();
        for n in roots {
            let children = if n.path.is_some() {
                replies.remove(&n.id)
            } else {
                None
            };
            notes.push(n);
            if let Some(group) = children {
                notes.extend(group)
            }
        }
        notes.extend(replies.into_values().flatten());
        Self { pr, files, notes }
    }

    pub fn file(&self, i: usize) -> Patch {
        let file = &self.files[i];
        Patch::new(Some(i), &file.filename, file.patch.as_deref())
    }

    pub fn jump(&self, n: &Note) -> Patch {
        let path = n.path.as_deref().unwrap_or_default();
        let side = n.side.unwrap_or(Side::Right);
        if let Some(i) = self
            .files
            .iter()
            .position(|f| f.filename == path)
            .or_else(|| {
                self.files
                    .iter()
                    .position(|f| f.previous_filename.as_deref() == Some(path))
            })
        {
            let mut current = self.file(i);
            if let Some(line) = n.line {
                if current.select(side, line) {
                    return current;
                }
            } else if n.original_line.is_none() {
                return current;
            }
        }
        // Never treat original_line as a coordinate in a newer revision.
        let mut old = Patch::new(None, path, n.diff_hunk.as_deref());
        if let Some(line) = n.original_line.or(n.line) {
            old.select(side, line);
        }
        old
    }
}

pub struct Row {
    pub old: Option<usize>,
    pub new: Option<usize>,
    pub text: String,
}

impl Row {
    pub fn anchor(&self) -> Option<(Side, usize)> {
        self.new
            .map(|v| (Side::Right, v))
            .or_else(|| self.old.map(|v| (Side::Left, v)))
    }
}

pub struct Patch {
    pub file: Option<usize>,
    pub path: String,
    pub rows: Vec<Row>,
    pub selected: Option<usize>,
    pub widest: Option<usize>,
}

impl Patch {
    fn new(file: Option<usize>, path: &str, text: Option<&str>) -> Self {
        let mut cursor = None;
        let mut rows = Vec::new();
        for line in text.unwrap_or_default().lines() {
            let mut row = Row {
                old: None,
                new: None,
                text: line.replace('\t', "    "),
            };
            if let Some(header) = line.strip_prefix("@@ ") {
                let mut fields = header.split_whitespace();
                let start = |field: &str, sign| {
                    field
                        .strip_prefix(sign)?
                        .split(',')
                        .next()?
                        .parse::<usize>()
                        .ok()
                };
                cursor = fields
                    .next()
                    .and_then(|a| Some((start(a, '-')?, start(fields.next()?, '+')?)));
            } else if let Some((old, new)) = &mut cursor {
                let kind = line.as_bytes().first();
                if matches!(kind, Some(b'-' | b' ')) {
                    row.old = Some(*old);
                    *old = old.saturating_add(1);
                }
                if matches!(kind, Some(b'+' | b' ')) {
                    row.new = Some(*new);
                    *new = new.saturating_add(1);
                }
            }
            rows.push(row);
        }
        let widest = rows
            .iter()
            .enumerate()
            .max_by_key(|(_, r)| r.text.chars().count())
            .map(|(i, _)| i);
        Self {
            file,
            path: path.into(),
            rows,
            selected: None,
            widest,
        }
    }
    fn select(&mut self, side: Side, line: usize) -> bool {
        self.selected = self.rows.iter().position(|r| {
            let number = match side {
                Side::Left => r.old,
                Side::Right => r.new,
            };
            number == Some(line)
        });
        self.selected.is_some()
    }
}

#[derive(Clone, Default, PartialEq, Eq, Hash, Debug)]
pub enum Target {
    #[default]
    General,
    Reply(u64),
    Line {
        head: String,
        base: String,
        path: String,
        side: Side,
        line: usize,
    },
}

impl Target {
    pub fn label(&self) -> String {
        match self {
            Self::General => "Общий комментарий".into(),
            Self::Reply(id) => format!("Ответ на комментарий #{id}"),
            Self::Line {
                path, line, side, ..
            } => format!(
                "{path} · {}{line}",
                if *side == Side::Left { "−" } else { "+" }
            ),
        }
    }

    pub fn payload(&self, number: u64, text: &str) -> Result<(String, Value)> {
        if text.trim().is_empty() {
            bail!("Введите комментарий")
        }
        let endpoint = format!("pulls/{number}/comments");
        Ok(match self {
            Self::General => (format!("issues/{number}/comments"), json!({"body":text})),
            Self::Reply(id) => (endpoint, json!({"body":text,"in_reply_to":id})),
            Self::Line {
                head,
                path,
                side,
                line,
                ..
            } => (
                endpoint,
                json!({"body":text,"commit_id":head,"path":path,"line":line,"side":if *side==Side::Left {"LEFT"}else{"RIGHT"}}),
            ),
        })
    }
}
