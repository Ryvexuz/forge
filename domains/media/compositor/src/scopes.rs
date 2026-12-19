//! Video scopes for linear-light [`ImageRgba`] buffers:
//! - RGB + Rec.709 luma histogram with HDR low/high clip counters ([`compute_histogram`]).
//! - Top-down Rec.709 luma waveform and RGB parade ([`compute_waveform_and_parade`]).
//! - Rec.709 YCbCr vectorscope ([`compute_vectorscope`]) and 75% SMPTE color-bar targets ([`smpte75_targets`]).

use crate::image::{ImageError, ImageRgba};

// Rec.709 linear-light luminance weights (matching `src/image.rs` and `src/matte.rs`).
const LUMA_R: f64 = 0.2126;
const LUMA_G: f64 = 0.7152;
const LUMA_B: f64 = 0.0722;

// Rec.709 YCbCr chroma scale factors: 2 * (1 - Kb) and 2 * (1 - Kr).
const CB_DIVISOR: f64 = 1.8556;
const CR_DIVISOR: f64 = 1.5748;

/// RGB and Rec.709 luma histogram bins with HDR out-of-range clip counters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistogramBins {
    /// Number of bins in each channel vector (`bins > 0`).
    pub bins: usize,
    /// Per-bin pixel counts for red (clamped to `[0.0, 1.0]`).
    pub r: Vec<u64>,
    /// Per-bin pixel counts for green (clamped to `[0.0, 1.0]`).
    pub g: Vec<u64>,
    /// Per-bin pixel counts for blue (clamped to `[0.0, 1.0]`).
    pub b: Vec<u64>,
    /// Per-bin pixel counts for Rec.709 luma (clamped to `[0.0, 1.0]`).
    pub luma: Vec<u64>,
    /// Per-channel `[R, G, B]` count of pixels strictly below `0.0`.
    pub low_clip: [u64; 3],
    /// Per-channel `[R, G, B]` count of pixels strictly above `1.0`.
    pub high_clip: [u64; 3],
}

/// Luma waveform and per-channel RGB parade density traces.
///
/// Buffers are row-major with length `width * height` (`row * width + x`), where
/// `width == image.width` and `height == trace_height`.
///
/// Vertical orientation is top-down (matching [`ImageRgba`] and broadcast monitors):
/// - Row `0` (top) corresponds to signal level `1.0`.
/// - Row `height - 1` (bottom) corresponds to signal level `0.0`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaveformScope {
    /// Horizontal column count (matches `image.width`).
    pub width: u32,
    /// Vertical trace resolution (`trace_height > 0`).
    pub height: u32,
    /// Rec.709 luma waveform density buffer (`height * width`).
    pub luma: Vec<u32>,
    /// Red parade density buffer (`height * width`).
    pub r: Vec<u32>,
    /// Green parade density buffer (`height * width`).
    pub g: Vec<u32>,
    /// Blue parade density buffer (`height * width`).
    pub b: Vec<u32>,
}

/// 2D Rec.709 YCbCr chroma vectorscope density grid.
///
/// The `size * size` buffer is row-major (`row * size + col`):
/// - Horizontal axis (`col`): `Cb` from `-0.5` (`col = 0`, left) to `+0.5` (`col = size - 1`, right).
/// - Vertical axis (`row`): `Cr` from `+0.5` (`row = 0`, top) to `-0.5` (`row = size - 1`, bottom).
///
/// Matches the `(Cb, Cr)` coordinates returned by [`smpte75_targets`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Vectorscope {
    /// Side length of the square density buffer (`size > 0`).
    pub size: u32,
    /// Row-major sample density buffer (`size * size`).
    pub density: Vec<u32>,
}

#[inline]
fn rgb_to_ycbcr_709(r: f64, g: f64, b: f64) -> (f64, f64, f64) {
    let y = LUMA_R * r + LUMA_G * g + LUMA_B * b;
    let cb = (b - y) / CB_DIVISOR;
    let cr = (r - y) / CR_DIVISOR;
    (y, cb, cr)
}

#[inline]
fn histogram_bin(value: f32, bins: usize) -> usize {
    let max_bin = (bins - 1) as f64;
    (f64::from(value.clamp(0.0, 1.0)) * (bins as f64))
        .floor()
        .min(max_bin) as usize
}

#[inline]
fn waveform_row(value: f64, height: u32) -> usize {
    ((1.0 - value.clamp(0.0, 1.0)) * f64::from(height - 1)).round() as usize
}

/// Computes an RGB and Rec.709 luma histogram for `image` with HDR clip counters.
///
/// Channel values are clamped into `[0.0, 1.0]` for bin indexing (`1.0` maps to bin `bins - 1`),
/// while `low_clip` counts pixels where channel `< 0.0` and `high_clip` counts pixels where
/// channel `> 1.0`. Every channel buffer and `luma` satisfy `sum == image.width * image.height`.
///
/// # Errors
/// - [`ImageError::InvalidDimensions`] if `image` has zero dimensions or mismatched pixel length.
/// - [`ImageError::InvalidValue`] if `bins == 0`, `bins` exceeds allocation bounds, or `image`
///   contains non-finite values or alpha outside `[0.0, 1.0]`.
pub fn compute_histogram(image: &ImageRgba, bins: usize) -> Result<HistogramBins, ImageError> {
    image.validate()?;
    if bins == 0 || bins > isize::MAX as usize / size_of::<u64>() {
        return Err(ImageError::InvalidValue);
    }

    let mut r = vec![0_u64; bins];
    let mut g = vec![0_u64; bins];
    let mut b = vec![0_u64; bins];
    let mut luma = vec![0_u64; bins];
    let mut low_clip = [0_u64; 3];
    let mut high_clip = [0_u64; 3];

    let max_bin = (bins - 1) as f64;
    let bins_f64 = bins as f64;

    for p in &image.pixels {
        for (c, &val) in p[..3].iter().enumerate() {
            if val < 0.0 {
                low_clip[c] += 1;
            } else if val > 1.0 {
                high_clip[c] += 1;
            }
        }

        r[histogram_bin(p[0], bins)] += 1;
        g[histogram_bin(p[1], bins)] += 1;
        b[histogram_bin(p[2], bins)] += 1;

        let y = LUMA_R * f64::from(p[0]) + LUMA_G * f64::from(p[1]) + LUMA_B * f64::from(p[2]);
        let y_bin = (y.clamp(0.0, 1.0) * bins_f64).floor().min(max_bin) as usize;
        luma[y_bin] += 1;
    }

    Ok(HistogramBins {
        bins,
        r,
        g,
        b,
        luma,
        low_clip,
        high_clip,
    })
}

/// Computes a Rec.709 luma waveform and RGB parade trace from `image`.
///
/// Each trace buffer is row-major with length `image.width * trace_height` (`row * width + x`).
/// Vertical orientation is top-down: row `0` corresponds to value `1.0` and row
/// `trace_height - 1` corresponds to value `0.0`.
/// Values outside `[0.0, 1.0]` are clamped into the trace bounds.
///
/// # Errors
/// - [`ImageError::InvalidDimensions`] if `image` has zero/overflowing dimensions, `image.width`
///   exceeds `u32::MAX`, or `width * trace_height` overflows allocation bounds.
/// - [`ImageError::InvalidValue`] if `trace_height == 0` or `image` contains non-finite values or
///   alpha outside `[0.0, 1.0]`.
pub fn compute_waveform_and_parade(
    image: &ImageRgba,
    trace_height: u32,
) -> Result<WaveformScope, ImageError> {
    image.validate()?;
    if trace_height == 0 {
        return Err(ImageError::InvalidValue);
    }

    let width = u32::try_from(image.width).map_err(|_| ImageError::InvalidDimensions)?;
    let trace_h = usize::try_from(trace_height).map_err(|_| ImageError::InvalidDimensions)?;
    let buf_len = image
        .width
        .checked_mul(trace_h)
        .ok_or(ImageError::InvalidDimensions)?;
    if buf_len > isize::MAX as usize / size_of::<u32>() {
        return Err(ImageError::InvalidDimensions);
    }

    let mut luma = vec![0_u32; buf_len];
    let mut r = vec![0_u32; buf_len];
    let mut g = vec![0_u32; buf_len];
    let mut b = vec![0_u32; buf_len];

    let w = image.width;
    for y_img in 0..image.height {
        let img_row = y_img * w;
        for x in 0..w {
            let p = image.pixels[img_row + x];
            let rf = f64::from(p[0]);
            let gf = f64::from(p[1]);
            let bf = f64::from(p[2]);
            let y_val = LUMA_R * rf + LUMA_G * gf + LUMA_B * bf;

            let ry = waveform_row(y_val, trace_height);
            let rr = waveform_row(rf, trace_height);
            let rg = waveform_row(gf, trace_height);
            let rb = waveform_row(bf, trace_height);

            luma[ry * w + x] = luma[ry * w + x].saturating_add(1);
            r[rr * w + x] = r[rr * w + x].saturating_add(1);
            g[rg * w + x] = g[rg * w + x].saturating_add(1);
            b[rb * w + x] = b[rb * w + x].saturating_add(1);
        }
    }

    Ok(WaveformScope {
        width,
        height: trace_height,
        luma,
        r,
        g,
        b,
    })
}

/// Computes a Rec.709 YCbCr chroma vectorscope of resolution `size x size`.
///
/// Each pixel is converted using:
/// - `Y  = 0.2126 * R + 0.7152 * G + 0.0722 * B`
/// - `Cb = (B - Y) / 1.8556`
/// - `Cr = (R - Y) / 1.5748`
///
/// Coordinates are clamped to `[-0.5, 0.5]` and mapped into the row-major `density` buffer as:
/// - `col = ((Cb + 0.5) * (size - 1)).round()` (`-0.5 -> 0` left, `+0.5 -> size - 1` right)
/// - `row = ((0.5 - Cr) * (size - 1)).round()` (`+0.5 -> 0` top, `-0.5 -> size - 1` bottom)
///
/// Neutral grays/black/white (`Cb = 0, Cr = 0`) land at the center of the scope.
///
/// # Errors
/// - [`ImageError::InvalidDimensions`] if `image` has zero/mismatched dimensions or `size * size`
///   overflows allocation bounds.
/// - [`ImageError::InvalidValue`] if `size == 0` or `image` contains non-finite values or alpha
///   outside `[0.0, 1.0]`.
pub fn compute_vectorscope(image: &ImageRgba, size: u32) -> Result<Vectorscope, ImageError> {
    image.validate()?;
    if size == 0 {
        return Err(ImageError::InvalidValue);
    }

    let side = usize::try_from(size).map_err(|_| ImageError::InvalidDimensions)?;
    let buf_len = side
        .checked_mul(side)
        .ok_or(ImageError::InvalidDimensions)?;
    if buf_len > isize::MAX as usize / size_of::<u32>() {
        return Err(ImageError::InvalidDimensions);
    }

    let mut density = vec![0_u32; buf_len];
    let scale = f64::from(size - 1);

    for p in &image.pixels {
        let (_, cb, cr) = rgb_to_ycbcr_709(f64::from(p[0]), f64::from(p[1]), f64::from(p[2]));
        let col = ((cb.clamp(-0.5, 0.5) + 0.5) * scale).round() as usize;
        let row = ((0.5 - cr.clamp(-0.5, 0.5)) * scale).round() as usize;
        let idx = row * side + col;
        density[idx] = density[idx].saturating_add(1);
    }

    Ok(Vectorscope { size, density })
}

/// Returns reference `(name, Cb, Cr)` targets for 75% amplitude Rec.709 SMPTE color bars
/// in order: Yellow, Cyan, Green, Magenta, Red, Blue.
///
/// Computed from the exact same Rec.709 YCbCr conversion used by [`compute_vectorscope`]:
/// `col = ((Cb + 0.5) * (size - 1)).round()`, `row = ((0.5 - Cr) * (size - 1)).round()`.
#[must_use]
pub fn smpte75_targets() -> [(&'static str, f32, f32); 6] {
    const AMP: f64 = 0.75;
    let target = |name: &'static str, r: f64, g: f64, b: f64| {
        let (_, cb, cr) = rgb_to_ycbcr_709(r, g, b);
        (name, cb as f32, cr as f32)
    };
    [
        target("Yellow", AMP, AMP, 0.0),
        target("Cyan", 0.0, AMP, AMP),
        target("Green", 0.0, AMP, 0.0),
        target("Magenta", AMP, 0.0, AMP),
        target("Red", AMP, 0.0, 0.0),
        target("Blue", 0.0, 0.0, AMP),
    ]
}
