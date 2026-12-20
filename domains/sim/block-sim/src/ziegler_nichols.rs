//! Classical Ziegler-Nichols and Cohen-Coon PID controller tuning rules.
//!
//! All tuning functions return gains in the standard (ISA / ideal) parallel form:
//!
//! ```text
//! u(t) = kp * (e(t) + (1 / ti) * integral(e(tau) dtau) + td * de(t)/dt)
//!      = kp * e(t) + ki * integral(e(tau) dtau) + kd * de(t)/dt
//! ```
//!
//! where `ki = kp / ti` (or `0.0` when `ti` is infinite) and `kd = kp * td`.
//!
//! For open-loop FOPDT reaction-curve rules ([`zn_step`] and [`cohen_coon`]), the process
//! model is:
//!
//! ```text
//! G(s) = K * exp(-L * s) / (T * s + 1)
//! ```
//!
//! All input parameters must be finite and strictly positive (`> 0.0`). For negative-acting
//! (reverse-acting) processes with `K < 0`, callers should pass `|K|` and invert the sign of
//! the controller output.
//!
//! This module is pure `std`, has no dependency on other crate modules, and fails closed on
//! non-finite, zero, negative, or overflowing inputs.

use std::fmt;

/// Controller structure for PID tuning rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ControllerKind {
    /// Proportional-only controller (`ti = f64::INFINITY`, `td = 0.0`).
    P,
    /// Proportional-integral controller (`td = 0.0`).
    Pi,
    /// Proportional-integral-derivative controller.
    Pid,
}

/// Standard-form PID controller gains (`kp`, `ti`, `td`).
///
/// For a proportional-only ([`ControllerKind::P`]) controller, `ti` is [`f64::INFINITY`]
/// and `td` is `0.0`. For a [`ControllerKind::Pi`] controller, `td` is `0.0`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PidGains {
    /// Proportional gain `K_p`.
    pub kp: f64,
    /// Integral (reset) time `T_i` (`f64::INFINITY` for proportional-only control).
    pub ti: f64,
    /// Derivative (rate) time `T_d` (`0.0` for P and PI control).
    pub td: f64,
}

impl PidGains {
    /// Parallel integral gain `K_i = K_p / T_i`, or `0.0` when `ti` is infinite.
    #[must_use]
    pub fn ki(&self) -> f64 {
        if self.ti.is_infinite() {
            0.0
        } else {
            self.kp / self.ti
        }
    }

    /// Parallel derivative gain `K_d = K_p * T_d`.
    #[must_use]
    pub fn kd(&self) -> f64 {
        self.kp * self.td
    }
}

/// Errors returned when tuning inputs are invalid or derived gains overflow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TuningError {
    /// The named parameter (or derived gain) was `NaN` or infinite.
    NonFinite(&'static str),
    /// The named parameter was zero or negative (`<= 0.0`).
    NonPositive(&'static str),
}

impl fmt::Display for TuningError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFinite(name) => write!(f, "parameter '{name}' must be finite"),
            Self::NonPositive(name) => write!(f, "parameter '{name}' must be strictly positive"),
        }
    }
}

impl std::error::Error for TuningError {}

#[inline]
fn validate_positive(value: f64, name: &'static str) -> Result<(), TuningError> {
    if !value.is_finite() {
        return Err(TuningError::NonFinite(name));
    }
    if value <= 0.0 {
        return Err(TuningError::NonPositive(name));
    }
    Ok(())
}

#[inline]
fn step_base_gain(k: f64, l: f64, t: f64) -> f64 {
    let kl = k * l;
    if kl.is_finite() && kl != 0.0 {
        t / kl
    } else {
        (t / k) / l
    }
}

#[inline]
fn finish_gains(kp: f64, ti: f64, td: f64, kind: ControllerKind) -> Result<PidGains, TuningError> {
    if !kp.is_finite() {
        return Err(TuningError::NonFinite("kp"));
    }
    if kind != ControllerKind::P && !ti.is_finite() {
        return Err(TuningError::NonFinite("ti"));
    }
    if !td.is_finite() {
        return Err(TuningError::NonFinite("td"));
    }
    Ok(PidGains { kp, ti, td })
}

/// Ziegler-Nichols classic closed-loop (ultimate-sensitivity) tuning rules.
///
/// Given the ultimate proportional gain `ku` at which the closed-loop system exhibits
/// sustained oscillations of ultimate period `tu`, computes controller gains according
/// to the classic Ziegler-Nichols (1942) table:
///
/// | Controller | `kp` | `ti` | `td` |
/// | --- | --- | --- | --- |
/// | [`ControllerKind::P`] | `0.5 * ku` | `inf` | `0` |
/// | [`ControllerKind::Pi`] | `0.45 * ku` | `tu / 1.2` | `0` |
/// | [`ControllerKind::Pid`] | `0.6 * ku` | `tu / 2` | `tu / 8` |
///
/// # Errors
///
/// Returns [`TuningError::NonFinite`] if `ku` or `tu` is `NaN` or infinite, or if a
/// derived gain overflows to non-finite. Returns [`TuningError::NonPositive`] if `ku`
/// or `tu` is `<= 0.0`.
pub fn zn_ultimate(ku: f64, tu: f64, kind: ControllerKind) -> Result<PidGains, TuningError> {
    validate_positive(ku, "ku")?;
    validate_positive(tu, "tu")?;

    let (kp, ti, td) = match kind {
        ControllerKind::P => (0.5 * ku, f64::INFINITY, 0.0),
        ControllerKind::Pi => (0.45 * ku, tu / 1.2, 0.0),
        ControllerKind::Pid => (0.6 * ku, tu / 2.0, tu / 8.0),
    };

    finish_gains(kp, ti, td, kind)
}

/// Ziegler-Nichols open-loop reaction-curve tuning rules for an FOPDT process.
///
/// Models the plant as `G(s) = K * exp(-L * s) / (T * s + 1)` with static gain `k`,
/// apparent dead time `l`, and apparent time constant `t`. For negative-acting processes
/// (`K < 0`), flip the sign of `k` before calling and invert the controller output sign.
///
/// | Controller | `kp` | `ti` | `td` |
/// | --- | --- | --- | --- |
/// | [`ControllerKind::P`] | `t / (k * l)` | `inf` | `0` |
/// | [`ControllerKind::Pi`] | `0.9 * t / (k * l)` | `l / 0.3` | `0` |
/// | [`ControllerKind::Pid`] | `1.2 * t / (k * l)` | `2 * l` | `0.5 * l` |
///
/// # Errors
///
/// Returns [`TuningError::NonFinite`] if `k`, `l`, or `t` is `NaN` or infinite, or if a
/// derived gain overflows to non-finite. Returns [`TuningError::NonPositive`] if `k`,
/// `l`, or `t` is `<= 0.0`.
pub fn zn_step(k: f64, l: f64, t: f64, kind: ControllerKind) -> Result<PidGains, TuningError> {
    validate_positive(k, "k")?;
    validate_positive(l, "l")?;
    validate_positive(t, "t")?;

    let base = step_base_gain(k, l, t);
    let (kp, ti, td) = match kind {
        ControllerKind::P => (base, f64::INFINITY, 0.0),
        ControllerKind::Pi => (0.9 * base, l / 0.3, 0.0),
        ControllerKind::Pid => (1.2 * base, 2.0 * l, 0.5 * l),
    };

    finish_gains(kp, ti, td, kind)
}

/// Cohen-Coon open-loop reaction-curve tuning rules for an FOPDT process.
///
/// Models the plant as `G(s) = K * exp(-L * s) / (T * s + 1)` with static gain `k`,
/// apparent dead time `l`, apparent time constant `t`, and controllability ratio
/// `r = l / t`. For negative-acting processes (`K < 0`), flip the sign of `k` before
/// calling and invert the controller output sign.
///
/// | Controller | `kp` | `ti` | `td` |
/// | --- | --- | --- | --- |
/// | [`ControllerKind::P`] | `(t / (k * l)) * (1 + r / 3)` | `inf` | `0` |
/// | [`ControllerKind::Pi`] | `(t / (k * l)) * (0.9 + r / 12)` | `l * (30 + 3 * r) / (9 + 20 * r)` | `0` |
/// | [`ControllerKind::Pid`] | `(t / (k * l)) * (4 / 3 + r / 4)` | `l * (32 + 6 * r) / (13 + 8 * r)` | `l * 4 / (11 + 2 * r)` |
///
/// # Errors
///
/// Returns [`TuningError::NonFinite`] if `k`, `l`, or `t` is `NaN` or infinite, or if a
/// derived gain overflows to non-finite. Returns [`TuningError::NonPositive`] if `k`,
/// `l`, or `t` is `<= 0.0`.
pub fn cohen_coon(k: f64, l: f64, t: f64, kind: ControllerKind) -> Result<PidGains, TuningError> {
    validate_positive(k, "k")?;
    validate_positive(l, "l")?;
    validate_positive(t, "t")?;

    let r = l / t;
    if !r.is_finite() {
        return Err(TuningError::NonFinite("l/t"));
    }

    let base = step_base_gain(k, l, t);
    let (kp, ti, td) = match kind {
        ControllerKind::P => (base * (1.0 + r / 3.0), f64::INFINITY, 0.0),
        ControllerKind::Pi => (
            base * (0.9 + r / 12.0),
            l * (30.0 + 3.0 * r) / (9.0 + 20.0 * r),
            0.0,
        ),
        ControllerKind::Pid => (
            base * (4.0 / 3.0 + r / 4.0),
            l * (32.0 + 6.0 * r) / (13.0 + 8.0 * r),
            l * 4.0 / (11.0 + 2.0 * r),
        ),
    };

    finish_gains(kp, ti, td, kind)
}
