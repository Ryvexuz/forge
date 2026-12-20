//! Tokenizer with 1-based line/column positions.

use super::ast::UnitSuffix;
use crate::error::{ErrorCode, ModelError, Pos};

#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    Ident(String),
    Num(f64, Option<UnitSuffix>),
    Str(String),
    LParen,
    RParen,
    LBracket,
    RBracket,
    Comma,
    Eq,
    Pipe,
    Plus,
    Minus,
    Star,
    Slash,
    Semi,
    Dot,
    Amp,
    Bang,
    Newline,
    Eof,
}

impl Tok {
    pub fn describe(&self) -> String {
        match self {
            Self::Ident(s) => format!("identifier `{s}`"),
            Self::Num(v, _) => format!("number `{v}`"),
            Self::Str(_) => "string".to_string(),
            Self::LParen => "`(`".to_string(),
            Self::RParen => "`)`".to_string(),
            Self::LBracket => "`[`".to_string(),
            Self::RBracket => "`]`".to_string(),
            Self::Comma => "`,`".to_string(),
            Self::Eq => "`=`".to_string(),
            Self::Pipe => "`|`".to_string(),
            Self::Plus => "`+`".to_string(),
            Self::Minus => "`-`".to_string(),
            Self::Star => "`*`".to_string(),
            Self::Slash => "`/`".to_string(),
            Self::Semi => "`;`".to_string(),
            Self::Dot => "`.`".to_string(),
            Self::Amp => "`&`".to_string(),
            Self::Bang => "`!`".to_string(),
            Self::Newline => "end of line".to_string(),
            Self::Eof => "end of input".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub tok: Tok,
    pub pos: Pos,
}

/// Maximum accepted source size (bytes).
pub const MAX_SOURCE_BYTES: usize = 256 * 1024;

fn err(pos: Pos, msg: impl Into<String>, hint: &str) -> ModelError {
    ModelError::new(ErrorCode::ParseError, msg)
        .at(pos)
        .with_hint(hint)
}

pub fn tokenize(src: &str) -> Result<Vec<Token>, ModelError> {
    if src.len() > MAX_SOURCE_BYTES {
        return Err(ModelError::new(
            ErrorCode::ParseError,
            format!("source is {} bytes; limit is {MAX_SOURCE_BYTES}", src.len()),
        )
        .with_hint("split the model into several eval calls"));
    }
    let chars: Vec<char> = src.chars().collect();
    let mut out = Vec::new();
    let (mut i, mut line, mut col) = (0usize, 1usize, 1usize);
    // Newlines inside () or [] are insignificant.
    let mut depth = 0usize;
    while i < chars.len() {
        let c = chars[i];
        let pos = Pos { line, col };
        match c {
            '\n' => {
                if depth == 0 {
                    out.push(Token {
                        tok: Tok::Newline,
                        pos,
                    });
                }
                i += 1;
                line += 1;
                col = 1;
                continue;
            }
            ' ' | '\t' | '\r' => {}
            '#' => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                    col += 1;
                }
                continue;
            }
            '(' | '[' => {
                depth += 1;
                out.push(Token {
                    tok: if c == '(' { Tok::LParen } else { Tok::LBracket },
                    pos,
                });
            }
            ')' | ']' => {
                depth = depth.saturating_sub(1);
                out.push(Token {
                    tok: if c == ')' { Tok::RParen } else { Tok::RBracket },
                    pos,
                });
            }
            ',' => out.push(Token {
                tok: Tok::Comma,
                pos,
            }),
            '=' => out.push(Token { tok: Tok::Eq, pos }),
            '|' => out.push(Token {
                tok: Tok::Pipe,
                pos,
            }),
            '+' => out.push(Token {
                tok: Tok::Plus,
                pos,
            }),
            '-' => out.push(Token {
                tok: Tok::Minus,
                pos,
            }),
            '*' => out.push(Token {
                tok: Tok::Star,
                pos,
            }),
            '/' => out.push(Token {
                tok: Tok::Slash,
                pos,
            }),
            ';' => out.push(Token {
                tok: Tok::Semi,
                pos,
            }),
            '&' => out.push(Token { tok: Tok::Amp, pos }),
            '!' => out.push(Token {
                tok: Tok::Bang,
                pos,
            }),
            '"' => {
                let mut s = String::new();
                let mut j = i + 1;
                loop {
                    match chars.get(j) {
                        None | Some('\n') => {
                            return Err(err(
                                pos,
                                "unterminated string",
                                "close the string with `\"`",
                            ));
                        }
                        Some('"') => break,
                        Some('\\') => {
                            let esc = chars.get(j + 1).copied();
                            match esc {
                                Some('"') => s.push('"'),
                                Some('\\') => s.push('\\'),
                                Some('n') => s.push('\n'),
                                _ => {
                                    return Err(err(
                                        Pos {
                                            line,
                                            col: col + (j - i),
                                        },
                                        "unknown string escape",
                                        "use \\\" \\\\ or \\n",
                                    ));
                                }
                            }
                            j += 2;
                        }
                        Some(&ch) => {
                            s.push(ch);
                            j += 1;
                        }
                    }
                }
                out.push(Token {
                    tok: Tok::Str(s),
                    pos,
                });
                col += j + 1 - i;
                i = j + 1;
                continue;
            }
            c if c.is_ascii_digit()
                || (c == '.' && chars.get(i + 1).is_some_and(char::is_ascii_digit)) =>
            {
                let start = i;
                while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '.') {
                    i += 1;
                }
                if i < chars.len() && (chars[i] == 'e' || chars[i] == 'E') {
                    let mut j = i + 1;
                    if j < chars.len() && (chars[j] == '+' || chars[j] == '-') {
                        j += 1;
                    }
                    if j < chars.len() && chars[j].is_ascii_digit() {
                        i = j;
                        while i < chars.len() && chars[i].is_ascii_digit() {
                            i += 1;
                        }
                    }
                }
                let text: String = chars[start..i].iter().collect();
                let value: f64 = text.parse().map_err(|_| {
                    err(
                        pos,
                        format!("invalid number `{text}`"),
                        "write numbers like 12, 0.5 or 1e3",
                    )
                })?;
                if !value.is_finite() {
                    return Err(err(
                        pos,
                        format!("number `{text}` is not finite"),
                        "use a finite value",
                    ));
                }
                let mut unit = None;
                if i < chars.len() && chars[i].is_ascii_alphabetic() {
                    let us = i;
                    while i < chars.len() && chars[i].is_ascii_alphanumeric() {
                        i += 1;
                    }
                    let suffix: String = chars[us..i].iter().collect();
                    unit = Some(UnitSuffix::parse(&suffix).ok_or_else(|| {
                        err(
                            Pos {
                                line,
                                col: col + (us - start),
                            },
                            format!("unknown unit suffix `{suffix}`"),
                            "use mm, cm, m, in, deg or rad",
                        )
                    })?);
                }
                out.push(Token {
                    tok: Tok::Num(value, unit),
                    pos,
                });
                col += i - start;
                continue;
            }
            '.' => out.push(Token { tok: Tok::Dot, pos }),
            c if c.is_ascii_alphabetic() || c == '_' => {
                let start = i;
                while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                    i += 1;
                }
                let text: String = chars[start..i].iter().collect();
                if text.chars().any(|ch| ch.is_ascii_uppercase()) {
                    return Err(err(
                        pos,
                        format!("identifier `{text}` has uppercase letters"),
                        "identifiers are lowercase: [a-z_][a-z0-9_]*",
                    ));
                }
                out.push(Token {
                    tok: Tok::Ident(text),
                    pos,
                });
                col += i - start;
                continue;
            }
            other => {
                return Err(err(
                    pos,
                    format!("unexpected character `{other}`"),
                    "see inspect topic \"dsl\" for the syntax",
                ));
            }
        }
        i += 1;
        col += 1;
    }
    out.push(Token {
        tok: Tok::Eof,
        pos: Pos { line, col },
    });
    Ok(out)
}
