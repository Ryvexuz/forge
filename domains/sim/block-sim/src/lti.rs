//! Linear time-invariant (LTI) transfer functions, controllable-canonical
//! state-space realization, zero-order-hold discretization via Padé(6) scaling
//! and squaring, Bode response, stability margins, and Routh–Hurwitz analysis.

use std::f64::consts::PI;
use std::fmt;
use std::ops::{Add, Div, Mul, Neg, Sub};

/// Maximum supported polynomial degree / state dimension.
pub const MAX_ORDER: usize = 16;

/// Relative tolerance used to detect near-zero rows/entries in numerical routines.
const ZERO_TOL: f64 = 1e-12;

/// Scaling threshold for the diagonal `[6/6]` Padé matrix exponential (`Higham 2005`).
const PADE6_THETA: f64 = 0.25;

/// Errors returned by LTI construction, composition, discretization, and analysis.
#[derive(Debug, Clone, PartialEq)]
pub enum LtiError {
    /// A numerator or denominator coefficient slice was empty.
    EmptyPolynomial,
    /// A coefficient or scalar input was `NaN` or `±Inf`.
    NonFiniteCoefficient,
    /// The leading denominator coefficient was zero.
    ZeroLeadingDenominator,
    /// Transfer function numerator degree exceeded denominator degree.
    ImproperTransferFunction {
        num_degree: usize,
        den_degree: usize,
    },
    /// Polynomial degree or state dimension exceeded [`MAX_ORDER`].
    DegreeExceeded { degree: usize, max: usize },
    /// State-space vector/matrix dimensions did not match `n`.
    InvalidDimension { expected: usize, got: usize },
    /// Sampling interval `dt` was not finite and strictly positive.
    InvalidTimeStep { dt: f64 },
    /// Simulation end time `t_end` was not finite or did not yield at least one step.
    InvalidDuration { t_end: f64 },
    /// Frequency sample `w` (rad/s) was not finite and strictly positive.
    InvalidFrequency { w: f64 },
    /// Frequency grid bounds or sample count were invalid (`0 < w_min < w_max`, `n >= 2`).
    InvalidFrequencyGrid { w_min: f64, w_max: f64, n: usize },
    /// Feedback sign must be `-1.0` (negative feedback) or `+1.0` (positive feedback).
    InvalidFeedbackSign { sign: f64 },
    /// Feedback interconnection produced a zero/cancelling leading denominator (algebraic loop).
    AlgebraicLoop,
    /// A linear solve encountered a singular matrix.
    SingularMatrix,
    /// DC gain is undefined because the denominator vanishes at `s = 0`.
    NoDcGain,
    /// An intermediate or output calculation overflowed to a non-finite value.
    NumericalOverflow,
}

impl fmt::Display for LtiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyPolynomial => write!(f, "polynomial coefficients must not be empty"),
            Self::NonFiniteCoefficient => {
                write!(f, "all coefficients and parameters must be finite")
            }
            Self::ZeroLeadingDenominator => {
                write!(f, "leading denominator coefficient must be non-zero")
            }
            Self::ImproperTransferFunction {
                num_degree,
                den_degree,
            } => write!(
                f,
                "transfer function is improper: numerator degree {num_degree} > denominator degree {den_degree}"
            ),
            Self::DegreeExceeded { degree, max } => {
                write!(f, "order {degree} exceeds maximum supported order {max}")
            }
            Self::InvalidDimension { expected, got } => {
                write!(f, "invalid dimension: expected {expected}, got {got}")
            }
            Self::InvalidTimeStep { dt } => {
                write!(f, "time step dt={dt} must be finite and strictly positive")
            }
            Self::InvalidDuration { t_end } => {
                write!(
                    f,
                    "duration t_end={t_end} must be finite and yield at least one step"
                )
            }
            Self::InvalidFrequency { w } => {
                write!(
                    f,
                    "frequency w={w} rad/s must be finite and strictly positive"
                )
            }
            Self::InvalidFrequencyGrid { w_min, w_max, n } => write!(
                f,
                "invalid frequency grid ({w_min}, {w_max}, n={n}): require finite 0 < w_min < w_max and n >= 2"
            ),
            Self::InvalidFeedbackSign { sign } => {
                write!(
                    f,
                    "feedback sign {sign} must be -1.0 (negative) or +1.0 (positive)"
                )
            }
            Self::AlgebraicLoop => {
                write!(
                    f,
                    "feedback loop is improper or has an algebraic loop (zero leading denominator)"
                )
            }
            Self::SingularMatrix => write!(f, "singular matrix encountered during Padé solve"),
            Self::NoDcGain => write!(f, "DC gain is undefined (pole at s = 0)"),
            Self::NumericalOverflow => write!(f, "numerical overflow produced a non-finite result"),
        }
    }
}

impl std::error::Error for LtiError {}

/// Double-precision complex number for frequency-domain evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct C64 {
    pub re: f64,
    pub im: f64,
}

impl C64 {
    /// Construct `re + j * im`.
    #[inline]
    #[must_use]
    pub const fn new(re: f64, im: f64) -> Self {
        Self { re, im }
    }

    /// Construct a purely real complex number.
    #[inline]
    #[must_use]
    pub const fn from_real(re: f64) -> Self {
        Self { re, im: 0.0 }
    }

    /// Construct a purely imaginary complex number `j * im`.
    #[inline]
    #[must_use]
    pub const fn j(im: f64) -> Self {
        Self { re: 0.0, im }
    }

    /// Squared magnitude `re^2 + im^2`.
    #[inline]
    #[must_use]
    pub fn norm_sq(self) -> f64 {
        self.re * self.re + self.im * self.im
    }

    /// Overflow-safe magnitude `hypot(re, im)`.
    #[inline]
    #[must_use]
    pub fn abs(self) -> f64 {
        self.re.hypot(self.im)
    }

    /// Phase angle in radians in `(-pi, pi]`.
    #[inline]
    #[must_use]
    pub fn arg(self) -> f64 {
        self.im.atan2(self.re)
    }

    /// Complex conjugate `re - j * im`.
    #[inline]
    #[must_use]
    pub const fn conj(self) -> Self {
        Self {
            re: self.re,
            im: -self.im,
        }
    }

    /// Return `true` if both components are finite.
    #[inline]
    #[must_use]
    pub fn is_finite(self) -> bool {
        self.re.is_finite() && self.im.is_finite()
    }
}

impl Add for C64 {
    type Output = Self;
    #[inline]
    fn add(self, rhs: Self) -> Self {
        Self::new(self.re + rhs.re, self.im + rhs.im)
    }
}

impl Sub for C64 {
    type Output = Self;
    #[inline]
    fn sub(self, rhs: Self) -> Self {
        Self::new(self.re - rhs.re, self.im - rhs.im)
    }
}

impl Mul for C64 {
    type Output = Self;
    #[inline]
    fn mul(self, rhs: Self) -> Self {
        Self::new(
            self.re * rhs.re - self.im * rhs.im,
            self.re * rhs.im + self.im * rhs.re,
        )
    }
}

impl Div for C64 {
    type Output = Self;
    #[inline]
    fn div(self, rhs: Self) -> Self {
        // Smith's formula avoids intermediate overflow/underflow for large/tiny magnitudes.
        if rhs.re.abs() >= rhs.im.abs() {
            let r = rhs.im / rhs.re;
            let d = rhs.re + rhs.im * r;
            Self::new((self.re + self.im * r) / d, (self.im - self.re * r) / d)
        } else {
            let r = rhs.re / rhs.im;
            let d = rhs.im + rhs.re * r;
            Self::new((self.re * r + self.im) / d, (self.im * r - self.re) / d)
        }
    }
}

impl Neg for C64 {
    type Output = Self;
    #[inline]
    fn neg(self) -> Self {
        Self::new(-self.re, -self.im)
    }
}

/// Normalize `-0.0` to `0.0` for clean equality and formatting.
#[inline]
fn clean_zero(x: f64) -> f64 {
    if x == 0.0 { 0.0 } else { x }
}

/// Multiply two polynomials stored highest power first.
fn poly_mul(a: &[f64], b: &[f64]) -> Vec<f64> {
    if a.is_empty() || b.is_empty() {
        return Vec::new();
    }
    let mut out = vec![0.0; a.len() + b.len() - 1];
    for (i, &ai) in a.iter().enumerate() {
        for (j, &bj) in b.iter().enumerate() {
            out[i + j] += ai * bj;
        }
    }
    out
}

/// Compute `a + scale * b` for polynomials stored highest power first.
fn poly_add_scaled(a: &[f64], b: &[f64], scale: f64) -> Vec<f64> {
    let n = a.len().max(b.len());
    let mut out = vec![0.0; n];
    let a_off = n - a.len();
    let b_off = n - b.len();
    for (i, &ai) in a.iter().enumerate() {
        out[a_off + i] += ai;
    }
    for (i, &bi) in b.iter().enumerate() {
        out[b_off + i] += scale * bi;
    }
    out
}

/// Evaluate a real polynomial (highest power first) at a complex point using Horner's method.
fn eval_poly(coeffs: &[f64], s: C64) -> C64 {
    let mut acc = C64::default();
    for &c in coeffs {
        acc = acc * s + C64::from_real(c);
    }
    acc
}

/// Proper, monic-normalized SISO continuous-time transfer function `G(s) = N(s) / D(s)`.
///
/// Polynomial coefficients are stored **highest power of `s` first**.
#[derive(Debug, Clone, PartialEq)]
pub struct TransferFunction {
    /// Numerator coefficients (leading zeros stripped; `[0.0]` for the zero transfer function).
    pub num: Vec<f64>,
    /// Monic denominator coefficients (`den[0] == 1.0`).
    pub den: Vec<f64>,
}

impl TransferFunction {
    /// Construct and validate a proper transfer function `num(s) / den(s)`.
    ///
    /// Rejects empty slices, non-finite coefficients, zero leading denominator,
    /// improper systems (`deg(num) > deg(den)`), and orders above [`MAX_ORDER`].
    /// Leading zeros are stripped from `num` (keeping `[0.0]` for zero gain),
    /// and both polynomials are divided by `den[0]` so `den` is monic.
    pub fn new(num: Vec<f64>, den: Vec<f64>) -> Result<Self, LtiError> {
        if num.is_empty() || den.is_empty() {
            return Err(LtiError::EmptyPolynomial);
        }
        if !num.iter().all(|c| c.is_finite()) || !den.iter().all(|c| c.is_finite()) {
            return Err(LtiError::NonFiniteCoefficient);
        }
        if den[0] == 0.0 {
            return Err(LtiError::ZeroLeadingDenominator);
        }

        let first_nz = num.iter().position(|&c| c != 0.0);
        let stripped_num: Vec<f64> = match first_nz {
            Some(idx) => num[idx..].to_vec(),
            None => vec![0.0],
        };

        let den_degree = den.len() - 1;
        if den_degree > MAX_ORDER {
            return Err(LtiError::DegreeExceeded {
                degree: den_degree,
                max: MAX_ORDER,
            });
        }
        let num_degree = stripped_num.len() - 1;
        if num_degree > den_degree {
            return Err(LtiError::ImproperTransferFunction {
                num_degree,
                den_degree,
            });
        }

        let lead = den[0];
        let mut norm_num = Vec::with_capacity(stripped_num.len());
        for c in stripped_num {
            let v = clean_zero(c / lead);
            if !v.is_finite() {
                return Err(LtiError::NumericalOverflow);
            }
            norm_num.push(v);
        }

        let mut norm_den = Vec::with_capacity(den.len());
        norm_den.push(1.0);
        for &c in &den[1..] {
            let v = clean_zero(c / lead);
            if !v.is_finite() {
                return Err(LtiError::NumericalOverflow);
            }
            norm_den.push(v);
        }

        Ok(Self {
            num: norm_num,
            den: norm_den,
        })
    }

    /// Numerator coefficients (highest power first).
    #[inline]
    #[must_use]
    pub fn num(&self) -> &[f64] {
        &self.num
    }

    /// Monic denominator coefficients (highest power first).
    #[inline]
    #[must_use]
    pub fn den(&self) -> &[f64] {
        &self.den
    }

    /// System order (degree of denominator).
    #[inline]
    #[must_use]
    pub fn order(&self) -> usize {
        self.den.len().saturating_sub(1)
    }

    /// Numerator polynomial degree.
    #[inline]
    #[must_use]
    pub fn num_degree(&self) -> usize {
        self.num.len().saturating_sub(1)
    }

    /// Evaluate `G(s) = num(s) / den(s)` at complex frequency `s`.
    #[inline]
    #[must_use]
    pub fn eval(&self, s: C64) -> C64 {
        eval_poly(&self.num, s) / eval_poly(&self.den, s)
    }

    /// Return the DC gain `G(0) = num(0) / den(0)`.
    ///
    /// Returns [`LtiError::NoDcGain`] if the denominator vanishes at `s = 0`
    /// (for example, an integrator).
    pub fn dc_gain(&self) -> Result<f64, LtiError> {
        let Some(&n0) = self.num.last() else {
            return Err(LtiError::EmptyPolynomial);
        };
        let Some(&d0) = self.den.last() else {
            return Err(LtiError::EmptyPolynomial);
        };
        if !n0.is_finite() || !d0.is_finite() {
            return Err(LtiError::NonFiniteCoefficient);
        }
        if d0 == 0.0 {
            return Err(LtiError::NoDcGain);
        }
        let g = clean_zero(n0 / d0);
        if !g.is_finite() {
            return Err(LtiError::NumericalOverflow);
        }
        Ok(g)
    }

    /// Series (cascade) interconnection `self * other`.
    pub fn series(&self, other: &Self) -> Result<Self, LtiError> {
        let combined_order = self.order() + other.order();
        if combined_order > MAX_ORDER {
            return Err(LtiError::DegreeExceeded {
                degree: combined_order,
                max: MAX_ORDER,
            });
        }
        let num = poly_mul(&self.num, &other.num);
        let den = poly_mul(&self.den, &other.den);
        Self::new(num, den)
    }

    /// Parallel interconnection `self + other`.
    pub fn parallel(&self, other: &Self) -> Result<Self, LtiError> {
        let combined_order = self.order() + other.order();
        if combined_order > MAX_ORDER {
            return Err(LtiError::DegreeExceeded {
                degree: combined_order,
                max: MAX_ORDER,
            });
        }
        let t1 = poly_mul(&self.num, &other.den);
        let t2 = poly_mul(&other.num, &self.den);
        let num = poly_add_scaled(&t1, &t2, 1.0);
        let den = poly_mul(&self.den, &other.den);
        Self::new(num, den)
    }

    /// Closed-loop feedback interconnection with feedback path `h`.
    ///
    /// Sign convention matches the standard summing junction `e = r + sign * H * y`:
    /// - `sign == -1.0`: **negative feedback**, `T = G / (1 + G * H)`
    /// - `sign == +1.0`: **positive feedback**, `T = G / (1 - G * H)`
    ///
    /// Returns [`LtiError::InvalidFeedbackSign`] for any sign other than `-1.0` or `+1.0`,
    /// and [`LtiError::AlgebraicLoop`] if the direct-feedthrough terms cancel the
    /// leading denominator coefficient.
    pub fn feedback(&self, h: &Self, sign: f64) -> Result<Self, LtiError> {
        if !sign.is_finite() || (sign != -1.0 && sign != 1.0) {
            return Err(LtiError::InvalidFeedbackSign { sign });
        }
        let combined_order = self.order() + h.order();
        if combined_order > MAX_ORDER {
            return Err(LtiError::DegreeExceeded {
                degree: combined_order,
                max: MAX_ORDER,
            });
        }

        let num = poly_mul(&self.num, &h.den);
        let d_gh = poly_mul(&self.den, &h.den);
        let n_gh = poly_mul(&self.num, &h.num);

        // `D_cl = D_g * D_h - sign * N_g * N_h`:
        // sign = -1 -> D_g * D_h + N_g * N_h (negative feedback)
        // sign = +1 -> D_g * D_h - N_g * N_h (positive feedback)
        let den = poly_add_scaled(&d_gh, &n_gh, -sign);
        if den.is_empty() || !den.iter().all(|c| c.is_finite()) {
            return Err(LtiError::NumericalOverflow);
        }

        // Detect feedthrough cancellation (algebraic loop / improper closed loop).
        let lead_scale = if d_gh.len() == n_gh.len() {
            d_gh[0].abs().max(n_gh[0].abs())
        } else {
            d_gh.first().copied().unwrap_or(0.0).abs()
        };
        if den[0] == 0.0 || den[0].abs() <= ZERO_TOL * lead_scale {
            return Err(LtiError::AlgebraicLoop);
        }

        Self::new(num, den)
    }
}

/// SISO continuous-time state-space model `x' = A x + B u`, `y = C x + D u`.
///
/// `a` is dense row-major of length `n * n`; `b` and `c` have length `n`.
/// Static gains have `n == 0` with empty `a`, `b`, `c` and output `y = d * u`.
#[derive(Debug, Clone, PartialEq)]
pub struct StateSpace {
    pub n: usize,
    /// Dense row-major `n × n` state matrix `A`.
    pub a: Vec<f64>,
    /// Input column vector `B` of length `n`.
    pub b: Vec<f64>,
    /// Output row vector `C` of length `n`.
    pub c: Vec<f64>,
    /// Direct feedthrough scalar `D`.
    pub d: f64,
}

impl StateSpace {
    /// Construct and validate a continuous-time SISO state-space model.
    pub fn new(a: Vec<f64>, b: Vec<f64>, c: Vec<f64>, d: f64, n: usize) -> Result<Self, LtiError> {
        let ss = Self { n, a, b, c, d };
        ss.validate()?;
        Ok(ss)
    }

    /// Number of state variables.
    #[inline]
    #[must_use]
    pub fn order(&self) -> usize {
        self.n
    }

    fn validate(&self) -> Result<(), LtiError> {
        if self.n > MAX_ORDER {
            return Err(LtiError::DegreeExceeded {
                degree: self.n,
                max: MAX_ORDER,
            });
        }
        let expected_a = self.n * self.n;
        if self.a.len() != expected_a {
            return Err(LtiError::InvalidDimension {
                expected: expected_a,
                got: self.a.len(),
            });
        }
        if self.b.len() != self.n {
            return Err(LtiError::InvalidDimension {
                expected: self.n,
                got: self.b.len(),
            });
        }
        if self.c.len() != self.n {
            return Err(LtiError::InvalidDimension {
                expected: self.n,
                got: self.c.len(),
            });
        }
        if !self.a.iter().all(|v| v.is_finite())
            || !self.b.iter().all(|v| v.is_finite())
            || !self.c.iter().all(|v| v.is_finite())
            || !self.d.is_finite()
        {
            return Err(LtiError::NonFiniteCoefficient);
        }
        Ok(())
    }
}

/// Convert a validated [`TransferFunction`] to controllable canonical [`StateSpace`] form.
///
/// Handles static gains (`order() == 0`) with empty `a`, `b`, `c` and `d = num[0] / den[0]`.
#[must_use]
pub fn to_state_space(tf: &TransferFunction) -> StateSpace {
    let n = tf.order();
    let lead = tf.den.first().copied().unwrap_or(1.0);
    let safe_lead = if lead == 0.0 || !lead.is_finite() {
        1.0
    } else {
        lead
    };

    if n == 0 {
        let d = clean_zero(tf.num.first().copied().unwrap_or(0.0) / safe_lead);
        return StateSpace {
            n: 0,
            a: Vec::new(),
            b: Vec::new(),
            c: Vec::new(),
            d,
        };
    }

    // Pad numerator to length `n + 1` (highest power first).
    let mut num_pad = vec![0.0; n + 1];
    let offset = (n + 1).saturating_sub(tf.num.len());
    for (i, &v) in tf.num.iter().enumerate() {
        if offset + i <= n {
            num_pad[offset + i] = v / safe_lead;
        }
    }

    let d = clean_zero(num_pad[0]);
    let mut a = vec![0.0; n * n];
    for i in 0..(n - 1) {
        a[i * n + (i + 1)] = 1.0;
    }
    for j in 0..n {
        let aj = tf.den[n - j] / safe_lead;
        a[(n - 1) * n + j] = clean_zero(-aj);
    }

    let mut b = vec![0.0; n];
    b[n - 1] = 1.0;

    let mut c = vec![0.0; n];
    for j in 0..n {
        let aj = tf.den[n - j] / safe_lead;
        let bj = num_pad[n - j];
        c[j] = clean_zero(bj - d * aj);
    }

    StateSpace { n, a, b, c, d }
}

/// Discrete-time SISO state-space model `x[k+1] = A_d x[k] + B_d u[k]`, `y[k] = C x[k] + D u[k]`.
#[derive(Debug, Clone, PartialEq)]
pub struct DiscreteStateSpace {
    pub n: usize,
    /// Dense row-major `n × n` discrete state transition matrix `A_d`.
    pub ad: Vec<f64>,
    /// Discrete input column vector `B_d` of length `n`.
    pub bd: Vec<f64>,
    /// Output row vector `C` of length `n`.
    pub c: Vec<f64>,
    /// Direct feedthrough scalar `D`.
    pub d: f64,
    /// Sampling interval in seconds.
    pub dt: f64,
}

impl DiscreteStateSpace {
    /// Number of state variables.
    #[inline]
    #[must_use]
    pub fn order(&self) -> usize {
        self.n
    }

    fn validate(&self) -> Result<(), LtiError> {
        let expected_ad = self
            .n
            .checked_mul(self.n)
            .ok_or(LtiError::NumericalOverflow)?;
        if self.ad.len() != expected_ad {
            return Err(LtiError::InvalidDimension {
                expected: expected_ad,
                got: self.ad.len(),
            });
        }
        if self.bd.len() != self.n {
            return Err(LtiError::InvalidDimension {
                expected: self.n,
                got: self.bd.len(),
            });
        }
        if self.c.len() != self.n {
            return Err(LtiError::InvalidDimension {
                expected: self.n,
                got: self.c.len(),
            });
        }
        if !self.ad.iter().all(|v| v.is_finite())
            || !self.bd.iter().all(|v| v.is_finite())
            || !self.c.iter().all(|v| v.is_finite())
            || !self.d.is_finite()
        {
            return Err(LtiError::NonFiniteCoefficient);
        }
        Ok(())
    }

    /// Compute output `y[k]` and advance `state` in place to `x[k+1]` for input `u[k]`.
    pub fn step(&self, state: &mut [f64], u: f64) -> Result<f64, LtiError> {
        self.validate()?;
        if state.len() != self.n {
            return Err(LtiError::InvalidDimension {
                expected: self.n,
                got: state.len(),
            });
        }
        if !u.is_finite() || !state.iter().all(|v| v.is_finite()) {
            return Err(LtiError::NonFiniteCoefficient);
        }
        let mut y = self.d * u;
        for (ci, xi) in self.c.iter().zip(state.iter()) {
            y += ci * xi;
        }
        if !y.is_finite() {
            return Err(LtiError::NumericalOverflow);
        }

        let mut next = vec![0.0; self.n];
        for (i, next_i) in next.iter_mut().enumerate() {
            let row = &self.ad[i * self.n..(i + 1) * self.n];
            let mut acc = self.bd[i] * u;
            for (aij, xj) in row.iter().zip(state.iter()) {
                acc += aij * xj;
            }
            if !acc.is_finite() {
                return Err(LtiError::NumericalOverflow);
            }
            *next_i = acc;
        }
        state.copy_from_slice(&next);
        Ok(y)
    }
}

fn mat_identity(m: usize) -> Vec<f64> {
    let mut out = vec![0.0; m * m];
    for i in 0..m {
        out[i * m + i] = 1.0;
    }
    out
}

fn mat_mul(a: &[f64], b: &[f64], m: usize) -> Vec<f64> {
    let mut out = vec![0.0; m * m];
    for i in 0..m {
        for k in 0..m {
            let aik = a[i * m + k];
            if aik == 0.0 {
                continue;
            }
            let out_row = &mut out[i * m..(i + 1) * m];
            let b_row = &b[k * m..(k + 1) * m];
            for j in 0..m {
                out_row[j] += aik * b_row[j];
            }
        }
    }
    out
}

/// Matrix 1-norm (maximum absolute column sum) for a dense row-major `m × m` matrix.
fn mat_norm_1(a: &[f64], m: usize) -> f64 {
    let mut best = 0.0_f64;
    for j in 0..m {
        let mut col_sum = 0.0_f64;
        for i in 0..m {
            col_sum += a[i * m + j].abs();
        }
        if col_sum > best || col_sum.is_nan() {
            best = col_sum;
        }
    }
    best
}

/// Solve `D * X = N` for `m × m` matrices using Gaussian elimination with partial pivoting.
fn mat_solve(mut d: Vec<f64>, mut n: Vec<f64>, m: usize) -> Result<Vec<f64>, LtiError> {
    for k in 0..m {
        let mut pivot_row = k;
        let mut pivot_abs = d[k * m + k].abs();
        for i in (k + 1)..m {
            let v = d[i * m + k].abs();
            if v > pivot_abs {
                pivot_abs = v;
                pivot_row = i;
            }
        }
        if !pivot_abs.is_finite() || pivot_abs == 0.0 {
            return Err(LtiError::SingularMatrix);
        }
        if pivot_row != k {
            for j in k..m {
                d.swap(k * m + j, pivot_row * m + j);
            }
            for j in 0..m {
                n.swap(k * m + j, pivot_row * m + j);
            }
        }
        let piv = d[k * m + k];
        for i in (k + 1)..m {
            let factor = d[i * m + k] / piv;
            d[i * m + k] = 0.0;
            for j in (k + 1)..m {
                d[i * m + j] -= factor * d[k * m + j];
            }
            for j in 0..m {
                n[i * m + j] -= factor * n[k * m + j];
            }
        }
    }

    let mut x = vec![0.0; m * m];
    for col in 0..m {
        for i in (0..m).rev() {
            let mut sum = n[i * m + col];
            for j in (i + 1)..m {
                sum -= d[i * m + j] * x[j * m + col];
            }
            let val = sum / d[i * m + i];
            if !val.is_finite() {
                return Err(LtiError::NumericalOverflow);
            }
            x[i * m + col] = val;
        }
    }
    Ok(x)
}

/// Matrix exponential `exp(mat)` for an `m × m` dense row-major matrix via
/// scaling and squaring with the diagonal `[6/6]` Padé approximant.
fn expm_pade6(mat: &[f64], m: usize) -> Result<Vec<f64>, LtiError> {
    if m == 0 {
        return Ok(Vec::new());
    }
    let norm = mat_norm_1(mat, m);
    if !norm.is_finite() {
        return Err(LtiError::NumericalOverflow);
    }
    if norm == 0.0 {
        return Ok(mat_identity(m));
    }

    let mut s: u32 = 0;
    let mut scaled_norm = norm;
    while scaled_norm > PADE6_THETA {
        s += 1;
        if s > 1000 {
            return Err(LtiError::NumericalOverflow);
        }
        scaled_norm *= 0.5;
    }

    let scale = 0.5_f64.powi(s as i32);
    let a: Vec<f64> = mat.iter().map(|&v| v * scale).collect();
    let a2 = mat_mul(&a, &a, m);
    let a4 = mat_mul(&a2, &a2, m);
    let a6 = mat_mul(&a2, &a4, m);

    // Exact diagonal [6/6] Padé coefficients:
    // c_k = (12 - k)! * 6! / (12! * k! * (6 - k)!)
    const C0: f64 = 1.0;
    const C1: f64 = 0.5;
    const C2: f64 = 5.0 / 44.0;
    const C3: f64 = 1.0 / 66.0;
    const C4: f64 = 1.0 / 792.0;
    const C5: f64 = 1.0 / 15_840.0;
    const C6: f64 = 1.0 / 665_280.0;

    let ident = mat_identity(m);
    let mut u_inner = vec![0.0; m * m];
    let mut v = vec![0.0; m * m];
    for i in 0..(m * m) {
        u_inner[i] = C1 * ident[i] + C3 * a2[i] + C5 * a4[i];
        v[i] = C0 * ident[i] + C2 * a2[i] + C4 * a4[i] + C6 * a6[i];
    }
    let u = mat_mul(&a, &u_inner, m);

    let mut numer = vec![0.0; m * m];
    let mut denom = vec![0.0; m * m];
    for i in 0..(m * m) {
        numer[i] = v[i] + u[i];
        denom[i] = v[i] - u[i];
    }

    let mut r = mat_solve(denom, numer, m)?;
    for _ in 0..s {
        r = mat_mul(&r, &r, m);
        if !r.iter().all(|v| v.is_finite()) {
            return Err(LtiError::NumericalOverflow);
        }
    }
    Ok(r)
}

/// Discretize a continuous-time [`StateSpace`] model with zero-order hold (ZOH)
/// at sampling interval `dt` seconds via the matrix exponential of the augmented
/// matrix `[[A, B], [0, 0]] * dt` using scaling-and-squaring Padé(6).
pub fn c2d_zoh(ss: &StateSpace, dt: f64) -> Result<DiscreteStateSpace, LtiError> {
    ss.validate()?;
    if !dt.is_finite() || dt <= 0.0 {
        return Err(LtiError::InvalidTimeStep { dt });
    }

    let n = ss.n;
    if n == 0 {
        return Ok(DiscreteStateSpace {
            n: 0,
            ad: Vec::new(),
            bd: Vec::new(),
            c: Vec::new(),
            d: ss.d,
            dt,
        });
    }

    let m = n + 1;
    let mut aug = vec![0.0; m * m];
    for i in 0..n {
        for j in 0..n {
            let v = ss.a[i * n + j] * dt;
            if !v.is_finite() {
                return Err(LtiError::NumericalOverflow);
            }
            aug[i * m + j] = v;
        }
        let v = ss.b[i] * dt;
        if !v.is_finite() {
            return Err(LtiError::NumericalOverflow);
        }
        aug[i * m + n] = v;
    }

    let exp_aug = expm_pade6(&aug, m)?;
    let mut ad = vec![0.0; n * n];
    let mut bd = vec![0.0; n];
    for i in 0..n {
        for j in 0..n {
            ad[i * n + j] = exp_aug[i * m + j];
        }
        bd[i] = exp_aug[i * m + n];
    }

    Ok(DiscreteStateSpace {
        n,
        ad,
        bd,
        c: ss.c.clone(),
        d: ss.d,
        dt,
    })
}

/// Simulate the exact ZOH unit step response of `ss` from `t = 0` through `t_end`
/// at step size `dt`, returning `(times, values)` compatible with
/// [`crate::metrics::analyze_step_response`].
pub fn step_response(
    ss: &StateSpace,
    dt: f64,
    t_end: f64,
) -> Result<(Vec<f64>, Vec<f64>), LtiError> {
    let dss = c2d_zoh(ss, dt)?;
    if !t_end.is_finite() || t_end <= 0.0 {
        return Err(LtiError::InvalidDuration { t_end });
    }
    let ratio = t_end / dt;
    if !ratio.is_finite() || ratio > 1e7 {
        return Err(LtiError::NumericalOverflow);
    }
    let steps = (ratio + 1e-9).floor() as usize;
    if steps == 0 {
        return Err(LtiError::InvalidDuration { t_end });
    }

    let mut times = Vec::with_capacity(steps + 1);
    let mut values = Vec::with_capacity(steps + 1);
    let mut state = vec![0.0; dss.n];

    for k in 0..=steps {
        let t = (k as f64) * dt;
        let y = if k < steps {
            dss.step(&mut state, 1.0)?
        } else {
            let mut acc = dss.d;
            for (ci, xi) in dss.c.iter().zip(state.iter()) {
                acc += ci * xi;
            }
            if !acc.is_finite() {
                return Err(LtiError::NumericalOverflow);
            }
            acc
        };
        times.push(t);
        values.push(y);
    }

    Ok((times, values))
}

/// A single Bode frequency-response sample.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BodePoint {
    /// Angular frequency in rad/s.
    pub w: f64,
    /// Magnitude `20 * log10(|G(jω)|)` in dB (`-inf` when `|G(jω)| == 0`).
    pub mag_db: f64,
    /// Unwrapped phase in degrees.
    pub phase_deg: f64,
}

/// Unwrap `raw` radians continuously relative to `prev` radians in O(1).
#[inline]
fn unwrap_rad(prev: f64, raw: f64) -> f64 {
    let mut delta = raw - prev;
    delta -= (delta / (2.0 * PI)).round() * (2.0 * PI);
    prev + delta
}

/// Compute the Bode magnitude (dB) and unwrapped phase (degrees) over `freqs_rad`.
///
/// Every frequency must be finite and strictly positive. When `|G(jω)| == 0`,
/// `mag_db` is `f64::NEG_INFINITY` and the phase holds its previous unwrapped
/// value (or `0.0` if at the first sample) to avoid `NaN`.
pub fn bode(tf: &TransferFunction, freqs_rad: &[f64]) -> Result<Vec<BodePoint>, LtiError> {
    let mut out = Vec::with_capacity(freqs_rad.len());
    let mut prev_phase: Option<f64> = None;

    for &w in freqs_rad {
        if !w.is_finite() || w <= 0.0 {
            return Err(LtiError::InvalidFrequency { w });
        }
        let g = tf.eval(C64::j(w));
        let mag = g.abs();
        let mag_db = if mag == 0.0 {
            f64::NEG_INFINITY
        } else {
            20.0 * mag.log10()
        };

        let raw_phase = g.arg();
        let unwrapped = if mag == 0.0 || !raw_phase.is_finite() {
            prev_phase.unwrap_or(0.0)
        } else if let Some(prev) = prev_phase {
            unwrap_rad(prev, raw_phase)
        } else {
            raw_phase
        };
        prev_phase = Some(unwrapped);

        out.push(BodePoint {
            w,
            mag_db,
            phase_deg: unwrapped.to_degrees(),
        });
    }

    Ok(out)
}

/// Gain and phase stability margins for an open-loop transfer function.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Margins {
    /// Gain margin in dB (`-20 * log10(|G(jω_pc)|)`), if a phase crossover exists.
    pub gain_margin_db: Option<f64>,
    /// Phase margin in degrees (`180 + phase_deg(ω_gc)`), if a gain crossover exists.
    pub phase_margin_deg: Option<f64>,
    /// Gain crossover frequency (rad/s) where `|G(jω_gc)| = 1`.
    pub w_gc: Option<f64>,
    /// Phase crossover frequency (rad/s) where unwrapped phase crosses `-180°`.
    pub w_pc: Option<f64>,
}

/// Factor out trailing exact zeros (roots at `s = 0`) from a polynomial.
fn strip_origin_factor(poly: &[f64]) -> (&[f64], usize) {
    let mut end = poly.len();
    let mut count = 0;
    while end > 1 && poly[end - 1] == 0.0 {
        end -= 1;
        count += 1;
    }
    (&poly[..end], count)
}

/// Estimate the smallest positive frequency scale where higher-order terms of `p(jω)`
/// begin competing with the non-zero constant term.
fn min_freq_scale(poly: &[f64]) -> Option<f64> {
    let c0 = poly.last().copied()?.abs();
    if c0 == 0.0 {
        return None;
    }
    let deg = poly.len() - 1;
    let mut best = f64::INFINITY;
    for (idx, &coeff) in poly.iter().enumerate() {
        let power = deg - idx;
        if power == 0 || coeff == 0.0 {
            continue;
        }
        let scale = (c0 / coeff.abs()).powf(1.0 / (power as f64));
        if scale.is_finite() && scale > 0.0 && scale < best {
            best = scale;
        }
    }
    if best.is_finite() { Some(best) } else { None }
}

/// Helper holding origin-factored polynomials for continuous, integrator-aware phase tracking.
struct PhaseTracker<'a> {
    num_rem: &'a [f64],
    den_rem: &'a [f64],
    net_origin_order: i32,
}

impl<'a> PhaseTracker<'a> {
    fn new(tf: &'a TransferFunction) -> Self {
        let (num_rem, z0) = strip_origin_factor(&tf.num);
        let (den_rem, p0) = strip_origin_factor(&tf.den);
        Self {
            num_rem,
            den_rem,
            net_origin_order: (z0 as i32) - (p0 as i32),
        }
    }

    fn init_state(&self, w_min: f64) -> (f64, f64, f64) {
        let num_c0 = self.num_rem.last().copied().unwrap_or(1.0);
        let den_c0 = self.den_rem.last().copied().unwrap_or(1.0);
        let mut p_num = if num_c0 < 0.0 { -PI } else { 0.0 };
        let mut p_den = if den_c0 < 0.0 { -PI } else { 0.0 };

        let s_num = min_freq_scale(self.num_rem);
        let s_den = min_freq_scale(self.den_rem);
        let ref_scale = match (s_num, s_den) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };

        if let Some(scale) = ref_scale {
            let w_anchor = (scale * 1e-4).min(w_min);
            if w_anchor > 0.0 && w_anchor < w_min {
                let ramp = 128_usize;
                let log_a = w_anchor.ln();
                let log_b = w_min.ln();
                for i in 0..=ramp {
                    let w = if i == ramp {
                        w_min
                    } else {
                        (log_a + (log_b - log_a) * (i as f64) / (ramp as f64)).exp()
                    };
                    let (_, pn, pd) = self.eval_with_state(w, p_num, p_den);
                    p_num = pn;
                    p_den = pd;
                }
                return (self.total_phase_deg(p_num, p_den), p_num, p_den);
            }
        }

        let (_, pn, pd) = self.eval_with_state(w_min, p_num, p_den);
        (self.total_phase_deg(pn, pd), pn, pd)
    }

    #[inline]
    fn total_phase_deg(&self, p_num: f64, p_den: f64) -> f64 {
        let total_rad = (self.net_origin_order as f64) * (0.5 * PI) + p_num - p_den;
        total_rad.to_degrees()
    }

    fn eval_with_state(&self, w: f64, prev_num: f64, prev_den: f64) -> (f64, f64, f64) {
        let s = C64::j(w);
        let nv = eval_poly(self.num_rem, s);
        let dv = eval_poly(self.den_rem, s);
        let p_num = if nv.abs() == 0.0 {
            prev_num
        } else {
            unwrap_rad(prev_num, nv.arg())
        };
        let p_den = if dv.abs() == 0.0 {
            prev_den
        } else {
            unwrap_rad(prev_den, dv.arg())
        };
        (self.total_phase_deg(p_num, p_den), p_num, p_den)
    }
}

/// Compute open-loop gain and phase stability margins over `[w_min, w_max]` (rad/s)
/// using a log-spaced grid of `n` points with bisection refinement in `log(w)`.
///
/// Integrator/differentiator factors at `s = 0` are factored out analytically so
/// phase starts on the exact branch (for example, `-90°` per integrator at low `ω`).
/// When multiple crossovers occur, the crossover yielding the smallest margin
/// (most critical) is returned.
pub fn stability_margins(
    tf_open_loop: &TransferFunction,
    w_min: f64,
    w_max: f64,
    n: usize,
) -> Result<Margins, LtiError> {
    if !w_min.is_finite() || !w_max.is_finite() || w_min <= 0.0 || w_max <= w_min || n < 2 {
        return Err(LtiError::InvalidFrequencyGrid { w_min, w_max, n });
    }

    let tracker = PhaseTracker::new(tf_open_loop);
    let log_min = w_min.ln();
    let log_max = w_max.ln();
    let denom_steps = (n - 1) as f64;

    let mut best_gc: Option<(f64, f64)> = None; // (phase_margin_deg, w_gc)
    let mut best_pc: Option<(f64, f64)> = None; // (gain_margin_db, w_pc)

    let mut record_gc = |w_gc: f64, phase_deg: f64| {
        let pm = 180.0 + phase_deg;
        if pm.is_finite() && best_gc.is_none_or(|(prev_pm, _)| pm < prev_pm) {
            best_gc = Some((pm, w_gc));
        }
    };
    let mut record_pc = |w_pc: f64| {
        let mag = tf_open_loop.eval(C64::j(w_pc)).abs();
        if mag.is_nan() {
            return;
        }
        let gm = if mag == 0.0 {
            f64::INFINITY
        } else {
            -20.0 * mag.log10()
        };
        if best_pc.is_none_or(|(prev_gm, _)| gm < prev_gm) {
            best_pc = Some((gm, w_pc));
        }
    };

    let (mut prev_phase, mut prev_pn, mut prev_pd) = tracker.init_state(w_min);
    let mut prev_w = w_min;
    let mut prev_g = tf_open_loop.eval(C64::j(prev_w)).abs() - 1.0;

    if prev_g == 0.0 {
        record_gc(prev_w, prev_phase);
    }

    for i in 1..n {
        let w = if i == n - 1 {
            w_max
        } else {
            (log_min + (log_max - log_min) * (i as f64) / denom_steps).exp()
        };
        let g = tf_open_loop.eval(C64::j(w)).abs() - 1.0;
        let (phase, pn, pd) = tracker.eval_with_state(w, prev_pn, prev_pd);

        // Gain crossover: |G(jω)| - 1 crosses 0.
        if g == 0.0 {
            record_gc(w, phase);
        } else if prev_g.is_finite()
            && g.is_finite()
            && ((prev_g < 0.0 && g > 0.0) || (prev_g > 0.0 && g < 0.0))
        {
            let mut lo = prev_w.ln();
            let mut hi = w.ln();
            let mut f_lo = prev_g;
            for _ in 0..80 {
                let mid = 0.5 * (lo + hi);
                let f_mid = tf_open_loop.eval(C64::j(mid.exp())).abs() - 1.0;
                if f_mid == 0.0 {
                    lo = mid;
                    hi = mid;
                    break;
                }
                if (f_lo < 0.0 && f_mid < 0.0) || (f_lo > 0.0 && f_mid > 0.0) {
                    lo = mid;
                    f_lo = f_mid;
                } else {
                    hi = mid;
                }
            }
            let w_gc = (0.5 * (lo + hi)).exp();
            let (pm_phase, _, _) = tracker.eval_with_state(w_gc, prev_pn, prev_pd);
            record_gc(w_gc, pm_phase);
        }

        // Phase crossover: unwrapped phase crosses -180 deg.
        let prev_fp = prev_phase + 180.0;
        let fp = phase + 180.0;
        if fp == 0.0 && prev_fp != 0.0 {
            record_pc(w);
        } else if prev_fp.is_finite()
            && fp.is_finite()
            && ((prev_fp < 0.0 && fp > 0.0) || (prev_fp > 0.0 && fp < 0.0))
        {
            let mut lo = prev_w.ln();
            let mut hi = w.ln();
            let mut f_lo = prev_fp;
            let mut pn_lo = prev_pn;
            let mut pd_lo = prev_pd;
            for _ in 0..80 {
                let mid = 0.5 * (lo + hi);
                let (p_mid, pn_mid, pd_mid) = tracker.eval_with_state(mid.exp(), pn_lo, pd_lo);
                let f_mid = p_mid + 180.0;
                if f_mid == 0.0 {
                    lo = mid;
                    hi = mid;
                    break;
                }
                if (f_lo < 0.0 && f_mid < 0.0) || (f_lo > 0.0 && f_mid > 0.0) {
                    lo = mid;
                    f_lo = f_mid;
                    pn_lo = pn_mid;
                    pd_lo = pd_mid;
                } else {
                    hi = mid;
                }
            }
            let w_pc = (0.5 * (lo + hi)).exp();
            record_pc(w_pc);
        }

        prev_w = w;
        prev_g = g;
        prev_phase = phase;
        prev_pn = pn;
        prev_pd = pd;
    }

    Ok(Margins {
        gain_margin_db: best_pc.map(|(gm, _)| gm),
        phase_margin_deg: best_gc.map(|(pm, _)| pm),
        w_gc: best_gc.map(|(_, w)| w),
        w_pc: best_pc.map(|(_, w)| w),
    })
}

/// Result of Routh–Hurwitz stability analysis on a characteristic polynomial.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RouthReport {
    /// Number of roots strictly in the open right-half plane (`Re(s) > 0`).
    pub rhp_roots: usize,
    /// `true` if the polynomial has roots at `s = 0` or encountered a zero row
    /// (indicating symmetric / imaginary-axis root pairs).
    pub marginal: bool,
}

enum RouthAttempt {
    Exact(RouthReport),
    NeedsEpsilon,
}

/// Run the Routh table builder on a monic polynomial with non-zero constant term.
///
/// When `allow_epsilon` is `false`, returns [`RouthAttempt::NeedsEpsilon`] on a
/// non-zero row with a zero leading entry so the caller can try the reciprocal
/// polynomial first without introducing epsilon perturbation.
fn run_routh_table(poly: &[f64], allow_epsilon: bool) -> RouthAttempt {
    let n = poly.len() - 1;
    let mut rows: Vec<Vec<f64>> = Vec::with_capacity(n + 1);
    let mut saw_zero_row = false;

    // Row 0 corresponds to degree n, row 1 to degree n - 1.
    let mut r0: Vec<f64> = poly.iter().step_by(2).copied().collect();
    let mut r1: Vec<f64> = poly.iter().skip(1).step_by(2).copied().collect();

    let norm_row = |row: &mut [f64]| -> f64 {
        let max_abs = row.iter().fold(0.0_f64, |m, &v| m.max(v.abs()));
        if max_abs > 0.0 {
            for v in row.iter_mut() {
                *v /= max_abs;
            }
        }
        max_abs
    };

    norm_row(&mut r0);
    let r1_max = norm_row(&mut r1);
    rows.push(r0);

    // If degree >= 1 and row 1 is all zeros (e.g. s^4 + 2s^2 + 1), derive from r0.
    if r1_max <= ZERO_TOL {
        saw_zero_row = true;
        let deg_prev = n;
        let prev = &rows[0];
        let cols = (deg_prev - 1) / 2 + 1;
        let mut aux = vec![0.0; cols];
        for (j, slot) in aux.iter_mut().enumerate() {
            let p = deg_prev - 2 * j;
            if p >= 1 && j < prev.len() {
                *slot = prev[j] * (p as f64);
            }
        }
        norm_row(&mut aux);
        rows.push(aux);
    } else {
        rows.push(r1);
    }

    const EPS: f64 = 1e-6;

    for r in 2..=n {
        let deg = n - r;
        let cols = deg / 2 + 1;
        let mut b0 = rows[r - 1][0];
        if b0.abs() <= ZERO_TOL {
            if !allow_epsilon {
                return RouthAttempt::NeedsEpsilon;
            }
            b0 = EPS;
            rows[r - 1][0] = EPS;
        }

        let row_a = &rows[r - 2];
        let row_b = &rows[r - 1];
        let a0 = row_a[0];
        let mut curr = vec![0.0; cols];
        for (j, slot) in curr.iter_mut().enumerate() {
            let a_next = row_a.get(j + 1).copied().unwrap_or(0.0);
            let b_next = row_b.get(j + 1).copied().unwrap_or(0.0);
            *slot = (b0 * a_next - a0 * b_next) / b0;
        }

        let curr_max = curr.iter().fold(0.0_f64, |m, &v| m.max(v.abs()));
        if curr_max <= ZERO_TOL {
            saw_zero_row = true;
            let deg_prev = deg + 1;
            let mut aux = vec![0.0; cols];
            for (j, slot) in aux.iter_mut().enumerate() {
                let p = deg_prev - 2 * j;
                if p >= 1 && j < row_b.len() {
                    *slot = row_b[j] * (p as f64);
                }
            }
            norm_row(&mut aux);
            rows.push(aux);
        } else {
            norm_row(&mut curr);
            rows.push(curr);
        }
    }

    let mut sign_changes = 0usize;
    let mut prev_sign = rows[0][0].signum();
    for row in &rows[1..] {
        let val = row[0];
        if val == 0.0 {
            continue;
        }
        let s = val.signum();
        if s != prev_sign {
            sign_changes += 1;
            prev_sign = s;
        }
    }

    RouthAttempt::Exact(RouthReport {
        rhp_roots: sign_changes,
        marginal: saw_zero_row,
    })
}

/// Perform Routh–Hurwitz stability analysis on polynomial `den` (highest power first).
///
/// Handles:
/// - Exact roots at `s = 0` (factored out and flagged `marginal: true`).
/// - Zero-row auxiliary polynomial differentiation (flags `marginal: true`).
/// - Epsilon-row singularities (tries the exact reciprocal polynomial `s^n p(1/s)`
///   first so zero rows are never obscured by epsilon perturbation, falling back
///   to an epsilon pivot if both forms hit an epsilon row).
pub fn routh_hurwitz(den: &[f64]) -> Result<RouthReport, LtiError> {
    if den.is_empty() {
        return Err(LtiError::EmptyPolynomial);
    }
    if !den.iter().all(|c| c.is_finite()) {
        return Err(LtiError::NonFiniteCoefficient);
    }
    if den[0] == 0.0 {
        return Err(LtiError::ZeroLeadingDenominator);
    }
    let degree = den.len() - 1;
    if degree > MAX_ORDER {
        return Err(LtiError::DegreeExceeded {
            degree,
            max: MAX_ORDER,
        });
    }

    let (stripped, origin_zeros) = strip_origin_factor(den);
    let has_origin_root = origin_zeros > 0;

    if stripped.len() == 1 {
        return Ok(RouthReport {
            rhp_roots: 0,
            marginal: has_origin_root,
        });
    }

    // Normalize so leading coefficient is +1.0 (does not alter roots).
    let lead = stripped[0];
    let mut poly = Vec::with_capacity(stripped.len());
    poly.push(1.0);
    for &c in &stripped[1..] {
        let v = c / lead;
        if !v.is_finite() {
            return Err(LtiError::NumericalOverflow);
        }
        poly.push(v);
    }

    let mut report = match run_routh_table(&poly, false) {
        RouthAttempt::Exact(r) => r,
        RouthAttempt::NeedsEpsilon => {
            // Try reciprocal polynomial s^n p(1/s), which preserves Re(s) sign
            // and exact jω symmetry without epsilon perturbation.
            let rev_lead = *poly.last().unwrap_or(&1.0);
            let mut rev = Vec::with_capacity(poly.len());
            rev.push(1.0);
            for &c in poly.iter().rev().skip(1) {
                let v = c / rev_lead;
                if !v.is_finite() {
                    return Err(LtiError::NumericalOverflow);
                }
                rev.push(v);
            }
            match run_routh_table(&rev, false) {
                RouthAttempt::Exact(r) => r,
                RouthAttempt::NeedsEpsilon => match run_routh_table(&poly, true) {
                    RouthAttempt::Exact(r) => r,
                    RouthAttempt::NeedsEpsilon => return Err(LtiError::NumericalOverflow),
                },
            }
        }
    };

    if has_origin_root {
        report.marginal = true;
    }
    Ok(report)
}
