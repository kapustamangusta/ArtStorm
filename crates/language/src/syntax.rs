use std::ops::Range;

use anyhow::Result;
use streaming_iterator::StreamingIterator as _;
use tree_sitter::{InputEdit, Parser, Point, Query, QueryCursor, Tree};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HighlightKind {
    Comment,
    Keyword,
    String,
    Number,
    Type,
    Function,
    Constant,
    Punctuation,
}

#[derive(Clone, Debug)]
pub struct Highlight {
    pub range: Range<usize>,
    pub kind: HighlightKind,
}

pub struct RustSyntax {
    parser: Parser,
    query: Query,
    tree: Option<Tree>,
    text: String,
}

impl RustSyntax {
    pub fn new() -> Result<Self> {
        let language = tree_sitter_rust::LANGUAGE.into();
        let mut parser = Parser::new();
        parser.set_language(&language)?;
        let query = Query::new(&language, tree_sitter_rust::HIGHLIGHTS_QUERY)?;
        Ok(Self {
            parser,
            query,
            tree: None,
            text: String::new(),
        })
    }

    pub fn update(&mut self, text: String) -> Vec<Highlight> {
        if let Some(tree) = &mut self.tree {
            tree.edit(&changed_range(&self.text, &text));
        }
        self.tree = self.parser.parse(&text, self.tree.as_ref());
        self.text = text;
        let Some(tree) = &self.tree else {
            return Vec::new();
        };
        let mut cursor = QueryCursor::new();
        let mut captures = cursor.captures(&self.query, tree.root_node(), self.text.as_bytes());
        let names = self.query.capture_names();
        let mut highlights = Vec::new();
        while let Some((query_match, index)) = captures.next() {
            let capture = query_match.captures[*index];
            let name = names[capture.index as usize];
            let kind = match name.split('.').next().unwrap_or(name) {
                "comment" => HighlightKind::Comment,
                "keyword" => HighlightKind::Keyword,
                "string" | "escape" | "character" => HighlightKind::String,
                "number" | "float" => HighlightKind::Number,
                "type" | "constructor" => HighlightKind::Type,
                "function" => HighlightKind::Function,
                "constant" | "attribute" | "boolean" => HighlightKind::Constant,
                "punctuation" | "operator" => HighlightKind::Punctuation,
                _ => continue,
            };
            highlights.push(Highlight {
                range: capture.node.byte_range(),
                kind,
            });
        }
        highlights.sort_by_key(|highlight| {
            (
                highlight.range.start,
                std::cmp::Reverse(highlight.range.end),
            )
        });
        highlights
    }
}

fn changed_range(old: &str, new: &str) -> InputEdit {
    let mut start = old
        .bytes()
        .zip(new.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    while !old.is_char_boundary(start) || !new.is_char_boundary(start) {
        start -= 1;
    }
    let mut tail = old.as_bytes()[start..]
        .iter()
        .rev()
        .zip(new.as_bytes()[start..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    while !old.is_char_boundary(old.len() - tail) || !new.is_char_boundary(new.len() - tail) {
        tail -= 1;
    }
    let old_end = old.len() - tail;
    let new_end = new.len() - tail;
    InputEdit {
        start_byte: start,
        old_end_byte: old_end,
        new_end_byte: new_end,
        start_position: point_at(old, start),
        old_end_position: point_at(old, old_end),
        new_end_position: point_at(new, new_end),
    }
}

fn point_at(text: &str, byte: usize) -> Point {
    let prefix = &text[..byte];
    Point {
        row: prefix.bytes().filter(|byte| *byte == b'\n').count(),
        column: prefix.rsplit('\n').next().unwrap_or_default().len(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incremental_edit_matches_fresh_parse() -> Result<()> {
        let mut syntax = RustSyntax::new()?;
        syntax.update("fn a() { let x = \"ёж\"; }".to_owned());
        let text = "fn a() {\n let x = \"ї🦀\";\n // конец\n}".to_owned();
        let incremental = syntax.update(text.clone());
        let fresh = RustSyntax::new()?.update(text);
        assert!(!fresh.is_empty());
        let pairs = |spans: Vec<Highlight>| {
            spans
                .into_iter()
                .map(|span| (span.range, span.kind))
                .collect::<Vec<_>>()
        };
        assert_eq!(pairs(incremental), pairs(fresh));
        Ok(())
    }
}
