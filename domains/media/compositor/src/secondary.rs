//! Secondary color grading operators: ASC-CDL v1.2 (SOP+S), Fritsch-Carlson monotone RGB tone
//! curves, and HSL secondary qualifier with Rec.709 luminance selection and smoothstep feathering.

use crate::grade::{ColorWheelsGrade, grade_pixel_scalar};
use crate::image::{ImageError, ImageRgba};

// Rec.709 linear-light luminance weights (matching `src/grade.rs` and `src/matte.rs`).
const LUMA_R: f64 = 0.2126;
const LUMA_G: f64 = 0.7152;
const LUMA_B: f64 = 0.0722;

/// Minimum number of control points required for a [`ToneCurve`].
pub const MIN_TONE_CURVE_POINTS: usize = 2;

/// Maximum number of control points allowed for a [`ToneCurve`].
pub const MAX_TONE_CURVE_POINTS: usize = 64;

/// Parameters for the ASC-CDL v1.2 Slope-Offset-Power-Saturation (SOP+S) operator.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AscCdlParams {
    /// Per-channel linear multiplier (`slope >= 0.0`, finite).
    pub slope: [f32; 3],
    /// Per-channel linear offset (finite; negative values are permitted).
    pub offset: [f32; 3],
    /// Per-channel exponent applied after clamping `rgb * slope + offset` to `[0.0, +inf)`
    /// (`power >= 0.0`, finite).
    pub power: [f32; 3],
    /// Rec.709 saturation scale applied after SOP (`saturation >= 0.0`, finite).
    pub saturation: f32,
}

impl Default for AscCdlParams {
    fn default() -> Self {
        Self {
            slope: [1.0, 1.0, 1.0],
            offset: [0.0, 0.0, 0.0],
            power: [1.0, 1.0, 1.0],
            saturation: 1.0,
        }
    }
}

fn validate_asc_cdl(params: &AscCdlParams) -> Result<(), ImageError> {
    for c in 0..3 {
        if !params.slope[c].is_finite()
            || !params.offset[c].is_finite()
            || !params.power[c].is_finite()
            || params.slope[c] < 0.0
            || params.power[c] < 0.0
        {
            return Err(ImageError::InvalidValue);
        }
    }
    if !params.saturation.is_finite() || params.saturation < 0.0 {
        return Err(ImageError::InvalidValue);
    }
    Ok(())
}

fn asc_cdl_pixel_validated(rgb: [f32; 3], params: &AscCdlParams) -> Result<[f32; 3], ImageError> {
    if !rgb.iter().all(|v| v.is_finite()) {
        return Err(ImageError::InvalidValue);
    }
    let mut sop = [0.0_f64; 3];
    for c in 0..3 {
        let base = (f64::from(rgb[c]) * f64::from(params.slope[c]) + f64::from(params.offset[c]))
            .max(0.0);
        let p = f64::from(params.power[c]);
        let val = if base == 0.0 && p == 0.0 {
            1.0
        } else {
            base.powf(p)
        };
        if !val.is_finite() {
            return Err(ImageError::InvalidValue);
        }
        sop[c] = val;
    }

    let luma = LUMA_R * sop[0] + LUMA_G * sop[1] + LUMA_B * sop[2];
    let sat = f64::from(params.saturation);
    let mut out = [0.0_f32; 3];
    for c in 0..3 {
        let v = (luma + sat * (sop[c] - luma)) as f32;
        if !v.is_finite() {
            return Err(ImageError::InvalidValue);
        }
        out[c] = v;
    }
    Ok(out)
}

/// Evaluates the ASC-CDL v1.2 SOP+S transform on a single linear RGB triplet.
///
/// Order of operations:
/// 1. For each channel: `sop[c] = (rgb[c] * slope[c] + offset[c]).max(0.0).powf(power[c])`
///    (with `0.0.powf(0.0) == 1.0`).
/// 2. Rec.709 luminance: `luma = 0.2126 * sop[0] + 0.7152 * sop[1] + 0.0722 * sop[2]`.
/// 3. Saturation: `out[c] = luma + saturation * (sop[c] - luma)`.
///
/// Rejects non-finite inputs/parameters, negative `slope`, negative `power`, negative `saturation`,
/// or non-finite outputs with [`ImageError::InvalidValue`].
pub fn asc_cdl_pixel(rgb: [f32; 3], params: &AscCdlParams) -> Result<[f32; 3], ImageError> {
    validate_asc_cdl(params)?;
    asc_cdl_pixel_validated(rgb, params)
}

/// Applies the ASC-CDL v1.2 SOP+S operator to an [`ImageRgba`], preserving the alpha channel
/// unchanged and keeping HDR RGB values unclipped above `1.0`.
pub fn apply_asc_cdl(image: &ImageRgba, params: &AscCdlParams) -> Result<ImageRgba, ImageError> {
    image.validate()?;
    validate_asc_cdl(params)?;

    let mut pixels = Vec::with_capacity(image.pixels.len());
    for &p in &image.pixels {
        let rgb = asc_cdl_pixel_validated([p[0], p[1], p[2]], params)?;
        pixels.push([rgb[0], rgb[1], rgb[2], p[3]]);
    }
    Ok(ImageRgba {
        width: image.width,
        height: image.height,
        pixels,
    })
}

/// Monotone cubic Hermite tone curve using the Fritsch-Carlson algorithm.
///
/// Guarantees piecewise monotonicity with zero overshoot on every interval `[x_k, x_{k+1}]`.
/// Evaluation outside `[x_first, x_last]` clamps to the corresponding endpoint `y` value.
#[derive(Debug, Clone, PartialEq)]
pub struct ToneCurve {
    points: Vec<[f32; 2]>,
    tangents: Vec<f64>,
}

impl Default for ToneCurve {
    fn default() -> Self {
        Self::identity()
    }
}

impl ToneCurve {
    /// Returns the identity curve mapping `x -> x` on `[0.0, 1.0]`.
    #[must_use]
    pub fn identity() -> Self {
        Self {
            points: vec![[0.0, 0.0], [1.0, 1.0]],
            tangents: vec![1.0, 1.0],
        }
    }

    /// Constructs a validated Fritsch-Carlson monotone cubic tone curve.
    ///
    /// Requires `2..=64` finite control points with strictly increasing `x` in `[0.0, 1.0]`.
    pub fn new(points: Vec<[f32; 2]>) -> Result<Self, ImageError> {
        let n = points.len();
        if !(MIN_TONE_CURVE_POINTS..=MAX_TONE_CURVE_POINTS).contains(&n) {
            return Err(ImageError::InvalidValue);
        }
        for (i, &[x, y]) in points.iter().enumerate() {
            if !x.is_finite() || !y.is_finite() || !(0.0..=1.0).contains(&x) {
                return Err(ImageError::InvalidValue);
            }
            if i > 0 && x <= points[i - 1][0] {
                return Err(ImageError::InvalidValue);
            }
        }

        let m = n - 1;
        let mut delta = Vec::with_capacity(m);
        for k in 0..m {
            let h = f64::from(points[k + 1][0]) - f64::from(points[k][0]);
            let dy = f64::from(points[k + 1][1]) - f64::from(points[k][1]);
            delta.push(dy / h);
        }

        let mut tangents = vec![0.0_f64; n];
        tangents[0] = delta[0];
        tangents[m] = delta[m - 1];

        for k in 1..m {
            let d0 = delta[k - 1];
            let d1 = delta[k];
            if d0 == 0.0 || d1 == 0.0 || d0.signum() != d1.signum() {
                tangents[k] = 0.0;
            } else {
                tangents[k] = 0.5 * (d0 + d1);
            }
        }

        // Fritsch-Carlson monotonicity constraint: scale (alpha, beta) onto the radius-3 disk.
        for k in 0..m {
            let dk = delta[k];
            if dk == 0.0 {
                tangents[k] = 0.0;
                tangents[k + 1] = 0.0;
                continue;
            }
            let alpha = tangents[k] / dk;
            let beta = tangents[k + 1] / dk;
            let norm_sq = alpha * alpha + beta * beta;
            if norm_sq > 9.0 {
                let tau = 3.0 / norm_sq.sqrt();
                tangents[k] = tau * alpha * dk;
                tangents[k + 1] = tau * beta * dk;
            }
        }

        Ok(Self { points, tangents })
    }

    /// Returns the validated control points of this curve.
    #[must_use]
    pub fn points(&self) -> &[[f32; 2]] {
        &self.points
    }

    /// Evaluates the curve at `x`, clamping outside `[x_first, x_last]` to endpoint `y` values.
    #[must_use]
    pub fn eval(&self, x: f32) -> f32 {
        if x.is_nan() {
            return f32::NAN;
        }
        let first = self.points[0];
        if x <= first[0] {
            return first[1];
        }
        let last = self.points[self.points.len() - 1];
        if x >= last[0] {
            return last[1];
        }

        let k = self.points.partition_point(|p| p[0] <= x) - 1;
        let x0 = f64::from(self.points[k][0]);
        let y0 = f64::from(self.points[k][1]);
        let x1 = f64::from(self.points[k + 1][0]);
        let y1 = f64::from(self.points[k + 1][1]);
        let h = x1 - x0;
        let t = ((f64::from(x) - x0) / h).clamp(0.0, 1.0);
        let t2 = t * t;
        let t3 = t2 * t;

        let h00 = 2.0 * t3 - 3.0 * t2 + 1.0;
        let h10 = t3 - 2.0 * t2 + t;
        let h01 = -2.0 * t3 + 3.0 * t2;
        let h11 = t3 - t2;

        let y = h00 * y0 + h10 * h * self.tangents[k] + h01 * y1 + h11 * h * self.tangents[k + 1];
        let lo = y0.min(y1);
        let hi = y0.max(y1);
        y.clamp(lo, hi) as f32
    }
}

/// Set of monotone RGB tone curves paired with a master curve.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RgbToneCurves {
    pub master: ToneCurve,
    pub red: ToneCurve,
    pub green: ToneCurve,
    pub blue: ToneCurve,
}

/// Applies per-channel tone curves followed by the master tone curve to each pixel of `image`.
///
/// Order of evaluation per pixel:
/// `out[c] = curves.master.eval(channel_curve[c].eval(p[c]))`.
/// Alpha is preserved unchanged.
pub fn apply_tone_curves(
    image: &ImageRgba,
    curves: &RgbToneCurves,
) -> Result<ImageRgba, ImageError> {
    image.validate()?;

    let pixels = image
        .pixels
        .iter()
        .map(|&p| {
            [
                curves.master.eval(curves.red.eval(p[0])),
                curves.master.eval(curves.green.eval(p[1])),
                curves.master.eval(curves.blue.eval(p[2])),
                p[3],
            ]
        })
        .collect();
    Ok(ImageRgba {
        width: image.width,
        height: image.height,
        pixels,
    })
}

/// Parameters for the HSL secondary qualifier matte extractor.
///
/// Hue uses circular degree distance wrapping across `0°/360°`. `hue_width_deg` is the **total**
/// core band width centered at `hue_center_deg` (half-width `0.5 * hue_width_deg`), and
/// `hue_softness_deg` is the smoothstep feather width outside each side of that core band.
/// Saturation uses standard HSL saturation in `[0.0, 1.0]`, and luminance uses Rec.709 weights
/// `[0.2126, 0.7152, 0.0722]` in `[0.0, 1.0]`. Achromatic pixels (`max == min`) have `sat = 0.0`
/// and `hue = 0.0`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HslQualifierParams {
    /// Target hue center in degrees (finite; wrapped modulo `360.0`).
    pub hue_center_deg: f32,
    /// Total core hue band width in degrees (`0.0..=360.0`).
    pub hue_width_deg: f32,
    /// Smoothstep feather width in degrees outside each side of the core hue band (`0.0..=360.0`).
    pub hue_softness_deg: f32,
    /// Lower HSL saturation bound (`0.0..=sat_max`).
    pub sat_min: f32,
    /// Upper HSL saturation bound (`sat_min..=1.0`).
    pub sat_max: f32,
    /// Smoothstep feather width outside `[sat_min, sat_max]` (`0.0..=1.0`).
    pub sat_softness: f32,
    /// Lower Rec.709 luminance bound (`0.0..=luma_max`).
    pub luma_min: f32,
    /// Upper Rec.709 luminance bound (`luma_min..=1.0`).
    pub luma_max: f32,
    /// Smoothstep feather width outside `[luma_min, luma_max]` (`0.0..=1.0`).
    pub luma_softness: f32,
    /// When `true`, complements the extracted matte (`1.0 - matte`).
    pub invert: bool,
}

impl Default for HslQualifierParams {
    fn default() -> Self {
        Self {
            hue_center_deg: 0.0,
            hue_width_deg: 360.0,
            hue_softness_deg: 0.0,
            sat_min: 0.0,
            sat_max: 1.0,
            sat_softness: 0.0,
            luma_min: 0.0,
            luma_max: 1.0,
            luma_softness: 0.0,
            invert: false,
        }
    }
}

fn validate_hsl_qualifier(params: &HslQualifierParams) -> Result<(), ImageError> {
    if !params.hue_center_deg.is_finite()
        || !params.hue_width_deg.is_finite()
        || !params.hue_softness_deg.is_finite()
        || !params.sat_min.is_finite()
        || !params.sat_max.is_finite()
        || !params.sat_softness.is_finite()
        || !params.luma_min.is_finite()
        || !params.luma_max.is_finite()
        || !params.luma_softness.is_finite()
    {
        return Err(ImageError::InvalidValue);
    }
    if !(0.0..=360.0).contains(&params.hue_width_deg)
        || !(0.0..=360.0).contains(&params.hue_softness_deg)
        || !(0.0..=1.0).contains(&params.sat_min)
        || !(0.0..=1.0).contains(&params.sat_max)
        || params.sat_min > params.sat_max
        || !(0.0..=1.0).contains(&params.sat_softness)
        || !(0.0..=1.0).contains(&params.luma_min)
        || !(0.0..=1.0).contains(&params.luma_max)
        || params.luma_min > params.luma_max
        || !(0.0..=1.0).contains(&params.luma_softness)
    {
        return Err(ImageError::InvalidValue);
    }
    Ok(())
}

#[inline]
fn smoothstep_f64(edge0: f64, edge1: f64, x: f64) -> f64 {
    if edge1 <= edge0 {
        return if x >= edge0 { 1.0 } else { 0.0 };
    }
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn circular_hue_distance_deg(a: f64, b: f64) -> f64 {
    let diff = (a - b).abs().rem_euclid(360.0);
    diff.min(360.0 - diff)
}

#[inline]
fn band_matte(value: f64, min_val: f64, max_val: f64, softness: f64) -> f64 {
    let low = if value >= min_val {
        1.0
    } else if softness <= 0.0 {
        0.0
    } else {
        smoothstep_f64(min_val - softness, min_val, value)
    };
    let high = if value <= max_val {
        1.0
    } else if softness <= 0.0 {
        0.0
    } else {
        1.0 - smoothstep_f64(max_val, max_val + softness, value)
    };
    low * high
}

fn qualifier_matte(rgb: [f32; 3], params: &HslQualifierParams) -> f64 {
    let r = f64::from(rgb[0]).clamp(0.0, 1.0);
    let g = f64::from(rgb[1]).clamp(0.0, 1.0);
    let b = f64::from(rgb[2]).clamp(0.0, 1.0);

    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let delta = max - min;

    let hsl_l = 0.5 * (max + min);
    let sat = if delta <= 1e-12 {
        0.0
    } else {
        let denom = 1.0 - (2.0 * hsl_l - 1.0).abs();
        if denom <= 1e-12 {
            0.0
        } else {
            (delta / denom).clamp(0.0, 1.0)
        }
    };

    let hue_deg = if delta <= 1e-12 {
        0.0
    } else if max == r {
        60.0 * ((g - b) / delta).rem_euclid(6.0)
    } else if max == g {
        60.0 * ((b - r) / delta + 2.0)
    } else {
        60.0 * ((r - g) / delta + 4.0)
    };

    let luma = LUMA_R * r + LUMA_G * g + LUMA_B * b;

    let hue_width = f64::from(params.hue_width_deg);
    let hue_matte = if hue_width >= 360.0 {
        1.0
    } else {
        let center = f64::from(params.hue_center_deg).rem_euclid(360.0);
        let half_w = 0.5 * hue_width;
        let soft = f64::from(params.hue_softness_deg);
        let dist = circular_hue_distance_deg(hue_deg, center);
        if dist <= half_w {
            1.0
        } else if soft <= 0.0 {
            0.0
        } else {
            1.0 - smoothstep_f64(half_w, half_w + soft, dist)
        }
    };

    let sat_matte = band_matte(
        sat,
        f64::from(params.sat_min),
        f64::from(params.sat_max),
        f64::from(params.sat_softness),
    );
    let luma_matte = band_matte(
        luma,
        f64::from(params.luma_min),
        f64::from(params.luma_max),
        f64::from(params.luma_softness),
    );

    let raw = (hue_matte * sat_matte * luma_matte).clamp(0.0, 1.0);
    if params.invert { 1.0 - raw } else { raw }
}

/// Extracts an HSL secondary qualifier matte from `image`.
///
/// Each output pixel is written as grayscale opaque RGBA `[m, m, m, 1.0]`, where `m` is in
/// `[0.0, 1.0]`. Input RGB values are clamped to `[0.0, 1.0]` solely for HSL/luma analysis.
pub fn extract_hsl_qualifier_matte(
    image: &ImageRgba,
    params: &HslQualifierParams,
) -> Result<ImageRgba, ImageError> {
    image.validate()?;
    validate_hsl_qualifier(params)?;

    let pixels = image
        .pixels
        .iter()
        .map(|&p| {
            let m = qualifier_matte([p[0], p[1], p[2]], params) as f32;
            [m, m, m, 1.0]
        })
        .collect();
    Ok(ImageRgba {
        width: image.width,
        height: image.height,
        pixels,
    })
}

fn validate_color_wheels_grade(grade: &ColorWheelsGrade) -> Result<(), ImageError> {
    if !grade.lift.iter().all(|v| v.is_finite())
        || !grade.gamma.iter().all(|v| v.is_finite())
        || !grade.gain.iter().all(|v| v.is_finite())
        || !grade.saturation.is_finite()
        || !grade.exposure_stops.is_finite()
    {
        return Err(ImageError::InvalidValue);
    }
    Ok(())
}

/// Applies a [`ColorWheelsGrade`] selectively through an HSL secondary qualifier matte.
///
/// Validates `image`, `params`, `grade` (finite fields), and `mix` (finite in `[0.0, 1.0]`).
/// For each pixel, computes `w = matte * mix` and blends `orig * (1.0 - w) + graded * w` using
/// [`grade_pixel_scalar`]. Pixels with `w == 0.0` are returned bit-for-bit unchanged (preserving
/// HDR values). Alpha is preserved unchanged.
pub fn apply_secondary_grade(
    image: &ImageRgba,
    params: &HslQualifierParams,
    grade: &ColorWheelsGrade,
    mix: f32,
) -> Result<ImageRgba, ImageError> {
    image.validate()?;
    validate_hsl_qualifier(params)?;
    validate_color_wheels_grade(grade)?;
    if !mix.is_finite() || !(0.0..=1.0).contains(&mix) {
        return Err(ImageError::InvalidValue);
    }

    let mix_f64 = f64::from(mix);
    let mut pixels = Vec::with_capacity(image.pixels.len());
    for &p in &image.pixels {
        let m = qualifier_matte([p[0], p[1], p[2]], params);
        let w = (m * mix_f64).clamp(0.0, 1.0);
        if w == 0.0 {
            pixels.push(p);
            continue;
        }
        let graded = grade_pixel_scalar([p[0], p[1], p[2]], grade);
        if !graded.iter().all(|v| v.is_finite()) {
            return Err(ImageError::InvalidValue);
        }
        if w == 1.0 {
            pixels.push([graded[0], graded[1], graded[2], p[3]]);
            continue;
        }
        let inv_w = 1.0 - w;
        pixels.push([
            (f64::from(p[0]) * inv_w + f64::from(graded[0]) * w) as f32,
            (f64::from(p[1]) * inv_w + f64::from(graded[1]) * w) as f32,
            (f64::from(p[2]) * inv_w + f64::from(graded[2]) * w) as f32,
            p[3],
        ]);
    }

    Ok(ImageRgba {
        width: image.width,
        height: image.height,
        pixels,
    })
}
