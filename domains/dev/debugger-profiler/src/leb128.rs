//! DWARF LEB128 variable-length integer codec (DWARF 5 §7.6).
//!
//! Unsigned (ULEB128) and signed (SLEB128) values are stored seven bits per
//! byte, least significant group first; the high bit of each byte is set
//! when another byte follows. SLEB128 sign-extends from bit 6 of the last
//! byte.
//!
//! Encoding always writes the minimal form. Decoding accepts non-canonical
//! padded encodings (`0x80 0x00` is `0`) up to the 10 bytes a 64-bit value
//! can need, and fails closed on anything longer or on a 10th byte whose
//! payload does not fit in 64 bits. Decoding never panics.

use std::fmt;

/// Most bytes a 64-bit LEB128 value can occupy (`ceil(64 / 7)`).
pub const MAX_LEB128_LEN: usize = 10;

/// Errors from decoding LEB128 data.
///
/// `offset` is the byte offset, relative to the start of the decoded input
/// (or of the [`LebReader`]'s buffer), of the byte that was missing or bad.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Leb128Error {
    /// The input ended before the final (continuation-clear) byte.
    UnexpectedEof {
        /// Offset at which another byte was expected.
        offset: usize,
    },
    /// The encoding is longer than 10 bytes or its value does not fit in 64 bits.
    Overflow {
        /// Offset of the byte that overflowed.
        offset: usize,
    },
}

impl Leb128Error {
    /// Offset of the missing or offending byte.
    pub fn offset(&self) -> usize {
        match *self {
            Self::UnexpectedEof { offset } | Self::Overflow { offset } => offset,
        }
    }

    fn shifted(self, base: usize) -> Self {
        match self {
            Self::UnexpectedEof { offset } => Self::UnexpectedEof {
                offset: base.saturating_add(offset),
            },
            Self::Overflow { offset } => Self::Overflow {
                offset: base.saturating_add(offset),
            },
        }
    }
}

impl fmt::Display for Leb128Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedEof { offset } => {
                write!(f, "LEB128: unexpected end of input at offset {offset}")
            }
            Self::Overflow { offset } => {
                write!(f, "LEB128: value overflows 64 bits at offset {offset}")
            }
        }
    }
}

impl std::error::Error for Leb128Error {}

/// Appends the minimal ULEB128 encoding of `v` to `out`; returns the bytes written.
pub fn encode_uleb128(mut v: u64, out: &mut Vec<u8>) -> usize {
    let start = out.len();
    loop {
        let byte = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(byte);
            break;
        }
        out.push(byte | 0x80);
    }
    out.len() - start
}

/// Appends the minimal SLEB128 encoding of `v` to `out`; returns the bytes written.
pub fn encode_sleb128(mut v: i64, out: &mut Vec<u8>) -> usize {
    let start = out.len();
    loop {
        let byte = (v & 0x7f) as u8;
        v >>= 7; // arithmetic shift keeps the sign
        let sign_clear = byte & 0x40 == 0;
        if (v == 0 && sign_clear) || (v == -1 && !sign_clear) {
            out.push(byte);
            break;
        }
        out.push(byte | 0x80);
    }
    out.len() - start
}

/// Length in bytes of the minimal ULEB128 encoding of `v` (1..=10).
pub fn uleb128_len(v: u64) -> usize {
    let bits = (64 - v.leading_zeros() as usize).max(1);
    bits.div_ceil(7)
}

/// Length in bytes of the minimal SLEB128 encoding of `v` (1..=10).
pub fn sleb128_len(v: i64) -> usize {
    // Significant bits plus one sign bit.
    let magnitude_bits = if v < 0 {
        64 - v.leading_ones() as usize
    } else {
        64 - v.leading_zeros() as usize
    };
    (magnitude_bits + 1).div_ceil(7)
}

/// Decodes one ULEB128 value from the start of `bytes`.
///
/// Returns the value and the number of bytes consumed.
pub fn decode_uleb128(bytes: &[u8]) -> Result<(u64, usize), Leb128Error> {
    let mut value: u64 = 0;
    for i in 0..MAX_LEB128_LEN {
        let byte = *bytes
            .get(i)
            .ok_or(Leb128Error::UnexpectedEof { offset: i })?;
        if i == MAX_LEB128_LEN - 1 && byte > 0x01 {
            // Bit 63 is the only payload bit left; anything else (including a
            // continuation bit, i.e. an 11th byte) overflows.
            return Err(Leb128Error::Overflow { offset: i });
        }
        value |= u64::from(byte & 0x7f) << (7 * i);
        if byte & 0x80 == 0 {
            return Ok((value, i + 1));
        }
    }
    // Unreachable in practice: the 10th byte either ends or overflows above.
    Err(Leb128Error::Overflow {
        offset: MAX_LEB128_LEN,
    })
}

/// Decodes one SLEB128 value from the start of `bytes`.
///
/// Returns the value and the number of bytes consumed.
pub fn decode_sleb128(bytes: &[u8]) -> Result<(i64, usize), Leb128Error> {
    let mut value: i64 = 0;
    for i in 0..MAX_LEB128_LEN {
        let byte = *bytes
            .get(i)
            .ok_or(Leb128Error::UnexpectedEof { offset: i })?;
        let shift = 7 * i;
        if i == MAX_LEB128_LEN - 1 {
            // Bit 63 is the only payload bit left, and it must agree with the
            // sign bit (bit 6): 0x00 for non-negative, 0x7F for negative.
            return match byte {
                0x00 => Ok((value, MAX_LEB128_LEN)),
                0x7f => Ok((value | i64::MIN, MAX_LEB128_LEN)),
                _ => Err(Leb128Error::Overflow { offset: i }),
            };
        }
        value |= i64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            if byte & 0x40 != 0 {
                // shift + 7 <= 63 here, so the shift is in range.
                value |= -1i64 << (shift + 7);
            }
            return Ok((value, i + 1));
        }
    }
    Err(Leb128Error::Overflow {
        offset: MAX_LEB128_LEN,
    })
}

/// Forward cursor over a byte slice holding LEB128 and raw byte fields.
///
/// Error offsets are absolute within the reader's buffer. A failed read
/// leaves the position unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LebReader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> LebReader<'a> {
    /// Creates a reader positioned at the start of `bytes`.
    pub fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn rest(&self) -> &'a [u8] {
        self.bytes.get(self.pos..).unwrap_or(&[])
    }

    /// Reads one ULEB128 value.
    pub fn read_uleb(&mut self) -> Result<u64, Leb128Error> {
        let (v, n) = decode_uleb128(self.rest()).map_err(|e| e.shifted(self.pos))?;
        self.pos += n;
        Ok(v)
    }

    /// Reads one SLEB128 value.
    pub fn read_sleb(&mut self) -> Result<i64, Leb128Error> {
        let (v, n) = decode_sleb128(self.rest()).map_err(|e| e.shifted(self.pos))?;
        self.pos += n;
        Ok(v)
    }

    /// Reads one raw byte.
    pub fn read_u8(&mut self) -> Result<u8, Leb128Error> {
        let byte = *self
            .rest()
            .first()
            .ok_or(Leb128Error::UnexpectedEof { offset: self.pos })?;
        self.pos += 1;
        Ok(byte)
    }

    /// Current offset into the buffer.
    pub fn position(&self) -> usize {
        self.pos
    }

    /// Number of unread bytes.
    pub fn remaining(&self) -> usize {
        self.rest().len()
    }
}
