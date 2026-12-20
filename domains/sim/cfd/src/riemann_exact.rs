//! Exact Riemann solver for the 1D Euler equations of an ideal gas.
//!
//! Follows Toro, *Riemann Solvers and Numerical Methods for Fluid Dynamics*,
//! chapter 4: the star-region pressure is the root of
//! `f_L(p) + f_R(p) + (u_R - u_L) = 0`, found by Newton-Raphson from the
//! two-rarefaction guess with a bisection fallback. The self-similar solution
//! can then be sampled at any `x / t`, including inside rarefaction fans.
//!
//! All entry points validate their inputs and return [`RiemannError`] instead
//! of panicking. Sampling never allocates.

use std::fmt;

/// Relative pressure change at which Newton-Raphson stops.
const NEWTON_TOL: f64 = 1e-12;
/// Newton-Raphson iteration cap before the bisection fallback.
const NEWTON_MAX_ITER: usize = 100;
/// Bisection iteration cap (enough to shrink any finite bracket to 1 ulp).
const BISECTION_MAX_ITER: usize = 2200;
/// Cap on bracket doublings when searching for an upper pressure bound.
const BRACKET_MAX_DOUBLINGS: usize = 2100;

/// Primitive state of an ideal gas: density, velocity and pressure.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GasState {
    pub rho: f64,
    pub u: f64,
    pub p: f64,
}

impl GasState {
    /// Builds a state from density, velocity and pressure.
    pub const fn new(rho: f64, u: f64, p: f64) -> Self {
        Self { rho, u, p }
    }

    /// Ideal-gas sound speed `sqrt(gamma p / rho)`.
    pub fn sound_speed(&self, gamma: f64) -> f64 {
        (gamma * self.p / self.rho).sqrt()
    }

    fn validate(&self) -> Result<(), RiemannError> {
        if !(self.rho.is_finite() && self.u.is_finite() && self.p.is_finite()) {
            return Err(RiemannError::NonFinite);
        }
        if self.rho <= 0.0 {
            return Err(RiemannError::NonPositiveDensity);
        }
        if self.p <= 0.0 {
            return Err(RiemannError::NonPositivePressure);
        }
        Ok(())
    }
}

/// Kind of a nonlinear wave bounding the star region.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum WaveKind {
    /// Compressive wave: `p_star > p_K`.
    Shock,
    /// Expansion fan: `p_star <= p_K` (zero-width when equal).
    Rarefaction,
}

/// Errors reported by the exact Riemann solver.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RiemannError {
    /// An input (state, gamma, position or time) was NaN or infinite.
    NonFinite,
    /// A density was zero or negative.
    NonPositiveDensity,
    /// A pressure was zero or negative.
    NonPositivePressure,
    /// The ratio of specific heats was not greater than one.
    InvalidGamma,
    /// The data violate the pressure positivity condition and create vacuum.
    VacuumGenerated,
    /// The pressure iteration did not produce a finite root.
    NoConvergence,
    /// The sampling time was not strictly positive.
    NonPositiveTime,
}

impl fmt::Display for RiemannError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::NonFinite => "non-finite input",
            Self::NonPositiveDensity => "density must be positive",
            Self::NonPositivePressure => "pressure must be positive",
            Self::InvalidGamma => "gamma must be greater than one",
            Self::VacuumGenerated => "initial data generate vacuum",
            Self::NoConvergence => "star pressure iteration did not converge",
            Self::NonPositiveTime => "time must be positive",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for RiemannError {}

/// Left and right initial states separated at the origin, with `gamma`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RiemannProblem {
    pub left: GasState,
    pub right: GasState,
    pub gamma: f64,
}

/// Star-region solution between the left and right nonlinear waves.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StarState {
    pub p_star: f64,
    pub u_star: f64,
    /// Density between the left wave and the contact.
    pub rho_star_l: f64,
    /// Density between the contact and the right wave.
    pub rho_star_r: f64,
}

/// Characteristic speeds (`x / t`) of every wave edge, left to right.
///
/// For a shock the head and tail coincide with the shock speed.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WaveSpeeds {
    pub left_head: f64,
    pub left_tail: f64,
    pub contact: f64,
    pub right_tail: f64,
    pub right_head: f64,
}

/// Solved Riemann problem that can be sampled at any similarity coordinate.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RiemannSolution {
    problem: RiemannProblem,
    star: StarState,
    left_wave: WaveKind,
    right_wave: WaveKind,
    speeds: WaveSpeeds,
    iterations: usize,
}

/// Gamma-derived constants reused by the pressure function and sampling.
#[derive(Debug, Clone, Copy)]
struct GammaConsts {
    g: f64,
    /// (g - 1) / (2 g)
    g1: f64,
    /// (g + 1) / (2 g)
    g2: f64,
    /// 2 g / (g - 1)
    g3: f64,
    /// 2 / (g - 1)
    g4: f64,
    /// 2 / (g + 1)
    g5: f64,
    /// (g - 1) / (g + 1)
    g6: f64,
    /// (g - 1) / 2
    g7: f64,
}

impl GammaConsts {
    fn new(g: f64) -> Self {
        Self {
            g,
            g1: (g - 1.0) / (2.0 * g),
            g2: (g + 1.0) / (2.0 * g),
            g3: 2.0 * g / (g - 1.0),
            g4: 2.0 / (g - 1.0),
            g5: 2.0 / (g + 1.0),
            g6: (g - 1.0) / (g + 1.0),
            g7: (g - 1.0) / 2.0,
        }
    }
}

/// Toro's pressure function `f_K(p)` and its derivative for one side.
fn pressure_function(p: f64, k: &GasState, a_k: f64, c: &GammaConsts) -> (f64, f64) {
    if p <= k.p {
        // Rarefaction branch.
        let ratio = p / k.p;
        let f = c.g4 * a_k * (ratio.powf(c.g1) - 1.0);
        let df = ratio.powf(-c.g2) / (k.rho * a_k);
        (f, df)
    } else {
        // Shock branch. `p` is factored out of `p + b` so the sum cannot
        // overflow near `f64::MAX`: here `p > k.p > 0` and `0 < g6 < 1`, so
        // `b / p` lies in `(0, 1)` and `denom` in `(1, 2)`.
        let a = c.g5 / k.rho;
        let b = c.g6 * k.p;
        let denom = 1.0 + b / p;
        let q = (a / denom).sqrt() / p.sqrt();
        let f = (p - k.p) * q;
        let df = q * (1.0 - 0.5 * (1.0 - k.p / p) / denom);
        (f, df)
    }
}

impl RiemannProblem {
    /// Builds a validated problem.
    pub fn new(left: GasState, right: GasState, gamma: f64) -> Result<Self, RiemannError> {
        let problem = Self { left, right, gamma };
        problem.validate()?;
        Ok(problem)
    }

    /// Checks finiteness, positivity and `gamma > 1`.
    pub fn validate(&self) -> Result<(), RiemannError> {
        if !self.gamma.is_finite() {
            return Err(RiemannError::NonFinite);
        }
        if self.gamma <= 1.0 {
            return Err(RiemannError::InvalidGamma);
        }
        self.left.validate()?;
        self.right.validate()?;
        let a_l = self.left.sound_speed(self.gamma);
        let a_r = self.right.sound_speed(self.gamma);
        if !(a_l.is_finite() && a_r.is_finite() && (self.right.u - self.left.u).is_finite()) {
            return Err(RiemannError::NonFinite);
        }
        Ok(())
    }

    /// Solves for the star region and wave structure.
    pub fn solve(&self) -> Result<RiemannSolution, RiemannError> {
        self.validate()?;
        let c = GammaConsts::new(self.gamma);
        let (l, r) = (&self.left, &self.right);
        let a_l = l.sound_speed(c.g);
        let a_r = r.sound_speed(c.g);
        let du = r.u - l.u;

        // Pressure positivity condition (Toro eq. 4.40).
        if c.g4 * (a_l + a_r) <= du {
            return Err(RiemannError::VacuumGenerated);
        }

        let (p_star, iterations) = solve_star_pressure(l, r, a_l, a_r, du, &c)?;
        let (f_l, _) = pressure_function(p_star, l, a_l, &c);
        let (f_r, _) = pressure_function(p_star, r, a_r, &c);
        let u_star = 0.5 * (l.u + r.u) + 0.5 * (f_r - f_l);

        let star_density = |k: &GasState| -> (f64, WaveKind) {
            let ratio = p_star / k.p;
            if p_star > k.p {
                (
                    k.rho * (ratio + c.g6) / (c.g6 * ratio + 1.0),
                    WaveKind::Shock,
                )
            } else {
                (k.rho * ratio.powf(1.0 / c.g), WaveKind::Rarefaction)
            }
        };
        let (rho_star_l, left_wave) = star_density(l);
        let (rho_star_r, right_wave) = star_density(r);

        let speeds = {
            let (left_head, left_tail) = match left_wave {
                WaveKind::Shock => {
                    let s = l.u - a_l * (c.g2 * p_star / l.p + c.g1).sqrt();
                    (s, s)
                }
                WaveKind::Rarefaction => {
                    let a_star = a_l * (p_star / l.p).powf(c.g1);
                    (l.u - a_l, u_star - a_star)
                }
            };
            let (right_head, right_tail) = match right_wave {
                WaveKind::Shock => {
                    let s = r.u + a_r * (c.g2 * p_star / r.p + c.g1).sqrt();
                    (s, s)
                }
                WaveKind::Rarefaction => {
                    let a_star = a_r * (p_star / r.p).powf(c.g1);
                    (r.u + a_r, u_star + a_star)
                }
            };
            WaveSpeeds {
                left_head,
                left_tail,
                contact: u_star,
                right_tail,
                right_head,
            }
        };

        let all_finite = [
            p_star,
            u_star,
            rho_star_l,
            rho_star_r,
            speeds.left_head,
            speeds.left_tail,
            speeds.right_tail,
            speeds.right_head,
        ]
        .iter()
        .all(|v| v.is_finite());
        if !all_finite || p_star <= 0.0 || rho_star_l <= 0.0 || rho_star_r <= 0.0 {
            return Err(RiemannError::NoConvergence);
        }

        Ok(RiemannSolution {
            problem: *self,
            star: StarState {
                p_star,
                u_star,
                rho_star_l,
                rho_star_r,
            },
            left_wave,
            right_wave,
            speeds,
            iterations,
        })
    }
}

/// Newton-Raphson with positivity clamp, then bisection on a bracket.
fn solve_star_pressure(
    l: &GasState,
    r: &GasState,
    a_l: f64,
    a_r: f64,
    du: f64,
    c: &GammaConsts,
) -> Result<(f64, usize), RiemannError> {
    let residual = |p: f64| -> (f64, f64) {
        let (f_l, df_l) = pressure_function(p, l, a_l, c);
        let (f_r, df_r) = pressure_function(p, r, a_r, c);
        (f_l + f_r + du, df_l + df_r)
    };

    // Two-rarefaction initial guess (Toro eq. 4.46), clamped positive.
    let floor = 1e-12 * l.p.min(r.p);
    let num = a_l + a_r - c.g7 * du;
    let den = a_l / l.p.powf(c.g1) + a_r / r.p.powf(c.g1);
    let mut p = (num / den).powf(c.g3);
    if !p.is_finite() || p < floor {
        p = floor;
    }

    let mut iterations = 0;
    while iterations < NEWTON_MAX_ITER {
        iterations += 1;
        let (f, df) = residual(p);
        if !(f.is_finite() && df.is_finite()) || df <= 0.0 {
            break;
        }
        let mut p_new = p - f / df;
        if !p_new.is_finite() {
            break;
        }
        if p_new <= 0.0 {
            // Positivity clamp: step halfway toward zero instead.
            p_new = 0.5 * p;
        }
        // Relative change against the larger iterate. Avoids `p_new + p` and
        // `2 * delta`, both of which overflow to infinity near `f64::MAX` and
        // would turn the ratio into a false `0.0` convergence signal.
        let change = (p_new - p).abs() / p_new.max(p);
        p = p_new;
        if change < 0.5 * NEWTON_TOL {
            return Ok((p, iterations));
        }
    }

    // Bisection fallback. The residual is monotone increasing in p and is
    // negative at p = 0 whenever the positivity condition holds.
    let mut lo = 0.0_f64;
    let mut hi = l.p.max(r.p).max(if p.is_finite() { p } else { 0.0 });
    let mut doublings = 0;
    loop {
        let (f_hi, _) = residual(hi);
        if !f_hi.is_finite() {
            return Err(RiemannError::NoConvergence);
        }
        if f_hi >= 0.0 {
            break;
        }
        lo = hi;
        hi *= 2.0;
        doublings += 1;
        if doublings > BRACKET_MAX_DOUBLINGS || !hi.is_finite() {
            return Err(RiemannError::NoConvergence);
        }
    }
    let (root, steps) = bisect_root(lo, hi, |p| residual(p).0)?;
    Ok((root, iterations + steps))
}

/// Overflow-safe midpoint of `lo <= hi` (never sums the endpoints).
fn midpoint(lo: f64, hi: f64) -> f64 {
    lo + 0.5 * (hi - lo)
}

/// Bisects a monotone increasing `f` on `[lo, hi]` with `f(hi) >= 0`.
fn bisect_root(
    mut lo: f64,
    mut hi: f64,
    f: impl Fn(f64) -> f64,
) -> Result<(f64, usize), RiemannError> {
    let mut iterations = 0;
    for _ in 0..BISECTION_MAX_ITER {
        iterations += 1;
        let mid = midpoint(lo, hi);
        if mid <= lo || mid >= hi {
            break;
        }
        let f_mid = f(mid);
        if !f_mid.is_finite() {
            return Err(RiemannError::NoConvergence);
        }
        if f_mid < 0.0 {
            lo = mid;
        } else {
            hi = mid;
        }
        if (hi - lo) <= NEWTON_TOL * hi {
            break;
        }
    }
    let root = midpoint(lo, hi);
    if root > 0.0 && root.is_finite() {
        Ok((root, iterations))
    } else {
        Err(RiemannError::NoConvergence)
    }
}

impl RiemannSolution {
    /// Problem this solution was computed from.
    pub fn problem(&self) -> &RiemannProblem {
        &self.problem
    }

    /// Star-region pressure, velocity and densities.
    pub fn star(&self) -> &StarState {
        &self.star
    }

    /// Wave separating the left state from the star region.
    pub fn left_wave(&self) -> WaveKind {
        self.left_wave
    }

    /// Wave separating the star region from the right state.
    pub fn right_wave(&self) -> WaveKind {
        self.right_wave
    }

    /// Speeds of every wave edge.
    pub fn wave_speeds(&self) -> &WaveSpeeds {
        &self.speeds
    }

    /// Total pressure iterations (Newton plus any bisection).
    pub fn iterations(&self) -> usize {
        self.iterations
    }

    /// Samples the self-similar solution at `x_over_t` (Toro section 4.5).
    ///
    /// A non-finite `x_over_t` returns the star state on the contact's left
    /// side; use [`RiemannSolution::try_sample`] to reject such input.
    pub fn sample(&self, x_over_t: f64) -> GasState {
        let RiemannProblem { left, right, gamma } = self.problem;
        let c = GammaConsts::new(gamma);
        let s = x_over_t;
        let star = &self.star;
        let sp = &self.speeds;

        if s > sp.contact {
            match self.right_wave {
                WaveKind::Shock => {
                    if s >= sp.right_head {
                        right
                    } else {
                        GasState::new(star.rho_star_r, star.u_star, star.p_star)
                    }
                }
                WaveKind::Rarefaction => {
                    if s >= sp.right_head {
                        right
                    } else if s <= sp.right_tail {
                        GasState::new(star.rho_star_r, star.u_star, star.p_star)
                    } else {
                        let a_r = right.sound_speed(gamma);
                        let base = c.g5 - c.g6 / a_r * (right.u - s);
                        GasState::new(
                            right.rho * base.powf(c.g4),
                            c.g5 * (-a_r + c.g7 * right.u + s),
                            right.p * base.powf(c.g3),
                        )
                    }
                }
            }
        } else {
            // Left of the contact (NaN falls here too).
            match self.left_wave {
                WaveKind::Shock => {
                    if s <= sp.left_head {
                        left
                    } else {
                        GasState::new(star.rho_star_l, star.u_star, star.p_star)
                    }
                }
                WaveKind::Rarefaction => {
                    if s <= sp.left_head {
                        left
                    } else if s < sp.left_tail {
                        let a_l = left.sound_speed(gamma);
                        let base = c.g5 + c.g6 / a_l * (left.u - s);
                        GasState::new(
                            left.rho * base.powf(c.g4),
                            c.g5 * (a_l + c.g7 * left.u + s),
                            left.p * base.powf(c.g3),
                        )
                    } else {
                        GasState::new(star.rho_star_l, star.u_star, star.p_star)
                    }
                }
            }
        }
    }

    /// Like [`RiemannSolution::sample`] but rejects a non-finite `x_over_t`.
    pub fn try_sample(&self, x_over_t: f64) -> Result<GasState, RiemannError> {
        if !x_over_t.is_finite() {
            return Err(RiemannError::NonFinite);
        }
        Ok(self.sample(x_over_t))
    }

    /// Samples the solution at time `t` for each position in `xs`, with the
    /// initial discontinuity at `x0`.
    pub fn sample_profile(
        &self,
        x0: f64,
        t: f64,
        xs: &[f64],
    ) -> Result<Vec<GasState>, RiemannError> {
        if !(x0.is_finite() && t.is_finite()) {
            return Err(RiemannError::NonFinite);
        }
        if t <= 0.0 {
            return Err(RiemannError::NonPositiveTime);
        }
        if xs.iter().any(|x| !x.is_finite()) {
            return Err(RiemannError::NonFinite);
        }
        xs.iter()
            .map(|&x| {
                let xi = (x - x0) / t;
                self.try_sample(xi)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shock_branch_stays_finite_when_p_plus_b_overflows() {
        let gamma = 1.4;
        let c = GammaConsts::new(gamma);
        let k = GasState::new(1.0, 0.0, 1.2e308);
        let a_k = k.sound_speed(gamma);
        let p = 1.7328e308;
        assert!((p + c.g6 * k.p).is_infinite(), "probe must overflow p + b");
        let (f, df) = pressure_function(p, &k, a_k, &c);
        assert!(f.is_finite() && f > 0.0, "f {f:e}");
        assert!(df.is_finite() && df > 0.0, "df {df:e}");
        // Compare with the algebraically identical form evaluated at a
        // scale where nothing overflows: f(s p; s pk) = sqrt(s) f(p; pk).
        let s = 1e-300;
        let ks = GasState::new(k.rho, k.u, k.p * s);
        let (fs, dfs) = pressure_function(p * s, &ks, ks.sound_speed(gamma), &c);
        assert!(
            (f - fs / s.sqrt()).abs() <= 1e-14 * f,
            "{f:e} vs {:e}",
            fs / s.sqrt()
        );
        assert!(
            (df - dfs * s.sqrt()).abs() <= 1e-14 * df,
            "{df:e} vs {:e}",
            dfs * s.sqrt()
        );
    }

    #[test]
    fn midpoint_does_not_overflow_near_f64_max() {
        let (lo, hi) = (0.7e308_f64, 1.4e308_f64);
        assert!((lo + hi).is_infinite(), "probe must exercise the overflow");
        let mid = midpoint(lo, hi);
        assert!(mid.is_finite() && mid > lo && mid < hi);
        assert_eq!(midpoint(f64::MAX, f64::MAX), f64::MAX);
    }

    #[test]
    fn bisection_finds_root_whose_bracket_sum_overflows() {
        let target = 1.2e308;
        let (root, iterations) =
            bisect_root(0.7e308, 1.4e308, |p| p - target).expect("finite root");
        assert!(
            (root - target).abs() <= 1e-11 * target,
            "root {root:e} vs {target:e}"
        );
        assert!(iterations > 1);
    }
}
