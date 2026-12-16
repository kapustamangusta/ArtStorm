use std::{
    collections::HashMap,
    fs::File,
    io::Read,
    ops::Range,
    path::{Path, PathBuf},
};

use editor_core::Snapshot;

use crate::{FileIndex, normalize};

const MAX_FILE_BYTES: usize = 4 * 1024 * 1024;
const MAX_RESULTS: usize = 100;

#[derive(Debug)]
pub struct TextMatch {
    pub path: PathBuf,
    pub line: usize,
    pub columns: Range<usize>,
    pub preview: String,
}

#[derive(Default)]
pub struct SearchResults {
    pub matches: Vec<TextMatch>,
    pub truncated: bool,
}

pub fn search_text(
    index: &FileIndex,
    root: &Path,
    open_documents: &HashMap<PathBuf, Snapshot>,
    query: &str,
    cancelled: impl Fn() -> bool,
) -> SearchResults {
    let mut results = SearchResults::default();
    if query.is_empty() || query.contains('\n') {
        return results;
    }

    for path in &index.paths {
        if cancelled() {
            break;
        }
        let text = if let Some(snapshot) = open_documents.get(path) {
            snapshot.text()
        } else {
            let Ok(file) = File::open(root.join(path)) else {
                continue;
            };
            let mut bytes = Vec::new();
            if file
                .take((MAX_FILE_BYTES + 1) as u64)
                .read_to_end(&mut bytes)
                .is_err()
                || bytes.len() > MAX_FILE_BYTES
                || bytes.contains(&0)
            {
                continue;
            }
            let Ok(text) = String::from_utf8(bytes) else {
                continue;
            };
            if let Some(stripped) = text.strip_prefix('\u{feff}') {
                stripped.to_owned()
            } else {
                text
            }
        };
        let text = normalize(&text);
        for (line, content) in text.split('\n').enumerate() {
            for (start, _) in content.match_indices(query) {
                if results.matches.len() == MAX_RESULTS {
                    results.truncated = true;
                    return results;
                }
                let preview_start = content[..start]
                    .char_indices()
                    .rev()
                    .nth(35)
                    .map_or(0, |(byte, _)| byte);
                let mut preview = content[preview_start..]
                    .chars()
                    .take(140)
                    .collect::<String>();
                let preview_end = preview_start + preview.len();
                if preview_start > 0 {
                    preview.insert(0, '…');
                }
                if preview_end < content.len() {
                    preview.push('…');
                }
                results.matches.push(TextMatch {
                    path: path.clone(),
                    line,
                    columns: start..start + query.len(),
                    preview,
                });
            }
        }
    }
    results
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn searches_open_buffers_and_returns_utf8_columns_for_each_match() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join(".gitignore"), "ignored.txt\n").unwrap();
        fs::write(temp.path().join("ignored.txt"), "ёж").unwrap();
        fs::write(temp.path().join("disk.txt"), "\u{feff}☃ ёж ёж\r\n").unwrap();
        fs::write(temp.path().join("open.txt"), "before").unwrap();
        let buffers = HashMap::from([(
            PathBuf::from("open.txt"),
            editor_core::Document::new("\nёж").snapshot(),
        )]);
        let index = FileIndex::build(temp.path());
        let results = search_text(&index, temp.path(), &buffers, "ёж", || false);
        assert_eq!(results.matches.len(), 3);
        assert_eq!(results.matches[0].columns, 4..8);
        assert_eq!(results.matches[1].columns, 9..13);
        assert_eq!(results.matches[2].line, 1);
        assert_eq!(results.matches[2].path, Path::new("open.txt"));
        assert!(
            search_text(&index, temp.path(), &buffers, "ёж", || true)
                .matches
                .is_empty()
        );
    }

    #[test]
    fn reports_when_the_result_limit_is_exceeded() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("many.txt"), "yes\n".repeat(101)).unwrap();
        let index = FileIndex::build(temp.path());
        let results = search_text(&index, temp.path(), &HashMap::new(), "yes", || false);
        assert_eq!(results.matches.len(), MAX_RESULTS);
        assert!(results.truncated);
    }
}
