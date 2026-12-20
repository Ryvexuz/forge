//! Tab expansion and display-column mapping with fixed and custom tab stops.
//!
//! # Column model
//!
//! Each Unicode scalar value (`char`) counts as **1 display column**, except
//! `'\t'`, which advances from the current column to the next tab stop strictly
//! greater than the current column. No Unicode East Asian width or grapheme
//! cluster tables are used.
//!
//! Inputs must represent a single line: any `'\n'` anywhere in `line` fails
//! with [`TabError::Newline`]. Carriage return (`'\r'`) is accepted and treated
//! as a regular 1-column Unicode scalar value.
//!
//! All arithmetic uses checked `u32` operations and fails closed with
//! [`TabError::ColumnOutOfRange`] on overflow.

use std::fmt;

/// Tab stop configuration for expansion and byte↔column conversion.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TabStops {
    /// Tab stops at every positive integer multiple of the given width.
    Uniform(u32),
    /// Explicit strictly increasing nonzero tab stops, followed by uniform
    /// stops repeating every `then_every` columns after the last explicit stop.
    ///
    /// When `stops` is empty and `then_every > 0`, stops repeat uniformly every
    /// `then_every` columns starting from column `0`.
    Custom {
        /// Strictly increasing nonzero tab stop columns.
        stops: Vec<u32>,
        /// Uniform continuation interval after the last explicit stop.
        then_every: u32,
    },
}

/// Errors returned by tab stop validation, expansion, and column mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TabError {
    /// A uniform tab width or custom `then_every` continuation interval is zero.
    ZeroWidth,
    /// Custom tab stops are not in strictly increasing order.
    UnsortedStops,
    /// Custom tab stops contain duplicate column positions.
    DuplicateStop,
    /// A custom tab stop is zero.
    ZeroStop,
    /// A column calculation overflowed `u32` or a requested column is past the end of the line.
    ColumnOutOfRange,
    /// A byte offset is past the end of the line or not on a UTF-8 char boundary.
    NotCharBoundary,
    /// The input line contains a newline (`'\n'`).
    Newline,
}

impl fmt::Display for TabError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TabError::ZeroWidth => write!(f, "tab width or continuation interval must be nonzero"),
            TabError::UnsortedStops => {
                write!(f, "custom tab stops must be in strictly increasing order")
            }
            TabError::DuplicateStop => write!(f, "custom tab stops must not contain duplicates"),
            TabError::ZeroStop => write!(f, "custom tab stops must be nonzero"),
            TabError::ColumnOutOfRange => write!(f, "display column is out of range"),
            TabError::NotCharBoundary => {
                write!(
                    f,
                    "byte offset is out of range or not a UTF-8 char boundary"
                )
            }
            TabError::Newline => write!(f, "input line must not contain a newline character"),
        }
    }
}

impl std::error::Error for TabError {}

impl TabStops {
    /// Validates this tab stop configuration.
    ///
    /// Fails closed if a uniform width or `then_every` is zero, or if any
    /// custom stop is zero, duplicated, or out of strictly increasing order.
    pub fn validate(&self) -> Result<(), TabError> {
        match self {
            TabStops::Uniform(width) => {
                if *width == 0 {
                    Err(TabError::ZeroWidth)
                } else {
                    Ok(())
                }
            }
            TabStops::Custom { stops, then_every } => {
                if *then_every == 0 {
                    return Err(TabError::ZeroWidth);
                }
                let mut prev: Option<u32> = None;
                for &stop in stops {
                    if stop == 0 {
                        return Err(TabError::ZeroStop);
                    }
                    if let Some(p) = prev {
                        if stop == p {
                            return Err(TabError::DuplicateStop);
                        }
                        if stop < p {
                            return Err(TabError::UnsortedStops);
                        }
                    }
                    prev = Some(stop);
                }
                Ok(())
            }
        }
    }

    /// Returns the smallest tab stop strictly greater than `col`.
    ///
    /// For [`TabStops::Custom`], stops continue every `then_every` columns
    /// after the last explicit stop (or from column `0` if `stops` is empty).
    /// Checked `u32` arithmetic is used; overflow returns
    /// [`TabError::ColumnOutOfRange`].
    pub fn next_stop(&self, col: u32) -> Result<u32, TabError> {
        self.validate()?;
        self.next_stop_validated(col)
    }

    /// Computes the next stop assuming `self.validate()` has already succeeded.
    fn next_stop_validated(&self, col: u32) -> Result<u32, TabError> {
        match self {
            TabStops::Uniform(width) => next_uniform_stop(0, col, *width),
            TabStops::Custom { stops, then_every } => {
                let idx = stops.partition_point(|&stop| stop <= col);
                if let Some(&stop) = stops.get(idx) {
                    Ok(stop)
                } else {
                    let base = stops.last().copied().unwrap_or(0);
                    next_uniform_stop(base, col, *then_every)
                }
            }
        }
    }
}

/// Computes the smallest `base + k * step > col` (`k >= 1`) using checked `u32` arithmetic.
///
/// Precondition: `step > 0` and `col >= base`.
fn next_uniform_stop(base: u32, col: u32, step: u32) -> Result<u32, TabError> {
    let delta = col - base;
    let steps = (delta / step)
        .checked_add(1)
        .ok_or(TabError::ColumnOutOfRange)?;
    let advance = steps.checked_mul(step).ok_or(TabError::ColumnOutOfRange)?;
    base.checked_add(advance).ok_or(TabError::ColumnOutOfRange)
}

/// Rejects any line containing `'\n'`.
fn check_no_newline(line: &str) -> Result<(), TabError> {
    // 0x0A never appears inside a multibyte UTF-8 sequence.
    if line.as_bytes().contains(&b'\n') {
        Err(TabError::Newline)
    } else {
        Ok(())
    }
}

/// Expands every `'\t'` in `line` to ASCII spaces advancing to the next stop.
///
/// Each non-tab Unicode scalar value counts as 1 display column and is copied
/// unchanged. The number of `char`s in the returned string equals
/// `byte_to_column(line, line.len(), stops)?`.
pub fn expand_tabs(line: &str, stops: &TabStops) -> Result<String, TabError> {
    stops.validate()?;
    check_no_newline(line)?;

    // First pass validates column overflow and computes the exact output byte
    // length before allocating, so overflowing lines fail immediately with no
    // wasted allocation.
    let mut col: u32 = 0;
    let mut extra_bytes: usize = 0;
    for ch in line.chars() {
        if ch == '\t' {
            let next = stops.next_stop_validated(col)?;
            let spaces = usize::try_from(next - col).map_err(|_| TabError::ColumnOutOfRange)?;
            // '\t' occupies 1 byte and expands to `spaces >= 1` ASCII space bytes.
            extra_bytes = extra_bytes
                .checked_add(spaces - 1)
                .ok_or(TabError::ColumnOutOfRange)?;
            col = next;
        } else {
            col = col.checked_add(1).ok_or(TabError::ColumnOutOfRange)?;
        }
    }

    let out_len = line
        .len()
        .checked_add(extra_bytes)
        .ok_or(TabError::ColumnOutOfRange)?;
    let mut out = String::with_capacity(out_len);
    col = 0;

    for ch in line.chars() {
        if ch == '\t' {
            let next = stops.next_stop_validated(col)?;
            let spaces = usize::try_from(next - col).map_err(|_| TabError::ColumnOutOfRange)?;
            out.extend(std::iter::repeat_n(' ', spaces));
            col = next;
        } else {
            col = col.checked_add(1).ok_or(TabError::ColumnOutOfRange)?;
            out.push(ch);
        }
    }

    Ok(out)
}

/// Maps a UTF-8 byte offset within `line` to its 0-based display column.
///
/// `byte` must satisfy `byte <= line.len()` and lie on a UTF-8 char boundary;
/// otherwise [`TabError::NotCharBoundary`] is returned.
pub fn byte_to_column(line: &str, byte: usize, stops: &TabStops) -> Result<u32, TabError> {
    stops.validate()?;
    check_no_newline(line)?;

    if byte > line.len() || !line.is_char_boundary(byte) {
        return Err(TabError::NotCharBoundary);
    }

    let mut col: u32 = 0;
    for ch in line[..byte].chars() {
        if ch == '\t' {
            col = stops.next_stop_validated(col)?;
        } else {
            col = col.checked_add(1).ok_or(TabError::ColumnOutOfRange)?;
        }
    }

    Ok(col)
}

/// Maps a 0-based display column within `line` to its UTF-8 byte offset.
///
/// A column strictly inside a tab's expanded span maps to that tab's byte
/// offset. The column equal to the line's total display width maps to
/// `line.len()`. Any column strictly past the end returns
/// [`TabError::ColumnOutOfRange`].
pub fn column_to_byte(line: &str, col: u32, stops: &TabStops) -> Result<usize, TabError> {
    stops.validate()?;
    check_no_newline(line)?;

    let mut cur_col: u32 = 0;
    for (byte_idx, ch) in line.char_indices() {
        if cur_col == col {
            return Ok(byte_idx);
        }
        if ch == '\t' {
            let next = stops.next_stop_validated(cur_col)?;
            if col < next {
                return Ok(byte_idx);
            }
            cur_col = next;
        } else {
            cur_col = cur_col.checked_add(1).ok_or(TabError::ColumnOutOfRange)?;
        }
    }

    if cur_col == col {
        Ok(line.len())
    } else {
        Err(TabError::ColumnOutOfRange)
    }
}
