//! Self-contained MessagePack encoder and decoder.
//!
//! [`MpValue`] is a module-local value tree that mirrors the MessagePack type system. It is
//! intentionally independent of the crate's [`crate::value`] module.
//!
//! # Encoding
//!
//! [`encode`] always picks the smallest wire format for integers, strings, binaries, arrays,
//! maps and extensions. Floats keep their declared width: [`MpValue::F32`] is written as
//! `float 32` and [`MpValue::F64`] as `float 64`, bit for bit (NaN payloads and `-0.0`
//! included). All multi-byte fields are big-endian.
//!
//! # Integer normalisation
//!
//! MessagePack has a single integer family, so a non-negative [`MpValue::Int`] is encoded with
//! the unsigned formats (positive fixint or `uint 8..64`) and decodes as [`MpValue::UInt`].
//! Negative integers decode as [`MpValue::Int`]. The decoder applies the same rule to
//! non-canonical input (for example `int 8` holding `5` decodes as `UInt(5)`), so every decoded
//! value is already normalised. The roundtrip invariant is therefore
//! `decode(&encode(v)) == Ok(v.normalized())`, which is `Ok(v)` whenever `v` contains no
//! non-negative `Int`.
//!
//! # Decoding
//!
//! The decoder is fail-closed and never panics on arbitrary input. Every declared length is
//! checked against [`DecodeLimits::max_len`] and against the remaining input before anything is
//! allocated, and container nesting is bounded by [`DecodeLimits::max_depth`].

use std::fmt;

/// A MessagePack value.
///
/// Equality compares floats by their bit patterns, so `F64(f64::NAN) == F64(f64::NAN)` and
/// `F32(0.0) != F32(-0.0)`. This makes equality reflexive and lets roundtrip checks be exact.
/// `Int` and `UInt` are distinct variants for equality; see [`MpValue::normalized`].
#[derive(Clone, Debug)]
pub enum MpValue {
    /// `nil`.
    Nil,
    /// `true` or `false`.
    Bool(bool),
    /// Signed integer. Non-negative values are encoded with the unsigned formats.
    Int(i64),
    /// Unsigned integer.
    UInt(u64),
    /// 32-bit IEEE 754 float.
    F32(f32),
    /// 64-bit IEEE 754 float.
    F64(f64),
    /// UTF-8 string.
    Str(String),
    /// Raw binary.
    Bin(Vec<u8>),
    /// Ordered array.
    Array(Vec<MpValue>),
    /// Map with entry order preserved exactly as encoded.
    Map(Vec<(MpValue, MpValue)>),
    /// Extension value: application type tag and payload.
    Ext(i8, Vec<u8>),
}

impl PartialEq for MpValue {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Nil, Self::Nil) => true,
            (Self::Bool(a), Self::Bool(b)) => a == b,
            (Self::Int(a), Self::Int(b)) => a == b,
            (Self::UInt(a), Self::UInt(b)) => a == b,
            (Self::F32(a), Self::F32(b)) => a.to_bits() == b.to_bits(),
            (Self::F64(a), Self::F64(b)) => a.to_bits() == b.to_bits(),
            (Self::Str(a), Self::Str(b)) => a == b,
            (Self::Bin(a), Self::Bin(b)) => a == b,
            (Self::Array(a), Self::Array(b)) => a == b,
            (Self::Map(a), Self::Map(b)) => a == b,
            (Self::Ext(ta, a), Self::Ext(tb, b)) => ta == tb && a == b,
            _ => false,
        }
    }
}

impl Eq for MpValue {}

impl MpValue {
    /// Returns a copy with every non-negative [`MpValue::Int`] replaced by the equal
    /// [`MpValue::UInt`], recursively. This is exactly the form [`decode`] produces.
    #[must_use]
    pub fn normalized(&self) -> Self {
        match self {
            Self::Int(n) => match u64::try_from(*n) {
                Ok(u) => Self::UInt(u),
                Err(_) => Self::Int(*n),
            },
            Self::Array(items) => Self::Array(items.iter().map(Self::normalized).collect()),
            Self::Map(entries) => Self::Map(
                entries
                    .iter()
                    .map(|(k, v)| (k.normalized(), v.normalized()))
                    .collect(),
            ),
            other => other.clone(),
        }
    }
}

/// Failure returned by the MessagePack encoder or decoder.
///
/// `pos` fields are byte offsets into the decoded buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MpError {
    /// Input ended early; `pos` is the offset where the missing header field or payload starts.
    UnexpectedEof {
        /// Offset at which more bytes were required.
        pos: usize,
    },
    /// A `str` payload is not valid UTF-8; `pos` is the offset of the first invalid byte.
    InvalidUtf8 {
        /// Offset of the first invalid byte.
        pos: usize,
    },
    /// The reserved, never-used marker byte `0xC1` was found at `pos`.
    ReservedByte {
        /// Offset of the `0xC1` byte.
        pos: usize,
    },
    /// [`decode`] found bytes after the first complete value; `pos` is the first extra byte.
    TrailingBytes {
        /// Offset of the first unconsumed byte.
        pos: usize,
    },
    /// Container nesting exceeded [`DecodeLimits::max_depth`].
    DepthExceeded,
    /// A declared length exceeded [`DecodeLimits::max_len`], or a value is too long to encode
    /// (more than `u32::MAX` bytes or elements).
    LengthTooLarge,
}

impl fmt::Display for MpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedEof { pos } => write!(f, "unexpected end of input at byte {pos}"),
            Self::InvalidUtf8 { pos } => write!(f, "invalid UTF-8 in string at byte {pos}"),
            Self::ReservedByte { pos } => write!(f, "reserved marker byte 0xc1 at byte {pos}"),
            Self::TrailingBytes { pos } => write!(f, "trailing bytes after value at byte {pos}"),
            Self::DepthExceeded => f.write_str("maximum nesting depth exceeded"),
            Self::LengthTooLarge => f.write_str("declared length exceeds limit"),
        }
    }
}

impl std::error::Error for MpError {}

/// Resource limits applied while decoding untrusted input.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DecodeLimits {
    /// Maximum container nesting. Top-level scalars have depth 0; each array or map adds one.
    /// The decoder recurses once per level, so very large values trade safety for stack use.
    pub max_depth: usize,
    /// Maximum byte length of a `str`, `bin` or `ext` payload, and maximum element count of an
    /// array or map.
    pub max_len: usize,
}

impl DecodeLimits {
    /// Default limits: depth 128, length 64 MiB.
    pub const DEFAULT: Self = Self {
        max_depth: 128,
        max_len: 64 * 1024 * 1024,
    };
}

impl Default for DecodeLimits {
    fn default() -> Self {
        Self::DEFAULT
    }
}

// ---------------------------------------------------------------------------------------------
// Encoding
// ---------------------------------------------------------------------------------------------

/// Encodes `v` using the smallest wire format for every value.
///
/// # Panics
///
/// Panics if a string, binary or extension payload exceeds `u32::MAX` bytes, or an array or map
/// holds more than `u32::MAX` elements, since MessagePack cannot represent them. Use
/// [`try_encode`] to get [`MpError::LengthTooLarge`] instead.
#[must_use]
pub fn encode(v: &MpValue) -> Vec<u8> {
    match try_encode(v) {
        Ok(bytes) => bytes,
        Err(err) => panic!("msgpack encode: {err}"),
    }
}

/// Encodes `v`, returning [`MpError::LengthTooLarge`] for lengths MessagePack cannot represent.
///
/// # Errors
///
/// Returns [`MpError::LengthTooLarge`] if any payload exceeds `u32::MAX` bytes or any container
/// exceeds `u32::MAX` elements.
pub fn try_encode(v: &MpValue) -> Result<Vec<u8>, MpError> {
    let mut out = Vec::new();
    encode_into(v, &mut out)?;
    Ok(out)
}

fn encode_into(v: &MpValue, out: &mut Vec<u8>) -> Result<(), MpError> {
    match v {
        MpValue::Nil => out.push(0xc0),
        MpValue::Bool(false) => out.push(0xc2),
        MpValue::Bool(true) => out.push(0xc3),
        MpValue::UInt(u) => encode_uint(*u, out),
        MpValue::Int(i) => encode_int(*i, out),
        MpValue::F32(f) => {
            out.push(0xca);
            out.extend_from_slice(&f.to_bits().to_be_bytes());
        }
        MpValue::F64(f) => {
            out.push(0xcb);
            out.extend_from_slice(&f.to_bits().to_be_bytes());
        }
        MpValue::Str(s) => {
            let len = len_u32(s.len())?;
            if len <= 31 {
                out.push(0xa0 | low_byte(len));
            } else {
                write_len_header(len, [0xd9, 0xda, 0xdb], out);
            }
            out.extend_from_slice(s.as_bytes());
        }
        MpValue::Bin(b) => {
            write_len_header(len_u32(b.len())?, [0xc4, 0xc5, 0xc6], out);
            out.extend_from_slice(b);
        }
        MpValue::Array(items) => {
            let len = len_u32(items.len())?;
            if len <= 15 {
                out.push(0x90 | low_byte(len));
            } else {
                write_len_header16(len, [0xdc, 0xdd], out);
            }
            for item in items {
                encode_into(item, out)?;
            }
        }
        MpValue::Map(entries) => {
            let len = len_u32(entries.len())?;
            if len <= 15 {
                out.push(0x80 | low_byte(len));
            } else {
                write_len_header16(len, [0xde, 0xdf], out);
            }
            for (k, val) in entries {
                encode_into(k, out)?;
                encode_into(val, out)?;
            }
        }
        MpValue::Ext(ty, data) => {
            let len = len_u32(data.len())?;
            match len {
                1 => out.push(0xd4),
                2 => out.push(0xd5),
                4 => out.push(0xd6),
                8 => out.push(0xd7),
                16 => out.push(0xd8),
                _ => write_len_header(len, [0xc7, 0xc8, 0xc9], out),
            }
            out.extend_from_slice(&ty.to_be_bytes());
            out.extend_from_slice(data);
        }
    }
    Ok(())
}

fn len_u32(len: usize) -> Result<u32, MpError> {
    u32::try_from(len).map_err(|_| MpError::LengthTooLarge)
}

/// Low byte of a value already known to fit; used for fix-format markers.
fn low_byte(v: u32) -> u8 {
    v.to_be_bytes()[3]
}

/// Writes an 8/16/32-bit length header using the given markers.
fn write_len_header(len: u32, markers: [u8; 3], out: &mut Vec<u8>) {
    if let Ok(l) = u8::try_from(len) {
        out.push(markers[0]);
        out.push(l);
    } else {
        write_len_header16(len, [markers[1], markers[2]], out);
    }
}

/// Writes a 16/32-bit length header using the given markers.
fn write_len_header16(len: u32, markers: [u8; 2], out: &mut Vec<u8>) {
    if let Ok(l) = u16::try_from(len) {
        out.push(markers[0]);
        out.extend_from_slice(&l.to_be_bytes());
    } else {
        out.push(markers[1]);
        out.extend_from_slice(&len.to_be_bytes());
    }
}

fn encode_uint(u: u64, out: &mut Vec<u8>) {
    if u <= 0x7f {
        out.push(u.to_be_bytes()[7]);
    } else if let Ok(v) = u8::try_from(u) {
        out.push(0xcc);
        out.push(v);
    } else if let Ok(v) = u16::try_from(u) {
        out.push(0xcd);
        out.extend_from_slice(&v.to_be_bytes());
    } else if let Ok(v) = u32::try_from(u) {
        out.push(0xce);
        out.extend_from_slice(&v.to_be_bytes());
    } else {
        out.push(0xcf);
        out.extend_from_slice(&u.to_be_bytes());
    }
}

fn encode_int(i: i64, out: &mut Vec<u8>) {
    if let Ok(u) = u64::try_from(i) {
        encode_uint(u, out);
    } else if i >= -32 {
        // Negative fixint: the two's-complement byte 0xe0..=0xff.
        out.extend_from_slice(&i.to_be_bytes()[7..]);
    } else if let Ok(v) = i8::try_from(i) {
        out.push(0xd0);
        out.extend_from_slice(&v.to_be_bytes());
    } else if let Ok(v) = i16::try_from(i) {
        out.push(0xd1);
        out.extend_from_slice(&v.to_be_bytes());
    } else if let Ok(v) = i32::try_from(i) {
        out.push(0xd2);
        out.extend_from_slice(&v.to_be_bytes());
    } else {
        out.push(0xd3);
        out.extend_from_slice(&i.to_be_bytes());
    }
}

// ---------------------------------------------------------------------------------------------
// Decoding
// ---------------------------------------------------------------------------------------------

/// Decodes exactly one value occupying the whole buffer, with [`DecodeLimits::DEFAULT`].
///
/// # Errors
///
/// Returns [`MpError::TrailingBytes`] if bytes remain after the value, or any decode error.
pub fn decode(bytes: &[u8]) -> Result<MpValue, MpError> {
    decode_with_limits(bytes, DecodeLimits::DEFAULT)
}

/// Decodes exactly one value occupying the whole buffer, with explicit limits.
///
/// # Errors
///
/// Returns [`MpError::TrailingBytes`] if bytes remain after the value, or any decode error.
pub fn decode_with_limits(bytes: &[u8], limits: DecodeLimits) -> Result<MpValue, MpError> {
    let (value, used) = decode_prefix_with_limits(bytes, limits)?;
    if used == bytes.len() {
        Ok(value)
    } else {
        Err(MpError::TrailingBytes { pos: used })
    }
}

/// Decodes the first value in `bytes` with [`DecodeLimits::DEFAULT`] and returns it together
/// with the number of bytes it occupied. Bytes after the value are ignored.
///
/// # Errors
///
/// Returns any decode error encountered within the first value.
pub fn decode_prefix(bytes: &[u8]) -> Result<(MpValue, usize), MpError> {
    decode_prefix_with_limits(bytes, DecodeLimits::DEFAULT)
}

/// Decodes the first value in `bytes` with explicit limits and returns it together with the
/// number of bytes it occupied.
///
/// # Errors
///
/// Returns any decode error encountered within the first value.
pub fn decode_prefix_with_limits(
    bytes: &[u8],
    limits: DecodeLimits,
) -> Result<(MpValue, usize), MpError> {
    let mut reader = Reader {
        bytes,
        pos: 0,
        limits,
    };
    let value = reader.value(0)?;
    Ok((value, reader.pos))
}

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
    limits: DecodeLimits,
}

impl<'a> Reader<'a> {
    fn remaining(&self) -> usize {
        self.bytes.len() - self.pos
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], MpError> {
        let eof = MpError::UnexpectedEof { pos: self.pos };
        let end = self.pos.checked_add(n).ok_or(eof)?;
        let slice = self.bytes.get(self.pos..end).ok_or(eof)?;
        self.pos = end;
        Ok(slice)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], MpError> {
        let mut out = [0u8; N];
        out.copy_from_slice(self.take(N)?);
        Ok(out)
    }

    fn u8(&mut self) -> Result<u8, MpError> {
        Ok(self.array::<1>()?[0])
    }

    fn u16(&mut self) -> Result<u16, MpError> {
        Ok(u16::from_be_bytes(self.array()?))
    }

    fn u32(&mut self) -> Result<u32, MpError> {
        Ok(u32::from_be_bytes(self.array()?))
    }

    fn u64(&mut self) -> Result<u64, MpError> {
        Ok(u64::from_be_bytes(self.array()?))
    }

    /// Validates a declared payload byte length and returns it.
    fn payload_len(&self, len: u32) -> Result<usize, MpError> {
        let len = usize::try_from(len).map_err(|_| MpError::LengthTooLarge)?;
        if len > self.limits.max_len {
            return Err(MpError::LengthTooLarge);
        }
        if len > self.remaining() {
            return Err(MpError::UnexpectedEof { pos: self.pos });
        }
        Ok(len)
    }

    /// Validates a declared element count; each element needs at least `min_bytes` bytes.
    fn element_count(&self, count: u32, min_bytes: usize) -> Result<usize, MpError> {
        let count = usize::try_from(count).map_err(|_| MpError::LengthTooLarge)?;
        if count > self.limits.max_len {
            return Err(MpError::LengthTooLarge);
        }
        let needed = count
            .checked_mul(min_bytes)
            .ok_or(MpError::LengthTooLarge)?;
        if needed > self.remaining() {
            return Err(MpError::UnexpectedEof { pos: self.pos });
        }
        Ok(count)
    }

    fn value(&mut self, depth: usize) -> Result<MpValue, MpError> {
        let marker_pos = self.pos;
        let marker = self.u8()?;
        let value = match marker {
            0x00..=0x7f => MpValue::UInt(u64::from(marker)),
            0x80..=0x8f => self.map(u32::from(marker & 0x0f), depth)?,
            0x90..=0x9f => self.seq(u32::from(marker & 0x0f), depth)?,
            0xa0..=0xbf => self.str(u32::from(marker & 0x1f))?,
            0xc0 => MpValue::Nil,
            0xc1 => return Err(MpError::ReservedByte { pos: marker_pos }),
            0xc2 => MpValue::Bool(false),
            0xc3 => MpValue::Bool(true),
            0xc4 => {
                let len = self.u8()?;
                self.bin(u32::from(len))?
            }
            0xc5 => {
                let len = self.u16()?;
                self.bin(u32::from(len))?
            }
            0xc6 => {
                let len = self.u32()?;
                self.bin(len)?
            }
            0xc7 => {
                let len = self.u8()?;
                self.ext(u32::from(len))?
            }
            0xc8 => {
                let len = self.u16()?;
                self.ext(u32::from(len))?
            }
            0xc9 => {
                let len = self.u32()?;
                self.ext(len)?
            }
            0xca => MpValue::F32(f32::from_bits(self.u32()?)),
            0xcb => MpValue::F64(f64::from_bits(self.u64()?)),
            0xcc => MpValue::UInt(u64::from(self.u8()?)),
            0xcd => MpValue::UInt(u64::from(self.u16()?)),
            0xce => MpValue::UInt(u64::from(self.u32()?)),
            0xcf => MpValue::UInt(self.u64()?),
            0xd0 => signed(i64::from(i8::from_be_bytes(self.array()?))),
            0xd1 => signed(i64::from(i16::from_be_bytes(self.array()?))),
            0xd2 => signed(i64::from(i32::from_be_bytes(self.array()?))),
            0xd3 => signed(i64::from_be_bytes(self.array()?)),
            0xd4 => self.ext(1)?,
            0xd5 => self.ext(2)?,
            0xd6 => self.ext(4)?,
            0xd7 => self.ext(8)?,
            0xd8 => self.ext(16)?,
            0xd9 => {
                let len = self.u8()?;
                self.str(u32::from(len))?
            }
            0xda => {
                let len = self.u16()?;
                self.str(u32::from(len))?
            }
            0xdb => {
                let len = self.u32()?;
                self.str(len)?
            }
            0xdc => {
                let n = self.u16()?;
                self.seq(u32::from(n), depth)?
            }
            0xdd => {
                let n = self.u32()?;
                self.seq(n, depth)?
            }
            0xde => {
                let n = self.u16()?;
                self.map(u32::from(n), depth)?
            }
            0xdf => {
                let n = self.u32()?;
                self.map(n, depth)?
            }
            0xe0..=0xff => MpValue::Int(i64::from(i8::from_be_bytes([marker]))),
        };
        Ok(value)
    }

    fn enter(&self, depth: usize) -> Result<usize, MpError> {
        let next = depth + 1;
        if next > self.limits.max_depth {
            Err(MpError::DepthExceeded)
        } else {
            Ok(next)
        }
    }

    fn str(&mut self, len: u32) -> Result<MpValue, MpError> {
        let len = self.payload_len(len)?;
        let start = self.pos;
        let raw = self.take(len)?;
        match std::str::from_utf8(raw) {
            Ok(s) => Ok(MpValue::Str(s.to_owned())),
            Err(e) => Err(MpError::InvalidUtf8 {
                pos: start + e.valid_up_to(),
            }),
        }
    }

    fn bin(&mut self, len: u32) -> Result<MpValue, MpError> {
        let len = self.payload_len(len)?;
        Ok(MpValue::Bin(self.take(len)?.to_vec()))
    }

    fn ext(&mut self, len: u32) -> Result<MpValue, MpError> {
        let ty = i8::from_be_bytes(self.array()?);
        let len = self.payload_len(len)?;
        Ok(MpValue::Ext(ty, self.take(len)?.to_vec()))
    }

    fn seq(&mut self, count: u32, depth: usize) -> Result<MpValue, MpError> {
        let inner = self.enter(depth)?;
        let count = self.element_count(count, 1)?;
        let mut items = Vec::with_capacity(count);
        for _ in 0..count {
            items.push(self.value(inner)?);
        }
        Ok(MpValue::Array(items))
    }

    fn map(&mut self, count: u32, depth: usize) -> Result<MpValue, MpError> {
        let inner = self.enter(depth)?;
        let count = self.element_count(count, 2)?;
        let mut entries = Vec::with_capacity(count);
        for _ in 0..count {
            let key = self.value(inner)?;
            let val = self.value(inner)?;
            entries.push((key, val));
        }
        Ok(MpValue::Map(entries))
    }
}

/// Applies the integer normalisation rule to a value read from a signed format.
fn signed(i: i64) -> MpValue {
    match u64::try_from(i) {
        Ok(u) => MpValue::UInt(u),
        Err(_) => MpValue::Int(i),
    }
}
