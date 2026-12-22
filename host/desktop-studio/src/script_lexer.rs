//! Quoting-aware lexer for studio script lines.
//!
//! - Tokens are separated by whitespace.
//! - A token that starts with `"` or `'` runs to the matching quote and may
//!   contain whitespace and `#`. Inside a token, quotes are ordinary
//!   characters, so `driver's` and `name="x"` stay as written.
//! - Backslashes are literal, so `C:\temp\out.png` and `\\server\share` need no
//!   escaping. The one exception follows the Windows command-line rule, inside
//!   double quotes only: in a run of backslashes that ends at a `"`, each pair
//!   becomes one backslash, and a left-over backslash makes the quote literal.
//!   So `"say \"hi\""` is `say "hi"` and `"C:\dir\\"` is `C:\dir\`.
//! - Single-quoted text has no escapes.
//! - `#` at the start of a token begins a comment that runs to the end of the
//!   line. Elsewhere it is an ordinary character (`asset://a#b`).

// `lib.rs` declares this module but does not call it yet; remove once it does.
#![allow(dead_code)]

use std::fmt;
use std::iter::Peekable;
use std::str::Chars;

/// Why a line could not be tokenized. Columns count characters from 1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LexError {
    /// The quote opened at `column` is never closed.
    UnterminatedQuote { quote: char, column: usize },
    /// A closing quote at `column - 1` is followed by more token text.
    TextAfterQuote { column: usize },
}

impl fmt::Display for LexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnterminatedQuote { quote, column } => {
                write!(f, "unterminated {quote} quote at column {column}")
            }
            Self::TextAfterQuote { column } => write!(
                f,
                "expected a space after the closing quote at column {column}"
            ),
        }
    }
}

impl std::error::Error for LexError {}

/// Characters of a line with the column of the last one taken.
struct Cursor<'a> {
    chars: Peekable<Chars<'a>>,
    column: usize,
}

impl Cursor<'_> {
    fn next(&mut self) -> Option<char> {
        let c = self.chars.next();
        self.column += usize::from(c.is_some());
        c
    }

    fn peek(&mut self) -> Option<char> {
        self.chars.peek().copied()
    }
}

/// Splits one script line into unquoted token values. A blank or comment-only
/// line gives no tokens; `""` gives one empty token.
pub fn tokenize(line: &str) -> Result<Vec<String>, LexError> {
    let mut cursor = Cursor {
        chars: line.chars().peekable(),
        column: 0,
    };
    let mut tokens = Vec::new();
    while let Some(first) = cursor.next() {
        match first {
            c if c.is_whitespace() => {}
            '#' => break,
            '"' | '\'' => {
                tokens.push(quoted(&mut cursor, first)?);
                if cursor.peek().is_some_and(|c| !c.is_whitespace()) {
                    return Err(LexError::TextAfterQuote {
                        column: cursor.column + 1,
                    });
                }
            }
            _ => {
                let mut token = String::from(first);
                while let Some(c) = cursor.peek().filter(|c| !c.is_whitespace()) {
                    token.push(c);
                    cursor.next();
                }
                tokens.push(token);
            }
        }
    }
    Ok(tokens)
}

/// Reads the rest of a token whose opening `quote` was just taken.
fn quoted(cursor: &mut Cursor<'_>, quote: char) -> Result<String, LexError> {
    let column = cursor.column;
    let mut token = String::new();
    let mut backslashes = 0usize;
    while let Some(c) = cursor.next() {
        if quote == '"' && c == '\\' {
            backslashes += 1;
            continue;
        }
        let at_quote = quote == '"' && c == '"';
        let kept = if at_quote {
            backslashes / 2
        } else {
            backslashes
        };
        token.extend(std::iter::repeat_n('\\', kept));
        let escaped = at_quote && backslashes % 2 == 1;
        backslashes = 0;
        if c == quote && !escaped {
            return Ok(token);
        }
        token.push(c);
    }
    Err(LexError::UnterminatedQuote { quote, column })
}
