//! PNG decoder (8-bit RGB and RGBA, non-interlaced) backed by `mediaio::png`.
//!
//! Converts decoded straight PNG pixels into premultiplied [`Rgba8Image`] pixels
//! matching the crate-wide alpha invariant.

use std::fmt;

use foundation::hash::crc32;
use mediaio::limits::DecodeLimits;
use mediaio::png::decode_png as mediaio_decode_png;

use crate::image::Rgba8Image;

const PNG_SIG: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];

/// Errors returned by [`decode_png`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PngError {
    InvalidSignature,
    Truncated,
    BadCrc { chunk: [u8; 4] },
    InvalidHeader(String),
    ImageTooLarge { pixels: u64, max_pixels: u64 },
    UnsupportedBitDepth(u8),
    UnsupportedColorType(u8),
    UnsupportedInterlace(u8),
    InvalidZlib(String),
    InvalidDeflate(String),
    UnsupportedFilter(u8),
    BadAdler32,
}

impl fmt::Display for PngError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSignature => write!(f, "not a valid PNG signature"),
            Self::Truncated => write!(f, "unexpected end of PNG data"),
            Self::BadCrc { chunk } => write!(
                f,
                "CRC mismatch in chunk '{}'",
                String::from_utf8_lossy(chunk)
            ),
            Self::InvalidHeader(msg) => write!(f, "invalid PNG header: {msg}"),
            Self::ImageTooLarge { pixels, max_pixels } => {
                write!(f, "image pixels {pixels} exceed limit {max_pixels}")
            }
            Self::UnsupportedBitDepth(d) => write!(f, "unsupported PNG bit depth: {d}"),
            Self::UnsupportedColorType(c) => write!(f, "unsupported PNG color type: {c}"),
            Self::UnsupportedInterlace(i) => write!(f, "unsupported PNG interlace method: {i}"),
            Self::InvalidZlib(msg) => write!(f, "invalid zlib stream: {msg}"),
            Self::InvalidDeflate(msg) => write!(f, "invalid deflate stream: {msg}"),
            Self::UnsupportedFilter(t) => write!(f, "unsupported PNG scanline filter: {t}"),
            Self::BadAdler32 => write!(f, "zlib Adler-32 checksum mismatch"),
        }
    }
}

impl std::error::Error for PngError {}

fn validate_png_header(bytes: &[u8], max_pixels: u64) -> Result<(u32, u32), PngError> {
    if bytes.len() < PNG_SIG.len() || bytes[..8] != PNG_SIG {
        return Err(PngError::InvalidSignature);
    }

    let mut pos = 8_usize;
    let mut ihdr: Option<(u32, u32)> = None;
    let mut saw_idat = false;
    let mut saw_iend = false;

    while pos < bytes.len() {
        if pos + 12 > bytes.len() {
            return Err(PngError::Truncated);
        }
        let len = u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
            as usize;
        let chunk_type: [u8; 4] = [
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ];
        pos += 8;
        if pos
            .checked_add(len)
            .and_then(|p| p.checked_add(4))
            .is_none_or(|end| end > bytes.len())
        {
            return Err(PngError::Truncated);
        }
        let data = &bytes[pos..pos + len];
        let expected_crc = u32::from_be_bytes([
            bytes[pos + len],
            bytes[pos + len + 1],
            bytes[pos + len + 2],
            bytes[pos + len + 3],
        ]);
        let mut crc_input = Vec::with_capacity(4 + len);
        crc_input.extend_from_slice(&chunk_type);
        crc_input.extend_from_slice(data);
        if crc32(&crc_input) != expected_crc {
            return Err(PngError::BadCrc { chunk: chunk_type });
        }
        pos += len + 4;

        match &chunk_type {
            b"IHDR" => {
                if ihdr.is_some() || data.len() != 13 {
                    return Err(PngError::InvalidHeader("bad IHDR chunk".to_owned()));
                }
                let w = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
                let h = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
                let bit_depth = data[8];
                let color_type = data[9];
                let compression = data[10];
                let filter = data[11];
                let interlace = data[12];
                if w == 0 || h == 0 {
                    return Err(PngError::InvalidHeader("zero image dimension".to_owned()));
                }
                let pixels = (w as u64) * (h as u64);
                if pixels > max_pixels {
                    return Err(PngError::ImageTooLarge { pixels, max_pixels });
                }
                if bit_depth != 8 {
                    return Err(PngError::UnsupportedBitDepth(bit_depth));
                }
                if color_type != 2 && color_type != 6 {
                    return Err(PngError::UnsupportedColorType(color_type));
                }
                if compression != 0 || filter != 0 {
                    return Err(PngError::InvalidHeader(
                        "unsupported compression or filter method".to_owned(),
                    ));
                }
                if interlace != 0 {
                    return Err(PngError::UnsupportedInterlace(interlace));
                }
                ihdr = Some((w, h));
            }
            b"IDAT" => {
                if ihdr.is_none() {
                    return Err(PngError::InvalidHeader("IDAT before IHDR".to_owned()));
                }
                saw_idat = true;
            }
            b"IEND" => {
                saw_iend = true;
                break;
            }
            _ => {}
        }
    }

    if !saw_iend || !saw_idat {
        return Err(PngError::Truncated);
    }
    ihdr.ok_or_else(|| PngError::InvalidHeader("missing IHDR".to_owned()))
}

/// Decodes a PNG byte slice into a premultiplied [`Rgba8Image`], enforcing `max_pixels`.
pub fn decode_png(bytes: &[u8], max_pixels: u64) -> Result<Rgba8Image, PngError> {
    let (width, height) = validate_png_header(bytes, max_pixels)?;
    let max_dim = width.max(height).max(1);
    let max_bytes = (max_pixels.saturating_mul(4)).min(usize::MAX as u64) as usize;
    let limits = DecodeLimits {
        max_width: max_dim,
        max_height: max_dim,
        max_pixels,
        max_bytes: max_bytes.max(64),
        max_frames: 1,
        ..DecodeLimits::standard_4k()
    };
    let decoded = mediaio_decode_png(bytes, &limits)
        .map_err(|e| PngError::InvalidZlib(e.to_string()))?;

    let mut img = Rgba8Image::new(decoded.width, decoded.height);
    let px_count = (decoded.width as usize) * (decoded.height as usize);
    if decoded.channels == 3 {
        for i in 0..px_count {
            let s = i * 3;
            let d = i * 4;
            img.data[d] = decoded.data[s];
            img.data[d + 1] = decoded.data[s + 1];
            img.data[d + 2] = decoded.data[s + 2];
            img.data[d + 3] = 255;
        }
    } else if decoded.channels == 4 {
        for i in 0..px_count {
            let d = i * 4;
            let a = decoded.data[d + 3];
            if a == 255 {
                img.data[d..d + 4].copy_from_slice(&decoded.data[d..d + 4]);
            } else if a == 0 {
                img.data[d..d + 4].fill(0);
            } else {
                let a16 = a as u16;
                img.data[d] = ((decoded.data[d] as u16 * a16 + 127) / 255) as u8;
                img.data[d + 1] = ((decoded.data[d + 1] as u16 * a16 + 127) / 255) as u8;
                img.data[d + 2] = ((decoded.data[d + 2] as u16 * a16 + 127) / 255) as u8;
                img.data[d + 3] = a;
            }
        }
    } else {
        return Err(PngError::UnsupportedColorType(decoded.channels));
    }
    Ok(img)
}
