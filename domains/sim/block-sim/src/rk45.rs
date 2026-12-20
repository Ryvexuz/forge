//! Dormand-Prince RK45 adaptive ODE integrator with FSAL, PI step control,
//! Hairer automatic initial step selection, and 4th-order dense output.
//!
//! Solves initial value problems of the form
//! `dy/dt = f(t, y)`, `y(t0) = y0` in either forward (`t1 > t0`) or backward
//! (`t1 < t0`) time using the explicit 7-stage Dormand-Prince 5(4) Runge-Kutta
//! pair (Hairer, Nørsett & Wanner, *Solving Ordinary Differential Equations I*,
//! Section II.5–II.6).

use std::fmt;

// Dormand-Prince 5(4) Butcher tableau nodes.
const C2: f64 = 1.0 / 5.0;
const C3: f64 = 3.0 / 10.0;
const C4: f64 = 4.0 / 5.0;
const C5: f64 = 8.0 / 9.0;
// C6 = 1.0, C7 = 1.0 (FSAL).

// Dormand-Prince 5(4) Butcher tableau matrix entries.
const A21: f64 = 1.0 / 5.0;

const A31: f64 = 3.0 / 40.0;
const A32: f64 = 9.0 / 40.0;

const A41: f64 = 44.0 / 45.0;
const A42: f64 = -56.0 / 15.0;
const A43: f64 = 32.0 / 9.0;

const A51: f64 = 19372.0 / 6561.0;
const A52: f64 = -25360.0 / 2187.0;
const A53: f64 = 64448.0 / 6561.0;
const A54: f64 = -212.0 / 729.0;

const A61: f64 = 9017.0 / 3168.0;
const A62: f64 = -355.0 / 33.0;
const A63: f64 = 46732.0 / 5247.0;
const A64: f64 = 49.0 / 176.0;
const A65: f64 = -5103.0 / 18656.0;

// 5th-order solution weights b_i (also row 7 of A by FSAL; b2 = b7 = 0).
const B1: f64 = 35.0 / 384.0;
const B3: f64 = 500.0 / 1113.0;
const B4: f64 = 125.0 / 192.0;
const B5: f64 = -2187.0 / 6784.0;
const B6: f64 = 11.0 / 84.0;

// Embedded error estimator weights e_i = b_i - b_hat_i (e2 = 0).
const E1: f64 = 71.0 / 57600.0;
const E3: f64 = -71.0 / 16695.0;
const E4: f64 = 71.0 / 1920.0;
const E5: f64 = -17253.0 / 339200.0;
const E6: f64 = 22.0 / 525.0;
const E7: f64 = -1.0 / 40.0;

// Hairer 4th-order continuous extension (dense output) weights d_i (d2 = 0).
const D1: f64 = -12715105075.0 / 11282082432.0;
const D3: f64 = 87487479700.0 / 32700410799.0;
const D4: f64 = -10690763975.0 / 1880347072.0;
const D5: f64 = 701980252875.0 / 199316789632.0;
const D6: f64 = -1453857185.0 / 822651844.0;
const D7: f64 = 69997945.0 / 29380423.0;

// PI step-size controller parameters (Hairer DOPRI5).
const SAFETY: f64 = 0.9;
const FAC_MIN: f64 = 0.2;
const FAC_MAX: f64 = 10.0;
const BETA: f64 = 0.04;
const ALPHA: f64 = 0.2 - 0.75 * BETA;
const ERR_OLD_FLOOR: f64 = 1e-4;

/// Configuration options for the Dormand-Prince RK45 adaptive ODE integrator.
#[derive(Debug, Clone, PartialEq)]
pub struct Rk45Options {
    /// Relative error tolerance (must be finite and strictly positive).
    pub rtol: f64,
    /// Absolute error tolerance (must be finite and strictly positive).
    pub atol: f64,
    /// Optional initial step size magnitude (must be finite and strictly positive when `Some`).
    /// When `None`, Hairer's automatic initial step selection is used.
    pub h_init: Option<f64>,
    /// Minimum allowed step size magnitude (must be finite, `>= 0.0`, and `<= h_max`).
    pub h_min: f64,
    /// Maximum allowed step size magnitude (must be `> 0.0`, non-NaN, and `>= h_min`).
    pub h_max: f64,
    /// Maximum number of step attempts (accepted + rejected).
    pub max_steps: usize,
    /// Whether to retain 4th-order dense-output polynomial segments for post-hoc interpolation.
    pub dense_output: bool,
}

impl Default for Rk45Options {
    fn default() -> Self {
        Self {
            rtol: 1e-6,
            atol: 1e-9,
            h_init: None,
            h_min: 0.0,
            h_max: f64::INFINITY,
            max_steps: 100_000,
            dense_output: false,
        }
    }
}

/// Errors returned by RK45 validation and integration routines.
#[derive(Debug, Clone, PartialEq)]
pub enum OdeError {
    /// `rtol` or `atol` is non-finite or `<= 0.0`.
    InvalidTolerance { rtol: f64, atol: f64 },
    /// Initial state vector `y0` is empty.
    EmptyState,
    /// An input time or initial state component is non-finite (`NaN` or `±Inf`).
    NonFiniteInput,
    /// Step size bounds are invalid (`h_min < 0`, non-finite `h_min`, `h_max <= 0`,
    /// `h_max` is `NaN`, or `h_min > h_max`).
    InvalidStepBounds { h_min: f64, h_max: f64 },
    /// Explicit initial step size `h_init` is non-finite or `<= 0.0`.
    InvalidInitialStep { h_init: f64 },
    /// Requested sample time slice `ts` is empty.
    EmptyTimeGrid,
    /// Requested sample time slice `ts` is not strictly monotonic in one direction.
    NonMonotonicTimes { index: usize },
    /// Adaptive step size fell below `h_min` or machine-precision resolution at `t`.
    StepTooSmall { t: f64, h: f64 },
    /// Step budget `max_steps` was exhausted before reaching `t1`.
    MaxSteps { t: f64, steps: usize },
    /// The RHS derivative or an intermediate stage state became non-finite.
    NonFiniteDerivative { t: f64 },
}

impl fmt::Display for OdeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidTolerance { rtol, atol } => {
                write!(
                    f,
                    "invalid tolerances (rtol={rtol}, atol={atol}): both must be finite and > 0"
                )
            }
            Self::EmptyState => write!(f, "initial state vector y0 must not be empty"),
            Self::NonFiniteInput => write!(f, "input times and initial state must be finite"),
            Self::InvalidStepBounds { h_min, h_max } => {
                write!(
                    f,
                    "invalid step bounds (h_min={h_min}, h_max={h_max}): require finite h_min >= 0, h_max > 0, and h_min <= h_max"
                )
            }
            Self::InvalidInitialStep { h_init } => {
                write!(
                    f,
                    "invalid initial step size h_init={h_init}: must be finite and > 0"
                )
            }
            Self::EmptyTimeGrid => write!(f, "requested time slice ts must not be empty"),
            Self::NonMonotonicTimes { index } => {
                write!(
                    f,
                    "requested time slice ts is not strictly monotonic at index {index}"
                )
            }
            Self::StepTooSmall { t, h } => {
                write!(f, "step size {h} became too small at t={t}")
            }
            Self::MaxSteps { t, steps } => {
                write!(f, "exceeded max_steps ({steps}) at t={t}")
            }
            Self::NonFiniteDerivative { t } => {
                write!(f, "non-finite derivative or state encountered at t={t}")
            }
        }
    }
}

impl std::error::Error for OdeError {}

/// One step's 4th-order Dormand-Prince continuous-extension polynomial.
#[derive(Debug, Clone, PartialEq)]
struct DenseSegment {
    t0: f64,
    t1: f64,
    h: f64,
    y0: Vec<f64>,
    y1: Vec<f64>,
    r3: Vec<f64>,
    r4: Vec<f64>,
    r5: Vec<f64>,
}

impl DenseSegment {
    #[allow(clippy::too_many_arguments)]
    fn from_step(
        t0: f64,
        t1: f64,
        h: f64,
        y0: &[f64],
        y1: &[f64],
        k1: &[f64],
        k3: &[f64],
        k4: &[f64],
        k5: &[f64],
        k6: &[f64],
        k7: &[f64],
    ) -> Self {
        let dim = y0.len();
        let mut r3 = Vec::with_capacity(dim);
        let mut r4 = Vec::with_capacity(dim);
        let mut r5 = Vec::with_capacity(dim);
        for i in 0..dim {
            let r2 = y1[i] - y0[i];
            let hk1 = h * k1[i];
            let hk7 = h * k7[i];
            r3.push(hk1 - r2);
            r4.push(2.0 * r2 - hk1 - hk7);
            r5.push(
                h * (D1 * k1[i] + D3 * k3[i] + D4 * k4[i] + D5 * k5[i] + D6 * k6[i] + D7 * k7[i]),
            );
        }
        Self {
            t0,
            t1,
            h,
            y0: y0.to_vec(),
            y1: y1.to_vec(),
            r3,
            r4,
            r5,
        }
    }

    fn eval_into(&self, t: f64, out: &mut [f64]) {
        if t == self.t0 {
            out.copy_from_slice(&self.y0);
            return;
        }
        if t == self.t1 {
            out.copy_from_slice(&self.y1);
            return;
        }
        let theta = ((t - self.t0) / self.h).clamp(0.0, 1.0);
        let omt = 1.0 - theta;
        for (i, slot) in out.iter_mut().enumerate() {
            let r2 = self.y1[i] - self.y0[i];
            *slot = self.y0[i]
                + theta * (r2 + omt * (self.r3[i] + theta * (self.r4[i] + omt * self.r5[i])));
        }
    }

    fn eval(&self, t: f64) -> Vec<f64> {
        let mut out = vec![0.0; self.y0.len()];
        self.eval_into(t, &mut out);
        out
    }
}

/// Output of [`integrate`] or [`integrate_at`].
#[derive(Debug, Clone, PartialEq)]
pub struct Rk45Result {
    /// Sample or accepted-step times (always non-empty).
    pub t: Vec<f64>,
    /// State vectors corresponding to each time in `t`.
    pub y: Vec<Vec<f64>>,
    /// Number of accepted adaptive steps.
    pub n_accepted: usize,
    /// Number of rejected trial steps.
    pub n_rejected: usize,
    /// Total number of RHS function evaluations `f(t, y, dy)`.
    pub n_fevals: usize,
    dense_enabled: bool,
    dense: Vec<DenseSegment>,
}

impl Rk45Result {
    /// Returns `true` if dense-output interpolation data was recorded for this result.
    #[must_use]
    pub fn has_dense_output(&self) -> bool {
        self.dense_enabled
    }

    /// Evaluates the 4th-order dense-output interpolant at `t`.
    ///
    /// Returns `None` when `dense_output` was disabled, `t` is non-finite, or `t`
    /// lies outside the integrated interval `[min(t0, t1), max(t0, t1)]`.
    #[must_use]
    pub fn eval(&self, t: f64) -> Option<Vec<f64>> {
        let dim = self.y.first()?.len();
        let mut out = vec![0.0; dim];
        if self.eval_into(t, &mut out) {
            Some(out)
        } else {
            None
        }
    }

    /// Evaluates the 4th-order dense-output interpolant at `t` into `out`.
    ///
    /// Returns `false` if dense output was disabled, `t` is non-finite or out of
    /// range, or `out.len()` does not match the state dimension.
    pub fn eval_into(&self, t: f64, out: &mut [f64]) -> bool {
        if !self.dense_enabled || !t.is_finite() {
            return false;
        }
        let Some(first_y) = self.y.first() else {
            return false;
        };
        if out.len() != first_y.len() {
            return false;
        }
        if self.dense.is_empty() {
            if self.t.first().copied() == Some(t) {
                out.copy_from_slice(first_y);
                return true;
            }
            return false;
        }

        let first_seg = &self.dense[0];
        let last_seg = &self.dense[self.dense.len() - 1];
        let forward = first_seg.h > 0.0;
        let idx = if forward {
            if t < first_seg.t0 || t > last_seg.t1 {
                return false;
            }
            self.dense
                .partition_point(|seg| seg.t1 < t)
                .min(self.dense.len() - 1)
        } else {
            if t > first_seg.t0 || t < last_seg.t1 {
                return false;
            }
            self.dense
                .partition_point(|seg| seg.t1 > t)
                .min(self.dense.len() - 1)
        };

        self.dense[idx].eval_into(t, out);
        true
    }
}

fn validate_options_and_state(y0: &[f64], opts: &Rk45Options) -> Result<(), OdeError> {
    if !opts.rtol.is_finite() || opts.rtol <= 0.0 || !opts.atol.is_finite() || opts.atol <= 0.0 {
        return Err(OdeError::InvalidTolerance {
            rtol: opts.rtol,
            atol: opts.atol,
        });
    }
    if !opts.h_min.is_finite()
        || opts.h_min < 0.0
        || opts.h_max.is_nan()
        || opts.h_max <= 0.0
        || opts.h_min > opts.h_max
    {
        return Err(OdeError::InvalidStepBounds {
            h_min: opts.h_min,
            h_max: opts.h_max,
        });
    }
    if let Some(h_init) = opts.h_init
        && (!h_init.is_finite() || h_init <= 0.0)
    {
        return Err(OdeError::InvalidInitialStep { h_init });
    }
    if y0.is_empty() {
        return Err(OdeError::EmptyState);
    }
    if y0.iter().any(|v| !v.is_finite()) {
        return Err(OdeError::NonFiniteInput);
    }
    Ok(())
}

fn eval_rhs<F>(
    f: &mut F,
    t: f64,
    y: &[f64],
    dy: &mut [f64],
    n_fevals: &mut usize,
) -> Result<(), OdeError>
where
    F: FnMut(f64, &[f64], &mut [f64]),
{
    dy.fill(0.0);
    f(t, y, dy);
    *n_fevals += 1;
    if dy.iter().any(|v| !v.is_finite()) {
        return Err(OdeError::NonFiniteDerivative { t });
    }
    Ok(())
}

fn rms_scaled(values: &[f64], scales: &[f64]) -> f64 {
    let mut max_ratio = 0.0_f64;
    for (&v, &sc) in values.iter().zip(scales.iter()) {
        let r = (v / sc).abs();
        if !r.is_finite() {
            return f64::INFINITY;
        }
        if r > max_ratio {
            max_ratio = r;
        }
    }
    if max_ratio == 0.0 {
        return 0.0;
    }
    let mut sum_sq = 0.0_f64;
    for (&v, &sc) in values.iter().zip(scales.iter()) {
        let normalized = (v / sc) / max_ratio;
        sum_sq += normalized * normalized;
    }
    max_ratio * (sum_sq / (values.len() as f64)).sqrt()
}

#[allow(clippy::too_many_arguments)]
fn select_initial_step<F>(
    f: &mut F,
    t0: f64,
    y0: &[f64],
    f0: &[f64],
    dir: f64,
    rem: f64,
    opts: &Rk45Options,
    n_fevals: &mut usize,
    y_probe: &mut [f64],
    f_probe: &mut [f64],
) -> Result<f64, OdeError>
where
    F: FnMut(f64, &[f64], &mut [f64]),
{
    let dim = y0.len();
    let scales: Vec<f64> = y0
        .iter()
        .map(|yi| opts.atol + opts.rtol * yi.abs())
        .collect();
    let d0 = rms_scaled(y0, &scales);
    let d1 = rms_scaled(f0, &scales);

    let mut h0 = if d0 < 1e-5 || d1 < 1e-5 {
        1e-6
    } else {
        0.01 * d0 / d1
    };
    h0 = h0.min(opts.h_max).min(rem);
    if !h0.is_finite() || h0 <= 0.0 {
        h0 = rem.min(opts.h_max);
    }
    // Ensure the probe point t0 + dir * h0 is distinct from t0 in f64.
    if (t0 + dir * h0) == t0 {
        let ulp_step = (16.0 * f64::EPSILON * t0.abs()).max(1e-6);
        h0 = ulp_step.min(opts.h_max).min(rem);
    }

    let signed_h0 = dir * h0;
    for i in 0..dim {
        let yi = y0[i] + signed_h0 * f0[i];
        if !yi.is_finite() {
            return Err(OdeError::NonFiniteDerivative { t: t0 + signed_h0 });
        }
        y_probe[i] = yi;
    }

    let t_probe = t0 + signed_h0;
    eval_rhs(f, t_probe, y_probe, f_probe, n_fevals)?;

    let diffs: Vec<f64> = f_probe
        .iter()
        .zip(f0.iter())
        .map(|(&fp, &f_init)| fp - f_init)
        .collect();
    let d2 = rms_scaled(&diffs, &scales) / h0;
    if !d2.is_finite() {
        return Err(OdeError::NonFiniteDerivative { t: t_probe });
    }

    let max_d1_d2 = d1.max(d2);
    let h1 = if max_d1_d2 <= 1e-15 {
        1e-6_f64.max(h0 * 1e-3)
    } else {
        (0.01 / max_d1_d2).powf(0.2)
    };

    let mut h_abs = (100.0 * h0).min(h1).min(opts.h_max).min(rem);
    if !h_abs.is_finite() || h_abs <= 0.0 {
        h_abs = rem.min(opts.h_max);
    }
    if opts.h_min > 0.0 && h_abs < opts.h_min {
        h_abs = opts.h_min.min(rem);
    }
    Ok(h_abs)
}

fn integrate_core<F>(
    mut f: F,
    t0: f64,
    t1: f64,
    y0: &[f64],
    opts: &Rk45Options,
    sample_ts: Option<&[f64]>,
) -> Result<Rk45Result, OdeError>
where
    F: FnMut(f64, &[f64], &mut [f64]),
{
    let dim = y0.len();
    let dir = if t1 > t0 { 1.0 } else { -1.0 };
    let total_span = (t1 - t0).abs();

    let mut n_accepted = 0usize;
    let mut n_rejected = 0usize;
    let mut n_fevals = 0usize;

    let mut t = t0;
    let mut y = y0.to_vec();
    let mut y_stage = vec![0.0; dim];
    let mut y_new = vec![0.0; dim];

    let mut k1 = vec![0.0; dim];
    let mut k2 = vec![0.0; dim];
    let mut k3 = vec![0.0; dim];
    let mut k4 = vec![0.0; dim];
    let mut k5 = vec![0.0; dim];
    let mut k6 = vec![0.0; dim];
    let mut k7 = vec![0.0; dim];

    // If max_steps is 0 on a non-trivial interval, fail closed before doing work.
    if opts.max_steps == 0 {
        return Err(OdeError::MaxSteps { t: t0, steps: 0 });
    }

    // Initial RHS evaluation (reused as k1 of the first step by FSAL).
    eval_rhs(&mut f, t0, &y, &mut k1, &mut n_fevals)?;

    let mut h_abs = match opts.h_init {
        Some(h_init) => {
            let mut h = h_init.min(opts.h_max).min(total_span);
            if opts.h_min > 0.0 && h < opts.h_min {
                h = opts.h_min.min(total_span);
            }
            h
        }
        None => select_initial_step(
            &mut f,
            t0,
            &y,
            &k1,
            dir,
            total_span,
            opts,
            &mut n_fevals,
            &mut y_stage,
            &mut k2,
        )?,
    };

    let mut out_t = match sample_ts {
        Some(ts) => ts.to_vec(),
        None => vec![t0],
    };
    let mut out_y = match sample_ts {
        Some(ts) => {
            let mut v = Vec::with_capacity(ts.len());
            v.push(y0.to_vec());
            v
        }
        None => vec![y0.to_vec()],
    };
    let mut next_sample_idx = 1usize;
    let mut dense = Vec::new();

    let mut err_old = ERR_OLD_FLOOR;
    let mut last_rejected = false;
    let inv_dim = 1.0 / (dim as f64);

    loop {
        if n_accepted + n_rejected >= opts.max_steps {
            return Err(OdeError::MaxSteps {
                t,
                steps: n_accepted + n_rejected,
            });
        }

        let rem = (t1 - t) * dir;
        let (is_last, t_next, h) = if h_abs >= rem || dir * (t + dir * h_abs - t1) >= 0.0 {
            (true, t1, t1 - t)
        } else {
            let h_signed = dir * h_abs;
            let next_t = t + h_signed;
            if next_t == t {
                return Err(OdeError::StepTooSmall { t, h: h_abs });
            }
            (false, next_t, h_signed)
        };

        // Stage 2: t + c2 * h
        let t2 = t + C2 * h;
        for i in 0..dim {
            let v = y[i] + h * (A21 * k1[i]);
            if !v.is_finite() {
                return Err(OdeError::NonFiniteDerivative { t: t2 });
            }
            y_stage[i] = v;
        }
        eval_rhs(&mut f, t2, &y_stage, &mut k2, &mut n_fevals)?;

        // Stage 3: t + c3 * h
        let t3 = t + C3 * h;
        for i in 0..dim {
            let v = y[i] + h * (A31 * k1[i] + A32 * k2[i]);
            if !v.is_finite() {
                return Err(OdeError::NonFiniteDerivative { t: t3 });
            }
            y_stage[i] = v;
        }
        eval_rhs(&mut f, t3, &y_stage, &mut k3, &mut n_fevals)?;

        // Stage 4: t + c4 * h
        let t4 = t + C4 * h;
        for i in 0..dim {
            let v = y[i] + h * (A41 * k1[i] + A42 * k2[i] + A43 * k3[i]);
            if !v.is_finite() {
                return Err(OdeError::NonFiniteDerivative { t: t4 });
            }
            y_stage[i] = v;
        }
        eval_rhs(&mut f, t4, &y_stage, &mut k4, &mut n_fevals)?;

        // Stage 5: t + c5 * h
        let t5 = t + C5 * h;
        for i in 0..dim {
            let v = y[i] + h * (A51 * k1[i] + A52 * k2[i] + A53 * k3[i] + A54 * k4[i]);
            if !v.is_finite() {
                return Err(OdeError::NonFiniteDerivative { t: t5 });
            }
            y_stage[i] = v;
        }
        eval_rhs(&mut f, t5, &y_stage, &mut k5, &mut n_fevals)?;

        // Stage 6: t + h
        for i in 0..dim {
            let v =
                y[i] + h * (A61 * k1[i] + A62 * k2[i] + A63 * k3[i] + A64 * k4[i] + A65 * k5[i]);
            if !v.is_finite() {
                return Err(OdeError::NonFiniteDerivative { t: t_next });
            }
            y_stage[i] = v;
        }
        eval_rhs(&mut f, t_next, &y_stage, &mut k6, &mut n_fevals)?;

        // 5th-order candidate solution y_new at t_next.
        for i in 0..dim {
            let v = y[i] + h * (B1 * k1[i] + B3 * k3[i] + B4 * k4[i] + B5 * k5[i] + B6 * k6[i]);
            if !v.is_finite() {
                return Err(OdeError::NonFiniteDerivative { t: t_next });
            }
            y_new[i] = v;
        }

        // Stage 7 (FSAL): f(t_next, y_new)
        eval_rhs(&mut f, t_next, &y_new, &mut k7, &mut n_fevals)?;

        // Scaled RMS error norm between 5th-order and embedded 4th-order solutions.
        let mut err_sq_sum = 0.0_f64;
        for i in 0..dim {
            let err_i =
                h * (E1 * k1[i] + E3 * k3[i] + E4 * k4[i] + E5 * k5[i] + E6 * k6[i] + E7 * k7[i]);
            let sc_i = opts.atol + opts.rtol * y[i].abs().max(y_new[i].abs());
            let ratio = err_i / sc_i;
            err_sq_sum += ratio * ratio;
        }
        let err = (err_sq_sum * inv_dim).sqrt();
        if !err.is_finite() {
            return Err(OdeError::NonFiniteDerivative { t: t_next });
        }

        if err <= 1.0 {
            // Step accepted.
            n_accepted += 1;

            let need_interp_samples = sample_ts.is_some_and(|ts| {
                next_sample_idx < ts.len()
                    && (is_last || dir * (ts[next_sample_idx] - t_next) <= 0.0)
            });

            if opts.dense_output || need_interp_samples {
                let seg =
                    DenseSegment::from_step(t, t_next, h, &y, &y_new, &k1, &k3, &k4, &k5, &k6, &k7);
                if let Some(ts) = sample_ts {
                    while next_sample_idx < ts.len()
                        && (is_last || dir * (ts[next_sample_idx] - t_next) <= 0.0)
                    {
                        out_y.push(seg.eval(ts[next_sample_idx]));
                        next_sample_idx += 1;
                    }
                }
                if opts.dense_output {
                    dense.push(seg);
                }
            }

            t = t_next;
            std::mem::swap(&mut y, &mut y_new);
            // FSAL: k7 becomes k1 for the next step.
            std::mem::swap(&mut k1, &mut k7);

            if sample_ts.is_none() {
                out_t.push(t);
                out_y.push(y.clone());
            }

            if is_last {
                break;
            }

            let raw_factor = if err == 0.0 {
                FAC_MAX
            } else {
                (SAFETY * err.powf(-ALPHA) * err_old.powf(BETA)).clamp(FAC_MIN, FAC_MAX)
            };
            let factor = if last_rejected {
                raw_factor.min(1.0)
            } else {
                raw_factor
            };
            err_old = err.max(ERR_OLD_FLOOR);
            last_rejected = false;

            h_abs = (h.abs() * factor).min(opts.h_max);
            if opts.h_min > 0.0 && h_abs < opts.h_min {
                h_abs = opts.h_min;
            }
        } else {
            // Step rejected; shrink from the step size actually attempted.
            n_rejected += 1;
            last_rejected = true;

            let factor = (SAFETY * err.powf(-ALPHA)).clamp(FAC_MIN, 1.0);
            let h_next = h.abs() * factor;
            let min_resolution = 10.0 * f64::EPSILON * t.abs();
            if !h_next.is_finite()
                || h_next < opts.h_min
                || h_next <= min_resolution
                || (t + dir * h_next) == t
            {
                return Err(OdeError::StepTooSmall { t, h: h_next });
            }
            h_abs = h_next;
        }
    }

    Ok(Rk45Result {
        t: out_t,
        y: out_y,
        n_accepted,
        n_rejected,
        n_fevals,
        dense_enabled: opts.dense_output,
        dense,
    })
}

/// Integrates `dy/dt = f(t, y)` from `t0` to `t1` starting at `y(t0) = y0`.
///
/// Supports both forward (`t1 > t0`) and backward (`t1 < t0`) integration. When
/// `t0 == t1` (after validating options and inputs), returns the trivial
/// single-point result with zero steps and zero RHS evaluations.
pub fn integrate<F>(
    f: F,
    t0: f64,
    t1: f64,
    y0: &[f64],
    opts: &Rk45Options,
) -> Result<Rk45Result, OdeError>
where
    F: FnMut(f64, &[f64], &mut [f64]),
{
    validate_options_and_state(y0, opts)?;
    if !t0.is_finite() || !t1.is_finite() || !(t1 - t0).is_finite() {
        return Err(OdeError::NonFiniteInput);
    }
    if t0 == t1 {
        return Ok(Rk45Result {
            t: vec![t0],
            y: vec![y0.to_vec()],
            n_accepted: 0,
            n_rejected: 0,
            n_fevals: 0,
            dense_enabled: opts.dense_output,
            dense: Vec::new(),
        });
    }
    integrate_core(f, t0, t1, y0, opts, None)
}

/// Integrates `dy/dt = f(t, y)` from `ts[0]` to `ts[ts.len() - 1]` with `y(ts[0]) = y0`,
/// evaluating the 4th-order dense-output interpolant at every requested time in `ts`.
///
/// `ts` must be non-empty, finite, and strictly monotonic (either strictly
/// increasing for forward integration or strictly decreasing for backward
/// integration). A single-element `ts` returns the trivial result with zero
/// steps and zero RHS evaluations.
pub fn integrate_at<F>(
    f: F,
    ts: &[f64],
    y0: &[f64],
    opts: &Rk45Options,
) -> Result<Rk45Result, OdeError>
where
    F: FnMut(f64, &[f64], &mut [f64]),
{
    validate_options_and_state(y0, opts)?;
    if ts.is_empty() {
        return Err(OdeError::EmptyTimeGrid);
    }
    if ts.iter().any(|v| !v.is_finite()) {
        return Err(OdeError::NonFiniteInput);
    }
    if ts.len() == 1 {
        return Ok(Rk45Result {
            t: vec![ts[0]],
            y: vec![y0.to_vec()],
            n_accepted: 0,
            n_rejected: 0,
            n_fevals: 0,
            dense_enabled: opts.dense_output,
            dense: Vec::new(),
        });
    }

    let forward = if ts[1] > ts[0] {
        true
    } else if ts[1] < ts[0] {
        false
    } else {
        return Err(OdeError::NonMonotonicTimes { index: 1 });
    };

    for i in 2..ts.len() {
        let monotonic = if forward {
            ts[i] > ts[i - 1]
        } else {
            ts[i] < ts[i - 1]
        };
        if !monotonic {
            return Err(OdeError::NonMonotonicTimes { index: i });
        }
    }

    let t0 = ts[0];
    let t1 = ts[ts.len() - 1];
    if !(t1 - t0).is_finite() {
        return Err(OdeError::NonFiniteInput);
    }
    integrate_core(f, t0, t1, y0, opts, Some(ts))
}
