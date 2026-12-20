//! Discrete 2-DOF PID controller with anti-windup, filtered derivative on measurement,
//! bumpless parameter changes, and FOPDT tuning rules (Ziegler-Nichols, Cohen-Coon, SIMC).
//!
//! # Discretization
//!
//! At sample `k` with sampling interval `dt > 0`, setpoint `r[k]`, and measurement `y[k]`:
//!
//! - Tracking error: `e[k] = r[k] - y[k]`
//! - Proportional term (with setpoint weight `b`):
//!   `P[k] = kp * (b * r[k] - y[k])`
//! - Filtered derivative term (with setpoint weight `c`, default `0.0` for derivative on
//!   measurement and zero derivative kick):
//!   `D[k] = (Td / (Td + N * dt)) * D[k - 1] + (kd * N / (Td + N * dt)) * (c * (r[k] - r[k - 1]) - (y[k] - y[k - 1]))`
//!   where `Td = |kd / kp|` when `kp != 0` (and `Td = 1.0` for pure-D `kp == 0, kd != 0`;
//!   `D[k] = 0.0` when `kd == 0` or on the first sample).
//! - Backward-Euler integral term with anti-windup:
//!   - [`AntiWindup::None`]: `I[k] = I[k - 1] + ki * dt * e[k]`
//!   - [`AntiWindup::Clamp`]: conditional integration freezes integral growth in the direction
//!     of output saturation.
//!   - [`AntiWindup::BackCalculation`]: exact backward-Euler tracking
//!     `I[k] = I_pred + (kt * dt / (1 + kt * dt)) * (u_sat - u_pred)`, unconditionally stable
//!     for all `kt > 0` and `dt > 0`.
//! - Saturated output: `u[k] = clamp(P[k] + I[k] + D[k], output_min, output_max)`.

use std::fmt;

/// Minimum default closed-loop time constant `tau_c` used by SIMC when `dead_time` is zero
/// or smaller than this epsilon.
pub const SIMC_TAU_C_EPSILON: f64 = 1e-6;

/// Default derivative filter coefficient `N` for [`PidConfig::new`].
pub const DEFAULT_DERIVATIVE_FILTER_N: f64 = 10.0;

/// Default lower output limit for [`PidConfig::new`].
pub const DEFAULT_OUTPUT_MIN: f64 = -1e12;

/// Default upper output limit for [`PidConfig::new`].
pub const DEFAULT_OUTPUT_MAX: f64 = 1e12;

/// Errors returned during PID configuration validation, stepping, or FOPDT tuning.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PidError {
    /// One or more PID gains (`kp`, `ki`, `kd`) are non-finite.
    NonFiniteGain,
    /// Sampling interval `dt` must be finite and strictly positive.
    InvalidDt { dt: f64 },
    /// Output limits must be finite with `min < max`.
    InvalidOutputLimits { min: f64, max: f64 },
    /// Derivative filter coefficient `N` must be finite and strictly positive.
    InvalidDerivativeFilter { n: f64 },
    /// Setpoint weights `b` and `c` must be finite.
    InvalidSetpointWeight { b: f64, c: f64 },
    /// Back-calculation tracking gain `kt` must be finite and strictly positive.
    InvalidTrackingGain { kt: f64 },
    /// Non-finite setpoint or measurement passed to [`Pid::step`] or [`Pid::track`].
    NonFiniteInput { setpoint: f64, measurement: f64 },
    /// Non-finite output passed to [`Pid::track`].
    NonFiniteOutput { output: f64 },
    /// Intermediate arithmetic overflowed to a non-finite value; controller state was preserved.
    NumericalOverflow,
    /// FOPDT steady-state process gain must be finite and non-zero.
    InvalidProcessGain { gain: f64 },
    /// FOPDT time constant `tau` must be finite and strictly positive.
    InvalidTimeConstant { tau: f64 },
    /// FOPDT dead time must be finite and non-negative (or strictly positive for open-loop ZN / Cohen-Coon).
    InvalidDeadTime { dead_time: f64 },
    /// SIMC closed-loop time constant `tau_c` must be finite and strictly positive.
    InvalidClosedLoopTimeConstant { tau_c: f64 },
}

impl fmt::Display for PidError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFiniteGain => write!(f, "PID gains (kp, ki, kd) must all be finite"),
            Self::InvalidDt { dt } => {
                write!(f, "sampling interval dt ({dt}) must be finite and > 0")
            }
            Self::InvalidOutputLimits { min, max } => {
                write!(
                    f,
                    "output limits ({min}, {max}) must be finite with min < max"
                )
            }
            Self::InvalidDerivativeFilter { n } => {
                write!(
                    f,
                    "derivative filter coefficient N ({n}) must be finite and > 0"
                )
            }
            Self::InvalidSetpointWeight { b, c } => {
                write!(f, "setpoint weights (b={b}, c={c}) must be finite")
            }
            Self::InvalidTrackingGain { kt } => {
                write!(
                    f,
                    "back-calculation tracking gain kt ({kt}) must be finite and > 0"
                )
            }
            Self::NonFiniteInput {
                setpoint,
                measurement,
            } => write!(
                f,
                "controller inputs must be finite (setpoint={setpoint}, measurement={measurement})"
            ),
            Self::NonFiniteOutput { output } => {
                write!(f, "tracked output ({output}) must be finite")
            }
            Self::NumericalOverflow => {
                write!(f, "PID computation overflowed to a non-finite value")
            }
            Self::InvalidProcessGain { gain } => {
                write!(f, "FOPDT process gain ({gain}) must be finite and non-zero")
            }
            Self::InvalidTimeConstant { tau } => {
                write!(f, "FOPDT time constant tau ({tau}) must be finite and > 0")
            }
            Self::InvalidDeadTime { dead_time } => {
                write!(
                    f,
                    "FOPDT dead_time ({dead_time}) is invalid for this operation"
                )
            }
            Self::InvalidClosedLoopTimeConstant { tau_c } => {
                write!(
                    f,
                    "SIMC closed-loop time constant tau_c ({tau_c}) must be finite and > 0"
                )
            }
        }
    }
}

impl std::error::Error for PidError {}

/// Parallel-form PID gains (`u = kp * e_p + ki * ∫e dt + kd * de_d/dt`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PidGains {
    /// Proportional gain.
    pub kp: f64,
    /// Integral gain (`kp / Ti`).
    pub ki: f64,
    /// Derivative gain (`kp * Td`).
    pub kd: f64,
}

impl PidGains {
    /// Construct parallel PID gains `(kp, ki, kd)`.
    #[must_use]
    pub const fn new(kp: f64, ki: f64, kd: f64) -> Self {
        Self { kp, ki, kd }
    }

    /// Construct proportional-only gains `(kp, 0, 0)`.
    #[must_use]
    pub const fn p(kp: f64) -> Self {
        Self {
            kp,
            ki: 0.0,
            kd: 0.0,
        }
    }

    /// Construct PI gains `(kp, ki, 0)`.
    #[must_use]
    pub const fn pi(kp: f64, ki: f64) -> Self {
        Self { kp, ki, kd: 0.0 }
    }

    /// Construct PID gains `(kp, ki, kd)`.
    #[must_use]
    pub const fn pid(kp: f64, ki: f64, kd: f64) -> Self {
        Self { kp, ki, kd }
    }

    /// Validate that all gains are finite.
    pub fn validate(&self) -> Result<(), PidError> {
        if !self.kp.is_finite() || !self.ki.is_finite() || !self.kd.is_finite() {
            return Err(PidError::NonFiniteGain);
        }
        Ok(())
    }
}

/// Anti-windup strategy applied to the integrator during output saturation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AntiWindup {
    /// No anti-windup: the integrator continues accumulating during output saturation.
    None,
    /// Conditional integration (clamping): halts integral growth in the direction of saturation.
    Clamp,
    /// Back-calculation (tracking): drives the integrator toward the saturated output with
    /// tracking gain `kt > 0` (tracking time constant `Tt = 1 / kt`).
    BackCalculation { kt: f64 },
}

/// Configuration for [`Pid`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PidConfig {
    /// Parallel PID gains.
    pub gains: PidGains,
    /// Fixed sampling interval `dt > 0` (seconds).
    pub dt: f64,
    /// Lower actuator saturation bound (`output_min < output_max`).
    pub output_min: f64,
    /// Upper actuator saturation bound (`output_min < output_max`).
    pub output_max: f64,
    /// Derivative low-pass filter divisor `N > 0` (filter time constant `Td / N`).
    pub derivative_filter_n: f64,
    /// Proportional setpoint weight `b` (default `1.0`; `0.0` for proportional-on-measurement).
    pub setpoint_weight_b: f64,
    /// Derivative setpoint weight `c` (default `0.0` for derivative-on-measurement / no derivative kick).
    pub setpoint_weight_c: f64,
    /// Anti-windup mode for output saturation.
    pub anti_windup: AntiWindup,
}

impl PidConfig {
    /// Create a configuration with sensible defaults:
    /// `output_min = -1e12`, `output_max = 1e12`, `derivative_filter_n = 10.0`,
    /// `setpoint_weight_b = 1.0`, `setpoint_weight_c = 0.0` (no derivative kick),
    /// and `anti_windup = AntiWindup::Clamp`.
    #[must_use]
    pub const fn new(gains: PidGains, dt: f64) -> Self {
        Self {
            gains,
            dt,
            output_min: DEFAULT_OUTPUT_MIN,
            output_max: DEFAULT_OUTPUT_MAX,
            derivative_filter_n: DEFAULT_DERIVATIVE_FILTER_N,
            setpoint_weight_b: 1.0,
            setpoint_weight_c: 0.0,
            anti_windup: AntiWindup::Clamp,
        }
    }

    /// Set output saturation limits `[min, max]`.
    #[must_use]
    pub const fn with_output_limits(mut self, min: f64, max: f64) -> Self {
        self.output_min = min;
        self.output_max = max;
        self
    }

    /// Set the derivative filter coefficient `N > 0`.
    #[must_use]
    pub const fn with_derivative_filter_n(mut self, n: f64) -> Self {
        self.derivative_filter_n = n;
        self
    }

    /// Set the 2-DOF setpoint weights `(b, c)`.
    #[must_use]
    pub const fn with_setpoint_weights(mut self, b: f64, c: f64) -> Self {
        self.setpoint_weight_b = b;
        self.setpoint_weight_c = c;
        self
    }

    /// Set the anti-windup strategy.
    #[must_use]
    pub const fn with_anti_windup(mut self, anti_windup: AntiWindup) -> Self {
        self.anti_windup = anti_windup;
        self
    }

    /// Validate all configuration parameters.
    pub fn validate(&self) -> Result<(), PidError> {
        self.gains.validate()?;
        if !self.dt.is_finite() || self.dt <= 0.0 {
            return Err(PidError::InvalidDt { dt: self.dt });
        }
        if !self.output_min.is_finite()
            || !self.output_max.is_finite()
            || self.output_min >= self.output_max
        {
            return Err(PidError::InvalidOutputLimits {
                min: self.output_min,
                max: self.output_max,
            });
        }
        if !self.derivative_filter_n.is_finite() || self.derivative_filter_n <= 0.0 {
            return Err(PidError::InvalidDerivativeFilter {
                n: self.derivative_filter_n,
            });
        }
        if !self.setpoint_weight_b.is_finite() || !self.setpoint_weight_c.is_finite() {
            return Err(PidError::InvalidSetpointWeight {
                b: self.setpoint_weight_b,
                c: self.setpoint_weight_c,
            });
        }
        if let AntiWindup::BackCalculation { kt } = self.anti_windup
            && (!kt.is_finite() || kt <= 0.0)
        {
            return Err(PidError::InvalidTrackingGain { kt });
        }
        Ok(())
    }
}

/// Discrete 2-DOF PID controller state machine.
///
/// All state lives inline with zero heap allocations during [`Pid::step`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pid {
    config: PidConfig,
    integral: f64,
    derivative: f64,
    prev_setpoint: Option<f64>,
    prev_measurement: Option<f64>,
    last_output: f64,
}

impl Pid {
    /// Construct a validated PID controller with zeroed internal state.
    pub fn new(config: PidConfig) -> Result<Self, PidError> {
        config.validate()?;
        Ok(Self {
            config,
            integral: 0.0,
            derivative: 0.0,
            prev_setpoint: None,
            prev_measurement: None,
            last_output: 0.0,
        })
    }

    /// Return the active configuration.
    #[must_use]
    pub const fn config(&self) -> &PidConfig {
        &self.config
    }

    /// Return the active gains.
    #[must_use]
    pub const fn gains(&self) -> PidGains {
        self.config.gains
    }

    /// Return the current integral state `I[k]`.
    #[must_use]
    pub const fn integral(&self) -> f64 {
        self.integral
    }

    /// Return the current filtered derivative state `D[k]`.
    #[must_use]
    pub const fn derivative(&self) -> f64 {
        self.derivative
    }

    /// Return the most recently computed saturated control output `u[k]`.
    #[must_use]
    pub const fn last_output(&self) -> f64 {
        self.last_output
    }

    /// Return `true` if at least one sample has been processed (or tracked) since construction
    /// or the last [`Pid::reset`].
    #[must_use]
    pub const fn is_initialized(&self) -> bool {
        self.prev_measurement.is_some()
    }

    /// Reset all internal dynamic states (`integral`, `derivative`, prior samples, and last output)
    /// while preserving the current configuration.
    pub fn reset(&mut self) {
        self.integral = 0.0;
        self.derivative = 0.0;
        self.prev_setpoint = None;
        self.prev_measurement = None;
        self.last_output = 0.0;
    }

    /// Bumplessly update the controller gains without introducing a step discontinuity in output.
    ///
    /// Invalid gains are rejected without modifying the current configuration or state.
    pub fn set_gains(&mut self, gains: PidGains) -> Result<(), PidError> {
        let mut next = self.config;
        next.gains = gains;
        self.set_config(next)
    }

    /// Bumplessly replace the controller configuration while preserving the control output.
    ///
    /// If the controller has processed at least one sample `(r, y)`, the integrator state is
    /// adjusted by `P_old - P_new` (plus `D_old` if derivative action is turned off with
    /// `kd == 0.0`) so that `P_new + I_new + D_new == P_old + I_old + D_old`.
    /// Invalid configurations are rejected without mutating state.
    pub fn set_config(&mut self, config: PidConfig) -> Result<(), PidError> {
        config.validate()?;
        if let (Some(r), Some(y)) = (self.prev_setpoint, self.prev_measurement) {
            let p_old = self.config.gains.kp * (self.config.setpoint_weight_b * r - y);
            let p_new = config.gains.kp * (config.setpoint_weight_b * r - y);
            let (d_absorb, d_next) = if config.gains.kd == 0.0 {
                (self.derivative, 0.0)
            } else {
                (0.0, self.derivative)
            };
            let i_next = self.integral + p_old - p_new + d_absorb;
            if !i_next.is_finite() {
                return Err(PidError::NumericalOverflow);
            }
            self.integral = i_next;
            self.derivative = d_next;
        }
        self.config = config;
        Ok(())
    }

    /// Initialize internal state for bumpless manual-to-automatic transfer at `(setpoint, measurement)`
    /// matching `manual_output` (clamped to `[output_min, output_max]`).
    pub fn track(
        &mut self,
        setpoint: f64,
        measurement: f64,
        manual_output: f64,
    ) -> Result<(), PidError> {
        if !setpoint.is_finite() || !measurement.is_finite() {
            return Err(PidError::NonFiniteInput {
                setpoint,
                measurement,
            });
        }
        if !manual_output.is_finite() {
            return Err(PidError::NonFiniteOutput {
                output: manual_output,
            });
        }
        let clamped = manual_output.clamp(self.config.output_min, self.config.output_max);
        let p_term =
            self.config.gains.kp * (self.config.setpoint_weight_b * setpoint - measurement);
        let i_next = clamped - p_term;
        if !i_next.is_finite() {
            return Err(PidError::NumericalOverflow);
        }
        self.integral = i_next;
        self.derivative = 0.0;
        self.prev_setpoint = Some(setpoint);
        self.prev_measurement = Some(measurement);
        self.last_output = clamped;
        Ok(())
    }

    /// Advance the PID controller by one discrete sample `dt`.
    ///
    /// Rejects non-finite (`NaN` / `±Inf`) inputs with [`PidError::NonFiniteInput`] without
    /// modifying any internal state. Performs no heap allocations.
    pub fn step(&mut self, setpoint: f64, measurement: f64) -> Result<f64, PidError> {
        if !setpoint.is_finite() || !measurement.is_finite() {
            return Err(PidError::NonFiniteInput {
                setpoint,
                measurement,
            });
        }

        let PidGains { kp, ki, kd } = self.config.gains;
        let dt = self.config.dt;
        let n = self.config.derivative_filter_n;
        let b = self.config.setpoint_weight_b;
        let c = self.config.setpoint_weight_c;
        let u_min = self.config.output_min;
        let u_max = self.config.output_max;

        let error = setpoint - measurement;
        let p_term = kp * (b * setpoint - measurement);

        // Filtered derivative acting on (c * r - y); when c == 0 (default):
        // D[k] = (Td / (Td + N * dt)) * D[k - 1] - (kd * N / (Td + N * dt)) * (y[k] - y[k - 1]).
        let d_new = if kd == 0.0 {
            0.0
        } else if let (Some(prev_r), Some(prev_y)) = (self.prev_setpoint, self.prev_measurement) {
            let delta_ed = c * (setpoint - prev_r) - (measurement - prev_y);
            let td = if kp != 0.0 {
                let ratio = (kd / kp).abs();
                if ratio.is_finite() { ratio } else { 1.0 }
            } else {
                1.0
            };
            let denom = td + n * dt;
            let alpha = td / denom;
            let beta = (kd * n) / denom;
            alpha * self.derivative + beta * delta_ed
        } else {
            0.0
        };

        // Backward-Euler integral with selected anti-windup policy.
        let delta_i = ki * dt * error;
        let i_pred = self.integral + delta_i;
        let u_pred = p_term + i_pred + d_new;

        let (i_new, u_out) = match self.config.anti_windup {
            AntiWindup::None => (i_pred, u_pred.clamp(u_min, u_max)),
            AntiWindup::Clamp => {
                let i_clamped = if u_pred > u_max && delta_i > 0.0 {
                    // Do not let integral push output further past upper limit,
                    // while allowing a step that crosses into saturation to reach u_max.
                    let i_cap = (u_max - p_term - d_new).max(self.integral);
                    i_pred.min(i_cap)
                } else if u_pred < u_min && delta_i < 0.0 {
                    let i_floor = (u_min - p_term - d_new).min(self.integral);
                    i_pred.max(i_floor)
                } else {
                    i_pred
                };
                let u = (p_term + i_clamped + d_new).clamp(u_min, u_max);
                (i_clamped, u)
            }
            AntiWindup::BackCalculation { kt } => {
                let u_sat = u_pred.clamp(u_min, u_max);
                // Exact backward-Euler discretization of dI/dt = ki * e + kt * (u_sat - u_raw):
                // I[k] = I_pred + (kt * dt / (1 + kt * dt)) * (u_sat - u_pred).
                // Unconditionally stable for all kt > 0 and dt > 0.
                let kt_dt = kt * dt;
                let tracking_factor = kt_dt / (1.0 + kt_dt);
                let i_bc = i_pred + tracking_factor * (u_sat - u_pred);
                (i_bc, u_sat)
            }
        };

        if !p_term.is_finite() || !d_new.is_finite() || !i_new.is_finite() || !u_out.is_finite() {
            return Err(PidError::NumericalOverflow);
        }

        // Commit state atomically only after all calculations succeed and are finite.
        self.integral = i_new;
        self.derivative = d_new;
        self.prev_setpoint = Some(setpoint);
        self.prev_measurement = Some(measurement);
        self.last_output = u_out;

        Ok(u_out)
    }
}

/// First-Order Plus Dead-Time (FOPDT) process model:
/// `G(s) = gain * exp(-dead_time * s) / (tau * s + 1)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FopdtModel {
    /// Steady-state process gain `K` (finite and non-zero; negative for reverse-acting plants).
    pub gain: f64,
    /// Process time constant `tau > 0` (seconds).
    pub tau: f64,
    /// Apparent dead time `theta >= 0` (seconds).
    pub dead_time: f64,
}

impl FopdtModel {
    /// Construct and validate an FOPDT model.
    pub fn new(gain: f64, tau: f64, dead_time: f64) -> Result<Self, PidError> {
        let model = Self {
            gain,
            tau,
            dead_time,
        };
        model.validate()?;
        Ok(model)
    }

    /// Validate that `gain` is finite and non-zero, `tau > 0`, and `dead_time >= 0`.
    pub fn validate(&self) -> Result<(), PidError> {
        if !self.gain.is_finite() || self.gain == 0.0 {
            return Err(PidError::InvalidProcessGain { gain: self.gain });
        }
        if !self.tau.is_finite() || self.tau <= 0.0 {
            return Err(PidError::InvalidTimeConstant { tau: self.tau });
        }
        if !self.dead_time.is_finite() || self.dead_time < 0.0 {
            return Err(PidError::InvalidDeadTime {
                dead_time: self.dead_time,
            });
        }
        Ok(())
    }

    fn validate_positive_dead_time(&self) -> Result<(), PidError> {
        self.validate()?;
        if self.dead_time <= 0.0 {
            return Err(PidError::InvalidDeadTime {
                dead_time: self.dead_time,
            });
        }
        Ok(())
    }

    /// Default SIMC closed-loop time constant `tau_c = max(dead_time, SIMC_TAU_C_EPSILON)`.
    #[must_use]
    pub fn default_simc_tau_c(&self) -> f64 {
        self.dead_time.max(SIMC_TAU_C_EPSILON)
    }

    /// Ziegler-Nichols open-loop (reaction curve, 1942) P tuning rule.
    ///
    /// - `kp = tau / (K * theta)`
    ///
    /// Requires `dead_time > 0`.
    pub fn ziegler_nichols_p(&self) -> Result<PidGains, PidError> {
        self.validate_positive_dead_time()?;
        let kp = self.tau / (self.gain * self.dead_time);
        checked_gains(kp, 0.0, 0.0)
    }

    /// Ziegler-Nichols open-loop (reaction curve, 1942) PI tuning rule.
    ///
    /// - `kp = 0.9 * tau / (K * theta)`
    /// - `Ti = theta / 0.3`, `ki = kp / Ti`
    ///
    /// Requires `dead_time > 0`.
    pub fn ziegler_nichols_pi(&self) -> Result<PidGains, PidError> {
        self.validate_positive_dead_time()?;
        let kp = (0.9 * self.tau) / (self.gain * self.dead_time);
        let ti = self.dead_time / 0.3;
        let ki = kp / ti;
        checked_gains(kp, ki, 0.0)
    }

    /// Ziegler-Nichols open-loop (reaction curve, 1942) PID tuning rule.
    ///
    /// - `kp = 1.2 * tau / (K * theta)`
    /// - `Ti = 2.0 * theta`, `ki = kp / Ti`
    /// - `Td = 0.5 * theta`, `kd = kp * Td`
    ///
    /// Requires `dead_time > 0`.
    pub fn ziegler_nichols_pid(&self) -> Result<PidGains, PidError> {
        self.validate_positive_dead_time()?;
        let kp = (1.2 * self.tau) / (self.gain * self.dead_time);
        let ti = 2.0 * self.dead_time;
        let td = 0.5 * self.dead_time;
        checked_gains(kp, kp / ti, kp * td)
    }

    /// Cohen-Coon (1953) P tuning rule.
    ///
    /// With `r = theta / tau`:
    /// - `kp = (tau / (K * theta)) * (1 + r / 3)`
    ///
    /// Requires `dead_time > 0`.
    pub fn cohen_coon_p(&self) -> Result<PidGains, PidError> {
        self.validate_positive_dead_time()?;
        let r = self.dead_time / self.tau;
        let kp = (self.tau / (self.gain * self.dead_time)) * (1.0 + r / 3.0);
        checked_gains(kp, 0.0, 0.0)
    }

    /// Cohen-Coon (1953) PI tuning rule.
    ///
    /// With `r = theta / tau`:
    /// - `kp = (tau / (K * theta)) * (0.9 + r / 12)`
    /// - `Ti = theta * (30 + 3 * r) / (9 + 20 * r)`
    /// - `ki = kp / Ti`
    ///
    /// Requires `dead_time > 0`.
    pub fn cohen_coon_pi(&self) -> Result<PidGains, PidError> {
        self.validate_positive_dead_time()?;
        let r = self.dead_time / self.tau;
        let kp = (self.tau / (self.gain * self.dead_time)) * (0.9 + r / 12.0);
        let ti = self.dead_time * (30.0 + 3.0 * r) / (9.0 + 20.0 * r);
        checked_gains(kp, kp / ti, 0.0)
    }

    /// Cohen-Coon (1953) PID tuning rule.
    ///
    /// With `r = theta / tau`:
    /// - `kp = (tau / (K * theta)) * (4/3 + r / 4)`
    /// - `Ti = theta * (32 + 6 * r) / (13 + 8 * r)`
    /// - `Td = theta * 4 / (11 + 2 * r)`
    /// - `ki = kp / Ti`, `kd = kp * Td`
    ///
    /// Requires `dead_time > 0`.
    pub fn cohen_coon_pid(&self) -> Result<PidGains, PidError> {
        self.validate_positive_dead_time()?;
        let r = self.dead_time / self.tau;
        let kp = (self.tau / (self.gain * self.dead_time)) * (4.0 / 3.0 + r / 4.0);
        let ti = self.dead_time * (32.0 + 6.0 * r) / (13.0 + 8.0 * r);
        let td = self.dead_time * 4.0 / (11.0 + 2.0 * r);
        checked_gains(kp, kp / ti, kp * td)
    }

    /// Skogestad Internal Model Control (SIMC, 2003) PI tuning rule with default
    /// `tau_c = max(dead_time, SIMC_TAU_C_EPSILON)`.
    ///
    /// - `kp = tau / (K * (tau_c + theta))`
    /// - `Ti = min(tau, 4 * (tau_c + theta))`
    /// - `ki = kp / Ti`
    pub fn simc_pi(&self) -> Result<PidGains, PidError> {
        self.validate()?;
        self.simc_pi_with_tau_c(self.default_simc_tau_c())
    }

    /// Skogestad SIMC PI tuning rule with explicit closed-loop time constant `tau_c > 0`.
    pub fn simc_pi_with_tau_c(&self, tau_c: f64) -> Result<PidGains, PidError> {
        self.validate()?;
        if !tau_c.is_finite() || tau_c <= 0.0 {
            return Err(PidError::InvalidClosedLoopTimeConstant { tau_c });
        }
        let denom = tau_c + self.dead_time;
        let kp = self.tau / (self.gain * denom);
        let ti = self.tau.min(4.0 * denom);
        checked_gains(kp, kp / ti, 0.0)
    }

    /// Skogestad SIMC PID tuning rule for FOPDT with default
    /// `tau_c = max(dead_time, SIMC_TAU_C_EPSILON)`.
    ///
    /// Uses the 1/1 Padé dead-time factorization (`theta_eff = theta / 2`, `Td' = theta / 2`)
    /// in series form (`Kc' = tau / (K * (tau_c + theta / 2))`,
    /// `Ti' = min(tau, 4 * (tau_c + theta / 2))`, `Td' = theta / 2`), converted to parallel form:
    /// - `kp = Kc' * (1 + Td' / Ti')`
    /// - `ki = Kc' / Ti'`
    /// - `kd = Kc' * Td'`
    ///
    /// Reduces smoothly to [`FopdtModel::simc_pi`] when `dead_time == 0`.
    pub fn simc_pid(&self) -> Result<PidGains, PidError> {
        self.validate()?;
        self.simc_pid_with_tau_c(self.default_simc_tau_c())
    }

    /// Skogestad SIMC PID tuning rule with explicit closed-loop time constant `tau_c > 0`.
    pub fn simc_pid_with_tau_c(&self, tau_c: f64) -> Result<PidGains, PidError> {
        self.validate()?;
        if !tau_c.is_finite() || tau_c <= 0.0 {
            return Err(PidError::InvalidClosedLoopTimeConstant { tau_c });
        }
        let half_theta = 0.5 * self.dead_time;
        let denom = tau_c + half_theta;
        let kc_series = self.tau / (self.gain * denom);
        let ti_series = self.tau.min(4.0 * denom);
        let td_series = half_theta;

        // Convert series (interacting) PID to parallel (non-interacting) gains.
        let kp = kc_series * (1.0 + td_series / ti_series);
        let ki = kc_series / ti_series;
        let kd = kc_series * td_series;
        checked_gains(kp, ki, kd)
    }
}

fn checked_gains(kp: f64, ki: f64, kd: f64) -> Result<PidGains, PidError> {
    if !kp.is_finite() || !ki.is_finite() || !kd.is_finite() {
        return Err(PidError::NumericalOverflow);
    }
    Ok(PidGains { kp, ki, kd })
}
