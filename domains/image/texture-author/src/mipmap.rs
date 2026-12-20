//! Gamma-correct deterministic mipmap chain generation for RGBA8 textures.
//!
//! Supports exact IEC 61966-2-1 sRGB decode/encode with deterministic round-half-up
//! quantization, separable Box (with Nvidia 3-tap polyphase odd-dimension weighting)
//! and Kaiser-windowed sinc filtering, optional premultiplied-alpha averaging,
//! clamp/repeat wrapping, and fixed-iteration binary-search alpha coverage preservation.

use std::f64::consts::PI;
use std::fmt;

/// Maximum supported width or height for mipmap generation (`16384`).
pub const MAX_MIP_DIM: usize = 16_384;

/// Maximum supported Kaiser filter half-width in destination texels (`16.0`).
///
/// Since each mip step downsamples with scale in `[2.0, 3.0]`, this bounds filter
/// support to at most `48` source texels (at most `97` taps per output pixel).
pub const MAX_KAISER_WIDTH: f32 = 16.0;

/// Fixed iteration count for alpha-coverage binary search.
const COVERAGE_BINARY_SEARCH_ITERS: usize = 16;

/// Errors returned by mipmap validation and generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MipError {
    /// Width or height is outside `1..=MAX_MIP_DIM`.
    InvalidDimensions { width: usize, height: usize },
    /// Computing `width * height * 4` overflowed `usize`.
    BufferOverflow,
    /// Input buffer length does not equal `width * height * 4`.
    LengthMismatch { expected: usize, actual: usize },
    /// Kaiser `alpha` parameter is non-finite or not strictly positive.
    InvalidKaiserAlpha,
    /// Kaiser `width` parameter is non-finite, not strictly positive, or exceeds `MAX_KAISER_WIDTH`.
    InvalidKaiserWidth,
    /// Alpha coverage cutoff is non-finite or outside `0.0..=1.0`.
    InvalidAlphaCoverageCutoff,
}

impl fmt::Display for MipError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDimensions { width, height } => write!(
                f,
                "invalid mip input dimensions {width}x{height}: each must be in 1..={MAX_MIP_DIM}"
            ),
            Self::BufferOverflow => write!(f, "buffer size width * height * 4 overflowed usize"),
            Self::LengthMismatch { expected, actual } => write!(
                f,
                "RGBA8 buffer length mismatch: expected {expected} bytes, got {actual}"
            ),
            Self::InvalidKaiserAlpha => {
                write!(f, "Kaiser alpha must be finite and strictly positive")
            }
            Self::InvalidKaiserWidth => {
                write!(
                    f,
                    "Kaiser width must be finite and in (0.0, {MAX_KAISER_WIDTH}]"
                )
            }
            Self::InvalidAlphaCoverageCutoff => {
                write!(f, "alpha coverage cutoff must be finite and in 0.0..=1.0")
            }
        }
    }
}

impl std::error::Error for MipError {}

/// Source RGBA8 texture for mipmap chain generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MipInput {
    pub width: usize,
    pub height: usize,
    pub rgba8: Vec<u8>,
}

impl MipInput {
    /// Constructs a validated RGBA8 mip input buffer.
    pub fn new(width: usize, height: usize, rgba8: Vec<u8>) -> Result<Self, MipError> {
        let input = Self {
            width,
            height,
            rgba8,
        };
        input.validate()?;
        Ok(input)
    }

    /// Validates dimensions (`1..=MAX_MIP_DIM`), overflow-checked byte length, and buffer length.
    pub fn validate(&self) -> Result<(), MipError> {
        let (w, h) = (self.width, self.height);
        if w == 0 || h == 0 || w > MAX_MIP_DIM || h > MAX_MIP_DIM {
            return Err(MipError::InvalidDimensions {
                width: w,
                height: h,
            });
        }
        let expected = w
            .checked_mul(h)
            .and_then(|n| n.checked_mul(4))
            .ok_or(MipError::BufferOverflow)?;
        if self.rgba8.len() != expected {
            return Err(MipError::LengthMismatch {
                expected,
                actual: self.rgba8.len(),
            });
        }
        Ok(())
    }
}

/// Resampling filter kernel used when downsampling each mip level.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum MipFilter {
    /// Box filter (exact 2-tap average for even dims, Nvidia 3-tap polyphase for odd dims).
    #[default]
    Box,
    /// Kaiser-windowed sinc filter. `alpha` must be finite and strictly positive;
    /// `width` must be finite and in `(0.0, MAX_KAISER_WIDTH]`.
    Kaiser { alpha: f32, width: f32 },
}

/// Border sampling mode for out-of-bounds filter taps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WrapMode {
    /// Clamp tap indices to `0..len`.
    #[default]
    Clamp,
    /// Wrap tap indices modulo `len`.
    Repeat,
}

/// Configuration controlling mipmap generation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MipConfig {
    /// Downsampling filter kernel.
    pub filter: MipFilter,
    /// If `true`, RGB channels are decoded from sRGB to linear before filtering and re-encoded
    /// to sRGB afterward. Alpha always stays linear.
    pub srgb: bool,
    /// If `true`, RGB channels are weighted by alpha during averaging and un-premultiplied
    /// afterward (with RGB forced to `0` when resulting alpha is `0`).
    pub premultiply_alpha: bool,
    /// Edge addressing mode for filter taps outside image bounds.
    pub wrap: WrapMode,
    /// Optional alpha cutoff in `0.0..=1.0` for coverage preservation against level 0.
    pub preserve_alpha_coverage: Option<f32>,
}

impl Default for MipConfig {
    fn default() -> Self {
        Self {
            filter: MipFilter::Box,
            srgb: true,
            premultiply_alpha: false,
            wrap: WrapMode::Clamp,
            preserve_alpha_coverage: None,
        }
    }
}

impl MipConfig {
    /// Validates filter parameters and optional alpha coverage cutoff.
    pub fn validate(&self) -> Result<(), MipError> {
        if let MipFilter::Kaiser { alpha, width } = self.filter {
            if !alpha.is_finite() || alpha <= 0.0 {
                return Err(MipError::InvalidKaiserAlpha);
            }
            if !width.is_finite() || width <= 0.0 || width > MAX_KAISER_WIDTH {
                return Err(MipError::InvalidKaiserWidth);
            }
        }
        if let Some(cutoff) = self.preserve_alpha_coverage
            && (!cutoff.is_finite() || !(0.0..=1.0).contains(&cutoff))
        {
            return Err(MipError::InvalidAlphaCoverageCutoff);
        }
        Ok(())
    }
}

/// A single generated RGBA8 mip level.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MipLevel {
    pub width: usize,
    pub height: usize,
    pub rgba8: Vec<u8>,
}

/// Complete mipmap pyramid starting at level 0 (original size) down to `1x1`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MipChain {
    pub levels: Vec<MipLevel>,
}

impl MipChain {
    /// Returns the number of levels in the chain.
    #[must_use]
    pub fn len(&self) -> usize {
        self.levels.len()
    }

    /// Returns `true` if the chain contains no levels.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.levels.is_empty()
    }

    /// Returns the mip level at `index`, if present.
    #[must_use]
    pub fn level(&self, index: usize) -> Option<&MipLevel> {
        self.levels.get(index)
    }
}

/// Returns `floor(log2(max(width, height))) + 1`, or `0` if either dimension is `0`.
#[must_use]
pub fn mip_level_count(width: usize, height: usize) -> usize {
    if width == 0 || height == 0 {
        return 0;
    }
    let max_dim = width.max(height);
    (usize::BITS - max_dim.leading_zeros()) as usize
}

/// Exact piecewise IEC 61966-2-1 sRGB-to-linear transfer function in `f32`.
#[inline]
#[must_use]
pub fn srgb_to_linear_f32(s: f32) -> f32 {
    let c = s.clamp(0.0, 1.0);
    if c <= 0.040_45 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// Exact piecewise IEC 61966-2-1 linear-to-sRGB transfer function in `f32`.
#[inline]
#[must_use]
pub fn linear_to_srgb_f32(l: f32) -> f32 {
    let c = l.clamp(0.0, 1.0);
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

/// Converts an 8-bit unsigned channel value to normalized `[0.0, 1.0]` `f32`.
#[inline]
#[must_use]
pub fn u8_to_f32(v: u8) -> f32 {
    f32::from(v) / 255.0
}

/// Quantizes a normalized `f32` channel to `u8` using deterministic round-half-up.
#[inline]
#[must_use]
pub fn f32_to_u8_round_half_up(v: f32) -> u8 {
    let scaled = v.clamp(0.0, 1.0) * 255.0;
    (scaled + 0.5).floor() as u8
}

/// Generates a full deterministic RGBA8 mipmap chain from `input` according to `config`.
///
/// Level 0 preserves `input.rgba8` verbatim. Each subsequent level halves dimensions
/// with floor and minimum `1`, downsampling in floating point from the previous
/// unadjusted level to avoid cascading quantization or alpha-scaling drift.
pub fn generate_mipmaps(input: &MipInput, config: &MipConfig) -> Result<MipChain, MipError> {
    input.validate()?;
    config.validate()?;

    let total_levels = mip_level_count(input.width, input.height);
    let mut levels = Vec::with_capacity(total_levels);

    // Level 0 verbatim copy.
    levels.push(MipLevel {
        width: input.width,
        height: input.height,
        rgba8: input.rgba8.clone(),
    });

    // Decode level 0 into working linear (when srgb) f32 RGBA buffer.
    let mut cur_w = input.width;
    let mut cur_h = input.height;
    let mut cur_buf = decode_rgba8(&input.rgba8, config.srgb);

    // Compute reference alpha coverage from level 0 if requested.
    let target_coverage = config.preserve_alpha_coverage.map(|cutoff| {
        let mut alphas = Vec::with_capacity(cur_buf.len());
        for px in &cur_buf {
            alphas.push(px[3]);
        }
        alpha_coverage_scaled(&alphas, cutoff, 1.0)
    });

    // Reusable buffers for coverage scaling and separable filtering.
    let mut tmp_buf: Vec<[f32; 4]> = Vec::new();
    let mut alpha_scratch: Vec<f32> = Vec::new();

    while cur_w > 1 || cur_h > 1 {
        let dst_w = (cur_w / 2).max(1);
        let dst_h = (cur_h / 2).max(1);

        let next_buf = downsample_level(
            &cur_buf,
            cur_w,
            cur_h,
            dst_w,
            dst_h,
            config.filter,
            config.wrap,
            config.premultiply_alpha,
            &mut tmp_buf,
        );

        let alpha_scale = match (config.preserve_alpha_coverage, target_coverage) {
            (Some(cutoff), Some(target)) => {
                alpha_scratch.clear();
                alpha_scratch.reserve(next_buf.len());
                for px in &next_buf {
                    alpha_scratch.push(px[3]);
                }
                Some((cutoff, compute_alpha_scale(&alpha_scratch, cutoff, target)))
            }
            _ => None,
        };

        let rgba8 = encode_rgba8(&next_buf, config.srgb, alpha_scale);
        levels.push(MipLevel {
            width: dst_w,
            height: dst_h,
            rgba8,
        });

        cur_w = dst_w;
        cur_h = dst_h;
        cur_buf = next_buf;
    }

    Ok(MipChain { levels })
}

fn decode_rgba8(rgba8: &[u8], srgb: bool) -> Vec<[f32; 4]> {
    let pixel_count = rgba8.len() / 4;
    let mut out = Vec::with_capacity(pixel_count);
    for chunk in rgba8.as_chunks::<4>().0 {
        let r_raw = u8_to_f32(chunk[0]);
        let g_raw = u8_to_f32(chunk[1]);
        let b_raw = u8_to_f32(chunk[2]);
        let a = u8_to_f32(chunk[3]);
        let (r, g, b) = if srgb {
            (
                srgb_to_linear_f32(r_raw),
                srgb_to_linear_f32(g_raw),
                srgb_to_linear_f32(b_raw),
            )
        } else {
            (r_raw, g_raw, b_raw)
        };
        out.push([r, g, b, a]);
    }
    out
}

fn encode_rgba8(pixels: &[[f32; 4]], srgb: bool, alpha_scale: Option<(f32, f32)>) -> Vec<u8> {
    let mut out = Vec::with_capacity(pixels.len() * 4);
    let scale = alpha_scale.map_or(1.0, |(_, s)| s);
    for px in pixels {
        let (r, g, b) = if srgb {
            (
                linear_to_srgb_f32(px[0]),
                linear_to_srgb_f32(px[1]),
                linear_to_srgb_f32(px[2]),
            )
        } else {
            (
                px[0].clamp(0.0, 1.0),
                px[1].clamp(0.0, 1.0),
                px[2].clamp(0.0, 1.0),
            )
        };
        let a = (px[3] * scale).clamp(0.0, 1.0);
        out.push(f32_to_u8_round_half_up(r));
        out.push(f32_to_u8_round_half_up(g));
        out.push(f32_to_u8_round_half_up(b));
        out.push(f32_to_u8_round_half_up(a));
    }
    out
}

/// One destination coordinate's list of `(source_index, normalized_weight)` filter taps.
struct AxisTaps {
    taps: Vec<(usize, f64)>,
}

fn build_axis_taps(
    src_len: usize,
    dst_len: usize,
    filter: MipFilter,
    wrap: WrapMode,
) -> Vec<AxisTaps> {
    match filter {
        MipFilter::Box => build_box_taps(src_len, dst_len),
        MipFilter::Kaiser { alpha, width } => {
            build_kaiser_taps(src_len, dst_len, alpha, width, wrap)
        }
    }
}

/// Builds separable 1D box taps.
///
/// - `src_len == 1`: single identity tap `(0, 1.0)`.
/// - Even `src_len = 2n`: 2 equal taps `(2i, 0.5), (2i+1, 0.5)`.
/// - Odd `src_len = 2n + 1`: Nvidia 3-tap polyphase filter with exact weights
///   `w0 = (n - i) / (2n + 1)`, `w1 = n / (2n + 1)`, `w2 = (i + 1) / (2n + 1)`.
///   Every destination texel's weights sum to `1.0`, and every source texel contributes
///   an identical total weight of `n / (2n + 1)`.
fn build_box_taps(src_len: usize, dst_len: usize) -> Vec<AxisTaps> {
    if src_len == 1 {
        return vec![AxisTaps {
            taps: vec![(0, 1.0)],
        }];
    }

    let mut result = Vec::with_capacity(dst_len);
    if src_len.is_multiple_of(2) {
        for i in 0..dst_len {
            let s = i * 2;
            result.push(AxisTaps {
                taps: vec![(s, 0.5), (s + 1, 0.5)],
            });
        }
    } else {
        let n = dst_len as f64;
        let denom = src_len as f64;
        for i in 0..dst_len {
            let s = i * 2;
            let fi = i as f64;
            let w0 = (n - fi) / denom;
            let w1 = n / denom;
            let w2 = (fi + 1.0) / denom;
            result.push(AxisTaps {
                taps: vec![(s, w0), (s + 1, w1), (s + 2, w2)],
            });
        }
    }
    result
}

/// Builds separable 1D Kaiser-windowed sinc taps normalized per destination texel.
fn build_kaiser_taps(
    src_len: usize,
    dst_len: usize,
    alpha: f32,
    width: f32,
    wrap: WrapMode,
) -> Vec<AxisTaps> {
    if src_len == 1 {
        return vec![AxisTaps {
            taps: vec![(0, 1.0)],
        }];
    }

    let alpha_d = f64::from(alpha);
    let width_d = f64::from(width);
    let scale = src_len as f64 / dst_len as f64;
    let support = width_d * scale;
    let src_len_i = src_len as isize;
    let i0e_alpha = bessel_i0e(alpha_d);

    let mut result = Vec::with_capacity(dst_len);
    for i in 0..dst_len {
        let center = (i as f64 + 0.5) * scale;
        let min_ix = (center - support - 0.5).floor() as isize;
        let max_ix = (center + support - 0.5).ceil() as isize;

        let mut raw_taps: Vec<(usize, f64)> = Vec::new();
        let mut weight_sum = 0.0_f64;

        for ix in min_ix..=max_ix {
            let x_center = ix as f64 + 0.5;
            let t = (x_center - center) / scale;
            if t.abs() >= width_d {
                continue;
            }
            let u = t / width_d;
            let rad = (1.0 - u * u).max(0.0).sqrt();
            let kaiser = kaiser_window_ratio(alpha_d, rad, i0e_alpha);
            let w = sinc(t) * kaiser;
            if w == 0.0 {
                continue;
            }
            let sx = match wrap {
                WrapMode::Clamp => ix.clamp(0, src_len_i - 1) as usize,
                WrapMode::Repeat => ix.rem_euclid(src_len_i) as usize,
            };
            raw_taps.push((sx, w));
            weight_sum += w;
        }

        if raw_taps.is_empty() || weight_sum.abs() <= 1e-12 {
            // Fallback for extreme parameters (e.g., ultra-narrow width): nearest source texel.
            let nearest = (center - 0.5).floor() as isize;
            let sx = match wrap {
                WrapMode::Clamp => nearest.clamp(0, src_len_i - 1) as usize,
                WrapMode::Repeat => nearest.rem_euclid(src_len_i) as usize,
            };
            result.push(AxisTaps {
                taps: vec![(sx, 1.0)],
            });
        } else {
            let inv = 1.0 / weight_sum;
            for (_, w) in &mut raw_taps {
                *w *= inv;
            }
            result.push(AxisTaps { taps: raw_taps });
        }
    }
    result
}

#[inline]
fn sinc(x: f64) -> f64 {
    if x.abs() < 1e-12 {
        1.0
    } else {
        let px = PI * x;
        px.sin() / px
    }
}

/// Computes `I0(alpha * rad) / I0(alpha)` without overflow for any finite positive `alpha`.
#[inline]
fn kaiser_window_ratio(alpha: f64, rad: f64, i0e_alpha: f64) -> f64 {
    let arg = alpha * rad;
    // I0(arg) / I0(alpha) = (i0e(arg) / i0e(alpha)) * exp(arg - alpha)
    // Since 0 <= rad <= 1, arg - alpha <= 0 so exp(...) never overflows.
    let ratio = bessel_i0e(arg) / i0e_alpha;
    ratio * (arg - alpha).exp()
}

/// Exponentially scaled modified Bessel function `i0e(x) = exp(-|x|) * I0(x)`.
///
/// Uses the exact power series for `|x| <= 20.0` and the asymptotic expansion for `|x| > 20.0`,
/// staying finite and accurate for all finite `f32` `alpha` values.
fn bessel_i0e(x: f64) -> f64 {
    let ax = x.abs();
    if ax <= 20.0 {
        let half_x = 0.5 * ax;
        let half_x_sq = half_x * half_x;
        let mut sum = 1.0_f64;
        let mut term = 1.0_f64;
        for k in 1..=60 {
            let kf = k as f64;
            term *= half_x_sq / (kf * kf);
            sum += term;
            if term <= sum * 1e-15 {
                break;
            }
        }
        (-ax).exp() * sum
    } else {
        // Asymptotic expansion of i0e(x):
        // (1 / sqrt(2*pi*x)) * (1 + 1/(8x) + 9/(128x^2) + 75/(1024x^3) + 3675/(32768x^4) + ...)
        let inv_x = 1.0 / ax;
        let poly = 1.0
            + inv_x * (1.0 / 8.0)
            + inv_x * inv_x * (9.0 / 128.0)
            + inv_x.powi(3) * (75.0 / 1024.0)
            + inv_x.powi(4) * (3_675.0 / 32_768.0)
            + inv_x.powi(5) * (59_535.0 / 262_144.0);
        poly / (2.0 * PI * ax).sqrt()
    }
}

#[allow(clippy::too_many_arguments)]
fn downsample_level(
    src: &[[f32; 4]],
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
    filter: MipFilter,
    wrap: WrapMode,
    premultiply_alpha: bool,
    tmp_buf: &mut Vec<[f32; 4]>,
) -> Vec<[f32; 4]> {
    let x_taps = build_axis_taps(src_w, dst_w, filter, wrap);
    let y_taps = build_axis_taps(src_h, dst_h, filter, wrap);

    // Prepare intermediate horizontal pass buffer (dst_w x src_h).
    tmp_buf.clear();
    tmp_buf.resize(dst_w * src_h, [0.0; 4]);

    // Horizontal pass (accumulate in premultiplied space when requested).
    for y in 0..src_h {
        let src_row = &src[y * src_w..(y + 1) * src_w];
        let tmp_row = &mut tmp_buf[y * dst_w..(y + 1) * dst_w];
        for (dx, axis) in x_taps.iter().enumerate() {
            let mut acc = [0.0_f64; 4];
            for &(sx, w) in &axis.taps {
                let px = src_row[sx];
                let a = f64::from(px[3]);
                if premultiply_alpha {
                    acc[0] += f64::from(px[0]) * a * w;
                    acc[1] += f64::from(px[1]) * a * w;
                    acc[2] += f64::from(px[2]) * a * w;
                    acc[3] += a * w;
                } else {
                    acc[0] += f64::from(px[0]) * w;
                    acc[1] += f64::from(px[1]) * w;
                    acc[2] += f64::from(px[2]) * w;
                    acc[3] += a * w;
                }
            }
            tmp_row[dx] = [acc[0] as f32, acc[1] as f32, acc[2] as f32, acc[3] as f32];
        }
    }

    // Vertical pass (dst_w x dst_h), then clamp and optionally un-premultiply.
    let mut dst = vec![[0.0_f32; 4]; dst_w * dst_h];
    for (dy, axis) in y_taps.iter().enumerate() {
        let dst_row = &mut dst[dy * dst_w..(dy + 1) * dst_w];
        for (dx, dst_px) in dst_row.iter_mut().enumerate() {
            let mut acc = [0.0_f64; 4];
            for &(sy, w) in &axis.taps {
                let px = tmp_buf[sy * dst_w + dx];
                acc[0] += f64::from(px[0]) * w;
                acc[1] += f64::from(px[1]) * w;
                acc[2] += f64::from(px[2]) * w;
                acc[3] += f64::from(px[3]) * w;
            }
            let a = (acc[3] as f32).clamp(0.0, 1.0);
            if premultiply_alpha {
                if a > 0.0 {
                    let inv_a = 1.0 / f64::from(a);
                    *dst_px = [
                        ((acc[0] * inv_a) as f32).clamp(0.0, 1.0),
                        ((acc[1] * inv_a) as f32).clamp(0.0, 1.0),
                        ((acc[2] * inv_a) as f32).clamp(0.0, 1.0),
                        a,
                    ];
                } else {
                    *dst_px = [0.0, 0.0, 0.0, 0.0];
                }
            } else {
                *dst_px = [
                    (acc[0] as f32).clamp(0.0, 1.0),
                    (acc[1] as f32).clamp(0.0, 1.0),
                    (acc[2] as f32).clamp(0.0, 1.0),
                    a,
                ];
            }
        }
    }

    dst
}

fn alpha_coverage_scaled(alphas: &[f32], cutoff: f32, scale: f32) -> f64 {
    if alphas.is_empty() {
        return 0.0;
    }
    let mut above = 0usize;
    for &a in alphas {
        if (a * scale).clamp(0.0, 1.0) >= cutoff {
            above += 1;
        }
    }
    above as f64 / alphas.len() as f64
}

/// Binary-searches a multiplicative alpha scale in exactly 16 iterations so the fraction
/// of pixels meeting `cutoff` matches `target_coverage`.
fn compute_alpha_scale(alphas: &[f32], cutoff: f32, target_coverage: f64) -> f32 {
    if alphas.is_empty() {
        return 1.0;
    }
    let base_cov = alpha_coverage_scaled(alphas, cutoff, 1.0);
    if (base_cov - target_coverage).abs() <= f64::EPSILON {
        return 1.0;
    }

    let (mut lo, mut hi) = if base_cov < target_coverage {
        let mut h = 2.0_f32;
        while h < 64.0 && alpha_coverage_scaled(alphas, cutoff, h) < target_coverage {
            h *= 2.0;
        }
        (1.0_f32, h)
    } else {
        (0.0_f32, 1.0_f32)
    };

    let mut best_scale = 1.0_f32;
    let mut best_err = (base_cov - target_coverage).abs();

    for _ in 0..COVERAGE_BINARY_SEARCH_ITERS {
        let mid = 0.5 * (lo + hi);
        let cov = alpha_coverage_scaled(alphas, cutoff, mid);
        let err = (cov - target_coverage).abs();
        if err < best_err {
            best_err = err;
            best_scale = mid;
        }
        if cov < target_coverage {
            lo = mid;
        } else {
            hi = mid;
        }
    }

    best_scale
}
