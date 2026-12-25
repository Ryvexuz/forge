//! Strict RFC 4648 Base64 and Base64url codec.
//!
//! Pure standard-library, platform-independent implementation with no `unsafe` code.
//! Decoding is strict: no whitespace is skipped, alphabet mixing is rejected, padding
//! placement is validated according to [`Padding`], and non-zero trailing bits are
//! rejected per RFC 4648 §3.5 canonical encoding.

use std::fmt;

/// Sentinel value in the 256-entry decode lookup tables for non-alphabet bytes.
const INVALID: u8 = 0xFF;

/// Standard RFC 4648 §4 Base64 alphabet (`+`, `/`).
const STANDARD_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// URL- and filename-safe RFC 4648 §5 Base64url alphabet (`-`, `_`).
const URL_SAFE_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Builds a 256-entry inverse decode lookup table for the given 64-byte alphabet.
const fn build_decode_table(alphabet: &[u8; 64]) -> [u8; 256] {
    let mut table = [INVALID; 256];
    let mut i = 0usize;
    while i < 64 {
        table[alphabet[i] as usize] = i as u8;
        i += 1;
    }
    table
}

/// Precomputed inverse lookup table for [`Alphabet::Standard`].
const STANDARD_DECODE_TABLE: [u8; 256] = build_decode_table(STANDARD_ALPHABET);

/// Precomputed inverse lookup table for [`Alphabet::UrlSafe`].
const URL_SAFE_DECODE_TABLE: [u8; 256] = build_decode_table(URL_SAFE_ALPHABET);

/// Base64 alphabet variant defined by RFC 4648.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Alphabet {
    /// Standard alphabet (RFC 4648 §4) using `+` and `/`.
    Standard,
    /// URL- and filename-safe alphabet (RFC 4648 §5) using `-` and `_`.
    UrlSafe,
}

/// Padding policy used when decoding Base64 input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Padding {
    /// Input length must be a multiple of 4, with canonical `=` padding as needed.
    Required,
    /// No `=` padding characters are permitted anywhere in the input.
    Omit,
    /// Decode-only policy: padding is accepted if present and must be well-formed.
    Optional,
}

/// Error returned when strict Base64 decoding fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Base64Error {
    /// Encountered a byte outside the selected alphabet (including whitespace and non-ASCII).
    InvalidByte {
        /// Zero-based byte index in the input string.
        index: usize,
        /// The offending byte value.
        byte: u8,
    },
    /// Input length is invalid (always when `len % 4 == 1`, or `len % 4 != 0` under [`Padding::Required`]).
    InvalidLength {
        /// Byte length of the input string.
        len: usize,
    },
    /// Encountered a misplaced or disallowed `=` padding character.
    InvalidPadding {
        /// Zero-based byte index of the offending `=` character.
        index: usize,
    },
    /// Discarded trailing bits in the final quantum are non-zero (RFC 4648 §3.5).
    NonCanonicalTrailingBits {
        /// Zero-based byte index of the character containing non-zero trailing bits.
        index: usize,
    },
}

impl fmt::Display for Base64Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::InvalidByte { index, byte } => {
                write!(f, "invalid base64 byte 0x{byte:02x} at index {index}")
            }
            Self::InvalidLength { len } => {
                write!(f, "invalid base64 length {len}")
            }
            Self::InvalidPadding { index } => {
                write!(f, "invalid base64 padding at index {index}")
            }
            Self::NonCanonicalTrailingBits { index } => {
                write!(f, "non-canonical trailing base64 bits at index {index}")
            }
        }
    }
}

impl std::error::Error for Base64Error {}

/// Returns the 64-byte encoding alphabet for `alphabet`.
#[inline]
const fn encode_table(alphabet: Alphabet) -> &'static [u8; 64] {
    match alphabet {
        Alphabet::Standard => STANDARD_ALPHABET,
        Alphabet::UrlSafe => URL_SAFE_ALPHABET,
    }
}

/// Returns the 256-entry decode lookup table for `alphabet`.
#[inline]
const fn decode_table(alphabet: Alphabet) -> &'static [u8; 256] {
    match alphabet {
        Alphabet::Standard => &STANDARD_DECODE_TABLE,
        Alphabet::UrlSafe => &URL_SAFE_DECODE_TABLE,
    }
}

/// Decodes a single non-padding data byte using `table`.
#[inline]
fn decode_data_byte(table: &[u8; 256], byte: u8, index: usize) -> Result<u8, Base64Error> {
    if byte == b'=' {
        return Err(Base64Error::InvalidPadding { index });
    }
    let val = table[usize::from(byte)];
    if val == INVALID {
        return Err(Base64Error::InvalidByte { index, byte });
    }
    Ok(val)
}

/// Computes the exact encoded Base64 length in bytes for `input_len` input bytes,
/// returning `None` if the result overflows `usize`.
#[must_use]
pub const fn encoded_len(input_len: usize, pad: bool) -> Option<usize> {
    let full_groups = input_len / 3;
    let rem = input_len % 3;
    if pad {
        let total_groups = if rem == 0 {
            full_groups
        } else {
            match full_groups.checked_add(1) {
                Some(n) => n,
                None => return None,
            }
        };
        total_groups.checked_mul(4)
    } else {
        let base = match full_groups.checked_mul(4) {
            Some(n) => n,
            None => return None,
        };
        let tail = match rem {
            0 => 0,
            1 => 2,
            _ => 3,
        };
        base.checked_add(tail)
    }
}

/// Returns an upper-bound estimate of the decoded byte length for an encoded input of `len` bytes.
///
/// The calculation never overflows `usize`.
#[must_use]
pub const fn decoded_len_estimate(len: usize) -> usize {
    let tail = match len % 4 {
        2 => 1,
        3 => 2,
        _ => 0,
    };
    (len / 4) * 3 + tail
}

/// Encodes `input` as Base64 using `alphabet`, optionally emitting `=` padding.
#[must_use]
pub fn encode(input: &[u8], alphabet: Alphabet, pad: bool) -> String {
    if input.is_empty() {
        return String::new();
    }
    let table = encode_table(alphabet);
    let cap = encoded_len(input.len(), pad).expect("encoded base64 length exceeds usize::MAX");
    let mut out = Vec::with_capacity(cap);
    let (chunks, remainder) = input.as_chunks::<3>();
    for &[b0, b1, b2] in chunks {
        out.push(table[usize::from(b0 >> 2)]);
        out.push(table[usize::from(((b0 & 0x03) << 4) | (b1 >> 4))]);
        out.push(table[usize::from(((b1 & 0x0F) << 2) | (b2 >> 6))]);
        out.push(table[usize::from(b2 & 0x3F)]);
    }
    match remainder {
        [] => {}
        [b0] => {
            out.push(table[usize::from(b0 >> 2)]);
            out.push(table[usize::from((b0 & 0x03) << 4)]);
            if pad {
                out.push(b'=');
                out.push(b'=');
            }
        }
        [b0, b1] => {
            out.push(table[usize::from(b0 >> 2)]);
            out.push(table[usize::from(((b0 & 0x03) << 4) | (b1 >> 4))]);
            out.push(table[usize::from((b1 & 0x0F) << 2)]);
            if pad {
                out.push(b'=');
            }
        }
        _ => unreachable!("as_chunks::<3> remainder length is always 0, 1, or 2"),
    }
    debug_assert_eq!(out.len(), cap);
    String::from_utf8(out).expect("base64 output is always valid ASCII UTF-8")
}

/// Strictly decodes a Base64 string using `alphabet` and `padding`.
///
/// No whitespace is skipped, mixing alphabets yields [`Base64Error::InvalidByte`],
/// `=` is permitted only in the final 1–2 positions of the final 4-character quantum,
/// lengths congruent to 1 mod 4 always yield [`Base64Error::InvalidLength`], and
/// non-zero discarded trailing bits yield [`Base64Error::NonCanonicalTrailingBits`].
pub fn decode(input: &str, alphabet: Alphabet, padding: Padding) -> Result<Vec<u8>, Base64Error> {
    let bytes = input.as_bytes();
    let len = bytes.len();
    if len == 0 {
        return Ok(Vec::new());
    }
    let rem = len % 4;
    if rem == 1 {
        return Err(Base64Error::InvalidLength { len });
    }
    if padding == Padding::Required && rem != 0 {
        return Err(Base64Error::InvalidLength { len });
    }

    let table = decode_table(alphabet);
    let mut out = Vec::with_capacity(decoded_len_estimate(len));

    let full_end = if rem == 0 { len - 4 } else { len - rem };
    let mut idx = 0usize;
    while idx < full_end {
        let d0 = decode_data_byte(table, bytes[idx], idx)?;
        let d1 = decode_data_byte(table, bytes[idx + 1], idx + 1)?;
        let d2 = decode_data_byte(table, bytes[idx + 2], idx + 2)?;
        let d3 = decode_data_byte(table, bytes[idx + 3], idx + 3)?;
        out.push((d0 << 2) | (d1 >> 4));
        out.push((d1 << 4) | (d2 >> 2));
        out.push((d2 << 6) | d3);
        idx += 4;
    }

    match rem {
        0 => {
            let d0 = decode_data_byte(table, bytes[idx], idx)?;
            let d1 = decode_data_byte(table, bytes[idx + 1], idx + 1)?;
            let b2 = bytes[idx + 2];
            let b3 = bytes[idx + 3];
            match (b2, b3) {
                (b'=', b'=') => {
                    if padding == Padding::Omit {
                        return Err(Base64Error::InvalidPadding { index: idx + 2 });
                    }
                    if (d1 & 0x0F) != 0 {
                        return Err(Base64Error::NonCanonicalTrailingBits { index: idx + 1 });
                    }
                    out.push((d0 << 2) | (d1 >> 4));
                }
                (b'=', _) => {
                    return Err(Base64Error::InvalidPadding { index: idx + 2 });
                }
                (_, b'=') => {
                    let d2 = decode_data_byte(table, b2, idx + 2)?;
                    if padding == Padding::Omit {
                        return Err(Base64Error::InvalidPadding { index: idx + 3 });
                    }
                    if (d2 & 0x03) != 0 {
                        return Err(Base64Error::NonCanonicalTrailingBits { index: idx + 2 });
                    }
                    out.push((d0 << 2) | (d1 >> 4));
                    out.push((d1 << 4) | (d2 >> 2));
                }
                _ => {
                    let d2 = decode_data_byte(table, b2, idx + 2)?;
                    let d3 = decode_data_byte(table, b3, idx + 3)?;
                    out.push((d0 << 2) | (d1 >> 4));
                    out.push((d1 << 4) | (d2 >> 2));
                    out.push((d2 << 6) | d3);
                }
            }
        }
        2 => {
            let d0 = decode_data_byte(table, bytes[idx], idx)?;
            let d1 = decode_data_byte(table, bytes[idx + 1], idx + 1)?;
            if (d1 & 0x0F) != 0 {
                return Err(Base64Error::NonCanonicalTrailingBits { index: idx + 1 });
            }
            out.push((d0 << 2) | (d1 >> 4));
        }
        3 => {
            let d0 = decode_data_byte(table, bytes[idx], idx)?;
            let d1 = decode_data_byte(table, bytes[idx + 1], idx + 1)?;
            let d2 = decode_data_byte(table, bytes[idx + 2], idx + 2)?;
            if (d2 & 0x03) != 0 {
                return Err(Base64Error::NonCanonicalTrailingBits { index: idx + 2 });
            }
            out.push((d0 << 2) | (d1 >> 4));
            out.push((d1 << 4) | (d2 >> 2));
        }
        _ => unreachable!("rem is 0, 2, or 3 after rem == 1 check"),
    }

    Ok(out)
}
