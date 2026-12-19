//! Step-response metrics and tracking-error integrals for time-series traces.
//!
//! All elapsed-time outputs (`peak_time`, `settling_time`, `duration`) and the
//! time weighting in `itae` are measured relative to `t0 = times[0]`.
//! `rise_time` is the elapsed duration `t_high - t_low` between the linearly
//! interpolated first crossings of `rise_low_fraction` and `rise_high_fraction`.

use std::fmt;

use crate::graph_bridge::GraphTrace;

/// Errors returned when validating or evaluating step-response metrics and
/// tracking-error integrals.
#[derive(Debug, Clone, PartialEq)]
pub enum MetricsError {
    /// Sample slices do not have equal lengths.
    LengthMismatch { times: usize, values: usize },
    /// Fewer than two samples were provided.
    TooFewSamples,
    /// Timestamps are not strictly increasing (`times[index] <= times[index - 1]`).
    NonMonotonicTime { index: usize },
    /// A timestamp, sample, target, or initial value is non-finite (`NaN` or `±Inf`).
    NonFiniteSample { index: usize },
    /// Settling band fraction must be finite and strictly inside `(0.0, 1.0)`.
    InvalidBand { value: f64 },
    /// Rise thresholds must be finite with `0.0 < low < high < 1.0`.
    InvalidThreshold { low: f64, high: f64 },
    /// Step amplitude `target_value - initial_value` is zero or non-finite.
    DegenerateStep,
    /// Requested channel label is not present in the [`GraphTrace`].
    MissingChannel { label: String },
}

impl fmt::Display for MetricsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LengthMismatch { times, values } => {
                write!(f, "sample length mismatch: {times} times vs {values} values")
            }
            Self::TooFewSamples => write!(f, "at least two samples are required"),
            Self::NonMonotonicTime { index } => {
                write!(f, "timestamp at index {index} is not strictly increasing")
            }
            Self::NonFiniteSample { index } => {
                write!(f, "non-finite value at index {index}")
            }
            Self::InvalidBand { value } => {
                write!(
                    f,
                    "settling band fraction {value} must be finite and in (0, 1)"
                )
            }
            Self::InvalidThreshold { low, high } => {
                write!(
                    f,
                    "rise thresholds ({low}, {high}) must be finite with 0 < low < high < 1"
                )
            }
            Self::DegenerateStep => {
                write!(f, "step amplitude (target - initial) must be finite and non-zero")
            }
            Self::MissingChannel { label } => {
                write!(f, "graph trace has no channel labelled {label:?}")
            }
        }
    }
}

impl std::error::Error for MetricsError {}

/// Specification for [`analyze_step_response`].
#[derive(Debug, Clone, PartialEq)]
pub struct StepResponseSpec {
    /// Initial value before the step. When `None`, `values[0]` is used.
    pub initial_value: Option<f64>,
    /// Target steady-state value of the step.
    pub target_value: f64,
    /// Fractional settling band around `target_value` relative to `|target - initial|`.
    pub settling_band_fraction: f64,
    /// Lower fractional threshold for rise time (default `0.10`).
    pub rise_low_fraction: f64,
    /// Upper fractional threshold for rise time (default `0.90`).
    pub rise_high_fraction: f64,
}

impl StepResponseSpec {
    /// Create a specification targeting `target_value` with standard defaults:
    /// `initial_value: None`, 2% settling band, and 10%–90% rise thresholds.
    #[must_use]
    pub fn new(target_value: f64) -> Self {
        Self {
            initial_value: None,
            target_value,
            settling_band_fraction: 0.02,
            rise_low_fraction: 0.10,
            rise_high_fraction: 0.90,
        }
    }
}

/// Summary metrics extracted from a step-response trace.
///
/// `peak_time` and `settling_time` are elapsed times relative to `times[0]`.
/// `rise_time` is `t_high - t_low` between the interpolated threshold crossings.
#[derive(Debug, Clone, PartialEq)]
pub struct StepResponseMetrics {
    pub initial_value: f64,
    pub target_value: f64,
    pub steady_state_value: f64,
    pub steady_state_error: f64,
    pub peak_value: f64,
    pub peak_time: f64,
    pub percent_overshoot: f64,
    pub rise_time: Option<f64>,
    pub settling_time: Option<f64>,
}

/// Trapezoidal tracking-error integrals over `[times[0], times[last]]`.
#[derive(Debug, Clone, PartialEq)]
pub struct TrackingIntegrals {
    /// Integral of absolute error: `∫ |e(t)| dt`.
    pub iae: f64,
    /// Integral of squared error: `∫ e(t)^2 dt`.
    pub ise: f64,
    /// Integral of time-weighted absolute error: `∫ (t - t0) * |e(t)| dt`.
    pub itae: f64,
    /// Total elapsed duration `times[last] - times[0]`.
    pub duration: f64,
}

fn validate_times(times: &[f64]) -> Result<(), MetricsError> {
    if times.len() < 2 {
        return Err(MetricsError::TooFewSamples);
    }
    if !times[0].is_finite() {
        return Err(MetricsError::NonFiniteSample { index: 0 });
    }
    for i in 1..times.len() {
        if !times[i].is_finite() {
            return Err(MetricsError::NonFiniteSample { index: i });
        }
        if times[i] <= times[i - 1] {
            return Err(MetricsError::NonMonotonicTime { index: i });
        }
    }
    Ok(())
}

fn first_upward_crossing(
    times: &[f64],
    values: &[f64],
    initial: f64,
    delta: f64,
    threshold: f64,
) -> Option<f64> {
    let mut prev_p = (values[0] - initial) / delta;
    if prev_p >= threshold {
        return Some(times[0]);
    }
    for i in 1..times.len() {
        let curr_p = (values[i] - initial) / delta;
        if prev_p < threshold && curr_p >= threshold {
            let frac = ((threshold - prev_p) / (curr_p - prev_p)).clamp(0.0, 1.0);
            return Some(times[i - 1] + frac * (times[i] - times[i - 1]));
        }
        prev_p = curr_p;
    }
    None
}

/// Compute step-response metrics for a sampled signal `(times, values)`.
///
/// Supports both positive (`target_value > initial_value`) and negative
/// (`target_value < initial_value`) steps symmetrically. All returned
/// absolute timestamps (`peak_time`, `settling_time`) are elapsed relative to
/// `times[0]`.
pub fn analyze_step_response(
    times: &[f64],
    values: &[f64],
    spec: &StepResponseSpec,
) -> Result<StepResponseMetrics, MetricsError> {
    if times.len() != values.len() {
        return Err(MetricsError::LengthMismatch {
            times: times.len(),
            values: values.len(),
        });
    }
    validate_times(times)?;
    for (index, &v) in values.iter().enumerate() {
        if !v.is_finite() {
            return Err(MetricsError::NonFiniteSample { index });
        }
    }

    let band = spec.settling_band_fraction;
    if !band.is_finite() || band <= 0.0 || band >= 1.0 {
        return Err(MetricsError::InvalidBand { value: band });
    }

    let low_f = spec.rise_low_fraction;
    let high_f = spec.rise_high_fraction;
    if !low_f.is_finite() || !high_f.is_finite() || low_f <= 0.0 || low_f >= high_f || high_f >= 1.0
    {
        return Err(MetricsError::InvalidThreshold {
            low: low_f,
            high: high_f,
        });
    }

    if !spec.target_value.is_finite() {
        return Err(MetricsError::NonFiniteSample { index: 0 });
    }
    let initial_value = spec.initial_value.unwrap_or(values[0]);
    if !initial_value.is_finite() {
        return Err(MetricsError::NonFiniteSample { index: 0 });
    }

    let delta = spec.target_value - initial_value;
    if delta == 0.0 || !delta.is_finite() {
        return Err(MetricsError::DegenerateStep);
    }

    let direction = delta.signum();
    let amplitude = delta.abs();
    let t0 = times[0];

    let steady_state_value = values[values.len() - 1];
    let steady_state_error = spec.target_value - steady_state_value;

    let mut peak_idx = 0;
    let mut best_excursion = (values[0] - initial_value) * direction;
    for (i, &v) in values.iter().enumerate().skip(1) {
        let excursion = (v - initial_value) * direction;
        if excursion > best_excursion {
            best_excursion = excursion;
            peak_idx = i;
        }
    }
    let peak_value = values[peak_idx];
    let peak_time = times[peak_idx] - t0;
    let overshoot_excursion = (peak_value - spec.target_value) * direction;
    let percent_overshoot = (overshoot_excursion / amplitude * 100.0).max(0.0);

    let rise_time = match (
        first_upward_crossing(times, values, initial_value, delta, low_f),
        first_upward_crossing(times, values, initial_value, delta, high_f),
    ) {
        (Some(t_low), Some(t_high)) => Some(t_high - t_low),
        _ => None,
    };

    let half_band = band * amplitude;
    let last_outside = values
        .iter()
        .rposition(|&v| (v - spec.target_value).abs() > half_band);
    let settling_time = match last_outside {
        None => Some(0.0),
        Some(idx) if idx + 1 == values.len() => None,
        Some(idx) => {
            let e0 = values[idx] - spec.target_value;
            let e1 = values[idx + 1] - spec.target_value;
            let frac = ((e0.abs() - half_band) / (e0 - e1).abs()).clamp(0.0, 1.0);
            let t_settle = times[idx] + frac * (times[idx + 1] - times[idx]);
            Some(t_settle - t0)
        }
    };

    Ok(StepResponseMetrics {
        initial_value,
        target_value: spec.target_value,
        steady_state_value,
        steady_state_error,
        peak_value,
        peak_time,
        percent_overshoot,
        rise_time,
        settling_time,
    })
}

/// Compute trapezoidal `IAE`, `ISE`, and `ITAE` tracking-error integrals for
/// `e(t) = reference(t) - measured(t)` with time origin `t0 = times[0]`.
pub fn tracking_error_integrals(
    times: &[f64],
    reference: &[f64],
    measured: &[f64],
) -> Result<TrackingIntegrals, MetricsError> {
    if times.len() != reference.len() {
        return Err(MetricsError::LengthMismatch {
            times: times.len(),
            values: reference.len(),
        });
    }
    if times.len() != measured.len() {
        return Err(MetricsError::LengthMismatch {
            times: times.len(),
            values: measured.len(),
        });
    }
    validate_times(times)?;
    for (index, (&r, &m)) in reference.iter().zip(measured).enumerate() {
        if !r.is_finite() || !m.is_finite() {
            return Err(MetricsError::NonFiniteSample { index });
        }
    }

    let t0 = times[0];
    let mut iae = 0.0;
    let mut ise = 0.0;
    let mut itae = 0.0;

    let e0 = reference[0] - measured[0];
    let mut prev_abs = e0.abs();
    let mut prev_sq = e0 * e0;
    let mut prev_t_abs = 0.0;

    for i in 1..times.len() {
        let dt = times[i] - times[i - 1];
        let t_rel = times[i] - t0;
        let e = reference[i] - measured[i];
        let e_abs = e.abs();
        let e_sq = e * e;
        let t_abs = t_rel * e_abs;

        iae += 0.5 * (prev_abs + e_abs) * dt;
        ise += 0.5 * (prev_sq + e_sq) * dt;
        itae += 0.5 * (prev_t_abs + t_abs) * dt;

        prev_abs = e_abs;
        prev_sq = e_sq;
        prev_t_abs = t_abs;
    }

    Ok(TrackingIntegrals {
        iae,
        ise,
        itae,
        duration: times[times.len() - 1] - t0,
    })
}

/// Evaluate [`analyze_step_response`] on a named scope channel of a [`GraphTrace`].
pub fn analyze_graph_channel(
    trace: &GraphTrace,
    label: &str,
    spec: &StepResponseSpec,
) -> Result<StepResponseMetrics, MetricsError> {
    let values = trace
        .channel(label)
        .ok_or_else(|| MetricsError::MissingChannel {
            label: label.to_owned(),
        })?;
    analyze_step_response(&trace.times, values, spec)
}

/// Evaluate [`tracking_error_integrals`] between two named scope channels of a [`GraphTrace`].
pub fn graph_channel_integrals(
    trace: &GraphTrace,
    reference_label: &str,
    measured_label: &str,
) -> Result<TrackingIntegrals, MetricsError> {
    let reference =
        trace
            .channel(reference_label)
            .ok_or_else(|| MetricsError::MissingChannel {
                label: reference_label.to_owned(),
            })?;
    let measured = trace
        .channel(measured_label)
        .ok_or_else(|| MetricsError::MissingChannel {
            label: measured_label.to_owned(),
        })?;
    tracking_error_integrals(&trace.times, reference, measured)
}
