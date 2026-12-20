//! Byte offset <-> line/column index with UTF-8, UTF-16 and UTF-32 column
//! encodings.
//!
//! Line breaks are `\n`, `\r\n` and a lone `\r`; a `\r\n` pair counts as a
//! single break. Lines and columns are 0-based. Line starts are kept in a
//! sorted `Vec<usize>` and looked up by binary search. Lines that contain
//! non-ASCII characters get a precomputed table of their multibyte characters,
//! so conversions on ASCII lines stay O(1) after the line lookup and
//! conversions on other lines are O(log k) in the number of multibyte chars.
//!
//! Every conversion fails closed: an offset past the end of the text, an
//! offset inside a UTF-8 sequence or between the `\r` and `\n` of a CRLF
//! pair, a line past the last line, a column past the end of its line and a
//! UTF-16 column inside a surrogate pair all return a [`LineIndexError`].
//! The offset equal to `text.len()` is valid and names the EOF position.

use std::fmt;
use std::ops::Range;

/// The unit in which columns are counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ColumnEncoding {
    /// Columns count UTF-8 bytes.
    Utf8,
    /// Columns count UTF-16 code units (LSP's default).
    Utf16,
    /// Columns count Unicode scalar values.
    Utf32,
}

/// A 0-based line and column position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct LineCol {
    /// 0-based line number.
    pub line: u32,
    /// 0-based column, counted in the units of the chosen [`ColumnEncoding`].
    pub col: u32,
}

/// Why a conversion was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LineIndexError {
    /// The byte offset is past the end of the text, or its line/column does
    /// not fit in `u32`.
    OffsetOutOfRange,
    /// The byte offset (or UTF-8 column) is inside a multibyte UTF-8
    /// sequence, or between the `\r` and `\n` of a CRLF pair.
    NotCharBoundary,
    /// The line number is not below [`LineIndex::line_count`].
    LineOutOfRange,
    /// The column is past the end of its line (terminator excluded).
    ColumnOutOfRange,
    /// The UTF-16 column points at the low surrogate of a surrogate pair.
    InsideSurrogatePair,
}

impl fmt::Display for LineIndexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::OffsetOutOfRange => "byte offset out of range",
            Self::NotCharBoundary => "byte offset is not on a character boundary",
            Self::LineOutOfRange => "line out of range",
            Self::ColumnOutOfRange => "column past the end of the line",
            Self::InsideSurrogatePair => "UTF-16 column inside a surrogate pair",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for LineIndexError {}

/// Multibyte characters of one non-ASCII line.
#[derive(Debug, Clone, PartialEq, Eq)]
struct MultibyteTable {
    /// Line-relative byte offset of each multibyte char, strictly increasing.
    starts: Vec<usize>,
    /// UTF-8 length (2..=4) of each multibyte char.
    lens: Vec<u8>,
    /// `utf16_shrink[k]`: bytes minus UTF-16 units over the first `k` chars.
    utf16_shrink: Vec<usize>,
    /// `utf32_shrink[k]`: bytes minus scalar values over the first `k` chars.
    utf32_shrink: Vec<usize>,
}

impl MultibyteTable {
    fn build(line: &str) -> Self {
        let mut starts = Vec::new();
        let mut lens = Vec::new();
        let mut utf16_shrink = vec![0];
        let mut utf32_shrink = vec![0];
        let (mut s16, mut s32) = (0usize, 0usize);
        for (rel, ch) in line.char_indices() {
            let len = ch.len_utf8();
            if len > 1 {
                s16 += len - ch.len_utf16();
                s32 += len - 1;
                starts.push(rel);
                // `len` is at most 4, so the narrowing cannot truncate.
                lens.push(len as u8);
                utf16_shrink.push(s16);
                utf32_shrink.push(s32);
            }
        }
        Self {
            starts,
            lens,
            utf16_shrink,
            utf32_shrink,
        }
    }

    fn shrink(&self, enc: ColumnEncoding) -> &[usize] {
        match enc {
            ColumnEncoding::Utf8 => &[],
            ColumnEncoding::Utf16 => &self.utf16_shrink,
            ColumnEncoding::Utf32 => &self.utf32_shrink,
        }
    }

    /// Width in `enc` units of multibyte char `k`.
    fn width(&self, k: usize, enc: ColumnEncoding) -> usize {
        let len = usize::from(self.lens[k]);
        match enc {
            ColumnEncoding::Utf8 => len,
            ColumnEncoding::Utf16 => {
                if len == 4 {
                    2
                } else {
                    1
                }
            }
            ColumnEncoding::Utf32 => 1,
        }
    }

    /// Fails if `rel` lies strictly inside a multibyte char.
    fn check_boundary(&self, rel: usize) -> Result<usize, LineIndexError> {
        // Number of multibyte chars starting strictly before `rel`.
        let k = self.starts.partition_point(|&s| s < rel);
        if k > 0 && self.starts[k - 1] + usize::from(self.lens[k - 1]) > rel {
            return Err(LineIndexError::NotCharBoundary);
        }
        Ok(k)
    }

    /// Column of the line-relative byte offset `rel`, already validated as a
    /// boundary with `k` multibyte chars before it.
    fn col_of(&self, rel: usize, k: usize, enc: ColumnEncoding) -> usize {
        match enc {
            ColumnEncoding::Utf8 => rel,
            _ => rel - self.shrink(enc)[k],
        }
    }

    /// Line-relative byte offset of `col` in `enc`; `col` is known to be at
    /// most the line's column length.
    fn rel_of(&self, col: usize, enc: ColumnEncoding) -> Result<usize, LineIndexError> {
        if enc == ColumnEncoding::Utf8 {
            self.check_boundary(col)?;
            return Ok(col);
        }
        let shrink = self.shrink(enc);
        // Column start of multibyte char j is starts[j] - shrink[j], which is
        // strictly increasing in j.
        let n = self.starts.len();
        let (mut lo, mut hi) = (0usize, n);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.starts[mid] - shrink[mid] < col {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let k = lo;
        if k > 0 {
            let j = k - 1;
            let col_start = self.starts[j] - shrink[j];
            if col < col_start + self.width(j, enc) {
                return Err(LineIndexError::InsideSurrogatePair);
            }
        }
        Ok(col + shrink[k])
    }

    fn total_shrink(&self, enc: ColumnEncoding) -> usize {
        match enc {
            ColumnEncoding::Utf8 => 0,
            _ => self.shrink(enc).last().copied().unwrap_or(0),
        }
    }
}

/// Index from byte offsets to line/column positions and back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineIndex {
    len: usize,
    /// Byte offset of the first byte of each line; strictly increasing and
    /// starting with 0.
    line_starts: Vec<usize>,
    /// Byte offset of the end of each line's content (terminator excluded).
    line_ends: Vec<usize>,
    /// Multibyte table of each line, `None` for ASCII lines.
    multibyte: Vec<Option<MultibyteTable>>,
}

impl LineIndex {
    /// Builds the index for `text`. There is always at least one line; text
    /// ending in a line break has a final empty line.
    #[must_use]
    pub fn new(text: &str) -> Self {
        let bytes = text.as_bytes();
        let mut line_starts = vec![0];
        let mut line_ends = Vec::new();
        let mut i = 0;
        while i < bytes.len() {
            match bytes[i] {
                b'\n' => {
                    line_ends.push(i);
                    i += 1;
                    line_starts.push(i);
                }
                b'\r' => {
                    line_ends.push(i);
                    i += if bytes.get(i + 1) == Some(&b'\n') {
                        2
                    } else {
                        1
                    };
                    line_starts.push(i);
                }
                _ => i += 1,
            }
        }
        line_ends.push(bytes.len());
        let multibyte = line_starts
            .iter()
            .zip(&line_ends)
            .map(|(&s, &e)| {
                let line = &text[s..e];
                (!line.is_ascii()).then(|| MultibyteTable::build(line))
            })
            .collect();
        Self {
            len: bytes.len(),
            line_starts,
            line_ends,
            multibyte,
        }
    }

    /// Number of lines (at least 1).
    #[must_use]
    pub fn line_count(&self) -> usize {
        self.line_starts.len()
    }

    /// Length in bytes of the indexed text.
    #[must_use]
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether the indexed text is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn line_idx(&self, line: u32) -> Result<usize, LineIndexError> {
        let idx = usize::try_from(line).map_err(|_| LineIndexError::LineOutOfRange)?;
        if idx < self.line_starts.len() {
            Ok(idx)
        } else {
            Err(LineIndexError::LineOutOfRange)
        }
    }

    /// Byte offset of the first byte of `line`.
    pub fn line_start(&self, line: u32) -> Result<usize, LineIndexError> {
        Ok(self.line_starts[self.line_idx(line)?])
    }

    /// Byte range of `line`'s content, excluding its line terminator.
    pub fn line_range(&self, line: u32) -> Result<Range<usize>, LineIndexError> {
        let idx = self.line_idx(line)?;
        Ok(self.line_starts[idx]..self.line_ends[idx])
    }

    /// Converts a byte offset to a line/column position in `enc` units.
    pub fn offset_to_line_col(
        &self,
        offset: usize,
        enc: ColumnEncoding,
    ) -> Result<LineCol, LineIndexError> {
        if offset > self.len {
            return Err(LineIndexError::OffsetOutOfRange);
        }
        // line_starts[0] == 0 <= offset, so the partition point is >= 1.
        let idx = self.line_starts.partition_point(|&s| s <= offset) - 1;
        let start = self.line_starts[idx];
        if offset > self.line_ends[idx] {
            // Only a CRLF terminator leaves a byte between a line's end and
            // the next line's start: the offset is between '\r' and '\n'.
            return Err(LineIndexError::NotCharBoundary);
        }
        let rel = offset - start;
        let col = match &self.multibyte[idx] {
            None => rel,
            Some(table) => {
                let k = table.check_boundary(rel)?;
                table.col_of(rel, k, enc)
            }
        };
        let line = u32::try_from(idx).map_err(|_| LineIndexError::OffsetOutOfRange)?;
        let col = u32::try_from(col).map_err(|_| LineIndexError::OffsetOutOfRange)?;
        Ok(LineCol { line, col })
    }

    /// Converts a line/column position in `enc` units to a byte offset.
    pub fn line_col_to_offset(
        &self,
        lc: LineCol,
        enc: ColumnEncoding,
    ) -> Result<usize, LineIndexError> {
        let idx = self.line_idx(lc.line)?;
        let col = usize::try_from(lc.col).map_err(|_| LineIndexError::ColumnOutOfRange)?;
        let start = self.line_starts[idx];
        let line_len = self.line_ends[idx] - start;
        let rel = match &self.multibyte[idx] {
            None => {
                if col > line_len {
                    return Err(LineIndexError::ColumnOutOfRange);
                }
                col
            }
            Some(table) => {
                if col > line_len - table.total_shrink(enc) {
                    return Err(LineIndexError::ColumnOutOfRange);
                }
                table.rel_of(col, enc)?
            }
        };
        Ok(start + rel)
    }
}
