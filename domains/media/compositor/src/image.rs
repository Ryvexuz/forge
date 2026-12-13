//! Linear straight f32 RGBA buffer, bilinear sampling, Over blend, and PNG codec backed by `mediaio::png`.

use std::fmt;

#[derive(Debug, Clone, PartialEq)]
pub struct ImageRgba {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<[f32; 4]>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageError {
    InvalidDimensions,
    BufferMismatch,
    InvalidValue,
    CorruptPng(&'static str),
}

impl fmt::Display for ImageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDimensions => write!(f, "invalid image dimensions"),
            Self::BufferMismatch => write!(f, "pixel buffer size mismatch"),
            Self::InvalidValue => write!(f, "invalid compositor pixel or parameter"),
            Self::CorruptPng(m) => write!(f, "corrupt PNG: {m}"),
        }
    }
}

impl std::error::Error for ImageError {}

/// Interpolate associated color, then return straight RGBA as used by the graph.
/// A keyed-out neighbor must not tint a partially covered foreground.
#[inline]
pub(crate) fn bilinear(
    [mut p00, mut p10, mut p01, mut p11]: [[f32; 4]; 4],
    tx: f32,
    ty: f32,
) -> [f32; 4] {
    for p in [&mut p00, &mut p10, &mut p01, &mut p11] {
        let alpha = p[3];
        for c in &mut p[..3] {
            *c *= alpha;
        }
    }
    let mut out = [0.0; 4];
    for c in 0..4 {
        let top = p00[c] * (1.0 - tx) + p10[c] * tx;
        let bottom = p01[c] * (1.0 - tx) + p11[c] * tx;
        out[c] = top * (1.0 - ty) + bottom * ty;
    }
    let alpha = out[3];
    if alpha > 0.0 {
        for c in &mut out[..3] {
            *c /= alpha;
        }
    }
    out
}

#[inline]
pub(crate) fn over(bg: [f32; 4], fg: [f32; 4]) -> [f32; 4] {
    let a = fg[3].clamp(0.0, 1.0);
    let b = bg[3].clamp(0.0, 1.0) * (1.0 - a);
    let alpha = a + b;
    if alpha == 0.0 {
        return [0.0; 4];
    }
    let channel = |i: usize| ((fg[i] * a + bg[i] * b) / alpha).clamp(0.0, 1.0);
    [channel(0), channel(1), channel(2), alpha]
}

impl ImageRgba {
    pub(crate) fn validate(&self) -> Result<(), ImageError> {
        if self.width == 0 || self.height == 0 ||
            self.width.checked_mul(self.height) != Some(self.pixels.len()) {
            return Err(ImageError::InvalidDimensions);
        }
        if self.pixels.iter().any(|p| !p.iter().all(|c| c.is_finite()) || !(0.0..=1.0).contains(&p[3])) {
            return Err(ImageError::InvalidValue);
        }
        Ok(())
    }

    pub fn filled(width: usize, height: usize, max_dim: usize, rgba: [f32; 4]) -> Result<Self, ImageError> {
        if width == 0 || height == 0 || width > max_dim || height > max_dim {
            return Err(ImageError::InvalidDimensions);
        }
        let count = width.checked_mul(height).ok_or(ImageError::InvalidDimensions)?;
        if count > isize::MAX as usize / size_of::<[f32; 4]>() {
            return Err(ImageError::InvalidDimensions);
        }
        if rgba.iter().any(|c| !c.is_finite()) || !(0.0..=1.0).contains(&rgba[3]) {
            return Err(ImageError::BufferMismatch);
        }
        Ok(Self {
            width,
            height,
            pixels: vec![rgba; count],
        })
    }

    pub fn from_pixels(width: usize, height: usize, max_dim: usize, pixels: Vec<[f32; 4]>) -> Result<Self, ImageError> {
        if width == 0 || height == 0 || width > max_dim || height > max_dim {
            return Err(ImageError::InvalidDimensions);
        }
        if width.checked_mul(height) != Some(pixels.len()) {
            return Err(ImageError::BufferMismatch);
        }
        let image = Self { width, height, pixels };
        image.validate()?;
        Ok(image)
    }

    #[must_use]
    pub fn get(&self, x: usize, y: usize) -> [f32; 4] {
        self.pixels[y * self.width + x]
    }

    #[must_use]
    pub fn sample_bilinear(&self, x: f64, y: f64) -> [f32; 4] {
        if x < -0.5 || y < -0.5 || x > (self.width as f64 - 0.5) || y > (self.height as f64 - 0.5) {
            return [0.0, 0.0, 0.0, 0.0];
        }
        let fx = x.clamp(0.0, (self.width - 1) as f64);
        let fy = y.clamp(0.0, (self.height - 1) as f64);
        let x0 = fx.floor() as usize;
        let y0 = fy.floor() as usize;
        let x1 = (x0 + 1).min(self.width - 1);
        let y1 = (y0 + 1).min(self.height - 1);
        let tx = (fx - x0 as f64) as f32;
        let ty = (fy - y0 as f64) as f32;
        let p00 = self.get(x0, y0);
        let p10 = self.get(x1, y0);
        let p01 = self.get(x0, y1);
        let p11 = self.get(x1, y1);
        bilinear([p00, p10, p01, p11], tx, ty)
    }

    #[must_use]
    pub fn luma(&self, x: usize, y: usize) -> f64 {
        let p = self.get(x, y);
        0.2126 * f64::from(p[0]) + 0.7152 * f64::from(p[1]) + 0.0722 * f64::from(p[2])
    }

    pub fn composite_over(&self, fg: &Self, dx: f64, dy: f64) -> Result<Self, ImageError> {
        self.validate()?;
        fg.validate()?;
        if !dx.is_finite() || !dy.is_finite() {
            return Err(ImageError::InvalidValue);
        }
        if self.width != fg.width || self.height != fg.height {
            return Err(ImageError::InvalidDimensions);
        }
        let mut out = Vec::with_capacity(self.pixels.len());
        for y in 0..self.height {
            for x in 0..self.width {
                let bgp = self.get(x, y);
                let fgp = fg.sample_bilinear(x as f64 - dx, y as f64 - dy);
                out.push(over(bgp, fgp));
            }
        }
        Ok(Self {
            width: self.width,
            height: self.height,
            pixels: out,
        })
    }

    #[must_use]
    pub fn to_rgba8(&self) -> Vec<[u8; 4]> {
        self.pixels
            .iter()
            .map(|p| {
                [
                    (p[0].clamp(0.0, 1.0) * 255.0).round() as u8,
                    (p[1].clamp(0.0, 1.0) * 255.0).round() as u8,
                    (p[2].clamp(0.0, 1.0) * 255.0).round() as u8,
                    (p[3].clamp(0.0, 1.0) * 255.0).round() as u8,
                ]
            })
            .collect()
    }
}

pub use foundation::hash::fnv1a64;

pub fn encode_png(img: &ImageRgba) -> Vec<u8> {
    let rgba8 = img.to_rgba8();
    let mut flat = Vec::with_capacity(rgba8.len() * 4);
    for px in &rgba8 {
        flat.extend_from_slice(px);
    }
    mediaio::export_rgba_png_bytes(img.width as u32, img.height as u32, &flat)
        .expect("valid compositor ImageRgba PNG")
}

pub fn decode_png(bytes: &[u8]) -> Result<(usize, usize, Vec<[u8; 4]>), ImageError> {
    let img = mediaio::png::decode_png(bytes, &mediaio::limits::DecodeLimits::standard_4k())
        .map_err(|_| ImageError::CorruptPng("mediaio PNG decode failed"))?;
    if img.channels != 4 || img.sample != mediaio::image::SampleFormat::U8 {
        return Err(ImageError::CorruptPng("unsupported PNG format"));
    }
    let px = img
        .data
        .as_chunks::<4>()
        .0
        .to_vec();
    Ok((img.width as usize, img.height as usize, px))
}
