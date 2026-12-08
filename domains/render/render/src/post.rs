//! Opt-in HDR image, bloom and display resolve.
//!
//! `Renderer::render` never calls this module. `Renderer::render_pbr` does not either: it still
//! tone-maps inside the rasterizer. These functions run only when a caller asks for them.
//!
//! The buffer is scene-referred linear radiance computed by the software rasterizer. It is not a
//! captured HDR environment, and resolving it writes an 8-bit sRGB framebuffer, not an EXR.

use crate::color::{encode_exposed, ToneMap};
use crate::framebuffer::{Framebuffer, FramebufferError};
use std::fmt;

/// Why a post pass refused its input.
#[derive(Debug, PartialEq)]
pub enum PostError {
    ZeroSize {
        width: usize,
        height: usize,
    },
    TooLarge {
        width: usize,
        height: usize,
    },
    /// Width and height differ, or the pixel count does not match.
    SizeMismatch {
        a: (usize, usize),
        b: (usize, usize),
    },
    BadParameter(String),
    Frame(FramebufferError),
}

impl fmt::Display for PostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PostError::ZeroSize { width, height } => {
                write!(f, "image size {width}x{height} is invalid")
            }
            PostError::TooLarge { width, height } => {
                write!(f, "image size {width}x{height} is too large")
            }
            PostError::SizeMismatch { a, b } => write!(
                f,
                "image size {}x{} does not match {}x{}",
                a.0, a.1, b.0, b.1
            ),
            PostError::BadParameter(s) => write!(f, "bad post parameter: {s}"),
            PostError::Frame(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for PostError {}

/// Linear radiance before exposure and tone mapping. `covered` is false where the rasterizer saw no
/// surface. `depth` is the rasterizer's window z (`clip z / clip w`), or `+∞` where nothing landed.
#[derive(Clone, Debug, PartialEq)]
pub struct HdrImage {
    pub width: usize,
    pub height: usize,
    pub radiance: Vec<[f32; 3]>,
    pub covered: Vec<bool>,
    pub depth: Vec<f32>,
}

impl HdrImage {
    pub fn new(width: usize, height: usize) -> Result<HdrImage, PostError> {
        let n = pixel_count(width, height)?;
        Ok(HdrImage {
            width,
            height,
            radiance: vec![[0.0; 3]; n],
            covered: vec![false; n],
            depth: vec![f32::INFINITY; n],
        })
    }

    /// `width * height` when that product fits in `usize`, otherwise 0.
    ///
    /// A caller that needs the overflow as an error uses [`HdrImage::checked_pixel_count`].
    /// In-range images are unchanged: the product is the same value the unchecked multiply gave.
    pub fn pixel_count(&self) -> usize {
        self.checked_pixel_count().unwrap_or(0)
    }

    /// `width * height`, or [`PostError::TooLarge`] when the product overflows.
    /// A zero side is [`PostError::ZeroSize`], the same split `HdrImage::new` uses.
    pub fn checked_pixel_count(&self) -> Result<usize, PostError> {
        pixel_count(self.width, self.height)
    }
}

fn pixel_count(width: usize, height: usize) -> Result<usize, PostError> {
    if width == 0 || height == 0 {
        return Err(PostError::ZeroSize { width, height });
    }
    width
        .checked_mul(height)
        .ok_or(PostError::TooLarge { width, height })
}

/// Bright-pass bloom added back onto an HDR image.
///
/// `threshold` and `knee` are Rec.709 luminance. `knee` 0 keeps only the part of the color above
/// the threshold (Karis). A positive knee lets a shoulder below the threshold through. `sigma` is
/// the Gaussian's standard deviation in pixels. `intensity` scales the blurred bright pass before
/// it is added. The base image is not multiplied.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bloom {
    pub threshold: f32,
    pub knee: f32,
    pub sigma: f32,
    pub intensity: f32,
}

/// Rec.709 relative luminance. Non-finite channels are treated as 0.
pub fn rec709_luminance(c: [f32; 3]) -> f32 {
    let c = finite_color(c);
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

/// Returns `src` plus bloom. `intensity == 0`, or a bright pass that is entirely 0, returns a clone
/// of `src` (same bits). Non-finite radiance is treated as 0 and does not spread.
pub fn bloom(src: &HdrImage, settings: Bloom) -> Result<HdrImage, PostError> {
    check_same_len(src)?;
    if !(settings.threshold.is_finite() && settings.threshold >= 0.0) {
        return Err(PostError::BadParameter(
            "bloom threshold must be finite and not negative".into(),
        ));
    }
    if !(settings.knee.is_finite() && settings.knee >= 0.0) {
        return Err(PostError::BadParameter(
            "bloom knee must be finite and not negative".into(),
        ));
    }
    if !(settings.sigma.is_finite() && (0.25..=4.0).contains(&settings.sigma)) {
        return Err(PostError::BadParameter(
            "bloom sigma must be finite and in 0.25..=4 pixels".into(),
        ));
    }
    if !(settings.intensity.is_finite() && settings.intensity >= 0.0) {
        return Err(PostError::BadParameter(
            "bloom intensity must be finite and not negative".into(),
        ));
    }
    if settings.intensity == 0.0 {
        return Ok(src.clone());
    }
    let n = src.pixel_count();
    let mut bright = vec![[0.0f32; 3]; n];
    let mut any = false;
    for (i, px) in src.radiance.iter().enumerate() {
        let e = extract(*px, settings.threshold, settings.knee);
        if e[0] != 0.0 || e[1] != 0.0 || e[2] != 0.0 {
            any = true;
        }
        bright[i] = e;
    }
    if !any {
        return Ok(src.clone());
    }
    let radius = gaussian_radius(settings.sigma);
    let kernel = gaussian_kernel(settings.sigma, radius);
    let blurred = blur_separable(&bright, src.width, src.height, &kernel, radius);
    let mut out = src.clone();
    for i in 0..n {
        let b = blurred[i];
        let base = finite_color(src.radiance[i]);
        let mut sum = 0.0f32;
        for k in 0..3 {
            let v = base[k] + b[k] * settings.intensity;
            out.radiance[i][k] = v;
            sum += v.abs();
        }
        if sum > 0.0 {
            out.covered[i] = true;
        }
    }
    Ok(out)
}

/// Karis quadratic threshold. `knee` 0 reduces to `color * max(L - threshold, 0) / L`.
pub fn bloom_extract(color: [f32; 3], threshold: f32, knee: f32) -> [f32; 3] {
    extract(color, threshold, knee)
}

fn extract(color: [f32; 3], threshold: f32, knee: f32) -> [f32; 3] {
    let color = finite_color(color);
    let color = [color[0].max(0.0), color[1].max(0.0), color[2].max(0.0)];
    let brightness = rec709_luminance(color);
    if !(brightness > 0.0) {
        return [0.0; 3];
    }
    let contribution = if knee == 0.0 {
        (brightness - threshold).max(0.0) / brightness
    } else {
        // "Next Generation Post Processing in Call of Duty: Advanced Warfare", the quadratic knee.
        let soft = (brightness - threshold + knee).clamp(0.0, 2.0 * knee);
        let rq = (soft * soft) / (4.0 * knee + 1.0e-5);
        (rq.max(brightness - threshold)).max(0.0) / brightness.max(1.0e-5)
    };
    if contribution == 0.0 {
        [0.0; 3]
    } else {
        [
            color[0] * contribution,
            color[1] * contribution,
            color[2] * contribution,
        ]
    }
}

/// Three standard deviations, in pixels.
///
/// Sigma in `0.25..=4` (what [`bloom`] allows) is `ceil(3 * sigma)`, the same integers as before.
/// A non-finite, zero or negative sigma is 0. A huge finite sigma is capped at 64 so the kernel
/// length cannot overflow an `i32`.
pub fn gaussian_radius(sigma: f32) -> i32 {
    if !(sigma.is_finite() && sigma > 0.0) {
        return 0;
    }
    let r = (3.0 * sigma).ceil();
    if !r.is_finite() || r > 64.0 {
        64
    } else {
        r as i32
    }
}

/// Normalized 1D Gaussian over `-radius..=radius`.
///
/// For a finite positive `sigma` and a radius in `0..=64` the weights are the same formula as
/// before. A non-positive or non-finite sigma, or a negative radius, returns `[1.0]` instead of a
/// NaN or an overflowing allocation. A radius above 64 is capped at 64; [`bloom`] never asks for
/// more than 12.
pub fn gaussian_kernel(sigma: f32, radius: i32) -> Vec<f32> {
    if !(sigma.is_finite() && sigma > 0.0) || radius < 0 {
        return vec![1.0];
    }
    let radius = radius.min(64);
    let mut w = Vec::with_capacity(radius as usize * 2 + 1);
    let mut sum = 0.0f32;
    for i in -radius..=radius {
        let x = i as f32 / sigma;
        let g = (-0.5 * x * x).exp();
        w.push(g);
        sum += g;
    }
    if sum > 0.0 {
        for g in &mut w {
            *g /= sum;
        }
    }
    w
}

fn blur_separable(
    src: &[[f32; 3]],
    width: usize,
    height: usize,
    kernel: &[f32],
    radius: i32,
) -> Vec<[f32; 3]> {
    let mut tmp = vec![[0.0f32; 3]; src.len()];
    for y in 0..height {
        for x in 0..width {
            let mut acc = [0.0f32; 3];
            for (k, &weight) in kernel.iter().enumerate() {
                let sx = (x as i32 + k as i32 - radius).clamp(0, width as i32 - 1) as usize;
                let p = src[y * width + sx];
                for c in 0..3 {
                    acc[c] += p[c] * weight;
                }
            }
            tmp[y * width + x] = acc;
        }
    }
    let mut out = vec![[0.0f32; 3]; src.len()];
    for y in 0..height {
        for x in 0..width {
            let mut acc = [0.0f32; 3];
            for (k, &weight) in kernel.iter().enumerate() {
                let sy = (y as i32 + k as i32 - radius).clamp(0, height as i32 - 1) as usize;
                let p = tmp[sy * width + x];
                for c in 0..3 {
                    acc[c] += p[c] * weight;
                }
            }
            out[y * width + x] = acc;
        }
    }
    out
}

/// Tone-map covered pixels into an 8-bit framebuffer. Uncovered pixels are `background_srgb` with
/// the top byte cleared, the same byte `render_pbr` writes where no surface lands. Exposure is
/// applied only to covered radiance.
pub fn resolve_display(
    hdr: &HdrImage,
    exposure: f32,
    op: ToneMap,
    background_srgb: u32,
) -> Result<Framebuffer, PostError> {
    check_same_len(hdr)?;
    if !(exposure.is_finite() && exposure >= 0.0) {
        return Err(PostError::BadParameter(
            "exposure must be finite and not negative".into(),
        ));
    }
    let mut fb = Framebuffer::new(hdr.width, hdr.height).map_err(PostError::Frame)?;
    let bg = background_srgb & 0x00FF_FFFF;
    let pixels = fb.pixels_mut();
    for i in 0..hdr.pixel_count() {
        pixels[i] = if hdr.covered[i] {
            encode_exposed(finite_color(hdr.radiance[i]), exposure, op)
        } else {
            bg
        };
    }
    Ok(fb)
}

/// Difference of two `0x00RRGGBB` images of the same size.
///
/// `mean` is the largest of the three per-channel mean absolute errors (8-bit steps). `p99` is the
/// nearest-rank 99th percentile of the absolute error over every channel of every pixel. `max` is
/// the largest single-channel absolute error.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ImageDiff {
    pub mean: f64,
    pub p99: f64,
    pub max: u32,
    pub channel_mean: [f64; 3],
}

pub fn diff_srgb(
    a: &[u32],
    b: &[u32],
    width: usize,
    height: usize,
) -> Result<ImageDiff, PostError> {
    let n = pixel_count(width, height)?;
    if a.len() != n || b.len() != n {
        return Err(PostError::SizeMismatch {
            a: (a.len(), 1),
            b: (width, height),
        });
    }
    let mut sum = [0.0f64; 3];
    let mut errs = Vec::with_capacity(n * 3);
    let mut max = 0u32;
    for (pa, pb) in a.iter().zip(b.iter()) {
        let ca = channels(*pa);
        let cb = channels(*pb);
        for k in 0..3 {
            let d = ca[k].abs_diff(cb[k]);
            sum[k] += d as f64;
            errs.push(d);
            max = max.max(d);
        }
    }
    let channel_mean = [sum[0] / n as f64, sum[1] / n as f64, sum[2] / n as f64];
    errs.sort_unstable();
    let rank = (0.99 * errs.len() as f64).ceil() as usize;
    let index = rank.saturating_sub(1).min(errs.len() - 1);
    Ok(ImageDiff {
        mean: channel_mean[0].max(channel_mean[1]).max(channel_mean[2]),
        p99: errs[index] as f64,
        max,
        channel_mean,
    })
}

fn channels(p: u32) -> [u32; 3] {
    [(p >> 16) & 255, (p >> 8) & 255, p & 255]
}

fn check_same_len(src: &HdrImage) -> Result<(), PostError> {
    let n = pixel_count(src.width, src.height)?;
    if src.radiance.len() != n || src.covered.len() != n || src.depth.len() != n {
        return Err(PostError::SizeMismatch {
            a: (src.width, src.height),
            b: (src.radiance.len(), src.covered.len()),
        });
    }
    Ok(())
}

fn finite_color(c: [f32; 3]) -> [f32; 3] {
    if c.iter().all(|x| x.is_finite()) {
        c
    } else {
        [0.0; 3]
    }
}
