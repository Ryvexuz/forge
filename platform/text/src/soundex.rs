//! American Soundex and Refined Soundex phonetic encoding.
//!
//! All functions operate deterministically on ASCII letters (`A`–`Z`,
//! case-insensitive) and ignore all other characters.

use std::fmt;

/// Errors returned when computing a Soundex or Refined Soundex code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SoundexError {
    /// Input was empty or contained only whitespace.
    Empty,
    /// Input was non-empty after trimming whitespace, but contained no ASCII letters.
    NoLetters,
}

impl fmt::Display for SoundexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SoundexError::Empty => f.write_str("input string is empty or whitespace-only"),
            SoundexError::NoLetters => f.write_str("input string contains no ASCII letters"),
        }
    }
}

impl std::error::Error for SoundexError {}

/// A validated 4-byte American Soundex code matching `[A-Z][0-6]{3}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SoundexCode([u8; 4]);

impl SoundexCode {
    /// Returns the Soundex code as a 4-character ASCII string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        // SoundexCode is only constructed with ASCII bytes [A-Z][0-6]{3}.
        std::str::from_utf8(&self.0).unwrap_or("")
    }
}

impl fmt::Display for SoundexCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Apache Commons Codec US English Refined Soundex mapping for `A`..=`Z`.
///
/// Corresponds to `"01360240043788015936020505"`.
const REFINED_SOUNDEX_TABLE: [u8; 26] = [
    b'0', // A
    b'1', // B
    b'3', // C
    b'6', // D
    b'0', // E
    b'2', // F
    b'4', // G
    b'0', // H
    b'0', // I
    b'4', // J
    b'3', // K
    b'7', // L
    b'8', // M
    b'8', // N
    b'0', // O
    b'1', // P
    b'5', // Q
    b'9', // R
    b'3', // S
    b'6', // T
    b'0', // U
    b'2', // V
    b'0', // W
    b'5', // X
    b'0', // Y
    b'5', // Z
];

/// American Soundex classification for an uppercase ASCII letter.
enum AmericanClass {
    /// Consonant mapped to an ASCII digit `'1'`..=`'6'`.
    Digit(u8),
    /// Vowel separator (`A`, `E`, `I`, `O`, `U`, `Y`): emits nothing and breaks runs.
    VowelSeparator,
    /// Non-separator (`H`, `W`): emits nothing and preserves the previous digit code.
    NonSeparator,
}

fn american_class(upper: u8) -> AmericanClass {
    match upper {
        b'B' | b'F' | b'P' | b'V' => AmericanClass::Digit(b'1'),
        b'C' | b'G' | b'J' | b'K' | b'Q' | b'S' | b'X' | b'Z' => AmericanClass::Digit(b'2'),
        b'D' | b'T' => AmericanClass::Digit(b'3'),
        b'L' => AmericanClass::Digit(b'4'),
        b'M' | b'N' => AmericanClass::Digit(b'5'),
        b'R' => AmericanClass::Digit(b'6'),
        b'H' | b'W' => AmericanClass::NonSeparator,
        _ => AmericanClass::VowelSeparator,
    }
}

fn refined_digit(upper: u8) -> Option<u8> {
    if upper.is_ascii_uppercase() {
        Some(REFINED_SOUNDEX_TABLE[usize::from(upper - b'A')])
    } else {
        None
    }
}

/// Computes the American Soundex code (US National Archives rules) for `name`.
///
/// Only ASCII letters (`A`–`Z`, case-insensitive) are considered; digits,
/// spaces, punctuation, and non-ASCII characters are ignored. The returned
/// [`SoundexCode`] is always 4 ASCII bytes matching `[A-Z][0-6]{3}`.
///
/// # Errors
///
/// Returns [`SoundexError::Empty`] if `name` is empty or whitespace-only, or
/// [`SoundexError::NoLetters`] if `name` contains no ASCII letters.
pub fn soundex(name: &str) -> Result<SoundexCode, SoundexError> {
    if name.trim().is_empty() {
        return Err(SoundexError::Empty);
    }

    let mut letters = name
        .bytes()
        .filter(u8::is_ascii_alphabetic)
        .map(|b| b.to_ascii_uppercase());

    let first = letters.next().ok_or(SoundexError::NoLetters)?;

    let mut out = [b'0'; 4];
    out[0] = first;
    let mut len = 1usize;

    let mut prev_code = match american_class(first) {
        AmericanClass::Digit(d) => Some(d),
        AmericanClass::VowelSeparator | AmericanClass::NonSeparator => None,
    };

    for upper in letters {
        if len == 4 {
            break;
        }
        match american_class(upper) {
            AmericanClass::Digit(d) => {
                if prev_code != Some(d) {
                    out[len] = d;
                    len += 1;
                    prev_code = Some(d);
                }
            }
            AmericanClass::VowelSeparator => {
                prev_code = None;
            }
            AmericanClass::NonSeparator => {}
        }
    }

    Ok(SoundexCode(out))
}

/// Computes the Apache Commons Refined Soundex code (US English mapping) for `name`.
///
/// Only ASCII letters (`A`–`Z`, case-insensitive) are considered; all other
/// characters are ignored. The output starts with the first ASCII letter
/// uppercased, followed by one digit per letter with adjacent duplicate digits
/// collapsed and no length limit.
///
/// # Errors
///
/// Returns [`SoundexError::Empty`] if `name` is empty or whitespace-only, or
/// [`SoundexError::NoLetters`] if `name` contains no ASCII letters.
pub fn refined_soundex(name: &str) -> Result<String, SoundexError> {
    if name.trim().is_empty() {
        return Err(SoundexError::Empty);
    }

    let mut letters = name
        .bytes()
        .filter(u8::is_ascii_alphabetic)
        .map(|b| b.to_ascii_uppercase());

    let first = letters.next().ok_or(SoundexError::NoLetters)?;

    let mut out = String::with_capacity(1 + name.len());
    out.push(char::from(first));

    let mut last: Option<u8> = None;

    for upper in std::iter::once(first).chain(letters) {
        if let Some(digit) = refined_digit(upper)
            && last != Some(digit)
        {
            out.push(char::from(digit));
            last = Some(digit);
        }
    }

    Ok(out)
}

/// Returns `true` if `a` and `b` produce the same American Soundex code.
///
/// # Errors
///
/// Propagates [`SoundexError`] if either `a` or `b` fails validation in [`soundex`].
pub fn sounds_alike(a: &str, b: &str) -> Result<bool, SoundexError> {
    Ok(soundex(a)? == soundex(b)?)
}
