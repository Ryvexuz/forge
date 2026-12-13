//! Shared Re=100 unit-square validation case for the CLI and Simulation Studio.
use crate::{CfdConfig, CfdError, MacCavity};
use numerics::{
    dense::DVector,
    tol::{vec_norm_2, vec_norm_inf},
};
use std::fmt;

// Existing Ghia, Ghia & Shin (1982) sample subset, retained from
// sim-studio. See docs/CONTRACT.md for provenance and limitations.
const GHIA_U: &[(f64, f64)] = &[
    (0.0000, 0.00000),
    (0.0547, -0.03717),
    (0.1016, -0.06434),
    (0.1719, -0.10150),
    (0.2813, -0.15662),
    (0.4531, -0.21090),
    (0.5000, -0.20581),
    (0.6172, -0.13641),
    (0.7344, 0.00332),
    (0.8516, 0.23151),
    (0.9531, 0.68717),
    (0.9688, 0.78871),
    (1.0000, 1.00000),
];
const GHIA_V: &[(f64, f64)] = &[
    (0.0000, 0.00000),
    (0.0625, 0.09233),
    (0.1563, 0.16077),
    (0.2344, 0.17527),
    (0.5000, 0.05454),
    (0.8047, -0.24533),
    (0.8594, -0.22445),
    (0.9063, -0.16914),
    (0.9453, -0.10313),
    (1.0000, 0.00000),
];

const DT: f64 = 0.005;
const STEP_LIMIT: usize = 8000;
const WINDOW: usize = 50;
const RATE_TOL: f64 = 1e-5;

#[derive(Debug)]
pub struct CavityReport {
    pub n: usize,
    pub lid: f64,
    pub steps: usize,
    pub max_rate: f64,
    pub max_div: f64,
    pub peak_div: f64,
    pub max_sweeps: usize,
    pub rms_u: f64,
    pub rms_v: f64,
    pub u: Vec<f64>,
    pub v: Vec<f64>,
}

impl CavityReport {
    /// Require a complete steady window and both centerlines at the pinned
    /// lid speed. Stricter local tolerances are honored.
    pub fn passes(&self, cfg: &CfdConfig) -> bool {
        self.lid == 1.0
            && self.steps >= WINDOW
            && self.max_rate <= RATE_TOL
            && self.max_div <= cfg.div_tol.min(1e-5)
            && self.peak_div <= cfg.div_tol.min(1e-5)
            && self.rms_u < cfg.ghia_rms_tol.min(0.03)
            && self.rms_v < cfg.ghia_rms_tol.min(0.03)
    }
}

impl fmt::Display for CavityReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "re=100 grid={} lid={} dt={DT} steps={} window={WINDOW} max_rate={:.8e} max_div={:.8e} peak_div={:.8e} max_sweeps={} ghia_rms_u={:.8e} ghia_rms_v={:.8e}",
            self.n,
            self.lid,
            self.steps,
            self.max_rate,
            self.max_div,
            self.peak_div,
            self.max_sweeps,
            self.rms_u,
            self.rms_v
        )
    }
}

fn profile(points: &[(f64, f64)], sample: impl Fn(f64) -> f64) -> (Vec<f64>, f64) {
    let actual: Vec<_> = points.iter().map(|&(x, _)| sample(x)).collect();
    let errors = DVector::from_vec(
        actual
            .iter()
            .zip(points)
            .map(|(value, (_, reference))| value - reference)
            .collect(),
    );
    (actual, vec_norm_2(&errors) / (points.len() as f64).sqrt())
}

// Startup can require more pressure sweeps than a nearly steady step. Retry
// from the last accepted field, never from a divergent candidate.
fn advance(s: &MacCavity, cfg: &CfdConfig) -> Result<(MacCavity, f64, usize), CfdError> {
    for multiplier in [1, 2, 4, 8, 16] {
        let sweeps = cfg
            .pressure_iters
            .checked_mul(multiplier)
            .ok_or(CfdError::InvalidPhysics("pressure iteration overflow"))?;
        let mut next = s.clone();
        let div = next.step(DT, sweeps, cfg.sor_omega)?;
        if div <= cfg.div_tol.min(1e-5) {
            return Ok((next, div, sweeps));
        }
    }
    Err(CfdError::InvalidPhysics(
        "pressure projection did not converge",
    ))
}

/// Advance from rest in non-overlapping blocks. Record the worst rate of
/// velocity change and divergence in the final block, including every step.
/// Exhausting the step budget returns diagnostics even on failed convergence.
pub fn measure_cavity(n: usize, lid: f64, cfg: &CfdConfig) -> Result<CavityReport, CfdError> {
    if !cfg.div_tol.is_finite()
        || cfg.div_tol <= 0.0
        || !cfg.ghia_rms_tol.is_finite()
        || cfg.ghia_rms_tol <= 0.0
        || cfg.pressure_iters.checked_mul(16).is_none()
    {
        return Err(CfdError::InvalidPhysics(
            "invalid cavity benchmark settings",
        ));
    }
    let mut s = MacCavity::new(n, n, 1., 1., 100., lid, cfg.max_grid)?;
    let mut peak_div = 0.0_f64;
    let mut max_sweeps = 0;
    let mut steps = 0;
    let mut change = DVector::from_vec(Vec::with_capacity(s.u.len() + s.v.len()));
    let (max_rate, max_div) = loop {
        let mut max_rate = 0.0_f64;
        let mut max_div = 0.0_f64;
        for _ in 0..WINDOW {
            let (next, div, sweeps) = advance(&s, cfg)?;
            max_div = max_div.max(div);
            max_sweeps = max_sweeps.max(sweeps);
            change.data.clear();
            change.data.extend(
                s.u.iter()
                    .chain(&s.v)
                    .zip(next.u.iter().chain(&next.v))
                    .map(|(a, b)| a - b),
            );
            max_rate = max_rate.max(vec_norm_inf(&change) / DT);
            s = next;
        }
        peak_div = peak_div.max(max_div);
        steps += WINDOW;
        if steps >= STEP_LIMIT || (max_rate <= RATE_TOL && max_div <= cfg.div_tol.min(1e-5)) {
            break (max_rate, max_div);
        }
    };
    let (u, rms_u) = profile(GHIA_U, |y| s.sample_u_vertical_centerline(y));
    let (v, rms_v) = profile(GHIA_V, |x| s.sample_v_horizontal_centerline(x));
    Ok(CavityReport {
        n,
        lid,
        steps,
        max_rate,
        max_div,
        peak_div,
        max_sweeps,
        rms_u,
        rms_v,
        u,
        v,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_retries_use_the_same_initial_state_and_bound_every_cell() {
        let mut cfg = CfdConfig::parse_toml_str(include_str!("../broadsword.toml")).unwrap();
        let s = MacCavity::new(32, 32, 1., 1., 100., 1., cfg.max_grid).unwrap();
        let (next, div, sweeps) = advance(&s, &cfg).unwrap();
        assert!(sweeps > cfg.pressure_iters && sweeps <= 16 * cfg.pressure_iters);
        let mut direct = s.clone();
        direct.step(DT, sweeps, cfg.sor_omega).unwrap();
        assert_eq!(next.u, direct.u);
        assert_eq!(next.v, direct.v);
        let mut worst = 0.0_f64;
        for j in 0..s.ny {
            for i in 0..s.nx {
                let a = j * (s.nx + 1) + i;
                let b = j * s.nx + i;
                let flux =
                    (next.u[a + 1] - next.u[a]) * s.dy + (next.v[b + s.nx] - next.v[b]) * s.dx;
                worst = worst.max(flux.abs() / (s.dx * s.dy));
            }
        }
        assert!(worst <= cfg.div_tol && (worst - div).abs() < 1e-12);
        cfg.pressure_iters = 1;
        assert!(matches!(
            advance(&s, &cfg),
            Err(CfdError::InvalidPhysics(
                "pressure projection did not converge"
            ))
        ));
    }
}
