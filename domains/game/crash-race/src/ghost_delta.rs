//! Ghost-lap time delta computation indexed by track distance.
//!
//! A [`GhostLap`] stores a strictly distance-ordered sequence of
//! [`GhostSample`] points with non-decreasing timestamps and non-negative
//! starting values. Queries use binary search plus linear interpolation over
//! the sample table, returning exact values at sample distances and failing
//! closed on any invalid or out-of-range input.
//!
//! Pure `std` implementation with no dependency on `track` or `lap_timer`
//! and no `unsafe` code.

use std::fmt;

/// A single distance/time observation recorded along a lap.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GhostSample {
    /// Track distance along the lap in meters.
    pub distance_m: f64,
    /// Elapsed lap time in seconds.
    pub time_s: f64,
}

/// Errors returned by [`GhostLap`] construction, queries, and [`delta_trace`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GhostError {
    /// Fewer than two samples were supplied to [`GhostLap::new`].
    TooFewSamples { got: usize },
    /// A sample (or input parameter) contained a `NaN` or infinite value.
    NonFinite { index: usize },
    /// Sample distances were not strictly increasing at `index`.
    NonMonotonicDistance { index: usize },
    /// Sample times decreased at `index`.
    NonMonotonicTime { index: usize },
    /// The first sample had a negative distance or negative time.
    NegativeStart,
    /// A queried distance or step was outside the valid range.
    OutOfRange { distance: f64, max: f64 },
}

impl fmt::Display for GhostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GhostError::TooFewSamples { got } => {
                write!(f, "ghost lap: expected at least 2 samples, got {got}")
            }
            GhostError::NonFinite { index } => {
                write!(f, "ghost lap: non-finite value at index {index}")
            }
            GhostError::NonMonotonicDistance { index } => {
                write!(
                    f,
                    "ghost lap: distance must strictly increase (index {index})"
                )
            }
            GhostError::NonMonotonicTime { index } => {
                write!(f, "ghost lap: time must be non-decreasing (index {index})")
            }
            GhostError::NegativeStart => {
                write!(
                    f,
                    "ghost lap: initial distance and time must be non-negative"
                )
            }
            GhostError::OutOfRange { distance, max } => {
                write!(
                    f,
                    "ghost lap: distance {distance} is out of range (max {max})"
                )
            }
        }
    }
}

impl std::error::Error for GhostError {}

/// Validated sequence of distance/time samples representing a reference lap.
#[derive(Clone, Debug, PartialEq)]
pub struct GhostLap {
    samples: Vec<GhostSample>,
}

impl GhostLap {
    /// Construct a validated [`GhostLap`] from `samples`.
    ///
    /// Requirements:
    /// - At least 2 samples.
    /// - All `distance_m` and `time_s` values must be finite.
    /// - First sample's `distance_m` and `time_s` must be `>= 0.0`.
    /// - Distances must strictly increase (`samples[i].distance_m > samples[i - 1].distance_m`).
    /// - Times must be non-decreasing (`samples[i].time_s >= samples[i - 1].time_s`).
    pub fn new(samples: Vec<GhostSample>) -> Result<Self, GhostError> {
        if samples.len() < 2 {
            return Err(GhostError::TooFewSamples { got: samples.len() });
        }

        for (i, sample) in samples.iter().enumerate() {
            if !sample.distance_m.is_finite() || !sample.time_s.is_finite() {
                return Err(GhostError::NonFinite { index: i });
            }
            if i == 0 {
                if sample.distance_m < 0.0 || sample.time_s < 0.0 {
                    return Err(GhostError::NegativeStart);
                }
            } else {
                let prev = samples[i - 1];
                if sample.distance_m <= prev.distance_m {
                    return Err(GhostError::NonMonotonicDistance { index: i });
                }
                if sample.time_s < prev.time_s {
                    return Err(GhostError::NonMonotonicTime { index: i });
                }
            }
        }

        Ok(Self { samples })
    }

    /// Borrow the underlying validated sample slice.
    pub fn samples(&self) -> &[GhostSample] {
        &self.samples
    }

    /// Interpolate the ghost time at `distance` using binary search and linear interpolation.
    ///
    /// Exact sample distances return the stored sample time without division.
    /// Distances outside `[d_first, d_last]` (or non-finite values) return
    /// [`GhostError::OutOfRange`].
    pub fn time_at(&self, distance: f64) -> Result<f64, GhostError> {
        let first = self.samples[0];
        let last = self.samples[self.samples.len() - 1];
        if !distance.is_finite() || distance < first.distance_m || distance > last.distance_m {
            return Err(GhostError::OutOfRange {
                distance,
                max: last.distance_m,
            });
        }

        let idx = self.samples.partition_point(|s| s.distance_m < distance);
        if self.samples[idx].distance_m == distance {
            return Ok(self.samples[idx].time_s);
        }

        let lo = self.samples[idx - 1];
        let hi = self.samples[idx];
        let frac = (distance - lo.distance_m) / (hi.distance_m - lo.distance_m);
        Ok(lo.time_s + (hi.time_s - lo.time_s) * frac)
    }

    /// Compute `current_time - ghost.time_at(current_distance)`.
    ///
    /// A positive value means the current lap is slower than the ghost at
    /// `current_distance`; a negative value means it is faster.
    pub fn delta(&self, current_distance: f64, current_time: f64) -> Result<f64, GhostError> {
        if !current_time.is_finite() {
            return Err(GhostError::NonFinite { index: 0 });
        }
        let ghost_time = self.time_at(current_distance)?;
        Ok(current_time - ghost_time)
    }

    /// Total distance covered by the lap (`d_last - d_first`) in meters.
    pub fn lap_length(&self) -> f64 {
        let first = self.samples[0];
        let last = self.samples[self.samples.len() - 1];
        last.distance_m - first.distance_m
    }

    /// Total elapsed time of the lap (`t_last - t_first`) in seconds.
    pub fn lap_time(&self) -> f64 {
        let first = self.samples[0];
        let last = self.samples[self.samples.len() - 1];
        last.time_s - first.time_s
    }

    /// Return the index of the lap with the minimal [`GhostLap::lap_time`].
    ///
    /// Ties go to the lowest index. Returns `None` if `laps` is empty.
    pub fn best_of(laps: &[GhostLap]) -> Option<usize> {
        let mut iter = laps.iter().enumerate();
        let (mut best_idx, first) = iter.next()?;
        let mut best_time = first.lap_time();
        for (idx, lap) in iter {
            let time = lap.lap_time();
            if time < best_time {
                best_idx = idx;
                best_time = time;
            }
        }
        Some(best_idx)
    }
}

/// Maximum number of trace points [`delta_trace`] will emit, including the
/// final endpoint.
///
/// The step bound is conservatively checked against `MAX_DELTA_TRACE_POINTS - 2`
/// so rounding in `start + k * step_m` cannot push the returned trace past this
/// limit.
pub const MAX_DELTA_TRACE_POINTS: usize = 1_000_000;

/// Sample the time delta (`current - ghost`) over the shared distance overlap
/// `[max(start), min(end)]` in steps of `step_m`.
///
/// The final shared distance is always included as the last entry. Distance
/// positions are computed from an integer step counter (`start + k * step_m`)
/// rather than floating-point accumulation for cross-platform determinism.
///
/// Returns [`GhostError::OutOfRange`] if `step_m` would produce more than
/// [`MAX_DELTA_TRACE_POINTS`] points (checked via `floor(span / step_m)`) or
/// cannot advance past `start` in `f64` when `span > 0.0`.
pub fn delta_trace(
    ghost: &GhostLap,
    current: &GhostLap,
    step_m: f64,
) -> Result<Vec<(f64, f64)>, GhostError> {
    if !step_m.is_finite() {
        return Err(GhostError::NonFinite { index: 0 });
    }
    if step_m <= 0.0 {
        return Err(GhostError::OutOfRange {
            distance: step_m,
            max: 0.0,
        });
    }

    let start = ghost.samples[0]
        .distance_m
        .max(current.samples[0].distance_m);
    let end = ghost.samples[ghost.samples.len() - 1]
        .distance_m
        .min(current.samples[current.samples.len() - 1].distance_m);
    if end < start {
        return Err(GhostError::OutOfRange {
            distance: start,
            max: end,
        });
    }

    let span = end - start;
    let n = (span / step_m).floor();
    let max_steps = (MAX_DELTA_TRACE_POINTS - 2) as f64;
    if !n.is_finite() || n > max_steps || (span > 0.0 && start + step_m == start) {
        return Err(GhostError::OutOfRange {
            distance: step_m,
            max: span,
        });
    }

    let step_count = n as u64;
    let mut trace = Vec::new();
    for k in 0..=step_count {
        let d = start + (k as f64) * step_m;
        if !d.is_finite() || d >= end {
            break;
        }
        let g_time = ghost.time_at(d)?;
        let c_time = current.time_at(d)?;
        trace.push((d, c_time - g_time));
    }

    let g_end = ghost.time_at(end)?;
    let c_end = current.time_at(end)?;
    trace.push((end, c_end - g_end));

    Ok(trace)
}
