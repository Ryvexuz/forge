//! Compare two crash pulses.
//!
//! Need: the Accent and Rio channels are two files, and every later solver change is judged
//! against them. This reads a published channel, applies the Stage 6 window (CFC 60 for the
//! shape, CFC 180 for the integral, from t = 0 for the stated window), and reports delta-v,
//! peak, duration and OLC with the functions the pulse report already uses. A second channel
//! is compared by the signed relative difference. Done when both published channels reproduce
//! the reference delta-v and peak, and the Accent-minus-Rio differences come back from the files.

use crate::pulse;
use crate::reference::{self, Pulse};
use std::path::Path;

/// One channel, after the Stage 6 filters and window. Peak and OLC are positive magnitudes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PulseSummary {
    pub dv_mps: f64,
    pub peak_mps2: f64,
    pub peak_time_s: f64,
    pub duration_s: f64,
    pub olc_mps2: f64,
}

/// Signed relative differences `(a - b) / b` of two summaries.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PulseDiff {
    pub dv: f64,
    pub peak: f64,
    pub duration: f64,
    pub olc: f64,
}

/// Summarize one pulse file. `v0` is the impact speed in m/s. The sample step is the file's own.
pub fn summarize_file(
    path: impl AsRef<Path>,
    window_s: f64,
    cfc_shape: f64,
    cfc_int: f64,
    threshold: f64,
    v0: f64,
) -> Result<PulseSummary, String> {
    let pulse = reference::load_pulse(path).map_err(|e| e.to_string())?;
    summarize(&pulse, window_s, cfc_shape, cfc_int, threshold, v0)
}

pub fn summarize(
    pulse: &Pulse,
    window_s: f64,
    cfc_shape: f64,
    cfc_int: f64,
    threshold: f64,
    v0: f64,
) -> Result<PulseSummary, String> {
    if !(window_s.is_finite() && window_s > 0.0) {
        return Err("window must be a finite number greater than 0".into());
    }
    let n = window_count(window_s, pulse.dt)?;
    let shape = windowed(pulse, cfc_shape, n)?;
    let integral = windowed(pulse, cfc_int, n)?;
    let dv = -pulse::delta_v(&integral, pulse.dt).map_err(|e| e.to_string())?;
    let (pk, pk_t) = pulse::peak(&shape, pulse.dt).map_err(|e| e.to_string())?;
    let below: Vec<f64> = shape.iter().map(|v| v.min(0.0)).collect();
    let duration = pulse::duration(&below, pulse.dt, threshold)
        .map_err(|e| e.to_string())?
        .ok_or("the pulse never reaches the threshold")?;
    let olc = pulse::olc(&integral, pulse.dt, v0)
        .map_err(|e| e.to_string())?
        .ok_or("the pulse has no OLC")?;
    Ok(PulseSummary {
        dv_mps: dv,
        peak_mps2: pk.abs(),
        peak_time_s: pk_t,
        duration_s: duration,
        olc_mps2: olc,
    })
}

pub fn diff(a: PulseSummary, b: PulseSummary) -> Result<PulseDiff, String> {
    Ok(PulseDiff {
        dv: rel(a.dv_mps, b.dv_mps)?,
        peak: rel(a.peak_mps2, b.peak_mps2)?,
        duration: rel(a.duration_s, b.duration_s)?,
        olc: rel(a.olc_mps2, b.olc_mps2)?,
    })
}

fn rel(a: f64, b: f64) -> Result<f64, String> {
    if !(a.is_finite() && b.is_finite() && b != 0.0) {
        return Err("a relative difference needs a finite non-zero reference".into());
    }
    Ok((a - b) / b)
}

fn window_count(window_s: f64, dt: f64) -> Result<usize, String> {
    let steps = (window_s / dt * (1.0 + 1.0e-9)).floor();
    if !(steps.is_finite() && steps >= 1.0 && steps <= 10_000_000.0) {
        return Err(format!(
            "window {window_s} s at dt {dt} is not a usable sample count"
        ));
    }
    Ok(steps as usize + 1)
}

fn windowed(pulse: &Pulse, cfc: f64, n: usize) -> Result<Vec<f64>, String> {
    let filtered = pulse::cfc_filter(&pulse.accel, pulse.dt, cfc).map_err(|e| e.to_string())?;
    let rec = Pulse {
        t0: pulse.t0,
        dt: pulse.dt,
        accel: filtered,
    };
    let cut = reference::resample_at(&rec, 0.0, pulse.dt, n).map_err(|e| e.to_string())?;
    Ok(cut.accel)
}
