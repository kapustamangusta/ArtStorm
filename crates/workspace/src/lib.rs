pub mod git;
pub mod search;

use std::{
    borrow::Cow,
    fs,
    hash::{DefaultHasher, Hasher},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context as _, Result};
use editor_core::{Document, Snapshot};
use ignore::{Walk, WalkBuilder};

#[derive(Clone, Copy)]
enum LineEnding {
    Lf,
    Crlf,
}

pub fn normalize(text: &str) -> Cow<'_, str> {
    if text.contains('\r') {
        Cow::Owned(text.replace("\r\n", "\n").replace('\r', "\n"))
    } else {
        Cow::Borrowed(text)
    }
}

pub struct OpenFile {
    pub path: PathBuf,
    pub document: Document,
    format: FileFormat,
    disk: Arc<[u8]>,
    disk_fingerprint: u64,
    saved_revision: u64,
}

// Compute on the I/O worker. Rendering can compare a report with the saved
// bytes in constant time, including after closing and reopening a file.
pub fn content_fingerprint(bytes: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    hasher.write(bytes);
    hasher.finish()
}

#[derive(Clone, Copy)]
struct FileFormat {
    ending: LineEnding,
    bom: bool,
}

impl OpenFile {
    pub fn load(path: &Path) -> Result<Self> {
        let path = dunce_path(path)?;
        let bytes = fs::read(&path).with_context(|| format!("Чтение {}", path.display()))?;
        Self::from_bytes(path, bytes.into())
    }

    fn from_bytes(path: PathBuf, bytes: Arc<[u8]>) -> Result<Self> {
        let text = std::str::from_utf8(&bytes).context("Файл должен быть в UTF-8")?;
        let bom = text.starts_with('\u{feff}');
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let lf_count = text.bytes().filter(|byte| *byte == b'\n').count();
        let crlf_count = text.matches("\r\n").count();
        let ending = if crlf_count > 0 && crlf_count >= lf_count - crlf_count {
            LineEnding::Crlf
        } else {
            LineEnding::Lf
        };
        Ok(Self {
            path,
            document: Document::new(&normalize(text)),
            format: FileFormat { ending, bom },
            disk_fingerprint: content_fingerprint(&bytes),
            disk: bytes,
            saved_revision: 0,
        })
    }

    pub fn dirty(&self) -> bool {
        self.document.revision() != self.saved_revision || self.document.marked_range().is_some()
    }

    pub fn disk_fingerprint(&self) -> u64 {
        self.disk_fingerprint
    }

    pub fn matches_disk_snapshot(&self, fingerprint: u64) -> bool {
        !self.dirty() && self.disk_fingerprint == fingerprint
    }

    pub fn recovery_snapshot(&self) -> Option<(Arc<[u8]>, Snapshot)> {
        (self.document.revision() != self.saved_revision)
            .then(|| (self.disk.clone(), self.document.committed_snapshot()))
    }

    pub fn recover(path: PathBuf, base: Arc<[u8]>, text: &str) -> Result<Option<Self>> {
        let mut file = Self::from_bytes(path, base)?;
        file.document.replace_and_select(
            0..file.document.len(),
            text,
            editor_core::Selection::caret(0),
        );
        if !file.dirty() {
            return Ok(None);
        }
        // A crash can interrupt cleanup after the editor has already saved the draft.
        if fs::read(&file.path)
            .is_ok_and(|bytes| bytes == file.format.encode(&file.document.snapshot()))
        {
            return Ok(None);
        }
        Ok(Some(file))
    }

    pub fn save_job(&mut self) -> SaveJob {
        self.document.commit_composition();
        SaveJob {
            path: self.path.clone(),
            expected: self.disk.clone(),
            format: self.format,
            snapshot: self.document.snapshot(),
        }
    }

    pub fn mark_saved(&mut self, saved: SavedFile) {
        self.saved_revision = saved.revision;
        self.disk_fingerprint = saved.fingerprint;
        self.disk = saved.bytes;
    }
}

pub fn dunce_path(path: &Path) -> io::Result<PathBuf> {
    dunce::canonicalize(path)
}

pub struct SaveJob {
    path: PathBuf,
    expected: Arc<[u8]>,
    format: FileFormat,
    snapshot: Snapshot,
}

pub struct SavedFile {
    revision: u64,
    fingerprint: u64,
    bytes: Arc<[u8]>,
}

pub enum SaveOutcome {
    Saved(SavedFile),
    Conflict(Option<Arc<[u8]>>),
}

impl FileFormat {
    fn encode(self, snapshot: &Snapshot) -> Vec<u8> {
        let mut bytes = Vec::new();
        if self.bom {
            bytes.extend_from_slice(b"\xef\xbb\xbf");
        }
        for chunk in snapshot.chunks() {
            match self.ending {
                LineEnding::Lf => bytes.extend_from_slice(chunk.as_bytes()),
                LineEnding::Crlf => {
                    for (index, line) in chunk.split('\n').enumerate() {
                        if index != 0 {
                            bytes.extend_from_slice(b"\r\n");
                        }
                        bytes.extend_from_slice(line.as_bytes());
                    }
                }
            }
        }
        bytes
    }
}

impl SaveJob {
    pub fn run(self) -> Result<SaveOutcome> {
        let expected = Some(self.expected.clone());
        self.run_with_expected(expected)
    }

    pub fn run_with_expected(self, expected: Option<Arc<[u8]>>) -> Result<SaveOutcome> {
        let bytes = self.format.encode(&self.snapshot);
        let mut staged = tempfile::NamedTempFile::new_in(self.path.parent().unwrap())?;
        staged.write_all(&bytes)?;
        let on_disk = match fs::read(&self.path) {
            Ok(bytes) => Some(Arc::<[u8]>::from(bytes)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error).context("Проверка файла перед сохранением"),
        };
        if on_disk != expected {
            return Ok(SaveOutcome::Conflict(on_disk));
        }
        if on_disk.is_some() {
            staged
                .as_file()
                .set_permissions(fs::metadata(&self.path)?.permissions())?;
        }
        staged.as_file().sync_all()?;
        staged.persist(&self.path).context("Замена файла")?;
        Ok(SaveOutcome::Saved(SavedFile {
            revision: self.snapshot.revision,
            fingerprint: content_fingerprint(&bytes),
            bytes: bytes.into(),
        }))
    }
}

#[derive(Debug, Default)]
pub struct FileIndex {
    pub paths: Vec<PathBuf>,
    pub warnings: usize,
}

fn project_files(root: &Path, skip_dependencies: bool) -> Walk {
    WalkBuilder::new(root)
        .hidden(false)
        .require_git(false)
        .filter_entry(move |entry| {
            entry.depth() == 0
                || (entry.file_name() != ".git"
                    && (!skip_dependencies || entry.file_name() != "node_modules"))
        })
        .build()
}

pub fn package_manifests(root: &Path, cancelled: impl Fn() -> bool) -> Vec<PathBuf> {
    project_files(root, true)
        .take_while(|_| !cancelled())
        .filter_map(Result::ok)
        .filter(|entry| {
            entry.file_name() == "package.json"
                && entry.file_type().is_some_and(|kind| kind.is_file())
        })
        .map(|entry| entry.into_path())
        .collect()
}

impl FileIndex {
    pub fn build(root: &Path) -> Self {
        let mut index = Self::default();
        for result in project_files(root, false) {
            match result {
                Ok(entry) if entry.file_type().is_some_and(|kind| kind.is_file()) => {
                    if let Ok(relative) = entry.path().strip_prefix(root) {
                        index.paths.push(relative.to_owned());
                    }
                }
                Ok(_) => {}
                Err(_) => index.warnings += 1,
            }
        }
        index.paths.sort_unstable();
        index
    }

    pub fn search(&self, query: &str, limit: usize) -> Vec<&Path> {
        let query = query.trim().replace('\\', "/").to_lowercase();
        let by_path = query.contains('/');
        let mut matches = self
            .paths
            .iter()
            .filter_map(|path| {
                let candidate = if by_path {
                    path.to_string_lossy().replace('\\', "/").to_lowercase()
                } else {
                    path.file_name()?.to_string_lossy().to_lowercase()
                };
                let rank = if candidate == query {
                    0
                } else if candidate.starts_with(&query) {
                    1
                } else if candidate.contains(&query) {
                    2
                } else {
                    let mut chars = candidate.chars();
                    for ch in query.chars() {
                        chars.find(|candidate| *candidate == ch)?;
                    }
                    3
                };
                Some((rank, candidate.len(), path.as_path()))
            })
            .collect::<Vec<_>>();
        if limit < matches.len() {
            matches.select_nth_unstable(limit);
            matches.truncate(limit);
        }
        matches.sort_unstable();
        matches.into_iter().map(|(_, _, path)| path).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_preserves_utf8_bom_and_crlf_and_detects_disk_conflicts() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("пример.rs");
        fs::write(&path, "\u{feff}я\r\n🦀\r\n")?;
        let mut file = OpenFile::load(&path)?;
        assert_eq!(file.document.snapshot().text(), "я\n🦀\n");
        file.document.replace(0..0, "новая\n");
        let job = file.save_job();
        file.document.replace(0..0, "ещё\n");
        let SaveOutcome::Saved(saved) = job.run()? else {
            panic!("unexpected conflict")
        };
        file.mark_saved(saved);
        assert!(file.dirty());
        assert_eq!(fs::read_to_string(&path)?, "\u{feff}новая\r\nя\r\n🦀\r\n");
        fs::write(&path, "disk")?;
        assert!(matches!(
            file.save_job().run()?,
            SaveOutcome::Conflict(Some(_))
        ));
        assert_eq!(fs::read_to_string(&path)?, "disk");
        Ok(())
    }

    #[test]
    fn search_obeys_ignore_and_matches_subsequences() -> Result<()> {
        let dir = tempfile::tempdir()?;
        fs::write(dir.path().join(".gitignore"), "skip.rs\n")?;
        fs::write(dir.path().join("skip.rs"), "")?;
        fs::write(dir.path().join("main.rs"), "")?;
        let index = FileIndex::build(dir.path());
        assert_eq!(index.search("mnrs", 10), vec![Path::new("main.rs")]);
        assert!(index.search("skip.rs", 10).is_empty());
        Ok(())
    }
}
