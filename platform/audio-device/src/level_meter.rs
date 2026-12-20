//! Offline audio level metering: peak, RMS, dBFS conversion, crest factor, DC offset, and
//! fixed-block windowed metering.
//!
//! All slice operations use deterministic sequential `f64` accumulation and validate inputs
//! fail-closed, rejecting empty slices and non-finite (`NaN` / `±Inf`) samples with the first
//! offending index.

use std::fmt;

/// Errors returned by offline level metering and dBFS conversion functions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LevelError {
    /// The input sample slice is empty.
    Empty,
    /// A `NaN` or non-finite value was encountered. For slice inputs, `index` is the first
    /// offending sample index; for scalar conversions, `index` is `0`.
    NonFinite { index: usize },
    /// [`BlockMeter::new`] was given a `block_len` of zero.
    ZeroBlock,
    /// All samples are zero, so crest factor (`peak / rms`) is undefined.
    Silent,
}

impl fmt::Display for LevelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("sample slice must not be empty"),
            Self::NonFinite { index } => {
                write!(f, "non-finite value encountered at index {index}")
            }
            Self::ZeroBlock => f.write_str("block length must be at least 1"),
            Self::Silent => f.write_str("crest factor is undefined for silent (all-zero) input"),
        }
    }
}

impl std::error::Error for LevelError {}

/// Converts linear amplitude `a` to decibels relative to full scale (`20 * log10(|a|)`).
///
/// - When `a == 0.0` (including `-0.0`), returns `Ok(f64::NEG_INFINITY)` as a documented sentinel
///   for digital silence.
/// - Rejects `NaN` and `±Inf` with [`LevelError::NonFinite`].
pub fn amplitude_to_dbfs(a: f64) -> Result<f64, LevelError> {
    if !a.is_finite() {
        return Err(LevelError::NonFinite { index: 0 });
    }
    if a == 0.0 {
        return Ok(f64::NEG_INFINITY);
    }
    Ok(20.0 * a.abs().log10())
}

/// Converts decibels relative to full scale (`db`) to linear amplitude (`10^(db / 20)`).
///
/// - When `db == f64::NEG_INFINITY`, returns `Ok(0.0)`.
/// - Rejects `NaN`, `+Inf`, and values whose linear amplitude overflows `f64` with
///   [`LevelError::NonFinite`].
pub fn dbfs_to_amplitude(db: f64) -> Result<f64, LevelError> {
    if db == f64::NEG_INFINITY {
        return Ok(0.0);
    }
    if !db.is_finite() {
        return Err(LevelError::NonFinite { index: 0 });
    }
    let amp = 10.0_f64.powf(db / 20.0);
    if !amp.is_finite() {
        return Err(LevelError::NonFinite { index: 0 });
    }
    Ok(amp)
}

/// Computes peak and RMS in a single deterministic sequential pass over `samples`, reporting any
/// non-finite sample index offset by `index_offset`.
fn peak_and_rms_slice(samples: &[f32], index_offset: usize) -> Result<(f32, f64), LevelError> {
    if samples.is_empty() {
        return Err(LevelError::Empty);
    }
    let mut max_peak = 0.0_f32;
    let mut sum_sq = 0.0_f64;
    for (i, &s) in samples.iter().enumerate() {
        if !s.is_finite() {
            return Err(LevelError::NonFinite {
                index: index_offset + i,
            });
        }
        let mag = s.abs();
        if mag > max_peak {
            max_peak = mag;
        }
        let v = f64::from(s);
        sum_sq += v * v;
    }
    let rms_val = (sum_sq / (samples.len() as f64)).sqrt();
    Ok((max_peak, rms_val))
}

/// Returns the maximum absolute sample amplitude in `samples`.
///
/// Rejects empty slices with [`LevelError::Empty`] and any `NaN`/`±Inf` sample with
/// [`LevelError::NonFinite`] pointing to the first offending index.
pub fn peak(samples: &[f32]) -> Result<f32, LevelError> {
    if samples.is_empty() {
        return Err(LevelError::Empty);
    }
    let mut max_peak = 0.0_f32;
    for (index, &s) in samples.iter().enumerate() {
        if !s.is_finite() {
            return Err(LevelError::NonFinite { index });
        }
        let mag = s.abs();
        if mag > max_peak {
            max_peak = mag;
        }
    }
    Ok(max_peak)
}

/// Returns the root-mean-square level of `samples` using deterministic sequential `f64`
/// accumulation.
///
/// Rejects empty slices with [`LevelError::Empty`] and any `NaN`/`±Inf` sample with
/// [`LevelError::NonFinite`] pointing to the first offending index.
pub fn rms(samples: &[f32]) -> Result<f64, LevelError> {
    if samples.is_empty() {
        return Err(LevelError::Empty);
    }
    let mut sum_sq = 0.0_f64;
    for (index, &s) in samples.iter().enumerate() {
        if !s.is_finite() {
            return Err(LevelError::NonFinite { index });
        }
        let v = f64::from(s);
        sum_sq += v * v;
    }
    Ok((sum_sq / (samples.len() as f64)).sqrt())
}

/// Returns the crest factor of `samples` in dB (`20 * log10(peak / rms)`).
///
/// Rejects empty slices with [`LevelError::Empty`], any `NaN`/`±Inf` sample with
/// [`LevelError::NonFinite`], and all-zero input with [`LevelError::Silent`].
pub fn crest_factor_db(samples: &[f32]) -> Result<f64, LevelError> {
    let (max_peak, rms_val) = peak_and_rms_slice(samples, 0)?;
    if rms_val == 0.0 {
        return Err(LevelError::Silent);
    }
    // Mathematically peak >= rms for every non-empty finite signal; clamp to 1.0 to guard against
    // 1-ULP rounding on constant-magnitude signals producing a tiny negative value.
    let ratio = (f64::from(max_peak) / rms_val).max(1.0);
    Ok(20.0 * ratio.log10())
}

/// Returns the arithmetic mean (DC offset) of `samples` using deterministic sequential `f64`
/// accumulation.
///
/// Rejects empty slices with [`LevelError::Empty`] and any `NaN`/`±Inf` sample with
/// [`LevelError::NonFinite`] pointing to the first offending index.
pub fn dc_offset(samples: &[f32]) -> Result<f64, LevelError> {
    if samples.is_empty() {
        return Err(LevelError::Empty);
    }
    let mut sum = 0.0_f64;
    for (index, &s) in samples.iter().enumerate() {
        if !s.is_finite() {
            return Err(LevelError::NonFinite { index });
        }
        sum += f64::from(s);
    }
    Ok(sum / (samples.len() as f64))
}

/// Measured peak and RMS levels for a single contiguous block of samples.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BlockLevel {
    /// Starting sample index of this block within the input slice.
    pub start: usize,
    /// Number of samples in this block (may be smaller than `block_len` for the final block).
    pub len: usize,
    /// Maximum absolute sample amplitude in this block.
    pub peak: f32,
    /// Root-mean-square level of this block.
    pub rms: f64,
}

/// Fixed-length offline block level meter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockMeter {
    block_len: usize,
}

impl BlockMeter {
    /// Creates a new [`BlockMeter`] with the given `block_len`.
    ///
    /// Rejects `block_len == 0` with [`LevelError::ZeroBlock`].
    pub fn new(block_len: usize) -> Result<Self, LevelError> {
        if block_len == 0 {
            return Err(LevelError::ZeroBlock);
        }
        Ok(Self { block_len })
    }

    /// Returns the configured block length in samples.
    pub fn block_len(&self) -> usize {
        self.block_len
    }

    /// Measures peak and RMS levels for consecutive blocks of `samples`.
    ///
    /// Any trailing partial block is included with its true `len`. Rejects empty slices with
    /// [`LevelError::Empty`] and any `NaN`/`±Inf` sample with [`LevelError::NonFinite`] reporting
    /// the sample's index in `samples`.
    pub fn measure(&self, samples: &[f32]) -> Result<Vec<BlockLevel>, LevelError> {
        if samples.is_empty() {
            return Err(LevelError::Empty);
        }
        let num_blocks = samples.len().div_ceil(self.block_len);
        let mut levels = Vec::with_capacity(num_blocks);
        for (block_idx, chunk) in samples.chunks(self.block_len).enumerate() {
            let start = block_idx * self.block_len;
            let (block_peak, block_rms) = peak_and_rms_slice(chunk, start)?;
            levels.push(BlockLevel {
                start,
                len: chunk.len(),
                peak: block_peak,
                rms: block_rms,
            });
        }
        Ok(levels)
    }
}
