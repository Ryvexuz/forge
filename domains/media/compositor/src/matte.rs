//! Matte extraction, refinement, morphology, boolean combination, and HDR premult/unpremult ops.
//!
//! Operates on linear-light straight RGBA [`ImageRgba`] buffers per `docs/CONTRACT.md`:
//! alpha is finite linear coverage in `[0.0, 1.0]`, and RGB preserves HDR values (`> 1.0`)
//! without upper clamping.

use std::collections::VecDeque;

use crate::image::{ImageError, ImageRgba};

/// Maximum morphological erode/dilate radius accepted by [`erode_matte`], [`dilate_matte`],
/// and [`choke_matte`].
pub const MAX_MATTE_RADIUS: usize = 64;

/// Maximum Gaussian feather sigma accepted by [`refine_alpha`], aligned with `apply_gaussian_blur`.
const MAX_FEATHER_SIGMA: f32 = 256.0;

// Rec.709 linear-light luminance weights (matching `src/grade.rs` and `src/image.rs`).
const LUMA_R: f64 = 0.2126;
const LUMA_G: f64 = 0.7152;
const LUMA_B: f64 = 0.0722;

/// Target chroma screen channel for color-difference keying.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenKind {
    Green,
    Blue,
}

/// Parameters for [`apply_color_diff_key`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorDiffKeyParams {
    /// Chroma screen color to key out.
    pub screen: ScreenKind,
    /// Matte black-clip threshold (`black_clip < white_clip`). Values where `1.0 - excess <= black_clip` become `0.0`.
    pub black_clip: f32,
    /// Matte white-clip threshold (`black_clip < white_clip`). Values where `1.0 - excess >= white_clip` become `1.0`.
    pub white_clip: f32,
    /// Spill suppression factor in `[0.0, 1.0]`.
    pub despill_strength: f32,
    /// Blend between `max(o1, o2)` (`0.0`) and `0.5 * (o1 + o2)` (`1.0`) of the two opposite channels.
    pub despill_balance: f32,
}

impl Default for ColorDiffKeyParams {
    fn default() -> Self {
        Self {
            screen: ScreenKind::Green,
            black_clip: 0.05,
            white_clip: 0.5,
            despill_strength: 1.0,
            despill_balance: 0.5,
        }
    }
}

/// Parameters for [`apply_luma_key`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LumaKeyParams {
    /// Lower Rec.709 luminance clip (`low_clip < high_clip`).
    pub low_clip: f32,
    /// Upper Rec.709 luminance clip (`low_clip < high_clip`).
    pub high_clip: f32,
    /// When `true`, complements the extracted matte (`1.0 - matte`).
    pub invert: bool,
}

impl Default for LumaKeyParams {
    fn default() -> Self {
        Self {
            low_clip: 0.1,
            high_clip: 0.9,
            invert: false,
        }
    }
}

/// Levels remapping parameters for [`apply_matte_levels`], [`apply_alpha_levels`], and [`refine_alpha`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MatteLevels {
    /// Input black point (`black_clip < white_clip`). Samples `<= black_clip` map to `0.0`.
    pub black_clip: f32,
    /// Input white point (`black_clip < white_clip`). Samples `>= white_clip` map to `1.0`.
    pub white_clip: f32,
    /// Positive gamma exponent (`gamma > 0.0`). Normalized matte is raised to `1.0 / gamma`.
    pub gamma: f32,
}

impl Default for MatteLevels {
    fn default() -> Self {
        Self {
            black_clip: 0.0,
            white_clip: 1.0,
            gamma: 1.0,
        }
    }
}

/// Boolean/algebraic alpha combination mode for [`combine_matte_images`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatteCombineMode {
    /// Probabilistic union: `a + b - a * b`.
    Union,
    /// Multiplicative intersection: `a * b`.
    Intersect,
    /// Clamped difference: `(a - b).max(0.0)`.
    Subtract,
    /// Core matte maximum: `a.max(b)`.
    CoreMax,
    /// Garbage matte minimum: `a.min(b)`.
    GarbageMin,
}

/// Parameters for the alpha refinement pipeline in [`refine_alpha`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MatteRefineParams {
    /// Levels remap applied first.
    pub levels: MatteLevels,
    /// Morphological choke applied second (positive = erode, negative = dilate, zero = no-op).
    /// Magnitude must be `<= MAX_MATTE_RADIUS`.
    pub choke: i32,
    /// Separable Gaussian alpha feather sigma applied last (`0.0..=256.0`).
    pub feather_sigma: f32,
}

impl Default for MatteRefineParams {
    fn default() -> Self {
        Self {
            levels: MatteLevels::default(),
            choke: 0,
            feather_sigma: 0.0,
        }
    }
}

#[inline]
fn smoothstep_f64(edge0: f64, edge1: f64, x: f64) -> f64 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn validate_matte_levels(levels: &MatteLevels) -> Result<(), ImageError> {
    if !levels.black_clip.is_finite()
        || !levels.white_clip.is_finite()
        || !levels.gamma.is_finite()
        || levels.white_clip <= levels.black_clip
        || levels.gamma <= 0.0
    {
        return Err(ImageError::InvalidValue);
    }
    Ok(())
}

#[inline]
fn eval_matte_levels(value: f32, levels: &MatteLevels) -> f32 {
    let b = f64::from(levels.black_clip);
    let w = f64::from(levels.white_clip);
    let norm = ((f64::from(value) - b) / (w - b)).clamp(0.0, 1.0);
    if norm == 0.0 || norm == 1.0 {
        return norm as f32;
    }
    norm.powf(1.0 / f64::from(levels.gamma)).clamp(0.0, 1.0) as f32
}

/// Applies a color-difference screen key and HDR-preserving despill to a linear straight RGBA image.
///
/// For each pixel, computes `limit = max(o1, o2) * (1 - despill_balance) + 0.5 * (o1 + o2) * despill_balance`
/// from the two non-screen channels `(o1, o2)`, then `excess = (screen_ch - limit).max(0.0)`.
/// The extracted matte is `smoothstep(black_clip, white_clip, 1.0 - excess)`, multiplied into the
/// pixel's input alpha and clamped to `[0.0, 1.0]`. Output RGB is clamped to `>= 0.0` with no upper clamp.
pub fn apply_color_diff_key(
    image: &ImageRgba,
    params: &ColorDiffKeyParams,
) -> Result<ImageRgba, ImageError> {
    image.validate()?;
    if !params.black_clip.is_finite()
        || !params.white_clip.is_finite()
        || !params.despill_strength.is_finite()
        || !params.despill_balance.is_finite()
        || params.white_clip <= params.black_clip
        || !(0.0..=1.0).contains(&params.despill_strength)
        || !(0.0..=1.0).contains(&params.despill_balance)
    {
        return Err(ImageError::InvalidValue);
    }

    let b_clip = f64::from(params.black_clip);
    let w_clip = f64::from(params.white_clip);
    let balance = f64::from(params.despill_balance);
    let strength = f64::from(params.despill_strength);

    let pixels = image
        .pixels
        .iter()
        .map(|&p| {
            let r = f64::from(p[0]);
            let g = f64::from(p[1]);
            let b = f64::from(p[2]);
            let a = f64::from(p[3]);

            let (screen_val, o1, o2) = match params.screen {
                ScreenKind::Green => (g, r, b),
                ScreenKind::Blue => (b, r, g),
            };
            let limit = o1.max(o2) * (1.0 - balance) + 0.5 * (o1 + o2) * balance;
            let excess = (screen_val - limit).max(0.0);
            let matte = smoothstep_f64(b_clip, w_clip, 1.0 - excess);
            let despilled = (screen_val - excess * strength).max(0.0) as f32;
            let out_a = (a * matte).clamp(0.0, 1.0) as f32;

            match params.screen {
                ScreenKind::Green => [p[0].max(0.0), despilled, p[2].max(0.0), out_a],
                ScreenKind::Blue => [p[0].max(0.0), p[1].max(0.0), despilled, out_a],
            }
        })
        .collect();

    Ok(ImageRgba {
        width: image.width,
        height: image.height,
        pixels,
    })
}

/// Applies a Rec.709 luminance key to a linear straight RGBA image, preserving RGB untouched.
///
/// Computes `luma = 0.2126 * r + 0.7152 * g + 0.0722 * b`, maps it through a monotonic smoothstep
/// between `low_clip` and `high_clip` (complemented when `invert` is `true`), and multiplies the
/// result into the input alpha clamped to `[0.0, 1.0]`.
pub fn apply_luma_key(image: &ImageRgba, params: &LumaKeyParams) -> Result<ImageRgba, ImageError> {
    image.validate()?;
    if !params.low_clip.is_finite()
        || !params.high_clip.is_finite()
        || params.high_clip <= params.low_clip
    {
        return Err(ImageError::InvalidValue);
    }

    let low = f64::from(params.low_clip);
    let high = f64::from(params.high_clip);

    let pixels = image
        .pixels
        .iter()
        .map(|&p| {
            let luma = LUMA_R * f64::from(p[0]) + LUMA_G * f64::from(p[1]) + LUMA_B * f64::from(p[2]);
            let raw = smoothstep_f64(low, high, luma);
            let matte = if params.invert { 1.0 - raw } else { raw };
            let out_a = (f64::from(p[3]) * matte).clamp(0.0, 1.0) as f32;
            [p[0], p[1], p[2], out_a]
        })
        .collect();

    Ok(ImageRgba {
        width: image.width,
        height: image.height,
        pixels,
    })
}

/// Remaps a single-channel matte slice via black/white clip and gamma, clamping output to `[0.0, 1.0]`.
pub fn apply_matte_levels(matte: &[f32], levels: &MatteLevels) -> Result<Vec<f32>, ImageError> {
    validate_matte_levels(levels)?;
    if matte.iter().any(|v| !v.is_finite()) {
        return Err(ImageError::InvalidValue);
    }
    Ok(matte.iter().map(|&v| eval_matte_levels(v, levels)).collect())
}

/// Remaps the alpha channel of an [`ImageRgba`] via [`MatteLevels`], preserving RGB untouched.
pub fn apply_alpha_levels(image: &ImageRgba, levels: &MatteLevels) -> Result<ImageRgba, ImageError> {
    image.validate()?;
    validate_matte_levels(levels)?;
    let pixels = image
        .pixels
        .iter()
        .map(|&p| [p[0], p[1], p[2], eval_matte_levels(p[3], levels)])
        .collect();
    Ok(ImageRgba {
        width: image.width,
        height: image.height,
        pixels,
    })
}

fn validate_matte_buffer(
    matte: &[f32],
    width: usize,
    height: usize,
) -> Result<(), ImageError> {
    if width == 0 || height == 0 {
        return Err(ImageError::InvalidDimensions);
    }
    let count = width
        .checked_mul(height)
        .ok_or(ImageError::InvalidDimensions)?;
    if matte.len() != count {
        return Err(ImageError::BufferMismatch);
    }
    if matte.iter().any(|v| !v.is_finite()) {
        return Err(ImageError::InvalidValue);
    }
    Ok(())
}

// Exact O(n) sliding-window min (`is_min = true`) or max (`is_min = false`) over
// `src[i.saturating_sub(radius)..=(i + radius).min(n - 1)]`, equivalent to edge clamping.
fn monotonic_window_1d(
    src: impl Fn(usize) -> f32,
    n: usize,
    radius: usize,
    is_min: bool,
    deque: &mut VecDeque<(usize, f32)>,
    mut emit: impl FnMut(usize, f32),
) {
    deque.clear();
    let push = |dq: &mut VecDeque<(usize, f32)>, idx: usize, val: f32| {
        while let Some(&(_, back_val)) = dq.back() {
            let drop_back = if is_min {
                back_val >= val
            } else {
                back_val <= val
            };
            if drop_back {
                dq.pop_back();
            } else {
                break;
            }
        }
        dq.push_back((idx, val));
    };

    let init_end = radius.min(n - 1);
    for j in 0..=init_end {
        push(deque, j, src(j));
    }

    for i in 0..n {
        let next_right = i.saturating_add(radius);
        if next_right > init_end && next_right < n {
            push(deque, next_right, src(next_right));
        }
        let left = i.saturating_sub(radius);
        while let Some(&(front_idx, _)) = deque.front() {
            if front_idx < left {
                deque.pop_front();
            } else {
                break;
            }
        }
        emit(i, deque.front().expect("non-empty window").1);
    }
}

fn morph_matte(
    matte: &[f32],
    width: usize,
    height: usize,
    radius: usize,
    is_min: bool,
) -> Result<Vec<f32>, ImageError> {
    validate_matte_buffer(matte, width, height)?;
    if radius > MAX_MATTE_RADIUS {
        return Err(ImageError::InvalidValue);
    }
    if radius == 0 {
        return Ok(matte.to_vec());
    }

    let len = matte.len();
    let mut horiz = vec![0.0_f32; len];
    let mut out = vec![0.0_f32; len];
    let dq_cap = radius
        .saturating_mul(2)
        .saturating_add(1)
        .min(width.max(height));
    let mut deque = VecDeque::with_capacity(dq_cap);

    // Horizontal pass
    for y in 0..height {
        let row = y * width;
        monotonic_window_1d(
            |x| matte[row + x],
            width,
            radius,
            is_min,
            &mut deque,
            |x, v| horiz[row + x] = v,
        );
    }

    // Vertical pass
    for x in 0..width {
        monotonic_window_1d(
            |y| horiz[y * width + x],
            height,
            radius,
            is_min,
            &mut deque,
            |y, v| out[y * width + x] = v,
        );
    }

    Ok(out)
}

/// Erodes a single-channel matte using an exact `O(width * height)` separable square-window minimum
/// with edge clamping.
///
/// Rejects `width == 0 || height == 0`, dimension/buffer mismatches, non-finite samples, and
/// `radius > MAX_MATTE_RADIUS`.
pub fn erode_matte(
    matte: &[f32],
    width: usize,
    height: usize,
    radius: usize,
) -> Result<Vec<f32>, ImageError> {
    morph_matte(matte, width, height, radius, true)
}

/// Dilates a single-channel matte using an exact `O(width * height)` separable square-window maximum
/// with edge clamping.
///
/// Rejects `width == 0 || height == 0`, dimension/buffer mismatches, non-finite samples, and
/// `radius > MAX_MATTE_RADIUS`.
pub fn dilate_matte(
    matte: &[f32],
    width: usize,
    height: usize,
    radius: usize,
) -> Result<Vec<f32>, ImageError> {
    morph_matte(matte, width, height, radius, false)
}

/// Applies morphological choke to a single-channel matte.
///
/// Positive `amount` erodes, negative `amount` dilates, and `0` returns a validated copy.
/// Safely rejects `i32::MIN` and any magnitude exceeding [`MAX_MATTE_RADIUS`] with
/// [`ImageError::InvalidValue`].
pub fn choke_matte(
    matte: &[f32],
    width: usize,
    height: usize,
    amount: i32,
) -> Result<Vec<f32>, ImageError> {
    let radius = amount.unsigned_abs() as usize;
    if radius > MAX_MATTE_RADIUS {
        return Err(ImageError::InvalidValue);
    }
    if amount > 0 {
        erode_matte(matte, width, height, radius)
    } else if amount < 0 {
        dilate_matte(matte, width, height, radius)
    } else {
        validate_matte_buffer(matte, width, height)?;
        Ok(matte.to_vec())
    }
}

/// Combines the alpha channel of `base` with `matte` using `mode`, preserving `base` RGB untouched.
///
/// Result alpha is clamped to `[0.0, 1.0]`. Rejects mismatched dimensions and invalid/non-finite inputs.
pub fn combine_matte_images(
    base: &ImageRgba,
    matte: &ImageRgba,
    mode: MatteCombineMode,
) -> Result<ImageRgba, ImageError> {
    base.validate()?;
    matte.validate()?;
    if base.width != matte.width || base.height != matte.height {
        return Err(ImageError::InvalidDimensions);
    }

    let pixels = base
        .pixels
        .iter()
        .zip(matte.pixels.iter())
        .map(|(&bp, &mp)| {
            let a = bp[3];
            let b = mp[3];
            let out_a = match mode {
                MatteCombineMode::Union => a + b - a * b,
                MatteCombineMode::Intersect => a * b,
                MatteCombineMode::Subtract => (a - b).max(0.0),
                MatteCombineMode::CoreMax => a.max(b),
                MatteCombineMode::GarbageMin => a.min(b),
            }
            .clamp(0.0, 1.0);
            [bp[0], bp[1], bp[2], out_a]
        })
        .collect();

    Ok(ImageRgba {
        width: base.width,
        height: base.height,
        pixels,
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

fn gaussian_blur_alpha(matte: &[f32], width: usize, height: usize, sigma: f32) -> Vec<f32> {
    if sigma == 0.0 {
        return matte.to_vec();
    }
    let kernel = gaussian_kernel_1d(sigma);
    let radius = (kernel.len() / 2) as isize;
    let max_x = (width - 1) as isize;
    let max_y = (height - 1) as isize;
    let mut horiz = vec![0.0_f32; matte.len()];
    let mut out = vec![0.0_f32; matte.len()];

    for y in 0..height {
        let row = y * width;
        for x in 0..width {
            let mut acc = 0.0_f32;
            for (ki, &w) in kernel.iter().enumerate() {
                let sx = (x as isize + ki as isize - radius).clamp(0, max_x) as usize;
                acc += matte[row + sx] * w;
            }
            horiz[row + x] = acc;
        }
    }

    for y in 0..height {
        let row = y * width;
        for x in 0..width {
            let mut acc = 0.0_f32;
            for (ki, &w) in kernel.iter().enumerate() {
                let sy = (y as isize + ki as isize - radius).clamp(0, max_y) as usize;
                acc += horiz[sy * width + x] * w;
            }
            out[row + x] = acc.clamp(0.0, 1.0);
        }
    }

    out
}

/// Refines an image's alpha channel through levels remap, morphological choke, and alpha-only
/// separable Gaussian feathering, preserving RGB completely untouched.
pub fn refine_alpha(
    image: &ImageRgba,
    params: &MatteRefineParams,
) -> Result<ImageRgba, ImageError> {
    image.validate()?;
    validate_matte_levels(&params.levels)?;
    if params.choke.unsigned_abs() as usize > MAX_MATTE_RADIUS {
        return Err(ImageError::InvalidValue);
    }
    if !params.feather_sigma.is_finite()
        || !(0.0..=MAX_FEATHER_SIGMA).contains(&params.feather_sigma)
    {
        return Err(ImageError::InvalidValue);
    }

    let leveled: Vec<f32> = image
        .pixels
        .iter()
        .map(|p| eval_matte_levels(p[3], &params.levels))
        .collect();
    let choked = choke_matte(&leveled, image.width, image.height, params.choke)?;
    let feathered = gaussian_blur_alpha(&choked, image.width, image.height, params.feather_sigma);

    let pixels = image
        .pixels
        .iter()
        .zip(feathered)
        .map(|(&p, a)| [p[0], p[1], p[2], a.clamp(0.0, 1.0)])
        .collect();

    Ok(ImageRgba {
        width: image.width,
        height: image.height,
        pixels,
    })
}

/// Converts a linear straight RGBA image to premultiplied (associated) RGBA, preserving HDR RGB.
///
/// Zeroes RGB when `alpha == 0.0`. Rejects invalid dimensions and non-finite pixels or alpha
/// outside `[0.0, 1.0]`.
pub fn premultiply_rgba(image: &ImageRgba) -> Result<ImageRgba, ImageError> {
    image.validate()?;
    let pixels = image
        .pixels
        .iter()
        .map(|&p| {
            let a = p[3];
            if a == 0.0 {
                [0.0, 0.0, 0.0, 0.0]
            } else {
                [p[0] * a, p[1] * a, p[2] * a, a]
            }
        })
        .collect();
    Ok(ImageRgba {
        width: image.width,
        height: image.height,
        pixels,
    })
}

/// Converts a linear premultiplied (associated) RGBA image back to straight RGBA, preserving HDR RGB.
///
/// Zeroes RGB when `alpha == 0.0`. Rejects invalid dimensions, non-finite inputs, alpha outside
/// `[0.0, 1.0]`, and any non-finite channel produced by dividing by very small alpha.
pub fn unpremultiply_rgba(image: &ImageRgba) -> Result<ImageRgba, ImageError> {
    image.validate()?;
    let mut pixels = Vec::with_capacity(image.pixels.len());
    for &p in &image.pixels {
        let a = p[3];
        if a == 0.0 {
            pixels.push([0.0, 0.0, 0.0, 0.0]);
        } else {
            let r = p[0] / a;
            let g = p[1] / a;
            let b = p[2] / a;
            if !r.is_finite() || !g.is_finite() || !b.is_finite() {
                return Err(ImageError::InvalidValue);
            }
            pixels.push([r, g, b, a]);
        }
    }
    Ok(ImageRgba {
        width: image.width,
        height: image.height,
        pixels,
    })
}
