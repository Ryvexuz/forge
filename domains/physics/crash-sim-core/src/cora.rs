//! ISO 18571 / CORA-style time-history objective correlation scoring for crash pulses.
//!
//! Evaluates a candidate acceleration history `sim` against a `reference` history on the
//! same uniform time step `dt` across four standardized ratings in `[0.0, 1.0]`:
//! - **Corridor (`E_C`)**: point-wise tolerance corridor with inner half-width `0.05 * R_max`
//!   and outer half-width `0.50 * R_max`, quadratic falloff (`k_C = 2`).
//! - **Phase (`E_P`)**: maximum normalized cross-correlation lag `m*` within `+-20%` of the
//!   evaluation window (`E_P = ((m_max - |m*|) / m_max)^k_P`).
//! - **Magnitude (`E_M`)**: relative L2 norm error on the phase-aligned overlap with cutoff
//!   `0.50` (`E_M = max(0, 1 - | ||S||_2 - ||R||_2 | / (0.50 * ||R||_2))`).
//! - **Slope (`E_S`)**: normalized L2 derivative error on the phase-aligned overlap with
//!   cutoff `2.00` (`E_S = max(0, 1 - ||S' - R'||_2 / (2.0 * ||R'||_2))`).
//!
//! Overall ISO 18571 rating: `0.4 * E_C + 0.2 * E_P + 0.2 * E_M + 0.2 * E_S`.
//! Classic CORA composite (50% corridor + 50% cross-correlation):
//! `0.5 * E_C + 0.5 * (0.5 * E_P + 0.25 * E_M + 0.25 * E_S)`.

use std::fmt;

/// Parameters for ISO 18571 / CORA time-history correlation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CoraConfig {
    pub corridor_inner_frac: f64,
    pub corridor_outer_frac: f64,
    pub corridor_exponent: f64,
    pub phase_max_shift_frac: f64,
    pub phase_exponent: f64,
    pub mag_max_rel_err: f64,
    pub mag_exponent: f64,
    pub slope_max_rel_err: f64,
    pub slope_exponent: f64,
    /// Weights for `[corridor, phase, magnitude, slope]` (ISO 18571 default `[0.4, 0.2, 0.2, 0.2]`).
    pub weights: [f64; 4],
}

impl Default for CoraConfig {
    fn default() -> Self {
        Self {
            corridor_inner_frac: 0.05,
            corridor_outer_frac: 0.50,
            corridor_exponent: 2.0,
            phase_max_shift_frac: 0.20,
            phase_exponent: 1.0,
            mag_max_rel_err: 0.50,
            mag_exponent: 1.0,
            slope_max_rel_err: 2.00,
            slope_exponent: 1.0,
            weights: [0.4, 0.2, 0.2, 0.2],
        }
    }
}

/// ISO 18571 / CORA correlation score breakdown.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CoraScore {
    pub corridor: f64,
    pub phase: f64,
    pub magnitude: f64,
    pub slope: f64,
    pub iso18571: f64,
    pub cora_composite: f64,
    pub optimal_shift_samples: isize,
    pub optimal_shift_s: f64,
    pub max_cross_corr: f64,
}

impl CoraScore {
    /// ISO 18571 rating grade (`Excellent >= 0.94`, `Good >= 0.80`, `Fair >= 0.58`, else `Poor`).
    pub fn grade(&self) -> &'static str {
        if self.iso18571 >= 0.94 {
            "Excellent"
        } else if self.iso18571 >= 0.80 {
            "Good"
        } else if self.iso18571 >= 0.58 {
            "Fair"
        } else {
            "Poor"
        }
    }
}

impl fmt::Display for CoraScore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "iso18571={:.4} ({}) cora={:.4} [C={:.4} P={:.4} M={:.4} S={:.4} lag={:+} ({:+.4}s) r={:.4}]",
            self.iso18571,
            self.grade(),
            self.cora_composite,
            self.corridor,
            self.phase,
            self.magnitude,
            self.slope,
            self.optimal_shift_samples,
            self.optimal_shift_s,
            self.max_cross_corr,
        )
    }
}

fn central_diff(y: &[f64], dt: f64) -> Vec<f64> {
    let n = y.len();
    if n < 2 {
        return vec![0.0; n];
    }
    let mut d = Vec::with_capacity(n);
    d.push((y[1] - y[0]) / dt);
    for i in 1..(n - 1) {
        d.push((y[i + 1] - y[i - 1]) / (2.0 * dt));
    }
    d.push((y[n - 1] - y[n - 2]) / dt);
    d
}

/// Computes ISO 18571 / CORA ratings for equal-length uniform signals `sim` and `reference`.
pub fn score_iso18571(
    sim: &[f64],
    reference: &[f64],
    dt: f64,
    cfg: &CoraConfig,
) -> Result<CoraScore, String> {
    if !(dt.is_finite() && dt > 0.0) {
        return Err(format!("dt must be finite and > 0, got {dt}"));
    }
    if sim.is_empty() || sim.len() != reference.len() {
        return Err(format!(
            "signals must be non-empty and equal length (got {} vs {})",
            sim.len(),
            reference.len()
        ));
    }
    if let Some(i) = sim.iter().position(|x| !x.is_finite()) {
        return Err(format!("sim[{i}] is not finite"));
    }
    if let Some(i) = reference.iter().position(|x| !x.is_finite()) {
        return Err(format!("reference[{i}] is not finite"));
    }
    if !(cfg.corridor_inner_frac >= 0.0
        && cfg.corridor_outer_frac > cfg.corridor_inner_frac
        && cfg.corridor_exponent > 0.0
        && cfg.phase_max_shift_frac > 0.0
        && cfg.phase_max_shift_frac <= 0.5
        && cfg.mag_max_rel_err > 0.0
        && cfg.slope_max_rel_err > 0.0)
    {
        return Err("invalid CoraConfig parameters".to_string());
    }
    let w_sum: f64 = cfg.weights.iter().sum();
    if !w_sum.is_finite() || (w_sum - 1.0).abs() > 1e-9 {
        return Err(format!("CoraConfig weights must sum to 1.0, got {w_sum}"));
    }

    let n = reference.len();
    let r_peak = reference
        .iter()
        .map(|x| x.abs())
        .fold(0.0_f64, f64::max);
    if r_peak <= 0.0 {
        return Err("reference signal is identically zero".to_string());
    }

    // 1. Corridor rating (E_C)
    let a0 = cfg.corridor_inner_frac * r_peak;
    let b0 = cfg.corridor_outer_frac * r_peak;
    let mut c_sum = 0.0_f64;
    for (&s, &r) in sim.iter().zip(reference.iter()) {
        let d = (s - r).abs();
        let ci = if d <= a0 {
            1.0
        } else if d >= b0 {
            0.0
        } else {
            ((b0 - d) / (b0 - a0)).powf(cfg.corridor_exponent)
        };
        c_sum += ci;
    }
    let corridor = c_sum / (n as f64);

    // 2. Phase shift search (E_P): find integer shift m in [-m_max, m_max] maximizing
    // normalized cross-correlation between reference[i] and sim[i + m] over their overlap.
    let m_max = ((cfg.phase_max_shift_frac * n as f64).floor() as isize).max(1);
    let mut best_m: isize = 0;
    let mut best_rho: f64 = f64::NEG_INFINITY;
    for m in -m_max..=m_max {
        let i_start = 0_isize.max(-m) as usize;
        let i_end = (n as isize).min(n as isize - m) as usize;
        if i_end <= i_start {
            continue;
        }
        let mut dot = 0.0_f64;
        let mut rr = 0.0_f64;
        let mut ss = 0.0_f64;
        for i in i_start..i_end {
            let r = reference[i];
            let s = sim[(i as isize + m) as usize];
            dot += r * s;
            rr += r * r;
            ss += s * s;
        }
        let denom = (rr * ss).sqrt();
        let rho = if denom > 0.0 { dot / denom } else { 0.0 };
        // Prefer strictly higher rho, or equal rho with smaller |m|.
        if rho > best_rho + 1e-12
            || ((rho - best_rho).abs() <= 1e-12 && m.abs() < best_m.abs())
        {
            best_rho = rho;
            best_m = m;
        }
    }
    if !best_rho.is_finite() {
        best_rho = 0.0;
    }
    if best_rho <= 0.0 {
        best_m = 0;
    }
    let phase = if best_rho <= 0.0 {
        0.0
    } else {
        let frac = (best_m.abs() as f64) / (m_max as f64);
        (1.0 - frac).clamp(0.0, 1.0).powf(cfg.phase_exponent)
    };

    // 3. Magnitude rating (E_M) and 4. Slope rating (E_S) on the phase-aligned overlap.
    let i_start = 0_isize.max(-best_m) as usize;
    let i_end = (n as isize).min(n as isize - best_m) as usize;
    let mut r_aligned = Vec::with_capacity(i_end - i_start);
    let mut s_aligned = Vec::with_capacity(i_end - i_start);
    for i in i_start..i_end {
        r_aligned.push(reference[i]);
        s_aligned.push(sim[(i as isize + best_m) as usize]);
    }
    let r_l2 = r_aligned.iter().map(|x| x * x).sum::<f64>().sqrt();
    let s_l2 = s_aligned.iter().map(|x| x * x).sum::<f64>().sqrt();
    let magnitude = if r_l2 > 0.0 {
        let eps_m = (s_l2 - r_l2).abs() / r_l2;
        if eps_m >= cfg.mag_max_rel_err {
            0.0
        } else {
            (1.0 - eps_m / cfg.mag_max_rel_err).powf(cfg.mag_exponent)
        }
    } else if s_l2 == 0.0 {
        1.0
    } else {
        0.0
    };

    let dr = central_diff(&r_aligned, dt);
    let ds = central_diff(&s_aligned, dt);
    let dr_l2 = dr.iter().map(|x| x * x).sum::<f64>().sqrt();
    let diff_slope_l2 = dr
        .iter()
        .zip(ds.iter())
        .map(|(a, b)| (b - a) * (b - a))
        .sum::<f64>()
        .sqrt();
    let slope = if dr_l2 > 0.0 {
        let eps_s = diff_slope_l2 / dr_l2;
        if eps_s >= cfg.slope_max_rel_err {
            0.0
        } else {
            (1.0 - eps_s / cfg.slope_max_rel_err).powf(cfg.slope_exponent)
        }
    } else if diff_slope_l2 == 0.0 {
        1.0
    } else {
        0.0
    };

    let iso18571 = cfg.weights[0] * corridor
        + cfg.weights[1] * phase
        + cfg.weights[2] * magnitude
        + cfg.weights[3] * slope;
    let cora_composite = 0.5 * corridor + 0.5 * (0.5 * phase + 0.25 * magnitude + 0.25 * slope);

    Ok(CoraScore {
        corridor,
        phase,
        magnitude,
        slope,
        iso18571,
        cora_composite,
        optimal_shift_samples: best_m,
        optimal_shift_s: best_m as f64 * dt,
        max_cross_corr: best_rho,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_pulse(n: usize, dt: f64, t0: f64, sigma: f64, amp: f64) -> Vec<f64> {
        (0..n)
            .map(|i| {
                let t = i as f64 * dt;
                let z = (t - t0) / sigma;
                -amp * (-0.5 * z * z).exp()
            })
            .collect()
    }

    #[test]
    fn identical_signals_score_unity() {
        let dt = 0.001;
        let r = synthetic_pulse(150, dt, 0.04, 0.015, 500.0);
        let s = score_iso18571(&r, &r, dt, &CoraConfig::default()).unwrap();
        assert!((s.corridor - 1.0).abs() < 1e-12);
        assert!((s.phase - 1.0).abs() < 1e-12);
        assert!((s.magnitude - 1.0).abs() < 1e-12);
        assert!((s.slope - 1.0).abs() < 1e-12);
        assert!((s.iso18571 - 1.0).abs() < 1e-12);
        assert!((s.cora_composite - 1.0).abs() < 1e-12);
        assert_eq!(s.optimal_shift_samples, 0);
        assert_eq!(s.grade(), "Excellent");
    }

    #[test]
    fn phase_shift_is_detected_and_penalized_while_mag_and_slope_align() {
        let dt = 0.001;
        let n = 150;
        let r = synthetic_pulse(n, dt, 0.04, 0.012, 500.0);
        // Delayed by 10 samples (0.010s -> 10ms)
        let sim = synthetic_pulse(n, dt, 0.05, 0.012, 500.0);
        let s = score_iso18571(&sim, &r, dt, &CoraConfig::default()).unwrap();
        assert_eq!(s.optimal_shift_samples, 10);
        assert!((s.optimal_shift_s - 0.010).abs() < 1e-12);
        // m_max = floor(0.20 * 150) = 30 -> E_P = (30 - 10) / 30 = 2/3
        assert!((s.phase - (2.0 / 3.0)).abs() < 1e-6);
        assert!(s.magnitude > 0.99);
        assert!(s.slope > 0.99);
        assert!(s.corridor < 0.85);
    }

    #[test]
    fn amplitude_scale_and_polarity_inversion_degrade_scores_honestly() {
        let dt = 0.001;
        let r = synthetic_pulse(150, dt, 0.04, 0.015, 500.0);
        let half: Vec<f64> = r.iter().map(|x| 0.5 * x).collect();
        let s_half = score_iso18571(&half, &r, dt, &CoraConfig::default()).unwrap();
        assert!(s_half.magnitude < 1e-6);
        assert!(s_half.phase > 0.99);

        let inv: Vec<f64> = r.iter().map(|x| -x).collect();
        let s_inv = score_iso18571(&inv, &r, dt, &CoraConfig::default()).unwrap();
        assert_eq!(s_inv.phase, 0.0);
        assert_eq!(s_inv.slope, 0.0);
        assert_eq!(s_inv.grade(), "Poor");
    }

    #[test]
    fn rejects_invalid_inputs() {
        let dt = 0.001;
        assert!(score_iso18571(&[], &[], dt, &CoraConfig::default()).is_err());
        assert!(score_iso18571(&[1.0], &[1.0, 2.0], dt, &CoraConfig::default()).is_err());
        assert!(score_iso18571(&[1.0, 2.0], &[0.0, 0.0], dt, &CoraConfig::default()).is_err());
        assert!(score_iso18571(&[1.0, f64::NAN], &[1.0, 2.0], dt, &CoraConfig::default()).is_err());
        assert!(score_iso18571(&[1.0, 2.0], &[1.0, 2.0], 0.0, &CoraConfig::default()).is_err());
    }
}
