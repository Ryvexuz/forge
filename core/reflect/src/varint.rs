//! LEB128 and zigzag variable-length integer codec with canonical-form enforcement.
//!
//! Provides strict (canonical-only) and lenient decoders for unsigned (`u64`, `u32`) and
//! signed (`i64`, `i32`) LEB128 varints, zigzag bijections for signed integers, exact
//! encoded-length helpers, and a stateful [`VarintReader`] that reports byte offsets on error.

use std::fmt;

/// Maximum encoded byte length of a 64-bit unsigned LEB128 varint.
pub const MAX_ENCODED_LEN_U64: usize = 10;

/// Maximum encoded byte length of a 64-bit signed LEB128 varint.
pub const MAX_ENCODED_LEN_I64: usize = 10;

/// Maximum encoded byte length of a 32-bit unsigned LEB128 varint.
pub const MAX_ENCODED_LEN_U32: usize = 5;

/// Maximum encoded byte length of a 32-bit signed LEB128 varint.
pub const MAX_ENCODED_LEN_I32: usize = 5;

/// Failure returned when decoding a varint from a byte slice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VarintError {
    /// Input slice is empty.
    Empty,
    /// Input ended before a terminating byte (MSB == 0) was encountered.
    Truncated,
    /// Encoded varint exceeds the target integer type's range or maximum byte length.
    Overflow,
    /// Encoded varint is not in minimal canonical form (redundant trailing zero/sign bytes).
    NonCanonical,
}

impl fmt::Display for VarintError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("empty varint input"),
            Self::Truncated => f.write_str("truncated varint input"),
            Self::Overflow => f.write_str("varint overflow"),
            Self::NonCanonical => f.write_str("non-canonical varint encoding"),
        }
    }
}

impl std::error::Error for VarintError {}

/// Failure returned by [`VarintReader`], pairing a [`VarintError`] with the byte offset
/// in the underlying buffer where decoding of the failing varint began.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct VarintReadError {
    /// Byte offset from the start of the reader's buffer where the failing varint began.
    pub offset: usize,
    /// Underlying varint decoding failure.
    pub kind: VarintError,
}

impl fmt::Display for VarintReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "varint error at byte offset {}: {}",
            self.offset, self.kind
        )
    }
}

impl std::error::Error for VarintReadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.kind)
    }
}

/// Maps a signed 64-bit integer to an unsigned 64-bit integer using zigzag encoding.
///
/// This is a bijection over all `i64` values that maps `0, -1, 1, -2, ...` to `0, 1, 2, 3, ...`,
/// keeping small-magnitude signed values small when encoded as unsigned LEB128.
#[must_use]
pub const fn zigzag_encode(v: i64) -> u64 {
    ((v << 1) ^ (v >> 63)) as u64
}

/// Inverse of [`zigzag_encode`]: maps an unsigned 64-bit integer back to `i64`.
#[must_use]
pub const fn zigzag_decode(v: u64) -> i64 {
    ((v >> 1) as i64) ^ -((v & 1) as i64)
}

/// Maps a signed 32-bit integer to an unsigned 32-bit integer using zigzag encoding.
#[must_use]
pub const fn zigzag_encode_i32(v: i32) -> u32 {
    ((v << 1) ^ (v >> 31)) as u32
}

/// Inverse of [`zigzag_encode_i32`]: maps an unsigned 32-bit integer back to `i32`.
#[must_use]
pub const fn zigzag_decode_i32(v: u32) -> i32 {
    ((v >> 1) as i32) ^ -((v & 1) as i32)
}

/// Returns the canonical unsigned LEB128 byte length of `v` (always in `1..=10`).
#[must_use]
pub const fn encoded_len_u64(v: u64) -> usize {
    let bits = 64 - (v | 1).leading_zeros();
    bits.div_ceil(7) as usize
}

/// Returns the canonical signed LEB128 byte length of `v` (always in `1..=10`).
#[must_use]
pub const fn encoded_len_i64(v: i64) -> usize {
    let bits = if v < 0 { !v } else { v } as u64;
    let needed = (64 - bits.leading_zeros()) + 1;
    needed.div_ceil(7) as usize
}

/// Returns the canonical unsigned LEB128 byte length of `v` (always in `1..=5`).
#[must_use]
pub const fn encoded_len_u32(v: u32) -> usize {
    let bits = 32 - (v | 1).leading_zeros();
    bits.div_ceil(7) as usize
}

/// Returns the canonical signed LEB128 byte length of `v` (always in `1..=5`).
#[must_use]
pub const fn encoded_len_i32(v: i32) -> usize {
    let bits = if v < 0 { !v } else { v } as u32;
    let needed = (32 - bits.leading_zeros()) + 1;
    needed.div_ceil(7) as usize
}

/// Appends the canonical unsigned LEB128 encoding of `v` to `out` and returns the number of
/// bytes written (`1..=10`).
pub fn encode_u64(mut v: u64, out: &mut Vec<u8>) -> usize {
    let mut written = 0;
    loop {
        let mut byte = (v & 0x7f) as u8;
        v >>= 7;
        if v != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        written += 1;
        if v == 0 {
            return written;
        }
    }
}

/// Appends the canonical unsigned LEB128 encoding of `v` to `out` and returns the number of
/// bytes written (`1..=5`).
pub fn encode_u32(v: u32, out: &mut Vec<u8>) -> usize {
    encode_u64(u64::from(v), out)
}

/// Appends the canonical signed LEB128 encoding of `v` to `out` and returns the number of
/// bytes written (`1..=10`).
pub fn encode_i64(mut v: i64, out: &mut Vec<u8>) -> usize {
    let mut written = 0;
    loop {
        let byte = (v & 0x7f) as u8;
        v >>= 7;
        let sign_bit = (byte & 0x40) != 0;
        let done = (v == 0 && !sign_bit) || (v == -1 && sign_bit);
        if done {
            out.push(byte);
            written += 1;
            return written;
        }
        out.push(byte | 0x80);
        written += 1;
    }
}

/// Appends the canonical signed LEB128 encoding of `v` to `out` and returns the number of
/// bytes written (`1..=5`).
pub fn encode_i32(v: i32, out: &mut Vec<u8>) -> usize {
    encode_i64(i64::from(v), out)
}

fn decode_u64_inner(buf: &[u8], strict: bool) -> Result<(u64, usize), VarintError> {
    if buf.is_empty() {
        return Err(VarintError::Empty);
    }

    let mut result: u64 = 0;
    for (i, &byte) in buf.iter().enumerate() {
        if i == MAX_ENCODED_LEN_U64 - 1 {
            if byte > 0x01 {
                return Err(VarintError::Overflow);
            }
            if strict && byte == 0x00 {
                return Err(VarintError::NonCanonical);
            }
            result |= u64::from(byte) << 63;
            return Ok((result, MAX_ENCODED_LEN_U64));
        }

        result |= u64::from(byte & 0x7f) << (i * 7);
        if (byte & 0x80) == 0 {
            if strict && i > 0 && byte == 0x00 {
                return Err(VarintError::NonCanonical);
            }
            return Ok((result, i + 1));
        }
    }

    Err(VarintError::Truncated)
}

/// Decodes a canonical unsigned LEB128 `u64` from the start of `buf`, returning
/// `(value, bytes_consumed)`.
///
/// Rejects empty buffers, truncated sequences, values exceeding 64 bits or 10 bytes, and
/// non-canonical encodings with redundant trailing zero groups.
pub fn decode_u64(buf: &[u8]) -> Result<(u64, usize), VarintError> {
    decode_u64_inner(buf, true)
}

/// Decodes an unsigned LEB128 `u64` from the start of `buf`, accepting non-canonical encodings
/// up to 10 bytes while still rejecting empty, truncated, and overflowing inputs.
pub fn decode_u64_lenient(buf: &[u8]) -> Result<(u64, usize), VarintError> {
    decode_u64_inner(buf, false)
}

fn decode_u32_inner(buf: &[u8], strict: bool) -> Result<(u32, usize), VarintError> {
    if buf.is_empty() {
        return Err(VarintError::Empty);
    }

    let mut result: u32 = 0;
    for (i, &byte) in buf.iter().enumerate() {
        if i == MAX_ENCODED_LEN_U32 - 1 {
            if byte > 0x0f {
                return Err(VarintError::Overflow);
            }
            if strict && byte == 0x00 {
                return Err(VarintError::NonCanonical);
            }
            result |= u32::from(byte) << 28;
            return Ok((result, MAX_ENCODED_LEN_U32));
        }

        result |= u32::from(byte & 0x7f) << (i * 7);
        if (byte & 0x80) == 0 {
            if strict && i > 0 && byte == 0x00 {
                return Err(VarintError::NonCanonical);
            }
            return Ok((result, i + 1));
        }
    }

    Err(VarintError::Truncated)
}

/// Decodes a canonical unsigned LEB128 `u32` from the start of `buf`, returning
/// `(value, bytes_consumed)`.
///
/// Rejects values exceeding `u32::MAX` or 5 bytes with [`VarintError::Overflow`], and rejects
/// non-canonical encodings with [`VarintError::NonCanonical`].
pub fn decode_u32(buf: &[u8]) -> Result<(u32, usize), VarintError> {
    decode_u32_inner(buf, true)
}

/// Decodes an unsigned LEB128 `u32` from the start of `buf`, accepting non-canonical encodings
/// up to 5 bytes while still rejecting empty, truncated, and overflowing inputs.
pub fn decode_u32_lenient(buf: &[u8]) -> Result<(u32, usize), VarintError> {
    decode_u32_inner(buf, false)
}

fn decode_i64_inner(buf: &[u8], strict: bool) -> Result<(i64, usize), VarintError> {
    if buf.is_empty() {
        return Err(VarintError::Empty);
    }

    let mut result: u64 = 0;
    for (i, &byte) in buf.iter().enumerate() {
        if i == MAX_ENCODED_LEN_I64 - 1 {
            let value = match byte {
                0x00 => result as i64,
                0x7f => (result | (1u64 << 63)) as i64,
                _ => return Err(VarintError::Overflow),
            };
            if strict && encoded_len_i64(value) != MAX_ENCODED_LEN_I64 {
                return Err(VarintError::NonCanonical);
            }
            return Ok((value, MAX_ENCODED_LEN_I64));
        }

        let shift = i * 7;
        result |= u64::from(byte & 0x7f) << shift;
        if (byte & 0x80) == 0 {
            let next_shift = shift + 7;
            if (byte & 0x40) != 0 {
                result |= !0u64 << next_shift;
            }
            let value = result as i64;
            let consumed = i + 1;
            if strict && encoded_len_i64(value) != consumed {
                return Err(VarintError::NonCanonical);
            }
            return Ok((value, consumed));
        }
    }

    Err(VarintError::Truncated)
}

/// Decodes a canonical signed LEB128 `i64` (sign-extended) from the start of `buf`, returning
/// `(value, bytes_consumed)`.
///
/// Rejects empty buffers, truncated sequences, values exceeding 64-bit signed range or 10 bytes,
/// and non-canonical encodings.
pub fn decode_i64(buf: &[u8]) -> Result<(i64, usize), VarintError> {
    decode_i64_inner(buf, true)
}

/// Decodes a signed LEB128 `i64` (sign-extended) from the start of `buf`, accepting
/// non-canonical encodings up to 10 bytes while still rejecting empty, truncated, and
/// overflowing inputs.
pub fn decode_i64_lenient(buf: &[u8]) -> Result<(i64, usize), VarintError> {
    decode_i64_inner(buf, false)
}

fn decode_i32_inner(buf: &[u8], strict: bool) -> Result<(i32, usize), VarintError> {
    if buf.is_empty() {
        return Err(VarintError::Empty);
    }

    let mut result: u32 = 0;
    for (i, &byte) in buf.iter().enumerate() {
        if i == MAX_ENCODED_LEN_I32 - 1 {
            // For a 32-bit signed varint, byte 4 supplies bits 28..31 (4 bits).
            // Bits 4..6 must match bit 3 (sign extension) and bit 7 must be 0.
            let sign_bits = byte & 0xf8;
            if sign_bits != 0x00 && sign_bits != 0x78 {
                return Err(VarintError::Overflow);
            }
            result |= u32::from(byte & 0x0f) << 28;
            let value = result as i32;
            if strict && encoded_len_i32(value) != MAX_ENCODED_LEN_I32 {
                return Err(VarintError::NonCanonical);
            }
            return Ok((value, MAX_ENCODED_LEN_I32));
        }

        let shift = i * 7;
        result |= u32::from(byte & 0x7f) << shift;
        if (byte & 0x80) == 0 {
            let next_shift = shift + 7;
            if (byte & 0x40) != 0 {
                result |= !0u32 << next_shift;
            }
            let value = result as i32;
            let consumed = i + 1;
            if strict && encoded_len_i32(value) != consumed {
                return Err(VarintError::NonCanonical);
            }
            return Ok((value, consumed));
        }
    }

    Err(VarintError::Truncated)
}

/// Decodes a canonical signed LEB128 `i32` (sign-extended) from the start of `buf`, returning
/// `(value, bytes_consumed)`.
///
/// Rejects values outside `i32::MIN..=i32::MAX` or exceeding 5 bytes with
/// [`VarintError::Overflow`], and rejects non-canonical encodings with
/// [`VarintError::NonCanonical`].
pub fn decode_i32(buf: &[u8]) -> Result<(i32, usize), VarintError> {
    decode_i32_inner(buf, true)
}

/// Decodes a signed LEB128 `i32` (sign-extended) from the start of `buf`, accepting
/// non-canonical encodings up to 5 bytes while still rejecting empty, truncated, and
/// overflowing inputs.
pub fn decode_i32_lenient(buf: &[u8]) -> Result<(i32, usize), VarintError> {
    decode_i32_inner(buf, false)
}

type DecoderFn<T> = fn(&[u8]) -> Result<(T, usize), VarintError>;

/// Sequential varint reader over a byte slice that tracks the current byte offset and reports
/// that offset in any [`VarintReadError`].
///
/// On error, the reader's position is left unchanged at the start of the failing varint.
#[derive(Clone, Copy, Debug)]
pub struct VarintReader<'a> {
    buf: &'a [u8],
    offset: usize,
}

impl<'a> VarintReader<'a> {
    /// Creates a new reader positioned at byte offset `0` of `buf`.
    #[must_use]
    pub const fn new(buf: &'a [u8]) -> Self {
        Self { buf, offset: 0 }
    }

    /// Returns the unread portion of the underlying slice.
    #[must_use]
    pub fn remaining(&self) -> &'a [u8] {
        &self.buf[self.offset..]
    }

    /// Returns the current byte offset from the beginning of the underlying slice.
    #[must_use]
    pub const fn offset(&self) -> usize {
        self.offset
    }

    /// Returns `true` if no unread bytes remain.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.offset >= self.buf.len()
    }

    /// Decodes and advances past the next canonical unsigned `u64` varint.
    pub fn next_u64(&mut self) -> Result<u64, VarintReadError> {
        self.read_with(decode_u64)
    }

    /// Decodes and advances past the next unsigned `u64` varint in lenient mode.
    pub fn next_u64_lenient(&mut self) -> Result<u64, VarintReadError> {
        self.read_with(decode_u64_lenient)
    }

    /// Decodes and advances past the next canonical signed `i64` varint.
    pub fn next_i64(&mut self) -> Result<i64, VarintReadError> {
        self.read_with(decode_i64)
    }

    /// Decodes and advances past the next signed `i64` varint in lenient mode.
    pub fn next_i64_lenient(&mut self) -> Result<i64, VarintReadError> {
        self.read_with(decode_i64_lenient)
    }

    /// Decodes and advances past the next canonical unsigned `u32` varint.
    pub fn next_u32(&mut self) -> Result<u32, VarintReadError> {
        self.read_with(decode_u32)
    }

    /// Decodes and advances past the next unsigned `u32` varint in lenient mode.
    pub fn next_u32_lenient(&mut self) -> Result<u32, VarintReadError> {
        self.read_with(decode_u32_lenient)
    }

    /// Decodes and advances past the next canonical signed `i32` varint.
    pub fn next_i32(&mut self) -> Result<i32, VarintReadError> {
        self.read_with(decode_i32)
    }

    /// Decodes and advances past the next signed `i32` varint in lenient mode.
    pub fn next_i32_lenient(&mut self) -> Result<i32, VarintReadError> {
        self.read_with(decode_i32_lenient)
    }

    fn read_with<T>(&mut self, decoder: DecoderFn<T>) -> Result<T, VarintReadError> {
        let start = self.offset;
        match decoder(&self.buf[start..]) {
            Ok((value, consumed)) => {
                self.offset = start + consumed;
                Ok(value)
            }
            Err(kind) => Err(VarintReadError {
                offset: start,
                kind,
            }),
        }
    }
}
