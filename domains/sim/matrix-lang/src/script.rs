//! Splitting cell scripts into statements for both notebook dialects.
use crate::eval::{EvalError, statements};

/// Which notebook language a script is written in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Dialect {
    /// `schema=matrix-notebook-v1`: `#` comments and the packed `fft`.
    #[default]
    V1,
    /// `schema=matrix-notebook-v2`: MATLAB-style comments, continuation,
    /// strings, ranges, complex `fft` and `plot(x, y)`.
    V2,
}

/// v2 statements that act on the notebook and do not produce a value.
const COMMANDS: [&str; 4] = ["rng", "plot", "xlabel", "ylabel"];

/// Whether a v2 statement is a command such as `plot(f, power)`.
#[must_use]
pub fn is_command(statement: &str) -> bool {
    COMMANDS.iter().any(|name| {
        statement
            .strip_prefix(name)
            .is_some_and(|rest| rest.trim_start().starts_with('('))
    })
}

/// The trimmed, non-empty statements of `script`. v1 is [`statements`]. v2 also
/// takes `%` comments and `...` continuation and leaves quoted text intact.
pub fn split_statements(dialect: Dialect, script: &str) -> Result<Vec<String>, EvalError> {
    if dialect == Dialect::V1 {
        return Ok(statements(script).map(String::from).collect());
    }
    fn finish(statement: &mut String, out: &mut Vec<String>) {
        let trimmed = statement.trim();
        if !trimmed.is_empty() {
            out.push(trimmed.to_owned());
        }
        statement.clear();
    }
    let mut out = Vec::new();
    let mut statement = String::new();
    let mut open = Vec::new();
    let mut continued = false;
    for line in script.lines() {
        let bytes = line.as_bytes();
        let (mut from, mut i) = (0, 0);
        continued = false;
        while i < bytes.len() {
            match bytes[i] {
                b'\'' => {
                    let previous = line[from..i]
                        .trim_end()
                        .bytes()
                        .last()
                        .or_else(|| statement.trim_end().bytes().last());
                    let spaced = i == 0 || bytes[i - 1].is_ascii_whitespace();
                    let ends_value = previous.is_some_and(|b| {
                        b.is_ascii_alphanumeric() || matches!(b, b'_' | b')' | b']' | b'\'' | b'.')
                    });
                    if !is_transpose(ends_value, spaced, open.last()) {
                        i = string_literal(line, i)?.1;
                        continue;
                    }
                }
                b'%' | b'#' => break,
                b'.' if bytes[i..].starts_with(b"...") => {
                    continued = true;
                    break;
                }
                b'[' | b'(' => open.push(bytes[i]),
                b']' | b')' => {
                    open.pop();
                }
                b';' if !open.contains(&b'[') => {
                    statement.push_str(&line[from..i]);
                    finish(&mut statement, &mut out);
                    open.clear();
                    from = i + 1;
                }
                _ => {}
            }
            i += 1;
        }
        statement.push_str(&line[from..i]);
        if continued {
            statement.push(' ');
        } else {
            finish(&mut statement, &mut out);
            open.clear();
        }
    }
    if continued {
        return Err(EvalError::Syntax(
            "'...' continues past the end of the cell".into(),
        ));
    }
    Ok(out)
}

/// MATLAB reads `'` after a value as transpose, except that inside `[...]` a
/// space before it starts a string.
pub(crate) fn is_transpose(ends_value: bool, spaced: bool, open: Option<&u8>) -> bool {
    ends_value && !(spaced && open == Some(&b'['))
}

/// The text of the string literal opening at byte `start` and the index after
/// its closing quote. `''` is one quote.
pub(crate) fn string_literal(line: &str, start: usize) -> Result<(String, usize), EvalError> {
    let mut text = String::new();
    let mut chars = line[start + 1..].char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        if c != '\'' {
            text.push(c);
        } else if chars.next_if(|&(_, next)| next == '\'').is_some() {
            text.push('\'');
        } else {
            return Ok((text, start + 1 + at + 1));
        }
    }
    Err(EvalError::Syntax("unterminated string".into()))
}
