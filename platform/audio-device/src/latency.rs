//! Checked rational latency computation and strict `< limit` round-trip evaluator.
//!
//! Avoids float division rounding at the acceptance boundary by using `u128` cross-multiplication:
//!   `(delay_samples + align_unc_samples) / sample_rate + clock_unc_ns / 1_000_000_000 < limit_ns / 1_000_000_000`
//! Equality fails strictly; overflow/ambiguous/empty probes fail with named errors.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProbeSample {
    pub slot: u32,
    pub delay_samples: u64,
    pub align_unc_samples: u64,
    pub clock_unc_ns: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeVerdict {
    pub slot: u32,
    pub measured_ns_floor: u64,
    pub uncertainty_ns_ceil: u64,
    pub upper_bound_ns_ceil: u64,
    pub within_strict_limit: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LatencySummary {
    pub probe_count: usize,
    pub min_delay_ns: u64,
    pub median_delay_ns: u64,
    pub max_delay_ns: u64,
    pub max_uncertainty_ns: u64,
    pub max_upper_bound_ns: u64,
    pub all_within_limit: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LatencyError {
    EmptyProbes,
    InvalidRateOrLimit,
    ArithmeticOverflow,
    AmbiguousProbePeak { slot: u32 },
    NonFiniteMeasurement { slot: u32 },
}

impl fmt::Display for LatencyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyProbes => write!(f, "latency evaluation failed: zero valid probes"),
            Self::InvalidRateOrLimit => {
                write!(f, "invalid sample rate or latency limit (must be > 0)")
            }
            Self::ArithmeticOverflow => write!(f, "rational latency arithmetic overflow"),
            Self::AmbiguousProbePeak { slot } => {
                write!(f, "ambiguous probe peak at slot {slot}")
            }
            Self::NonFiniteMeasurement { slot } => {
                write!(f, "non-finite latency measurement at slot {slot}")
            }
        }
    }
}

impl std::error::Error for LatencyError {}

/// Checks exact rational inequality without rounding loss:
/// `(delay_samples + align_unc_samples) * 1_000_000_000 + clock_unc_ns * sample_rate < limit_ns * sample_rate`.
pub fn is_strictly_under_limit_rational(
    delay_samples: u64,
    align_unc_samples: u64,
    clock_unc_ns: u64,
    sample_rate: u32,
    limit_ns: u64,
) -> Result<bool, LatencyError> {
    if sample_rate == 0 || limit_ns == 0 {
        return Err(LatencyError::InvalidRateOrLimit);
    }
    let total_samples_u64 = delay_samples
        .checked_add(align_unc_samples)
        .ok_or(LatencyError::ArithmeticOverflow)?;
    let total_samples = u128::from(total_samples_u64);
    let lhs_a = total_samples
        .checked_mul(1_000_000_000_u128)
        .ok_or(LatencyError::ArithmeticOverflow)?;
    let sr = u128::from(sample_rate);
    let lhs_b = u128::from(clock_unc_ns)
        .checked_mul(sr)
        .ok_or(LatencyError::ArithmeticOverflow)?;
    let lhs = lhs_a
        .checked_add(lhs_b)
        .ok_or(LatencyError::ArithmeticOverflow)?;
    let rhs = u128::from(limit_ns)
        .checked_mul(sr)
        .ok_or(LatencyError::ArithmeticOverflow)?;
    Ok(lhs < rhs)
}

/// Nominal duration of a frame count at a given sample rate.
pub fn frames_ns_floor(frames: u64, sample_rate: u32) -> Result<u64, LatencyError> {
    if sample_rate == 0 {
        return Err(LatencyError::InvalidRateOrLimit);
    }
    let ns = u128::from(frames) * 1_000_000_000 / u128::from(sample_rate);
    u64::try_from(ns).map_err(|_| LatencyError::ArithmeticOverflow)
}

/// Evaluates one probe sample conservatively (uncertainty added, never subtracted).
pub fn evaluate_probe(
    probe: &ProbeSample,
    sample_rate: u32,
    limit_ns: u64,
) -> Result<ProbeVerdict, LatencyError> {
    let within_strict_limit = is_strictly_under_limit_rational(
        probe.delay_samples,
        probe.align_unc_samples,
        probe.clock_unc_ns,
        sample_rate,
        limit_ns,
    )?;
    let sr = u128::from(sample_rate);
    let align_unc_ns_ceil = u128::from(probe.align_unc_samples)
        .checked_mul(1_000_000_000)
        .ok_or(LatencyError::ArithmeticOverflow)?
        .div_ceil(sr);
    let unc_ns_128 = align_unc_ns_ceil
        .checked_add(u128::from(probe.clock_unc_ns))
        .ok_or(LatencyError::ArithmeticOverflow)?;

    let total_samples = u128::from(probe.delay_samples)
        .checked_add(u128::from(probe.align_unc_samples))
        .ok_or(LatencyError::ArithmeticOverflow)?;
    let sample_ub_ceil = total_samples
        .checked_mul(1_000_000_000)
        .ok_or(LatencyError::ArithmeticOverflow)?
        .div_ceil(sr);
    let ub_128 = sample_ub_ceil
        .checked_add(u128::from(probe.clock_unc_ns))
        .ok_or(LatencyError::ArithmeticOverflow)?;

    Ok(ProbeVerdict {
        slot: probe.slot,
        measured_ns_floor: frames_ns_floor(probe.delay_samples, sample_rate)?,
        uncertainty_ns_ceil: u64::try_from(unc_ns_128)
            .map_err(|_| LatencyError::ArithmeticOverflow)?,
        upper_bound_ns_ceil: u64::try_from(ub_128).map_err(|_| LatencyError::ArithmeticOverflow)?,
        within_strict_limit,
    })
}

/// Summarizes a batch of probes; fails if empty or if any arithmetic overflows.
pub fn summarize_probes(
    probes: &[ProbeSample],
    sample_rate: u32,
    limit_ns: u64,
) -> Result<LatencySummary, LatencyError> {
    if probes.is_empty() {
        return Err(LatencyError::EmptyProbes);
    }
    let mut measured = Vec::with_capacity(probes.len());
    let mut max_unc = 0_u64;
    let mut max_ub = 0_u64;
    let mut all_ok = true;

    for p in probes {
        let v = evaluate_probe(p, sample_rate, limit_ns)?;
        measured.push(v.measured_ns_floor);
        max_unc = max_unc.max(v.uncertainty_ns_ceil);
        max_ub = max_ub.max(v.upper_bound_ns_ceil);
        if !v.within_strict_limit {
            all_ok = false;
        }
    }
    measured.sort_unstable();
    let mid = measured[measured.len() / 2];

    Ok(LatencySummary {
        probe_count: probes.len(),
        min_delay_ns: measured[0],
        median_delay_ns: mid,
        max_delay_ns: measured[measured.len() - 1],
        max_uncertainty_ns: max_unc,
        max_upper_bound_ns: max_ub,
        all_within_limit: all_ok,
    })
}

/// Estimates discrete integer-sample lag between transmitted reference signal `tx` and captured `rx`
/// using normalized cross-correlation, failing on near-tied ambiguous peaks or non-finite inputs.
pub fn estimate_correlation_delay(
    tx: &[f64],
    rx: &[f64],
    min_corr_ratio: f64,
) -> Result<u64, LatencyError> {
    if tx.is_empty() || rx.len() < tx.len() {
        return Err(LatencyError::EmptyProbes);
    }
    for (i, &v) in tx.iter().chain(rx.iter()).enumerate() {
        if !v.is_finite() {
            return Err(LatencyError::NonFiniteMeasurement { slot: i as u32 });
        }
    }
    let tx_energy: f64 = tx.iter().map(|v| v * v).sum();
    if tx_energy <= 1e-18 {
        return Err(LatencyError::EmptyProbes);
    }
    let max_lag = rx.len() - tx.len();
    let mut best_lag = 0_usize;
    let mut best_score = -1.0_f64;
    let mut second_score = -1.0_f64;

    for lag in 0..=max_lag {
        let window = &rx[lag..lag + tx.len()];
        let rx_energy: f64 = window.iter().map(|v| v * v).sum();
        if rx_energy <= 1e-18 {
            continue;
        }
        let dot: f64 = tx.iter().zip(window.iter()).map(|(a, b)| a * b).sum();
        let norm = dot / (tx_energy * rx_energy).sqrt();
        if norm > best_score {
            second_score = best_score;
            best_score = norm;
            best_lag = lag;
        } else if norm > second_score {
            second_score = norm;
        }
    }

    if best_score < min_corr_ratio || (second_score > 0.0 && (best_score - second_score) < 0.05) {
        return Err(LatencyError::AmbiguousProbePeak {
            slot: best_lag as u32,
        });
    }
    Ok(best_lag as u64)
}
