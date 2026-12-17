use std::{
    ops::Range,
    sync::{
        Arc, Weak,
        atomic::{AtomicUsize, Ordering},
    },
};

use ropey::Rope;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Selection {
    pub anchor: usize,
    pub head: usize,
}

impl Selection {
    pub fn caret(byte: usize) -> Self {
        Self {
            anchor: byte,
            head: byte,
        }
    }

    pub fn range(self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SelectionSet {
    entries: Vec<Cursor>,
    primary: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Cursor {
    pub selection: Selection,
    pub goal_column: Option<usize>,
}

impl From<Selection> for Cursor {
    fn from(selection: Selection) -> Self {
        Self {
            selection,
            goal_column: None,
        }
    }
}

impl SelectionSet {
    pub fn single(selection: Selection) -> Self {
        Self {
            entries: vec![selection.into()],
            primary: 0,
        }
    }

    pub fn entries(&self) -> &[Cursor] {
        &self.entries
    }

    pub fn primary(&self) -> Cursor {
        self.entries[self.primary]
    }

    pub fn primary_index(&self) -> usize {
        self.primary
    }

    fn normalize(entries: Vec<Cursor>, primary: usize) -> Self {
        assert!(primary < entries.len());
        let mut entries: Vec<_> = entries
            .into_iter()
            .enumerate()
            .map(|(i, cursor)| (cursor.selection.range(), cursor, i == primary))
            .collect();
        entries.sort_by_key(|(range, _, _)| (range.start, range.end));
        let mut merged: Vec<(Range<usize>, Cursor, bool)> = Vec::with_capacity(entries.len());
        for (range, cursor, primary) in entries {
            if let Some((previous, kept, is_primary)) = merged.last_mut()
                && (range.start < previous.end
                    || (range.start == previous.end
                        && (range.is_empty() || previous.start == previous.end)))
            {
                previous.end = previous.end.max(range.end);
                if primary {
                    *kept = cursor;
                    *is_primary = true;
                }
                kept.selection = if kept.selection.anchor > kept.selection.head {
                    Selection {
                        anchor: previous.end,
                        head: previous.start,
                    }
                } else {
                    Selection {
                        anchor: previous.start,
                        head: previous.end,
                    }
                };
            } else {
                merged.push((range, cursor, primary));
            }
        }
        let primary = merged.iter().position(|(_, _, primary)| *primary).unwrap();
        Self {
            entries: merged.into_iter().map(|(_, cursor, _)| cursor).collect(),
            primary,
        }
    }
}

#[derive(Clone)]
pub struct Snapshot {
    text: Rope,
    pub version: u64,
    pub revision: u64,
}

/// A byte that follows committed edits and becomes invalid if its text is replaced.
#[derive(Clone)]
pub struct ByteAnchor(Arc<AtomicUsize>);

impl Snapshot {
    pub fn text(&self) -> String {
        self.text.to_string()
    }

    pub fn chunks(&self) -> impl Iterator<Item = &str> {
        self.text.chunks()
    }
}

struct Change {
    before_start: usize,
    after_start: usize,
    removed: String,
    inserted: String,
}

impl Change {
    fn forward(&self) -> (Range<usize>, &str) {
        (
            self.before_start..self.before_start + self.removed.len(),
            &self.inserted,
        )
    }

    fn backward(&self) -> (Range<usize>, &str) {
        (
            self.after_start..self.after_start + self.inserted.len(),
            &self.removed,
        )
    }
}

struct Edit {
    changes: Vec<Change>,
    before: SelectionSet,
    after: SelectionSet,
    preserve_offset: bool,
    previous_revision: u64,
    revision: u64,
}

struct Composition {
    original: Rope,
    before: SelectionSet,
    secondary: Option<SelectionSet>,
    target: Range<usize>,
    range: Range<usize>,
}

pub struct Document {
    text: Rope,
    anchors: Vec<Weak<AtomicUsize>>,
    selections: SelectionSet,
    secondary_selections: Option<SelectionSet>,
    version: u64,
    revision: u64,
    undo: Vec<Edit>,
    redo: Vec<Edit>,
    composition: Option<Composition>,
}

impl Document {
    pub fn new(text: &str) -> Self {
        Self {
            text: Rope::from_str(text),
            anchors: Vec::new(),
            selections: SelectionSet::single(Selection::default()),
            secondary_selections: None,
            version: 0,
            revision: 0,
            undo: Vec::new(),
            redo: Vec::new(),
            composition: None,
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            text: self.text.clone(),
            version: self.version,
            revision: self.revision,
        }
    }

    pub fn committed_snapshot(&self) -> Snapshot {
        let Some(composition) = &self.composition else {
            return self.snapshot();
        };
        Snapshot {
            text: composition.original.clone(),
            version: self.version,
            revision: self.revision,
        }
    }

    pub fn version(&self) -> u64 {
        self.version
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn len(&self) -> usize {
        self.text.len_bytes()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn line_count(&self) -> usize {
        self.text.len_lines()
    }
    pub fn line_start(&self, line: usize) -> usize {
        self.text.line_to_byte(line)
    }

    pub fn line(&self, line: usize) -> String {
        let mut text = self.text.line(line).to_string();
        if text.ends_with('\n') {
            text.pop();
        }
        text
    }

    pub fn line_at(&self, byte: usize) -> usize {
        self.text.byte_to_line(byte.min(self.len()))
    }

    pub fn selection(&self) -> Selection {
        self.selections.primary().selection
    }

    pub fn select(&mut self, selection: Selection) {
        self.set_selections(vec![selection.into()], 0);
    }

    pub fn selections(&self) -> &SelectionSet {
        &self.selections
    }

    pub fn set_selections(&mut self, mut entries: Vec<Cursor>, primary: usize) {
        for cursor in &mut entries {
            cursor.selection = self.normalized_selection(cursor.selection);
        }
        self.selections = SelectionSet::normalize(entries, primary);
    }

    pub fn secondary_selections(&self) -> Option<&SelectionSet> {
        self.secondary_selections.as_ref()
    }

    pub fn set_secondary_selections(&mut self, selections: Option<SelectionSet>) {
        self.commit_composition();
        self.secondary_selections = selections.map(|mut set| {
            for cursor in &mut set.entries {
                cursor.selection = self.normalized_selection(cursor.selection);
            }
            SelectionSet::normalize(set.entries, set.primary)
        });
    }

    pub fn swap_selections(&mut self) {
        self.commit_composition();
        if let Some(secondary) = &mut self.secondary_selections {
            std::mem::swap(&mut self.selections, secondary);
        }
    }

    fn normalized_selection(&self, selection: Selection) -> Selection {
        Selection {
            anchor: self.floor_boundary(selection.anchor),
            head: self.floor_boundary(selection.head),
        }
    }

    pub fn slice(&self, range: Range<usize>) -> String {
        self.text.byte_slice(range).to_string()
    }

    /// Track a byte in the committed document.
    pub fn track_byte(&mut self, byte: usize) -> ByteAnchor {
        assert!(self.composition.is_none() && byte < self.len());
        let anchor = Arc::new(AtomicUsize::new(byte));
        self.anchors.retain(|anchor| anchor.strong_count() > 0);
        self.anchors.push(Arc::downgrade(&anchor));
        ByteAnchor(anchor)
    }

    pub fn resolve_byte(&self, anchor: &ByteAnchor) -> Option<usize> {
        let byte = anchor.0.load(Ordering::Relaxed);
        if byte == usize::MAX {
            return None;
        }
        if let Some(composition) = &self.composition
            && byte >= composition.target.start
        {
            return (byte >= composition.target.end)
                .then(|| composition.range.end + (byte - composition.target.end));
        }
        Some(byte)
    }

    pub fn utf16_at(&self, byte: usize) -> usize {
        self.text
            .char_to_utf16_cu(self.text.byte_to_char(byte.min(self.len())))
    }

    pub fn byte_at_utf16(&self, offset: usize) -> usize {
        self.text.char_to_byte(
            self.text
                .utf16_cu_to_char(offset.min(self.text.len_utf16_cu())),
        )
    }

    pub fn utf16_range(&self, range: Range<usize>) -> Range<usize> {
        self.utf16_at(range.start)..self.utf16_at(range.end)
    }

    pub fn byte_range(&self, range: Range<usize>) -> Range<usize> {
        self.byte_at_utf16(range.start)..self.byte_at_utf16(range.end)
    }

    pub fn previous_grapheme(&self, byte: usize) -> usize {
        let line = self.line_at(byte);
        let start = self.line_start(line);
        if byte == start {
            return start.saturating_sub(1);
        }
        let text = self.line(line);
        text.grapheme_indices(true)
            .rev()
            .find(|(offset, _)| start + offset < byte)
            .map_or(start, |(offset, _)| start + offset)
    }

    pub fn next_grapheme(&self, byte: usize) -> usize {
        let line = self.line_at(byte);
        let start = self.line_start(line);
        let text = self.line(line);
        text.grapheme_indices(true)
            .map(|(offset, _)| start + offset)
            .chain(std::iter::once(start + text.len()))
            .find(|offset| *offset > byte)
            .unwrap_or_else(|| self.line_start(line + 1))
    }

    pub fn replace(&mut self, range: Range<usize>, inserted: &str) {
        let caret = range.start + inserted.len();
        self.replace_and_select(range, inserted, Selection::caret(caret));
    }

    pub fn replace_and_select(&mut self, range: Range<usize>, inserted: &str, after: Selection) {
        if self.marked_range().as_ref() == Some(&range) {
            self.confirm_composition(inserted);
            return;
        }
        self.replace_ranges(vec![(range, inserted)], Some(after));
    }

    /// Replace disjoint ranges in document order. Without an explicit selection,
    /// keep each endpoint at its relative offset inside a replaced range.
    pub fn replace_ranges(&mut self, edits: Vec<(Range<usize>, &str)>, after: Option<Selection>) {
        self.commit_composition();
        let changes = self.prepare_changes(edits);
        let before = self.selections.clone();
        self.apply_changes(&changes, false, after.is_none());
        if let Some(after) = after {
            self.select(after);
        } else if !changes.is_empty() {
            self.selections = self.remap_set(&before, &changes, false, true);
        }
        self.record(changes, before, after.is_none());
    }

    pub fn replace_selections<'a>(&mut self, mut replacement: impl FnMut(usize) -> &'a str) {
        self.commit_composition();
        let ranges = self
            .selections
            .entries
            .iter()
            .enumerate()
            .map(|(i, cursor)| {
                (
                    cursor.selection.range(),
                    replacement(i),
                    i == self.selections.primary,
                )
            })
            .collect();
        self.replace_targets(ranges);
    }

    pub fn insert_newline_with_indent(&mut self) {
        self.commit_composition();
        let replacements: Vec<_> = self
            .selections
            .entries()
            .iter()
            .map(|cursor| {
                let start = cursor.selection.range().start;
                let line_start = self.line_start(self.line_at(start));
                let prefix = self.text.byte_slice(line_start..start);
                let mut replacement = String::from("\n");
                replacement.extend(
                    prefix
                        .bytes()
                        .take_while(|byte| matches!(byte, b' ' | b'\t'))
                        .map(char::from),
                );
                replacement
            })
            .collect();
        self.replace_selections(|index| &replacements[index]);
    }

    pub fn replace_at_primary(&mut self, range: Range<usize>, text: &str) {
        let mut target = Selection {
            anchor: range.start,
            head: range.end,
        };
        self.commit_composition_tracking(Some(&mut target));
        let mut entries = self.selections.entries.clone();
        entries[self.selections.primary] = self.normalized_selection(target).into();
        let targets = SelectionSet::normalize(entries, self.selections.primary);
        self.replace_targets(
            targets
                .entries
                .iter()
                .enumerate()
                .map(|(index, cursor)| (cursor.selection.range(), text, index == targets.primary))
                .collect(),
        );
    }

    pub fn delete_selections(&mut self, backwards: bool) {
        self.commit_composition();
        let mut targets: Vec<_> = self
            .selections
            .entries
            .iter()
            .enumerate()
            .map(|(i, cursor)| {
                let mut range = cursor.selection.range();
                if range.is_empty() {
                    if backwards {
                        range.start = self.previous_grapheme(range.start);
                    } else {
                        range.end = self.next_grapheme(range.end);
                    }
                }
                (range, i == self.selections.primary)
            })
            .collect();
        targets.sort_by_key(|(range, _)| (range.start, range.end));
        let mut merged: Vec<(Range<usize>, &str, bool)> = Vec::new();
        for (range, primary) in targets {
            if let Some((previous, _, is_primary)) = merged.last_mut()
                && range.start < previous.end
            {
                previous.end = previous.end.max(range.end);
                *is_primary |= primary;
            } else {
                merged.push((range, "", primary));
            }
        }
        self.replace_targets(merged);
    }

    fn replace_targets(&mut self, targets: Vec<(Range<usize>, &str, bool)>) {
        let before = self.selections.clone();
        let primary = targets.iter().position(|(_, _, primary)| *primary).unwrap();
        let mut removed = 0;
        let mut inserted = 0;
        let carets = targets
            .iter()
            .map(|(range, text, _)| {
                let start = range.start - removed + inserted;
                removed += range.len();
                inserted += text.len();
                Selection::caret(start + text.len()).into()
            })
            .collect();
        let changes = self.prepare_changes(
            targets
                .iter()
                .map(|(range, text, _)| (range.clone(), *text)),
        );
        self.apply_changes(&changes, false, false);
        self.set_selections(carets, primary);
        self.record(changes, before, false);
    }

    pub fn marked_range(&self) -> Option<Range<usize>> {
        self.composition
            .as_ref()
            .map(|composition| composition.range.clone())
    }

    pub fn update_composition(
        &mut self,
        mut range: Range<usize>,
        text: &str,
        selected_utf16: Option<Range<usize>>,
    ) {
        if self.marked_range().is_some_and(|marked| marked != range) {
            let mut target = Selection {
                anchor: range.start,
                head: range.end,
            };
            self.commit_composition_tracking(Some(&mut target));
            range = target.range();
        }
        let range = self.floor_boundary(range.start)..self.floor_boundary(range.end);
        if self.composition.is_none() {
            self.composition = Some(Composition {
                original: self.text.clone(),
                before: self.selections.clone(),
                secondary: self.secondary_selections.clone(),
                target: range.clone(),
                range: range.clone(),
            });
        }
        if self.slice(range.clone()) != text {
            self.apply_raw(range.clone(), text);
            self.version += 1;
        }
        let marked = range.start..range.start + text.len();
        let selection = if let Some(selection) = selected_utf16 {
            let start = self.utf16_at(marked.start);
            Selection {
                anchor: self
                    .byte_at_utf16(start.saturating_add(selection.start))
                    .min(marked.end),
                head: self
                    .byte_at_utf16(start.saturating_add(selection.end))
                    .min(marked.end),
            }
        } else {
            Selection::caret(marked.end)
        };
        let composition = self.composition.as_ref().unwrap();
        let translate =
            |byte| track_endpoint(byte, &composition.target, marked.start, marked.len());
        let mut entries = composition.before.entries.clone();
        for (i, cursor) in entries.iter_mut().enumerate() {
            if i == composition.before.primary {
                *cursor = selection.into();
            } else {
                cursor.selection = map_selection(cursor.selection, translate);
            }
        }
        self.selections = SelectionSet::normalize(entries, composition.before.primary);
        self.secondary_selections = composition.secondary.as_ref().map(|set| {
            let entries = set
                .entries
                .iter()
                .map(|cursor| map_selection(cursor.selection, translate).into())
                .collect();
            SelectionSet::normalize(entries, set.primary)
        });
        self.composition.as_mut().unwrap().range = marked;
    }

    pub fn commit_composition(&mut self) {
        self.commit_composition_tracking(None);
    }

    /// Commits the marked text and optionally tracks a position from the preview.
    pub fn commit_composition_tracking(&mut self, follow: Option<&mut Selection>) {
        if let Some(marked) = self.marked_range() {
            let text = self.slice(marked);
            self.finish_composition(&text, true, follow);
        }
    }

    pub fn confirm_composition(&mut self, text: &str) {
        self.finish_composition(text, false, None);
    }

    pub fn cancel_composition(&mut self) {
        self.finish_composition("", false, None);
    }

    fn finish_composition(
        &mut self,
        text: &str,
        preserve_ime_selection: bool,
        follow: Option<&mut Selection>,
    ) {
        let Some(composition) = self.composition.take() else {
            return;
        };
        let preview_changed = self.text.byte_slice(composition.range.clone())
            != composition.original.byte_slice(composition.target.clone());
        let preview_selection = self.selection();
        self.text = composition.original;
        self.selections = composition.before;
        self.secondary_selections = composition.secondary;
        let version = self.version;
        let revision = self.revision;
        if !text.is_empty() && self.selections.entries.len() == 1 {
            let after = if preserve_ime_selection {
                preview_selection
            } else {
                Selection::caret(composition.target.start + text.len())
            };
            self.replace_ranges(vec![(composition.target.clone(), text)], Some(after));
        } else if !text.is_empty() {
            self.replace_at_primary(composition.target.clone(), text);
        }
        if let Some(follow) = follow {
            let changes = if self.revision == revision {
                &[][..]
            } else {
                &self.undo.last().unwrap().changes
            };
            *follow = map_selection(*follow, |byte| {
                let marked = &composition.range;
                let original = &composition.target;
                if (marked.start..=marked.end).contains(&byte) {
                    let len = if text.is_empty() {
                        original.len()
                    } else {
                        text.len()
                    };
                    let start = self.remap_byte(original.start, changes, false, false);
                    return self.floor_boundary(start + (byte - marked.start).min(len));
                }
                let offset = if byte < marked.start {
                    byte
                } else {
                    original.end + (byte - marked.end)
                };
                self.remap_byte(offset, changes, false, false)
            });
        }
        if self.version == version && preview_changed {
            self.version += 1;
        }
    }

    pub fn undo(&mut self) {
        self.commit_composition();
        if let Some(edit) = self.undo.pop() {
            self.apply_changes(&edit.changes, true, edit.preserve_offset);
            self.selections = edit.before.clone();
            self.revision = edit.previous_revision;
            self.redo.push(edit);
        }
    }

    pub fn redo(&mut self) {
        self.commit_composition();
        if let Some(edit) = self.redo.pop() {
            self.apply_changes(&edit.changes, false, edit.preserve_offset);
            self.selections = edit.after.clone();
            self.revision = edit.revision;
            self.undo.push(edit);
        }
    }

    pub fn floor_boundary(&self, byte: usize) -> usize {
        self.text
            .char_to_byte(self.text.byte_to_char(byte.min(self.len())))
    }

    fn prepare_changes<'a>(
        &self,
        edits: impl IntoIterator<Item = (Range<usize>, &'a str)>,
    ) -> Vec<Change> {
        let mut removed = 0;
        let mut inserted = 0;
        let mut end = 0;
        let mut changes = Vec::new();
        for (range, text) in edits {
            assert!(range.start >= end && range.start <= range.end);
            let original = self.text.byte_slice(range.clone());
            end = range.end;
            if original == text {
                continue;
            }
            changes.push(Change {
                before_start: range.start,
                after_start: range.start - removed + inserted,
                removed: original.to_string(),
                inserted: text.to_owned(),
            });
            removed += range.len();
            inserted += text.len();
        }
        changes
    }

    fn apply_changes(&mut self, changes: &[Change], backwards: bool, preserve_offset: bool) {
        if changes.is_empty() {
            return;
        }
        for change in changes.iter().rev() {
            let (range, inserted) = if backwards {
                change.backward()
            } else {
                change.forward()
            };
            self.apply_raw(range, inserted);
        }
        if let Some(secondary) = &self.secondary_selections {
            self.secondary_selections =
                Some(self.remap_set(secondary, changes, backwards, preserve_offset));
        }
        self.anchors.retain(|anchor| {
            let Some(anchor) = anchor.upgrade() else {
                return false;
            };
            let byte = anchor.load(Ordering::Relaxed);
            let index = changes.partition_point(|change| {
                let start = if backwards {
                    change.after_start
                } else {
                    change.before_start
                };
                start <= byte
            });
            if byte != usize::MAX
                && let Some(change) = index.checked_sub(1).map(|i| &changes[i])
            {
                let (range, end) = if backwards {
                    (
                        change.backward().0,
                        change.before_start + change.removed.len(),
                    )
                } else {
                    (
                        change.forward().0,
                        change.after_start + change.inserted.len(),
                    )
                };
                let mapped = byte
                    .checked_sub(range.end)
                    .map_or(usize::MAX, |offset| end + offset);
                anchor.store(mapped, Ordering::Relaxed);
            }
            true
        });
        self.version += 1;
    }

    fn remap_set(
        &self,
        set: &SelectionSet,
        changes: &[Change],
        backwards: bool,
        preserve_offset: bool,
    ) -> SelectionSet {
        let entries = set
            .entries
            .iter()
            .map(|cursor| Cursor {
                selection: map_selection(cursor.selection, |byte| {
                    self.remap_byte(byte, changes, backwards, preserve_offset)
                }),
                goal_column: None,
            })
            .collect();
        SelectionSet::normalize(entries, set.primary)
    }

    fn remap_byte(
        &self,
        byte: usize,
        changes: &[Change],
        backwards: bool,
        preserve_offset: bool,
    ) -> usize {
        let edges = |change: &Change| {
            if backwards {
                (
                    change.after_start,
                    change.inserted.len(),
                    change.before_start,
                    change.removed.len(),
                )
            } else {
                (
                    change.before_start,
                    change.removed.len(),
                    change.after_start,
                    change.inserted.len(),
                )
            }
        };
        let index = changes.partition_point(|change| {
            let (start, _, _, _) = edges(change);
            start < byte || (preserve_offset && start == byte)
        });
        let Some(change) = index.checked_sub(1).map(|i| &changes[i]) else {
            return byte;
        };
        let (start, len, target, inserted) = edges(change);
        if preserve_offset {
            if byte < start + len {
                self.floor_boundary(target + (byte - start).min(inserted))
            } else {
                target + inserted + (byte - start - len)
            }
        } else {
            track_endpoint(byte, &(start..start + len), target, inserted)
        }
    }

    fn apply_raw(&mut self, range: Range<usize>, inserted: &str) {
        let chars = self.text.byte_to_char(range.start)..self.text.byte_to_char(range.end);
        let start = chars.start;
        self.text.remove(chars);
        self.text.insert(start, inserted);
    }

    fn record(&mut self, changes: Vec<Change>, before: SelectionSet, preserve_offset: bool) {
        if changes.is_empty() {
            return;
        }
        self.undo.push(Edit {
            changes,
            before,
            after: self.selections.clone(),
            preserve_offset,
            previous_revision: self.revision,
            revision: self.version,
        });
        self.revision = self.version;
        self.redo.clear();
    }
}

fn map_selection(selection: Selection, translate: impl Fn(usize) -> usize) -> Selection {
    Selection {
        anchor: translate(selection.anchor),
        head: translate(selection.head),
    }
}

fn track_endpoint(byte: usize, range: &Range<usize>, start: usize, inserted: usize) -> usize {
    if byte <= range.start {
        start - (range.start - byte)
    } else {
        start + inserted + byte.saturating_sub(range.end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finishing_ime_tracks_a_click_in_the_preview_after_earlier_cursor_edits() {
        let mut doc = Document::new("a b c");
        doc.set_selections(carets(&[1, 3]), 1);
        doc.update_composition(3..3, "候", None);
        let mut location = Selection { anchor: 6, head: 8 };
        doc.commit_composition_tracking(Some(&mut location));
        assert_eq!(doc.snapshot().text(), "a候 b候 c");
        assert_eq!(
            location,
            Selection {
                anchor: 9,
                head: 11
            }
        );
        doc.undo();
        assert_eq!(doc.snapshot().text(), "a b c");
    }

    fn carets(bytes: &[usize]) -> Vec<Cursor> {
        bytes
            .iter()
            .map(|&byte| Selection::caret(byte).into())
            .collect()
    }

    #[test]
    fn newline_inherits_each_selection_start_indent_in_one_edit() {
        let original = "  ёжх\n\t \tмир\n    конец";
        let mut doc = Document::new(original);
        let start = "  ёж".len();
        let second = "  ёжх\n\t \tмир".len();
        doc.set_selections(
            vec![
                Selection {
                    anchor: "  ёжх\n\t ".len(),
                    head: start,
                }
                .into(),
                Selection::caret(second).into(),
                Selection::caret(second + "\n  ".len()).into(),
            ],
            1,
        );
        let before = doc.selections().clone();

        doc.insert_newline_with_indent();

        assert_eq!(doc.snapshot().text(), "  ёж\n  \tмир\n\t \t\n  \n    конец");
        assert_eq!(
            doc.selections().entries(),
            carets(&[
                "  ёж\n  ".len(),
                "  ёж\n  \tмир\n\t \t".len(),
                "  ёж\n  \tмир\n\t \t\n  \n  ".len(),
            ])
        );
        assert_eq!(doc.selections().primary_index(), 1);
        let after = doc.selections().clone();
        doc.undo();
        assert_eq!(doc.snapshot().text(), original);
        assert_eq!(doc.selections(), &before);
        doc.redo();
        assert_eq!(doc.selections(), &after);
    }

    #[test]
    fn byte_anchors_follow_ime_previews_and_only_commit_once() {
        let mut document = Document::new("{}");
        let after = document.track_byte(1);
        document.update_composition(0..0, "🦀", None);
        assert_eq!(document.resolve_byte(&after), Some(5));
        document.cancel_composition();
        assert_eq!(document.resolve_byte(&after), Some(1));
        document.update_composition(0..0, "🦀", None);
        document.confirm_composition("ёж");
        assert_eq!(document.resolve_byte(&after), Some(5));
        document.undo();
        assert_eq!(document.resolve_byte(&after), Some(1));
    }

    #[test]
    fn normalization_merges_overlaps_and_duplicates_but_keeps_adjacent_ranges() {
        let mut doc = Document::new("0123456789");
        let selection = |anchor, head| Cursor::from(Selection { anchor, head });
        doc.set_selections(
            vec![
                selection(9, 9),
                selection(2, 4),
                selection(7, 4),
                selection(6, 8),
                selection(9, 9),
                selection(0, 2),
            ],
            2,
        );
        assert_eq!(
            doc.selections().entries(),
            &[
                selection(0, 2),
                selection(2, 4),
                selection(8, 4),
                selection(9, 9),
            ]
        );
        assert_eq!(doc.selection(), selection(8, 4).selection);
    }

    #[test]
    fn batch_edits_and_undo_remap_the_other_view_independently() {
        let original = "x 🦀 x\nок";
        let mut doc = Document::new(original);
        doc.set_selections(carets(&[2, original.len()]), 0);
        doc.set_secondary_selections(Some(doc.selections().clone()));
        doc.set_selections(
            vec![
                Selection { anchor: 0, head: 1 }.into(),
                Selection { anchor: 8, head: 7 }.into(),
            ],
            1,
        );
        let before = doc.selections().clone();
        doc.replace_selections(|i| ["ёж", "!"][i]);
        let after = doc.selections().clone();
        assert_eq!(doc.snapshot().text(), "ёж 🦀 !\nок");
        assert_eq!(doc.version(), 1);
        assert_eq!(
            doc.secondary_selections().unwrap().entries(),
            carets(&[5, original.len() + 3])
        );

        doc.swap_selections();
        doc.undo();
        assert_eq!(doc.snapshot().text(), original);
        assert_eq!(doc.selections(), &before);
        assert_eq!(
            doc.secondary_selections().unwrap().entries(),
            carets(&[1, 8])
        );
        doc.redo();
        assert_eq!(doc.selections(), &after);
        assert_eq!(
            doc.secondary_selections().unwrap().entries(),
            carets(&[4, 11])
        );
        assert_eq!(doc.version(), 3);
    }

    #[test]
    fn deletion_merges_overlapping_graphemes_and_undoes_adjacent_deletions_in_order() {
        let mut doc = Document::new("e\u{301}👩‍💻!");
        doc.set_selections(carets(&[1, 3]), 1);
        doc.delete_selections(true);
        assert_eq!(doc.snapshot().text(), "👩‍💻!");
        assert_eq!(doc.selections().entries(), carets(&[0]));
        doc.undo();
        assert_eq!(doc.snapshot().text(), "e\u{301}👩‍💻!");

        let mut doc = Document::new("abc");
        doc.set_selections(carets(&[1, 2]), 1);
        doc.delete_selections(true);
        assert_eq!(doc.snapshot().text(), "c");
        assert_eq!(doc.selections().entries(), carets(&[0]));
        doc.undo();
        assert_eq!(doc.snapshot().text(), "abc");
        assert_eq!(doc.selections().entries(), carets(&[1, 2]));
    }

    #[test]
    fn ime_previews_only_at_primary_and_confirms_or_cancels_the_whole_transaction() {
        let mut doc = Document::new("x β x");
        doc.set_secondary_selections(Some(SelectionSet::single(Selection::caret(4))));
        doc.set_selections(
            vec![
                Selection { anchor: 1, head: 0 }.into(),
                Selection { anchor: 5, head: 6 }.into(),
            ],
            0,
        );
        let before = doc.selections().clone();
        doc.update_composition(0..1, "k", None);
        doc.update_composition(0..1, "かな", Some(1..1));
        assert_eq!(doc.snapshot().text(), "かな β x");
        assert_eq!(doc.selection(), Selection::caret(3));
        assert_eq!(
            doc.secondary_selections().unwrap().primary().selection,
            Selection::caret(9)
        );

        doc.confirm_composition("漢");
        assert_eq!(doc.snapshot().text(), "漢 β 漢");
        assert_eq!(doc.selections().entries(), carets(&[3, 10]));
        let after = doc.selections().clone();
        doc.undo();
        assert_eq!(doc.snapshot().text(), "x β x");
        assert_eq!(doc.selections(), &before);
        doc.redo();
        assert_eq!(doc.selections(), &after);

        doc.update_composition(3..3, "a", None);
        doc.confirm_composition("");
        assert_eq!(doc.snapshot().text(), "漢 β 漢");
        assert_eq!(doc.selections(), &after);
        doc.undo();
        assert_eq!(doc.snapshot().text(), "x β x");
        assert_eq!(doc.selections(), &before);
    }

    #[test]
    fn graphemes_and_undo_preserve_selection_direction() {
        let mut doc = Document::new("я👩‍💻\ne\u{301}");
        let emoji_end = "я👩‍💻".len();
        assert_eq!(doc.next_grapheme("я".len()), emoji_end);
        assert_eq!(doc.previous_grapheme(emoji_end + 1), emoji_end);
        assert_eq!(doc.next_grapheme(emoji_end + 1), doc.len());
        let selection = Selection {
            anchor: emoji_end,
            head: 2,
        };
        doc.select(selection);
        doc.replace(selection.range(), "🦀");
        doc.undo();
        assert_eq!(doc.selection(), selection);
        assert_eq!(doc.revision(), 0);
        doc.redo();
        assert_eq!(doc.snapshot().text(), "я🦀\ne\u{301}");
        assert_eq!(doc.version(), 3);
    }

    #[test]
    fn secondary_selection_tracks_edits_in_either_view() {
        let mut doc = Document::new("a🦀bc");
        let secondary = Selection { anchor: 7, head: 5 };
        doc.set_secondary_selections(Some(SelectionSet::single(secondary)));
        doc.replace(0..1, "ёж");
        assert_eq!(
            doc.secondary_selections(),
            Some(&SelectionSet::single(Selection {
                anchor: 10,
                head: 8
            }))
        );

        doc.swap_selections();
        assert_eq!(
            doc.selection(),
            Selection {
                anchor: 10,
                head: 8
            }
        );
        assert_eq!(
            doc.secondary_selections().unwrap().primary().selection,
            Selection::caret(4)
        );
        doc.undo();
        assert_eq!(doc.snapshot().text(), "a🦀bc");
        assert_eq!(
            doc.secondary_selections().unwrap().primary().selection,
            Selection::caret(1)
        );
        doc.redo();
        assert_eq!(doc.snapshot().text(), "ёж🦀bc");
        assert_eq!(
            doc.secondary_selections().unwrap().primary().selection,
            Selection::caret(4)
        );

        doc.swap_selections();
        doc.set_secondary_selections(Some(SelectionSet::single(Selection::caret(8))));
        doc.replace(4..9, "");
        assert_eq!(doc.snapshot().text(), "ёжc");
        assert_eq!(
            doc.secondary_selections().unwrap().primary().selection,
            Selection::caret(4)
        );
    }

    #[test]
    fn ime_updates_are_one_undoable_edit() {
        let mut doc = Document::new("🦀");
        doc.select(Selection::caret(4));
        doc.update_composition(4..4, "k", None);
        doc.update_composition(4..5, "か", Some(1..1));
        assert_eq!(doc.utf16_range(doc.marked_range().unwrap()), 2..3);
        doc.replace(4..7, "漢");
        assert_eq!(doc.snapshot().text(), "🦀漢");
        doc.undo();
        assert_eq!(doc.snapshot().text(), "🦀");
        assert_eq!(doc.selection(), Selection::caret(4));
    }
}
