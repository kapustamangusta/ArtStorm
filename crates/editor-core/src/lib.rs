use std::ops::Range;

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

#[derive(Clone)]
pub struct Snapshot {
    text: Rope,
    pub version: u64,
    pub revision: u64,
}

impl Snapshot {
    pub fn text(&self) -> String {
        self.text.to_string()
    }

    pub fn chunks(&self) -> impl Iterator<Item = &str> {
        self.text.chunks()
    }
}

struct Edit {
    start: usize,
    removed: String,
    inserted: String,
    before: Selection,
    after: Selection,
    previous_revision: u64,
    revision: u64,
}

struct Composition {
    start: usize,
    removed: String,
    before: Selection,
    range: Range<usize>,
}

pub struct Document {
    text: Rope,
    selection: Selection,
    secondary_selection: Option<Selection>,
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
            selection: Selection::default(),
            secondary_selection: None,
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
        self.selection
    }

    pub fn select(&mut self, selection: Selection) {
        self.selection = self.normalized_selection(selection);
    }

    pub fn secondary_selection(&self) -> Option<Selection> {
        self.secondary_selection
    }

    pub fn set_secondary_selection(&mut self, selection: Option<Selection>) {
        self.secondary_selection = selection.map(|selection| self.normalized_selection(selection));
    }

    pub fn swap_selections(&mut self) {
        self.commit_composition();
        if let Some(secondary) = &mut self.secondary_selection {
            std::mem::swap(&mut self.selection, secondary);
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
        if let Some(marked) = self.marked_range()
            && marked == range
        {
            self.update_composition(range, inserted, None);
            self.commit_composition();
            return;
        }
        self.commit_composition();
        let removed = self.slice(range.clone());
        let before = self.selection;
        if removed == inserted {
            self.select(after);
            return;
        }
        self.apply(range.clone(), inserted);
        self.select(after);
        self.record(range.start, removed, inserted.to_owned(), before);
    }

    pub fn marked_range(&self) -> Option<Range<usize>> {
        self.composition
            .as_ref()
            .map(|composition| composition.range.clone())
    }

    pub fn update_composition(
        &mut self,
        range: Range<usize>,
        text: &str,
        selected_utf16: Option<Range<usize>>,
    ) {
        if self.marked_range().is_some_and(|marked| marked != range) {
            self.commit_composition();
        }
        if self.composition.is_none() {
            self.composition = Some(Composition {
                start: range.start,
                removed: self.slice(range.clone()),
                before: self.selection,
                range: range.clone(),
            });
        }
        if self.slice(range.clone()) != text {
            self.apply(range.clone(), text);
        }
        let marked = range.start..range.start + text.len();
        if let Some(selection) = selected_utf16 {
            let start = self.utf16_at(marked.start);
            self.select(Selection {
                anchor: self
                    .byte_at_utf16(start.saturating_add(selection.start))
                    .min(marked.end),
                head: self
                    .byte_at_utf16(start.saturating_add(selection.end))
                    .min(marked.end),
            });
        } else {
            self.selection = Selection::caret(marked.end);
        }
        self.composition.as_mut().unwrap().range = marked;
    }

    pub fn commit_composition(&mut self) {
        if let Some(composition) = self.composition.take() {
            let inserted = self.slice(composition.range);
            if inserted != composition.removed {
                self.record(
                    composition.start,
                    composition.removed,
                    inserted,
                    composition.before,
                );
            }
        }
    }

    pub fn undo(&mut self) {
        self.commit_composition();
        if let Some(edit) = self.undo.pop() {
            self.apply(edit.start..edit.start + edit.inserted.len(), &edit.removed);
            self.selection = edit.before;
            self.revision = edit.previous_revision;
            self.redo.push(edit);
        }
    }

    pub fn redo(&mut self) {
        self.commit_composition();
        if let Some(edit) = self.redo.pop() {
            self.apply(edit.start..edit.start + edit.removed.len(), &edit.inserted);
            self.selection = edit.after;
            self.revision = edit.revision;
            self.undo.push(edit);
        }
    }

    fn floor_boundary(&self, byte: usize) -> usize {
        self.text
            .char_to_byte(self.text.byte_to_char(byte.min(self.len())))
    }

    fn apply(&mut self, range: Range<usize>, inserted: &str) {
        if let Some(selection) = &mut self.secondary_selection {
            let translate = |byte: usize| {
                if byte <= range.start {
                    byte
                } else if byte < range.end {
                    range.start + inserted.len()
                } else {
                    byte - range.end + range.start + inserted.len()
                }
            };
            selection.anchor = translate(selection.anchor);
            selection.head = translate(selection.head);
        }
        let chars = self.text.byte_to_char(range.start)..self.text.byte_to_char(range.end);
        let start = chars.start;
        self.text.remove(chars);
        self.text.insert(start, inserted);
        self.version += 1;
    }

    fn record(&mut self, start: usize, removed: String, inserted: String, before: Selection) {
        self.undo.push(Edit {
            start,
            removed,
            inserted,
            before,
            after: self.selection,
            previous_revision: self.revision,
            revision: self.version,
        });
        self.revision = self.version;
        self.redo.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        doc.set_secondary_selection(Some(secondary));
        doc.replace(0..1, "ёж");
        assert_eq!(
            doc.secondary_selection(),
            Some(Selection {
                anchor: 10,
                head: 8
            })
        );

        doc.swap_selections();
        assert_eq!(
            doc.selection(),
            Selection {
                anchor: 10,
                head: 8
            }
        );
        assert_eq!(doc.secondary_selection(), Some(Selection::caret(4)));
        doc.undo();
        assert_eq!(doc.snapshot().text(), "a🦀bc");
        assert_eq!(doc.secondary_selection(), Some(Selection::caret(1)));
        doc.redo();
        assert_eq!(doc.snapshot().text(), "ёж🦀bc");
        assert_eq!(doc.secondary_selection(), Some(Selection::caret(4)));

        doc.swap_selections();
        doc.set_secondary_selection(Some(Selection::caret(8)));
        doc.replace(4..9, "");
        assert_eq!(doc.snapshot().text(), "ёжc");
        assert_eq!(doc.secondary_selection(), Some(Selection::caret(4)));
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
