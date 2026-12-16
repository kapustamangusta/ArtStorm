use std::ops::Range;

use editor_core::{Cursor, Document, Selection};
use unicode_segmentation::UnicodeSegmentation;

use crate::{find::literal_matches, fold::VisibleRows};

pub(crate) fn column_at(document: &Document, byte: usize) -> usize {
    let start = document.line_start(document.line_at(byte));
    document.slice(start..byte).graphemes(true).count()
}

pub(crate) fn byte_at_column(document: &Document, line: usize, column: usize) -> usize {
    let text = document.line(line);
    let offset = text
        .grapheme_indices(true)
        .nth(column)
        .map_or(text.len(), |(offset, _)| offset);
    document.line_start(line) + offset
}

pub(crate) fn add_vertical(document: &mut Document, direction: isize, rows: &VisibleRows) -> bool {
    let set = document.selections();
    let source = if direction < 0 {
        set.entries().first()
    } else {
        set.entries().last()
    }
    .unwrap();
    let line = document.line_at(source.selection.head);
    let Some(target) = rows
        .row(line)
        .checked_add_signed(direction)
        .filter(|row| *row < rows.count(document.line_count()))
    else {
        return false;
    };
    let column = source
        .goal_column
        .unwrap_or_else(|| column_at(document, source.selection.head));
    let byte = byte_at_column(document, rows.line(target), column);
    add_cursor(document, byte, Some(column))
}

pub(crate) fn add_cursor(document: &mut Document, byte: usize, goal_column: Option<usize>) -> bool {
    let byte = document.floor_boundary(byte);
    let entries = document.selections().entries();
    if entries.iter().any(|cursor| {
        let range = cursor.selection.range();
        (range.start..=range.end).contains(&byte)
    }) {
        return false;
    }
    let mut entries = entries.to_vec();
    let primary = entries.len();
    entries.push(Cursor {
        selection: Selection::caret(byte),
        goal_column,
    });
    document.set_selections(entries, primary);
    true
}

fn word_at(document: &Document, byte: usize) -> Option<Range<usize>> {
    let line = document.line_at(byte);
    let start = document.line_start(line);
    let offset = byte - start;
    let text = document.line(line);
    let mut at_end = None;
    for (index, word) in text.split_word_bound_indices() {
        if index > offset {
            break;
        }
        if !word.chars().any(|ch| ch.is_alphanumeric() || ch == '_') {
            continue;
        }
        let end = index + word.len();
        let range = start + index..start + end;
        if offset < end {
            return Some(range);
        }
        if offset == end {
            at_end = Some(range);
        }
    }
    at_end
}

fn selected(range: Range<usize>) -> Cursor {
    Selection {
        anchor: range.start,
        head: range.end,
    }
    .into()
}

pub(crate) fn select_occurrences(document: &mut Document, all: bool) -> bool {
    let set = document.selections();
    let mut primary = set.primary().selection;
    let mut seed = primary.range();
    if seed.is_empty() {
        let Some(word) = word_at(document, primary.head) else {
            return false;
        };
        seed = word;
        primary = selected(seed.clone()).selection;
        if !all {
            let mut entries = set.entries().to_vec();
            entries[set.primary_index()] = primary.into();
            document.set_selections(entries, set.primary_index());
            return true;
        }
    }

    let snapshot = document.snapshot().text();
    let query = &snapshot[seed.clone()];
    let occurrences = |gap: Range<usize>| {
        let start = gap.start;
        literal_matches(&snapshot[gap], query)
            .map(move |range| start + range.start..start + range.end)
    };
    if all {
        let mut entries = vec![primary.into()];
        entries.extend(occurrences(0..seed.start).map(selected));
        entries.extend(occurrences(seed.end..snapshot.len()).map(selected));
        document.set_selections(entries, 0);
        return true;
    }

    // Visit gaps after the primary selection first, then wrap to the start.
    let entries = set.entries();
    let next = (set.primary_index() + 1..=entries.len())
        .chain(0..=set.primary_index())
        .find_map(|index| {
            let start = index.checked_sub(1).map_or(0, |previous| {
                let range = entries[previous].selection.range();
                if range.is_empty() {
                    range.end
                        + snapshot[range.end..]
                            .chars()
                            .next()
                            .map_or(0, char::len_utf8)
                } else {
                    range.end
                }
            });
            let end = entries.get(index).map_or(snapshot.len(), |cursor| {
                let range = cursor.selection.range();
                if range.is_empty() {
                    range.start
                        - snapshot[..range.start]
                            .chars()
                            .next_back()
                            .map_or(0, char::len_utf8)
                } else {
                    range.start
                }
            });
            (start < end)
                .then(|| occurrences(start..end).next())
                .flatten()
        });
    let Some(next) = next else { return false };
    let mut entries = set.entries().to_vec();
    let primary = entries.len();
    entries.push(selected(next));
    document.set_selections(entries, primary);
    true
}

pub(crate) fn paste(document: &mut Document, text: &str) {
    let count = document.selections().entries().len();
    if count > 1 {
        let mut lines = text.split('\n');
        if lines.clone().count() == count {
            document.replace_selections(|_| lines.next().unwrap());
            return;
        }
    }
    document.replace_selections(|_| text);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ranges(doc: &Document) -> Vec<Range<usize>> {
        doc.selections()
            .entries()
            .iter()
            .map(|cursor| cursor.selection.range())
            .collect()
    }

    #[test]
    fn next_occurrence_selects_the_word_then_wraps_without_duplicates() {
        let mut doc = Document::new("ёж Ёж ёж");
        let last = doc.len() - "ёж".len();
        doc.select(Selection::caret(last + "ё".len()));
        assert!(select_occurrences(&mut doc, false));
        assert_eq!(ranges(&doc), [last..doc.len()]);
        assert!(select_occurrences(&mut doc, false));
        assert_eq!(ranges(&doc), [0..4, last..doc.len()]);
        assert_eq!(doc.selection().range(), 0..4);
        assert!(!select_occurrences(&mut doc, false));
    }

    #[test]
    fn select_all_keeps_the_seed_and_selects_adjacent_literal_matches() {
        let mut doc = Document::new("aaaaaa");
        doc.select(Selection { anchor: 5, head: 3 });
        assert!(select_occurrences(&mut doc, true));
        assert_eq!(ranges(&doc), [0..2, 3..5]);
        assert_eq!(doc.selection(), Selection { anchor: 5, head: 3 });

        doc.select(Selection { anchor: 2, head: 4 });
        assert!(select_occurrences(&mut doc, true));
        assert_eq!(ranges(&doc), [0..2, 2..4, 4..6]);
    }

    #[test]
    fn vertical_addition_remembers_the_grapheme_column_after_a_short_row() {
        let mut doc = Document::new("я👩‍💻x\nq\nабя\n");
        let first = "я👩‍💻".len();
        doc.select(Selection::caret(first));
        let rows = VisibleRows::default();
        assert!(add_vertical(&mut doc, 1, &rows));
        assert_eq!(doc.selection().head, doc.line_start(1) + 1);
        assert!(add_vertical(&mut doc, 1, &rows));
        assert_eq!(doc.selection().head, doc.line_start(2) + "аб".len());
        assert!(add_vertical(&mut doc, 1, &rows));
        assert_eq!(doc.selection().head, doc.len());
        assert!(!add_vertical(&mut doc, 1, &rows));
        assert!(!add_cursor(&mut doc, first, None));
        assert_eq!(doc.selections().entries().len(), 4);
    }

    #[test]
    fn paste_distributes_crlf_and_empty_lines_then_falls_back_to_the_full_text() {
        let mut doc = Document::new("x\nx\nx");
        doc.set_selections(
            [0, 2, 4].map(Selection::caret).map(Cursor::from).to_vec(),
            2,
        );
        let text = editor_workspace::normalize("я\r\n\r\n🦀");
        paste(&mut doc, &text);
        assert_eq!(doc.snapshot().text(), "яx\nx\n🦀x");
        doc.undo();
        paste(&mut doc, "a\n");
        assert_eq!(doc.snapshot().text(), "a\nx\na\nx\na\nx");
    }
}
