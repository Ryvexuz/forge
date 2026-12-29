//! Lossless PNG codec backed by the pinned `png` crate.
//!
//! Enforces `DecodeLimits` from the parsed `IHDR` before allocating any pixel buffers,
//! preserves color types (`Greyscale`, `GreyAlpha`, `Rgb`, `Rgba`, and `Indexed` with `PLTE` + `tRNS`),
//! and validates bit depths (`1, 2, 4, 8, 16`).

use std::fmt;
use std::io::Cursor;

use png::{BitDepth, ColorType, Decoder, Encoder, Limits};

use crate::image::{ColorTag, Image, SampleFormat};
use crate::limits::DecodeLimits;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PngColorType {
    Grey,
    GreyAlpha,
    Rgb,
    Rgba,
    Indexed {
        palette_rgb: Vec<u8>,
        trns_alpha: Option<Vec<u8>>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedPng {
    pub width: u32,
    pub height: u32,
    pub bit_depth: u8,
    pub color_type: PngColorType,
    /// Raw native scanline pixel payload (unpacked row-by-row for packed 1/2/4-bit indexed? Tight `line_size * height` as output by `png::Reader`).
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PngError {
    Decode(String),
    Encode(String),
    LimitsExceeded(String),
    InvalidParameter(String),
}

impl fmt::Display for PngError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Decode(msg) => write!(f, "PNG decode error: {msg}"),
            Self::Encode(msg) => write!(f, "PNG encode error: {msg}"),
            Self::LimitsExceeded(msg) => write!(f, "PNG DecodeLimits exceeded: {msg}"),
            Self::InvalidParameter(msg) => write!(f, "PNG invalid parameter: {msg}"),
        }
    }
}

impl std::error::Error for PngError {}

fn to_bit_depth(bits: u8) -> Result<BitDepth, PngError> {
    match bits {
        1 => Ok(BitDepth::One),
        2 => Ok(BitDepth::Two),
        4 => Ok(BitDepth::Four),
        8 => Ok(BitDepth::Eight),
        16 => Ok(BitDepth::Sixteen),
        other => Err(PngError::InvalidParameter(format!("unsupported PNG bit depth {other}"))),
    }
}

fn from_bit_depth(d: BitDepth) -> u8 {
    match d {
        BitDepth::One => 1,
        BitDepth::Two => 2,
        BitDepth::Four => 4,
        BitDepth::Eight => 8,
        BitDepth::Sixteen => 16,
    }
}

/// Encodes an RGBA8 image into a valid standalone PNG byte stream backed by the pinned `png` crate.
pub fn export_rgba_png_bytes(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    if width == 0 || height == 0 {
        return Err("PNG dimensions must be non-zero".to_string());
    }
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| "PNG pixel dimensions overflow".to_string())?;
    if rgba.len() != expected {
        return Err(format!(
            "PNG RGBA slice len {} != expected {}",
            rgba.len(),
            expected
        ));
    }
    encode_png_raw(width, height, 8, &PngColorType::Rgba, rgba).map_err(|e| e.to_string())
}

/// Encodes raw native PNG scanline pixels (exact bit depth and color type, e.g. `1,2,4,8,16`).
pub fn encode_png_raw(
    width: u32,
    height: u32,
    bit_depth: u8,
    color_type: &PngColorType,
    data: &[u8],
) -> Result<Vec<u8>, PngError> {
    if width == 0 || height == 0 {
        return Err(PngError::InvalidParameter(format!(
            "width={width} and height={height} must be > 0"
        )));
    }
    let bd = to_bit_depth(bit_depth)?;
    let ct = match color_type {
        PngColorType::Grey => ColorType::Grayscale,
        PngColorType::GreyAlpha => ColorType::GrayscaleAlpha,
        PngColorType::Rgb => ColorType::Rgb,
        PngColorType::Rgba => ColorType::Rgba,
        PngColorType::Indexed { .. } => ColorType::Indexed,
    };

    let mut out = Vec::new();
    {
        let mut enc = Encoder::new(&mut out, width, height);
        enc.set_color(ct);
        enc.set_depth(bd);
        if let PngColorType::Indexed {
            palette_rgb,
            trns_alpha,
        } = color_type
        {
            if palette_rgb.is_empty() || !palette_rgb.len().is_multiple_of(3) {
                return Err(PngError::InvalidParameter("palette_rgb length must be a non-empty multiple of 3".into()));
            }
            enc.set_palette(palette_rgb);
            if let Some(trns) = trns_alpha {
                enc.set_trns(trns);
            }
        }
        let mut writer = enc.write_header().map_err(|e| PngError::Encode(e.to_string()))?;
        writer
            .write_image_data(data)
            .map_err(|e| PngError::Encode(e.to_string()))?;
    }
    Ok(out)
}

/// Encodes a plain `Image` (supports `U8` and `U16`, channels 1..=4).
pub fn encode_png(image: &Image) -> Result<Vec<u8>, PngError> {
    let bit_depth = match image.sample {
        SampleFormat::U8 => 8,
        SampleFormat::U16 => 16,
        other => {
            return Err(PngError::InvalidParameter(format!(
                "PNG cannot encode sample format {other:?}"
            )));
        }
    };
    let ct = match image.channels {
        1 => PngColorType::Grey,
        2 => PngColorType::GreyAlpha,
        3 => PngColorType::Rgb,
        4 => PngColorType::Rgba,
        other => {
            return Err(PngError::InvalidParameter(format!(
                "PNG unsupported channel count {other}"
            )));
        }
    };
    // PNG 16-bit samples are big-endian on the wire; Image stores native little-endian u16 bytes.
    if image.sample == SampleFormat::U16 {
        let mut be = vec![0_u8; image.data.len()];
        for (src, dst) in image.data.as_chunks::<2>().0.iter().zip(be.as_chunks_mut::<2>().0) {
            *dst = [src[1], src[0]];
        }
        return encode_png_raw(image.width, image.height, bit_depth, &ct, &be);
    }
    encode_png_raw(image.width, image.height, bit_depth, &ct, &image.data)
}

/// The width and height that a PNG file says it has.
pub fn png_size(bytes: &[u8]) -> Result<(u32, u32), PngError> {
    // The first chunk has to be this one, and starts with both.
    let head = bytes.get(..24).filter(|head| {
        head.starts_with(b"\x89PNG\r\n\x1a\n") && head[12..16] == *b"IHDR"
    });
    let head = head.ok_or_else(|| PngError::Decode("missing PNG header".into()))?;
    let number = |at: usize| {
        u32::from_be_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]])
    };
    Ok((number(16), number(20)))
}

/// Decodes PNG retaining its native color type, palette, and bit depth (enforcing `limits` first).
pub fn decode_png_raw(bytes: &[u8], limits: &DecodeLimits) -> Result<DecodedPng, PngError> {
    if bytes.len() < 8 || &bytes[0..8] != b"\x89PNG\r\n\x1a\n" {
        return Err(PngError::Decode("missing PNG signature".into()));
    }
    let decoder = Decoder::new_with_limits(
        Cursor::new(bytes),
        Limits {
            bytes: limits.max_bytes,
        },
    );
    let mut reader = decoder
        .read_info()
        .map_err(|e| PngError::Decode(e.to_string()))?;

    let info = reader.info();
    let width = info.width;
    let height = info.height;
    let samples = info.color_type.samples();
    let bpp = samples * if info.bit_depth == BitDepth::Sixteen { 2 } else { 1 };
    limits
        .check_dimensions(width, height, bpp)
        .map_err(PngError::LimitsExceeded)?;

    let out_size = reader.output_buffer_size();
    if out_size > limits.max_bytes {
        return Err(PngError::LimitsExceeded(format!(
            "output buffer {out_size} exceeds max_bytes {}",
            limits.max_bytes
        )));
    }
    let mut buf = vec![0_u8; out_size];
    let out_info = reader
        .next_frame(&mut buf)
        .map_err(|e| PngError::Decode(e.to_string()))?;
    buf.truncate(out_info.buffer_size());

    let bit_depth = from_bit_depth(out_info.bit_depth);
    let color_type = match out_info.color_type {
        ColorType::Grayscale => PngColorType::Grey,
        ColorType::GrayscaleAlpha => PngColorType::GreyAlpha,
        ColorType::Rgb => PngColorType::Rgb,
        ColorType::Rgba => PngColorType::Rgba,
        ColorType::Indexed => {
            let info = reader.info();
            PngColorType::Indexed {
                palette_rgb: info.palette.as_deref().unwrap_or(&[]).to_vec(),
                trns_alpha: info.trns.as_deref().map(<[u8]>::to_vec),
            }
        }
    };

    Ok(DecodedPng {
        width: out_info.width,
        height: out_info.height,
        bit_depth,
        color_type,
        data: buf,
    })
}

fn sub_byte_scale_u8(bit_depth: u8, sample: u8) -> Result<u8, PngError> {
    match bit_depth {
        1 => Ok(sample * 255),
        2 => Ok(sample * 85),
        4 => Ok(sample * 17),
        other => Err(PngError::InvalidParameter(format!(
            "unsupported sub-byte bit depth {other}"
        ))),
    }
}

fn sub_byte_scale_u16(bit_depth: u8, sample: u8) -> Result<u16, PngError> {
    match bit_depth {
        1 => Ok(u16::from(sample) * 65535),
        2 => Ok(u16::from(sample) * 21845),
        4 => Ok(u16::from(sample) * 4369),
        other => Err(PngError::InvalidParameter(format!(
            "unsupported sub-byte bit depth {other}"
        ))),
    }
}

fn checked_expected_packed_len(width: usize, height: usize, bit_depth: u8) -> Result<(usize, usize), PngError> {
    if !matches!(bit_depth, 1 | 2 | 4 | 8) {
        return Err(PngError::InvalidParameter(format!(
            "unsupported packed bit depth {bit_depth}"
        )));
    }
    let bits_per_row = width
        .checked_mul(usize::from(bit_depth))
        .ok_or_else(|| PngError::InvalidParameter("PNG row bit count overflow".into()))?;
    let row_bytes = bits_per_row.div_ceil(8);
    let total = row_bytes
        .checked_mul(height)
        .ok_or_else(|| PngError::InvalidParameter("PNG packed byte count overflow".into()))?;
    Ok((row_bytes, total))
}

fn for_each_packed_sample<F>(
    data: &[u8],
    width: usize,
    height: usize,
    bit_depth: u8,
    mut emit: F,
) -> Result<(), PngError>
where
    F: FnMut(u8) -> Result<(), PngError>,
{
    let (row_bytes, expected_len) = checked_expected_packed_len(width, height, bit_depth)?;
    if data.len() != expected_len {
        return Err(PngError::InvalidParameter(format!(
            "packed PNG payload length mismatch: expected {expected_len}, got {}",
            data.len()
        )));
    }
    let bpp = usize::from(bit_depth);
    let mask = ((1_u16 << bit_depth) - 1) as u8;
    for y in 0..height {
        let row = &data[y * row_bytes..(y + 1) * row_bytes];
        for x in 0..width {
            let bit_idx = x * bpp;
            let byte = row[bit_idx / 8];
            let shift = 8 - bpp - (bit_idx % 8);
            emit((byte >> shift) & mask)?;
        }
    }
    Ok(())
}

/// Decodes PNG into a uniform plain `Image` (`U8` for `<= 8`-bit, native LE `U16` for 16-bit).
pub fn decode_png(bytes: &[u8], limits: &DecodeLimits) -> Result<Image, PngError> {
    let mut raw = decode_png_raw(bytes, limits)?;
    let w = raw.width as usize;
    let h = raw.height as usize;
    let px = w
        .checked_mul(h)
        .ok_or_else(|| PngError::InvalidParameter("PNG pixel count overflow".into()))?;

    if raw.bit_depth == 16 {
        let channels = match raw.color_type {
            PngColorType::Grey => 1,
            PngColorType::GreyAlpha => 2,
            PngColorType::Rgb => 3,
            PngColorType::Rgba => 4,
            PngColorType::Indexed { .. } => {
                return Err(PngError::Decode("invalid 16-bit indexed PNG".into()));
            }
        };
        let expected = px
            .checked_mul(channels as usize * 2)
            .ok_or_else(|| PngError::InvalidParameter("PNG 16-bit payload overflow".into()))?;
        if raw.data.len() != expected {
            return Err(PngError::Decode(format!(
                "16-bit PNG length mismatch: expected {expected}, got {}",
                raw.data.len()
            )));
        }
        for ch in raw.data.as_chunks_mut::<2>().0 {
            ch.swap(0, 1);
        }
        return Ok(Image {
            width: raw.width,
            height: raw.height,
            channels,
            sample: SampleFormat::U16,
            color: ColorTag::Srgb,
            data: raw.data,
        });
    }

    if let PngColorType::Indexed {
        palette_rgb,
        trns_alpha,
    } = &raw.color_type
    {
        let out_len = px
            .checked_mul(4)
            .ok_or_else(|| PngError::InvalidParameter("PNG RGBA8 buffer overflow".into()))?;
        let (_, expected_len) = checked_expected_packed_len(w, h, raw.bit_depth)?;
        if raw.data.len() != expected_len {
            return Err(PngError::InvalidParameter(format!(
                "packed PNG payload length mismatch: expected {expected_len}, got {}",
                raw.data.len()
            )));
        }
        let entries = (palette_rgb.len() / 3).min(256);
        let mut lut = [[0_u8; 4]; 256];
        for (idx, slot) in lut.iter_mut().enumerate().take(entries) {
            let base = idx * 3;
            let a = trns_alpha.as_ref().and_then(|t| t.get(idx).copied()).unwrap_or(255);
            *slot = [palette_rgb[base], palette_rgb[base + 1], palette_rgb[base + 2], a];
        }
        let mut rgba8 = vec![0_u8; out_len];
        if raw.bit_depth == 8 {
            if entries < 256 && raw.data.iter().any(|&s| usize::from(s) >= entries) {
                return Err(PngError::Decode("palette index out of range".into()));
            }
            for (&sample, dst) in raw.data.iter().zip(rgba8.as_chunks_mut::<4>().0) {
                *dst = lut[usize::from(sample)];
            }
        } else {
            let mut out_iter = rgba8.as_chunks_mut::<4>().0.iter_mut();
            for_each_packed_sample(&raw.data, w, h, raw.bit_depth, |sample| {
                let idx = usize::from(sample);
                if idx >= entries {
                    return Err(PngError::Decode("palette index out of range".into()));
                }
                if let Some(dst) = out_iter.next() {
                    *dst = lut[idx];
                }
                Ok(())
            })?;
        }
        return Ok(Image {
            width: raw.width,
            height: raw.height,
            channels: 4,
            sample: SampleFormat::U8,
            color: ColorTag::Srgb,
            data: rgba8,
        });
    }

    if matches!(raw.color_type, PngColorType::Grey) && matches!(raw.bit_depth, 1 | 2 | 4) {
        let mut expanded = Vec::with_capacity(px);
        let depth = raw.bit_depth;
        for_each_packed_sample(&raw.data, w, h, depth, |sample| {
            expanded.push(sub_byte_scale_u8(depth, sample)?);
            Ok(())
        })?;
        return Ok(Image {
            width: raw.width,
            height: raw.height,
            channels: 1,
            sample: SampleFormat::U8,
            color: ColorTag::Srgb,
            data: expanded,
        });
    }

    if raw.bit_depth != 8 {
        return Err(PngError::InvalidParameter(format!(
            "unsupported PNG bit depth {} for {:?}",
            raw.bit_depth, raw.color_type
        )));
    }
    let channels = match raw.color_type {
        PngColorType::Grey => 1,
        PngColorType::GreyAlpha => 2,
        PngColorType::Rgb => 3,
        PngColorType::Rgba => 4,
        PngColorType::Indexed { .. } => 4,
    };
    let expected = px
        .checked_mul(channels as usize)
        .ok_or_else(|| PngError::InvalidParameter("PNG 8-bit payload overflow".into()))?;
    if raw.data.len() != expected {
        return Err(PngError::Decode(format!(
            "8-bit PNG length mismatch: expected {expected}, got {}",
            raw.data.len()
        )));
    }
    Ok(Image {
        width: raw.width,
        height: raw.height,
        channels,
        sample: SampleFormat::U8,
        color: ColorTag::Srgb,
        data: raw.data,
    })
}

impl DecodedPng {
    /// Expands any PNG (1/2/4/8/16-bit, grey/grey-alpha/RGB/RGBA/indexed+tRNS) to native 16-bit RGBA
    /// tuples (`width * height * 4` `u16`s) matching `v * 257` for 8-bit values.
    pub fn to_rgba16(&self) -> Result<Vec<u16>, PngError> {
        let w = self.width as usize;
        let h = self.height as usize;
        let px = w
            .checked_mul(h)
            .ok_or_else(|| PngError::InvalidParameter("PNG pixel count overflow".into()))?;
        let out_len = px
            .checked_mul(4)
            .ok_or_else(|| PngError::InvalidParameter("PNG RGBA16 buffer overflow".into()))?;
        let check_len = |expected: usize| -> Result<(), PngError> {
            if self.data.len() != expected {
                return Err(PngError::InvalidParameter(format!(
                    "PNG payload length mismatch for {:?} @ {} bit: expected {expected}, got {}",
                    self.color_type,
                    self.bit_depth,
                    self.data.len()
                )));
            }
            Ok(())
        };

        let mut out = vec![0_u16; out_len];
        match &self.color_type {
            PngColorType::Rgba if self.bit_depth == 16 => {
                check_len(px * 8)?;
                for (ch, dst) in self.data.as_chunks::<2>().0.iter().zip(&mut out) {
                    *dst = u16::from_be_bytes([ch[0], ch[1]]);
                }
            }
            PngColorType::Rgba if self.bit_depth == 8 => {
                check_len(px * 4)?;
                for (&v, dst) in self.data.iter().zip(&mut out) {
                    *dst = u16::from(v) * 257;
                }
            }
            PngColorType::Rgb if self.bit_depth == 8 => {
                check_len(px * 3)?;
                for (px, dst) in self.data.as_chunks::<3>().0.iter().zip(out.as_chunks_mut::<4>().0) {
                    *dst = [
                        u16::from(px[0]) * 257,
                        u16::from(px[1]) * 257,
                        u16::from(px[2]) * 257,
                        0xFFFF,
                    ];
                }
            }
            PngColorType::Rgb if self.bit_depth == 16 => {
                check_len(px * 6)?;
                for (px, dst) in self.data.as_chunks::<6>().0.iter().zip(out.as_chunks_mut::<4>().0) {
                    *dst = [
                        u16::from_be_bytes([px[0], px[1]]),
                        u16::from_be_bytes([px[2], px[3]]),
                        u16::from_be_bytes([px[4], px[5]]),
                        0xFFFF,
                    ];
                }
            }
            PngColorType::Grey if matches!(self.bit_depth, 1 | 2 | 4) => {
                let depth = self.bit_depth;
                let mut out_iter = out.as_chunks_mut::<4>().0.iter_mut();
                for_each_packed_sample(&self.data, w, h, depth, |sample| {
                    let v = sub_byte_scale_u16(depth, sample)?;
                    if let Some(dst) = out_iter.next() {
                        *dst = [v, v, v, 0xFFFF];
                    }
                    Ok(())
                })?;
            }
            PngColorType::Grey if self.bit_depth == 8 => {
                check_len(px)?;
                for (&g, dst) in self.data.iter().zip(out.as_chunks_mut::<4>().0) {
                    let v = u16::from(g) * 257;
                    *dst = [v, v, v, 0xFFFF];
                }
            }
            PngColorType::Grey if self.bit_depth == 16 => {
                check_len(px * 2)?;
                for (ch, dst) in self.data.as_chunks::<2>().0.iter().zip(out.as_chunks_mut::<4>().0) {
                    let v = u16::from_be_bytes([ch[0], ch[1]]);
                    *dst = [v, v, v, 0xFFFF];
                }
            }
            PngColorType::GreyAlpha if self.bit_depth == 8 => {
                check_len(px * 2)?;
                for (px, dst) in self.data.as_chunks::<2>().0.iter().zip(out.as_chunks_mut::<4>().0) {
                    let g = u16::from(px[0]) * 257;
                    let a = u16::from(px[1]) * 257;
                    *dst = [g, g, g, a];
                }
            }
            PngColorType::GreyAlpha if self.bit_depth == 16 => {
                check_len(px * 4)?;
                for (px, dst) in self.data.as_chunks::<4>().0.iter().zip(out.as_chunks_mut::<4>().0) {
                    let g = u16::from_be_bytes([px[0], px[1]]);
                    let a = u16::from_be_bytes([px[2], px[3]]);
                    *dst = [g, g, g, a];
                }
            }
            PngColorType::Indexed {
                palette_rgb,
                trns_alpha,
            } => {
                let (_, expected_len) = checked_expected_packed_len(w, h, self.bit_depth)?;
                if self.data.len() != expected_len {
                    return Err(PngError::InvalidParameter(format!(
                        "packed PNG payload length mismatch: expected {expected_len}, got {}",
                        self.data.len()
                    )));
                }
                let entries = (palette_rgb.len() / 3).min(256);
                let mut lut = [[0_u16; 4]; 256];
                for (idx, slot) in lut.iter_mut().enumerate().take(entries) {
                    let base = idx * 3;
                    let a = trns_alpha.as_ref().and_then(|t| t.get(idx).copied()).unwrap_or(255);
                    *slot = [
                        u16::from(palette_rgb[base]) * 257,
                        u16::from(palette_rgb[base + 1]) * 257,
                        u16::from(palette_rgb[base + 2]) * 257,
                        u16::from(a) * 257,
                    ];
                }
                if self.bit_depth == 8 {
                    if entries < 256 && self.data.iter().any(|&s| usize::from(s) >= entries) {
                        return Err(PngError::Decode("palette index out of range".into()));
                    }
                    for (&sample, dst) in self.data.iter().zip(out.as_chunks_mut::<4>().0) {
                        *dst = lut[usize::from(sample)];
                    }
                } else {
                    let mut out_iter = out.as_chunks_mut::<4>().0.iter_mut();
                    for_each_packed_sample(&self.data, w, h, self.bit_depth, |sample| {
                        let idx = usize::from(sample);
                        if idx >= entries {
                            return Err(PngError::Decode("palette index out of range".into()));
                        }
                        if let Some(dst) = out_iter.next() {
                            *dst = lut[idx];
                        }
                        Ok(())
                    })?;
                }
            }
            _ => {
                return Err(PngError::InvalidParameter(format!(
                    "to_rgba16 unsupported combination: {:?} @ {} bit",
                    self.color_type, self.bit_depth
                )));
            }
        }
        Ok(out)
    }
}
