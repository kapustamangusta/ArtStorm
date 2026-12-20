use std::{
    ops::Range,
    path::{Path, PathBuf},
};

pub mod lsp;
mod syntax;

pub use syntax::{BlockRange, Highlight, HighlightKind, Symbol, SymbolKind, Syntax, TestCall};

fn changed_bytes(old: &str, new: &str) -> (Range<usize>, Range<usize>) {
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
    (start..old.len() - tail, start..new.len() - tail)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Language {
    Rust,
    Python,
    JavaScript,
    Jsx,
    TypeScript,
    Tsx,
}

impl Language {
    pub fn from_path(path: &Path) -> Option<Self> {
        Some(
            match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
                "rs" => Self::Rust,
                "py" | "pyi" | "pyw" => Self::Python,
                "js" | "mjs" | "cjs" => Self::JavaScript,
                "jsx" => Self::Jsx,
                "ts" | "mts" | "cts" => Self::TypeScript,
                "tsx" => Self::Tsx,
                _ => return None,
            },
        )
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::Python => "python",
            Self::JavaScript => "javascript",
            Self::Jsx => "javascriptreact",
            Self::TypeScript => "typescript",
            Self::Tsx => "typescriptreact",
        }
    }

    pub fn server(self) -> lsp::Server {
        match self {
            Self::Rust => lsp::Server::RustAnalyzer,
            Self::Python => lsp::Server::Pyright,
            _ => lsp::Server::TypeScript,
        }
    }

    pub fn folds_braces(self) -> bool {
        self != Self::Python
    }

    pub fn project_root(self, path: &Path) -> Option<PathBuf> {
        let markers: &[&str] = match self.server() {
            lsp::Server::RustAnalyzer => &["Cargo.toml"],
            lsp::Server::Pyright => &[
                "pyrightconfig.json",
                "pyproject.toml",
                "setup.py",
                "requirements.txt",
            ],
            lsp::Server::TypeScript => &["tsconfig.json", "jsconfig.json", "package.json"],
        };
        path.ancestors()
            .skip(1)
            .find(|dir| markers.iter().any(|marker| dir.join(marker).is_file()))
            .or_else(|| path.parent())
            .map(Path::to_owned)
    }
}
