//! List marker formatting and parsing for decimal, Roman, and bijective base-26
//! alphabetic numbering styles, plus prefix/suffix and outline label helpers.
//!
//! # Guarantees
//!
//! - Pure standard library implementation with no `unsafe` code.
//! - Deterministic across platforms.
//! - Strict case matching on parsing (upper styles reject lowercase and vice versa).
//! - Roman numerals use canonical subtractive form in `1..=3999`; non-canonical
//!   forms such as `IIII`, `VX`, `IC`, and `MMMM` are rejected.
//! - Alphabetic markers use bijective base-26 (`1` = `a`, `26` = `z`, `27` = `aa`,
//!   `702` = `zz`, `703` = `aaa`).
//! - `DecimalLeadingZero { width }` accepts `width <= 10`.
//! - `n = 0` is rejected with [`NumberingError::Zero`] for every style except
//!   [`NumberStyle::Decimal`] and [`NumberStyle::DecimalLeadingZero`].
//! - Checked arithmetic throughout; never panics on invalid inputs.

use std::fmt::{self, Write as _};

/// Maximum allowed padding width for [`NumberStyle::DecimalLeadingZero`].
const MAX_DECIMAL_WIDTH: u8 = 10;

/// Largest value representable in canonical subtractive Roman numerals.
const MAX_ROMAN: u32 = 3999;

/// Byte length of the longest canonical Roman numeral (`3888` = `MMMDCCCLXXXVIII`).
const MAX_ROMAN_LEN: usize = 15;

/// Upper bound on byte length for a `u32` in bijective base-26 (`u32::MAX` = `mwlqkwu`, 7 bytes).
const MAX_ALPHA_LEN: usize = 8;

/// Canonical subtractive Roman numeral table (uppercase), in descending value order.
const ROMAN_UPPER: &[(u32, &[u8])] = &[
    (1000, b"M"),
    (900, b"CM"),
    (500, b"D"),
    (400, b"CD"),
    (100, b"C"),
    (90, b"XC"),
    (50, b"L"),
    (40, b"XL"),
    (10, b"X"),
    (9, b"IX"),
    (5, b"V"),
    (4, b"IV"),
    (1, b"I"),
];

/// Canonical subtractive Roman numeral table (lowercase), in descending value order.
const ROMAN_LOWER: &[(u32, &[u8])] = &[
    (1000, b"m"),
    (900, b"cm"),
    (500, b"d"),
    (400, b"cd"),
    (100, b"c"),
    (90, b"xc"),
    (50, b"l"),
    (40, b"xl"),
    (10, b"x"),
    (9, b"ix"),
    (5, b"v"),
    (4, b"iv"),
    (1, b"i"),
];

/// Formatting and parsing style for list markers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NumberStyle {
    /// Standard base-10 ASCII digits (accepts `0..=u32::MAX`).
    Decimal,
    /// Base-10 ASCII digits left-padded with `'0'` to at least `width` digits (`width <= 10`).
    DecimalLeadingZero {
        /// Minimum digit width; values above `10` yield [`NumberingError::WidthTooLarge`].
        width: u8,
    },
    /// Lowercase canonical subtractive Roman numerals (`1..=3999`).
    LowerRoman,
    /// Uppercase canonical subtractive Roman numerals (`1..=3999`).
    UpperRoman,
    /// Lowercase bijective base-26 alphabetic markers (`1` = `a`, `26` = `z`, `27` = `aa`).
    LowerAlpha,
    /// Uppercase bijective base-26 alphabetic markers (`1` = `A`, `26` = `Z`, `27` = `AA`).
    UpperAlpha,
}

/// Errors returned by list marker formatting and parsing operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NumberingError {
    /// Value `0` was passed to a style that requires positive integers.
    Zero,
    /// Value is outside the canonical Roman numeral range `1..=3999`.
    RomanOutOfRange(u32),
    /// Input marker string or outline path is empty.
    ParseEmpty,
    /// Input contains invalid characters or does not match the style's case.
    ParseInvalid,
    /// Input consists of valid Roman numeral symbols of the right case,
    /// but is not in canonical subtractive form.
    NonCanonicalRoman,
    /// Parsed value exceeds `u32::MAX`.
    Overflow,
    /// [`NumberStyle::DecimalLeadingZero`] width exceeds `10`.
    WidthTooLarge,
}

impl fmt::Display for NumberingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NumberingError::Zero => write!(f, "marker value must be greater than zero"),
            NumberingError::RomanOutOfRange(n) => {
                write!(f, "Roman numeral value {n} is outside valid range 1..=3999")
            }
            NumberingError::ParseEmpty => write!(f, "input must not be empty"),
            NumberingError::ParseInvalid => {
                write!(f, "input contains invalid characters for numbering style")
            }
            NumberingError::NonCanonicalRoman => {
                write!(f, "Roman numeral is not in canonical subtractive form")
            }
            NumberingError::Overflow => write!(f, "parsed marker value overflows u32"),
            NumberingError::WidthTooLarge => {
                write!(f, "leading-zero width must be at most {MAX_DECIMAL_WIDTH}")
            }
        }
    }
}

impl std::error::Error for NumberingError {}

/// Formats `n` as a list marker in the requested `style`.
pub fn format_marker(n: u32, style: NumberStyle) -> Result<String, NumberingError> {
    let mut out = String::new();
    format_marker_into(n, style, &mut out)?;
    Ok(out)
}

/// Parses a list marker string `s` according to `style`.
///
/// Exact inverse of [`format_marker`]: case is strict, Roman numerals must be in
/// canonical subtractive form, and alphabetic/decimal values exceeding `u32::MAX`
/// return [`NumberingError::Overflow`].
pub fn parse_marker(s: &str, style: NumberStyle) -> Result<u32, NumberingError> {
    match style {
        NumberStyle::Decimal => parse_decimal(s),
        NumberStyle::DecimalLeadingZero { width } => {
            if width > MAX_DECIMAL_WIDTH {
                return Err(NumberingError::WidthTooLarge);
            }
            parse_decimal(s)
        }
        NumberStyle::LowerRoman => parse_roman(s, false),
        NumberStyle::UpperRoman => parse_roman(s, true),
        NumberStyle::LowerAlpha => parse_alpha(s, false),
        NumberStyle::UpperAlpha => parse_alpha(s, true),
    }
}

/// Formats `n` wrapped in `prefix` and `suffix` (for example `"("` and `")"`).
pub fn format_with_suffix(
    n: u32,
    style: NumberStyle,
    prefix: &str,
    suffix: &str,
) -> Result<String, NumberingError> {
    let mut out =
        String::with_capacity(prefix.len().saturating_add(suffix.len()).saturating_add(4));
    out.push_str(prefix);
    let marker_start = out.len();
    if let Err(err) = format_marker_into(n, style, &mut out) {
        out.truncate(marker_start);
        return Err(err);
    }
    out.push_str(suffix);
    Ok(out)
}

/// Formats a hierarchical outline label by formatting each segment in `path`
/// with `style` and joining them with `sep` (for example `[1, 2, 3]` with `'.'`
/// produces `"1.2.3"`).
///
/// Returns [`NumberingError::ParseEmpty`] if `path` is empty.
pub fn outline_label(
    path: &[u32],
    style: NumberStyle,
    sep: char,
) -> Result<String, NumberingError> {
    if path.is_empty() {
        return Err(NumberingError::ParseEmpty);
    }
    let mut out = String::with_capacity(path.len().saturating_mul(2));
    for (idx, &segment) in path.iter().enumerate() {
        if idx > 0 {
            out.push(sep);
        }
        format_marker_into(segment, style, &mut out)?;
    }
    Ok(out)
}

fn format_marker_into(n: u32, style: NumberStyle, out: &mut String) -> Result<(), NumberingError> {
    match style {
        NumberStyle::Decimal => {
            let _ = write!(out, "{n}");
            Ok(())
        }
        NumberStyle::DecimalLeadingZero { width } => {
            if width > MAX_DECIMAL_WIDTH {
                return Err(NumberingError::WidthTooLarge);
            }
            let _ = write!(out, "{n:0width$}", width = usize::from(width));
            Ok(())
        }
        NumberStyle::LowerRoman => format_roman_into(n, false, out),
        NumberStyle::UpperRoman => format_roman_into(n, true, out),
        NumberStyle::LowerAlpha => format_alpha_into(n, false, out),
        NumberStyle::UpperAlpha => format_alpha_into(n, true, out),
    }
}

fn format_roman_into(n: u32, upper: bool, out: &mut String) -> Result<(), NumberingError> {
    if n == 0 {
        return Err(NumberingError::Zero);
    }
    if n > MAX_ROMAN {
        return Err(NumberingError::RomanOutOfRange(n));
    }
    let mut buf = [0u8; MAX_ROMAN_LEN];
    let len = encode_roman(n, upper, &mut buf);
    for &b in &buf[..len] {
        out.push(char::from(b));
    }
    Ok(())
}

fn encode_roman(mut n: u32, upper: bool, buf: &mut [u8; MAX_ROMAN_LEN]) -> usize {
    let table = if upper { ROMAN_UPPER } else { ROMAN_LOWER };
    let mut len = 0usize;
    for &(value, sym) in table {
        while n >= value {
            for &b in sym {
                if let Some(slot) = buf.get_mut(len) {
                    *slot = b;
                    len += 1;
                }
            }
            n -= value;
        }
    }
    len
}

fn format_alpha_into(n: u32, upper: bool, out: &mut String) -> Result<(), NumberingError> {
    if n == 0 {
        return Err(NumberingError::Zero);
    }
    let base = if upper { b'A' } else { b'a' };
    let mut buf = [0u8; MAX_ALPHA_LEN];
    let mut len = 0usize;
    let mut rem = n;
    while rem > 0 {
        rem -= 1;
        let digit = (rem % 26) as u8;
        if let Some(slot) = buf.get_mut(len) {
            *slot = base + digit;
            len += 1;
        }
        rem /= 26;
    }
    for &b in buf[..len].iter().rev() {
        out.push(char::from(b));
    }
    Ok(())
}

fn parse_decimal(s: &str) -> Result<u32, NumberingError> {
    if s.is_empty() {
        return Err(NumberingError::ParseEmpty);
    }
    if !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(NumberingError::ParseInvalid);
    }
    let mut acc: u32 = 0;
    for b in s.bytes() {
        let digit = u32::from(b - b'0');
        acc = acc
            .checked_mul(10)
            .and_then(|v| v.checked_add(digit))
            .ok_or(NumberingError::Overflow)?;
    }
    Ok(acc)
}

fn roman_digit_value(b: u8, upper: bool) -> Option<u32> {
    if upper {
        match b {
            b'I' => Some(1),
            b'V' => Some(5),
            b'X' => Some(10),
            b'L' => Some(50),
            b'C' => Some(100),
            b'D' => Some(500),
            b'M' => Some(1000),
            _ => None,
        }
    } else {
        match b {
            b'i' => Some(1),
            b'v' => Some(5),
            b'x' => Some(10),
            b'l' => Some(50),
            b'c' => Some(100),
            b'd' => Some(500),
            b'm' => Some(1000),
            _ => None,
        }
    }
}

fn parse_roman(s: &str, upper: bool) -> Result<u32, NumberingError> {
    if s.is_empty() {
        return Err(NumberingError::ParseEmpty);
    }
    if !s.bytes().all(|b| roman_digit_value(b, upper).is_some()) {
        return Err(NumberingError::ParseInvalid);
    }
    if s.len() > MAX_ROMAN_LEN {
        return Err(NumberingError::NonCanonicalRoman);
    }

    let mut total: u32 = 0;
    let mut prev: u32 = 0;
    for b in s.bytes().rev() {
        let Some(val) = roman_digit_value(b, upper) else {
            return Err(NumberingError::ParseInvalid);
        };
        if val < prev {
            total = total
                .checked_sub(val)
                .ok_or(NumberingError::NonCanonicalRoman)?;
        } else {
            total = total
                .checked_add(val)
                .ok_or(NumberingError::NonCanonicalRoman)?;
        }
        prev = val;
    }

    if total == 0 || total > MAX_ROMAN {
        return Err(NumberingError::NonCanonicalRoman);
    }

    let mut canonical = [0u8; MAX_ROMAN_LEN];
    let len = encode_roman(total, upper, &mut canonical);
    if s.as_bytes() == &canonical[..len] {
        Ok(total)
    } else {
        Err(NumberingError::NonCanonicalRoman)
    }
}

fn parse_alpha(s: &str, upper: bool) -> Result<u32, NumberingError> {
    if s.is_empty() {
        return Err(NumberingError::ParseEmpty);
    }
    let (lo, hi) = if upper { (b'A', b'Z') } else { (b'a', b'z') };
    if !s.bytes().all(|b| (lo..=hi).contains(&b)) {
        return Err(NumberingError::ParseInvalid);
    }

    let mut acc: u32 = 0;
    for b in s.bytes() {
        let digit = u32::from(b - lo) + 1;
        acc = acc
            .checked_mul(26)
            .and_then(|v| v.checked_add(digit))
            .ok_or(NumberingError::Overflow)?;
    }
    Ok(acc)
}
