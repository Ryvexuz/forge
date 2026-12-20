//! RFC 3986 percent-encoding and percent-decoding (`core/agent-api`).
//!
//! Provides deterministic, allocation-predictable, pure-`std` percent-encoding
//! across three RFC 3986 character sets ([`EncodeSet::Component`],
//! [`EncodeSet::Path`], and [`EncodeSet::Query`]) together with fail-closed
//! strict decoding ([`decode`], [`decode_bytes`]) and HTML form decoding
//! ([`decode_form`]).
//!
//! No function in this module panics on arbitrary UTF-8 input.

use std::fmt;

const HEX_UPPER: &[u8; 16] = b"0123456789ABCDEF";

/// Character set determining which ASCII bytes remain unencoded during
/// [`encode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EncodeSet {
    /// Leaves only RFC 3986 unreserved characters (`ALPHA / DIGIT / "-" / "." / "_" / "~"`)
    /// unencoded. Suitable for individual URI components.
    Component,
    /// Leaves RFC 3986 unreserved characters, `sub-delims`, `':'`, `'@'`, and `'/'`
    /// unencoded. Suitable for URI path values.
    Path,
    /// Leaves the same characters unencoded as [`EncodeSet::Path`] plus `'?'`,
    /// except `'&'`, `'='`, `'+'`, and `'#'` are always percent-encoded.
    /// Suitable for URI query values.
    Query,
}

/// Errors produced by [`decode`], [`decode_bytes`], and [`decode_form`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeError {
    /// A `'%'` appeared with fewer than two following characters.
    /// `offset` is the byte offset of `'%'` in the input string.
    TruncatedEscape { offset: usize },
    /// A `'%'` was followed by two characters, at least one of which is not an
    /// ASCII hexadecimal digit (`0-9`, `A-F`, `a-f`).
    /// `offset` is the byte offset of `'%'` in the input string.
    InvalidHex { offset: usize },
    /// The percent-decoded byte sequence is not valid UTF-8.
    /// `offset` is the byte offset of the first invalid byte in the decoded output.
    InvalidUtf8 { offset: usize },
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TruncatedEscape { offset } => {
                write!(f, "truncated percent-escape at byte offset {offset}")
            }
            Self::InvalidHex { offset } => {
                write!(
                    f,
                    "invalid hexadecimal digits in percent-escape at byte offset {offset}"
                )
            }
            Self::InvalidUtf8 { offset } => {
                write!(
                    f,
                    "decoded bytes are not valid UTF-8 at byte offset {offset}"
                )
            }
        }
    }
}

impl std::error::Error for DecodeError {}

/// Returns `true` if `b` is an RFC 3986 unreserved character:
/// `ALPHA / DIGIT / "-" / "." / "_" / "~"`.
#[must_use]
pub const fn is_unreserved(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~')
}

/// Returns `true` if `b` is an RFC 3986 `sub-delim`:
/// `"!" / "$" / "&" / "'" / "(" / ")" / "*" / "+" / "," / ";" / "="`.
const fn is_sub_delim(b: u8) -> bool {
    matches!(
        b,
        b'!' | b'$' | b'&' | b'\'' | b'(' | b')' | b'*' | b'+' | b',' | b';' | b'='
    )
}

/// Returns `true` if byte `b` should remain unencoded under `set`.
const fn is_kept(b: u8, set: EncodeSet) -> bool {
    match set {
        EncodeSet::Component => is_unreserved(b),
        EncodeSet::Path => is_unreserved(b) || is_sub_delim(b) || matches!(b, b':' | b'@' | b'/'),
        EncodeSet::Query => {
            (is_unreserved(b) || is_sub_delim(b) || matches!(b, b':' | b'@' | b'/' | b'?'))
                && !matches!(b, b'&' | b'=' | b'+' | b'#')
        }
    }
}

/// Converts a single hexadecimal `char` into its 4-bit value, or `None` if it is
/// not an ASCII hex digit.
const fn hex_value(c: char) -> Option<u8> {
    match c {
        '0'..='9' => Some((c as u32 - '0' as u32) as u8),
        'A'..='F' => Some((c as u32 - 'A' as u32) as u8 + 10),
        'a'..='f' => Some((c as u32 - 'a' as u32) as u8 + 10),
        _ => None,
    }
}

/// Percent-encodes the UTF-8 bytes of `input` according to `set`.
///
/// Encoded bytes are emitted as uppercase `%XX` triplets. The returned string
/// always contains ASCII characters only.
#[must_use]
pub fn encode(input: &str, set: EncodeSet) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if is_kept(byte, set) {
            // Every byte accepted by `is_kept` is ASCII (<= 0x7F).
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(HEX_UPPER[(byte >> 4) as usize] as char);
            out.push(HEX_UPPER[(byte & 0x0F) as usize] as char);
        }
    }
    out
}

/// Strictly percent-decodes `input` into raw bytes.
///
/// `'+'` is treated as a literal `'+'` byte (`0x2B`), not a space. Both
/// uppercase and lowercase hexadecimal digits are accepted. Fails closed on
/// truncated escapes or non-hexadecimal digits without ever panicking.
pub fn decode_bytes(input: &str) -> Result<Vec<u8>, DecodeError> {
    decode_bytes_with_mode(input, false)
}

/// Strictly percent-decodes `input` into a UTF-8 [`String`].
///
/// `'+'` is treated as a literal `'+'`, not a space. Returns
/// [`DecodeError::InvalidUtf8`] with the byte offset of the first invalid byte
/// in the decoded output if the decoded bytes are not valid UTF-8.
pub fn decode(input: &str) -> Result<String, DecodeError> {
    let bytes = decode_bytes_with_mode(input, false)?;
    bytes_to_utf8(bytes)
}

/// Percent-decodes `input` using form rules (`application/x-www-form-urlencoded`),
/// where literal `'+'` characters become ASCII spaces (`' '`) while `%2B`/`%2b`
/// decodes to a literal `'+'`.
pub fn decode_form(input: &str) -> Result<String, DecodeError> {
    let bytes = decode_bytes_with_mode(input, true)?;
    bytes_to_utf8(bytes)
}

fn decode_bytes_with_mode(input: &str, plus_as_space: bool) -> Result<Vec<u8>, DecodeError> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;

    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                // `b'%'` is 1-byte ASCII, so `i + 1` is always a valid UTF-8 char boundary.
                let mut rest = input[i + 1..].chars();
                let (Some(hi), Some(lo)) = (rest.next(), rest.next()) else {
                    return Err(DecodeError::TruncatedEscape { offset: i });
                };
                let (Some(hi_val), Some(lo_val)) = (hex_value(hi), hex_value(lo)) else {
                    return Err(DecodeError::InvalidHex { offset: i });
                };
                out.push((hi_val << 4) | lo_val);
                // Both `hi` and `lo` are ASCII hex digits (1 byte each).
                i += 3;
            }
            b'+' if plus_as_space => {
                out.push(b' ');
                i += 1;
            }
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }

    Ok(out)
}

fn bytes_to_utf8(bytes: Vec<u8>) -> Result<String, DecodeError> {
    String::from_utf8(bytes).map_err(|err| DecodeError::InvalidUtf8 {
        offset: err.utf8_error().valid_up_to(),
    })
}
