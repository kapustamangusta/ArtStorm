use std::ops::Range;

use editor_core::{ByteAnchor, Document, SelectionSet};
use editor_language::BlockRange;

#[derive(Clone)]
struct FoldedBlock {
    open: ByteAnchor,
    close: ByteAnchor,
}

impl FoldedBlock {
    fn resolve(&self, document: &Document) -> Option<BlockRange> {
        let open = document.resolve_byte(&self.open)?;
        let close = document.resolve_byte(&self.close)?;
        let start_line = document.line_at(open);
        let end_line = document.line_at(close);
        (end_line > start_line + 1).then_some(BlockRange {
            open,
            close,
            start_line,
            end_line,
        })
    }
}

#[derive(Clone, Default)]
pub(crate) struct Folds {
    blocks: Vec<FoldedBlock>,
}

impl Folds {
    pub fn collapsed(&self, document: &Document) -> Vec<BlockRange> {
        let mut blocks: Vec<_> = self
            .blocks
            .iter()
            .filter_map(|block| block.resolve(document))
            .collect();
        blocks.sort_unstable_by_key(|block| block.open);
        blocks
    }

    pub fn toggle(&mut self, document: &mut Document, block: BlockRange) -> bool {
        if let Some(index) = self
            .blocks
            .iter()
            .position(|fold| fold.resolve(document) == Some(block))
        {
            self.blocks.remove(index);
            return false;
        }
        self.blocks.push(FoldedBlock {
            open: document.track_byte(block.open),
            close: document.track_byte(block.close),
        });
        true
    }

    pub fn reconcile(&mut self, document: &Document, blocks: &[BlockRange]) {
        if document.marked_range().is_none() {
            self.blocks.retain(|fold| {
                fold.resolve(document).is_some_and(|block| {
                    blocks
                        .binary_search_by_key(&block.open, |block| block.open)
                        .is_ok_and(|index| blocks[index] == block)
                })
            });
        }
    }

    pub fn reveal(&mut self, document: &Document, selections: &SelectionSet) -> bool {
        let count = self.blocks.len();
        if count == 0 {
            return false;
        }
        let mut lines: Vec<_> = selections
            .entries()
            .iter()
            .flat_map(|cursor| {
                let selection = cursor.selection;
                [
                    document.line_at(selection.anchor),
                    document.line_at(selection.head),
                ]
            })
            .collect();
        lines.sort_unstable();
        self.blocks.retain(|fold| {
            fold.resolve(document).is_none_or(|block| {
                let first = lines.partition_point(|&line| line <= block.start_line);
                lines.get(first).is_none_or(|&line| line >= block.end_line)
            })
        });
        self.blocks.len() != count
    }
}

/// Maps physical document lines to the rows left on screen by folding.
#[derive(Default)]
pub(crate) struct VisibleRows {
    hidden: Vec<HiddenRows>,
}

struct HiddenRows {
    lines: Range<usize>,
    removed: usize,
}

impl VisibleRows {
    pub fn new(collapsed: &[BlockRange]) -> Self {
        let mut hidden: Vec<HiddenRows> = Vec::new();
        let mut removed = 0;
        for block in collapsed {
            let lines = block.start_line + 1..block.end_line;
            if hidden
                .last()
                .is_some_and(|last| lines.start <= last.lines.end)
            {
                continue;
            }
            removed += lines.len();
            hidden.push(HiddenRows { lines, removed });
        }
        Self { hidden }
    }

    pub fn count(&self, line_count: usize) -> usize {
        line_count - self.hidden.last().map_or(0, |fold| fold.removed)
    }

    pub fn row(&self, line: usize) -> usize {
        let index = self.hidden.partition_point(|fold| fold.lines.start <= line);
        let Some(fold) = index.checked_sub(1).map(|i| &self.hidden[i]) else {
            return line;
        };
        if line < fold.lines.end {
            fold.lines.end - fold.removed - 1
        } else {
            line - fold.removed
        }
    }

    pub fn line(&self, row: usize) -> usize {
        let index = self
            .hidden
            .partition_point(|fold| fold.lines.end - fold.removed <= row);
        row + index.checked_sub(1).map_or(0, |i| self.hidden[i].removed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use editor_core::Selection;

    #[test]
    fn folded_rows_keep_original_line_numbers_and_skip_nested_bodies() {
        let mut document = Document::new("{\n{\na\n}\n}\n{\nb\n}\n");
        let outer = BlockRange {
            open: 0,
            close: 8,
            start_line: 0,
            end_line: 4,
        };
        let inner = BlockRange {
            open: 2,
            close: 6,
            start_line: 1,
            end_line: 3,
        };
        let next = BlockRange {
            open: 10,
            close: 14,
            start_line: 5,
            end_line: 7,
        };
        let mut folds = Folds::default();
        for block in [inner, outer, next] {
            assert!(folds.toggle(&mut document, block));
        }
        let rows = VisibleRows::new(&folds.collapsed(&document));
        assert_eq!(
            (0..rows.count(document.line_count()))
                .map(|row| rows.line(row))
                .collect::<Vec<_>>(),
            [0, 4, 5, 7, 8]
        );
        assert_eq!(rows.row(2), 0);
        assert_eq!(rows.row(6), 2);

        assert!(!folds.toggle(&mut document, outer));
        let rows = VisibleRows::new(&folds.collapsed(&document));
        assert_eq!(rows.line(1), 1);
        assert_eq!(rows.line(2), 3);

        document.select(Selection::caret(document.line_start(2)));
        assert!(folds.reveal(&document, document.selections()));
        assert_eq!(folds.collapsed(&document), [next]);
    }

    #[test]
    fn folds_follow_edits_and_undo_across_independent_panes() {
        let mut document = Document::new("{\na\n}\n");
        let original = BlockRange {
            open: 0,
            close: 4,
            start_line: 0,
            end_line: 2,
        };
        let mut first = Folds::default();
        assert!(first.toggle(&mut document, original));
        let mut second = first.clone();
        assert!(!second.toggle(&mut document, original));

        let prefix = "// 🦀\n";
        document.replace(0..0, prefix);
        let shifted = BlockRange {
            open: prefix.len(),
            close: prefix.len() + 4,
            start_line: 1,
            end_line: 3,
        };
        assert_eq!(first.collapsed(&document), [shifted]);
        assert!(second.collapsed(&document).is_empty());
        document.undo();
        assert_eq!(first.collapsed(&document), [original]);
        document.redo();
        assert_eq!(first.collapsed(&document), [shifted]);
        document.replace(shifted.close..shifted.close + 1, ";");
        assert!(first.collapsed(&document).is_empty());
    }
}
