//! Linear straight f32 RGBA buffer, bilinear sampling, linear float merge/blur, and PNG/EXR codecs backed by `mediaio`.

use std::fmt;

use foundation::f16::f16_to_f32;
use mediaio::exr::{
    ExrBounds, ExrChannel, ExrCompression, ExrImage, ExrLayer, ExrLayout, ExrSamples,
};
use mediaio::limits::DecodeLimits;
use threads::Pool;
use threads::prelude::*;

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
    WorkBudgetExceeded,
    CorruptPng(&'static str),
    CorruptExr(String),
    Color(String),
}

impl fmt::Display for ImageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDimensions => write!(f, "invalid image dimensions"),
            Self::BufferMismatch => write!(f, "pixel buffer size mismatch"),
            Self::InvalidValue => write!(f, "invalid compositor pixel or parameter"),
            Self::WorkBudgetExceeded => write!(f, "compositor rasterization work budget exceeded"),
            Self::CorruptPng(m) => write!(f, "corrupt PNG: {m}"),
            Self::CorruptExr(m) => write!(f, "corrupt EXR: {m}"),
            Self::Color(m) => write!(f, "color pipeline error: {m}"),
        }
    }
}

/// Linear-light floating-point compositing merge modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeMode {
    Over,
    Add,
    Multiply,
    Screen,
    Subtract,
    Max,
    Min,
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

#[inline(always)]
fn valid_pixel(p: &[f32; 4]) -> bool {
    p[0].is_finite() && p[1].is_finite() && p[2].is_finite() && p[3] >= 0.0 && p[3] <= 1.0
}

pub(crate) fn validate_pixels(
    width: usize,
    height: usize,
    pixels: &[[f32; 4]],
) -> Result<(), ImageError> {
    if width == 0 || height == 0 || width.checked_mul(height) != Some(pixels.len()) {
        return Err(ImageError::InvalidDimensions);
    }
    let valid = if pixels.len() >= 65_536 {
        Pool::shared().run(|| {
            pixels
                .par_chunks(16_384)
                .all(|chunk| chunk.iter().all(valid_pixel))
        })
    } else {
        pixels.iter().all(valid_pixel)
    };
    if !valid {
        return Err(ImageError::InvalidValue);
    }
    Ok(())
}

#[inline]
pub(crate) fn sample_bilinear_slice(
    width: usize,
    height: usize,
    pixels: &[[f32; 4]],
    x: f64,
    y: f64,
) -> [f32; 4] {
    if x < -0.5 || y < -0.5 || x > (width as f64 - 0.5) || y > (height as f64 - 0.5) {
        return [0.0, 0.0, 0.0, 0.0];
    }
    let fx = x.clamp(0.0, (width - 1) as f64);
    let fy = y.clamp(0.0, (height - 1) as f64);
    let x0 = fx.floor() as usize;
    let y0 = fy.floor() as usize;
    let x1 = (x0 + 1).min(width - 1);
    let y1 = (y0 + 1).min(height - 1);
    let tx = (fx - x0 as f64) as f32;
    let ty = (fy - y0 as f64) as f32;
    let p00 = pixels[y0 * width + x0];
    let p10 = pixels[y0 * width + x1];
    let p01 = pixels[y1 * width + x0];
    let p11 = pixels[y1 * width + x1];
    bilinear([p00, p10, p01, p11], tx, ty)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn composite_over_slices(
    width: usize,
    height: usize,
    bg: &[[f32; 4]],
    fg_w: usize,
    fg_h: usize,
    fg: &[[f32; 4]],
    dx: f64,
    dy: f64,
) -> Result<ImageRgba, ImageError> {
    validate_pixels(width, height, bg)?;
    validate_pixels(fg_w, fg_h, fg)?;
    if !dx.is_finite() || !dy.is_finite() {
        return Err(ImageError::InvalidValue);
    }
    if width != fg_w || height != fg_h {
        return Err(ImageError::InvalidDimensions);
    }
    let mut out = vec![[0.0_f32; 4]; bg.len()];
    if bg.len() >= 16_384 {
        Pool::shared().run(|| {
            out.par_chunks_mut(width)
                .enumerate()
                .for_each(|(y, dst_row)| {
                    let bg_row = &bg[y * width..(y + 1) * width];
                    let sy = y as f64 - dy;
                    for (x, (dst, &bgp)) in dst_row.iter_mut().zip(bg_row).enumerate() {
                        let fgp = sample_bilinear_slice(width, height, fg, x as f64 - dx, sy);
                        *dst = over(bgp, fgp);
                    }
                });
        });
    } else {
        for y in 0..height {
            let row = y * width;
            let sy = y as f64 - dy;
            for x in 0..width {
                let bgp = bg[row + x];
                let fgp = sample_bilinear_slice(width, height, fg, x as f64 - dx, sy);
                out[row + x] = over(bgp, fgp);
            }
        }
    }
    Ok(ImageRgba {
        width,
        height,
        pixels: out,
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn merge_slices(
    width: usize,
    height: usize,
    bg: &[[f32; 4]],
    fg_w: usize,
    fg_h: usize,
    fg: &[[f32; 4]],
    mode: MergeMode,
    mix: f32,
) -> Result<ImageRgba, ImageError> {
    validate_pixels(width, height, bg)?;
    validate_pixels(fg_w, fg_h, fg)?;
    if !mix.is_finite() || !(0.0..=1.0).contains(&mix) {
        return Err(ImageError::InvalidValue);
    }
    if width != fg_w || height != fg_h {
        return Err(ImageError::InvalidDimensions);
    }
    let mut pixels = vec![[0.0_f32; 4]; bg.len()];
    if bg.len() >= 16_384 {
        Pool::shared().run(|| {
            pixels
                .par_chunks_mut(4096)
                .zip(bg.par_chunks(4096))
                .zip(fg.par_chunks(4096))
                .for_each(|((dst, b_blk), f_blk)| {
                    for ((d, &b), &f) in dst.iter_mut().zip(b_blk).zip(f_blk) {
                        *d = merge_pixel(b, f, mode, mix);
                    }
                });
        });
    } else {
        for ((d, &b), &f) in pixels.iter_mut().zip(bg).zip(fg) {
            *d = merge_pixel(b, f, mode, mix);
        }
    }
    Ok(ImageRgba {
        width,
        height,
        pixels,
    })
}

impl ImageRgba {
    pub(crate) fn validate(&self) -> Result<(), ImageError> {
        validate_pixels(self.width, self.height, &self.pixels)
    }

    pub fn filled(
        width: usize,
        height: usize,
        max_dim: usize,
        rgba: [f32; 4],
    ) -> Result<Self, ImageError> {
        if width == 0 || height == 0 || width > max_dim || height > max_dim {
            return Err(ImageError::InvalidDimensions);
        }
        let count = width
            .checked_mul(height)
            .ok_or(ImageError::InvalidDimensions)?;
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

    pub fn from_pixels(
        width: usize,
        height: usize,
        max_dim: usize,
        pixels: Vec<[f32; 4]>,
    ) -> Result<Self, ImageError> {
        if width == 0 || height == 0 || width > max_dim || height > max_dim {
            return Err(ImageError::InvalidDimensions);
        }
        if width.checked_mul(height) != Some(pixels.len()) {
            return Err(ImageError::BufferMismatch);
        }
        let image = Self {
            width,
            height,
            pixels,
        };
        image.validate()?;
        Ok(image)
    }

    #[must_use]
    pub fn get(&self, x: usize, y: usize) -> [f32; 4] {
        self.pixels[y * self.width + x]
    }

    #[must_use]
    pub fn sample_bilinear(&self, x: f64, y: f64) -> [f32; 4] {
        sample_bilinear_slice(self.width, self.height, &self.pixels, x, y)
    }

    #[must_use]
    pub fn luma(&self, x: usize, y: usize) -> f64 {
        let p = self.get(x, y);
        0.2126 * f64::from(p[0]) + 0.7152 * f64::from(p[1]) + 0.0722 * f64::from(p[2])
    }

    pub fn composite_over(&self, fg: &Self, dx: f64, dy: f64) -> Result<Self, ImageError> {
        composite_over_slices(
            self.width,
            self.height,
            &self.pixels,
            fg.width,
            fg.height,
            &fg.pixels,
            dx,
            dy,
        )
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

    /// Merges `fg` over `self` (`bg`) in linear floating point without clamping HDR RGB values.
    pub fn merge_with(&self, fg: &Self, mode: MergeMode, mix: f32) -> Result<Self, ImageError> {
        merge_slices(
            self.width,
            self.height,
            &self.pixels,
            fg.width,
            fg.height,
            &fg.pixels,
            mode,
            mix,
        )
    }
}

/// Blends a single straight linear-float RGBA foreground pixel over a background pixel.
///
/// Preserves HDR (`> 1.0`) linear values while keeping alpha clamped in `[0.0, 1.0]`.
#[inline]
#[must_use]
pub fn merge_pixel(bg: [f32; 4], fg: [f32; 4], mode: MergeMode, mix: f32) -> [f32; 4] {
    let m = mix.clamp(0.0, 1.0);
    let af = fg[3].clamp(0.0, 1.0) * m;
    let ab = bg[3].clamp(0.0, 1.0);
    if mode == MergeMode::Add {
        let a_out = (ab + af).clamp(0.0, 1.0);
        if a_out == 0.0 {
            return [0.0; 4];
        }
        let inv_a = 1.0 / a_out;
        return [
            (bg[0] * ab + fg[0] * af) * inv_a,
            (bg[1] * ab + fg[1] * af) * inv_a,
            (bg[2] * ab + fg[2] * af) * inv_a,
            a_out,
        ];
    }

    let a_out = (af + ab * (1.0 - af)).clamp(0.0, 1.0);
    if a_out == 0.0 {
        return [0.0; 4];
    }
    let inv_a = 1.0 / a_out;
    let w_fg_only = af * (1.0 - ab);
    let w_bg_only = ab * (1.0 - af);
    let w_both = af * ab;

    let mut out = [0.0_f32; 4];
    for c in 0..3 {
        let b = bg[c];
        let f = fg[c];
        let blended = match mode {
            MergeMode::Over => f,
            MergeMode::Add => unreachable!(),
            MergeMode::Multiply => b * f,
            MergeMode::Screen => {
                if b <= 1.0 && f <= 1.0 {
                    b + f - b * f
                } else {
                    b.max(f)
                }
            }
            MergeMode::Subtract => (b - f).max(0.0),
            MergeMode::Max => b.max(f),
            MergeMode::Min => b.min(f),
        };
        out[c] = (w_fg_only * f + w_bg_only * b + w_both * blended) * inv_a;
    }
    out[3] = a_out;
    out
}

/// Applies a real separable 2-pass Gaussian blur in associated (premultiplied) linear float,
/// preserving HDR RGB values and avoiding edge color bleeding from transparent pixels.
pub fn apply_gaussian_blur(
    img: &ImageRgba,
    sigma_x: f32,
    sigma_y: f32,
) -> Result<ImageRgba, ImageError> {
    apply_gaussian_blur_slice(img.width, img.height, &img.pixels, sigma_x, sigma_y)
}

pub(crate) fn apply_gaussian_blur_slice(
    w: usize,
    h: usize,
    src_pixels: &[[f32; 4]],
    sigma_x: f32,
    sigma_y: f32,
) -> Result<ImageRgba, ImageError> {
    validate_pixels(w, h, src_pixels)?;
    if !sigma_x.is_finite()
        || !sigma_y.is_finite()
        || !(0.0..=256.0).contains(&sigma_x)
        || !(0.0..=256.0).contains(&sigma_y)
    {
        return Err(ImageError::InvalidValue);
    }
    if sigma_x == 0.0 && sigma_y == 0.0 {
        return Ok(ImageRgba {
            width: w,
            height: h,
            pixels: src_pixels.to_vec(),
        });
    }

    let n = w * h;
    let use_par = n >= 16_384;

    // Premultiply RGB by alpha so transparent pixels do not tint opaque edges.
    let mut premul = vec![[0.0_f32; 4]; n];
    if use_par {
        Pool::shared().run(|| {
            premul
                .par_chunks_mut(4096)
                .zip(src_pixels.par_chunks(4096))
                .for_each(|(dst, src)| {
                    for (d, &p) in dst.iter_mut().zip(src) {
                        *d = [p[0] * p[3], p[1] * p[3], p[2] * p[3], p[3]];
                    }
                });
        });
    } else {
        for (d, &p) in premul.iter_mut().zip(src_pixels) {
            *d = [p[0] * p[3], p[1] * p[3], p[2] * p[3], p[3]];
        }
    }

    // Horizontal pass
    let mut horiz = vec![[0.0_f32; 4]; n];
    if sigma_x > 0.0 {
        let kernel = gaussian_kernel_1d(sigma_x);
        let radius = (kernel.len() / 2) as isize;
        let max_x = (w - 1) as isize;
        let horiz_row = |dst_row: &mut [[f32; 4]], src_row: &[[f32; 4]]| {
            let rad_u = radius as usize;
            let inner_start = rad_u.min(w);
            let inner_end = w.saturating_sub(rad_u).max(inner_start);
            for (x, dst_px) in dst_row[..inner_start].iter_mut().enumerate() {
                let mut acc = [0.0_f32; 4];
                for (ki, &weight) in kernel.iter().enumerate() {
                    let sx = (x as isize + ki as isize - radius).clamp(0, max_x) as usize;
                    let p = src_row[sx];
                    acc[0] += p[0] * weight;
                    acc[1] += p[1] * weight;
                    acc[2] += p[2] * weight;
                    acc[3] += p[3] * weight;
                }
                *dst_px = acc;
            }
            for (off, dst_px) in dst_row[inner_start..inner_end].iter_mut().enumerate() {
                let base = inner_start + off - rad_u;
                let mut acc = [0.0_f32; 4];
                for (ki, &weight) in kernel.iter().enumerate() {
                    let p = src_row[base + ki];
                    acc[0] += p[0] * weight;
                    acc[1] += p[1] * weight;
                    acc[2] += p[2] * weight;
                    acc[3] += p[3] * weight;
                }
                *dst_px = acc;
            }
            for (off, dst_px) in dst_row[inner_end..].iter_mut().enumerate() {
                let x = inner_end + off;
                let mut acc = [0.0_f32; 4];
                for (ki, &weight) in kernel.iter().enumerate() {
                    let sx = (x as isize + ki as isize - radius).clamp(0, max_x) as usize;
                    let p = src_row[sx];
                    acc[0] += p[0] * weight;
                    acc[1] += p[1] * weight;
                    acc[2] += p[2] * weight;
                    acc[3] += p[3] * weight;
                }
                *dst_px = acc;
            }
        };
        if use_par {
            Pool::shared().run(|| {
                horiz
                    .par_chunks_mut(w)
                    .zip(premul.par_chunks(w))
                    .for_each(|(dst_row, src_row)| horiz_row(dst_row, src_row));
            });
        } else {
            for (dst_row, src_row) in horiz.chunks_exact_mut(w).zip(premul.chunks_exact(w)) {
                horiz_row(dst_row, src_row);
            }
        }
    } else {
        horiz.copy_from_slice(&premul);
    }

    // Vertical pass (row-streaming in exact `ki` order for bit-exact parity) + unpremultiply.
    if sigma_y > 0.0 {
        let kernel = gaussian_kernel_1d(sigma_y);
        let radius = (kernel.len() / 2) as isize;
        let max_y = (h - 1) as isize;
        let vert_row = |y: usize, dst_row: &mut [[f32; 4]]| {
            dst_row.fill([0.0_f32; 4]);
            for (ki, &weight) in kernel.iter().enumerate() {
                let sy = (y as isize + ki as isize - radius).clamp(0, max_y) as usize;
                let src_row = &horiz[sy * w..(sy + 1) * w];
                for (acc, &p) in dst_row.iter_mut().zip(src_row) {
                    acc[0] += p[0] * weight;
                    acc[1] += p[1] * weight;
                    acc[2] += p[2] * weight;
                    acc[3] += p[3] * weight;
                }
            }
            for p in dst_row {
                let alpha = p[3].clamp(0.0, 1.0);
                if alpha > 0.0 {
                    let inv = 1.0 / alpha;
                    p[0] *= inv;
                    p[1] *= inv;
                    p[2] *= inv;
                    p[3] = alpha;
                } else {
                    *p = [0.0; 4];
                }
            }
        };
        if use_par {
            Pool::shared().run(|| {
                premul
                    .par_chunks_mut(w)
                    .enumerate()
                    .for_each(|(y, dst_row)| vert_row(y, dst_row));
            });
        } else {
            for (y, dst_row) in premul.chunks_exact_mut(w).enumerate() {
                vert_row(y, dst_row);
            }
        }
    } else {
        for (dst, &p) in premul.iter_mut().zip(&horiz) {
            let alpha = p[3].clamp(0.0, 1.0);
            if alpha > 0.0 {
                let inv = 1.0 / alpha;
                *dst = [p[0] * inv, p[1] * inv, p[2] * inv, alpha];
            } else {
                *dst = [0.0; 4];
            }
        }
    }

    Ok(ImageRgba {
        width: w,
        height: h,
        pixels: premul,
    })
}

fn gaussian_kernel_1d(sigma: f32) -> Vec<f32> {
    let radius = (3.0 * f64::from(sigma)).ceil().max(1.0) as usize;
    let len = radius * 2 + 1;
    let inv_two_sigma2 = 1.0 / (2.0 * f64::from(sigma) * f64::from(sigma));
    let mut weights = Vec::with_capacity(len);
    let mut sum = 0.0_f64;
    for i in 0..len {
        let d = (i as isize - radius as isize) as f64;
        let w = (-d * d * inv_two_sigma2).exp();
        weights.push(w);
        sum += w;
    }
    weights.into_iter().map(|w| (w / sum) as f32).collect()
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
    let img = mediaio::png::decode_png(bytes, &DecodeLimits::standard_4k())
        .map_err(|_| ImageError::CorruptPng("mediaio PNG decode failed"))?;
    if img.channels != 4 || img.sample != mediaio::image::SampleFormat::U8 {
        return Err(ImageError::CorruptPng("unsupported PNG format"));
    }
    let px = img.data.as_chunks::<4>().0.to_vec();
    Ok((img.width as usize, img.height as usize, px))
}

/// Encodes an [`ImageRgba`] into lossless 32-bit float (`f32`) OpenEXR bytes (`ZIP16` compression).
///
/// Preserves full HDR (`> 1.0`) and sub-unit floating-point precision bit-for-bit.
pub fn encode_exr(img: &ImageRgba) -> Result<Vec<u8>, ImageError> {
    encode_exr_with_compression(img, ExrCompression::Zip16)
}

/// Encodes an [`ImageRgba`] into 32-bit float (`f32`) OpenEXR bytes using the requested lossless compression.
pub fn encode_exr_with_compression(
    img: &ImageRgba,
    compression: ExrCompression,
) -> Result<Vec<u8>, ImageError> {
    img.validate()?;
    let w = u32::try_from(img.width).map_err(|_| ImageError::InvalidDimensions)?;
    let h = u32::try_from(img.height).map_err(|_| ImageError::InvalidDimensions)?;
    let n = img.pixels.len();

    let mut r = Vec::with_capacity(n);
    let mut g = Vec::with_capacity(n);
    let mut b = Vec::with_capacity(n);
    let mut a = Vec::with_capacity(n);
    for p in &img.pixels {
        r.push(p[0].to_bits());
        g.push(p[1].to_bits());
        b.push(p[2].to_bits());
        a.push(p[3].to_bits());
    }

    let exr = ExrImage {
        display_window: ExrBounds {
            min_x: 0,
            min_y: 0,
            width: w,
            height: h,
        },
        layers: vec![ExrLayer {
            name: None,
            data_position: (0, 0),
            width: w,
            height: h,
            compression,
            layout: ExrLayout::Scanlines,
            channels: vec![
                ExrChannel {
                    name: "R".to_string(),
                    samples: ExrSamples::F32Bits(r),
                },
                ExrChannel {
                    name: "G".to_string(),
                    samples: ExrSamples::F32Bits(g),
                },
                ExrChannel {
                    name: "B".to_string(),
                    samples: ExrSamples::F32Bits(b),
                },
                ExrChannel {
                    name: "A".to_string(),
                    samples: ExrSamples::F32Bits(a),
                },
            ],
        }],
    };

    mediaio::exr::encode_exr(&exr).map_err(|e| ImageError::CorruptExr(e.to_string()))
}

/// Decodes OpenEXR bytes (`f32` or `f16` R/G/B[/A] channels) into a linear float [`ImageRgba`]
/// using `DecodeLimits::standard_4k()`.
pub fn decode_exr(bytes: &[u8]) -> Result<ImageRgba, ImageError> {
    decode_exr_with_limits(bytes, &DecodeLimits::standard_4k())
}

/// Decodes OpenEXR bytes (`f32` or `f16` R/G/B[/A] channels) into a linear float [`ImageRgba`]
/// enforcing explicit `mediaio` decode limits.
pub fn decode_exr_with_limits(
    bytes: &[u8],
    limits: &DecodeLimits,
) -> Result<ImageRgba, ImageError> {
    let exr = mediaio::exr::decode_exr(bytes, limits)
        .map_err(|e| ImageError::CorruptExr(e.to_string()))?;
    let layer = exr
        .layers
        .first()
        .ok_or_else(|| ImageError::CorruptExr("EXR contains no layers".to_string()))?;
    let img = ImageRgba {
        width: layer.width as usize,
        height: layer.height as usize,
        pixels: exr_layer_pixels(layer)?.collect(),
    };
    img.validate()?;
    Ok(img)
}

/// Places one exactly named, straight-alpha EXR layer on its transparent display window.
///
/// The caller must supply unassociated RGB. No alpha association is inferred or converted.
/// RGB and optional A accept half or full floats. Missing alpha is opaque within the data
/// window. Limits apply to both windows, and clipped samples must still be valid.
pub fn place_straight_exr_layer(
    exr: &ExrImage,
    name: &str,
    limits: &DecodeLimits,
) -> Result<ImageRgba, ImageError> {
    let mut matches = exr
        .layers
        .iter()
        .filter(|l| l.name.as_deref() == Some(name));
    let layer = matches
        .next()
        .ok_or_else(|| ImageError::CorruptExr(format!("missing EXR layer '{name}'")))?;
    if matches.next().is_some() {
        return Err(ImageError::CorruptExr(format!(
            "ambiguous EXR layer '{name}'"
        )));
    }

    let display = exr.display_window;
    for (w, h) in [(layer.width, layer.height), (display.width, display.height)] {
        limits
            .check_dimensions(w, h, size_of::<[f32; 4]>())
            .map_err(ImageError::CorruptExr)?;
    }
    let pixels = exr_layer_pixels(layer)?;
    let offset = |data: i32, origin: i32| {
        i64::from(data)
            .checked_sub(i64::from(origin))
            .ok_or(ImageError::InvalidDimensions)
    };
    let dx = offset(layer.data_position.0, display.min_x)?;
    let dy = offset(layer.data_position.1, display.min_y)?;
    let width = display.width as usize;
    let height = display.height as usize;
    let max_dim = limits.max_width.max(limits.max_height) as usize;
    let mut canvas = ImageRgba::filled(width, height, max_dim, [0.0; 4])?;
    let coordinates = (0..layer.height).flat_map(|y| (0..layer.width).map(move |x| (x, y)));
    for ((x, y), pixel) in coordinates.zip(pixels) {
        if !valid_pixel(&pixel) {
            return Err(ImageError::InvalidValue);
        }
        let x = dx
            .checked_add(i64::from(x))
            .ok_or(ImageError::InvalidDimensions)?;
        let y = dy
            .checked_add(i64::from(y))
            .ok_or(ImageError::InvalidDimensions)?;
        if (0..i64::from(display.width)).contains(&x) && (0..i64::from(display.height)).contains(&y)
        {
            canvas.pixels[y as usize * width + x as usize] = pixel;
        }
    }
    Ok(canvas)
}

// Borrow the planes so all selected channel lengths are checked before allocating pixels.
enum FloatChannel<'a> {
    Half(&'a [u16]),
    Full(&'a [u32]),
}

impl FloatChannel<'_> {
    fn sample(&self, index: usize) -> f32 {
        match self {
            Self::Half(bits) => f16_to_f32(bits[index]),
            Self::Full(bits) => f32::from_bits(bits[index]),
        }
    }
}

fn exr_layer_pixels(layer: &ExrLayer) -> Result<impl Iterator<Item = [f32; 4]> + '_, ImageError> {
    let width = layer.width as usize;
    let height = layer.height as usize;
    let count = width
        .checked_mul(height)
        .ok_or(ImageError::InvalidDimensions)?;

    let extract = |names: &[&str]| -> Result<Option<FloatChannel<'_>>, ImageError> {
        let Some(ch) = layer
            .channels
            .iter()
            .find(|c| names.iter().any(|n| c.name == *n))
        else {
            return Ok(None);
        };
        let (len, channel) = match &ch.samples {
            ExrSamples::F32Bits(bits) => (bits.len(), FloatChannel::Full(bits)),
            ExrSamples::F16Bits(bits) => (bits.len(), FloatChannel::Half(bits)),
            ExrSamples::U32(_) => {
                return Err(ImageError::CorruptExr(format!(
                    "unsupported u32 sample format in channel '{}'",
                    ch.name
                )));
            }
        };
        if len != count {
            return Err(ImageError::BufferMismatch);
        }
        Ok(Some(channel))
    };

    let r = extract(&["R", "r"])?
        .ok_or_else(|| ImageError::CorruptExr("EXR layer missing R channel".to_string()))?;
    let g = extract(&["G", "g"])?
        .ok_or_else(|| ImageError::CorruptExr("EXR layer missing G channel".to_string()))?;
    let b = extract(&["B", "b"])?
        .ok_or_else(|| ImageError::CorruptExr("EXR layer missing B channel".to_string()))?;
    let a = extract(&["A", "a"])?;

    Ok((0..count).map(move |i| {
        let alpha = a.as_ref().map_or(1.0, |v| v.sample(i));
        [r.sample(i), g.sample(i), b.sample(i), alpha]
    }))
}
