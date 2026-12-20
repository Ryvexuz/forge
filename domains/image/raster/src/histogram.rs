//! 8-bit intensity histogram, CDF equalization LUT, contrast stretch LUT, and Otsu thresholding.

use std::fmt;

/// Errors returned by histogram construction, percentile queries, and LUT generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistError {
    /// Input slice was empty or the histogram contains zero samples.
    Empty,
    /// Input byte length was not a valid multiple of the pixel stride.
    BadLength,
    /// Requested percentile was non-finite or outside `[0.0, 100.0]`.
    PercentileOutOfRange,
    /// Contrast stretch range violated `lo < hi`.
    InvertedRange,
}

impl fmt::Display for HistError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "histogram input is empty"),
            Self::BadLength => write!(f, "RGBA8 input length must be a multiple of 4"),
            Self::PercentileOutOfRange => {
                write!(f, "percentile must be finite and within [0.0, 100.0]")
            }
            Self::InvertedRange => write!(f, "stretch range requires lo < hi"),
        }
    }
}

impl std::error::Error for HistError {}

/// 256-bin histogram for 8-bit grayscale or luma intensity values.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Histogram {
    pub bins: [u64; 256],
    pub total: u64,
}

impl Histogram {
    /// Builds a histogram from an 8-bit grayscale pixel slice.
    pub fn from_u8(pixels: &[u8]) -> Result<Histogram, HistError> {
        if pixels.is_empty() {
            return Err(HistError::Empty);
        }
        let mut bins = [0u64; 256];
        for &p in pixels {
            bins[usize::from(p)] += 1;
        }
        Ok(Histogram {
            bins,
            total: pixels.len() as u64,
        })
    }

    /// Builds a luma histogram from tightly packed RGBA8 pixels using Rec.709 integer luma:
    /// `(54 * R + 183 * G + 19 * B + 128) >> 8`.
    pub fn from_rgba8_luma(rgba: &[u8]) -> Result<Histogram, HistError> {
        let (chunks, remainder) = rgba.as_chunks::<4>();
        if !remainder.is_empty() {
            return Err(HistError::BadLength);
        }
        if chunks.is_empty() {
            return Err(HistError::Empty);
        }
        let mut bins = [0u64; 256];
        for &[r, g, b, _a] in chunks {
            let r = u32::from(r);
            let g = u32::from(g);
            let b = u32::from(b);
            let luma = ((54 * r + 183 * g + 19 * b + 128) >> 8) as usize;
            bins[luma] += 1;
        }
        Ok(Histogram {
            bins,
            total: chunks.len() as u64,
        })
    }

    /// Computes the cumulative distribution function (running sum across bins `0..=255`).
    pub fn cdf(&self) -> [u64; 256] {
        let mut cdf = [0u64; 256];
        let mut acc = 0u64;
        for (dst, &count) in cdf.iter_mut().zip(self.bins.iter()) {
            acc = acc.saturating_add(count);
            *dst = acc;
        }
        cdf
    }

    /// Returns the arithmetic mean intensity across all samples, or `0.0` if empty.
    pub fn mean(&self) -> f64 {
        if self.total == 0 {
            return 0.0;
        }
        let mut weighted_sum = 0u128;
        for (value, &count) in self.bins.iter().enumerate() {
            weighted_sum += (value as u128) * u128::from(count);
        }
        (weighted_sum as f64) / (self.total as f64)
    }

    /// Returns the intensity value at percentile `p` in `[0.0, 100.0]`.
    pub fn percentile(&self, p: f64) -> Result<u8, HistError> {
        if !p.is_finite() || !(0.0..=100.0).contains(&p) {
            return Err(HistError::PercentileOutOfRange);
        }
        let cdf = self.cdf();
        let effective_total = cdf[255];
        if self.total == 0 || effective_total == 0 {
            return Err(HistError::Empty);
        }

        let target = if p == 0.0 {
            1
        } else if p == 100.0 {
            effective_total
        } else {
            let rank = (p * (effective_total as f64) / 100.0).ceil();
            if rank >= effective_total as f64 {
                effective_total
            } else {
                (rank as u64).clamp(1, effective_total)
            }
        };

        for (value, &cum) in cdf.iter().enumerate() {
            if cum >= target {
                return Ok(value as u8);
            }
        }
        Ok(255)
    }

    /// Returns `(min, max)` occupied intensity bins, or `(0, 0)` if all bins are zero.
    pub fn min_max(&self) -> (u8, u8) {
        let Some(min_bin) = self.bins.iter().position(|&c| c > 0) else {
            return (0, 0);
        };
        let max_bin = self.bins.iter().rposition(|&c| c > 0).unwrap_or(min_bin);
        (min_bin as u8, max_bin as u8)
    }
}

fn identity_lut() -> [u8; 256] {
    std::array::from_fn(|i| i as u8)
}

/// Builds a histogram-equalization lookup table using
/// `round((cdf(v) - cdf_min) / (total - cdf_min) * 255)`.
///
/// Returns the identity LUT when the histogram is empty or represents a single intensity value.
pub fn equalize_lut(h: &Histogram) -> [u8; 256] {
    let cdf = h.cdf();
    let total = cdf[255];
    if total == 0 {
        return identity_lut();
    }

    let Some(cdf_min) = cdf.iter().copied().find(|&c| c > 0) else {
        return identity_lut();
    };
    if total <= cdf_min {
        return identity_lut();
    }

    let denom = u128::from(total - cdf_min);
    let mut lut = [0u8; 256];
    for (slot, &c) in lut.iter_mut().zip(cdf.iter()) {
        let num = u128::from(c.saturating_sub(cdf_min));
        let mapped = (num * 510 + denom) / (2 * denom);
        *slot = mapped as u8;
    }
    lut
}

/// Applies an 8-bit lookup table in place to every pixel.
pub fn apply_lut(pixels: &mut [u8], lut: &[u8; 256]) {
    for pixel in pixels.iter_mut() {
        *pixel = lut[usize::from(*pixel)];
    }
}

/// Computes Otsu's global threshold by maximizing between-class variance,
/// breaking ties toward the lowest threshold value.
pub fn otsu_threshold(h: &Histogram) -> u8 {
    let total: u128 = h.bins.iter().map(|&c| u128::from(c)).sum();
    if total == 0 {
        return 0;
    }

    let sum_total: u128 = h
        .bins
        .iter()
        .enumerate()
        .map(|(i, &c)| (i as u128) * u128::from(c))
        .sum();
    let use_exact_numerator = total.checked_mul(sum_total).is_some();

    let mut w_b = 0u128;
    let mut sum_b = 0u128;
    let mut best_var = 0.0_f64;
    let mut best_t = 0u8;

    for t in 0u8..255 {
        let count = u128::from(h.bins[usize::from(t)]);
        w_b += count;
        sum_b += u128::from(t) * count;
        let w_f = total - w_b;
        if w_b == 0 || w_f == 0 {
            continue;
        }

        let delta = if use_exact_numerator {
            (total * sum_b).abs_diff(w_b * sum_total) as f64
        } else {
            (total as f64) * (sum_b as f64) - (w_b as f64) * (sum_total as f64)
        };
        let denom = (w_b as f64) * (w_f as f64);
        let between_var = (delta * delta) / denom;

        if between_var > best_var {
            best_var = between_var;
            best_t = t;
        }
    }

    best_t
}

/// Builds a linear contrast-stretch LUT mapping `[lo, hi]` onto `[0, 255]` with endpoint clamping.
///
/// Requires `lo < hi`; otherwise returns [`HistError::InvertedRange`].
pub fn stretch_lut(lo: u8, hi: u8) -> Result<[u8; 256], HistError> {
    if lo >= hi {
        return Err(HistError::InvertedRange);
    }

    let span = u32::from(hi - lo);
    let mut lut = [0u8; 256];
    for (i, slot) in lut.iter_mut().enumerate() {
        let v = i as u8;
        *slot = if v <= lo {
            0
        } else if v >= hi {
            255
        } else {
            ((u32::from(v - lo) * 510 + span) / (2 * span)) as u8
        };
    }
    Ok(lut)
}
