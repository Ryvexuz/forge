//! Fifth-order WENO (Jiang-Shu) finite-volume scheme for 1D periodic scalar
//! conservation laws `u_t + f(u)_x = 0`.
//!
//! Spatial discretisation: global Lax-Friedrichs flux splitting
//! `f± = (f(u) ± alpha u) / 2` with `alpha = max |f'(u)|` over the grid, each
//! part reconstructed at cell faces with WENO5-JS (Jiang & Shu, 1996, J. Comput.
//! Phys. 126). Time integration: three-stage strong-stability-preserving
//! Runge-Kutta (Shu & Osher, 1988).
//!
//! The face fluxes are computed once per stage and differenced, so the scheme is
//! conservative to rounding: `sum(u) * dx` is preserved. All public entry points
//! validate their inputs and return [`Weno5Error`] instead of panicking; no
//! hashing or platform-dependent state is involved, so results are bitwise
//! deterministic for a given input.

use std::fmt;

/// Jiang-Shu linear (optimal) weights for the left-biased face value.
const LINEAR_WEIGHTS: [f64; 3] = [0.1, 0.6, 0.3];
/// Minimum number of cells: a five-point stencil must not wrap onto itself.
pub const MIN_CELLS: usize = 5;

/// Scalar flux function `f(u)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Flux {
    /// `f(u) = a u`.
    LinearAdvection { a: f64 },
    /// Inviscid Burgers: `f(u) = u^2 / 2`.
    Burgers,
}

impl Flux {
    /// Evaluates `f(u)`.
    pub fn eval(&self, u: f64) -> f64 {
        match *self {
            Self::LinearAdvection { a } => a * u,
            Self::Burgers => 0.5 * u * u,
        }
    }

    /// Evaluates the characteristic speed `f'(u)`.
    pub fn speed(&self, u: f64) -> f64 {
        match *self {
            Self::LinearAdvection { a } => a,
            Self::Burgers => u,
        }
    }

    fn validate(&self) -> Result<(), Weno5Error> {
        match *self {
            Self::LinearAdvection { a } if !a.is_finite() => Err(Weno5Error::InvalidConfig),
            _ => Ok(()),
        }
    }
}

/// Grid spacing, CFL number and WENO smoothness regulariser.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Weno5Config {
    /// Uniform cell width; must be finite and `> 0`.
    pub dx: f64,
    /// Courant number used by [`advance`]; must lie in `(0, 1]`.
    pub cfl: f64,
    /// Regulariser added to the smoothness indicators; must be finite and `> 0`.
    pub eps: f64,
}

impl Default for Weno5Config {
    fn default() -> Self {
        Self {
            dx: 0.01,
            cfl: 0.5,
            eps: 1e-6,
        }
    }
}

impl Weno5Config {
    /// Builds a configuration with the default `eps = 1e-6`.
    pub fn new(dx: f64, cfl: f64) -> Self {
        Self {
            dx,
            cfl,
            ..Self::default()
        }
    }

    /// Checks the ranges documented on each field.
    pub fn validate(&self) -> Result<(), Weno5Error> {
        let dx_ok = self.dx.is_finite() && self.dx > 0.0;
        let cfl_ok = self.cfl.is_finite() && self.cfl > 0.0 && self.cfl <= 1.0;
        let eps_ok = self.eps.is_finite() && self.eps > 0.0;
        if dx_ok && cfl_ok && eps_ok {
            Ok(())
        } else {
            Err(Weno5Error::InvalidConfig)
        }
    }
}

/// Failure modes of the WENO5 solver.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Weno5Error {
    /// The input state contains NaN or infinity.
    NonFinite,
    /// Fewer than [`MIN_CELLS`] cells.
    TooFewCells,
    /// Configuration, flux parameter, time step or end time out of range.
    InvalidConfig,
    /// The state became non-finite during the computation (blow-up/overflow).
    NonFiniteState,
}

impl fmt::Display for Weno5Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::NonFinite => "input state contains NaN or infinity",
            Self::TooFewCells => "WENO5 needs at least 5 cells",
            Self::InvalidConfig => "invalid WENO5 configuration",
            Self::NonFiniteState => "state became non-finite during integration",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for Weno5Error {}

/// Jiang-Shu smoothness indicators `beta_0..beta_2` of the three substencils.
#[inline]
fn smoothness(v: &[f64; 5]) -> [f64; 3] {
    let [a, b, c, d, e] = *v;
    let s0a = a - 2.0 * b + c;
    let s0b = a - 4.0 * b + 3.0 * c;
    let s1a = b - 2.0 * c + d;
    let s1b = b - d;
    let s2a = c - 2.0 * d + e;
    let s2b = 3.0 * c - 4.0 * d + e;
    let b0 = (13.0 / 12.0) * (s0a * s0a) + 0.25 * (s0b * s0b);
    let b1 = (13.0 / 12.0) * (s1a * s1a) + 0.25 * (s1b * s1b);
    let b2 = (13.0 / 12.0) * (s2a * s2a) + 0.25 * (s2b * s2b);
    [b0, b1, b2]
}

/// Nonlinear WENO5-JS weights `omega_0..omega_2` for the stencil
/// `v = [v_{i-2}, .., v_{i+2}]` (left-biased reconstruction at `i + 1/2`).
///
/// On smooth data they approach the linear weights `[0.1, 0.6, 0.3]`; a
/// substencil crossing a discontinuity receives a weight near zero.
#[inline]
pub fn weno5_weights(v: [f64; 5], eps: f64) -> [f64; 3] {
    let beta = smoothness(&v);
    let d0 = eps + beta[0];
    let d1 = eps + beta[1];
    let d2 = eps + beta[2];
    // alpha_k = d_k / denom_k^2, scaled by min(denom)^2 so that a tiny `eps`
    // cannot underflow denom_k^2 to zero (each ratio lies in (0, 1]).
    let m = d0.min(d1).min(d2);
    let r0 = m / d0;
    let r1 = m / d1;
    let r2 = m / d2;
    let a0 = LINEAR_WEIGHTS[0] * (r0 * r0);
    let a1 = LINEAR_WEIGHTS[1] * (r1 * r1);
    let a2 = LINEAR_WEIGHTS[2] * (r2 * r2);
    let inv_sum = 1.0 / (a0 + a1 + a2);
    [a0 * inv_sum, a1 * inv_sum, a2 * inv_sum]
}

/// WENO5-JS reconstruction of `v_{i+1/2}^-` from the cell averages
/// `v = [v_{i-2}, v_{i-1}, v_i, v_{i+1}, v_{i+2}]`.
///
/// Exact for cell averages of quadratic polynomials. `eps` must be `> 0`; the
/// validated entry points ([`rhs`], [`advance`]) guarantee this.
#[inline]
pub fn weno5_left(v: [f64; 5], eps: f64) -> f64 {
    let [a, b, c, d, e] = v;
    let q0 = 2.0 * a - 7.0 * b + 11.0 * c;
    let q1 = -b + 5.0 * c + 2.0 * d;
    let q2 = 2.0 * c + 5.0 * d - e;
    let w = weno5_weights(v, eps);
    (w[0] * q0 + w[1] * q1 + w[2] * q2) * (1.0 / 6.0)
}

/// Global Lax-Friedrichs splitting speed `max |f'(u)|`.
fn max_speed(u: &[f64], flux: Flux) -> f64 {
    u.iter().fold(0.0_f64, |m, &x| m.max(flux.speed(x).abs()))
}

fn validate_inputs(u: &[f64], flux: Flux, cfg: &Weno5Config) -> Result<(), Weno5Error> {
    cfg.validate()?;
    flux.validate()?;
    if u.len() < MIN_CELLS {
        return Err(Weno5Error::TooFewCells);
    }
    if u.iter().any(|x| !x.is_finite()) {
        return Err(Weno5Error::NonFinite);
    }
    Ok(())
}

/// Reusable scratch storage for periodic WENO5-JS + SSP-RK3 stepping.
/// `fp` and `fm` carry 2 left ghost cells and 3 right ghost cells (length `n + 5`)
/// so the reconstruction loop needs no modulo or `rem_euclid`.
struct Weno5Workspace {
    fp: Vec<f64>,
    fm: Vec<f64>,
    face: Vec<f64>,
    l: Vec<f64>,
    u1: Vec<f64>,
    u2: Vec<f64>,
}

impl Weno5Workspace {
    fn new(n: usize) -> Self {
        Self {
            fp: vec![0.0; n + 5],
            fm: vec![0.0; n + 5],
            face: vec![0.0; n],
            l: vec![0.0; n],
            u1: vec![0.0; n],
            u2: vec![0.0; n],
        }
    }
}

/// Semi-discrete operator on an already validated state, writing into `ws.l`.
/// Returns `NonFiniteState` if any intermediate overflowed.
fn rhs_into(
    u: &[f64],
    flux: Flux,
    cfg: &Weno5Config,
    ws: &mut Weno5Workspace,
) -> Result<(), Weno5Error> {
    let n = u.len();
    let alpha = max_speed(u, flux);
    if !alpha.is_finite() {
        return Err(Weno5Error::NonFiniteState);
    }
    if alpha == 0.0 {
        // f'(u) = 0 everywhere means f(u) = 0 for both supported fluxes
        // (a = 0, or Burgers with u = 0): the state is stationary.
        ws.l.fill(0.0);
        return Ok(());
    }
    let fp = &mut ws.fp;
    let fm = &mut ws.fm;
    match flux {
        Flux::LinearAdvection { a } => {
            let cp = 0.5 * (a + alpha);
            let cm = 0.5 * (a - alpha);
            for (i, &x) in u.iter().enumerate() {
                fp[i + 2] = cp * x;
                fm[i + 2] = cm * x;
            }
        }
        Flux::Burgers => {
            for (i, &x) in u.iter().enumerate() {
                let f = 0.5 * x * x;
                fp[i + 2] = 0.5 * (f + alpha * x);
                fm[i + 2] = 0.5 * (f - alpha * x);
            }
        }
    }
    // Periodic ghost padding: 2 cells on the left (`i - 2`, `i - 1`) and 3 on the right (`i + 1..=i + 3`).
    fp[0] = fp[n];
    fp[1] = fp[n + 1];
    fp[n + 2] = fp[2];
    fp[n + 3] = fp[3];
    fp[n + 4] = fp[4];

    fm[0] = fm[n];
    fm[1] = fm[n + 1];
    fm[n + 2] = fm[2];
    fm[n + 3] = fm[3];
    fm[n + 4] = fm[4];

    let eps = cfg.eps;
    let face = &mut ws.face;
    for (i, face_slot) in face.iter_mut().enumerate() {
        let p = i + 2;
        let plus = weno5_left([fp[p - 2], fp[p - 1], fp[p], fp[p + 1], fp[p + 2]], eps);
        let minus = weno5_left([fm[p + 3], fm[p + 2], fm[p + 1], fm[p], fm[p - 1]], eps);
        *face_slot = plus + minus;
    }

    let inv_dx = 1.0 / cfg.dx;
    let out = &mut ws.l;
    out[0] = -(face[0] - face[n - 1]) * inv_dx;
    let mut prev = face[0];
    let mut ok = out[0].is_finite();
    for i in 1..n {
        let cur = face[i];
        let v = -(cur - prev) * inv_dx;
        out[i] = v;
        ok &= v.is_finite();
        prev = cur;
    }
    if ok {
        Ok(())
    } else {
        Err(Weno5Error::NonFiniteState)
    }
}

/// Semi-discrete right-hand side `L(u) = -(F_{i+1/2} - F_{i-1/2}) / dx` on a
/// periodic grid.
pub fn rhs(u: &[f64], flux: Flux, cfg: &Weno5Config) -> Result<Vec<f64>, Weno5Error> {
    validate_inputs(u, flux, cfg)?;
    let mut ws = Weno5Workspace::new(u.len());
    rhs_into(u, flux, cfg, &mut ws)?;
    Ok(ws.l)
}

/// Largest stable time step `cfl * dx / max |f'(u)|`; `f64::INFINITY` when the
/// characteristic speed vanishes everywhere.
pub fn stable_dt(u: &[f64], flux: Flux, cfg: &Weno5Config) -> Result<f64, Weno5Error> {
    validate_inputs(u, flux, cfg)?;
    let alpha = max_speed(u, flux);
    if alpha == 0.0 {
        Ok(f64::INFINITY)
    } else {
        Ok(cfg.cfl * cfg.dx / alpha)
    }
}

fn step_into(
    u: &mut [f64],
    flux: Flux,
    cfg: &Weno5Config,
    dt: f64,
    ws: &mut Weno5Workspace,
) -> Result<(), Weno5Error> {
    rhs_into(u, flux, cfg, ws)?;
    for i in 0..u.len() {
        ws.u1[i] = u[i] + dt * ws.l[i];
    }
    let u1_ptr = std::mem::take(&mut ws.u1);
    let r1 = rhs_into(&u1_ptr, flux, cfg, ws);
    ws.u1 = u1_ptr;
    r1?;
    for i in 0..u.len() {
        ws.u2[i] = 0.75 * u[i] + 0.25 * (ws.u1[i] + dt * ws.l[i]);
    }
    let u2_ptr = std::mem::take(&mut ws.u2);
    let r2 = rhs_into(&u2_ptr, flux, cfg, ws);
    ws.u2 = u2_ptr;
    r2?;
    let mut ok = true;
    for i in 0..u.len() {
        let v = u[i] * (1.0 / 3.0) + (2.0 / 3.0) * (ws.u2[i] + dt * ws.l[i]);
        ws.u1[i] = v;
        ok &= v.is_finite();
    }
    if ok {
        u.copy_from_slice(&ws.u1);
        Ok(())
    } else {
        Err(Weno5Error::NonFiniteState)
    }
}

/// One SSP-RK3 step of size `dt` (finite, `>= 0`). The CFL limit is not
/// enforced here; use [`advance`] for CFL-controlled stepping.
pub fn step_ssp_rk3(
    u: &[f64],
    flux: Flux,
    cfg: &Weno5Config,
    dt: f64,
) -> Result<Vec<f64>, Weno5Error> {
    validate_inputs(u, flux, cfg)?;
    if !(dt.is_finite() && dt >= 0.0) {
        return Err(Weno5Error::InvalidConfig);
    }
    let mut state = u.to_vec();
    let mut ws = Weno5Workspace::new(u.len());
    step_into(&mut state, flux, cfg, dt, &mut ws)?;
    Ok(state)
}

/// Integrates from `t = 0` to `t_end` (finite, `>= 0`) with
/// `dt = cfl * dx / max |f'(u)|`, shortening the final step so that `t_end` is
/// hit exactly. A state with vanishing characteristic speed is stationary and
/// is returned unchanged.
pub fn advance(
    u: &[f64],
    flux: Flux,
    cfg: &Weno5Config,
    t_end: f64,
) -> Result<Vec<f64>, Weno5Error> {
    validate_inputs(u, flux, cfg)?;
    if !(t_end.is_finite() && t_end >= 0.0) {
        return Err(Weno5Error::InvalidConfig);
    }
    let mut state = u.to_vec();
    let mut ws = Weno5Workspace::new(u.len());
    let mut t = 0.0_f64;
    while t < t_end {
        let alpha = max_speed(&state, flux);
        if !alpha.is_finite() {
            return Err(Weno5Error::NonFiniteState);
        }
        if alpha == 0.0 {
            break;
        }
        let remaining = t_end - t;
        let dt = cfg.cfl * cfg.dx / alpha;
        if dt >= remaining {
            step_into(&mut state, flux, cfg, remaining, &mut ws)?;
            break;
        }
        let next = t + dt;
        if next <= t {
            // dt is below the resolution of t: t_end needs more than ~2^53 steps.
            return Err(Weno5Error::InvalidConfig);
        }
        step_into(&mut state, flux, cfg, dt, &mut ws)?;
        t = next;
    }
    Ok(state)
}
