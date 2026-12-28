//! JPEG codec using `jpeg-encoder` (encode) and `zune-jpeg` (decode).
//!
//! Enforces `DecodeLimits` from parsed JPEG headers (`decode_headers`) before allocating pixels.

use std::fmt;

use jpeg_encoder::{ColorType as EncColorType, Encoder, SamplingFactor};
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

use crate::image::{ColorTag, Image, SampleFormat};
use crate::limits::DecodeLimits;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChromaSubsampling {
    Yuv444,
    Yuv420,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JpegEncodeOptions {
    pub quality: u8,
    pub subsampling: ChromaSubsampling,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JpegError {
    InvalidParameter(String),
    Encode(String),
    Decode(String),
    LimitsExceeded(String),
}

impl fmt::Display for JpegError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidParameter(msg) => write!(f, "JPEG invalid parameter: {msg}"),
            Self::Encode(msg) => write!(f, "JPEG encode error: {msg}"),
            Self::Decode(msg) => write!(f, "JPEG decode error: {msg}"),
            Self::LimitsExceeded(msg) => write!(f, "JPEG DecodeLimits exceeded: {msg}"),
        }
    }
}

impl std::error::Error for JpegError {}

/// Encodes an 8-bit `Image` (`channels = 1` Grey or `3` RGB) as a baseline JPEG.
pub fn encode_jpeg(image: &Image, opts: JpegEncodeOptions) -> Result<Vec<u8>, JpegError> {
    if image.sample != SampleFormat::U8 {
        return Err(JpegError::InvalidParameter(
            "JPEG supports only 8-bit U8 samples".into(),
        ));
    }
    if image.width == 0 || image.height == 0 {
        return Err(JpegError::InvalidParameter(
            "JPEG dimensions must be > 0".into(),
        ));
    }
    if opts.quality == 0 || opts.quality > 100 {
        return Err(JpegError::InvalidParameter(format!(
            "JPEG quality {} must be in 1..=100",
            opts.quality
        )));
    }
    let width_u16 = u16::try_from(image.width)
        .map_err(|_| JpegError::InvalidParameter("JPEG width > 65535".into()))?;
    let height_u16 = u16::try_from(image.height)
        .map_err(|_| JpegError::InvalidParameter("JPEG height > 65535".into()))?;

    let enc_ct = match image.channels {
        1 => EncColorType::Luma,
        3 => EncColorType::Rgb,
        other => {
            return Err(JpegError::InvalidParameter(format!(
                "JPEG supports 1 (Luma) or 3 (RGB) channels, got {other}"
            )));
        }
    };

    let mut out = Vec::new();
    let mut encoder = Encoder::new(&mut out, opts.quality);
    if image.channels == 3 {
        encoder.set_sampling_factor(match opts.subsampling {
            ChromaSubsampling::Yuv444 => SamplingFactor::R_4_4_4,
            ChromaSubsampling::Yuv420 => SamplingFactor::R_4_2_0,
        });
    }
    encoder
        .encode(&image.data, width_u16, height_u16, enc_ct)
        .map_err(|e| JpegError::Encode(e.to_string()))?;
    Ok(out)
}

/// The width and height that a JPEG file says it has.
pub fn jpeg_size(bytes: &[u8]) -> Result<(u32, u32), JpegError> {
    let mut decoder = JpegDecoder::new_with_options(bytes, DecoderOptions::new_safe());
    (decoder.decode_headers()).map_err(|e| JpegError::Decode(e.to_string()))?;
    let info = decoder.info();
    let info = info.ok_or_else(|| JpegError::Decode("missing JPEG SOF header info".into()))?;
    Ok((u32::from(info.width), u32::from(info.height)))
}

/// Decodes JPEG bytes after parsing headers and enforcing `limits` before pixel allocation.
pub fn decode_jpeg(bytes: &[u8], limits: &DecodeLimits) -> Result<Image, JpegError> {
    if bytes.len() < 2 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return Err(JpegError::Decode("missing JPEG SOI marker (0xFF 0xD8)".into()));
    }
    // Quick check for EOI/valid markers and SOF before decoding; zune-jpeg also rejects truncated scans when strict.
    let opts = DecoderOptions::new_safe()
        .set_max_width(limits.max_width as usize)
        .set_max_height(limits.max_height as usize);
    let mut dec = JpegDecoder::new_with_options(bytes, opts);
    dec.decode_headers()
        .map_err(|e| JpegError::Decode(e.to_string()))?;

    let info = dec
        .info()
        .ok_or_else(|| JpegError::Decode("missing JPEG SOF header info".into()))?;
    let w = u32::from(info.width);
    let h = u32::from(info.height);
    let ch = info.components;
    if ch == 0 {
        return Err(JpegError::Decode("JPEG header has 0 components".into()));
    }
    limits
        .check_dimensions(w, h, usize::from(ch))
        .map_err(JpegError::LimitsExceeded)?;

    let out_cs = if ch == 1 {
        ColorSpace::Luma
    } else {
        ColorSpace::RGB
    };
    dec.set_options(
        DecoderOptions::new_safe()
            .set_max_width(limits.max_width as usize)
            .set_max_height(limits.max_height as usize)
            .jpeg_set_out_colorspace(out_cs),
    );
    let pixels = dec.decode().map_err(|e| JpegError::Decode(e.to_string()))?;
    let actual_ch = if out_cs == ColorSpace::Luma { 1_u8 } else { 3_u8 };
    let expected = (w as usize)
        .checked_mul(h as usize)
        .and_then(|p| p.checked_mul(usize::from(actual_ch)))
        .ok_or_else(|| JpegError::Decode("pixel size overflow".into()))?;
    if pixels.len() != expected {
        return Err(JpegError::Decode(format!(
            "decoded byte count {} != expected {}",
            pixels.len(),
            expected
        )));
    }

    Ok(Image {
        width: w,
        height: h,
        channels: actual_ch,
        sample: SampleFormat::U8,
        color: ColorTag::Srgb,
        data: pixels,
    })
}
