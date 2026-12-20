mod test_calls;
pub use test_calls::TestCall;

use std::{borrow::Cow, ops::Range};

use anyhow::Result;
use streaming_iterator::StreamingIterator as _;
use tree_sitter::{InputEdit, Node, Parser, Point, Query, QueryCursor, Tree};

use crate::{Language, changed_bytes};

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
pub struct BlockRange {
    pub open: usize,
    pub close: usize,
    pub start_line: usize,
    pub end_line: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SymbolKind {
    Function,
    Method,
    Module,
    Struct,
    Class,
    Interface,
    Enum,
    Variant,
    Union,
    Trait,
    Type,
    Constant,
    Static,
    Macro,
}

impl SymbolKind {
    fn for_rust_node(node: Node<'_>) -> Option<Self> {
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

    fn for_node(language: Language, node: Node<'_>) -> Option<Self> {
        match language {
            Language::Rust => Self::for_rust_node(node),
            Language::Python => Some(match node.kind() {
                "class_definition" => Self::Class,
                "function_definition" => {
                    let mut parent = node.parent()?;
                    if parent.kind() == "decorated_definition" {
                        parent = parent.parent()?;
                    }
                    if parent.kind() == "block"
                        && parent
                            .parent()
                            .is_some_and(|node| node.kind() == "class_definition")
                    {
                        Self::Method
                    } else {
                        Self::Function
                    }
                }
                _ => return None,
            }),
            _ => Some(match node.kind() {
                "function_declaration"
                | "generator_function_declaration"
                | "function_signature" => Self::Function,
                "method_definition" | "method_signature" => Self::Method,
                "class_declaration" | "abstract_class_declaration" => Self::Class,
                "interface_declaration" => Self::Interface,
                "type_alias_declaration" => Self::Type,
                "enum_declaration" => Self::Enum,
                "internal_module" => Self::Module,
                "variable_declarator" => match node.child_by_field_name("value")?.kind() {
                    "arrow_function" | "function_expression" | "generator_function" => {
                        Self::Function
                    }
                    "class" => Self::Class,
                    _ => return None,
                },
                _ => return None,
            }),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Symbol {
    pub name: String,
    pub kind: SymbolKind,
    pub line: usize,
    pub byte: usize,
}

pub struct Syntax {
    language: Language,
    parser: Parser,
    query: Query,
    tree: Option<Tree>,
    text: String,
}

impl Syntax {
    pub fn new(language: Language) -> Result<Self> {
        let javascript = tree_sitter_javascript::HIGHLIGHT_QUERY;
        let jsx = tree_sitter_javascript::JSX_HIGHLIGHT_QUERY;
        let typescript = tree_sitter_typescript::HIGHLIGHTS_QUERY;
        let (grammar, highlights) = match language {
            Language::Rust => (
                tree_sitter_rust::LANGUAGE,
                Cow::Borrowed(tree_sitter_rust::HIGHLIGHTS_QUERY),
            ),
            Language::Python => (
                tree_sitter_python::LANGUAGE,
                Cow::Borrowed(tree_sitter_python::HIGHLIGHTS_QUERY),
            ),
            Language::JavaScript | Language::Jsx => (
                tree_sitter_javascript::LANGUAGE,
                Cow::Owned(format!("{javascript}\n{jsx}")),
            ),
            Language::TypeScript => (
                tree_sitter_typescript::LANGUAGE_TYPESCRIPT,
                Cow::Owned(format!("{javascript}\n{typescript}")),
            ),
            Language::Tsx => (
                tree_sitter_typescript::LANGUAGE_TSX,
                Cow::Owned(format!("{javascript}\n{typescript}\n{jsx}")),
            ),
        };
        let grammar = grammar.into();
        let mut parser = Parser::new();
        parser.set_language(&grammar)?;
        let query = Query::new(&grammar, &highlights)?;
        Ok(Self {
            language,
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
                "type" | "constructor" | "tag" => HighlightKind::Type,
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

    pub fn symbols(&mut self, text: String) -> Vec<Symbol> {
        self.parse(text);
        let Some(tree) = &self.tree else {
            return Vec::new();
        };
        let mut symbols = Vec::new();
        visit_nodes(tree, |node| {
            if let Some(kind) = SymbolKind::for_node(self.language, node)
                && let Some(name) = node
                    .child_by_field_name("name")
                    .filter(|name| !name.is_missing())
            {
                symbols.push(Symbol {
                    name: self.text[name.byte_range()].to_owned(),
                    kind,
                    line: name.start_position().row,
                    byte: name.start_byte(),
                });
            }
        });
        symbols
    }

    pub fn blocks(&self) -> Vec<BlockRange> {
        if !self.language.folds_braces() {
            return Vec::new();
        }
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
                blocks.push(BlockRange {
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
    let (old_bytes, new_bytes) = changed_bytes(old, new);
    InputEdit {
        start_byte: old_bytes.start,
        old_end_byte: old_bytes.end,
        new_end_byte: new_bytes.end,
        start_position: point_at(old, old_bytes.start),
        old_end_position: point_at(old, old_bytes.end),
        new_end_position: point_at(new, new_bytes.end),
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
    use anyhow::Context as _;

    #[test]
    fn new_languages_highlight_and_navigate_to_symbols() -> Result<()> {
        for (language, text, name, kind) in [
            (
                Language::Python,
                "class Пример:\n    def run(self):\n        return 'ёж'\n",
                "run",
                SymbolKind::Method,
            ),
            (
                Language::JavaScript,
                "export const greet = () => 'hello';\n",
                "greet",
                SymbolKind::Function,
            ),
            (
                Language::Jsx,
                "export function View() { return <main>Hello</main>; }\n",
                "View",
                SymbolKind::Function,
            ),
            (
                Language::TypeScript,
                "export interface Widget { size: number }\n",
                "Widget",
                SymbolKind::Interface,
            ),
            (
                Language::Tsx,
                "export function View(): unknown { return <main />; }\n",
                "View",
                SymbolKind::Function,
            ),
        ] {
            let mut syntax =
                Syntax::new(language).with_context(|| format!("{} grammar", language.id()))?;
            let highlights = syntax.update(text.to_owned());
            assert!(
                highlights
                    .iter()
                    .any(|span| span.kind == HighlightKind::Keyword),
                "{}",
                language.id()
            );
            let symbols = syntax.symbols(text.to_owned());
            let symbol = symbols
                .iter()
                .find(|symbol| symbol.name == name)
                .expect(language.id());
            assert_eq!(symbol.kind, kind);
            assert_eq!(symbol.byte, text.find(name).unwrap());
        }
        Ok(())
    }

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
        let mut syntax = Syntax::new(Language::Rust)?;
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
        let mut syntax = Syntax::new(Language::Rust)?;
        syntax.update("fn a() { let x = \"ёж\"; }".to_owned());
        let text = "fn a() {\n let x = \"ї🦀\";\n // конец\n}".to_owned();
        let incremental = syntax.update(text.clone());
        let fresh = Syntax::new(Language::Rust)?.update(text);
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
        let mut syntax = Syntax::new(Language::Rust)?;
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
                ("Widget", SymbolKind::Struct, 1),
                ("now", SymbolKind::Method, 3),
                ("новая", SymbolKind::Function, 6),
            ]
        );
        for symbol in symbols {
            assert!(edited[symbol.byte..].starts_with(&symbol.name));
        }
        Ok(())
    }
}
