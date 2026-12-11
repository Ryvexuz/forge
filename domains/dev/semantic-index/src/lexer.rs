//! Tokenizer and language tag for Rust, Python, JSON, and LL source files.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    Rust,
    Ll,
    Python,
    Json,
}

impl Lang {
    /// Detects source language from a file path extension.
    pub fn from_path(path: &str) -> Option<Self> {
        let lower = path.to_ascii_lowercase();
        if lower.ends_with(".rs") {
            Some(Self::Rust)
        } else if lower.ends_with(".ll") {
            Some(Self::Ll)
        } else if lower.ends_with(".py") || lower.ends_with(".pyi") {
            Some(Self::Python)
        } else if lower.ends_with(".json") {
            Some(Self::Json)
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokKind {
    Ident,
    Number,
    StringLit,
    Punct,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub kind: TokKind,
    pub text: String,
    pub start: usize,
    pub end: usize,
    pub line: usize,
}

pub fn tokenize(src: &str, lang: Lang) -> Vec<Token> {
    let bytes = src.as_bytes();
    let n = bytes.len();
    let mut i = 0;
    let mut line = 1_usize;
    let mut out = Vec::new();

    while i < n {
        let b = bytes[i];
        if b == b'\n' {
            line += 1;
            i += 1;
            continue;
        }
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Line comments: `//` (Rust/LL/JSON) or `;`/`#` (LL) or `#` (Python)
        if (b == b'/' && i + 1 < n && bytes[i + 1] == b'/')
            || (lang == Lang::Ll && (b == b';' || b == b'#'))
            || (lang == Lang::Python && b == b'#')
        {
            while i < n && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Block comments `/* ... */`
        if b == b'/' && i + 1 < n && bytes[i + 1] == b'*' {
            i += 2;
            let mut depth = 1_usize;
            while i < n && depth > 0 {
                if bytes[i] == b'\n' {
                    line += 1;
                    i += 1;
                } else if bytes[i] == b'/' && i + 1 < n && bytes[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && i + 1 < n && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        // String literal
        if b == b'"' {
            let start = i;
            let start_line = line;
            i += 1;
            while i < n {
                if bytes[i] == b'\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'\n' {
                    line += 1;
                }
                if bytes[i] == b'"' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            out.push(Token {
                kind: TokKind::StringLit,
                text: src[start..i].to_string(),
                start,
                end: i,
                line: start_line,
            });
            continue;
        }
        // Identifier (`@foo`, `%bar`, or standard `[A-Za-z_][A-Za-z0-9_]*`)
        if is_ident_start(b, lang) {
            let start = i;
            i += 1;
            while i < n && is_ident_cont(bytes[i]) {
                i += 1;
            }
            out.push(Token {
                kind: TokKind::Ident,
                text: src[start..i].to_string(),
                start,
                end: i,
                line,
            });
            continue;
        }
        // Number literal
        if b.is_ascii_digit() {
            let start = i;
            i += 1;
            while i < n && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'.' || bytes[i] == b'_') {
                i += 1;
            }
            out.push(Token {
                kind: TokKind::Number,
                text: src[start..i].to_string(),
                start,
                end: i,
                line,
            });
            continue;
        }
        // Single punctuation byte
        let start = i;
        i += 1;
        while !src.is_char_boundary(i) {
            i += 1;
        }
        out.push(Token {
            kind: TokKind::Punct,
            text: src[start..i].to_string(),
            start,
            end: i,
            line,
        });
    }

    out
}

fn is_ident_start(b: u8, lang: Lang) -> bool {
    b.is_ascii_alphabetic()
        || b == b'_'
        || (lang == Lang::Ll && (b == b'@' || b == b'%'))
}

fn is_ident_cont(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

pub fn is_rust_keyword(word: &str) -> bool {
    matches!(
        word,
        "as" | "async"
            | "await"
            | "break"
            | "const"
            | "continue"
            | "crate"
            | "dyn"
            | "else"
            | "enum"
            | "extern"
            | "false"
            | "fn"
            | "for"
            | "if"
            | "impl"
            | "in"
            | "let"
            | "loop"
            | "match"
            | "mod"
            | "move"
            | "mut"
            | "pub"
            | "ref"
            | "return"
            | "self"
            | "Self"
            | "static"
            | "struct"
            | "super"
            | "trait"
            | "true"
            | "type"
            | "unsafe"
            | "use"
            | "where"
            | "while"
    )
}
