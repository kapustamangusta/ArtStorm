use std::ops::Range;

use anyhow::Result;
use streaming_iterator::StreamingIterator as _;
use tree_sitter::{InputEdit, Node, Parser, Point, Query, QueryCursor, Tree};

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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RustBlock {
    pub open: usize,
    pub close: usize,
    pub start_line: usize,
    pub end_line: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RustSymbolKind {
    Function,
    Method,
    Module,
    Struct,
    Enum,
    Variant,
    Union,
    Trait,
    Type,
    Constant,
    Static,
    Macro,
}

impl RustSymbolKind {
    fn for_node(node: Node<'_>) -> Option<Self> {
        Some(match node.kind() {
            "function_item" | "function_signature_item" => {
                let parameters = node.child_by_field_name("parameters");
                if parameters.is_some_and(|parameters| {
                    parameters
                        .named_children(&mut parameters.walk())
                        .any(|parameter| {
                            parameter.kind() == "self_parameter"
                                || parameter
                                    .child_by_field_name("pattern")
                                    .is_some_and(|pattern| pattern.kind() == "self")
                        })
                }) {
                    Self::Method
                } else {
                    Self::Function
                }
            }
            "mod_item" => Self::Module,
            "struct_item" => Self::Struct,
            "enum_item" => Self::Enum,
            "enum_variant" => Self::Variant,
            "union_item" => Self::Union,
            "trait_item" => Self::Trait,
            "type_item" | "associated_type" => Self::Type,
            "const_item" => Self::Constant,
            "static_item" => Self::Static,
            "macro_definition" => Self::Macro,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RustSymbol {
    pub name: String,
    pub kind: RustSymbolKind,
    pub line: usize,
    pub byte: usize,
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
        self.parse(text);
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

    pub fn symbols(&mut self, text: String) -> Vec<RustSymbol> {
        self.parse(text);
        let Some(tree) = &self.tree else {
            return Vec::new();
        };
        let mut symbols = Vec::new();
        visit_nodes(tree, |node| {
            if let Some(kind) = RustSymbolKind::for_node(node)
                && let Some(name) = node
                    .child_by_field_name("name")
                    .filter(|name| !name.is_missing())
            {
                symbols.push(RustSymbol {
                    name: self.text[name.byte_range()].to_owned(),
                    kind,
                    line: name.start_position().row,
                    byte: name.start_byte(),
                });
            }
        });
        symbols
    }

    pub fn blocks(&self) -> Vec<RustBlock> {
        let Some(tree) = &self.tree else {
            return Vec::new();
        };
        let mut blocks = Vec::new();
        visit_nodes(tree, |node| {
            if node.is_named()
                && !node.is_error()
                && node.child_count() >= 2
                && node.end_position().row > node.start_position().row + 1
                && let (Some(open), Some(close)) =
                    (node.child(0), node.child((node.child_count() - 1) as u32))
                && open.kind() == "{"
                && close.kind() == "}"
                && !open.is_missing()
                && !close.is_missing()
                && close.start_position().row > open.start_position().row + 1
            {
                blocks.push(RustBlock {
                    open: open.start_byte(),
                    close: close.start_byte(),
                    start_line: open.start_position().row,
                    end_line: close.start_position().row,
                });
            }
        });
        blocks
    }

    fn parse(&mut self, text: String) {
        if let Some(tree) = &mut self.tree {
            if self.text == text {
                return;
            }
            tree.edit(&changed_range(&self.text, &text));
        }
        self.tree = self.parser.parse(&text, self.tree.as_ref());
        self.text = text;
    }
}

fn visit_nodes(tree: &Tree, mut visit: impl FnMut(Node<'_>)) {
    let mut cursor = tree.walk();
    loop {
        visit(cursor.node());
        if !cursor.goto_first_child() {
            while !cursor.goto_next_sibling() {
                if !cursor.goto_parent() {
                    return;
                }
            }
        }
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
    fn folds_use_paired_rust_braces_and_ignore_literals_and_comments() -> Result<()> {
        let text = concat!(
            "mod outer {\n",
            "    fn inner() {\n",
            "        let _ = r\"{\n",
            "            🦀\n",
            "        }\";\n",
            "        /* {\n",
            "        ignored\n",
            "        } */\n",
            "    }\n",
            "}\n",
            "fn short() {\n",
            "}\n",
            "fn incomplete() {\n",
            "    let x = 0;\n",
        );
        let mut syntax = RustSyntax::new()?;
        syntax.update(text.to_owned());
        let blocks = syntax.blocks();
        assert_eq!(
            blocks
                .iter()
                .map(|block| (block.start_line, block.end_line))
                .collect::<Vec<_>>(),
            [(0, 9), (1, 8)]
        );
        for block in blocks {
            assert_eq!(text.as_bytes()[block.open], b'{');
            assert_eq!(text.as_bytes()[block.close], b'}');
        }
        Ok(())
    }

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

    #[test]
    fn symbols_use_the_latest_buffer_and_utf8_positions() -> Result<()> {
        let mut syntax = RustSyntax::new()?;
        let original = "struct Widget;\nimpl Widget {\n    fn before(&self) {}\n}\n";
        syntax.update(original.to_owned());
        let edited = "// 🦀\nstruct Widget;\nimpl Widget {\n    fn now(self: Box<Self>) {}\n}\n\nfn новая() {}\n// fn ignored() {}\n";
        let symbols = syntax.symbols(edited.to_owned());
        assert_eq!(
            symbols
                .iter()
                .map(|symbol| (symbol.name.as_str(), symbol.kind, symbol.line))
                .collect::<Vec<_>>(),
            [
                ("Widget", RustSymbolKind::Struct, 1),
                ("now", RustSymbolKind::Method, 3),
                ("новая", RustSymbolKind::Function, 6),
            ]
        );
        for symbol in symbols {
            assert!(edited[symbol.byte..].starts_with(&symbol.name));
        }
        Ok(())
    }
}
