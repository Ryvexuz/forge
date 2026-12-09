//! Reusable visual-quality evaluation framework (Section 12).
//!
//! Computes full-reference perceptual and structural metrics (`rmse`, `psnr_db`,
//! single-scale `ssim`, 5-scale `ms_ssim`, Sobel `gradient_similarity`, exact
//! Sharma et al. 2005 **CIEDE2000** $\Delta E_{00}$, silhouette **IoU / Dice**,
//! luminance and white-balance deltas) and generates side-by-side comparison
//! sheets + 1:1 crop PNGs for regression gates and visual inspection.

use std::fmt;

use crate::image::{ColorTag, Image, SampleFormat};
use crate::png::{PngColorType, encode_png_raw};

/// Errors produced by visual evaluation or comparison sheet generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VisualEvalError {
    EmptyImage,
    DimensionMismatch {
        ref_dims: (u32, u32),
        cand_dims: (u32, u32),
    },
    InvalidCrop(String),
    UnsupportedImageFormat(String),
    EncodeError(String),
}

impl fmt::Display for VisualEvalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyImage => write!(f, "visual eval image must have non-zero dimensions"),
            Self::DimensionMismatch {
                ref_dims,
                cand_dims,
            } => write!(
                f,
                "visual eval dimension mismatch: reference {}x{} != candidate {}x{}",
                ref_dims.0, ref_dims.1, cand_dims.0, cand_dims.1
            ),
            Self::InvalidCrop(msg) => write!(f, "invalid crop region: {msg}"),
            Self::UnsupportedImageFormat(msg) => write!(f, "unsupported image format: {msg}"),
            Self::EncodeError(msg) => write!(f, "PNG encode error: {msg}"),
        }
    }
}

impl std::error::Error for VisualEvalError {}

/// Normalized RGBA float image container for visual evaluation.
#[derive(Debug, Clone, PartialEq)]
pub struct EvalImage {
    pub width: u32,
    pub height: u32,
    /// Interleaved `[r, g, b, a]` pixels.
    pub rgba: Vec<[f32; 4]>,
    /// True if RGB channels are scene-linear; false if sRGB gamma-encoded.
    pub is_linear: bool,
}

#[inline]
pub fn srgb_to_linear(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

#[inline]
pub fn linear_to_srgb(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

impl EvalImage {
    /// Constructs an `EvalImage` from tightly packed linear `RGBA32F` floats (`w * h * 4`).
    pub fn from_linear_rgba32f(
        width: u32,
        height: u32,
        data: &[f32],
    ) -> Result<Self, VisualEvalError> {
        if width == 0 || height == 0 {
            return Err(VisualEvalError::EmptyImage);
        }
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|p| p.checked_mul(4))
            .ok_or(VisualEvalError::EmptyImage)?;
        if data.len() != expected {
            return Err(VisualEvalError::UnsupportedImageFormat(format!(
                "expected {expected} f32 values, got {}",
                data.len()
            )));
        }
        let rgba = data.as_chunks::<4>().0.to_vec();
        Ok(Self {
            width,
            height,
            rgba,
            is_linear: true,
        })
    }

    /// Constructs an `EvalImage` from tightly packed 8-bit sRGB pixels (`channels` = 1, 3, or 4).
    pub fn from_srgb_u8(
        width: u32,
        height: u32,
        channels: u8,
        data: &[u8],
    ) -> Result<Self, VisualEvalError> {
        if width == 0 || height == 0 {
            return Err(VisualEvalError::EmptyImage);
        }
        let px = (width as usize)
            .checked_mul(height as usize)
            .ok_or(VisualEvalError::EmptyImage)?;
        let expected = px
            .checked_mul(usize::from(channels))
            .ok_or(VisualEvalError::EmptyImage)?;
        if data.len() != expected {
            return Err(VisualEvalError::UnsupportedImageFormat(format!(
                "expected {expected} u8 bytes, got {}",
                data.len()
            )));
        }
        let mut rgba = Vec::with_capacity(px);
        match channels {
            1 => {
                for &g in data {
                    let v = f32::from(g) / 255.0;
                    rgba.push([v, v, v, 1.0]);
                }
            }
            3 => {
                for c in data.as_chunks::<3>().0 {
                    rgba.push([
                        f32::from(c[0]) / 255.0,
                        f32::from(c[1]) / 255.0,
                        f32::from(c[2]) / 255.0,
                        1.0,
                    ]);
                }
            }
            4 => {
                for c in data.as_chunks::<4>().0 {
                    rgba.push([
                        f32::from(c[0]) / 255.0,
                        f32::from(c[1]) / 255.0,
                        f32::from(c[2]) / 255.0,
                        f32::from(c[3]) / 255.0,
                    ]);
                }
            }
            other => {
                return Err(VisualEvalError::UnsupportedImageFormat(format!(
                    "unsupported u8 channel count {other}"
                )));
            }
        }
        Ok(Self {
            width,
            height,
            rgba,
            is_linear: false,
        })
    }

    /// Converts a generic `mediaio::image::Image` into an `EvalImage`.
    pub fn from_image(img: &Image) -> Result<Self, VisualEvalError> {
        if img.width == 0 || img.height == 0 {
            return Err(VisualEvalError::EmptyImage);
        }
        let is_linear = img.color == ColorTag::Linear;
        let px = (img.width as usize) * (img.height as usize);
        match img.sample {
            SampleFormat::U8 => {
                let mut ev = Self::from_srgb_u8(img.width, img.height, img.channels, &img.data)?;
                ev.is_linear = is_linear;
                Ok(ev)
            }
            SampleFormat::U16 => {
                let ch = usize::from(img.channels);
                if !matches!(ch, 1 | 3 | 4) || img.data.len() != px * ch * 2 {
                    return Err(VisualEvalError::UnsupportedImageFormat(
                        "U16 image requires 1, 3, or 4 channels".into(),
                    ));
                }
                let mut rgba = Vec::with_capacity(px);
                for chunk in img.data.chunks_exact(ch * 2) {
                    let read_u16 = |idx: usize| -> f32 {
                        f32::from(u16::from_le_bytes([chunk[idx * 2], chunk[idx * 2 + 1]]))
                            / 65535.0
                    };
                    let p = match ch {
                        1 => {
                            let v = read_u16(0);
                            [v, v, v, 1.0]
                        }
                        3 => [read_u16(0), read_u16(1), read_u16(2), 1.0],
                        _ => [read_u16(0), read_u16(1), read_u16(2), read_u16(3)],
                    };
                    rgba.push(p);
                }
                Ok(Self {
                    width: img.width,
                    height: img.height,
                    rgba,
                    is_linear,
                })
            }
            SampleFormat::F32 => {
                let ch = usize::from(img.channels);
                if !matches!(ch, 1 | 3 | 4) || img.data.len() != px * ch * 4 {
                    return Err(VisualEvalError::UnsupportedImageFormat(
                        "F32 image requires 1, 3, or 4 channels".into(),
                    ));
                }
                let mut rgba = Vec::with_capacity(px);
                for chunk in img.data.chunks_exact(ch * 4) {
                    let read_f32 = |idx: usize| -> f32 {
                        f32::from_le_bytes([
                            chunk[idx * 4],
                            chunk[idx * 4 + 1],
                            chunk[idx * 4 + 2],
                            chunk[idx * 4 + 3],
                        ])
                    };
                    let p = match ch {
                        1 => {
                            let v = read_f32(0);
                            [v, v, v, 1.0]
                        }
                        3 => [read_f32(0), read_f32(1), read_f32(2), 1.0],
                        _ => [read_f32(0), read_f32(1), read_f32(2), read_f32(3)],
                    };
                    rgba.push(p);
                }
                Ok(Self {
                    width: img.width,
                    height: img.height,
                    rgba,
                    is_linear: img.color != ColorTag::Srgb,
                })
            }
            other => Err(VisualEvalError::UnsupportedImageFormat(format!(
                "sample format {other:?} not supported in EvalImage"
            ))),
        }
    }

    #[inline]
    fn display_rgb(&self, idx: usize) -> [f64; 3] {
        let p = self.rgba[idx];
        if self.is_linear {
            [
                f64::from(linear_to_srgb(p[0])),
                f64::from(linear_to_srgb(p[1])),
                f64::from(linear_to_srgb(p[2])),
            ]
        } else {
            [
                f64::from(p[0].clamp(0.0, 1.0)),
                f64::from(p[1].clamp(0.0, 1.0)),
                f64::from(p[2].clamp(0.0, 1.0)),
            ]
        }
    }

    #[inline]
    fn linear_rgb(&self, idx: usize) -> [f64; 3] {
        let p = self.rgba[idx];
        if self.is_linear {
            [
                f64::from(p[0].max(0.0)),
                f64::from(p[1].max(0.0)),
                f64::from(p[2].max(0.0)),
            ]
        } else {
            [
                f64::from(srgb_to_linear(p[0])),
                f64::from(srgb_to_linear(p[1])),
                f64::from(srgb_to_linear(p[2])),
            ]
        }
    }

    /// Converts pixels into sRGB `RGBA8` bytes for PNG output or visual display.
    #[must_use]
    pub fn to_srgb_rgba8(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.rgba.len() * 4);
        for (i, p) in self.rgba.iter().enumerate() {
            let rgb = self.display_rgb(i);
            out.push((rgb[0] * 255.0).round().clamp(0.0, 255.0) as u8);
            out.push((rgb[1] * 255.0).round().clamp(0.0, 255.0) as u8);
            out.push((rgb[2] * 255.0).round().clamp(0.0, 255.0) as u8);
            out.push((f64::from(p[3].clamp(0.0, 1.0)) * 255.0).round() as u8);
        }
        out
    }
}

/// How foreground silhouette masks are derived when comparing two images.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SilhouetteMode {
    /// Uses alpha >= threshold if either image has non-opaque pixels, else luma > 0.05.
    Auto,
    /// Foreground mask where `alpha >= threshold`.
    AlphaThreshold(f32),
    /// Foreground mask where Rec.709 display luminance `>= threshold`.
    LumaThreshold(f32),
}

/// Configuration options for [`evaluate`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EvalOptions {
    pub silhouette: SilhouetteMode,
    /// Number of MS-SSIM scales (`1..=5`, default `5`).
    pub ms_ssim_scales: usize,
}

impl Default for EvalOptions {
    fn default() -> Self {
        Self {
            silhouette: SilhouetteMode::Auto,
            ms_ssim_scales: 5,
        }
    }
}

/// Full-reference visual quality evaluation report.
#[derive(Debug, Clone, PartialEq)]
pub struct VisualMetrics {
    /// Root mean squared error in display `[0, 1]` space across RGB channels.
    pub rmse: f64,
    /// Peak signal-to-noise ratio in dB (`f64::INFINITY` when `rmse == 0.0`).
    pub psnr_db: f64,
    /// Single-scale Structural Similarity Index (11x11 Gaussian window) on display luminance.
    pub ssim: f64,
    /// Multi-scale SSIM (up to 5 scales, Wang et al. 2003).
    pub ms_ssim: f64,
    /// Sobel gradient magnitude similarity in `[0, 1]`.
    pub gradient_similarity: f64,
    /// Mean perceptual CIEDE2000 ($\Delta E_{00}$) across all pixels.
    pub ciede2000_mean: f64,
    /// 95th percentile CIEDE2000 ($\Delta E_{00}$).
    pub ciede2000_p95: f64,
    /// Maximum CIEDE2000 ($\Delta E_{00}$).
    pub ciede2000_max: f64,
    /// Foreground silhouette Intersection-over-Union in `[0, 1]`.
    pub silhouette_iou: f64,
    /// Foreground silhouette Dice coefficient ($2|A \cap B| / (|A| + |B|)$) in `[0, 1]`.
    pub silhouette_dice: f64,
    /// Signed mean display luminance difference (`mean_cand_Y - mean_ref_Y`).
    pub luminance_delta: f64,
    /// Mean per-pixel absolute luminance difference.
    pub abs_luminance_delta: f64,
    /// Euclidean shift in mean CIE $(a^*, b^*)$ chromaticity (white-balance delta).
    pub white_balance_delta: f64,
}

/// Rectangular crop region in pixel coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CropRegion {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[inline]
fn rec709_luma(rgb: [f64; 3]) -> f64 {
    0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2]
}

/// Converts linear sRGB `[0, 1+]` (D65) to CIE `L*a*b*`.
pub fn linear_rgb_to_lab(rgb: [f64; 3]) -> [f64; 3] {
    // sRGB -> XYZ D65 matrix
    let x = 0.412_456_4 * rgb[0] + 0.357_576_1 * rgb[1] + 0.180_437_5 * rgb[2];
    let y = 0.212_672_9 * rgb[0] + 0.715_152_2 * rgb[1] + 0.072_175_0 * rgb[2];
    let z = 0.019_333_9 * rgb[0] + 0.119_192_0 * rgb[1] + 0.950_304_1 * rgb[2];

    const XN: f64 = 0.950_47;
    const YN: f64 = 1.000_00;
    const ZN: f64 = 1.088_83;
    const EPS: f64 = 216.0 / 24389.0; // (6/29)^3
    const KAPPA_DIV_116: f64 = (24389.0 / 27.0) / 116.0;
    const FOUR_29: f64 = 4.0 / 29.0;

    let f = |t: f64| -> f64 {
        if t > EPS {
            t.cbrt()
        } else {
            KAPPA_DIV_116 * t + FOUR_29
        }
    };

    let fx = f(x / XN);
    let fy = f(y / YN);
    let fz = f(z / ZN);
    [116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz)]
}

/// Computes exact **CIEDE2000** ($\Delta E_{00}$) perceptual color difference
/// (Sharma, Wu, Dalal 2005) with $k_L = k_C = k_H = 1.0$.
#[must_use]
pub fn ciede2000(lab1: [f64; 3], lab2: [f64; 3]) -> f64 {
    let [l1, a1, b1] = lab1;
    let [l2, a2, b2] = lab2;

    let c1 = (a1 * a1 + b1 * b1).sqrt();
    let c2 = (a2 * a2 + b2 * b2).sqrt();
    let c_bar = 0.5 * (c1 + c2);
    let c_bar7 = c_bar.powi(7);
    let twenty_five7 = 25.0_f64.powi(7);
    let g = 0.5 * (1.0 - (c_bar7 / (c_bar7 + twenty_five7)).sqrt());

    let a1_p = (1.0 + g) * a1;
    let a2_p = (1.0 + g) * a2;
    let c1_p = (a1_p * a1_p + b1 * b1).sqrt();
    let c2_p = (a2_p * a2_p + b2 * b2).sqrt();

    let hue_deg = |ap: f64, b: f64| -> f64 {
        if ap == 0.0 && b == 0.0 {
            0.0
        } else {
            let mut h = b.atan2(ap).to_degrees();
            if h < 0.0 {
                h += 360.0;
            }
            h
        }
    };
    let h1_p = hue_deg(a1_p, b1);
    let h2_p = hue_deg(a2_p, b2);

    let dl_p = l2 - l1;
    let dc_p = c2_p - c1_p;

    let c_prod = c1_p * c2_p;
    let dh_p = if c_prod == 0.0 {
        0.0
    } else {
        let diff = h2_p - h1_p;
        if diff.abs() <= 180.0 {
            diff
        } else if diff > 180.0 {
            diff - 360.0
        } else {
            diff + 360.0
        }
    };
    let d_big_h_p = 2.0 * c_prod.sqrt() * (dh_p * 0.5).to_radians().sin();

    let l_bar_p = 0.5 * (l1 + l2);
    let c_bar_p = 0.5 * (c1_p + c2_p);

    let h_bar_p = if c_prod == 0.0 {
        h1_p + h2_p
    } else if (h1_p - h2_p).abs() <= 180.0 {
        0.5 * (h1_p + h2_p)
    } else if h1_p + h2_p < 360.0 {
        0.5 * (h1_p + h2_p + 360.0)
    } else {
        0.5 * (h1_p + h2_p - 360.0)
    };

    let t = 1.0 - 0.17 * (h_bar_p - 30.0).to_radians().cos()
        + 0.24 * (2.0 * h_bar_p).to_radians().cos()
        + 0.32 * (3.0 * h_bar_p + 6.0).to_radians().cos()
        - 0.20 * (4.0 * h_bar_p - 63.0).to_radians().cos();

    let d_theta = 30.0 * (-((h_bar_p - 275.0) / 25.0).powi(2)).exp();
    let c_bar_p7 = c_bar_p.powi(7);
    let r_c = 2.0 * (c_bar_p7 / (c_bar_p7 + twenty_five7)).sqrt();
    let l_term = (l_bar_p - 50.0).powi(2);
    let s_l = 1.0 + (0.015 * l_term) / (20.0 + l_term).sqrt();
    let s_c = 1.0 + 0.045 * c_bar_p;
    let s_h = 1.0 + 0.015 * c_bar_p * t;
    let r_t = -(2.0 * d_theta).to_radians().sin() * r_c;

    let dl_term = dl_p / s_l;
    let dc_term = dc_p / s_c;
    let dh_term = d_big_h_p / s_h;

    (dl_term * dl_term + dc_term * dc_term + dh_term * dh_term + r_t * dc_term * dh_term)
        .max(0.0)
        .sqrt()
}

/// Evaluates `candidate` against `reference` using default [`EvalOptions`].
pub fn evaluate(
    reference: &EvalImage,
    candidate: &EvalImage,
) -> Result<VisualMetrics, VisualEvalError> {
    evaluate_with_options(reference, candidate, EvalOptions::default())
}

/// Evaluates `candidate` against `reference` with explicit [`EvalOptions`].
pub fn evaluate_with_options(
    reference: &EvalImage,
    candidate: &EvalImage,
    options: EvalOptions,
) -> Result<VisualMetrics, VisualEvalError> {
    if reference.width == 0 || reference.height == 0 {
        return Err(VisualEvalError::EmptyImage);
    }
    if reference.width != candidate.width || reference.height != candidate.height {
        return Err(VisualEvalError::DimensionMismatch {
            ref_dims: (reference.width, reference.height),
            cand_dims: (candidate.width, candidate.height),
        });
    }

    let w = reference.width as usize;
    let h = reference.height as usize;
    let n = w * h;

    let mut luma_ref = Vec::with_capacity(n);
    let mut luma_cand = Vec::with_capacity(n);
    let mut sum_sq_rgb = 0.0_f64;
    let mut sum_y_ref = 0.0_f64;
    let mut sum_y_cand = 0.0_f64;
    let mut sum_abs_y_diff = 0.0_f64;
    let mut sum_ab_ref = [0.0_f64; 2];
    let mut sum_ab_cand = [0.0_f64; 2];
    let mut de_values = Vec::with_capacity(n);

    for i in 0..n {
        let r_disp = reference.display_rgb(i);
        let c_disp = candidate.display_rgb(i);
        for ch in 0..3 {
            let d = c_disp[ch] - r_disp[ch];
            sum_sq_rgb += d * d;
        }
        let yr = rec709_luma(r_disp);
        let yc = rec709_luma(c_disp);
        luma_ref.push(yr);
        luma_cand.push(yc);
        sum_y_ref += yr;
        sum_y_cand += yc;
        sum_abs_y_diff += (yc - yr).abs();

        let lab_r = linear_rgb_to_lab(reference.linear_rgb(i));
        let lab_c = linear_rgb_to_lab(candidate.linear_rgb(i));
        sum_ab_ref[0] += lab_r[1];
        sum_ab_ref[1] += lab_r[2];
        sum_ab_cand[0] += lab_c[1];
        sum_ab_cand[1] += lab_c[2];
        de_values.push(ciede2000(lab_r, lab_c));
    }

    let mse = sum_sq_rgb / ((n as f64) * 3.0);
    let rmse = mse.sqrt();
    let psnr_db = if mse == 0.0 {
        f64::INFINITY
    } else {
        10.0 * (1.0 / mse).log10()
    };

    de_values.sort_by(f64::total_cmp);
    let ciede2000_mean = de_values.iter().sum::<f64>() / (n as f64);
    let p95_idx = ((n - 1) * 95) / 100;
    let ciede2000_p95 = de_values[p95_idx];
    let ciede2000_max = de_values[n - 1];

    let (ssim, ms_ssim) = compute_ssim_and_ms_ssim(&luma_ref, &luma_cand, w, h, options.ms_ssim_scales);
    let gradient_similarity = compute_gradient_similarity(&luma_ref, &luma_cand, w, h);
    let (silhouette_iou, silhouette_dice) =
        compute_silhouette_metrics(reference, candidate, &luma_ref, &luma_cand, options.silhouette);

    let mean_da = (sum_ab_cand[0] - sum_ab_ref[0]) / (n as f64);
    let mean_db = (sum_ab_cand[1] - sum_ab_ref[1]) / (n as f64);

    Ok(VisualMetrics {
        rmse,
        psnr_db,
        ssim,
        ms_ssim,
        gradient_similarity,
        ciede2000_mean,
        ciede2000_p95,
        ciede2000_max,
        silhouette_iou,
        silhouette_dice,
        luminance_delta: (sum_y_cand - sum_y_ref) / (n as f64),
        abs_luminance_delta: sum_abs_y_diff / (n as f64),
        white_balance_delta: (mean_da * mean_da + mean_db * mean_db).sqrt(),
    })
}

fn gaussian_kernel_1d(radius: usize, sigma: f64) -> Vec<f64> {
    let size = radius * 2 + 1;
    let mut k = Vec::with_capacity(size);
    let mut sum = 0.0;
    for i in 0..size {
        let x = (i as isize - radius as isize) as f64;
        let w = (-x * x / (2.0 * sigma * sigma)).exp();
        k.push(w);
        sum += w;
    }
    for w in &mut k {
        *w /= sum;
    }
    k
}

fn blur_separable_clamp(src: &[f64], w: usize, h: usize, kernel: &[f64]) -> Vec<f64> {
    let radius = kernel.len() / 2;
    let mut tmp = vec![0.0_f64; w * h];
    let mut dst = vec![0.0_f64; w * h];
    let w_max = (w - 1) as isize;
    let h_max = (h - 1) as isize;

    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let mut acc = 0.0;
            for (ki, &kw) in kernel.iter().enumerate() {
                let sx = (x as isize + ki as isize - radius as isize).clamp(0, w_max) as usize;
                acc += kw * src[row + sx];
            }
            tmp[row + x] = acc;
        }
    }

    for y in 0..h {
        for x in 0..w {
            let mut acc = 0.0;
            for (ki, &kw) in kernel.iter().enumerate() {
                let sy = (y as isize + ki as isize - radius as isize).clamp(0, h_max) as usize;
                acc += kw * tmp[sy * w + x];
            }
            dst[y * w + x] = acc;
        }
    }
    dst
}

fn ssim_components(a: &[f64], b: &[f64], w: usize, h: usize) -> (f64, f64) {
    // Use adaptive radius when image is smaller than 11x11.
    let min_dim = w.min(h);
    let radius = 5.min((min_dim.saturating_sub(1)) / 2);
    if radius == 0 {
        let mut ma = 0.0;
        let mut mb = 0.0;
        for i in 0..a.len() {
            ma += a[i];
            mb += b[i];
        }
        ma /= a.len() as f64;
        mb /= b.len() as f64;
        let mut va = 0.0;
        let mut vb = 0.0;
        let mut cov = 0.0;
        for i in 0..a.len() {
            let da = a[i] - ma;
            let db = b[i] - mb;
            va += da * da;
            vb += db * db;
            cov += da * db;
        }
        va /= a.len() as f64;
        vb /= b.len() as f64;
        cov /= a.len() as f64;
        let c1 = 0.01_f64.powi(2);
        let c2 = 0.03_f64.powi(2);
        let lum = (2.0 * ma * mb + c1) / (ma * ma + mb * mb + c1);
        let cs = (2.0 * cov + c2) / (va + vb + c2);
        return (lum * cs, cs);
    }

    let kernel = gaussian_kernel_1d(radius, 1.5);
    let mu1 = blur_separable_clamp(a, w, h, &kernel);
    let mu2 = blur_separable_clamp(b, w, h, &kernel);

    let n = w * h;
    let mut a2 = Vec::with_capacity(n);
    let mut b2 = Vec::with_capacity(n);
    let mut ab = Vec::with_capacity(n);
    for i in 0..n {
        a2.push(a[i] * a[i]);
        b2.push(b[i] * b[i]);
        ab.push(a[i] * b[i]);
    }
    let s1_full = blur_separable_clamp(&a2, w, h, &kernel);
    let s2_full = blur_separable_clamp(&b2, w, h, &kernel);
    let s12_full = blur_separable_clamp(&ab, w, h, &kernel);

    let c1 = 0.01_f64.powi(2);
    let c2 = 0.03_f64.powi(2);
    let mut ssim_sum = 0.0;
    let mut cs_sum = 0.0;
    for i in 0..n {
        let m1 = mu1[i];
        let m2 = mu2[i];
        let v1 = (s1_full[i] - m1 * m1).max(0.0);
        let v2 = (s2_full[i] - m2 * m2).max(0.0);
        let cov = s12_full[i] - m1 * m2;
        let lum = (2.0 * m1 * m2 + c1) / (m1 * m1 + m2 * m2 + c1);
        let cs = ((2.0 * cov + c2) / (v1 + v2 + c2)).clamp(0.0, 1.0);
        ssim_sum += (lum * cs).clamp(0.0, 1.0);
        cs_sum += cs;
    }
    (ssim_sum / (n as f64), cs_sum / (n as f64))
}

fn downsample_2x(src: &[f64], w: usize, h: usize) -> (Vec<f64>, usize, usize) {
    let nw = (w / 2).max(1);
    let nh = (h / 2).max(1);
    let mut out = Vec::with_capacity(nw * nh);
    for y in 0..nh {
        let y0 = (y * 2).min(h - 1);
        let y1 = (y0 + 1).min(h - 1);
        for x in 0..nw {
            let x0 = (x * 2).min(w - 1);
            let x1 = (x0 + 1).min(w - 1);
            let avg = 0.25 * (src[y0 * w + x0] + src[y0 * w + x1] + src[y1 * w + x0] + src[y1 * w + x1]);
            out.push(avg);
        }
    }
    (out, nw, nh)
}

fn compute_ssim_and_ms_ssim(
    a: &[f64],
    b: &[f64],
    w: usize,
    h: usize,
    max_scales: usize,
) -> (f64, f64) {
    const WEIGHTS: [f64; 5] = [0.0448, 0.2856, 0.3001, 0.2363, 0.1333];
    let scales = max_scales.clamp(1, 5);
    let (ssim0, cs0) = ssim_components(a, b, w, h);
    if scales == 1 || w < 4 || h < 4 {
        return (ssim0, ssim0);
    }

    let mut cs_vals = vec![cs0];
    let mut cur_a = a.to_vec();
    let mut cur_b = b.to_vec();
    let mut cw = w;
    let mut ch = h;
    let mut last_ssim = ssim0;

    for _ in 1..scales {
        if cw < 4 || ch < 4 {
            break;
        }
        let (na, nw, nh) = downsample_2x(&cur_a, cw, ch);
        let (nb, _, _) = downsample_2x(&cur_b, cw, ch);
        cur_a = na;
        cur_b = nb;
        cw = nw;
        ch = nh;
        let (s, cs) = ssim_components(&cur_a, &cur_b, cw, ch);
        last_ssim = s;
        cs_vals.push(cs);
    }

    let k = cs_vals.len();
    let w_slice = &WEIGHTS[..k];
    let w_sum: f64 = w_slice.iter().sum();
    let mut prod = 1.0_f64;
    for i in 0..k {
        let val = if i + 1 == k { last_ssim } else { cs_vals[i] };
        let weight = w_slice[i] / w_sum;
        prod *= val.max(1e-12).powf(weight);
    }
    (ssim0, prod.clamp(0.0, 1.0))
}

fn compute_gradient_similarity(a: &[f64], b: &[f64], w: usize, h: usize) -> f64 {
    if w < 2 || h < 2 {
        return 1.0;
    }
    let sobel_mag = |img: &[f64], x: usize, y: usize| -> f64 {
        let xm = x.saturating_sub(1);
        let xp = (x + 1).min(w - 1);
        let ym = y.saturating_sub(1);
        let yp = (y + 1).min(h - 1);
        let p = |px: usize, py: usize| img[py * w + px];
        let gx = -p(xm, ym) + p(xp, ym) - 2.0 * p(xm, y) + 2.0 * p(xp, y) - p(xm, yp) + p(xp, yp);
        let gy = -p(xm, ym) - 2.0 * p(x, ym) - p(xp, ym) + p(xm, yp) + 2.0 * p(x, yp) + p(xp, yp);
        (gx * gx + gy * gy).sqrt()
    };
    const C_G: f64 = 1e-4;
    let mut sum = 0.0;
    for y in 0..h {
        for x in 0..w {
            let ga = sobel_mag(a, x, y);
            let gb = sobel_mag(b, x, y);
            sum += (2.0 * ga * gb + C_G) / (ga * ga + gb * gb + C_G);
        }
    }
    sum / ((w * h) as f64)
}

fn compute_silhouette_metrics(
    reference: &EvalImage,
    candidate: &EvalImage,
    luma_ref: &[f64],
    luma_cand: &[f64],
    mode: SilhouetteMode,
) -> (f64, f64) {
    let use_alpha = match mode {
        SilhouetteMode::AlphaThreshold(_) => true,
        SilhouetteMode::LumaThreshold(_) => false,
        SilhouetteMode::Auto => {
            reference.rgba.iter().any(|p| p[3] < 0.99)
                || candidate.rgba.iter().any(|p| p[3] < 0.99)
        }
    };
    let thresh = match mode {
        SilhouetteMode::AlphaThreshold(t) | SilhouetteMode::LumaThreshold(t) => f64::from(t),
        SilhouetteMode::Auto => {
            if use_alpha {
                0.5
            } else {
                0.05
            }
        }
    };

    let mut inter = 0_u64;
    let mut union = 0_u64;
    let mut count_a = 0_u64;
    let mut count_b = 0_u64;

    for i in 0..reference.rgba.len() {
        let a_fg = if use_alpha {
            f64::from(reference.rgba[i][3]) >= thresh
        } else {
            luma_ref[i] >= thresh
        };
        let b_fg = if use_alpha {
            f64::from(candidate.rgba[i][3]) >= thresh
        } else {
            luma_cand[i] >= thresh
        };
        if a_fg {
            count_a += 1;
        }
        if b_fg {
            count_b += 1;
        }
        if a_fg && b_fg {
            inter += 1;
        }
        if a_fg || b_fg {
            union += 1;
        }
    }
    let iou = if union == 0 {
        1.0
    } else {
        (inter as f64) / (union as f64)
    };
    let denom = count_a + count_b;
    let dice = if denom == 0 {
        1.0
    } else {
        (2.0 * (inter as f64)) / (denom as f64)
    };
    (iou, dice)
}

/// Extracts a 1:1 sub-region [`EvalImage`] for close inspection.
pub fn extract_crop(img: &EvalImage, crop: CropRegion) -> Result<EvalImage, VisualEvalError> {
    if crop.width == 0 || crop.height == 0 {
        return Err(VisualEvalError::InvalidCrop("crop width/height must be > 0".into()));
    }
    if crop.x.checked_add(crop.width).is_none_or(|end| end > img.width)
        || crop.y.checked_add(crop.height).is_none_or(|end| end > img.height)
    {
        return Err(VisualEvalError::InvalidCrop(format!(
            "crop ({},{}) {}x{} exceeds image {}x{}",
            crop.x, crop.y, crop.width, crop.height, img.width, img.height
        )));
    }
    let mut rgba = Vec::with_capacity((crop.width as usize) * (crop.height as usize));
    for dy in 0..crop.height {
        let row_start = ((crop.y + dy) as usize) * (img.width as usize) + (crop.x as usize);
        rgba.extend_from_slice(&img.rgba[row_start..row_start + (crop.width as usize)]);
    }
    Ok(EvalImage {
        width: crop.width,
        height: crop.height,
        rgba,
        is_linear: img.is_linear,
    })
}

/// Encodes an `EvalImage` as an sRGB `RGBA8` PNG byte vector.
pub fn encode_eval_png(img: &EvalImage) -> Result<Vec<u8>, VisualEvalError> {
    let bytes = img.to_srgb_rgba8();
    encode_png_raw(img.width, img.height, 8, &PngColorType::Rgba, &bytes)
        .map_err(|e| VisualEvalError::EncodeError(e.to_string()))
}

/// Encodes a 1:1 crop of `img` as an sRGB `RGBA8` PNG byte vector.
pub fn generate_crop_png(img: &EvalImage, crop: CropRegion) -> Result<Vec<u8>, VisualEvalError> {
    let sub = extract_crop(img, crop)?;
    encode_eval_png(&sub)
}

/// Generates a side-by-side comparison PNG containing:
/// - Top row: `[Reference | Candidate | Amplified Absolute Error Heatmap]`
/// - Bottom rows (one per entry in `crops`): 1:1 `[Ref Crop | Cand Crop | Diff Crop]`
pub fn generate_comparison_sheet_png(
    reference: &EvalImage,
    candidate: &EvalImage,
    crops: &[CropRegion],
    diff_gain: f32,
) -> Result<Vec<u8>, VisualEvalError> {
    if reference.width == 0 || reference.height == 0 {
        return Err(VisualEvalError::EmptyImage);
    }
    if reference.width != candidate.width || reference.height != candidate.height {
        return Err(VisualEvalError::DimensionMismatch {
            ref_dims: (reference.width, reference.height),
            cand_dims: (candidate.width, candidate.height),
        });
    }

    let gain = f64::from(diff_gain.max(1.0));
    let w = reference.width as usize;
    let h = reference.height as usize;

    let ref_u8 = reference.to_srgb_rgba8();
    let cand_u8 = candidate.to_srgb_rgba8();
    let mut diff_u8 = vec![0_u8; w * h * 4];
    for i in 0..(w * h) {
        let r = reference.display_rgb(i);
        let c = candidate.display_rgb(i);
        let err = (((r[0] - c[0]).abs() + (r[1] - c[1]).abs() + (r[2] - c[2]).abs()) / 3.0 * gain)
            .clamp(0.0, 1.0);
        // Inferno-like heat ramp: black -> magenta -> orange -> white
        let rr = (err * 2.0).clamp(0.0, 1.0);
        let gg = ((err - 0.35) * 1.54).clamp(0.0, 1.0);
        let bb = if err < 0.5 {
            (err * 1.6).clamp(0.0, 1.0)
        } else {
            ((err - 0.5) * 2.0).clamp(0.0, 1.0)
        };
        diff_u8[i * 4] = (rr * 255.0).round() as u8;
        diff_u8[i * 4 + 1] = (gg * 255.0).round() as u8;
        diff_u8[i * 4 + 2] = (bb * 255.0).round() as u8;
        diff_u8[i * 4 + 3] = 255;
    }

    const GAP: usize = 4;
    let mut validated_crops = Vec::with_capacity(crops.len());
    for &c in crops {
        let _ = extract_crop(reference, c)?;
        validated_crops.push(c);
    }

    let max_crop_row_w = validated_crops
        .iter()
        .map(|c| (c.width as usize) * 3 + GAP * 2)
        .max()
        .unwrap_or(0);
    let top_w = w * 3 + GAP * 2;
    let sheet_w = top_w.max(max_crop_row_w);
    let crops_h: usize = validated_crops
        .iter()
        .map(|c| GAP + (c.height as usize))
        .sum();
    let sheet_h = h + crops_h;

    let mut canvas = vec![24_u8; sheet_w * sheet_h * 4];
    for px in canvas.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }

    let blit = |dst: &mut [u8],
                dst_w: usize,
                dx: usize,
                dy: usize,
                src: &[u8],
                src_w: usize,
                sx: usize,
                sy: usize,
                bw: usize,
                bh: usize| {
        for row in 0..bh {
            let src_off = ((sy + row) * src_w + sx) * 4;
            let dst_off = ((dy + row) * dst_w + dx) * 4;
            dst[dst_off..dst_off + bw * 4].copy_from_slice(&src[src_off..src_off + bw * 4]);
        }
    };

    blit(&mut canvas, sheet_w, 0, 0, &ref_u8, w, 0, 0, w, h);
    blit(&mut canvas, sheet_w, w + GAP, 0, &cand_u8, w, 0, 0, w, h);
    blit(&mut canvas, sheet_w, (w + GAP) * 2, 0, &diff_u8, w, 0, 0, w, h);

    let mut cur_y = h;
    for c in validated_crops {
        cur_y += GAP;
        let cw = c.width as usize;
        let ch = c.height as usize;
        let cx = c.x as usize;
        let cy = c.y as usize;
        blit(&mut canvas, sheet_w, 0, cur_y, &ref_u8, w, cx, cy, cw, ch);
        blit(&mut canvas, sheet_w, cw + GAP, cur_y, &cand_u8, w, cx, cy, cw, ch);
        blit(&mut canvas, sheet_w, (cw + GAP) * 2, cur_y, &diff_u8, w, cx, cy, cw, ch);
        cur_y += ch;
    }

    encode_png_raw(
        sheet_w as u32,
        sheet_h as u32,
        8,
        &PngColorType::Rgba,
        &canvas,
    )
    .map_err(|e| VisualEvalError::EncodeError(e.to_string()))
}
