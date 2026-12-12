//! Uncompressed timeline export helpers: IEEE-float WAV, 16-bit PCM WAV, and binary PPM.
//!
//! All RIFF/WAV encoding and decoding delegates directly to `mediaio::wav`
//! (no duplicated WAV codec implementation in `platform/timeline`).

use std::fmt;
use std::ops::Range;

use mediaio::audio::{AudioBuffer, AudioSampleFormat};
use mediaio::limits::DecodeLimits;
use mediaio::wav::{decode_wav, encode_wav, WavError};

use crate::audio::AudioDriver;
use crate::time::Time;
use crate::video::Frame;

const MAX_PPM_RGB_BYTES: usize = 256 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportError {
    Truncated,
    BadMagic,
    BadHeader,
    BadSize,
    Limits,
}

impl fmt::Display for ExportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ExportError::Truncated => write!(f, "truncated"),
            ExportError::BadMagic => write!(f, "bad magic"),
            ExportError::BadHeader => write!(f, "bad header"),
            ExportError::BadSize => write!(f, "bad size"),
            ExportError::Limits => write!(f, "over the decode limit"),
        }
    }
}

impl std::error::Error for ExportError {}

fn map_wav_error(err: WavError) -> ExportError {
    match err {
        WavError::TruncatedHeader => ExportError::Truncated,
        WavError::NotRiffWave => ExportError::BadMagic,
        WavError::RiffSizeMismatch { .. } | WavError::UnalignedData { .. } => ExportError::BadSize,
        WavError::MissingChunk(_)
        | WavError::InvalidFmtChunk(_)
        | WavError::UnsupportedFormatTag { .. } => ExportError::BadHeader,
        WavError::LimitsExceeded(_) => ExportError::Limits,
    }
}

/// Encode interleaved 32-bit IEEE float samples as a canonical 44-byte RIFF/WAVE stream via `mediaio::wav`.
pub fn encode_wav_f32(samples: &[f32], rate: u32, channels: u16) -> Result<Vec<u8>, ExportError> {
    if channels == 0 || rate == 0 {
        return Err(ExportError::BadHeader);
    }
    let mut data = Vec::with_capacity(samples.len() * 4);
    for s in samples {
        data.extend_from_slice(&s.to_le_bytes());
    }
    encode_wav(&AudioBuffer {
        sample_rate: rate,
        channels,
        format: AudioSampleFormat::F32,
        data,
    })
    .map_err(map_wav_error)
}

/// Decode a 32-bit IEEE float RIFF/WAVE stream via `mediaio::wav`, preserving exact sample bit patterns.
pub fn decode_wav_f32(bytes: &[u8]) -> Result<(u32, u16, Vec<f32>), ExportError> {
    let limits = DecodeLimits::standard_4k();
    let buf = decode_wav(bytes, &limits).map_err(map_wav_error)?;
    if buf.format != AudioSampleFormat::F32 {
        return Err(ExportError::BadHeader);
    }
    let (chunks, rem) = buf.data.as_chunks::<4>();
    if !rem.is_empty() {
        return Err(ExportError::BadSize);
    }
    let mut out = Vec::with_capacity(chunks.len());
    for c in chunks {
        out.push(f32::from_le_bytes(*c));
    }
    let frame = buf.channels as usize;
    if frame == 0 || out.len() % frame != 0 {
        return Err(ExportError::BadSize);
    }
    Ok((buf.sample_rate, buf.channels, out))
}

/// Encode interleaved 16-bit signed PCM samples as a canonical 44-byte RIFF/WAVE stream via `mediaio::wav`.
pub fn encode_wav_s16(samples: &[i16], rate: u32, channels: u16) -> Result<Vec<u8>, ExportError> {
    if channels == 0 || rate == 0 {
        return Err(ExportError::BadHeader);
    }
    let mut data = Vec::with_capacity(samples.len() * 2);
    for s in samples {
        data.extend_from_slice(&s.to_le_bytes());
    }
    encode_wav(&AudioBuffer {
        sample_rate: rate,
        channels,
        format: AudioSampleFormat::I16,
        data,
    })
    .map_err(map_wav_error)
}

/// Clamp to `[-1, 1]`, scale by 32767, round ties to even (Python 3 `round`).
pub fn f64_to_s16(x: f64) -> i16 {
    if !x.is_finite() {
        return 0;
    }
    let y = x.clamp(-1.0, 1.0) * 32767.0;
    y.round_ties_even() as i16
}

/// Render an `AudioDriver` over a half-open tick range and export as 32-bit float mono WAV via `mediaio::wav`.
pub fn export_audio_wav_f32(
    driver: &AudioDriver,
    range: Range<Time>,
) -> Result<Vec<u8>, ExportError> {
    let samples_f64 = driver
        .render_range(range)
        .map_err(|_| ExportError::BadHeader)?;
    let samples_f32: Vec<f32> = samples_f64.into_iter().map(|s| s as f32).collect();
    encode_wav_f32(&samples_f32, driver.sample_rate(), 1)
}

/// Render an `AudioDriver` over a half-open tick range and export as 16-bit PCM mono WAV via `mediaio::wav`.
pub fn export_audio_wav_s16(
    driver: &AudioDriver,
    range: Range<Time>,
) -> Result<Vec<u8>, ExportError> {
    let samples_f64 = driver
        .render_range(range)
        .map_err(|_| ExportError::BadHeader)?;
    let samples_s16: Vec<i16> = samples_f64.into_iter().map(f64_to_s16).collect();
    encode_wav_s16(&samples_s16, driver.sample_rate(), 1)
}

/// Encode a synthetic `video::Frame` (8 grayscale pixels) as an 8x1 RGB binary PPM image.
pub fn encode_frame_ppm(frame: &Frame) -> Vec<u8> {
    let mut v = format!("P6\n{} 1\n255\n", frame.pixels.len()).into_bytes();
    for &p in &frame.pixels {
        v.extend_from_slice(&[p, p, p]);
    }
    v
}

/// Encode an RGB8 `Image` as binary PPM (`P6`).
pub fn encode_image_ppm(image: &Image) -> Result<Vec<u8>, ExportError> {
    let expected = (image.width as usize)
        .checked_mul(image.height as usize)
        .and_then(|n| n.checked_mul(3))
        .ok_or(ExportError::Limits)?;
    if image.width == 0 || image.height == 0 || image.rgb.len() != expected {
        return Err(ExportError::BadSize);
    }
    let mut v = format!("P6\n{} {}\n255\n", image.width, image.height).into_bytes();
    v.extend_from_slice(&image.rgb);
    Ok(v)
}

/// Decode a binary PPM (`P6`) image into an RGB8 `Image`.
pub fn decode_ppm(bytes: &[u8]) -> Result<Image, ExportError> {
    if bytes.len() < 8 || &bytes[0..3] != b"P6\n" {
        return Err(ExportError::BadMagic);
    }
    let rest = &bytes[3..];
    let nl = rest
        .iter()
        .position(|b| *b == b'\n')
        .ok_or(ExportError::Truncated)?;
    let dims = std::str::from_utf8(&rest[..nl]).map_err(|_| ExportError::BadHeader)?;
    let mut d = dims.split(' ');
    let w: u32 = d
        .next()
        .ok_or(ExportError::BadHeader)?
        .parse()
        .map_err(|_| ExportError::BadHeader)?;
    let h: u32 = d
        .next()
        .ok_or(ExportError::BadHeader)?
        .parse()
        .map_err(|_| ExportError::BadHeader)?;
    if d.next().is_some() || w == 0 || h == 0 {
        return Err(ExportError::BadSize);
    }
    let after = &rest[nl + 1..];
    let nl2 = after
        .iter()
        .position(|b| *b == b'\n')
        .ok_or(ExportError::Truncated)?;
    if &after[..nl2] != b"255" {
        return Err(ExportError::BadHeader);
    }
    let data = &after[nl2 + 1..];
    let need = (w as usize)
        .checked_mul(h as usize)
        .and_then(|n| n.checked_mul(3))
        .ok_or(ExportError::Limits)?;
    if need > MAX_PPM_RGB_BYTES {
        return Err(ExportError::Limits);
    }
    if data.len() < need {
        return Err(ExportError::Truncated);
    }
    if data.len() != need {
        return Err(ExportError::BadSize);
    }
    Ok(Image {
        width: w,
        height: h,
        rgb: data.to_vec(),
    })
}
