//! Validated AOV / render-pass channel layout planner with deterministic
//! interleaved packing.
//!
//! [`AovLayout::plan`] turns a list of [`AovSpec`]s into a per-pixel interleaved
//! byte layout:
//!
//! * names match `[A-Za-z][A-Za-z0-9_.]*` (AOV and channel names alike);
//! * `beauty` (if present) comes first, the remaining AOVs are sorted by name
//!   (byte-wise), and channels keep their declared order;
//! * each entry's byte offset is aligned to its channel type size, and the
//!   pixel stride is padded to a multiple of 4 bytes.
//!
//! The planned layout is independent of input order. Pixels are packed
//! little-endian: F32 bit-exact, F16 via round-to-nearest-even conversion
//! (pure std), U32 via saturating cast with NaN mapping to 0.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// Name of the AOV that is always placed first when present.
pub const BEAUTY: &str = "beauty";

/// Maximum number of channels a single AOV may declare.
pub const MAX_CHANNELS_PER_AOV: usize = 64;

/// Alignment (in bytes) of the whole pixel stride.
pub const STRIDE_ALIGN: usize = 4;

/// Storage type of every channel in one AOV.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ChannelType {
    /// IEEE 754 binary16.
    F16,
    /// IEEE 754 binary32.
    F32,
    /// Unsigned 32-bit integer (e.g. object / material ids).
    U32,
}

impl ChannelType {
    /// Size of one channel value in bytes (also its alignment).
    #[must_use]
    pub const fn size_bytes(self) -> usize {
        match self {
            Self::F16 => 2,
            Self::F32 | Self::U32 => 4,
        }
    }
}

/// Requested AOV: a name, its ordered channel names and their storage type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AovSpec {
    pub name: String,
    pub channels: Vec<String>,
    pub ty: ChannelType,
}

impl AovSpec {
    /// Convenience constructor.
    pub fn new(name: impl Into<String>, channels: &[&str], ty: ChannelType) -> Self {
        Self {
            name: name.into(),
            channels: channels.iter().map(|c| (*c).to_owned()).collect(),
            ty,
        }
    }
}

/// One planned AOV inside a pixel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AovEntry {
    pub name: String,
    pub channel_names: Vec<String>,
    pub ty: ChannelType,
    /// Byte offset of the first channel within a pixel.
    pub byte_offset: usize,
    /// `channel_names.len() * ty.size_bytes()`.
    pub byte_len: usize,
}

/// Planned interleaved pixel layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AovLayout {
    pub entries: Vec<AovEntry>,
    pub pixel_stride_bytes: usize,
}

/// Layout planning / packing failures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AovError {
    /// No AOVs were requested.
    Empty,
    /// An AOV or channel name is the empty string.
    EmptyName,
    /// An AOV or channel name does not match `[A-Za-z][A-Za-z0-9_.]*`.
    InvalidName(String),
    /// Two AOVs share a name.
    DuplicateAov(String),
    /// `(aov, channel)`: a channel name is repeated within one AOV.
    DuplicateChannel(String, String),
    /// The AOV declares zero channels.
    NoChannels(String),
    /// The AOV declares more than [`MAX_CHANNELS_PER_AOV`] channels.
    TooManyChannels(String),
    /// Offset, stride or buffer size arithmetic overflowed `usize`.
    Overflow,
    /// A byte buffer, value vector or value set does not match the layout
    /// (wrong length, wrong channel count, missing AOV, or zero image size).
    BufferSizeMismatch,
    /// The named AOV (or `aov/channel` pair) is not part of the layout.
    UnknownAov(String),
}

impl fmt::Display for AovError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "no AOVs requested"),
            Self::EmptyName => write!(f, "empty AOV or channel name"),
            Self::InvalidName(n) => write!(f, "invalid AOV or channel name `{n}`"),
            Self::DuplicateAov(n) => write!(f, "duplicate AOV `{n}`"),
            Self::DuplicateChannel(a, c) => write!(f, "duplicate channel `{c}` in AOV `{a}`"),
            Self::NoChannels(n) => write!(f, "AOV `{n}` has no channels"),
            Self::TooManyChannels(n) => {
                write!(f, "AOV `{n}` has more than {MAX_CHANNELS_PER_AOV} channels")
            }
            Self::Overflow => write!(f, "AOV layout size arithmetic overflowed"),
            Self::BufferSizeMismatch => write!(f, "buffer or values do not match the AOV layout"),
            Self::UnknownAov(n) => write!(f, "unknown AOV `{n}`"),
        }
    }
}

impl std::error::Error for AovError {}

fn validate_name(name: &str) -> Result<(), AovError> {
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return Err(AovError::EmptyName);
    };
    let ok = first.is_ascii_alphabetic()
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.');
    if ok {
        Ok(())
    } else {
        Err(AovError::InvalidName(name.to_owned()))
    }
}

fn align_up(value: usize, align: usize) -> Result<usize, AovError> {
    // `align` is always a non-zero power of two here (2 or 4).
    let mask = align - 1;
    value
        .checked_add(mask)
        .map(|v| v & !mask)
        .ok_or(AovError::Overflow)
}

fn order_key(name: &str) -> (bool, &str) {
    (name != BEAUTY, name)
}

impl AovLayout {
    /// Validates `specs` and plans a deterministic interleaved layout.
    ///
    /// Specs are ordered (beauty first, then by name) *before* validation, so
    /// the reported error is the same for every permutation of the input.
    pub fn plan(specs: &[AovSpec]) -> Result<Self, AovError> {
        if specs.is_empty() {
            return Err(AovError::Empty);
        }
        let mut ordered: Vec<&AovSpec> = specs.iter().collect();
        ordered.sort_by(|a, b| order_key(&a.name).cmp(&order_key(&b.name)));

        let mut entries = Vec::with_capacity(ordered.len());
        let mut cursor = 0usize;
        let mut prev_name: Option<&str> = None;
        for spec in ordered {
            validate_name(&spec.name)?;
            if prev_name == Some(spec.name.as_str()) {
                return Err(AovError::DuplicateAov(spec.name.clone()));
            }
            prev_name = Some(spec.name.as_str());

            if spec.channels.is_empty() {
                return Err(AovError::NoChannels(spec.name.clone()));
            }
            if spec.channels.len() > MAX_CHANNELS_PER_AOV {
                return Err(AovError::TooManyChannels(spec.name.clone()));
            }
            let mut seen = BTreeSet::new();
            for channel in &spec.channels {
                validate_name(channel)?;
                if !seen.insert(channel.as_str()) {
                    return Err(AovError::DuplicateChannel(
                        spec.name.clone(),
                        channel.clone(),
                    ));
                }
            }

            let size = spec.ty.size_bytes();
            let byte_offset = align_up(cursor, size)?;
            let byte_len = spec
                .channels
                .len()
                .checked_mul(size)
                .ok_or(AovError::Overflow)?;
            cursor = byte_offset
                .checked_add(byte_len)
                .ok_or(AovError::Overflow)?;
            entries.push(AovEntry {
                name: spec.name.clone(),
                channel_names: spec.channels.clone(),
                ty: spec.ty,
                byte_offset,
                byte_len,
            });
        }
        let pixel_stride_bytes = align_up(cursor, STRIDE_ALIGN)?;
        Ok(Self {
            entries,
            pixel_stride_bytes,
        })
    }

    /// Looks up an entry by AOV name.
    #[must_use]
    pub fn entry(&self, aov: &str) -> Option<&AovEntry> {
        self.entries.iter().find(|e| e.name == aov)
    }

    /// Total bytes for a `width x height` image with checked multiplication.
    ///
    /// Zero dimensions are rejected with [`AovError::BufferSizeMismatch`].
    pub fn buffer_len(&self, width: usize, height: usize) -> Result<usize, AovError> {
        if width == 0 || height == 0 || self.pixel_stride_bytes == 0 {
            return Err(AovError::BufferSizeMismatch);
        }
        width
            .checked_mul(height)
            .and_then(|px| px.checked_mul(self.pixel_stride_bytes))
            .ok_or(AovError::Overflow)
    }

    /// Byte offset of `channel` of `aov` within one pixel.
    ///
    /// An unknown channel of a known AOV reports `UnknownAov("aov/channel")`.
    pub fn channel_offset(&self, aov: &str, channel: &str) -> Result<usize, AovError> {
        let entry = self
            .entry(aov)
            .ok_or_else(|| AovError::UnknownAov(aov.to_owned()))?;
        let index = entry
            .channel_names
            .iter()
            .position(|c| c == channel)
            .ok_or_else(|| AovError::UnknownAov(format!("{aov}/{channel}")))?;
        index
            .checked_mul(entry.ty.size_bytes())
            .and_then(|rel| rel.checked_add(entry.byte_offset))
            .ok_or(AovError::Overflow)
    }

    /// Checks that `entry` lies inside a pixel of `stride` bytes; returns its byte range end.
    fn entry_end(&self, entry: &AovEntry) -> Result<usize, AovError> {
        let expected_len = entry
            .channel_names
            .len()
            .checked_mul(entry.ty.size_bytes())
            .ok_or(AovError::Overflow)?;
        let end = entry
            .byte_offset
            .checked_add(expected_len)
            .ok_or(AovError::Overflow)?;
        if expected_len != entry.byte_len || end > self.pixel_stride_bytes {
            return Err(AovError::BufferSizeMismatch);
        }
        Ok(end)
    }

    /// Packs one pixel into `out` (exactly `pixel_stride_bytes` long).
    ///
    /// `values` must contain every AOV of the layout with exactly its channel
    /// count, and no other keys. Everything is validated before `out` is
    /// written; padding bytes are zeroed.
    pub fn pack_pixel_f32(
        &self,
        values: &BTreeMap<String, Vec<f32>>,
        out: &mut [u8],
    ) -> Result<(), AovError> {
        if out.len() != self.pixel_stride_bytes {
            return Err(AovError::BufferSizeMismatch);
        }
        if let Some(unknown) = values.keys().find(|k| self.entry(k).is_none()) {
            return Err(AovError::UnknownAov(unknown.clone()));
        }
        let mut plan = Vec::with_capacity(self.entries.len());
        for entry in &self.entries {
            let vals = values
                .get(&entry.name)
                .ok_or(AovError::BufferSizeMismatch)?;
            if vals.len() != entry.channel_names.len() {
                return Err(AovError::BufferSizeMismatch);
            }
            self.entry_end(entry)?;
            plan.push((entry, vals));
        }

        out.fill(0);
        for (entry, vals) in plan {
            let size = entry.ty.size_bytes();
            let dst = out
                .get_mut(entry.byte_offset..entry.byte_offset + entry.byte_len)
                .ok_or(AovError::BufferSizeMismatch)?;
            for (chunk, &v) in dst.chunks_exact_mut(size).zip(vals) {
                match entry.ty {
                    ChannelType::F32 => chunk.copy_from_slice(&v.to_bits().to_le_bytes()),
                    ChannelType::F16 => chunk.copy_from_slice(&f32_to_f16_bits(v).to_le_bytes()),
                    ChannelType::U32 => {
                        chunk.copy_from_slice(&f32_to_u32_saturating(v).to_le_bytes())
                    }
                }
            }
        }
        Ok(())
    }

    /// Unpacks one pixel (exactly `pixel_stride_bytes` long) into per-AOV values.
    pub fn unpack_pixel_f32(&self, bytes: &[u8]) -> Result<BTreeMap<String, Vec<f32>>, AovError> {
        if bytes.len() != self.pixel_stride_bytes {
            return Err(AovError::BufferSizeMismatch);
        }
        let mut result = BTreeMap::new();
        for entry in &self.entries {
            let end = self.entry_end(entry)?;
            let src = bytes
                .get(entry.byte_offset..end)
                .ok_or(AovError::BufferSizeMismatch)?;
            let vals: Vec<f32> = match entry.ty {
                ChannelType::F32 => src
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|c| f32::from_bits(u32::from_le_bytes(*c)))
                    .collect(),
                ChannelType::F16 => src
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| f16_bits_to_f32(u16::from_le_bytes(*c)))
                    .collect(),
                ChannelType::U32 => src
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|c| u32::from_le_bytes(*c) as f32)
                    .collect(),
            };
            if result.insert(entry.name.clone(), vals).is_some() {
                return Err(AovError::DuplicateAov(entry.name.clone()));
            }
        }
        Ok(result)
    }
}

/// Converts `f32` to IEEE binary16 bits with round-to-nearest-even.
///
/// Overflow gives ±infinity, NaN gives a quiet NaN (sign kept, payload top
/// bits kept), and values below half the smallest subnormal flush to ±0.
#[must_use]
pub fn f32_to_f16_bits(value: f32) -> u16 {
    let x = value.to_bits();
    let sign = ((x >> 16) & 0x8000) as u16;
    let exp = ((x >> 23) & 0xff) as i32;
    let mant = x & 0x007f_ffff;

    if exp == 0xff {
        if mant == 0 {
            return sign | 0x7c00;
        }
        return sign | 0x7e00 | ((mant >> 13) as u16 & 0x03ff);
    }

    // Re-biased half exponent.
    let e = exp - 127 + 15;
    if e >= 0x1f {
        return sign | 0x7c00;
    }
    if e <= 0 {
        // Subnormal (or zero) half. Values below 2^-25 round to zero.
        if e < -10 {
            return sign;
        }
        let m = mant | 0x0080_0000;
        let shift = (14 - e) as u32; // 14..=24
        let q = m >> shift;
        let rem = m & ((1u32 << shift) - 1);
        let half = 1u32 << (shift - 1);
        let rounded = if rem > half || (rem == half && (q & 1) == 1) {
            q + 1
        } else {
            q
        };
        // A carry into bit 10 correctly yields the smallest normal half.
        return sign | rounded as u16;
    }

    let base = ((e as u32) << 10) | (mant >> 13);
    let rem = mant & 0x1fff;
    let rounded = if rem > 0x1000 || (rem == 0x1000 && (base & 1) == 1) {
        base + 1
    } else {
        base
    };
    // A carry may roll the mantissa into the exponent (up to 0x7c00 = inf).
    sign | rounded as u16
}

/// Converts IEEE binary16 bits to `f32` exactly.
#[must_use]
pub fn f16_bits_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits & 0x8000) << 16;
    let exp = u32::from((bits >> 10) & 0x1f);
    let mant = u32::from(bits & 0x03ff);
    let magnitude = match exp {
        0 => {
            // Zero or subnormal: mant * 2^-24, exact in f32.
            let v = mant as f32 * (1.0 / 16_777_216.0);
            v.to_bits()
        }
        0x1f => 0x7f80_0000 | (mant << 13),
        _ => ((exp + 112) << 23) | (mant << 13),
    };
    f32::from_bits(sign | magnitude)
}

/// Saturating `f32 -> u32` (truncating toward zero); NaN gives 0.
#[must_use]
pub fn f32_to_u32_saturating(value: f32) -> u32 {
    // `as` saturates out-of-range values and maps NaN to 0.
    value as u32
}
