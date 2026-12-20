//! RFC 6901 JSON Pointer parsing, escaping and formatting.
//!
//! A [`JsonPointer`] holds the *decoded* reference tokens of a pointer. The
//! empty string is the root (zero tokens), `"/"` is a single empty token, and
//! `~0` / `~1` decode to `~` / `/`. Decoding is single-pass, so `~01` decodes
//! to the literal `~1` and never to `/`.
//!
//! Parsing is fail-closed: inputs longer than [`MAX_POINTER_BYTES`] or deeper
//! than [`MAX_POINTER_DEPTH`] tokens are rejected, as is any malformed escape.
//! No function in this module panics on arbitrary UTF-8 input.

use std::fmt;
use std::str::FromStr;

/// Maximum accepted length, in bytes, of a pointer string given to [`JsonPointer::parse`].
pub const MAX_POINTER_BYTES: usize = 4096;

/// Maximum accepted number of reference tokens in a parsed pointer.
pub const MAX_POINTER_DEPTH: usize = 256;

/// Errors produced while parsing pointers, tokens and array indices.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PointerError {
    /// A non-empty pointer did not begin with `/`.
    MissingLeadingSlash,
    /// A `~` was not followed by `0` or `1`. `offset` is the byte offset of
    /// the `~` within the input (the whole pointer for [`JsonPointer::parse`],
    /// the token for [`unescape_token`]).
    BadEscape { offset: usize },
    /// A token is not a valid RFC 6901 array index.
    BadIndex(String),
    /// A syntactically valid index is not below the array length.
    IndexOutOfRange { index: usize, len: usize },
    /// The pointer exceeds a cap: [`MAX_POINTER_BYTES`] bytes or
    /// [`MAX_POINTER_DEPTH`] tokens. `max` is the cap that was exceeded.
    TooLong { max: usize },
}

impl fmt::Display for PointerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingLeadingSlash => {
                f.write_str("JSON pointer must be empty or start with '/'")
            }
            Self::BadEscape { offset } => {
                write!(
                    f,
                    "invalid '~' escape at byte offset {offset} (expected ~0 or ~1)"
                )
            }
            Self::BadIndex(token) => write!(f, "invalid array index token {token:?}"),
            Self::IndexOutOfRange { index, len } => {
                write!(f, "array index {index} out of range for length {len}")
            }
            Self::TooLong { max } => write!(f, "JSON pointer exceeds limit of {max}"),
        }
    }
}

impl std::error::Error for PointerError {}

/// A resolved array position from a reference token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ArrayIndex {
    /// An existing element index (strictly below the array length).
    At(usize),
    /// The `-` token: the position one past the last element.
    End,
}

/// An RFC 6901 JSON Pointer as a sequence of decoded reference tokens.
///
/// Ordering is lexicographic over the decoded token sequence.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct JsonPointer {
    tokens: Vec<String>,
}

impl JsonPointer {
    /// Parses an RFC 6901 pointer string (JSON string form, not URI fragment form).
    pub fn parse(s: &str) -> Result<Self, PointerError> {
        if s.len() > MAX_POINTER_BYTES {
            return Err(PointerError::TooLong {
                max: MAX_POINTER_BYTES,
            });
        }
        if s.is_empty() {
            return Ok(Self::root());
        }
        let Some(body) = s.strip_prefix('/') else {
            return Err(PointerError::MissingLeadingSlash);
        };
        let mut tokens = Vec::new();
        // Byte offset of the current raw token within `s`.
        let mut start = 1;
        for raw in body.split('/') {
            if tokens.len() == MAX_POINTER_DEPTH {
                return Err(PointerError::TooLong {
                    max: MAX_POINTER_DEPTH,
                });
            }
            let token = unescape_token(raw).map_err(|err| match err {
                PointerError::BadEscape { offset } => PointerError::BadEscape {
                    offset: start + offset,
                },
                other => other,
            })?;
            tokens.push(token);
            start += raw.len() + 1;
        }
        Ok(Self { tokens })
    }

    /// The root pointer (`""`), which has no tokens.
    pub fn root() -> Self {
        Self { tokens: Vec::new() }
    }

    /// The decoded reference tokens, outermost first.
    pub fn tokens(&self) -> &[String] {
        &self.tokens
    }

    /// Appends a decoded (unescaped) token.
    ///
    /// This does not enforce [`MAX_POINTER_DEPTH`] or [`MAX_POINTER_BYTES`];
    /// those caps apply to untrusted input handled by [`JsonPointer::parse`].
    pub fn push(&mut self, token: &str) {
        self.tokens.push(token.to_owned());
    }

    /// The pointer with its last token removed, or `None` for the root.
    pub fn parent(&self) -> Option<JsonPointer> {
        let (_, init) = self.tokens.split_last()?;
        Some(Self {
            tokens: init.to_vec(),
        })
    }

    /// Whether `self`'s tokens are a (non-strict) prefix of `other`'s.
    ///
    /// The root is a prefix of every pointer, and every pointer is a prefix
    /// of itself. Comparison is token-wise, so `/a` is not a prefix of `/ab`.
    pub fn is_prefix_of(&self, other: &JsonPointer) -> bool {
        other.tokens.starts_with(&self.tokens)
    }
}

impl fmt::Display for JsonPointer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for token in &self.tokens {
            f.write_str("/")?;
            f.write_str(&escape_token(token))?;
        }
        Ok(())
    }
}

impl FromStr for JsonPointer {
    type Err = PointerError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

/// Escapes a decoded token: `~` becomes `~0` first, then `/` becomes `~1`.
pub fn escape_token(t: &str) -> String {
    t.replace('~', "~0").replace('/', "~1")
}

/// Decodes `~0` to `~` and `~1` to `/` in a single left-to-right pass.
///
/// Any other `~` sequence, including a trailing `~`, is [`PointerError::BadEscape`]
/// with the byte offset of the offending `~` within `t`.
pub fn unescape_token(t: &str) -> Result<String, PointerError> {
    let mut out = String::with_capacity(t.len());
    let mut chars = t.char_indices();
    while let Some((offset, c)) = chars.next() {
        if c != '~' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some((_, '0')) => out.push('~'),
            Some((_, '1')) => out.push('/'),
            _ => return Err(PointerError::BadEscape { offset }),
        }
    }
    Ok(out)
}

/// Interprets a decoded token as an index into an array of length `len`.
///
/// `-` yields [`ArrayIndex::End`]. Otherwise the token must be `0` or a
/// non-empty run of ASCII digits without a leading zero that fits in `usize`
/// ([`PointerError::BadIndex`] if not) and is below `len`
/// ([`PointerError::IndexOutOfRange`] if not).
pub fn array_index(token: &str, len: usize) -> Result<ArrayIndex, PointerError> {
    if token == "-" {
        return Ok(ArrayIndex::End);
    }
    let bytes = token.as_bytes();
    let well_formed = !bytes.is_empty()
        && bytes.iter().all(u8::is_ascii_digit)
        && (bytes.len() == 1 || bytes[0] != b'0');
    if !well_formed {
        return Err(PointerError::BadIndex(token.to_owned()));
    }
    let index: usize = token
        .parse()
        .map_err(|_| PointerError::BadIndex(token.to_owned()))?;
    if index >= len {
        return Err(PointerError::IndexOutOfRange { index, len });
    }
    Ok(ArrayIndex::At(index))
}
