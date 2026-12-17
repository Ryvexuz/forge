//! Stroke-to-display latency measurement (`t0 -> t1 -> t2`) and summary statistics.
//!
//! Each [`LagSample`] records three monotonic timestamps in microseconds:
//! - `t0_input_us`: pen/pointer event arrival
//! - `t1_raster_us`: brush rasterization completion
//! - `t2_present_us`: viewport/display presentation completion
//!
//! Non-monotonic timestamps (`t1 < t0` or `t2 < t1`) are rejected with a
//! structured [`LagError`]. Percentiles (`p50`, `p95`, `p99`) use the standard
//! nearest-rank definition: for `n` sorted samples and percentile `p` in `1..=100`,
//! the 0-based index is `ceil(n * p / 100) - 1`.

use std::fmt;

/// Validation errors for latency timestamps and sample sets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LagError {
    /// Raster timestamp `t1` preceded input timestamp `t0` (`t1 < t0`).
    RasterBeforeInput { t0_us: u64, t1_us: u64 },
    /// Present timestamp `t2` preceded raster timestamp `t1` (`t2 < t1`).
    PresentBeforeRaster { t1_us: u64, t2_us: u64 },
    /// A stream sample's `t0` went backwards relative to the previous sample.
    NonMonotonicInput { previous_t0_us: u64, t0_us: u64 },
    /// Summary statistics require at least one sample.
    EmptySamples,
}

impl fmt::Display for LagError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RasterBeforeInput { t0_us, t1_us } => {
                write!(
                    f,
                    "raster timestamp t1 ({t1_us} us) < input timestamp t0 ({t0_us} us)"
                )
            }
            Self::PresentBeforeRaster { t1_us, t2_us } => {
                write!(
                    f,
                    "present timestamp t2 ({t2_us} us) < raster timestamp t1 ({t1_us} us)"
                )
            }
            Self::NonMonotonicInput {
                previous_t0_us,
                t0_us,
            } => write!(
                f,
                "input timestamp t0 ({t0_us} us) < previous sample t0 ({previous_t0_us} us)"
            ),
            Self::EmptySamples => f.write_str("cannot compute lag statistics from zero samples"),
        }
    }
}

impl std::error::Error for LagError {}

/// One `t0 -> t1 -> t2` stroke-to-display latency observation in microseconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LagSample {
    pub t0_input_us: u64,
    pub t1_raster_us: u64,
    pub t2_present_us: u64,
}

impl LagSample {
    /// Constructs a validated lag sample enforcing `t0 <= t1 <= t2`.
    pub fn new(t0_input_us: u64, t1_raster_us: u64, t2_present_us: u64) -> Result<Self, LagError> {
        let sample = Self {
            t0_input_us,
            t1_raster_us,
            t2_present_us,
        };
        sample.validate()?;
        Ok(sample)
    }

    /// Constructs a validated lag sample from nanosecond monotonic timestamps,
    /// validating ordering before truncating to microseconds.
    pub fn from_nanos(
        t0_input_ns: u64,
        t1_raster_ns: u64,
        t2_present_ns: u64,
    ) -> Result<Self, LagError> {
        if t1_raster_ns < t0_input_ns {
            return Err(LagError::RasterBeforeInput {
                t0_us: t0_input_ns / 1_000,
                t1_us: t1_raster_ns / 1_000,
            });
        }
        if t2_present_ns < t1_raster_ns {
            return Err(LagError::PresentBeforeRaster {
                t1_us: t1_raster_ns / 1_000,
                t2_us: t2_present_ns / 1_000,
            });
        }
        Ok(Self {
            t0_input_us: t0_input_ns / 1_000,
            t1_raster_us: t1_raster_ns / 1_000,
            t2_present_us: t2_present_ns / 1_000,
        })
    }

    /// Verifies `t0_input_us <= t1_raster_us <= t2_present_us`.
    pub fn validate(&self) -> Result<(), LagError> {
        if self.t1_raster_us < self.t0_input_us {
            return Err(LagError::RasterBeforeInput {
                t0_us: self.t0_input_us,
                t1_us: self.t1_raster_us,
            });
        }
        if self.t2_present_us < self.t1_raster_us {
            return Err(LagError::PresentBeforeRaster {
                t1_us: self.t1_raster_us,
                t2_us: self.t2_present_us,
            });
        }
        Ok(())
    }

    /// Returns `t1 - t0` in microseconds after validating monotonic ordering.
    pub fn input_to_raster_us(&self) -> Result<u64, LagError> {
        self.validate()?;
        Ok(self.t1_raster_us - self.t0_input_us)
    }

    /// Returns `t2 - t1` in microseconds after validating monotonic ordering.
    pub fn raster_to_present_us(&self) -> Result<u64, LagError> {
        self.validate()?;
        Ok(self.t2_present_us - self.t1_raster_us)
    }

    /// Returns `t2 - t0` in microseconds after validating monotonic ordering.
    pub fn end_to_end_us(&self) -> Result<u64, LagError> {
        self.validate()?;
        Ok(self.t2_present_us - self.t0_input_us)
    }
}

/// Summary statistics for a single latency stage in microseconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StageStats {
    pub count: usize,
    pub min_us: u64,
    pub mean_us: f64,
    pub p50_us: u64,
    pub p95_us: u64,
    pub p99_us: u64,
    pub max_us: u64,
}

impl StageStats {
    /// Computes count, min, mean, nearest-rank p50/p95/p99, and max over `durations_us`.
    pub fn from_durations_us(durations_us: &[u64]) -> Result<Self, LagError> {
        if durations_us.is_empty() {
            return Err(LagError::EmptySamples);
        }
        let mut sorted = durations_us.to_vec();
        sorted.sort_unstable();
        let count = sorted.len();
        let sum: u128 = sorted.iter().map(|&v| u128::from(v)).sum();
        let mean_us = sum as f64 / count as f64;
        Ok(Self {
            count,
            min_us: sorted[0],
            mean_us,
            p50_us: percentile_nearest_rank(&sorted, 50).unwrap_or(sorted[0]),
            p95_us: percentile_nearest_rank(&sorted, 95).unwrap_or(sorted[count - 1]),
            p99_us: percentile_nearest_rank(&sorted, 99).unwrap_or(sorted[count - 1]),
            max_us: sorted[count - 1],
        })
    }
}

/// Nearest-rank percentile on a non-empty ascending slice.
///
/// For `percentile` in `1..=100`, returns the element at 0-based index
/// `ceil(sorted.len() * percentile / 100) - 1`. `percentile == 0` returns the
/// minimum element and values above `100` clamp to the maximum element.
pub fn percentile_nearest_rank(sorted: &[u64], percentile: u8) -> Option<u64> {
    if sorted.is_empty() {
        return None;
    }
    if percentile == 0 {
        return Some(sorted[0]);
    }
    let p = u128::from(percentile.min(100));
    let n = sorted.len() as u128;
    let rank = (n * p).div_ceil(100) as usize;
    let index = rank.saturating_sub(1).min(sorted.len() - 1);
    Some(sorted[index])
}

/// Full `t0 -> t1 -> t2` summary statistics across all three pipeline stages.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LagStats {
    pub count: usize,
    pub input_to_raster: StageStats,
    pub raster_to_present: StageStats,
    pub end_to_end: StageStats,
}

impl LagStats {
    /// Validates every sample (`t0 <= t1 <= t2`) and computes stage statistics.
    pub fn from_samples(samples: &[LagSample]) -> Result<Self, LagError> {
        if samples.is_empty() {
            return Err(LagError::EmptySamples);
        }
        let mut input_to_raster = Vec::with_capacity(samples.len());
        let mut raster_to_present = Vec::with_capacity(samples.len());
        let mut end_to_end = Vec::with_capacity(samples.len());
        for sample in samples {
            sample.validate()?;
            input_to_raster.push(sample.t1_raster_us - sample.t0_input_us);
            raster_to_present.push(sample.t2_present_us - sample.t1_raster_us);
            end_to_end.push(sample.t2_present_us - sample.t0_input_us);
        }
        Ok(Self {
            count: samples.len(),
            input_to_raster: StageStats::from_durations_us(&input_to_raster)?,
            raster_to_present: StageStats::from_durations_us(&raster_to_present)?,
            end_to_end: StageStats::from_durations_us(&end_to_end)?,
        })
    }
}

/// Accumulates validated [`LagSample`] observations and computes [`LagStats`].
#[derive(Clone, Debug, Default)]
pub struct LagRecorder {
    samples: Vec<LagSample>,
}

impl LagRecorder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            samples: Vec::with_capacity(capacity),
        }
    }

    /// Validates `t0 <= t1 <= t2` and appends a sample.
    pub fn record(
        &mut self,
        t0_input_us: u64,
        t1_raster_us: u64,
        t2_present_us: u64,
    ) -> Result<LagSample, LagError> {
        let sample = LagSample::new(t0_input_us, t1_raster_us, t2_present_us)?;
        self.samples.push(sample);
        Ok(sample)
    }

    /// Validates `t0 <= t1 <= t2` AND enforces that `t0` is non-decreasing
    /// relative to the previous recorded sample.
    pub fn record_monotonic(
        &mut self,
        t0_input_us: u64,
        t1_raster_us: u64,
        t2_present_us: u64,
    ) -> Result<LagSample, LagError> {
        let sample = LagSample::new(t0_input_us, t1_raster_us, t2_present_us)?;
        if let Some(prev) = self.samples.last()
            && sample.t0_input_us < prev.t0_input_us
        {
            return Err(LagError::NonMonotonicInput {
                previous_t0_us: prev.t0_input_us,
                t0_us: sample.t0_input_us,
            });
        }
        self.samples.push(sample);
        Ok(sample)
    }

    /// Validates and appends an existing [`LagSample`].
    pub fn record_sample(&mut self, sample: LagSample) -> Result<(), LagError> {
        sample.validate()?;
        self.samples.push(sample);
        Ok(())
    }

    pub fn len(&self) -> usize {
        self.samples.len()
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    pub fn samples(&self) -> &[LagSample] {
        &self.samples
    }

    pub fn clear(&mut self) {
        self.samples.clear();
    }

    /// Computes summary statistics across all recorded samples.
    pub fn stats(&self) -> Result<LagStats, LagError> {
        LagStats::from_samples(&self.samples)
    }
}
