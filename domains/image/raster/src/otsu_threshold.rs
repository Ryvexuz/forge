//! Otsu and multi-level Otsu thresholding on 8-bit grayscale histograms.
//!
//! Provides deterministic, pure-`std` 8-bit histogram construction, single-threshold
//! Otsu segmentation with effectiveness measure, multi-level Otsu thresholding for
//! 2 to 4 classes via exhaustive prefix-sum search, and fail-closed image binarization.

use std::fmt;

/// Result of single-threshold Otsu segmentation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OtsuResult {
    /// Optimal threshold `t` partitioning values into class 0 (`<= t`) and class 1 (`> t`).
    pub threshold: u8,
    /// Maximized between-class variance `sigma_b^2`.
    pub between_class_variance: f64,
    /// Separability metric `eta = sigma_b^2 / sigma_total^2`, in `[0.0, 1.0]`.
    pub effectiveness: f64,
}

/// Errors returned by Otsu thresholding and binarization routines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OtsuError {
    /// Histogram had zero total count across all 256 bins.
    EmptyHistogram,
    /// Pixel slice was empty.
    EmptyImage,
    /// Pixel slice length did not match `width * height` (or `width * height` overflowed `usize`).
    DimensionMismatch {
        /// Expected pixel count (`width * height`, or `usize::MAX` on overflow).
        expected: usize,
        /// Actual length of the provided pixel slice.
        got: usize,
    },
    /// Requested number of classes was outside the supported `2..=4` range.
    BadLevels,
}

impl fmt::Display for OtsuError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyHistogram => write!(f, "histogram has zero total count"),
            Self::EmptyImage => write!(f, "pixel slice must not be empty"),
            Self::DimensionMismatch { expected, got } => {
                write!(f, "pixel count mismatch: expected {expected}, got {got}")
            }
            Self::BadLevels => write!(f, "class count must be within 2..=4"),
        }
    }
}

impl std::error::Error for OtsuError {}

/// Builds a 256-bin histogram from an 8-bit grayscale pixel slice.
///
/// An empty slice produces an all-zero histogram.
pub fn histogram_u8(pixels: &[u8]) -> [u64; 256] {
    let mut hist = [0u64; 256];
    for &p in pixels {
        hist[usize::from(p)] += 1;
    }
    hist
}

/// Computes the optimal 2-class Otsu threshold for an 8-bit histogram.
///
/// Threshold `t` defines class 0 as values `<= t` and class 1 as values `> t`.
/// When multiple thresholds achieve the same maximum between-class variance, the
/// smallest `t` is chosen.
///
/// Edge cases:
/// - An all-zero histogram returns [`Err(OtsuError::EmptyHistogram)`](OtsuError::EmptyHistogram).
/// - A single-valued histogram (only one non-zero bin `v`) returns `Ok` with
///   `threshold: v`, `between_class_variance: 0.0`, and `effectiveness: 0.0`.
pub fn otsu(hist: &[u64; 256]) -> Result<OtsuResult, OtsuError> {
    let (prefix_count, prefix_sum, first_nonzero, last_nonzero) = build_prefix_sums(hist);
    let total = prefix_count[256];
    let Some(first) = first_nonzero else {
        return Err(OtsuError::EmptyHistogram);
    };

    if first == last_nonzero {
        return Ok(OtsuResult {
            threshold: first as u8,
            between_class_variance: 0.0,
            effectiveness: 0.0,
        });
    }

    let total_sum = prefix_sum[256];
    let total_f64 = total as f64;
    let total_mean = (total_sum as f64) / total_f64;

    let mut total_variance = 0.0_f64;
    for (i, &count) in hist.iter().enumerate() {
        if count > 0 {
            let d = (i as f64) - total_mean;
            total_variance += ((count as f64) / total_f64) * d * d;
        }
    }

    let mut best_var = -1.0_f64;
    let mut best_t = first as u8;

    for t in first..last_nonzero {
        let c0 = prefix_count[t + 1];
        let c1 = total - c0;
        let s0 = prefix_sum[t + 1];
        let s1 = total_sum - s0;
        let var = between_class_variance_2(c0, c1, s0, s1, total_f64);
        if var > best_var {
            best_var = var;
            best_t = t as u8;
        }
    }

    let effectiveness = if total_variance > 0.0 {
        (best_var / total_variance).clamp(0.0, 1.0)
    } else {
        0.0
    };

    Ok(OtsuResult {
        threshold: best_t,
        between_class_variance: best_var,
        effectiveness,
    })
}

/// Computes optimal multi-level Otsu thresholds for `classes` in `2..=4`.
///
/// Returns `classes - 1` strictly ascending thresholds `[t_1, ..., t_{k-1}]` partitioning
/// intensity values into `classes` intervals:
/// `0..=t_1`, `(t_1 + 1)..=t_2`, ..., `(t_{k-1} + 1)..=255`.
///
/// Uses prefix sums for exact exhaustive maximization of multi-class between-class
/// variance, breaking ties by lexicographically smallest threshold vector.
/// For `classes == 2`, this matches [`otsu`] exactly.
///
/// Errors:
/// - [`OtsuError::BadLevels`] if `classes` is outside `2..=4`.
/// - [`OtsuError::EmptyHistogram`] if all histogram bins are zero.
pub fn otsu_multi(hist: &[u64; 256], classes: usize) -> Result<Vec<u8>, OtsuError> {
    if !(2..=4).contains(&classes) {
        return Err(OtsuError::BadLevels);
    }
    if classes == 2 {
        return otsu(hist).map(|res| vec![res.threshold]);
    }

    let (prefix_count, prefix_sum, first_nonzero, _) = build_prefix_sums(hist);
    let total = prefix_count[256];
    if first_nonzero.is_none() {
        return Err(OtsuError::EmptyHistogram);
    }

    let total_f64 = total as f64;
    let total_mean = (prefix_sum[256] as f64) / total_f64;

    // Precompute segment contribution w(a, b) * (mu(a, b) - mu_T)^2 for all 0 <= a <= b <= 255.
    let mut seg = vec![0.0_f64; 256 * 256];
    for a in 0..256 {
        let row = a * 256;
        let base_c = prefix_count[a];
        let base_s = prefix_sum[a];
        for b in a..256 {
            let c = prefix_count[b + 1] - base_c;
            if c > 0 {
                let s = prefix_sum[b + 1] - base_s;
                let w = (c as f64) / total_f64;
                let mean = (s as f64) / (c as f64);
                let d = mean - total_mean;
                seg[row + b] = w * d * d;
            }
        }
    }

    match classes {
        3 => {
            let mut best_var = -1.0_f64;
            let mut best_pair = (0u8, 1u8);
            for t1 in 0..254 {
                let s0 = seg[t1];
                let row1 = (t1 + 1) * 256;
                for t2 in (t1 + 1)..255 {
                    let var = s0 + seg[row1 + t2] + seg[(t2 + 1) * 256 + 255];
                    if var > best_var {
                        best_var = var;
                        best_pair = (t1 as u8, t2 as u8);
                    }
                }
            }
            Ok(vec![best_pair.0, best_pair.1])
        }
        4 => {
            // Between-class variance separates cleanly across the middle threshold t2:
            //   sigma_b^2(t1, t2, t3) = [seg(0, t1) + seg(t1+1, t2)] + [seg(t2+1, t3) + seg(t3+1, 255)]
            // Optimizing t1 and t3 independently for each t2 is exact over all 0 <= t1 < t2 < t3 <= 254.
            let mut best_var = -1.0_f64;
            let mut best_triple = (0u8, 1u8, 2u8);

            for t2 in 1..254 {
                let mut best_left_var = -1.0_f64;
                let mut best_t1 = 0usize;
                for t1 in 0..t2 {
                    let left = seg[t1] + seg[(t1 + 1) * 256 + t2];
                    if left > best_left_var {
                        best_left_var = left;
                        best_t1 = t1;
                    }
                }

                let row2 = (t2 + 1) * 256;
                let mut best_right_var = -1.0_f64;
                let mut best_t3 = t2 + 1;
                for t3 in (t2 + 1)..255 {
                    let right = seg[row2 + t3] + seg[(t3 + 1) * 256 + 255];
                    if right > best_right_var {
                        best_right_var = right;
                        best_t3 = t3;
                    }
                }

                let total_var = best_left_var + best_right_var;
                let candidate = (best_t1 as u8, t2 as u8, best_t3 as u8);
                if total_var > best_var || (total_var == best_var && candidate < best_triple) {
                    best_var = total_var;
                    best_triple = candidate;
                }
            }
            Ok(vec![best_triple.0, best_triple.1, best_triple.2])
        }
        _ => Err(OtsuError::BadLevels),
    }
}

/// Binarizes an 8-bit grayscale image using threshold `t`.
///
/// Pixels with value `<= t` map to `0` (class 0) and pixels with value `> t`
/// map to `255` (class 1).
///
/// Errors:
/// - [`OtsuError::EmptyImage`] if `pixels` is empty.
/// - [`OtsuError::DimensionMismatch`] if `width * height` overflows `usize` or
///   does not equal `pixels.len()`.
pub fn binarize(pixels: &[u8], width: usize, height: usize, t: u8) -> Result<Vec<u8>, OtsuError> {
    if pixels.is_empty() {
        return Err(OtsuError::EmptyImage);
    }

    let expected = match width.checked_mul(height) {
        Some(expected) => expected,
        None => {
            return Err(OtsuError::DimensionMismatch {
                expected: usize::MAX,
                got: pixels.len(),
            });
        }
    };

    if expected != pixels.len() {
        return Err(OtsuError::DimensionMismatch {
            expected,
            got: pixels.len(),
        });
    }

    let mut out = Vec::with_capacity(pixels.len());
    for &p in pixels {
        out.push(if p <= t { 0 } else { 255 });
    }
    Ok(out)
}

fn build_prefix_sums(hist: &[u64; 256]) -> ([u128; 257], [u128; 257], Option<usize>, usize) {
    let mut prefix_count = [0u128; 257];
    let mut prefix_sum = [0u128; 257];
    let mut first_nonzero = None;
    let mut last_nonzero = 0usize;

    for (i, &count) in hist.iter().enumerate() {
        let c = u128::from(count);
        prefix_count[i + 1] = prefix_count[i] + c;
        prefix_sum[i + 1] = prefix_sum[i] + (i as u128) * c;
        if count > 0 {
            if first_nonzero.is_none() {
                first_nonzero = Some(i);
            }
            last_nonzero = i;
        }
    }

    (prefix_count, prefix_sum, first_nonzero, last_nonzero)
}

#[inline]
fn between_class_variance_2(c0: u128, c1: u128, s0: u128, s1: u128, total_f64: f64) -> f64 {
    if let (Some(a), Some(b), Some(c_prod)) =
        (c0.checked_mul(s1), c1.checked_mul(s0), c0.checked_mul(c1))
    {
        let diff = a.abs_diff(b) as f64;
        let denom = (c_prod as f64) * total_f64 * total_f64;
        (diff * diff) / denom
    } else {
        let w0 = (c0 as f64) / total_f64;
        let w1 = (c1 as f64) / total_f64;
        let mu0 = (s0 as f64) / (c0 as f64);
        let mu1 = (s1 as f64) / (c1 as f64);
        let d = mu1 - mu0;
        w0 * w1 * d * d
    }
}
