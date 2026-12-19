//! Occupant injury criteria: HIC (HIC15 / HIC36), the 3 ms clip and the EN 1317 ASI.
//!
//! Self-contained and std only. Unlike [`crate::pulse`], which works in m/s^2, every
//! function here takes uniformly sampled acceleration in g (1 g = 9.80665 m/s^2) and a
//! sample step `dt` in seconds; sample `i` is at time `i * dt`. The criteria use the
//! magnitude of the acceleration, so flipping the sign of any input never changes a result.
//! Input checks reuse [`PulseError`], wrapped in [`InjuryError::Pulse`]. Nothing panics on
//! bad input.

use std::fmt;

use crate::pulse::PulseError;

/// HIC15 window limit in seconds.
pub const HIC15_WINDOW_S: f64 = 0.015;
/// HIC36 window limit in seconds.
pub const HIC36_WINDOW_S: f64 = 0.036;
/// The 3 ms clip duration in seconds.
pub const CLIP_DURATION_S: f64 = 0.003;
/// The ASI moving-average window in seconds (EN 1317-1).
pub const ASI_WINDOW_S: f64 = 0.050;
/// EN 1317-1 ASI limit for the longitudinal (x) axis, in g.
pub const ASI_LIMIT_X_G: f64 = 12.0;
/// EN 1317-1 ASI limit for the lateral (y) axis, in g.
pub const ASI_LIMIT_Y_G: f64 = 9.0;
/// EN 1317-1 ASI limit for the vertical (z) axis, in g.
pub const ASI_LIMIT_Z_G: f64 = 10.0;

/// Relative slack when turning a duration into a whole number of sample steps, so that
/// e.g. `0.015 / 1e-4 = 150.00000000000003` (or `149.99999999999997`) counts as 150 steps.
const STEP_SLACK: f64 = 1e-9;

/// Why an injury criterion refused its input.
#[derive(Debug, Clone, PartialEq)]
pub enum InjuryError {
    /// A sample-level check failed (bad `dt`, a non-finite sample, no samples, ...).
    Pulse(PulseError),
    /// The time window is shorter than two sample steps, so it cannot hold an interval.
    WindowTooShort { window_s: f64, dt: f64 },
    /// A limit argument (such as the HIC window) is not finite and > 0.
    BadLimit(&'static str),
}

impl From<PulseError> for InjuryError {
    fn from(e: PulseError) -> Self {
        InjuryError::Pulse(e)
    }
}

impl fmt::Display for InjuryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            InjuryError::Pulse(e) => write!(f, "{e}"),
            InjuryError::WindowTooShort { window_s, dt } => write!(
                f,
                "window {window_s} s is shorter than two sample steps (dt = {dt} s)"
            ),
            InjuryError::BadLimit(what) => write!(f, "bad limit: {what}"),
        }
    }
}

impl std::error::Error for InjuryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            InjuryError::Pulse(e) => Some(e),
            _ => None,
        }
    }
}

/// A HIC value and the window `[t1, t2]` (seconds) that produced it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HicResult {
    pub hic: f64,
    pub t1: f64,
    pub t2: f64,
}

fn check_dt(dt: f64) -> Result<(), PulseError> {
    if dt.is_finite() && dt > 0.0 {
        Ok(())
    } else {
        Err(PulseError::BadDt(dt))
    }
}

fn check_samples(samples: &[f64]) -> Result<(), PulseError> {
    if samples.is_empty() {
        return Err(PulseError::Empty);
    }
    match samples.iter().position(|v| !v.is_finite()) {
        Some(index) => Err(PulseError::NonFinite { index }),
        None => Ok(()),
    }
}

/// Whole sample steps in `window_s`, refusing a window under two steps.
fn window_steps(window_s: f64, dt: f64) -> Result<usize, InjuryError> {
    let steps = (window_s / dt * (1.0 + STEP_SLACK)).floor();
    if steps < 2.0 {
        return Err(InjuryError::WindowTooShort { window_s, dt });
    }
    // A huge window only needs to cover the signal; the caller clamps to `n - 1`.
    Ok(if steps >= usize::MAX as f64 {
        usize::MAX
    } else {
        steps as usize
    })
}

/// Prefix trapezoid integral of `values`: `p[i]` is the integral from `t = 0` to `i * dt`.
fn prefix_trapezoid(values: &[f64], dt: f64) -> Vec<f64> {
    let mut p = Vec::with_capacity(values.len());
    let mut acc = 0.0;
    p.push(0.0);
    for w in values.windows(2) {
        acc += 0.5 * (w[0] + w[1]) * dt;
        p.push(acc);
    }
    p
}

/// Head Injury Criterion over windows no longer than `max_window_s`.
///
/// ```text
/// HIC = max over t1 < t2, t2 - t1 <= max_window_s of
///       (t2 - t1) * [ (1 / (t2 - t1)) * integral_t1^t2 |a| dt ]^2.5
/// ```
///
/// `accel_g` is the resultant (or any) acceleration in g; its magnitude is used. The
/// integral is the trapezoid rule on `|a|` through a prefix sum, and the search is exact
/// over every sample-aligned window: O(n * w) with `w = floor(max_window_s / dt)` steps,
/// capped at the signal length (a window longer than the pulse is limited to the pulse).
/// Ties keep the earliest `t1`, then the shortest window.
///
/// Refuses: `dt` not finite and > 0, an empty or non-finite input, `max_window_s` not
/// finite and > 0 ([`InjuryError::BadLimit`]), `max_window_s` under `2 * dt`
/// ([`InjuryError::WindowTooShort`]), and a single sample (no interval to integrate).
pub fn hic(accel_g: &[f64], dt: f64, max_window_s: f64) -> Result<HicResult, InjuryError> {
    check_dt(dt)?;
    check_samples(accel_g)?;
    if !(max_window_s.is_finite() && max_window_s > 0.0) {
        return Err(InjuryError::BadLimit("max_window_s must be finite and > 0"));
    }
    let w = window_steps(max_window_s, dt)?;
    let n = accel_g.len();
    if n < 2 {
        return Err(PulseError::BadArgument("HIC needs at least two samples").into());
    }
    let mag: Vec<f64> = accel_g.iter().map(|a| a.abs()).collect();
    let p = prefix_trapezoid(&mag, dt);
    let w = w.min(n - 1);

    let mut best = HicResult {
        hic: 0.0,
        t1: 0.0,
        t2: dt,
    };
    let mut found = false;
    for i in 0..n - 1 {
        let j_max = (i + w).min(n - 1);
        for j in i + 1..=j_max {
            let span = (j - i) as f64 * dt;
            let mean = (p[j] - p[i]) / span;
            let value = span * mean.max(0.0).powf(2.5);
            if !found || value > best.hic {
                found = true;
                best = HicResult {
                    hic: value,
                    t1: i as f64 * dt,
                    t2: j as f64 * dt,
                };
            }
        }
    }
    Ok(best)
}

/// HIC with the 15 ms window limit ([`HIC15_WINDOW_S`]).
pub fn hic15(accel_g: &[f64], dt: f64) -> Result<HicResult, InjuryError> {
    hic(accel_g, dt, HIC15_WINDOW_S)
}

/// HIC with the 36 ms window limit ([`HIC36_WINDOW_S`]).
pub fn hic36(accel_g: &[f64], dt: f64) -> Result<HicResult, InjuryError> {
    hic(accel_g, dt, HIC36_WINDOW_S)
}

/// The 3 ms clip: the highest acceleration level (g, magnitude) that the signal stays at
/// or above for a cumulative 3 ms.
///
/// Each sample stands for one step `dt` of time (sample-and-hold), so the level is the
/// `k`-th largest `|a|` with `k = ceil(3 ms / dt)` samples. The time need not be
/// contiguous: separate excursions add up.
///
/// Refuses: `dt` not finite and > 0, an empty or non-finite input, `dt` over 1.5 ms
/// ([`InjuryError::WindowTooShort`], 3 ms would be under two steps) and a signal with fewer
/// than `k` samples (it cannot hold 3 ms).
pub fn clip_3ms(accel_g: &[f64], dt: f64) -> Result<f64, InjuryError> {
    check_dt(dt)?;
    check_samples(accel_g)?;
    window_steps(CLIP_DURATION_S, dt)?;
    let k = (CLIP_DURATION_S / dt * (1.0 - STEP_SLACK)).ceil() as usize;
    if accel_g.len() < k {
        return Err(PulseError::BadArgument("signal is shorter than 3 ms").into());
    }
    let mut mag: Vec<f64> = accel_g.iter().map(|a| a.abs()).collect();
    mag.sort_by(|a, b| b.total_cmp(a));
    Ok(mag[k - 1])
}

/// Acceleration Severity Index (EN 1317-1).
///
/// ```text
/// ASI(t) = sqrt( (ax_bar / 12)^2 + (ay_bar / 9)^2 + (az_bar / 10)^2 )
/// ASI    = max over t of ASI(t)
/// ```
///
/// where `ax_bar` etc. are 50 ms moving averages (trapezoid integral over the window
/// divided by its length) of the components in g. The window is `floor(50 ms / dt)` whole
/// steps and slides one sample at a time over the signal.
///
/// Refuses: `dt` not finite and > 0, empty or non-finite components, components of
/// different lengths, `dt` over 25 ms ([`InjuryError::WindowTooShort`]) and a signal
/// shorter than the 50 ms window.
pub fn asi(ax_g: &[f64], ay_g: &[f64], az_g: &[f64], dt: f64) -> Result<f64, InjuryError> {
    check_dt(dt)?;
    check_samples(ax_g)?;
    check_samples(ay_g)?;
    check_samples(az_g)?;
    let n = ax_g.len();
    if ay_g.len() != n || az_g.len() != n {
        return Err(PulseError::BadArgument("ax, ay and az must have the same length").into());
    }
    let m = window_steps(ASI_WINDOW_S, dt)?;
    if n - 1 < m {
        return Err(PulseError::BadArgument("signal is shorter than the 50 ms ASI window").into());
    }
    let span = m as f64 * dt;
    let px = prefix_trapezoid(ax_g, dt);
    let py = prefix_trapezoid(ay_g, dt);
    let pz = prefix_trapezoid(az_g, dt);
    let mut best: f64 = 0.0;
    for i in 0..n - m {
        let j = i + m;
        let x = (px[j] - px[i]) / span / ASI_LIMIT_X_G;
        let y = (py[j] - py[i]) / span / ASI_LIMIT_Y_G;
        let z = (pz[j] - pz[i]) / span / ASI_LIMIT_Z_G;
        best = best.max((x * x + y * y + z * z).sqrt());
    }
    Ok(best)
}
