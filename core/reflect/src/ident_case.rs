//! Identifier word splitting, case conversion, detection, and Rust identifier helpers.

/// Options controlling how [`split_words_with`] breaks an identifier into words.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SplitOptions {
    /// When `true`, digit runs stay attached to adjacent words instead of being split at
    /// letter↔digit boundaries (e.g. `vec3Length` → `["vec3", "Length"]`).
    pub digits_attach: bool,
}

/// Naming case styles supported by [`convert`] and [`detect`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Case {
    /// `snake_case`
    Snake,
    /// `SCREAMING_SNAKE_CASE`
    ScreamingSnake,
    /// `camelCase`
    Camel,
    /// `PascalCase`
    Pascal,
    /// `kebab-case`
    Kebab,
    /// `Title Case`
    Title,
    /// `Sentence case`
    Sentence,
    /// `lower case`
    Lower,
    /// `UPPER CASE`
    Upper,
}

/// Known acronyms preserved in uppercase by [`display_name`] (sorted for binary search).
const KNOWN_ACRONYMS: &[&str] = &["FOV", "HDR", "ID", "LOD", "RGB", "UV"];

/// Rust 2021 strict and reserved keywords in strict ASCII lexicographical order.
const RUST_2021_KEYWORDS: &[&str] = &[
    "Self", "abstract", "as", "async", "await", "become", "box", "break", "const", "continue",
    "crate", "do", "dyn", "else", "enum", "extern", "false", "final", "fn", "for", "if", "impl",
    "in", "let", "loop", "macro", "match", "mod", "move", "mut", "override", "priv", "pub", "ref",
    "return", "self", "static", "struct", "super", "trait", "true", "try", "type", "typeof",
    "unsafe", "unsized", "use", "virtual", "where", "while", "yield",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CharKind {
    Separator,
    Lower,
    Upper,
    Digit,
    Other,
}

fn char_kind(c: char) -> CharKind {
    if c == '_' || c == '-' || c == '.' || c.is_whitespace() {
        CharKind::Separator
    } else if c.is_lowercase() {
        CharKind::Lower
    } else if c.is_uppercase() {
        CharKind::Upper
    } else if c.is_ascii_digit() {
        CharKind::Digit
    } else {
        CharKind::Other
    }
}

/// Splits an identifier into words using default options (`digits_attach: false`).
///
/// Splits on `_`, `-`, whitespace, `.`, `lower→Upper` transitions, acronym boundaries
/// (`HTTPServer` → `["HTTP", "Server"]`), and letter↔digit boundaries
/// (`vec3Length` → `["vec", "3", "Length"]`). Empty segments are dropped.
pub fn split_words(ident: &str) -> Vec<String> {
    split_words_with(ident, SplitOptions::default())
}

/// Splits an identifier into words according to `options`.
pub fn split_words_with(ident: &str, options: SplitOptions) -> Vec<String> {
    let mut iter = ident.chars().peekable();
    let mut words = Vec::new();
    let mut current = String::new();
    let mut prev_kind = CharKind::Separator;

    while let Some(ch) = iter.next() {
        let kind = char_kind(ch);
        if kind == CharKind::Separator {
            if !current.is_empty() {
                words.push(std::mem::take(&mut current));
            }
            prev_kind = CharKind::Separator;
            continue;
        }

        let next_kind = iter.peek().copied().map(char_kind);
        let should_split = !current.is_empty()
            && match (prev_kind, kind) {
                (CharKind::Lower, CharKind::Upper) => true,
                (CharKind::Upper, CharKind::Upper) => next_kind == Some(CharKind::Lower),
                (CharKind::Lower | CharKind::Upper, CharKind::Digit)
                | (CharKind::Digit, CharKind::Lower) => !options.digits_attach,
                (CharKind::Digit, CharKind::Upper) => {
                    !options.digits_attach || next_kind == Some(CharKind::Lower)
                }
                _ => false,
            };

        if should_split {
            words.push(std::mem::take(&mut current));
        }

        current.push(ch);
        prev_kind = kind;
    }

    if !current.is_empty() {
        words.push(current);
    }

    words
}

fn push_lower(out: &mut String, s: &str) {
    for c in s.chars() {
        for lc in c.to_lowercase() {
            out.push(lc);
        }
    }
}

fn push_upper(out: &mut String, s: &str) {
    for c in s.chars() {
        for uc in c.to_uppercase() {
            out.push(uc);
        }
    }
}

fn push_capitalized(out: &mut String, s: &str) {
    let mut chars = s.chars();
    if let Some(first) = chars.next() {
        for uc in first.to_uppercase() {
            out.push(uc);
        }
        for c in chars {
            for lc in c.to_lowercase() {
                out.push(lc);
            }
        }
    }
}

fn join_with(
    words: &[String],
    sep: &str,
    mut write_word: impl FnMut(&mut String, usize, &str),
) -> String {
    let mut out = String::new();
    for (i, word) in words.iter().enumerate() {
        if i > 0 && !sep.is_empty() {
            out.push_str(sep);
        }
        write_word(&mut out, i, word);
    }
    out
}

/// Converts `ident` into the requested [`Case`].
///
/// Case mapping uses `char::to_lowercase` / `char::to_uppercase` only so behavior is
/// deterministic and locale-free.
pub fn convert(ident: &str, case: Case) -> String {
    let words = split_words(ident);
    if words.is_empty() {
        return String::new();
    }

    match case {
        Case::Snake => join_with(&words, "_", |out, _, w| push_lower(out, w)),
        Case::ScreamingSnake => join_with(&words, "_", |out, _, w| push_upper(out, w)),
        Case::Camel => join_with(&words, "", |out, i, w| {
            if i == 0 {
                push_lower(out, w);
            } else {
                push_capitalized(out, w);
            }
        }),
        Case::Pascal => join_with(&words, "", |out, _, w| push_capitalized(out, w)),
        Case::Kebab => join_with(&words, "-", |out, _, w| push_lower(out, w)),
        Case::Title => join_with(&words, " ", |out, _, w| push_capitalized(out, w)),
        Case::Sentence => join_with(&words, " ", |out, i, w| {
            if i == 0 {
                push_capitalized(out, w);
            } else {
                push_lower(out, w);
            }
        }),
        Case::Lower => join_with(&words, " ", |out, _, w| push_lower(out, w)),
        Case::Upper => join_with(&words, " ", |out, _, w| push_upper(out, w)),
    }
}

fn is_capitalized_word(word: &str) -> bool {
    let mut chars = word.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_uppercase() && chars.all(|c| !c.is_uppercase())
}

fn has_no_uppercase(word: &str) -> bool {
    word.chars().all(|c| !c.is_uppercase())
}

fn has_no_lowercase(word: &str) -> bool {
    word.chars().all(|c| !c.is_lowercase())
}

/// Detects the [`Case`] of `ident`, returning `None` for empty, mixed, or ambiguous inputs.
pub fn detect(ident: &str) -> Option<Case> {
    if ident.is_empty() {
        return None;
    }

    let mut has_underscore = false;
    let mut has_hyphen = false;
    let mut has_space = false;
    let mut has_lower = false;
    let mut has_upper = false;
    let mut prev_was_sep = true;

    for c in ident.chars() {
        match c {
            '_' | '-' | ' ' => {
                if prev_was_sep {
                    // Leading or consecutive separator.
                    return None;
                }
                match c {
                    '_' => has_underscore = true,
                    '-' => has_hyphen = true,
                    ' ' => has_space = true,
                    _ => unreachable!(),
                }
                prev_was_sep = true;
            }
            '.' => return None,
            c if c.is_whitespace() => return None,
            c => {
                if c.is_lowercase() {
                    has_lower = true;
                } else if c.is_uppercase() {
                    has_upper = true;
                }
                prev_was_sep = false;
            }
        }
    }

    // Trailing separator or no cased letters at all.
    if prev_was_sep || (!has_lower && !has_upper) {
        return None;
    }

    let sep_count = u8::from(has_underscore) + u8::from(has_hyphen) + u8::from(has_space);
    if sep_count > 1 {
        return None;
    }

    if has_underscore {
        return match (has_lower, has_upper) {
            (true, false) => Some(Case::Snake),
            (false, true) => Some(Case::ScreamingSnake),
            _ => None,
        };
    }

    if has_hyphen {
        return if has_lower && !has_upper {
            Some(Case::Kebab)
        } else {
            None
        };
    }

    if has_space {
        if has_lower && !has_upper {
            return Some(Case::Lower);
        }
        if has_upper && !has_lower {
            return Some(Case::Upper);
        }

        let words: Vec<&str> = ident.split(' ').collect();
        let all_title_or_caseless = words
            .iter()
            .all(|w| is_capitalized_word(w) || (has_no_uppercase(w) && has_no_lowercase(w)));
        if all_title_or_caseless && words.iter().any(|w| is_capitalized_word(w)) {
            return Some(Case::Title);
        }

        if let Some((first, rest)) = words.split_first()
            && is_capitalized_word(first)
            && !rest.is_empty()
            && rest.iter().all(|w| has_no_uppercase(w))
        {
            return Some(Case::Sentence);
        }

        return None;
    }

    // No separators present.
    if has_lower && !has_upper {
        return Some(Case::Lower);
    }
    if has_upper && !has_lower {
        return Some(Case::Upper);
    }

    let first = ident.chars().next()?;
    if first.is_lowercase() {
        Some(Case::Camel)
    } else if first.is_uppercase() {
        Some(Case::Pascal)
    } else {
        None
    }
}

/// Converts a struct or property field name into an inspector-friendly Title Case label.
///
/// Strips a leading `r#` raw prefix, a leading `m_` member prefix, and any leading `_`
/// underscores, and preserves known acronyms (`ID`, `UV`, `RGB`, `HDR`, `LOD`, `FOV`) in
/// uppercase.
pub fn display_name(field: &str) -> String {
    let s = field.strip_prefix("r#").unwrap_or(field);
    let s = s.strip_prefix("m_").unwrap_or(s);
    let s = s.trim_start_matches('_');

    let words = split_words(s);
    if words.is_empty() {
        return String::new();
    }

    let mut upper = String::new();
    join_with(&words, " ", |out, _, w| {
        upper.clear();
        push_upper(&mut upper, w);
        if KNOWN_ACRONYMS.binary_search(&upper.as_str()).is_ok() {
            out.push_str(&upper);
        } else {
            push_capitalized(out, w);
        }
    })
}

fn is_rust_keyword(s: &str) -> bool {
    RUST_2021_KEYWORDS.binary_search(&s).is_ok()
}

/// Returns `true` if `s` is a valid non-keyword ASCII Rust 2021 identifier.
///
/// Rejects empty strings, `_`, strings starting with a digit, non-ASCII or punctuation
/// characters, and Rust 2021 strict and reserved keywords.
pub fn is_valid_rust_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if s == "_" {
        return false;
    }
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return false;
    }
    !is_rust_keyword(s)
}

/// Converts `s` into a Rust field name in `snake_case`.
///
/// Strips a leading `r#` prefix, treats any character that is not alphanumeric or `_` as a
/// word separator, returns `"_"` for empty or separator-only input, prefixes `"_"` when the
/// converted name starts with an ASCII digit, appends `"_"` for keywords that cannot be raw
/// identifiers (`self`, `Self`, `super`, `crate`), and prefixes `"r#"` for all other Rust
/// 2021 strict or reserved keywords.
pub fn to_rust_field(s: &str) -> String {
    let stripped = s.strip_prefix("r#").unwrap_or(s);
    let sanitized: String = stripped
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let words = split_words_with(
        &sanitized,
        SplitOptions {
            digits_attach: true,
        },
    );
    if words.is_empty() {
        return String::from("_");
    }

    let snake = join_with(&words, "_", |out, _, w| push_lower(out, w));
    if snake.is_empty() {
        return String::from("_");
    }

    if snake.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        let mut out = String::with_capacity(snake.len() + 1);
        out.push('_');
        out.push_str(&snake);
        return out;
    }

    if matches!(snake.as_str(), "self" | "super" | "crate") {
        let mut out = String::with_capacity(snake.len() + 1);
        out.push_str(&snake);
        out.push('_');
        return out;
    }

    if is_rust_keyword(&snake) {
        let mut out = String::with_capacity(snake.len() + 2);
        out.push_str("r#");
        out.push_str(&snake);
        return out;
    }

    snake
}
