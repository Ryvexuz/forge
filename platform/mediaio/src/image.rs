//! Plain image container, color tag, and PSNR comparison helper.

use std::fmt;

/// Sample representation stored inside `Image::data`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SampleFormat {
    U8,
    U16,
    F16,
    F32,
    U32,
}

impl SampleFormat {
    #[must_use]
    pub const fn byte_width(self) -> usize {
        match self {
            Self::U8 => 1,
            Self::U16 | Self::F16 => 2,
            Self::F32 | Self::U32 => 4,
        }
    }
}

/// Informational color tag carried by media assets (conversion belongs to Node 1.11).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorTag {
    Srgb,
    Linear,
    Unknown,
}

/// Tightly packed row-major image buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub channels: u8,
    pub sample: SampleFormat,
    pub color: ColorTag,
    pub data: Vec<u8>,
}

impl Image {
    /// Creates an image after checking buffer size against dimensions, channels, and sample width.
    pub fn new(
        width: u32,
        height: u32,
        channels: u8,
        sample: SampleFormat,
        color: ColorTag,
        data: Vec<u8>,
    ) -> Result<Self, PsnrError> {
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|p| p.checked_mul(channels as usize))
            .and_then(|s| s.checked_mul(sample.byte_width()))
            .ok_or(PsnrError::EmptyOrMismatch("dimension overflow"))?;
        if expected != data.len() {
            return Err(PsnrError::EmptyOrMismatch("pixel buffer length mismatch"));
        }
        Ok(Self {
            width,
            height,
            channels,
            sample,
            color,
            data,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PsnrError {
    EmptyOrMismatch(&'static str),
}

impl fmt::Display for PsnrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyOrMismatch(msg) => write!(f, "PSNR error: {msg}"),
        }
    }
}

impl std::error::Error for PsnrError {}

/// Computes `(mse_per_plane, psnr_db_per_plane)` in `f64` over tightly packed 8-bit buffers.
/// Exact matches (MSE == 0.0) report `f64::INFINITY` rather than dividing by zero.
pub fn mse_and_psnr_u8(
    width: u32,
    height: u32,
    channels: usize,
    a: &[u8],
    b: &[u8],
) -> Result<(Vec<f64>, Vec<f64>), PsnrError> {
    if width == 0 || height == 0 || channels == 0 {
        return Err(PsnrError::EmptyOrMismatch("zero pixels or channels"));
    }
    let px = (width as usize)
        .checked_mul(height as usize)
        .ok_or(PsnrError::EmptyOrMismatch("pixel overflow"))?;
    let expected = px
        .checked_mul(channels)
        .ok_or(PsnrError::EmptyOrMismatch("sample overflow"))?;
    if a.len() != expected || b.len() != expected {
        return Err(PsnrError::EmptyOrMismatch("buffer length mismatch"));
    }
    let mut sum_sq = vec![0.0_f64; channels];
    for i in 0..px {
        let base = i * channels;
        for c in 0..channels {
            let d = (a[base + c] as f64) - (b[base + c] as f64);
            sum_sq[c] += d * d;
        }
    }
    let mut mse = Vec::with_capacity(channels);
    let mut psnr = Vec::with_capacity(channels);
    for s in sum_sq {
        let m = s / (px as f64);
        mse.push(m);
        if m == 0.0 {
            psnr.push(f64::INFINITY);
        } else {
            psnr.push(10.0 * ((255.0_f64 * 255.0_f64) / m).log10());
        }
    }
    Ok((mse, psnr))
}
