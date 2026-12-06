use std::path::Path;

use crate::error::TextError;

/// Single-channel coverage buffer (`0..=255`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoverageBuffer {
    pub width: usize,
    pub height: usize,
    pub data: Vec<u8>,
}

impl CoverageBuffer {
    pub fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            data: vec![0; width.saturating_mul(height)],
        }
    }

    pub fn clear(&mut self) {
        self.data.fill(0);
    }
}

/// RGBA8 image buffer (row-major, 4 bytes per pixel).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaImage {
    pub width: usize,
    pub height: usize,
    pub data: Vec<u8>,
}

impl RgbaImage {
    pub fn filled(width: usize, height: usize, rgba: [u8; 4]) -> Self {
        let mut data = vec![0u8; width.saturating_mul(height).saturating_mul(4)];
        for px in data.as_chunks_mut::<4>().0 {
            px.copy_from_slice(&rgba);
        }
        Self {
            width,
            height,
            data,
        }
    }

    pub fn blend_coverage(
        &mut self,
        dst_x: isize,
        dst_y: isize,
        cov_w: usize,
        cov_h: usize,
        cov: &[u8],
        rgba: [u8; 4],
    ) {
        if cov_w == 0 || cov_h == 0 || rgba[3] == 0 {
            return;
        }
        for sy in 0..cov_h {
            let py = dst_y + sy as isize;
            if py < 0 || py >= self.height as isize {
                continue;
            }
            let uy = py as usize;
            for sx in 0..cov_w {
                let px = dst_x + sx as isize;
                if px < 0 || px >= self.width as isize {
                    continue;
                }
                let ux = px as usize;
                let c = cov[sy * cov_w + sx] as u32;
                if c == 0 {
                    continue;
                }
                let alpha = (c * (rgba[3] as u32) + 127) / 255;
                if alpha == 0 {
                    continue;
                }
                let idx = (uy * self.width + ux) * 4;
                if alpha == 255 {
                    self.data[idx] = rgba[0];
                    self.data[idx + 1] = rgba[1];
                    self.data[idx + 2] = rgba[2];
                    self.data[idx + 3] = 255;
                } else {
                    let inv = 255 - alpha;
                    self.data[idx] =
                        (((rgba[0] as u32) * alpha + (self.data[idx] as u32) * inv + 127) / 255)
                            as u8;
                    self.data[idx + 1] = (((rgba[1] as u32) * alpha
                        + (self.data[idx + 1] as u32) * inv
                        + 127)
                        / 255) as u8;
                    self.data[idx + 2] = (((rgba[2] as u32) * alpha
                        + (self.data[idx + 2] as u32) * inv
                        + 127)
                        / 255) as u8;
                    self.data[idx + 3] = 255;
                }
            }
        }
    }
}

/// Summary of pixel comparison between two images.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageDiff {
    pub width: usize,
    pub height: usize,
    pub total_pixels: usize,
    pub bad_pixels: usize,
    pub max_diff: u8,
}

/// Compares two `RgbaImage`s across RGB channels.
/// If dimensions differ, returns `total_pixels = max_w * max_h`, `bad_pixels = total_pixels`, `max_diff = 255`.
pub fn diff_images(actual: &RgbaImage, expected: &RgbaImage, max_channel_tol: u8) -> ImageDiff {
    if actual.width != expected.width || actual.height != expected.height {
        let total = actual
            .width
            .max(expected.width)
            .saturating_mul(actual.height.max(expected.height))
            .max(1);
        return ImageDiff {
            width: actual.width,
            height: actual.height,
            total_pixels: total,
            bad_pixels: total,
            max_diff: 255,
        };
    }

    let total_pixels = actual.width * actual.height;
    let mut bad_pixels = 0usize;
    let mut max_diff = 0u8;

    for (pa, pe) in actual
        .data
        .as_chunks::<4>()
        .0
        .iter()
        .zip(expected.data.as_chunks::<4>().0.iter())
    {
        let dr = pa[0].abs_diff(pe[0]);
        let dg = pa[1].abs_diff(pe[1]);
        let db = pa[2].abs_diff(pe[2]);
        let m = dr.max(dg).max(db);
        if m > max_diff {
            max_diff = m;
        }
        if m > max_channel_tol {
            bad_pixels += 1;
        }
    }

    ImageDiff {
        width: actual.width,
        height: actual.height,
        total_pixels,
        bad_pixels,
        max_diff,
    }
}

/// Writes an `RgbaImage` as a binary P6 PPM file (RGB bytes).
pub fn write_ppm(path: &Path, img: &RgbaImage) -> Result<(), TextError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let header = format!("P6\n{} {}\n255\n", img.width, img.height);
    let mut bytes = Vec::with_capacity(header.len() + img.width * img.height * 3);
    bytes.extend_from_slice(header.as_bytes());
    for px in img.data.as_chunks::<4>().0 {
        bytes.push(px[0]);
        bytes.push(px[1]);
        bytes.push(px[2]);
    }
    std::fs::write(path, bytes)?;
    Ok(())
}

/// Reads a binary P6 PPM file into an `RgbaImage` (alpha = 255).
pub fn read_ppm(path: &Path) -> Result<RgbaImage, TextError> {
    let bytes = std::fs::read(path)
        .map_err(|e| TextError::Io(format!("failed to read {}: {e}", path.display())))?;
    parse_ppm(&bytes)
}

/// Parses binary P6 PPM bytes into an `RgbaImage`.
pub fn parse_ppm(bytes: &[u8]) -> Result<RgbaImage, TextError> {
    let mut pos = 0usize;
    let magic = next_ppm_token(bytes, &mut pos)?;
    if magic != b"P6" {
        return Err(TextError::Io("PPM magic must be P6".to_string()));
    }
    let w_tok = next_ppm_token(bytes, &mut pos)?;
    let h_tok = next_ppm_token(bytes, &mut pos)?;
    let max_tok = next_ppm_token(bytes, &mut pos)?;

    let width: usize = std::str::from_utf8(w_tok)
        .map_err(|_| TextError::Io("invalid PPM width".to_string()))?
        .parse()
        .map_err(|_| TextError::Io("invalid PPM width".to_string()))?;
    let height: usize = std::str::from_utf8(h_tok)
        .map_err(|_| TextError::Io("invalid PPM height".to_string()))?
        .parse()
        .map_err(|_| TextError::Io("invalid PPM height".to_string()))?;
    let max_val: usize = std::str::from_utf8(max_tok)
        .map_err(|_| TextError::Io("invalid PPM maxval".to_string()))?
        .parse()
        .map_err(|_| TextError::Io("invalid PPM maxval".to_string()))?;
    if max_val != 255 {
        return Err(TextError::Io("PPM maxval must be 255".to_string()));
    }

    // Consume single whitespace separator after maxval.
    if pos >= bytes.len() || !bytes[pos].is_ascii_whitespace() {
        return Err(TextError::Io("truncated PPM header".to_string()));
    }
    pos += 1;

    let expected_rgb = width
        .checked_mul(height)
        .and_then(|n| n.checked_mul(3))
        .ok_or_else(|| TextError::Io("PPM dimensions overflow".to_string()))?;
    if bytes.len() - pos != expected_rgb {
        return Err(TextError::Io(format!(
            "PPM payload length mismatch: expected {expected_rgb}, got {}",
            bytes.len() - pos
        )));
    }

    let mut data = Vec::with_capacity(width * height * 4);
    for rgb in bytes[pos..].as_chunks::<3>().0 {
        data.push(rgb[0]);
        data.push(rgb[1]);
        data.push(rgb[2]);
        data.push(255);
    }
    Ok(RgbaImage {
        width,
        height,
        data,
    })
}

fn next_ppm_token<'a>(bytes: &'a [u8], pos: &mut usize) -> Result<&'a [u8], TextError> {
    while *pos < bytes.len() {
        if bytes[*pos] == b'#' {
            while *pos < bytes.len() && bytes[*pos] != b'\n' {
                *pos += 1;
            }
        } else if bytes[*pos].is_ascii_whitespace() {
            *pos += 1;
        } else {
            break;
        }
    }
    let start = *pos;
    while *pos < bytes.len() && !bytes[*pos].is_ascii_whitespace() && bytes[*pos] != b'#' {
        *pos += 1;
    }
    if *pos == start {
        return Err(TextError::Io("unexpected EOF in PPM header".to_string()));
    }
    Ok(&bytes[start..*pos])
}
