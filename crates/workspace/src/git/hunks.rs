use super::*;
use std::ops::Range;

pub struct Hunk {
    pub row: usize,
    pub action: IndexAction,
    section: usize,
    header_end: usize,
    body: Range<usize>,
}

impl Hunk {
    fn write_patch(&self, section: &str, mut patch: impl Write) -> Result<()> {
        patch.write_all(&section.as_bytes()[..self.header_end])?;
        let body = &section[self.body.clone()];
        if self.body.start == self.header_end {
            patch.write_all(body.as_bytes())?;
            return Ok(());
        }
        // Git searches around the destination line number first. Earlier
        // hunks have been omitted, so both starts must refer to the index.
        // Otherwise identical context can match the wrong occurrence.
        let invalid = "Некорректный заголовок фрагмента";
        let (old, rest) = body
            .strip_prefix("@@ -")
            .and_then(|s| s.split_once(" +"))
            .context(invalid)?;
        let (new, rest) = rest.split_once(" @@").context(invalid)?;
        let (old_start, old_count) = split_range(old);
        let (new_start, new_count) = split_range(new);
        let start = match self.action {
            IndexAction::Stage => old_start,
            IndexAction::Unstage => new_start,
        };
        write!(patch, "@@ -{start}{old_count} +{start}{new_count} @@{rest}")?;
        Ok(())
    }
}

fn split_range(range: &str) -> (&str, &str) {
    range.split_at(range.find(',').unwrap_or(range.len()))
}

impl Diff {
    pub(super) fn push_working(
        &mut self,
        label: &'static str,
        output: &[u8],
        change: &Change,
        action: IndexAction,
    ) {
        let section = self.sections.len();
        self.push(label, output);
        if self.truncated || change.conflict || change.submodule || output.is_empty() {
            return;
        }
        let Ok(text) = std::str::from_utf8(output) else {
            return;
        };
        // Keep byte offsets in the original patch. Display lines drop CR and
        // cannot be used to reconstruct CRLF or "No newline" markers.
        let mut offset = 0;
        let mut starts = Vec::new();
        let first = self.sections[..section]
            .iter()
            .map(|(_, text)| text.lines().count() + 1)
            .sum::<usize>()
            + 1;
        for (line, value) in text.split_inclusive('\n').enumerate() {
            if (line > 0 && value.starts_with("diff --"))
                || value.starts_with("old mode ")
                || value.starts_with("new mode ")
            {
                return;
            }
            if value.starts_with("@@ ") {
                starts.push((first + line, offset));
            }
            offset += value.len();
        }
        let Some(&(_, header_end)) = starts.first() else {
            return;
        };
        for (i, &(row, start)) in starts.iter().enumerate() {
            let end = starts.get(i + 1).map_or(text.len(), |&(_, offset)| offset);
            self.hunks.push(Hunk {
                row,
                action,
                section,
                header_end,
                body: start..end,
            });
        }
    }
}

pub fn update_hunk(
    root: &Path,
    change: &Change,
    preview: u64,
    index: usize,
    action: IndexAction,
) -> Result<String> {
    let current = status(root)?;
    if !current.changes.contains(change) {
        bail!("Статус файла изменился. Проверьте обновлённый diff");
    }
    let fresh = diff(root, change)?;
    if preview != fresh.fingerprint {
        bail!("Фрагменты изменились. Проверьте обновлённый diff");
    }
    let hunk = fresh
        .hunks
        .get(index)
        .filter(|h| h.action == action)
        .context("Фрагмент недоступен для этого действия")?;
    // A new, untracked file has a single insertion. git add also handles
    // platform filters and avoids applying the synthetic no-index path.
    if action == IndexAction::Stage && change.status.ends_with('?') {
        return update_index(root, change, preview, action);
    }
    let mut patch = tempfile::tempfile()?;
    hunk.write_patch(&fresh.sections[hunk.section].1, &mut patch)?;
    patch.rewind()?;
    let mut apply = command(&current.repository);
    apply.args(["apply", "--cached", "--whitespace=nowarn"]);
    if action == IndexAction::Unstage {
        apply.arg("--reverse");
    }
    let output = apply
        .arg("-")
        .stdin(Stdio::from(patch))
        .output()
        .context("Не удалось запустить git apply")?;
    check(&output, false)?;
    Ok(output_text(&output))
}
