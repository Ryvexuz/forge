//! Bit-exact PCM sample format conversion between little-endian integer/float
//! encodings and `f32`, plus planar/interleaved reshaping and peak metering.
//!
//! Integer formats decode by dividing by `2^(N-1)` and encode by scaling by
//! `2^(N-1)`, rounding half away from zero and clamping to the format's range,
//! so `+1.0` maps to the maximum code and `-1.0` to the minimum. Every 16- and
//! 24-bit code survives a decode/encode round trip bit-exactly. All inputs are
//! validated; bad inputs return [`ConvertError`] and never panic.

use std::fmt;

/// Little-endian PCM sample encodings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SampleFormat {
    /// Signed 16-bit, 2 bytes per sample.
    I16,
    /// Signed 24-bit packed into 3 bytes per sample.
    I24Packed,
    /// Signed 24-bit in the low 24 bits of a 4-byte word. The upper byte is
    /// ignored on decode and written as sign extension on encode.
    I24In32,
    /// Signed 32-bit, 4 bytes per sample.
    I32,
    /// IEEE-754 binary32, 4 bytes per sample.
    F32,
}

/// How [`encode_from_f32`] treats finite samples outside `[-1.0, 1.0]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ClipPolicy {
    /// Clamp out-of-range samples to the format's range.
    Clamp,
    /// Fail with [`ConvertError::OutOfRange`] at the first out-of-range sample.
    Reject,
}

/// Errors returned by the conversion functions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConvertError {
    /// A channel count of zero, or no planes, was supplied.
    ZeroChannels,
    /// A buffer length is not a multiple of the sample or frame size.
    LengthNotMultiple,
    /// Planes passed to [`interleave`] have different lengths.
    BufferSizeMismatch,
    /// The sample at this index is NaN or infinite.
    NonFinite(usize),
    /// The sample at this index has magnitude above 1.0 under [`ClipPolicy::Reject`].
    OutOfRange(usize),
}

impl fmt::Display for ConvertError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroChannels => write!(f, "channel count must be at least one"),
            Self::LengthNotMultiple => {
                write!(
                    f,
                    "buffer length is not a multiple of the sample or frame size"
                )
            }
            Self::BufferSizeMismatch => write!(f, "channel planes have different lengths"),
            Self::NonFinite(i) => write!(f, "sample {i} is NaN or infinite"),
            Self::OutOfRange(i) => write!(f, "sample {i} is outside [-1.0, 1.0]"),
        }
    }
}

impl std::error::Error for ConvertError {}

/// Returns the encoded size in bytes of one sample of `fmt`.
pub const fn bytes_per_sample(fmt: SampleFormat) -> usize {
    match fmt {
        SampleFormat::I16 => 2,
        SampleFormat::I24Packed => 3,
        SampleFormat::I24In32 | SampleFormat::I32 | SampleFormat::F32 => 4,
    }
}

const I16_SCALE: f64 = 32_768.0;
const I24_SCALE: f64 = 8_388_608.0;
const I32_SCALE: f64 = 2_147_483_648.0;
// Exact IEEE-754 reciprocals of powers of two (`2^-15`, `2^-23`, `2^-31`):
// multiplying by `INV_*` is bit-identical to dividing by `*_SCALE`.
const INV_I16_SCALE: f64 = 1.0 / I16_SCALE;
const INV_I24_SCALE: f64 = 1.0 / I24_SCALE;
const INV_I32_SCALE: f64 = 1.0 / I32_SCALE;
const I24_MIN: i32 = -8_388_608;
const I24_MAX: i32 = 8_388_607;

/// Sign-extends the low 24 bits of `raw`.
#[inline(always)]
const fn sign_extend_24(raw: u32) -> i32 {
    ((raw << 8) as i32) >> 8
}

/// Decodes little-endian `bytes` of format `fmt` into `f32` samples.
///
/// Fails with [`ConvertError::LengthNotMultiple`] if the byte length is not a
/// multiple of [`bytes_per_sample`], and with [`ConvertError::NonFinite`] if an
/// `F32` input holds NaN or infinity.
pub fn decode_to_f32(fmt: SampleFormat, bytes: &[u8]) -> Result<Vec<f32>, ConvertError> {
    let size = bytes_per_sample(fmt);
    if !bytes.len().is_multiple_of(size) {
        return Err(ConvertError::LengthNotMultiple);
    }
    let count = bytes.len() / size;
    let mut out = Vec::with_capacity(count);
    match fmt {
        SampleFormat::I16 => {
            let (chunks, _) = bytes.as_chunks::<2>();
            out.extend(
                chunks
                    .iter()
                    .map(|&c| (f64::from(i16::from_le_bytes(c)) * INV_I16_SCALE) as f32),
            );
        }
        SampleFormat::I24Packed => {
            let (chunks, _) = bytes.as_chunks::<3>();
            out.extend(chunks.iter().map(|&c| {
                let raw = u32::from_le_bytes([c[0], c[1], c[2], 0]);
                (f64::from(sign_extend_24(raw)) * INV_I24_SCALE) as f32
            }));
        }
        SampleFormat::I24In32 => {
            let (chunks, _) = bytes.as_chunks::<4>();
            out.extend(chunks.iter().map(|&c| {
                let raw = u32::from_le_bytes(c);
                (f64::from(sign_extend_24(raw)) * INV_I24_SCALE) as f32
            }));
        }
        SampleFormat::I32 => {
            let (chunks, _) = bytes.as_chunks::<4>();
            out.extend(
                chunks
                    .iter()
                    .map(|&c| (f64::from(i32::from_le_bytes(c)) * INV_I32_SCALE) as f32),
            );
        }
        SampleFormat::F32 => {
            const EXP_MASK: u32 = 0x7F80_0000;
            let (chunks, _) = bytes.as_chunks::<4>();
            for (index, &c) in chunks.iter().enumerate() {
                let bits = u32::from_le_bytes(c);
                if (bits & EXP_MASK) == EXP_MASK {
                    return Err(ConvertError::NonFinite(index));
                }
                out.push(f32::from_bits(bits));
            }
        }
    }
    Ok(out)
}

/// Scales `x` by `scale`, rounds half away from zero and clamps to `[min, max]`.
///
/// Since `x` is `f32` (24-bit significand) and `scale` is an exact power of two, `f64::from(x) * scale`
/// has at most 24 significant bits, so `0.5_f64.copysign(scaled)` never overflows an integer boundary
/// from sub-half values in 53-bit `f64` and matches `.round()` bit-exactly without a libm call.
#[inline(always)]
fn quantize(x: f32, scale: f64, min: f64, max: f64) -> i32 {
    let clamped = (f64::from(x) * scale).clamp(min, max);
    (clamped + 0.5_f64.copysign(clamped)) as i64 as i32
}

/// Encodes `samples` into little-endian bytes of format `fmt`.
///
/// NaN or infinite samples always fail with [`ConvertError::NonFinite`]. Under
/// [`ClipPolicy::Reject`], samples with magnitude above 1.0 fail with
/// [`ConvertError::OutOfRange`]; under [`ClipPolicy::Clamp`] they are clamped
/// (to `[-1.0, 1.0]` for `F32`). In-range `F32` samples pass through bit-exactly.
pub fn encode_from_f32(
    fmt: SampleFormat,
    samples: &[f32],
    clip: ClipPolicy,
) -> Result<Vec<u8>, ConvertError> {
    const EXP_MASK: u32 = 0x7F80_0000;
    let (chunks8, rem8) = samples.as_chunks::<8>();
    let mut bad = false;
    match clip {
        ClipPolicy::Clamp => {
            for c in chunks8 {
                if ((c[0].to_bits() & EXP_MASK) == EXP_MASK)
                    | ((c[1].to_bits() & EXP_MASK) == EXP_MASK)
                    | ((c[2].to_bits() & EXP_MASK) == EXP_MASK)
                    | ((c[3].to_bits() & EXP_MASK) == EXP_MASK)
                    | ((c[4].to_bits() & EXP_MASK) == EXP_MASK)
                    | ((c[5].to_bits() & EXP_MASK) == EXP_MASK)
                    | ((c[6].to_bits() & EXP_MASK) == EXP_MASK)
                    | ((c[7].to_bits() & EXP_MASK) == EXP_MASK)
                {
                    bad = true;
                    break;
                }
            }
            if !bad && rem8.iter().any(|x| !x.is_finite()) {
                bad = true;
            }
        }
        ClipPolicy::Reject => {
            for c in chunks8 {
                if (!c[0].is_finite() || c[0].abs() > 1.0)
                    | (!c[1].is_finite() || c[1].abs() > 1.0)
                    | (!c[2].is_finite() || c[2].abs() > 1.0)
                    | (!c[3].is_finite() || c[3].abs() > 1.0)
                    | (!c[4].is_finite() || c[4].abs() > 1.0)
                    | (!c[5].is_finite() || c[5].abs() > 1.0)
                    | (!c[6].is_finite() || c[6].abs() > 1.0)
                    | (!c[7].is_finite() || c[7].abs() > 1.0)
                {
                    bad = true;
                    break;
                }
            }
            if !bad && rem8.iter().any(|x| !x.is_finite() || x.abs() > 1.0) {
                bad = true;
            }
        }
    }
    if bad {
        for (index, &x) in samples.iter().enumerate() {
            if !x.is_finite() {
                return Err(ConvertError::NonFinite(index));
            }
            if clip == ClipPolicy::Reject && x.abs() > 1.0 {
                return Err(ConvertError::OutOfRange(index));
            }
        }
    }

    let mut out = vec![0u8; samples.len() * bytes_per_sample(fmt)];
    match fmt {
        SampleFormat::I16 => {
            let min = f64::from(i16::MIN);
            let max = f64::from(i16::MAX);
            let (dst_chunks, _) = out.as_chunks_mut::<2>();
            for (dst, &x) in dst_chunks.iter_mut().zip(samples) {
                let v = quantize(x, I16_SCALE, min, max) as i16;
                *dst = v.to_le_bytes();
            }
        }
        SampleFormat::I24Packed => {
            let min = f64::from(I24_MIN);
            let max = f64::from(I24_MAX);
            let (dst_chunks, _) = out.as_chunks_mut::<3>();
            for (dst, &x) in dst_chunks.iter_mut().zip(samples) {
                let b = quantize(x, I24_SCALE, min, max).to_le_bytes();
                *dst = [b[0], b[1], b[2]];
            }
        }
        SampleFormat::I24In32 => {
            let min = f64::from(I24_MIN);
            let max = f64::from(I24_MAX);
            let (dst_chunks, _) = out.as_chunks_mut::<4>();
            for (dst, &x) in dst_chunks.iter_mut().zip(samples) {
                *dst = quantize(x, I24_SCALE, min, max).to_le_bytes();
            }
        }
        SampleFormat::I32 => {
            let min = f64::from(i32::MIN);
            let max = f64::from(i32::MAX);
            let (dst_chunks, _) = out.as_chunks_mut::<4>();
            for (dst, &x) in dst_chunks.iter_mut().zip(samples) {
                *dst = quantize(x, I32_SCALE, min, max).to_le_bytes();
            }
        }
        SampleFormat::F32 => {
            let (dst_chunks, _) = out.as_chunks_mut::<4>();
            if clip == ClipPolicy::Reject {
                for (dst, &x) in dst_chunks.iter_mut().zip(samples) {
                    *dst = x.to_le_bytes();
                }
            } else {
                for (dst, &x) in dst_chunks.iter_mut().zip(samples) {
                    *dst = x.clamp(-1.0, 1.0).to_le_bytes();
                }
            }
        }
    }
    Ok(out)
}

/// Interleaves equal-length channel planes into frame-major order.
///
/// Fails with [`ConvertError::ZeroChannels`] for no planes and with
/// [`ConvertError::BufferSizeMismatch`] for ragged planes.
pub fn interleave(planes: &[&[f32]]) -> Result<Vec<f32>, ConvertError> {
    let Some(first) = planes.first() else {
        return Err(ConvertError::ZeroChannels);
    };
    let frames = first.len();
    if planes.iter().any(|p| p.len() != frames) {
        return Err(ConvertError::BufferSizeMismatch);
    }
    match planes {
        [p0] => Ok(p0.to_vec()),
        [p0, p1] => {
            let mut out = vec![0.0_f32; frames * 2];
            let (dst, _) = out.as_chunks_mut::<2>();
            for ((d, &a), &b) in dst.iter_mut().zip(*p0).zip(*p1) {
                *d = [a, b];
            }
            Ok(out)
        }
        _ => {
            let channels = planes.len();
            let mut out = vec![0.0_f32; frames * channels];
            for (frame, dst) in out.chunks_exact_mut(channels).enumerate() {
                for (d, p) in dst.iter_mut().zip(planes) {
                    *d = p[frame];
                }
            }
            Ok(out)
        }
    }
}

/// Splits frame-major interleaved `data` into `channels` planes.
///
/// Fails with [`ConvertError::ZeroChannels`] for zero channels and with
/// [`ConvertError::LengthNotMultiple`] if `data` is not whole frames.
pub fn deinterleave(data: &[f32], channels: usize) -> Result<Vec<Vec<f32>>, ConvertError> {
    if channels == 0 {
        return Err(ConvertError::ZeroChannels);
    }
    if !data.len().is_multiple_of(channels) {
        return Err(ConvertError::LengthNotMultiple);
    }
    let frames = data.len() / channels;
    match channels {
        1 => Ok(vec![data.to_vec()]),
        2 => {
            let mut left = vec![0.0_f32; frames];
            let mut right = vec![0.0_f32; frames];
            let (pairs, _) = data.as_chunks::<2>();
            for ((&[a, b], l), r) in pairs.iter().zip(&mut left).zip(&mut right) {
                *l = a;
                *r = b;
            }
            Ok(vec![left, right])
        }
        _ => {
            let mut planes: Vec<Vec<f32>> = (0..channels).map(|_| vec![0.0_f32; frames]).collect();
            for (f, frame) in data.chunks_exact(channels).enumerate() {
                for (plane, &s) in planes.iter_mut().zip(frame) {
                    plane[f] = s;
                }
            }
            Ok(planes)
        }
    }
}

/// Returns the peak absolute level of `samples` in dBFS (`20·log10(peak)`).
///
/// Silence and empty input give negative infinity. NaN or infinite samples
/// fail with [`ConvertError::NonFinite`].
pub fn peak_dbfs(samples: &[f32]) -> Result<f64, ConvertError> {
    const EXP_MASK: u32 = 0x7F80_0000;
    let (chunks, rem) = samples.as_chunks::<8>();
    let mut m0 = 0.0_f32;
    let mut m1 = 0.0_f32;
    let mut m2 = 0.0_f32;
    let mut m3 = 0.0_f32;
    for (ci, c) in chunks.iter().enumerate() {
        let bad = ((c[0].to_bits() & EXP_MASK) == EXP_MASK)
            | ((c[1].to_bits() & EXP_MASK) == EXP_MASK)
            | ((c[2].to_bits() & EXP_MASK) == EXP_MASK)
            | ((c[3].to_bits() & EXP_MASK) == EXP_MASK)
            | ((c[4].to_bits() & EXP_MASK) == EXP_MASK)
            | ((c[5].to_bits() & EXP_MASK) == EXP_MASK)
            | ((c[6].to_bits() & EXP_MASK) == EXP_MASK)
            | ((c[7].to_bits() & EXP_MASK) == EXP_MASK);
        if bad {
            let base = ci * 8;
            for (j, &x) in c.iter().enumerate() {
                if !x.is_finite() {
                    return Err(ConvertError::NonFinite(base + j));
                }
            }
        }
        m0 = m0.max(c[0].abs()).max(c[4].abs());
        m1 = m1.max(c[1].abs()).max(c[5].abs());
        m2 = m2.max(c[2].abs()).max(c[6].abs());
        m3 = m3.max(c[3].abs()).max(c[7].abs());
    }
    let mut peak = m0.max(m1).max(m2.max(m3));
    let base = chunks.len() * 8;
    for (j, &x) in rem.iter().enumerate() {
        if !x.is_finite() {
            return Err(ConvertError::NonFinite(base + j));
        }
        peak = peak.max(x.abs());
    }
    if peak == 0.0 {
        Ok(f64::NEG_INFINITY)
    } else {
        Ok(20.0 * f64::from(peak).log10())
    }
}
