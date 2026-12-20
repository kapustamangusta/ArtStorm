use std::{ops::Range, time::Duration};

use editor_core::{Document, Selection};
use gpui::{Context, Task, Window};

use crate::{ArtStorm, editor::EditorLayout, pane::PaneId};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum FindField {
    Query,
    Replacement,
}

pub(crate) struct FieldInput {
    pub document: Document,
    pub layout: Option<EditorLayout>,
}

impl Default for FieldInput {
    fn default() -> Self {
        Self::new("")
    }
}

impl FieldInput {
    fn new(text: &str) -> Self {
        Self {
            document: Document::new(text),
            layout: None,
        }
    }
}

pub(crate) struct FindBar {
    query: FieldInput,
    replacement: FieldInput,
    pub replace: bool,
    pub focused: Option<FindField>,
    pub matches: Option<Matches>,
    key: Option<SearchKey>,
    task: Option<Task<()>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct SearchKey {
    pane: PaneId,
    tab: u64,
    version: u64,
    query_version: u64,
}

pub(crate) struct Matches {
    starts: Vec<usize>,
    width: usize,
    pub current: usize,
}

pub(crate) fn literal_matches<'a>(
    text: &'a str,
    query: &'a str,
) -> impl Iterator<Item = Range<usize>> + 'a {
    text.match_indices(query)
        .map(|(start, matched)| start..start + matched.len())
}

impl Matches {
    fn new(text: &str, query: &str) -> Self {
        let starts = if query.is_empty() {
            Vec::new()
        } else {
            literal_matches(text, query)
                .map(|range| range.start)
                .collect()
        };
        Self {
            starts,
            width: query.len(),
            current: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.starts.len()
    }

    fn range(&self, index: usize) -> Option<Range<usize>> {
        let start = *self.starts.get(index)?;
        Some(start..start + self.width)
    }

    fn select_near(&mut self, byte: usize) {
        self.current = self
            .starts
            .partition_point(|start| *start + self.width <= byte);
        if self.current == self.len() {
            self.current = 0;
        }
    }

    fn step(&mut self, backwards: bool) {
        self.current = if backwards {
            self.current
                .checked_sub(1)
                .unwrap_or_else(|| self.len().saturating_sub(1))
        } else if self.current + 1 < self.len() {
            self.current + 1
        } else {
            0
        };
    }

    pub fn in_line(
        &self,
        start: usize,
        end: usize,
    ) -> impl Iterator<Item = (Range<usize>, bool)> + '_ {
        let first = self
            .starts
            .partition_point(|byte| *byte + self.width <= start);
        self.starts[first..]
            .iter()
            .copied()
            .take_while(move |byte| *byte < end)
            .enumerate()
            .map(move |(index, byte)| {
                (
                    byte.max(start)..(byte + self.width).min(end),
                    first + index == self.current,
                )
            })
    }

    fn replace_all(&self, document: &mut Document, replacement: &str) {
        let Some(&first) = self.starts.first() else {
            return;
        };
        let edits = self
            .starts
            .iter()
            .map(|&start| (start..start + self.width, replacement))
            .collect();
        document.replace_ranges(edits, Some(Selection::caret(first)));
    }
}

impl FindBar {
    pub fn field(&self, field: FindField) -> &FieldInput {
        match field {
            FindField::Query => &self.query,
            FindField::Replacement => &self.replacement,
        }
    }

    pub fn field_mut(&mut self, field: FindField) -> &mut FieldInput {
        match field {
            FindField::Query => &mut self.query,
            FindField::Replacement => &mut self.replacement,
        }
    }

    pub fn caption(&self) -> String {
        if self.query.document.is_empty() {
            return String::new();
        }
        match &self.matches {
            Some(matches) if matches.len() > 0 => {
                format!("{} из {}", matches.current + 1, matches.len())
            }
            Some(_) => "Не найдено".to_owned(),
            None => "Поиск…".to_owned(),
        }
    }
}

impl ArtStorm {
    pub fn open_find(&mut self, replace: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_input_composition(window, cx);
        let Some(tab) = self.tab() else {
            self.report("Откройте файл для поиска", cx);
            return;
        };
        let initial_query = if self.find.is_none() {
            let document = &tab.file.document;
            let selection = document.selection().range();
            if selection.len() <= 4096 {
                let text = document.slice(selection);
                if text.contains('\n') {
                    String::new()
                } else {
                    text
                }
            } else {
                String::new()
            }
        } else {
            String::new()
        };
        self.close_picker(window, cx);
        let bar = self.find.get_or_insert_with(|| FindBar {
            query: FieldInput::new(&initial_query),
            replacement: FieldInput::new(""),
            replace,
            focused: None,
            matches: None,
            key: None,
            task: None,
        });
        bar.replace = replace;
        let field = if replace && !bar.query.document.is_empty() {
            FindField::Replacement
        } else {
            FindField::Query
        };
        self.focus_find_field(field, window, cx);
        self.refresh_find(window, cx);
    }

    pub fn focus_find_field(
        &mut self,
        field: FindField,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.finish_input_composition(window, cx);
        let Some(bar) = &mut self.find else { return };
        if let Some(panel) = &mut self.git {
            panel.focus = None;
        }
        bar.focused = Some(field);
        let document = &mut bar.field_mut(field).document;
        document.select(Selection {
            anchor: 0,
            head: document.len(),
        });
        self.suggestions = None;
        self.focus.focus(window, cx);
        cx.notify();
    }

    pub fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.find.take().is_none() {
            return false;
        }
        self.dragging = false;
        self.focus.focus(window, cx);
        cx.notify();
        true
    }

    pub fn refresh_find(&mut self, window: &Window, cx: &mut Context<Self>) {
        let pane = self.active_pane;
        let Some(id) = self.active_pane().selected else {
            return;
        };
        let (Some(tab), Some(bar)) = (self.buffers.iter().find(|tab| tab.id == id), &mut self.find)
        else {
            return;
        };
        let key = SearchKey {
            pane,
            tab: tab.id,
            version: tab.file.document.version(),
            query_version: bar.query.document.version(),
        };
        if bar.key == Some(key) {
            return;
        }
        bar.key = Some(key);
        bar.matches = None;
        bar.task = None;
        let query = bar.query.document.snapshot().text();
        if query.is_empty() {
            cx.notify();
            return;
        }
        let snapshot = tab.file.document.snapshot();
        let executor = cx.background_executor().clone();
        bar.task = Some(cx.spawn_in(window, async move |view, cx| {
            executor.timer(Duration::from_millis(70)).await;
            let mut matches = executor
                .spawn(async move { Matches::new(&snapshot.text(), &query) })
                .await;
            let _ = view.update_in(cx, |view, _, cx| {
                let Some(tab) = view
                    .tab()
                    .filter(|tab| tab.id == key.tab && tab.file.document.version() == key.version)
                else {
                    return;
                };
                let anchor = tab.file.document.selection().range().start;
                let Some(bar) = view.find.as_mut().filter(|bar| bar.key == Some(key)) else {
                    return;
                };
                matches.select_near(anchor);
                bar.matches = Some(matches);
                bar.task = None;
                if bar.focused.is_some() && view.picker.is_none() {
                    view.show_find_match(cx);
                } else {
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    pub fn navigate_find(&mut self, backwards: bool, cx: &mut Context<Self>) {
        if let Some(matches) = self.find.as_mut().and_then(|bar| bar.matches.as_mut()) {
            matches.step(backwards);
            self.show_find_match(cx);
        }
    }

    fn show_find_match(&mut self, cx: &mut Context<Self>) {
        let range = self.find.as_ref().and_then(|bar| {
            let matches = bar.matches.as_ref()?;
            matches.range(matches.current)
        });
        if let (Some(range), Some(tab)) = (range, self.tab_mut()) {
            tab.file.document.select(Selection {
                anchor: range.start,
                head: range.end,
            });
            self.selection_changed(cx);
        } else {
            cx.notify();
        }
    }

    pub fn replace_matches(&mut self, all: bool, window: &Window, cx: &mut Context<Self>) {
        self.finish_input_composition(window, cx);
        let pane = self.active_pane;
        let Some(id) = self.active_pane().selected else {
            return;
        };
        let (Some(tab), Some(bar)) = (
            self.buffers.iter_mut().find(|tab| tab.id == id),
            &mut self.find,
        ) else {
            return;
        };
        let document = &mut tab.file.document;
        let key = SearchKey {
            pane,
            tab: tab.id,
            version: document.version(),
            query_version: bar.query.document.version(),
        };
        let Some(matches) = bar
            .matches
            .as_ref()
            .filter(|matches| matches.len() > 0 && bar.key == Some(key))
        else {
            return;
        };
        let query = bar.query.document.snapshot().text();
        let replacement = bar.replacement.document.snapshot().text();
        if query == replacement {
            self.report("Текст замены совпадает с запросом", cx);
            return;
        }
        if all {
            matches.replace_all(document, &replacement);
        } else if let Some(range) = matches.range(matches.current) {
            document.replace(range, &replacement);
        }
        bar.focused = None;
        self.document_changed(window, cx);
        self.report("", cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use editor_core::SelectionSet;

    #[test]
    fn unicode_matches_wrap_and_mark_only_the_visible_part() {
        let mut matches = Matches::new("🦀ёж\nёж\nёж", "ёж");
        matches.select_near(6);
        assert_eq!(matches.range(matches.current), Some(4..8));
        matches.select_near(9);
        assert_eq!(matches.range(matches.current), Some(9..13));
        matches.step(true);
        assert_eq!(matches.range(matches.current), Some(4..8));
        assert_eq!(
            matches.in_line(4, 8).collect::<Vec<_>>(),
            vec![(4..8, true)]
        );
        matches.step(true);
        assert_eq!(matches.range(matches.current), Some(14..18));
        matches.step(false);
        assert_eq!(matches.range(matches.current), Some(4..8));
        assert_eq!(Matches::new("aaaaa", "aa").starts, [0, 2]);
        assert!(Matches::new("abc", "").starts.is_empty());
    }

    #[test]
    fn replacing_all_is_literal_and_undo_restores_the_original_selection() {
        let original = "🦀 x\nkeep x end";
        let mut document = Document::new(original);
        let selection = Selection {
            anchor: original.len(),
            head: 5,
        };
        document.select(selection);
        document.set_secondary_selections(Some(SelectionSet::single(Selection::caret(10))));
        Matches::new(original, "x").replace_all(&mut document, "$1 🧪");
        assert_eq!(document.snapshot().text(), "🦀 $1 🧪\nkeep $1 🧪 end");
        assert_eq!(
            document.secondary_selections().unwrap().primary().selection,
            Selection::caret(16)
        );
        document.undo();
        assert_eq!(document.snapshot().text(), original);
        assert_eq!(document.selection(), selection);
        assert_eq!(
            document.secondary_selections().unwrap().primary().selection,
            Selection::caret(10)
        );
        document.redo();
        assert_eq!(document.snapshot().text(), "🦀 $1 🧪\nkeep $1 🧪 end");
        Matches::new(&document.snapshot().text(), "$1 🧪").replace_all(&mut document, "");
        assert_eq!(document.snapshot().text(), "🦀 \nkeep  end");
    }
}
