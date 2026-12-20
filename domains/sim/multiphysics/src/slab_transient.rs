//! One-dimensional plane-wall transient conduction (exact Fourier series).
//!
//! A slab of half-thickness `L`, initially at uniform temperature `T_i`, is
//! suddenly exposed on both faces to a fluid at `T_inf` with convection
//! coefficient `h`. The symmetric exact solution (Incropera, §5.5) is
//!
//! ```text
//! θ*(x*, Fo) = Σ Cn · exp(-ζn² Fo) · cos(ζn x*),   Cn = 4 sin ζn / (2ζn + sin 2ζn)
//! ```
//!
//! where `θ* = (T - T_inf) / (T_i - T_inf)`, `x* = x / L`, `Fo = α t / L²`,
//! `Bi = h L / k`, and `ζn` are the positive roots of `ζ tan ζ = Bi`.
//! The fraction of the initial energy removed by time `t` is
//!
//! ```text
//! Q / Q0 = 1 - Σ Cn · exp(-ζn² Fo) · sin ζn / ζn
//! ```
//!
//! All entry points validate their inputs and return [`SlabError`] instead of
//! panicking. Results are pure functions of their inputs (no global state, no
//! hashing), so repeated calls are bitwise identical on every platform.

use std::f64::consts::{FRAC_PI_2, PI};

/// Target for the scaled residual `(ζ sin ζ - Bi cos ζ) / (ζ + Bi)`.
const ROOT_RESIDUAL_TOL: f64 = 1e-12;
/// Hard cap on solver iterations per root (bisection alone needs < 1100 steps
/// to exhaust every representable value in a bracket of width π/2).
const ROOT_MAX_ITER: usize = 2000;

/// Physical description of the slab and its convective boundary.
#[derive(Debug, Clone, PartialEq)]
pub struct SlabParams {
    /// Half-thickness `L` of the wall, metres (the slab spans `-L..=L`).
    pub half_thickness_m: f64,
    /// Thermal conductivity `k`, W/(m·K).
    pub conductivity: f64,
    /// Thermal diffusivity `α`, m²/s.
    pub diffusivity: f64,
    /// Convection coefficient `h` on both faces, W/(m²·K).
    pub h_conv: f64,
}

/// Validation failures for slab-transient queries.
#[derive(Debug, Clone, PartialEq)]
pub enum SlabError {
    /// The named input (or a derived quantity) was NaN or infinite.
    NonFinite(&'static str),
    /// The named input was zero or negative where a positive value (or, for
    /// time, a non-negative value) is required.
    NonPositive(&'static str),
    /// The dimensionless position `x / L` lies outside `[0, 1]`.
    BadPosition,
    /// A series or eigenvalue count of zero was requested.
    TermsZero,
}

impl std::fmt::Display for SlabError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NonFinite(what) => write!(f, "{what} must be finite"),
            Self::NonPositive(what) => write!(f, "{what} is out of range (must be positive)"),
            Self::BadPosition => write!(f, "x/L must lie in [0, 1]"),
            Self::TermsZero => write!(f, "term count must be at least 1"),
        }
    }
}

impl std::error::Error for SlabError {}

fn positive_finite(value: f64, name: &'static str) -> Result<f64, SlabError> {
    if !value.is_finite() {
        return Err(SlabError::NonFinite(name));
    }
    if value <= 0.0 {
        return Err(SlabError::NonPositive(name));
    }
    Ok(value)
}

fn validate(p: &SlabParams) -> Result<(), SlabError> {
    positive_finite(p.half_thickness_m, "half_thickness_m")?;
    positive_finite(p.conductivity, "conductivity")?;
    positive_finite(p.diffusivity, "diffusivity")?;
    positive_finite(p.h_conv, "h_conv")?;
    Ok(())
}

fn validate_time(t: f64) -> Result<f64, SlabError> {
    if !t.is_finite() {
        return Err(SlabError::NonFinite("time"));
    }
    if t < 0.0 {
        return Err(SlabError::NonPositive("time"));
    }
    Ok(t)
}

/// Biot number `Bi = h L / k`.
pub fn biot(p: &SlabParams) -> Result<f64, SlabError> {
    validate(p)?;
    let bi = p.h_conv * p.half_thickness_m / p.conductivity;
    positive_finite(bi, "biot")
}

/// Fourier number `Fo = α t / L²` for time `t >= 0` seconds.
pub fn fourier(p: &SlabParams, t: f64) -> Result<f64, SlabError> {
    validate(p)?;
    let t = validate_time(t)?;
    let fo = p.diffusivity * t / (p.half_thickness_m * p.half_thickness_m);
    if !fo.is_finite() {
        return Err(SlabError::NonFinite("fourier"));
    }
    Ok(fo)
}

/// First `n` positive roots of `ζ tan ζ = Bi`, strictly increasing.
///
/// Root `k` (1-based) lies in `((k-1)π, (k-1)π + π/2)`. Each root is found by
/// Newton iteration on `f(ζ) = ζ sin ζ - Bi cos ζ` safeguarded by a sign
/// bracket: any Newton step that leaves the bracket is replaced by bisection.
/// Convergence is judged on the scaled residual `r(ζ) = f(ζ) / (ζ + Bi)`,
/// whose slope at the root is of order one for every `Bi` and every root
/// index (the raw `f` has slope ~`max(ζ, Bi)`, so its absolute residual is
/// limited by `f64` spacing rather than by the solver). Iteration stops when
/// `|r| < 1e-12` or the bracket can no longer shrink in `f64` (the root is
/// then the nearest representable value).
pub fn eigenvalues(bi: f64, n: usize) -> Result<Vec<f64>, SlabError> {
    positive_finite(bi, "biot")?;
    if n == 0 {
        return Err(SlabError::TermsZero);
    }
    let mut roots = Vec::with_capacity(n);
    for k in 0..n {
        let lo = k as f64 * PI;
        let root = solve_root(bi, lo, lo + FRAC_PI_2);
        if !root.is_finite() {
            return Err(SlabError::NonFinite("eigenvalue"));
        }
        roots.push(root);
    }
    Ok(roots)
}

/// Solve `ζ sin ζ = Bi cos ζ` on `(lo, hi)`, where `cos` keeps one sign.
fn solve_root(bi: f64, lo_end: f64, hi_end: f64) -> f64 {
    // On this interval cos ζ has sign `s`, so `s·f(ζ) = |cos ζ|·(ζ tan ζ - Bi)`
    // runs from negative (at lo) to positive (towards hi).
    let s = if lo_end.cos() >= 0.0 { 1.0 } else { -1.0 };
    // Scaling by the positive constant-sign factor `1/(ζ + Bi)` keeps the
    // root and sign pattern; Newton uses the derivative of the scaled form.
    let f = |z: f64| z * z.sin() - bi * z.cos();
    let df = |z: f64| (1.0 + bi) * z.sin() + z * z.cos();
    let g = |z: f64| s * f(z) / (z + bi);
    let dg = |z: f64| s * (df(z) * (z + bi) - f(z)) / ((z + bi) * (z + bi));

    let mut lo = lo_end;
    let mut hi = hi_end;
    if g(hi) <= 0.0 {
        // Root is closer to (2k-1)π/2 than the f64 grid can resolve.
        return hi;
    }
    if g(lo) >= 0.0 {
        return lo;
    }
    // Start at the midpoint of the bracket; Newton takes over from there.
    let mut z = 0.5 * (lo + hi);
    for _ in 0..ROOT_MAX_ITER {
        let gz = g(z);
        if gz.abs() < ROOT_RESIDUAL_TOL {
            return z;
        }
        if gz < 0.0 {
            lo = z;
        } else {
            hi = z;
        }
        let d = dg(z);
        let newton = if d.is_finite() && d != 0.0 {
            z - gz / d
        } else {
            f64::NAN
        };
        let next = if newton.is_finite() && newton > lo && newton < hi {
            newton
        } else {
            0.5 * (lo + hi)
        };
        if next == z || next <= lo || next >= hi {
            // Bracket exhausted at f64 resolution.
            return if g(lo).abs() <= g(hi).abs() { lo } else { hi };
        }
        z = next;
    }
    z
}

fn coefficient(zeta: f64) -> f64 {
    4.0 * zeta.sin() / (2.0 * zeta + (2.0 * zeta).sin())
}

fn validate_terms(terms: usize) -> Result<(), SlabError> {
    if terms == 0 {
        Err(SlabError::TermsZero)
    } else {
        Ok(())
    }
}

/// Dimensionless temperature `θ* = (T - T_inf)/(T_i - T_inf)` at `x* = x/L`
/// and time `t`, summed over `terms` series terms.
///
/// Returns exactly `1.0` at `t == 0` (the series converges only slowly as
/// `Fo → 0`). The truncated sum is clamped to the physical range `[0, 1]`,
/// which the exact solution always satisfies.
pub fn theta_star(p: &SlabParams, x_over_l: f64, t: f64, terms: usize) -> Result<f64, SlabError> {
    let bi = biot(p)?;
    let fo = fourier(p, t)?;
    if !x_over_l.is_finite() {
        return Err(SlabError::NonFinite("x_over_l"));
    }
    if !(0.0..=1.0).contains(&x_over_l) {
        return Err(SlabError::BadPosition);
    }
    validate_terms(terms)?;
    if fo == 0.0 {
        return Ok(1.0);
    }
    let zetas = eigenvalues(bi, terms)?;
    let sum: f64 = zetas
        .iter()
        .map(|&z| coefficient(z) * (-z * z * fo).exp() * (z * x_over_l).cos())
        .sum();
    if !sum.is_finite() {
        return Err(SlabError::NonFinite("theta_star"));
    }
    Ok(sum.clamp(0.0, 1.0))
}

/// Fraction `Q/Q0` of the initial (relative to the fluid) energy transferred
/// out of the slab by time `t`, summed over `terms` series terms.
///
/// Returns exactly `0.0` at `t == 0`; the truncated sum is clamped to `[0, 1]`.
pub fn energy_fraction(p: &SlabParams, t: f64, terms: usize) -> Result<f64, SlabError> {
    let bi = biot(p)?;
    let fo = fourier(p, t)?;
    validate_terms(terms)?;
    if fo == 0.0 {
        return Ok(0.0);
    }
    let zetas = eigenvalues(bi, terms)?;
    let remaining: f64 = zetas
        .iter()
        .map(|&z| coefficient(z) * (-z * z * fo).exp() * z.sin() / z)
        .sum();
    let q = 1.0 - remaining;
    if !q.is_finite() {
        return Err(SlabError::NonFinite("energy_fraction"));
    }
    Ok(q.clamp(0.0, 1.0))
}
