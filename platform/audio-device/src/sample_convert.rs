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
const I24_MIN: i32 = -8_388_608;
const I24_MAX: i32 = 8_388_607;

/// Sign-extends the low 24 bits of `raw`.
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
    let mut out = Vec::with_capacity(bytes.len() / size);
    for (index, chunk) in bytes.chunks_exact(size).enumerate() {
        let sample = match fmt {
            SampleFormat::I16 => {
                (f64::from(i16::from_le_bytes([chunk[0], chunk[1]])) / I16_SCALE) as f32
            }
            SampleFormat::I24Packed => {
                let raw = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], 0]);
                (f64::from(sign_extend_24(raw)) / I24_SCALE) as f32
            }
            SampleFormat::I24In32 => {
                let raw = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                (f64::from(sign_extend_24(raw)) / I24_SCALE) as f32
            }
            SampleFormat::I32 => {
                let v = i32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                (f64::from(v) / I32_SCALE) as f32
            }
            SampleFormat::F32 => {
                let v = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                if !v.is_finite() {
                    return Err(ConvertError::NonFinite(index));
                }
                v
            }
        };
        out.push(sample);
    }
    Ok(out)
}

/// Scales `x` by `scale`, rounds half away from zero and clamps to `[min, max]`.
fn quantize(x: f32, scale: f64, min: i32, max: i32) -> i32 {
    let scaled = (f64::from(x) * scale).round();
    scaled.clamp(f64::from(min), f64::from(max)) as i32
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
    for (index, &x) in samples.iter().enumerate() {
        if !x.is_finite() {
            return Err(ConvertError::NonFinite(index));
        }
        if clip == ClipPolicy::Reject && x.abs() > 1.0 {
            return Err(ConvertError::OutOfRange(index));
        }
    }
    let mut out = Vec::with_capacity(samples.len() * bytes_per_sample(fmt));
    for &x in samples {
        match fmt {
            SampleFormat::I16 => {
                let v = quantize(x, I16_SCALE, i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
                out.extend_from_slice(&v.to_le_bytes());
            }
            SampleFormat::I24Packed => {
                let v = quantize(x, I24_SCALE, I24_MIN, I24_MAX);
                out.extend_from_slice(&v.to_le_bytes()[..3]);
            }
            SampleFormat::I24In32 => {
                let v = quantize(x, I24_SCALE, I24_MIN, I24_MAX);
                out.extend_from_slice(&v.to_le_bytes());
            }
            SampleFormat::I32 => {
                let v = quantize(x, I32_SCALE, i32::MIN, i32::MAX);
                out.extend_from_slice(&v.to_le_bytes());
            }
            SampleFormat::F32 => {
                out.extend_from_slice(&x.clamp(-1.0, 1.0).to_le_bytes());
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
    let mut out = Vec::with_capacity(frames * planes.len());
    for frame in 0..frames {
        out.extend(planes.iter().map(|p| p[frame]));
    }
    Ok(out)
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
    let mut planes: Vec<Vec<f32>> = (0..channels).map(|_| Vec::with_capacity(frames)).collect();
    for frame in data.chunks_exact(channels) {
        for (plane, &s) in planes.iter_mut().zip(frame) {
            plane.push(s);
        }
    }
    Ok(planes)
}

/// Returns the peak absolute level of `samples` in dBFS (`20·log10(peak)`).
///
/// Silence and empty input give negative infinity. NaN or infinite samples
/// fail with [`ConvertError::NonFinite`].
pub fn peak_dbfs(samples: &[f32]) -> Result<f64, ConvertError> {
    let mut peak = 0.0_f64;
    for (index, &x) in samples.iter().enumerate() {
        if !x.is_finite() {
            return Err(ConvertError::NonFinite(index));
        }
        peak = peak.max(f64::from(x.abs()));
    }
    if peak == 0.0 {
        Ok(f64::NEG_INFINITY)
    } else {
        Ok(20.0 * peak.log10())
    }
}
