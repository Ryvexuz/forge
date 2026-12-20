//! Neumann similarity solution of the one- and two-phase Stefan melting
//! problem on a semi-infinite slab.
//!
//! A solid initially at $T_i \le T_m$ occupies $x > 0$. At $t = 0$ the face
//! $x = 0$ is raised to $T_w > T_m$ and a melt front $s(t)$ propagates into
//! the solid. With $\alpha = k / (\rho c_p)$ and $\nu = \sqrt{\alpha_l / \alpha_s}$:
//!
//! - front: $s(t) = 2 \lambda \sqrt{\alpha_l t}$
//! - liquid ($0 \le x \le s$):
//!   $T = T_w - (T_w - T_m)\,\mathrm{erf}(x / 2\sqrt{\alpha_l t}) / \mathrm{erf}(\lambda)$
//! - solid ($x > s$):
//!   $T = T_i + (T_m - T_i)\,\mathrm{erfc}(x / 2\sqrt{\alpha_s t}) / \mathrm{erfc}(\lambda \nu)$
//!
//! The Stefan condition $\rho_l L\, \dot s = -k_l \partial_x T_l + k_s \partial_x T_s$
//! (classical equal-density assumption: the latent heat is charged per unit
//! liquid volume, the solid density only enters $\alpha_s$) gives the
//! transcendental equation for $\lambda$
//!
//! $$F(\lambda) = \lambda\sqrt\pi - \frac{St_l\, e^{-\lambda^2}}{\mathrm{erf}\,\lambda}
//!   + \beta \frac{e^{-\lambda^2\nu^2}}{\mathrm{erfc}(\lambda\nu)} = 0,$$
//!
//! with $St_l = c_{p,l}(T_w - T_m)/L$ and
//! $\beta = (e_s / e_l)\, c_{p,l} (T_m - T_i) / L$, where $e = \sqrt{k \rho c_p}$
//! is the thermal effusivity. For equal densities $\beta = St_s / \nu$ with
//! $St_s = c_{p,s}(T_m - T_i)/L$, the textbook form. $F$ is strictly increasing
//! on $(0, \infty)$, runs from $-\infty$ to $+\infty$, and therefore has exactly
//! one root, found by safeguarded Newton iteration on a bracketing interval.
//! With $T_i = T_m$ ($\beta = 0$) the equation reduces to the one-phase form
//! $\lambda e^{\lambda^2} \mathrm{erf}\,\lambda = St / \sqrt\pi$.
//!
//! `erf`/`erfc` are implemented locally: a positive-term power series for
//! $|x| < 2$ and a continued fraction for the scaled complementary function
//! $e^{x^2}\mathrm{erfc}(x)$ for $x \ge 2$, both to about 1e-15.

use std::f64::consts::PI;
use std::fmt;

/// `2 / sqrt(pi)`.
const TWO_OVER_SQRT_PI: f64 = std::f64::consts::FRAC_2_SQRT_PI;

/// Switch point between the power series and the continued fraction.
const SERIES_LIMIT: f64 = 2.0;

/// Above this argument `erfcx(x) = 1 / (x sqrt(pi))` to within `f64` precision
/// and the continued fraction would overflow `2 x^2`.
const ERFCX_ASYMPTOTIC_LIMIT: f64 = 1.0e8;

/// Iteration cap for the root finder (Newton + bisection).
const MAX_ROOT_ITERATIONS: usize = 400;

/// Residual tolerance, relative to the sum of term magnitudes, accepted when
/// the bracket collapses to adjacent floats without meeting the strict test.
const FALLBACK_RELATIVE_TOL: f64 = 1.0e-12;

/// Cap on bracket expansion steps (each halves or doubles the bound).
const MAX_BRACKET_STEPS: usize = 2200;

/// Thermophysical properties of one phase.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PhaseProps {
    /// Thermal conductivity in W/(m·K).
    pub k: f64,
    /// Density in kg/m³.
    pub rho: f64,
    /// Specific heat capacity in J/(kg·K).
    pub cp: f64,
}

impl PhaseProps {
    /// Thermal diffusivity `k / (rho * cp)` in m²/s.
    #[must_use]
    pub fn diffusivity(&self) -> f64 {
        self.k / (self.rho * self.cp)
    }

    /// Thermal effusivity `sqrt(k * rho * cp)` in W·s^½/(m²·K).
    #[must_use]
    pub fn effusivity(&self) -> f64 {
        (self.k * self.rho * self.cp).sqrt()
    }

    fn validate(&self) -> Result<(), StefanError> {
        if !(self.k.is_finite() && self.rho.is_finite() && self.cp.is_finite()) {
            return Err(StefanError::NonFinite);
        }
        if self.k <= 0.0 || self.rho <= 0.0 || self.cp <= 0.0 {
            return Err(StefanError::NonPositiveProperty);
        }
        Ok(())
    }
}

/// Input of the two-phase Neumann melting problem (SI units, K for temperatures).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StefanInput {
    /// Liquid (melt) properties.
    pub liquid: PhaseProps,
    /// Solid properties.
    pub solid: PhaseProps,
    /// Latent heat of fusion in J/kg.
    pub latent_heat: f64,
    /// Melting temperature.
    pub t_melt: f64,
    /// Imposed wall temperature at `x = 0`; must exceed `t_melt`.
    pub t_wall: f64,
    /// Initial (far-field) solid temperature; must not exceed `t_melt`.
    pub t_initial: f64,
}

/// Solved Neumann similarity solution.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StefanSolution {
    /// Similarity constant: `s(t) = 2 lambda sqrt(alpha_l t)`.
    pub lambda: f64,
    /// Liquid thermal diffusivity in m²/s.
    pub alpha_liquid: f64,
    /// Solid thermal diffusivity in m²/s.
    pub alpha_solid: f64,
    /// Liquid Stefan number `cp_l (t_wall - t_melt) / L`.
    pub stefan_liquid: f64,
    /// Solid Stefan number `cp_s (t_melt - t_initial) / L`.
    pub stefan_solid: f64,
    /// Melting temperature.
    pub t_melt: f64,
    /// Wall temperature.
    pub t_wall: f64,
    /// Initial solid temperature.
    pub t_initial: f64,
    /// Absolute residual `|F(lambda)|` of the dimensionless transcendental equation.
    pub residual: f64,
}

impl StefanSolution {
    /// Front position `2 lambda sqrt(alpha_l t)`; `0` for `t <= 0`, NaN for NaN `t`.
    #[must_use]
    pub fn front_position(&self, t: f64) -> f64 {
        if t.is_nan() {
            return f64::NAN;
        }
        if t <= 0.0 {
            return 0.0;
        }
        2.0 * self.lambda * (self.alpha_liquid * t).sqrt()
    }

    /// Front velocity `ds/dt = lambda sqrt(alpha_l / t)`; `0` for `t <= 0`
    /// (the front is at rest before the wall is heated), NaN for NaN `t`.
    #[must_use]
    pub fn front_velocity(&self, t: f64) -> f64 {
        if t.is_nan() {
            return f64::NAN;
        }
        if t <= 0.0 {
            return 0.0;
        }
        self.lambda * (self.alpha_liquid / t).sqrt()
    }

    /// Temperature at depth `x` and time `t`.
    ///
    /// For `t <= 0` this is the initial state: `t_wall` at `x <= 0` and
    /// `t_initial` elsewhere. Negative `x` is clamped to the wall. NaN inputs
    /// give NaN, as does `x = t = +inf` (the similarity variable `x/sqrt(t)`
    /// is undefined there).
    #[must_use]
    pub fn temperature(&self, x: f64, t: f64) -> f64 {
        if x.is_nan() || t.is_nan() {
            return f64::NAN;
        }
        if x <= 0.0 {
            return self.t_wall;
        }
        if t <= 0.0 {
            return self.t_initial;
        }
        if x.is_infinite() && t.is_infinite() {
            return f64::NAN;
        }
        let front = self.front_position(t);
        if x <= front {
            let eta = x / (2.0 * (self.alpha_liquid * t).sqrt());
            let ratio = clamp_ratio(erf(eta) / erf(self.lambda));
            return self.t_wall - (self.t_wall - self.t_melt) * ratio;
        }
        if x.is_infinite() {
            return self.t_initial;
        }
        let eta_s = x / (2.0 * (self.alpha_solid * t).sqrt());
        let eta_front = self.lambda * (self.alpha_liquid / self.alpha_solid).sqrt();
        let ratio = clamp_ratio(erfc_ratio(eta_s, eta_front));
        self.t_initial + (self.t_melt - self.t_initial) * ratio
    }
}

/// Caps a profile ratio at 1 against rounding, keeping NaN visible
/// (`f64::min` would turn NaN into 1).
fn clamp_ratio(ratio: f64) -> f64 {
    if ratio > 1.0 { 1.0 } else { ratio }
}

/// Errors of the Stefan solvers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StefanError {
    /// An input is NaN or infinite.
    NonFinite,
    /// A conductivity, density, heat capacity, latent heat or Stefan number is `<= 0`.
    NonPositiveProperty,
    /// `t_wall <= t_melt`: no melting occurs.
    WallNotAboveMelt,
    /// `t_initial > t_melt`: the initial state is not solid.
    InitialAboveMelt,
    /// The root finder did not reach the residual tolerance.
    NoConvergence,
}

impl fmt::Display for StefanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::NonFinite => "input is NaN or infinite",
            Self::NonPositiveProperty => "property, latent heat or Stefan number must be positive",
            Self::WallNotAboveMelt => "wall temperature must exceed the melting temperature",
            Self::InitialAboveMelt => "initial temperature must not exceed the melting temperature",
            Self::NoConvergence => "Neumann transcendental equation did not converge",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for StefanError {}

/// Error function, accurate to about 1e-15 absolute over the real line.
///
/// Odd in `x`; `erf(±inf) = ±1`; NaN propagates.
#[must_use]
pub fn erf(x: f64) -> f64 {
    if x.is_nan() {
        return f64::NAN;
    }
    if x < 0.0 {
        return -erf(-x);
    }
    if x < SERIES_LIMIT {
        erf_series(x)
    } else {
        1.0 - (-x * x).exp() * erfcx_cf(x)
    }
}

/// Complementary error function `1 - erf(x)`, computed without cancellation
/// for `x >= 2`. NaN propagates.
#[must_use]
pub fn erfc(x: f64) -> f64 {
    if x.is_nan() {
        return f64::NAN;
    }
    if x < 0.0 {
        return 2.0 - erfc(-x);
    }
    if x < SERIES_LIMIT {
        1.0 - erf_series(x)
    } else {
        (-x * x).exp() * erfcx_cf(x)
    }
}

/// Positive-term series `erf(x) = 2/sqrt(pi) e^{-x^2} sum 2^n x^{2n+1} / (2n+1)!!`
/// for `0 <= x < 2` (no alternating-sign cancellation).
fn erf_series(x: f64) -> f64 {
    let x2 = x * x;
    let mut term = x;
    let mut sum = x;
    for n in 1..200 {
        term *= 2.0 * x2 / f64::from(2 * n + 1);
        sum += term;
        if term <= sum * 1.0e-17 {
            break;
        }
    }
    TWO_OVER_SQRT_PI * (-x2).exp() * sum
}

/// Scaled complementary error function `e^{x^2} erfc(x)` for `x >= 0`.
fn erfcx(x: f64) -> f64 {
    if x < SERIES_LIMIT {
        (1.0 - erf_series(x)) * (x * x).exp()
    } else {
        erfcx_cf(x)
    }
}

/// Even continued fraction
/// `e^{x^2} erfc(x) = (2x/sqrt(pi)) / (2x^2+1 - 1·2/(2x^2+5 - 3·4/(2x^2+9 - ...)))`
/// evaluated with the modified Lentz algorithm, for `x >= 2`.
fn erfcx_cf(x: f64) -> f64 {
    if x.is_infinite() {
        return 0.0;
    }
    if x > ERFCX_ASYMPTOTIC_LIMIT {
        // Divide last: `x * sqrt(pi)` overflows near f64::MAX.
        return (0.5 * TWO_OVER_SQRT_PI) / x;
    }
    const TINY: f64 = 1.0e-300;
    let two_x2 = 2.0 * x * x;
    let mut f = two_x2 + 1.0;
    let mut c = f;
    let mut d = 0.0;
    for n in 1..2000_u32 {
        let nf = f64::from(n);
        let a = -(2.0 * nf - 1.0) * (2.0 * nf);
        let b = two_x2 + 1.0 + 4.0 * nf;
        d = b + a * d;
        if d.abs() < TINY {
            d = TINY;
        }
        c = b + a / c;
        if c.abs() < TINY {
            c = TINY;
        }
        d = 1.0 / d;
        let delta = c * d;
        f *= delta;
        if (delta - 1.0).abs() <= 1.0e-16 {
            break;
        }
    }
    TWO_OVER_SQRT_PI * x / f
}

/// `erfc(a) / erfc(b)` for `a >= b >= 0` without underflow.
fn erfc_ratio(a: f64, b: f64) -> f64 {
    // b^2 - a^2 as d b + d a: `b + a` alone can overflow for huge arguments,
    // giving `0 * inf = NaN` at a == b or a spurious `-inf` just past it.
    let d = b - a;
    let decay = (d * b + d * a).exp();
    if decay == 0.0 {
        return 0.0;
    }
    decay * erfcx(a) / erfcx(b)
}

/// Dimensionless Neumann equation
/// `F(l) = l sqrt(pi) - a e^{-l^2}/erf(l) + beta e^{-(l nu)^2}/erfc(l nu)`.
#[derive(Debug, Clone, Copy)]
struct Neumann {
    a: f64,
    beta: f64,
    nu: f64,
}

impl Neumann {
    /// Returns `(F, F', scale)` where `scale` is the largest term magnitude.
    ///
    /// The largest term, unlike their sum, cannot overflow while every term
    /// is finite, and at a root it is half the sum (`liquid = lead + solid`).
    fn eval(&self, lambda: f64) -> (f64, f64, f64) {
        let sqrt_pi = PI.sqrt();
        // h = e^{-l^2}/erf(l); h' = -2 l h - (2/sqrt(pi)) h^2.
        let h = (-lambda * lambda).exp() / erf(lambda);
        let lead = lambda * sqrt_pi;
        let liquid = self.a * h;
        let d_liquid = self.a * (2.0 * lambda * h + TWO_OVER_SQRT_PI * h * h);
        let (solid, d_solid) = if self.beta.abs() > 0.0 {
            // g = e^{-z^2}/erfc(z) = 1/erfcx(z); g' = g (2g/sqrt(pi) - 2z).
            let z = lambda * self.nu;
            let g = 1.0 / erfcx(z);
            (
                self.beta * g,
                self.beta * self.nu * g * (TWO_OVER_SQRT_PI * g - 2.0 * z),
            )
        } else {
            (0.0, 0.0)
        };
        (
            lead - liquid + solid,
            sqrt_pi + d_liquid + d_solid,
            lead.max(liquid).max(solid),
        )
    }

    fn value(&self, lambda: f64) -> f64 {
        self.eval(lambda).0
    }

    /// Unique positive root by bracket expansion and safeguarded Newton.
    fn solve(&self, guess: f64) -> Result<(f64, f64), StefanError> {
        let start = if guess.is_finite() && guess > 0.0 {
            guess.clamp(1.0e-150, 1.0e3)
        } else {
            1.0
        };
        let (mut lo, mut hi) = self.bracket(start)?;

        let mut x = if lo > 0.0 { 0.5 * (lo + hi) } else { hi * 0.5 };
        // (|F|, lambda, scale) of the smallest residual seen.
        let mut best = (f64::INFINITY, x, 1.0);
        for _ in 0..MAX_ROOT_ITERATIONS {
            let (f, df, scale) = self.eval(x);
            if f.is_nan() {
                // Both the liquid and solid terms overflowed: no sign to follow.
                return Err(StefanError::NoConvergence);
            }
            if f.is_infinite() {
                // `-inf`: erf underflow or liquid-term overflow near the lower
                // end; `+inf`: solid-term overflow near the upper end.
                if f < 0.0 {
                    lo = x;
                } else {
                    hi = x;
                }
                x = 0.5 * (lo + hi);
                continue;
            }
            if f.abs() < best.0 {
                best = (f.abs(), x, scale);
            }
            // 8 eps of the largest term is 4 eps of the term sum at a root.
            if scale.is_finite() && f.abs() <= 8.0 * f64::EPSILON * scale {
                return Ok((x, f.abs()));
            }
            if f < 0.0 {
                lo = x;
            } else {
                hi = x;
            }
            if hi - lo <= 2.0 * f64::EPSILON * hi {
                break;
            }
            let newton = x - f / df;
            x = if df.is_finite() && df > 0.0 && newton > lo && newton < hi {
                newton
            } else {
                0.5 * (lo + hi)
            };
        }
        // The bracket collapsed to adjacent floats. Rounding in the terms
        // (erfcx loses about two digits below SERIES_LIMIT) bounds |F| only
        // relative to the term magnitudes, so the tolerance scales with them.
        let (residual, root, scale) = best;
        if scale.is_finite() && residual <= FALLBACK_RELATIVE_TOL * scale.max(1.0) {
            Ok((root, residual))
        } else {
            Err(StefanError::NoConvergence)
        }
    }

    /// Bracket `[lo, hi]` with `F(lo) < 0 < F(hi)`; `lo = 0` stands for `F(0+) = -inf`.
    fn bracket(&self, start: f64) -> Result<(f64, f64), StefanError> {
        let f0 = self.value(start);
        if f0.is_nan() {
            return Err(StefanError::NoConvergence);
        }
        if f0 == 0.0 {
            return Ok((start, start));
        }
        if f0 > 0.0 {
            let mut hi = start;
            let mut lo = start * 0.5;
            for _ in 0..MAX_BRACKET_STEPS {
                if lo == 0.0 {
                    return Ok((lo, hi));
                }
                let f = self.value(lo);
                if f.is_nan() {
                    return Err(StefanError::NoConvergence);
                }
                if f < 0.0 {
                    return Ok((lo, hi));
                }
                hi = lo;
                lo *= 0.5;
            }
        } else {
            let mut lo = start;
            let mut hi = start * 2.0;
            for _ in 0..MAX_BRACKET_STEPS {
                if !hi.is_finite() {
                    break;
                }
                let f = self.value(hi);
                if f.is_nan() {
                    return Err(StefanError::NoConvergence);
                }
                if f > 0.0 {
                    return Ok((lo, hi));
                }
                lo = hi;
                hi *= 2.0;
            }
        }
        Err(StefanError::NoConvergence)
    }
}

/// One-phase Neumann constant: the root of
/// `lambda e^{lambda^2} erf(lambda) = St / sqrt(pi)`.
///
/// # Errors
/// [`StefanError::NonFinite`] for NaN/inf, [`StefanError::NonPositiveProperty`]
/// for `St <= 0`, [`StefanError::NoConvergence`] if the root finder fails.
pub fn one_phase_lambda(stefan_number: f64) -> Result<f64, StefanError> {
    if !stefan_number.is_finite() {
        return Err(StefanError::NonFinite);
    }
    if stefan_number <= 0.0 {
        return Err(StefanError::NonPositiveProperty);
    }
    let eq = Neumann {
        a: stefan_number,
        beta: 0.0,
        nu: 1.0,
    };
    eq.solve((0.5 * stefan_number).sqrt()).map(|(l, _)| l)
}

/// Two-phase Neumann solution for melting of a semi-infinite solid.
///
/// # Errors
/// [`StefanError::NonFinite`], [`StefanError::NonPositiveProperty`],
/// [`StefanError::WallNotAboveMelt`], [`StefanError::InitialAboveMelt`] for
/// invalid input; [`StefanError::NoConvergence`] if the root finder fails.
pub fn solve_two_phase(input: &StefanInput) -> Result<StefanSolution, StefanError> {
    if !(input.latent_heat.is_finite()
        && input.t_melt.is_finite()
        && input.t_wall.is_finite()
        && input.t_initial.is_finite())
    {
        return Err(StefanError::NonFinite);
    }
    input.liquid.validate()?;
    input.solid.validate()?;
    if input.latent_heat <= 0.0 {
        return Err(StefanError::NonPositiveProperty);
    }
    if input.t_wall <= input.t_melt {
        return Err(StefanError::WallNotAboveMelt);
    }
    if input.t_initial > input.t_melt {
        return Err(StefanError::InitialAboveMelt);
    }

    let alpha_liquid = input.liquid.diffusivity();
    let alpha_solid = input.solid.diffusivity();
    let stefan_liquid = input.liquid.cp * (input.t_wall - input.t_melt) / input.latent_heat;
    let stefan_solid = input.solid.cp * (input.t_melt - input.t_initial) / input.latent_heat;
    let beta = input.solid.effusivity() / input.liquid.effusivity()
        * input.liquid.cp
        * (input.t_melt - input.t_initial)
        / input.latent_heat;
    let nu = (alpha_liquid / alpha_solid).sqrt();
    let derived = [
        alpha_liquid,
        alpha_solid,
        stefan_liquid,
        stefan_solid,
        beta,
        nu,
    ];
    if derived.iter().any(|v| !v.is_finite()) {
        return Err(StefanError::NonFinite);
    }
    if alpha_liquid <= 0.0 || alpha_solid <= 0.0 || stefan_liquid <= 0.0 || nu <= 0.0 {
        return Err(StefanError::NonPositiveProperty);
    }

    let eq = Neumann {
        a: stefan_liquid,
        beta,
        nu,
    };
    let (lambda, residual) = eq.solve((0.5 * stefan_liquid).sqrt())?;
    Ok(StefanSolution {
        lambda,
        alpha_liquid,
        alpha_solid,
        stefan_liquid,
        stefan_solid,
        t_melt: input.t_melt,
        t_wall: input.t_wall,
        t_initial: input.t_initial,
        residual,
    })
}

/// Residual `F(lambda)` of the two-phase Neumann equation for `input`
/// (dimensionless; see module docs). Returns NaN unless `lambda` is finite
/// and positive and the derived coefficients are finite. Inputs that
/// `solve_two_phase` rejects on physical grounds (e.g. `t_initial > t_melt`)
/// are still evaluated.
#[must_use]
pub fn neumann_residual(input: &StefanInput, lambda: f64) -> f64 {
    let lc = input.liquid;
    let sc = input.solid;
    let eq = Neumann {
        a: lc.cp * (input.t_wall - input.t_melt) / input.latent_heat,
        beta: sc.effusivity() / lc.effusivity() * lc.cp * (input.t_melt - input.t_initial)
            / input.latent_heat,
        nu: (lc.diffusivity() / sc.diffusivity()).sqrt(),
    };
    if !(lambda.is_finite()
        && lambda > 0.0
        && eq.a.is_finite()
        && eq.beta.is_finite()
        && eq.nu.is_finite())
    {
        return f64::NAN;
    }
    eq.value(lambda)
}

#[cfg(test)]
mod tests {
    use super::{Neumann, StefanError, erfc_ratio, erfcx};

    #[test]
    fn erfcx_asymptote_does_not_underflow_near_max() {
        // `1 / (x sqrt(pi))` overflowed the denominator and returned 0.
        let v = erfcx(f64::MAX);
        assert!(v > 0.0, "erfcx(MAX) = {v:e}");
        let expected = 1.0 / (1.0e300 * std::f64::consts::PI.sqrt());
        assert!((erfcx(1.0e300) / expected - 1.0).abs() < 1e-15);
    }

    #[test]
    fn erfc_ratio_is_one_at_equal_huge_arguments() {
        // HR-G2905: `(b - a) * (b + a)` was `0 * inf = NaN` here.
        for b in [1.0e160, 1.0e300, f64::MAX] {
            assert_eq!(erfc_ratio(b, b), 1.0, "b={b:e}");
        }
        // Adjacent floats at 1e300 differ by ~2e284, so b^2 - a^2 ~ -4e584
        // and the true ratio underflows to 0.
        let b = 1.0e300;
        assert_eq!(erfc_ratio(b * (1.0 + f64::EPSILON), b), 0.0);
        // Moderate arguments keep full accuracy: erfc(3)/erfc(2) = 4.7224...e-3.
        let r = erfc_ratio(3.0, 2.0);
        assert!(
            (r / 4.722_477_243_385_805e-3 - 1.0).abs() < 1e-13,
            "ratio {r}"
        );
    }

    #[test]
    fn nan_residual_fails_fast_instead_of_bracketing_through_it() {
        // HR-G2905-R2: `NaN < 0.0` is false, so the bracket kept halving
        // through `inf - inf`. Here F(1) = +inf (solid overflow) and
        // F(0.5) = NaN (liquid and solid both overflow).
        let n = Neumann {
            a: 1.5e308,
            beta: 1.5e308,
            nu: 1.0,
        };
        assert_eq!(n.value(1.0), f64::INFINITY);
        assert!(n.value(0.5).is_nan());
        assert_eq!(n.bracket(1.0), Err(StefanError::NoConvergence));
        assert_eq!(n.solve(1.0), Err(StefanError::NoConvergence));
    }

    #[test]
    fn scale_is_finite_when_terms_are_finite() {
        // HR-G2905-R2: `lead + liquid + solid` overflowed to +inf with every
        // term finite, making the acceptance test trivially true.
        let n = Neumann {
            a: 1.0e308,
            beta: 1.0e308,
            nu: 1.0,
        };
        let (f, _, scale) = n.eval(0.6);
        assert!(f.is_finite(), "F = {f:e}");
        assert!(scale.is_finite(), "scale = {scale:e}");
    }
}
