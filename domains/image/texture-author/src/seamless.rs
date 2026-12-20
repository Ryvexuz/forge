//! Seamless / tileable texture utilities for linear `f32` RGBA buffers.
//!
//! Provides wrap-edge seam error measurement, toroidal half-offset shifting,
//! and smoothstep cross-blending to make arbitrary linear RGBA textures tileable.

use std::fmt;

/// Errors returned by seamless texture buffer validation and tiling operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeamlessError {
    /// Width or height is zero, exceeds `max_dim`, or overflows `width * height`.
    InvalidDimensions,
    /// Pixel buffer length does not equal `width * height`.
    LengthMismatch,
    /// Pixel at the given linear index contains a non-finite (`NaN` or `±Inf`) channel.
    NonFinite(usize),
    /// Blend width is out of the valid range `1..=min(width, height) / 2`.
    BadBlend(usize),
}

impl fmt::Display for SeamlessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDimensions => {
                write!(f, "texture dimensions must be non-zero and within max_dim")
            }
            Self::LengthMismatch => {
                write!(f, "pixel buffer length does not match width * height")
            }
            Self::NonFinite(idx) => {
                write!(f, "non-finite channel value at pixel index {idx}")
            }
            Self::BadBlend(blend_px) => {
                write!(
                    f,
                    "invalid blend width {blend_px}: must be in 1..=min(width, height) / 2"
                )
            }
        }
    }
}

impl std::error::Error for SeamlessError {}

/// Linear `f32` RGBA texture buffer stored in row-major order (`y * width + x`).
#[derive(Debug, Clone, PartialEq)]
pub struct TexBuf {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<[f32; 4]>,
}

impl TexBuf {
    /// Constructs a validated linear RGBA texture buffer.
    ///
    /// Rejects zero dimensions, dimensions exceeding `max_dim`, dimension multiplication
    /// overflow, pixel-count mismatches, and any non-finite (`NaN` or `±Inf`) channel.
    pub fn new(
        width: usize,
        height: usize,
        max_dim: usize,
        pixels: Vec<[f32; 4]>,
    ) -> Result<Self, SeamlessError> {
        if width == 0 || height == 0 || max_dim == 0 || width > max_dim || height > max_dim {
            return Err(SeamlessError::InvalidDimensions);
        }
        let expected = width
            .checked_mul(height)
            .ok_or(SeamlessError::InvalidDimensions)?;
        if pixels.len() != expected {
            return Err(SeamlessError::LengthMismatch);
        }
        for (idx, px) in pixels.iter().enumerate() {
            if !px.iter().all(|c| c.is_finite()) {
                return Err(SeamlessError::NonFinite(idx));
            }
        }
        Ok(Self {
            width,
            height,
            pixels,
        })
    }

    /// Validates internal invariants (non-zero dimensions, matching length, finite channels).
    pub fn validate(&self) -> Result<(), SeamlessError> {
        if self.width == 0 || self.height == 0 {
            return Err(SeamlessError::InvalidDimensions);
        }
        let expected = self
            .width
            .checked_mul(self.height)
            .ok_or(SeamlessError::InvalidDimensions)?;
        if self.pixels.len() != expected {
            return Err(SeamlessError::LengthMismatch);
        }
        for (idx, px) in self.pixels.iter().enumerate() {
            if !px.iter().all(|c| c.is_finite()) {
                return Err(SeamlessError::NonFinite(idx));
            }
        }
        Ok(())
    }

    /// Returns the pixel at `(x, y)` if in bounds.
    #[must_use]
    pub fn get(&self, x: usize, y: usize) -> Option<[f32; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let idx = y.checked_mul(self.width)?.checked_add(x)?;
        self.pixels.get(idx).copied()
    }
}

/// Computes the root-mean-square (RMS) channel difference across both wrap edges.
///
/// Compares the left column (`x = 0`) against the right column (`x = width - 1`)
/// when `width > 1`, and the top row (`y = 0`) against the bottom row (`y = height - 1`)
/// when `height > 1`, across all 4 RGBA channels.
///
/// Returns `0.0` for `1x1` textures or malformed buffers with zero/mismatched dimensions.
#[must_use]
pub fn seam_error(tex: &TexBuf) -> f64 {
    let (w, h) = (tex.width, tex.height);
    if w == 0 || h == 0 || w.checked_mul(h) != Some(tex.pixels.len()) {
        return 0.0;
    }

    let mut sum_sq = 0.0_f64;
    let mut sample_count: usize = 0;

    if w > 1 {
        for y in 0..h {
            let left = tex.pixels[y * w];
            let right = tex.pixels[y * w + (w - 1)];
            for c in 0..4 {
                let d = f64::from(left[c]) - f64::from(right[c]);
                sum_sq += d * d;
            }
        }
        sample_count += h * 4;
    }

    if h > 1 {
        let last_row = (h - 1) * w;
        for x in 0..w {
            let top = tex.pixels[x];
            let bottom = tex.pixels[last_row + x];
            for c in 0..4 {
                let d = f64::from(top[c]) - f64::from(bottom[c]);
                sum_sq += d * d;
            }
        }
        sample_count += w * 4;
    }

    if sample_count == 0 {
        return 0.0;
    }

    (sum_sq / sample_count as f64).sqrt()
}

/// Toroidally offsets `tex` by `(width / 2, height / 2)`, moving the original wrap edges
/// into the interior of the image.
///
/// For even dimensions, applying `offset_half` twice is the exact identity.
/// For `width == 1` or `height == 1`, that axis has shift `0` and is left unchanged.
#[must_use]
pub fn offset_half(tex: &TexBuf) -> TexBuf {
    let (w, h) = (tex.width, tex.height);
    if w == 0 || h == 0 || w.checked_mul(h) != Some(tex.pixels.len()) {
        return tex.clone();
    }

    let dx = w / 2;
    let dy = h / 2;
    let mut pixels = vec![[0.0_f32; 4]; tex.pixels.len()];

    for y in 0..h {
        let sy = (y + dy) % h;
        let dst_row = y * w;
        let src_row = sy * w;
        for x in 0..w {
            let sx = (x + dx) % w;
            pixels[dst_row + x] = tex.pixels[src_row + sx];
        }
    }

    TexBuf {
        width: w,
        height: h,
        pixels,
    }
}

/// Makes `tex` tileable by cross-blending it with its half-offset copy using a smoothstep
/// weight over a `blend_px`-wide border band.
///
/// Pixels at the outer wrap edges take weight `0.0` (100% half-offset copy, where adjacent
/// interior pixels meet seamlessly), smoothly transitioning to weight `1.0` (100% original)
/// at distance `>= blend_px` from every edge.
///
/// Requires `1 <= blend_px <= min(width, height) / 2`.
pub fn make_tileable(tex: &TexBuf, blend_px: usize) -> Result<TexBuf, SeamlessError> {
    tex.validate()?;

    let (w, h) = (tex.width, tex.height);
    let max_blend = w.min(h) / 2;
    if blend_px == 0 || blend_px > max_blend {
        return Err(SeamlessError::BadBlend(blend_px));
    }

    let half = offset_half(tex);
    let inv_blend = 1.0_f64 / blend_px as f64;
    let mut pixels = vec![[0.0_f32; 4]; tex.pixels.len()];

    for y in 0..h {
        let dy_edge = y.min(h - 1 - y);
        let wy = smoothstep((dy_edge as f64 * inv_blend).clamp(0.0, 1.0));
        let row = y * w;
        for x in 0..w {
            let dx_edge = x.min(w - 1 - x);
            let wx = smoothstep((dx_edge as f64 * inv_blend).clamp(0.0, 1.0));
            let weight = wx * wy;

            let idx = row + x;
            let orig_px = tex.pixels[idx];
            let half_px = half.pixels[idx];
            pixels[idx] = [
                lerp_f32(half_px[0], orig_px[0], weight),
                lerp_f32(half_px[1], orig_px[1], weight),
                lerp_f32(half_px[2], orig_px[2], weight),
                lerp_f32(half_px[3], orig_px[3], weight),
            ];
        }
    }

    Ok(TexBuf {
        width: w,
        height: h,
        pixels,
    })
}

#[inline]
fn smoothstep(t: f64) -> f64 {
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn lerp_f32(a: f32, b: f32, t: f64) -> f32 {
    if a == b || t <= 0.0 {
        a
    } else if t >= 1.0 {
        b
    } else {
        (f64::from(a) * (1.0 - t) + f64::from(b) * t) as f32
    }
}
