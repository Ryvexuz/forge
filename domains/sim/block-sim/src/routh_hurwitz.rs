//! Routh-Hurwitz stability criterion for continuous-time polynomials.
//!
//! Evaluates the stability of a real continuous-time characteristic polynomial
//!
//! ```text
//! P(s) = a_n s^n + a_{n-1} s^{n-1} + ... + a_1 s + a_0
//! ```
//!
//! with coefficients given in descending powers of `s` (`coeffs[0] = a_n`, ...,
//! `coeffs[n] = a_0`).
//!
//! # Features
//! - Builds the full `(n + 1)`-row Routh array ([`routh_table`]).
//! - Normalises negative leading coefficients by multiplying the polynomial by `-1`.
//! - Handles singular zero first-column elements (non-zero row) via formal
//!   Laurent-series epsilon substitution in the `ε → 0⁺` limit (cross-checked by
//!   reciprocal reversal when `ε → 0⁺` and `ε → 0⁻` differ due to `±jω` roots).
//! - Handles all-zero rows by differentiating the preceding auxiliary polynomial
//!   and counts pure imaginary (`±jω`) root pairs.
//! - Detects roots at the origin (`a_0 == 0`).
//! - Provides a convenience Hurwitz stability predicate ([`is_hurwitz_stable`])
//!   and closed-loop critical gain / crossover frequency search ([`critical_gain`]).
//!
//! This module is pure `std`, deterministic across platforms, contains no `unsafe`
//! code, and fails closed on invalid or non-finite inputs.

use std::fmt;

/// Relative tolerance for detecting cancellation zeros in derived Routh rows.
const ZERO_TOL_REL: f64 = 1e-12;

/// Relative scale factor for epsilon substitution when a non-zero row has a zero
/// leading entry.
const EPSILON_REL: f64 = 1e-9;

/// Maximum gain searched by [`critical_gain`].
const CRITICAL_GAIN_MAX: f64 = 1e9;

/// Errors returned by Routh-Hurwitz analysis functions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RouthError {
    /// The input coefficient slice was empty.
    Empty,
    /// A coefficient or intermediate table value was `NaN` or infinite.
    NonFinite,
    /// The leading (highest-degree) coefficient was zero while other coefficients
    /// were non-zero.
    LeadingZero,
    /// All polynomial coefficients were zero.
    ZeroPolynomial,
}

impl fmt::Display for RouthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "polynomial coefficient slice is empty"),
            Self::NonFinite => write!(f, "non-finite polynomial coefficient or intermediate value"),
            Self::LeadingZero => write!(f, "leading polynomial coefficient is zero"),
            Self::ZeroPolynomial => write!(f, "all polynomial coefficients are zero"),
        }
    }
}

impl std::error::Error for RouthError {}

/// The `(n + 1)`-row Routh array produced for a degree-`n` polynomial.
///
/// Row `r` corresponds to power `s^{n - r}` and has `(n - r) / 2 + 1` entries.
#[derive(Debug, Clone, PartialEq)]
pub struct RouthTable {
    /// Rows of the Routh array from `s^n` (index `0`) down to `s^0` (index `n`).
    pub rows: Vec<Vec<f64>>,
}

/// Stability classification of a continuous-time polynomial.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Stability {
    /// All roots lie strictly in the open left-half plane (`Re(s) < 0`).
    Stable,
    /// At least one root lies strictly in the open right-half plane (`Re(s) > 0`).
    Unstable {
        /// Number of open right-half-plane roots counted from first-column sign changes.
        rhp_roots: usize,
    },
    /// No roots lie in the open right-half plane, and at least one root lies on the
    /// imaginary axis (`s = 0` or `s = ±jω` pairs).
    MarginallyStable {
        /// Number of non-zero pure imaginary root pairs `±jω` (`ω > 0`).
        jw_root_pairs: usize,
    },
}

/// Full result of Routh-Hurwitz stability analysis.
#[derive(Debug, Clone, PartialEq)]
pub struct RouthReport {
    /// Constructed `(n + 1)`-row Routh array.
    pub table: RouthTable,
    /// Number of sign changes in the first column of [`Self::table`].
    pub sign_changes: usize,
    /// Overall stability classification.
    pub stability: Stability,
    /// `true` if a zero first-column element (in a non-zero row) was replaced by `ε`.
    pub used_epsilon: bool,
    /// `true` if an all-zero row was replaced by the derivative of the auxiliary polynomial.
    pub used_aux_poly: bool,
}

/// Internal result carrying the index of the first auxiliary-polynomial row when one occurred.
struct RouthInternal {
    report: RouthReport,
    first_aux_row: Option<usize>,
}

/// Validate a polynomial coefficient slice in descending powers of `s`.
fn validate_poly(coeffs: &[f64]) -> Result<(), RouthError> {
    if coeffs.is_empty() {
        return Err(RouthError::Empty);
    }
    if !coeffs.iter().all(|c| c.is_finite()) {
        return Err(RouthError::NonFinite);
    }
    if coeffs.iter().all(|&c| c == 0.0) {
        return Err(RouthError::ZeroPolynomial);
    }
    if coeffs[0] == 0.0 {
        return Err(RouthError::LeadingZero);
    }
    Ok(())
}

/// Canonicalise `-0.0` to `+0.0`.
#[inline]
fn clean_zero(v: f64) -> f64 {
    if v == 0.0 { 0.0 } else { v }
}

/// Differentiate the auxiliary polynomial represented by `prev_row` (degree `deg_prev`)
/// to produce the replacement row of length `cols`.
fn differentiate_aux_row(
    prev_row: &[f64],
    deg_prev: usize,
    cols: usize,
) -> Result<Vec<f64>, RouthError> {
    let mut deriv = Vec::with_capacity(cols);
    for j in 0..cols {
        let p = deg_prev - 2 * j;
        let coeff = prev_row.get(j).copied().unwrap_or(0.0);
        let val = clean_zero(coeff * (p as f64));
        if !val.is_finite() {
            return Err(RouthError::NonFinite);
        }
        deriv.push(val);
    }
    Ok(deriv)
}

/// Truncated formal Laurent series in an infinitesimal `ε`:
///
/// `ε^{exp} * (coeffs[0] + coeffs[1] * ε + ... + coeffs[m - 1] * ε^{m - 1})`.
///
/// Invariants:
/// - Exact zero is represented by `coeffs.is_empty()` and `exp == 0`.
/// - Any non-zero value has `coeffs[0] != 0.0` and all entries finite.
#[derive(Debug, Clone)]
struct Laurent {
    exp: i32,
    coeffs: Vec<f64>,
}

impl Laurent {
    fn zero() -> Self {
        Self {
            exp: 0,
            coeffs: Vec::new(),
        }
    }

    fn from_const(v: f64) -> Self {
        if v == 0.0 {
            Self::zero()
        } else {
            Self {
                exp: 0,
                coeffs: vec![clean_zero(v)],
            }
        }
    }

    fn scaled_eps(scale: f64, exp: i32) -> Self {
        debug_assert!(scale.is_finite() && scale > 0.0);
        Self {
            exp,
            coeffs: vec![scale],
        }
    }

    #[inline]
    fn is_zero(&self) -> bool {
        self.coeffs.is_empty()
    }

    /// Sign in the limit `ε → 0⁺` (`-1.0`, `0.0`, or `+1.0`).
    fn leading_sign_pos(&self) -> f64 {
        if self.coeffs.is_empty() {
            0.0
        } else {
            self.coeffs[0].signum()
        }
    }

    /// Sign in the limit `ε → 0⁻` (`-1.0`, `0.0`, or `+1.0`).
    fn leading_sign_neg(&self) -> f64 {
        if self.coeffs.is_empty() {
            0.0
        } else if self.exp.rem_euclid(2) != 0 {
            -self.coeffs[0].signum()
        } else {
            self.coeffs[0].signum()
        }
    }

    fn normalize(&mut self, max_terms: usize) -> Result<(), RouthError> {
        if !self.coeffs.iter().all(|c| c.is_finite()) {
            return Err(RouthError::NonFinite);
        }
        let Some(first_nz) = self.coeffs.iter().position(|&c| c != 0.0) else {
            self.exp = 0;
            self.coeffs.clear();
            return Ok(());
        };
        if first_nz > 0 {
            self.exp = self
                .exp
                .checked_add(first_nz as i32)
                .ok_or(RouthError::NonFinite)?;
            self.coeffs.drain(0..first_nz);
        }
        if self.coeffs.len() > max_terms {
            self.coeffs.truncate(max_terms);
        }
        while self.coeffs.last() == Some(&0.0) {
            self.coeffs.pop();
        }
        for c in &mut self.coeffs {
            *c = clean_zero(*c);
        }
        Ok(())
    }

    fn scale_by(&self, factor: f64) -> Result<Self, RouthError> {
        if self.is_zero() || factor == 0.0 {
            return Ok(Self::zero());
        }
        let mut coeffs = Vec::with_capacity(self.coeffs.len());
        for &c in &self.coeffs {
            let v = clean_zero(c * factor);
            if !v.is_finite() {
                return Err(RouthError::NonFinite);
            }
            coeffs.push(v);
        }
        let mut out = Self {
            exp: self.exp,
            coeffs,
        };
        out.normalize(out.coeffs.len().max(1))?;
        Ok(out)
    }

    fn sub(&self, rhs: &Self, max_terms: usize) -> Result<Self, RouthError> {
        if rhs.is_zero() {
            let mut out = self.clone();
            out.normalize(max_terms)?;
            return Ok(out);
        }
        if self.is_zero() {
            return rhs.scale_by(-1.0);
        }

        let diff_exp = (rhs.exp as i64) - (self.exp as i64);
        if diff_exp >= max_terms as i64 {
            let mut out = self.clone();
            out.normalize(max_terms)?;
            return Ok(out);
        }
        if -diff_exp >= max_terms as i64 {
            let mut out = rhs.scale_by(-1.0)?;
            out.normalize(max_terms)?;
            return Ok(out);
        }

        let min_exp = self.exp.min(rhs.exp);
        let off_a = (self.exp - min_exp) as usize;
        let off_b = (rhs.exp - min_exp) as usize;
        let span = (off_a + self.coeffs.len()).max(off_b + rhs.coeffs.len());

        let mut coeffs = Vec::with_capacity(span);
        for k in 0..span {
            let va = if k >= off_a {
                self.coeffs.get(k - off_a).copied().unwrap_or(0.0)
            } else {
                0.0
            };
            let vb = if k >= off_b {
                rhs.coeffs.get(k - off_b).copied().unwrap_or(0.0)
            } else {
                0.0
            };
            let d = va - vb;
            if !d.is_finite() {
                return Err(RouthError::NonFinite);
            }
            let scale = va.abs().max(vb.abs());
            let val = if d.abs() <= ZERO_TOL_REL * scale {
                0.0
            } else {
                clean_zero(d)
            };
            coeffs.push(val);
        }

        let mut out = Self {
            exp: min_exp,
            coeffs,
        };
        out.normalize(max_terms)?;
        Ok(out)
    }

    fn mul(&self, rhs: &Self, max_terms: usize) -> Result<Self, RouthError> {
        if self.is_zero() || rhs.is_zero() {
            return Ok(Self::zero());
        }
        let exp = self.exp.checked_add(rhs.exp).ok_or(RouthError::NonFinite)?;
        let len = (self.coeffs.len() + rhs.coeffs.len() - 1).min(max_terms);
        let mut coeffs = Vec::with_capacity(len);
        for k in 0..len {
            let i_start = k.saturating_sub(rhs.coeffs.len() - 1);
            let i_end = k.min(self.coeffs.len() - 1);
            let mut sum = 0.0_f64;
            let mut scale = 0.0_f64;
            let mut overflowed = false;
            for i in i_start..=i_end {
                let term = self.coeffs[i] * rhs.coeffs[k - i];
                if !term.is_finite() {
                    if k == 0 {
                        return Err(RouthError::NonFinite);
                    }
                    overflowed = true;
                    break;
                }
                scale = scale.max(term.abs());
                sum += term;
                if !sum.is_finite() {
                    if k == 0 {
                        return Err(RouthError::NonFinite);
                    }
                    overflowed = true;
                    break;
                }
            }
            if overflowed {
                break;
            }
            let val = if sum.abs() <= ZERO_TOL_REL * scale {
                0.0
            } else {
                clean_zero(sum)
            };
            coeffs.push(val);
        }
        let mut out = Self { exp, coeffs };
        out.normalize(max_terms)?;
        Ok(out)
    }

    fn div(&self, rhs: &Self, max_terms: usize) -> Result<Self, RouthError> {
        debug_assert!(!rhs.is_zero());
        if self.is_zero() {
            return Ok(Self::zero());
        }
        let exp = self.exp.checked_sub(rhs.exp).ok_or(RouthError::NonFinite)?;
        let b0 = rhs.coeffs[0];
        let mut q: Vec<f64> = Vec::with_capacity(max_terms);
        for k in 0..max_terms {
            let a_k = self.coeffs.get(k).copied().unwrap_or(0.0);
            let mut num = a_k;
            let mut scale = a_k.abs();
            let mut overflowed = false;
            let j_limit = rhs.coeffs.len().min(k + 1);
            for j in 1..j_limit {
                let term = q[k - j] * rhs.coeffs[j];
                if !term.is_finite() {
                    overflowed = true;
                    break;
                }
                scale = scale.max(term.abs());
                num -= term;
                if !num.is_finite() {
                    overflowed = true;
                    break;
                }
            }
            if overflowed {
                if k == 0 {
                    return Err(RouthError::NonFinite);
                }
                break;
            }
            if num.abs() <= ZERO_TOL_REL * scale {
                num = 0.0;
            }
            let qk = clean_zero(num / b0);
            if !qk.is_finite() {
                if k == 0 {
                    return Err(RouthError::NonFinite);
                }
                break;
            }
            q.push(qk);
        }
        let mut out = Self { exp, coeffs: q };
        out.normalize(max_terms)?;
        Ok(out)
    }

    /// Evaluate the Laurent series at a concrete non-zero `t`, guaranteeing a
    /// finite `f64` whose sign matches the formal `ε → 0⁺` (for `t > 0`) or
    /// `ε → 0⁻` (for `t < 0`) limit.
    fn eval_f64(&self, t: f64) -> f64 {
        if self.is_zero() {
            return 0.0;
        }
        let expected_sign = if t >= 0.0 {
            self.leading_sign_pos()
        } else {
            self.leading_sign_neg()
        };
        let mut poly_val = 0.0_f64;
        for &c in self.coeffs.iter().rev() {
            poly_val = poly_val * t + c;
        }
        let val = poly_val * t.powi(self.exp);
        if val.is_finite() && val != 0.0 && val.signum() == expected_sign {
            return clean_zero(val);
        }
        if self.exp < 0 {
            expected_sign * 1e300
        } else if self.exp > 0 {
            expected_sign * 1e-300
        } else {
            clean_zero(self.coeffs[0])
        }
    }
}

/// Differentiate a Laurent-series auxiliary row of degree `deg_prev`.
fn differentiate_aux_row_laurent(
    prev_row: &[Laurent],
    deg_prev: usize,
    cols: usize,
) -> Result<Vec<Laurent>, RouthError> {
    let mut deriv = Vec::with_capacity(cols);
    for j in 0..cols {
        let p = (deg_prev - 2 * j) as f64;
        let val = match prev_row.get(j) {
            Some(entry) => entry.scale_by(p)?,
            None => Laurent::zero(),
        };
        deriv.push(val);
    }
    Ok(deriv)
}

/// Count sign changes in the first column of a numeric Routh table (skipping exact zeros).
fn count_f64_sign_changes(rows: &[Vec<f64>]) -> usize {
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
    sign_changes
}

/// Outcome of the fast `f64` Routh-table builder (which handles regular and
/// auxiliary-polynomial rows directly, and signals when a zero leading entry
/// in a non-zero row requires exact Laurent-series analysis).
enum F64RouthOutcome {
    Complete {
        rows: Vec<Vec<f64>>,
        used_aux_poly: bool,
        first_aux_row: Option<usize>,
    },
    HitEpsilon,
}

/// Fast `f64` Routh array builder for a normalized polynomial (`poly[0] > 0`,
/// `poly.len() >= 2`).
fn build_routh_f64(poly: &[f64]) -> Result<F64RouthOutcome, RouthError> {
    let n = poly.len() - 1;
    let mut rows: Vec<Vec<f64>> = Vec::with_capacity(n + 1);
    let mut used_aux_poly = false;
    let mut first_aux_row: Option<usize> = None;

    let r0: Vec<f64> = poly.iter().step_by(2).copied().collect();
    let mut r1: Vec<f64> = poly.iter().skip(1).step_by(2).copied().collect();
    rows.push(r0);

    if n == 1 {
        rows.push(r1);
        return Ok(F64RouthOutcome::Complete {
            rows,
            used_aux_poly,
            first_aux_row,
        });
    }

    if r1.iter().all(|&v| v == 0.0) {
        used_aux_poly = true;
        first_aux_row = Some(0);
        let cols = (n - 1) / 2 + 1;
        r1 = differentiate_aux_row(&rows[0], n, cols)?;
    } else if r1[0] == 0.0 {
        return Ok(F64RouthOutcome::HitEpsilon);
    }
    rows.push(r1);

    for r in 2..=n {
        let deg = n - r;
        let cols = deg / 2 + 1;
        let a0 = rows[r - 2][0];
        let b0 = rows[r - 1][0];

        let mut curr = Vec::with_capacity(cols);
        for j in 0..cols {
            let a_next = rows[r - 2].get(j + 1).copied().unwrap_or(0.0);
            let b_next = rows[r - 1].get(j + 1).copied().unwrap_or(0.0);

            let val = if b_next == 0.0 {
                clean_zero(a_next)
            } else {
                let ratio = a0 / b0;
                let prod = ratio * b_next;
                let p1 = b0 * a_next;
                let p2 = a0 * b_next;
                let raw = if p1.is_finite() && p2.is_finite() {
                    (p1 - p2) / b0
                } else {
                    a_next - prod
                };
                if !raw.is_finite() {
                    return Err(RouthError::NonFinite);
                }
                let term_scale = a_next.abs().max(prod.abs());
                if raw.abs() <= ZERO_TOL_REL * term_scale {
                    0.0
                } else {
                    clean_zero(raw)
                }
            };
            curr.push(val);
        }

        if r < n {
            if curr.iter().all(|&v| v == 0.0) {
                used_aux_poly = true;
                if first_aux_row.is_none() {
                    first_aux_row = Some(r - 1);
                }
                curr = differentiate_aux_row(&rows[r - 1], deg + 1, cols)?;
            } else if curr[0] == 0.0 {
                return Ok(F64RouthOutcome::HitEpsilon);
            }
        }
        rows.push(curr);
    }

    Ok(F64RouthOutcome::Complete {
        rows,
        used_aux_poly,
        first_aux_row,
    })
}

/// Choose a well-conditioned positive scale `s` and exponent `exp_eps` for a
/// zero leading entry in row `curr` following row `prev`, so that the next
/// Routh row's Laurent coefficients stay near `O(1)` relative to each other.
fn choose_epsilon_term(prev: &[Laurent], curr: &[Laurent]) -> (f64, i32) {
    let min_other_exp = curr[1..]
        .iter()
        .filter(|e| !e.is_zero())
        .map(|e| e.exp)
        .min()
        .unwrap_or(0);
    let exp_eps = if min_other_exp >= 1 {
        min_other_exp + 1
    } else {
        1
    };

    let a0_abs = prev[0].coeffs[0].abs();
    let mut min_log_scale: Option<f64> = None;
    for j in 0..curr.len().saturating_sub(1) {
        let b_next = &curr[j + 1];
        let Some(a_next) = prev.get(j + 1) else {
            continue;
        };
        if b_next.is_zero() || a_next.is_zero() {
            continue;
        }
        let log_s = a0_abs.ln() + b_next.coeffs[0].abs().ln() - a_next.coeffs[0].abs().ln();
        if log_s.is_finite() {
            min_log_scale = Some(match min_log_scale {
                Some(cur) => cur.min(log_s),
                None => log_s,
            });
        }
    }

    let scale = match min_log_scale {
        Some(log_s) => log_s.clamp(-575.0, 575.0).exp(),
        None => a0_abs.clamp(1e-250, 1e250),
    };
    (scale, exp_eps)
}

/// Count sign changes in the first column of a Laurent-series Routh array for
/// either `ε → 0⁺` (`positive_limit = true`) or `ε → 0⁻` (`false`).
fn count_laurent_sign_changes(l_rows: &[Vec<Laurent>], positive_limit: bool) -> usize {
    let sign_of = |entry: &Laurent| {
        if positive_limit {
            entry.leading_sign_pos()
        } else {
            entry.leading_sign_neg()
        }
    };
    let mut sign_changes = 0usize;
    let mut prev_sign = sign_of(&l_rows[0][0]);
    for row in &l_rows[1..] {
        let s = sign_of(&row[0]);
        if s == 0.0 {
            continue;
        }
        if s != prev_sign {
            sign_changes += 1;
            prev_sign = s;
        }
    }
    sign_changes
}

/// Try reversing the non-zero-constant part of `poly` (`s → 1/s`) via the fast
/// `f64` Routh builder. Returns `Some(sign_changes)` if reversal completes
/// cleanly without hitting any zero leading entry.
fn try_reversed_sign_changes(poly: &[f64]) -> Option<usize> {
    let last_nz = poly.iter().rposition(|&c| c != 0.0)?;
    if last_nz == 0 {
        return Some(0);
    }
    let mut rev: Vec<f64> = poly[..=last_nz].iter().rev().copied().collect();
    let sign = if rev[0] < 0.0 { -1.0 } else { 1.0 };
    for c in &mut rev {
        *c = clean_zero(*c * sign);
    }
    match build_routh_f64(&rev) {
        Ok(F64RouthOutcome::Complete { rows, .. }) => Some(count_f64_sign_changes(&rows)),
        _ => None,
    }
}

/// Result of exact Laurent-series Routh construction.
struct LaurentRouthResult {
    rows: Vec<Vec<f64>>,
    sign_changes: usize,
    used_aux_poly: bool,
    first_aux_row: Option<usize>,
}

/// Build the Routh array using formal Laurent series in `ε` so every leading
/// sign is computed in the exact `ε → 0⁺` limit regardless of coefficient scale.
fn build_routh_laurent(poly: &[f64]) -> Result<LaurentRouthResult, RouthError> {
    let n = poly.len() - 1;
    let max_terms = (2 * n + 4).min(64);
    let max_coeff = poly.iter().fold(0.0_f64, |m, &c| m.max(c.abs()));

    let mut l_rows: Vec<Vec<Laurent>> = Vec::with_capacity(n + 1);
    let mut used_aux_poly = false;
    let mut first_aux_row: Option<usize> = None;
    let mut first_eps_scale: Option<f64> = None;

    let r0: Vec<Laurent> = poly
        .iter()
        .step_by(2)
        .map(|&c| Laurent::from_const(c))
        .collect();
    let mut r1: Vec<Laurent> = poly
        .iter()
        .skip(1)
        .step_by(2)
        .map(|&c| Laurent::from_const(c))
        .collect();
    l_rows.push(r0);

    if r1.iter().all(Laurent::is_zero) {
        used_aux_poly = true;
        first_aux_row = Some(0);
        let cols = (n - 1) / 2 + 1;
        r1 = differentiate_aux_row_laurent(&l_rows[0], n, cols)?;
    } else if r1[0].is_zero() {
        let (scale, exp_eps) = choose_epsilon_term(&l_rows[0], &r1);
        first_eps_scale = Some(scale);
        r1[0] = Laurent::scaled_eps(scale, exp_eps);
    }
    l_rows.push(r1);

    for r in 2..=n {
        let deg = n - r;
        let cols = deg / 2 + 1;
        let a0 = &l_rows[r - 2][0];
        let b0 = &l_rows[r - 1][0];
        let ratio = a0.div(b0, max_terms)?;

        let mut curr = Vec::with_capacity(cols);
        for j in 0..cols {
            let a_next = l_rows[r - 2]
                .get(j + 1)
                .cloned()
                .unwrap_or_else(Laurent::zero);
            let b_next = l_rows[r - 1].get(j + 1);
            let val = match b_next {
                Some(bn) if !bn.is_zero() => {
                    let prod = ratio.mul(bn, max_terms)?;
                    a_next.sub(&prod, max_terms)?
                }
                _ => a_next,
            };
            curr.push(val);
        }

        if r < n {
            if curr.iter().all(Laurent::is_zero) {
                used_aux_poly = true;
                if first_aux_row.is_none() {
                    first_aux_row = Some(r - 1);
                }
                curr = differentiate_aux_row_laurent(&l_rows[r - 1], deg + 1, cols)?;
            } else if curr[0].is_zero() {
                let (scale, exp_eps) = choose_epsilon_term(&l_rows[r - 1], &curr);
                if first_eps_scale.is_none() {
                    first_eps_scale = Some(scale);
                }
                curr[0] = Laurent::scaled_eps(scale, exp_eps);
            }
        }
        l_rows.push(curr);
    }

    let v_pos = count_laurent_sign_changes(&l_rows, true);
    let v_neg = count_laurent_sign_changes(&l_rows, false);

    // When `ε → 0⁺` and `ε → 0⁻` disagree, an imaginary-axis root pair was
    // perturbed across the jω axis. Cross-check with the reciprocal polynomial
    // `s → 1/s` (which preserves RHP root count without needing ε when regular).
    let (sign_changes, use_neg_eval) = if v_pos == v_neg {
        (v_pos, false)
    } else if let Some(v_rev) = try_reversed_sign_changes(poly) {
        if v_rev > 0 {
            (v_rev, v_rev == v_neg)
        } else {
            (v_pos.min(v_neg), v_neg < v_pos)
        }
    } else {
        (v_pos.min(v_neg), v_neg < v_pos)
    };

    // Choose a concrete `t > 0` in the asymptotic regime of every Laurent entry
    // so the returned `RouthTable` has finite entries with the exact limiting signs.
    let s_first = first_eps_scale.unwrap_or(1.0);
    let target_t = (EPSILON_REL * max_coeff) / s_first;
    let mut t = if target_t.is_finite() && target_t > 0.0 {
        target_t.min(1e-6)
    } else {
        EPSILON_REL
    };
    for row in &l_rows {
        for entry in row {
            if entry.coeffs.len() < 2 {
                continue;
            }
            let c0 = entry.coeffs[0].abs();
            for (k, &ck) in entry.coeffs.iter().enumerate().skip(1) {
                if ck == 0.0 {
                    continue;
                }
                let ratio = ck.abs() / c0;
                if ratio.is_finite() && ratio > 0.0 {
                    let bound = (1e-3 / ratio).powf(1.0 / (k as f64));
                    if bound.is_finite() && bound > 0.0 {
                        t = t.min(bound);
                    }
                }
            }
        }
    }
    t = t.max(1e-30);
    let eval_t = if use_neg_eval { -t } else { t };

    let rows: Vec<Vec<f64>> = l_rows
        .iter()
        .map(|row| row.iter().map(|e| e.eval_f64(eval_t)).collect())
        .collect();

    Ok(LaurentRouthResult {
        rows,
        sign_changes,
        used_aux_poly,
        first_aux_row,
    })
}

/// Core Routh-Hurwitz builder returning both the public [`RouthReport`] and the
/// row index of the first auxiliary polynomial (if any).
fn build_routh_internal(coeffs: &[f64]) -> Result<RouthInternal, RouthError> {
    validate_poly(coeffs)?;

    let sign = if coeffs[0] < 0.0 { -1.0 } else { 1.0 };
    let poly: Vec<f64> = coeffs.iter().map(|&c| clean_zero(c * sign)).collect();
    let n = poly.len() - 1;

    // Degree 0: non-zero constant polynomial has no roots and is Stable.
    if n == 0 {
        return Ok(RouthInternal {
            report: RouthReport {
                table: RouthTable {
                    rows: vec![vec![poly[0]]],
                },
                sign_changes: 0,
                stability: Stability::Stable,
                used_epsilon: false,
                used_aux_poly: false,
            },
            first_aux_row: None,
        });
    }

    let has_origin_root = poly[n] == 0.0;
    let has_non_positive_non_const = poly[1..n].iter().any(|&c| c <= 0.0);
    let has_negative_coeff = poly[1..].iter().any(|&c| c < 0.0);

    let (rows, sign_changes, used_epsilon, used_aux_poly, first_aux_row) =
        match build_routh_f64(&poly)? {
            F64RouthOutcome::Complete {
                rows,
                used_aux_poly,
                first_aux_row,
            } => {
                let sign_changes = count_f64_sign_changes(&rows);
                (rows, sign_changes, false, used_aux_poly, first_aux_row)
            }
            F64RouthOutcome::HitEpsilon => {
                let res = build_routh_laurent(&poly)?;
                (
                    res.rows,
                    res.sign_changes,
                    true,
                    res.used_aux_poly,
                    res.first_aux_row,
                )
            }
        };

    // Determine stability classification and jω root pair count.
    // A zero leading entry in a non-zero row (`used_epsilon`) implies a vanishing
    // Hurwitz determinant and at least one open RHP root; similarly, any normalized
    // coefficient other than a_0 that is <= 0 prevents Hurwitz stability.
    let (final_sign_changes, stability) = if sign_changes > 0 {
        (
            sign_changes,
            Stability::Unstable {
                rhp_roots: sign_changes,
            },
        )
    } else if used_epsilon || has_negative_coeff {
        let rhp_roots = if poly[n] < 0.0 { 1 } else { 2 };
        (rhp_roots, Stability::Unstable { rhp_roots })
    } else if let Some(aux_idx) = first_aux_row {
        // The first auxiliary polynomial A(s) has the form s^k * B(s), where B(s)
        // is an even polynomial with B(0) != 0 and degree 2 * last_nz.
        // Because sign_changes == 0, B(s) has no RHP roots and by even symmetry no
        // LHP roots, so all 2 * last_nz roots of B(s) are pure imaginary ±jω pairs.
        let aux_row = &rows[aux_idx];
        let last_nz = aux_row.iter().rposition(|&v| v != 0.0).unwrap_or(0);
        if last_nz > 0 || has_origin_root || has_non_positive_non_const {
            (
                0,
                Stability::MarginallyStable {
                    jw_root_pairs: last_nz,
                },
            )
        } else {
            (0, Stability::Stable)
        }
    } else if has_origin_root {
        (0, Stability::MarginallyStable { jw_root_pairs: 0 })
    } else if has_non_positive_non_const {
        (2, Stability::Unstable { rhp_roots: 2 })
    } else {
        (0, Stability::Stable)
    };

    Ok(RouthInternal {
        report: RouthReport {
            table: RouthTable { rows },
            sign_changes: final_sign_changes,
            stability,
            used_epsilon,
            used_aux_poly,
        },
        first_aux_row,
    })
}

/// Build the Routh-Hurwitz table and classify stability for a continuous-time
/// polynomial with coefficients in descending power order `[a_n, ..., a_0]`.
///
/// # Errors
/// Returns [`RouthError`] if `coeffs` is empty, contains non-finite values, is
/// identically zero, has a leading zero coefficient, or overflows during table
/// construction.
pub fn routh_table(coeffs: &[f64]) -> Result<RouthReport, RouthError> {
    build_routh_internal(coeffs).map(|res| res.report)
}

/// Return `true` if and only if all roots of the continuous-time polynomial
/// `[a_n, ..., a_0]` lie strictly in the open left-half plane (`Re(s) < 0`).
///
/// Returns `Ok(false)` for both [`Stability::Unstable`] and
/// [`Stability::MarginallyStable`] polynomials.
///
/// # Errors
/// Propagates any [`RouthError`] returned by [`routh_table`].
pub fn is_hurwitz_stable(coeffs: &[f64]) -> Result<bool, RouthError> {
    let report = routh_table(coeffs)?;
    Ok(matches!(report.stability, Stability::Stable))
}

/// Combine `den(s) + k * num(s)` with both slices in descending powers of `s`,
/// right-aligned on the constant (`s^0`) term.
fn closed_loop_poly(den: &[f64], num: &[f64], k: f64) -> Result<Vec<f64>, RouthError> {
    let len = den.len().max(num.len());
    let d_off = len - den.len();
    let n_off = len - num.len();
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        let d = if i >= d_off { den[i - d_off] } else { 0.0 };
        let n = if i >= n_off { num[i - n_off] } else { 0.0 };
        let v = d + k * n;
        if !v.is_finite() {
            return Err(RouthError::NonFinite);
        }
        out.push(clean_zero(v));
    }
    Ok(out)
}

/// Evaluate `|P(j * omega)|` for descending-power polynomial `poly`.
fn eval_poly_jw_abs(poly: &[f64], omega: f64) -> f64 {
    // Evaluate Re(P(jω)) and Im(P(jω)) via Horner-like recurrence on s = jω.
    let mut re = 0.0_f64;
    let mut im = 0.0_f64;
    for &c in poly {
        // (re + j im) * (j omega) + c = (-im * omega + c) + j (re * omega)
        let next_re = -im * omega + c;
        let next_im = re * omega;
        re = next_re;
        im = next_im;
    }
    re.hypot(im)
}

/// Evaluate real polynomial `q[0] * u^m + q[1] * u^{m-1} + ... + q[m]` at `u`.
fn eval_real_poly(q: &[f64], u: f64) -> f64 {
    let mut acc = 0.0_f64;
    for &c in q {
        acc = acc * u + c;
    }
    acc
}

/// Solve an even auxiliary polynomial `A(s) = c_0 s^{2m} + c_1 s^{2m-2} + ... + c_m = 0`
/// for the crossover frequency `omega >= 0` (`u = omega^2`), choosing the positive real
/// root that best satisfies `P(j * omega) = 0`.
fn solve_aux_omega(aux_row: &[f64], poly: &[f64]) -> f64 {
    // Trim trailing zeros (factors of s^2 correspond to roots at omega = 0).
    let last_nz = match aux_row.iter().rposition(|&v| v != 0.0) {
        Some(idx) => idx,
        None => return 0.0,
    };
    let m = last_nz;
    if m == 0 {
        return 0.0;
    }

    // Substitute s^2 = -u into c_0 s^{2m} + c_1 s^{2m-2} + ... + c_m = 0:
    // Q(u) = sum_{j=0..=m} c_j * (-1)^{m - j} * u^{m - j}.
    // Multiply by (-1)^m so the leading coefficient is c_0:
    // Q_norm(u) = sum_{j=0..=m} (c_j / c_0) * (-1)^j * u^{m - j}.
    let c0 = aux_row[0];
    if c0 == 0.0 || !c0.is_finite() {
        return 0.0;
    }
    let mut q = Vec::with_capacity(m + 1);
    for (j, &cj) in aux_row[..=m].iter().enumerate() {
        let sign = if j % 2 == 0 { 1.0 } else { -1.0 };
        q.push(sign * (cj / c0));
    }

    if m == 1 {
        // u + q[1] = 0 => u = -q[1] = c_1 / c_0.
        let u = -q[1];
        return if u > 0.0 && u.is_finite() {
            u.sqrt()
        } else {
            0.0
        };
    }

    let mut candidates: Vec<f64> = Vec::new();
    if m == 2 {
        // u^2 + q[1] * u + q[2] = 0.
        let b = q[1];
        let c = q[2];
        let disc = b * b - 4.0 * c;
        if disc >= -1e-12 * (b * b).max(c.abs()).max(1.0) {
            let sd = disc.max(0.0).sqrt();
            let u1 = 0.5 * (-b + sd);
            let u2 = 0.5 * (-b - sd);
            if u1 > 0.0 && u1.is_finite() {
                candidates.push(u1);
            }
            if u2 > 0.0 && u2.is_finite() {
                candidates.push(u2);
            }
        }
    } else {
        // Degree m >= 3: deterministic Durand-Kerner on monic Q(u) = 0.
        let radius = 1.0 + q[1..].iter().fold(0.0_f64, |acc, &v| acc.max(v.abs()));
        let mut roots: Vec<(f64, f64)> = (0..m)
            .map(|k| {
                let theta = 2.0 * std::f64::consts::PI * (k as f64) / (m as f64) + 0.1234567;
                (radius * theta.cos(), radius * theta.sin())
            })
            .collect();

        for _ in 0..200 {
            let mut max_step = 0.0_f64;
            for i in 0..m {
                let (zr, zi) = roots[i];
                // Evaluate Q(z) in complex arithmetic.
                let mut pr = q[0];
                let mut pi = 0.0;
                for &coeff in &q[1..] {
                    let nr = pr * zr - pi * zi + coeff;
                    let ni = pr * zi + pi * zr;
                    pr = nr;
                    pi = ni;
                }
                // Product of (z_i - z_j) for j != i.
                let mut dr = 1.0;
                let mut di = 0.0;
                for (j, &(wr, wi)) in roots.iter().enumerate() {
                    if j == i {
                        continue;
                    }
                    let diff_r = zr - wr;
                    let diff_i = zi - wi;
                    let nr = dr * diff_r - di * diff_i;
                    let ni = dr * diff_i + di * diff_r;
                    dr = nr;
                    di = ni;
                }
                let denom = dr * dr + di * di;
                if denom == 0.0 || !denom.is_finite() {
                    continue;
                }
                let step_r = (pr * dr + pi * di) / denom;
                let step_i = (pi * dr - pr * di) / denom;
                if step_r.is_finite() && step_i.is_finite() {
                    roots[i].0 -= step_r;
                    roots[i].1 -= step_i;
                    max_step = max_step.max(step_r.hypot(step_i));
                }
            }
            if max_step <= 1e-14 * radius.max(1.0) {
                break;
            }
        }

        for (ur, ui) in roots {
            if ur > 0.0 && ur.is_finite() && ui.abs() <= 1e-6 * ur.max(1.0) {
                // Polish real root with a few Newton steps if derivative is non-zero.
                let mut u = ur;
                for _ in 0..10 {
                    let f = eval_real_poly(&q, u);
                    let mut df = 0.0;
                    for (j, &c) in q[..m].iter().enumerate() {
                        let p = (m - j) as f64;
                        df = df * u + c * p;
                    }
                    if df.abs() <= 1e-30 {
                        break;
                    }
                    let next = u - f / df;
                    if !next.is_finite() || next <= 0.0 {
                        break;
                    }
                    u = next;
                }
                candidates.push(u);
            }
        }
    }

    if candidates.is_empty() {
        return 0.0;
    }

    let mut best_omega = candidates[0].sqrt();
    let mut best_res = eval_poly_jw_abs(poly, best_omega);
    for &u in &candidates[1..] {
        let omega = u.sqrt();
        let res = eval_poly_jw_abs(poly, omega);
        if res < best_res {
            best_res = res;
            best_omega = omega;
        }
    }
    best_omega
}

/// Check stability of `den + k * num` as a boolean for `critical_gain`.
///
/// Leading-zero cancellations at a particular `k` (e.g. when `den[0] + k * num[0] == 0`)
/// are treated as non-stable (`Ok(false)`) so bisection can bracket the boundary without
/// aborting. Non-finite overflow still fails closed with `Err(RouthError::NonFinite)`.
fn closed_loop_is_stable(den: &[f64], num: &[f64], k: f64) -> Result<bool, RouthError> {
    let poly = closed_loop_poly(den, num, k)?;
    match is_hurwitz_stable(&poly) {
        Ok(stable) => Ok(stable),
        Err(RouthError::LeadingZero | RouthError::ZeroPolynomial) => Ok(false),
        Err(e) => Err(e),
    }
}

/// Find the critical gain `K_crit` and crossover frequency `ω_crit` (rad/s) for
/// the closed-loop characteristic polynomial `den(s) + K * num(s)` over
/// `K ∈ [0, 1e9]` using bisection with the Routh-Hurwitz stability criterion.
///
/// Returns:
/// - `Ok(Some((k_crit, omega_crit)))` when the closed-loop polynomial is Hurwitz
///   stable for some `K >= 0` and transitions out of stability at `K_crit <= 1e9`.
/// - `Ok(None)` when the closed-loop polynomial remains Hurwitz stable for all `K`
///   up to `1e9`, or is never Hurwitz stable anywhere in `[0, 1e9]`.
///
/// # Errors
/// Returns [`RouthError`] if `den` is invalid (`Empty`, `NonFinite`,
/// `ZeroPolynomial`, `LeadingZero`), if `num` is empty or non-finite, or if
/// polynomial evaluation overflows.
pub fn critical_gain(den: &[f64], num: &[f64]) -> Result<Option<(f64, f64)>, RouthError> {
    validate_poly(den)?;
    if num.is_empty() {
        return Err(RouthError::Empty);
    }
    if !num.iter().all(|c| c.is_finite()) {
        return Err(RouthError::NonFinite);
    }

    // Strip any leading zeros from `num`; an identically zero numerator leaves
    // `den + K * num = den` constant across all K, so there is no finite crossing.
    let num = match num.iter().position(|&c| c != 0.0) {
        Some(idx) => &num[idx..],
        None => return Ok(None),
    };

    // Build a deterministic grid across [0, 1e9]: 0.0 followed by a log-spaced
    // sweep from 1e-12 to 1e9 (8 steps per decade, ending at exact 1e9).
    const MIN_EXP: i32 = -12;
    const MAX_EXP: i32 = 9;
    const STEPS_PER_DECADE: usize = 8;
    let total_steps = ((MAX_EXP - MIN_EXP) as usize) * STEPS_PER_DECADE;

    let mut grid = Vec::with_capacity(total_steps + 2);
    grid.push(0.0_f64);
    for step in 0..total_steps {
        let exp = (MIN_EXP as f64) + (step as f64) / (STEPS_PER_DECADE as f64);
        grid.push(10.0_f64.powf(exp));
    }
    grid.push(CRITICAL_GAIN_MAX);

    // Find the first gain where the closed-loop system is Hurwitz stable, then the
    // first subsequent gain where it ceases to be Hurwitz stable.
    let mut k_lo: Option<f64> = None;
    let mut k_hi: Option<f64> = None;

    for &k in &grid {
        let stable = closed_loop_is_stable(den, num, k)?;
        if k_lo.is_none() {
            if stable {
                k_lo = Some(k);
            }
        } else if !stable {
            k_hi = Some(k);
            break;
        } else {
            k_lo = Some(k);
        }
    }

    let (mut lo, mut hi) = match (k_lo, k_hi) {
        (Some(lo), Some(hi)) => (lo, hi),
        _ => return Ok(None),
    };

    // Bisect on [lo, hi] where `lo` is strictly stable and `hi` is non-stable.
    for _ in 0..100 {
        let mid = 0.5 * (lo + hi);
        if mid == lo || mid == hi || (hi - lo) <= 1e-12 * hi {
            break;
        }
        if closed_loop_is_stable(den, num, mid)? {
            lo = mid;
        } else {
            hi = mid;
        }
    }

    let k_crit = 0.5 * (lo + hi);
    let poly_crit = closed_loop_poly(den, num, k_crit)?;
    let poly_lo = closed_loop_poly(den, num, lo)?;
    let poly_hi = closed_loop_poly(den, num, hi)?;

    let omega_crit = extract_critical_omega(&poly_lo, &poly_hi, &poly_crit)?;
    Ok(Some((k_crit, omega_crit)))
}

/// Extract the crossover frequency `ω_crit` from the Routh tables straddling `K_crit`.
fn extract_critical_omega(
    poly_lo: &[f64],
    poly_hi: &[f64],
    poly_crit: &[f64],
) -> Result<f64, RouthError> {
    let n = poly_crit.len() - 1;
    if n == 0 {
        return Ok(0.0);
    }

    // If the leading coefficient vanished at K_crit, a pole escaped to infinity.
    if poly_crit[0] == 0.0 || poly_hi[0] == 0.0 {
        return Ok(0.0);
    }

    // If the constant term crossed zero, the root crossed at s = 0 (ω = 0).
    let lo_norm_last = poly_lo[n] * poly_lo[0].signum();
    let hi_norm_last = poly_hi[n] * poly_hi[0].signum();
    if lo_norm_last > 0.0 && hi_norm_last <= 0.0 {
        return Ok(0.0);
    }

    let int_lo = build_routh_internal(poly_lo)?;
    let int_hi = build_routh_internal(poly_hi)?;

    // Case 1: `poly_hi` triggered an auxiliary polynomial row; use that exact row.
    if let Some(aux_idx) = int_hi.first_aux_row {
        let aux_row = &int_hi.report.table.rows[aux_idx];
        return Ok(solve_aux_omega(aux_row, poly_crit));
    }

    // Case 2: Find the first row whose first-column entry flipped from > 0 to <= 0.
    for r in 1..=n {
        let v_lo = int_lo.report.table.rows[r][0];
        let v_hi = int_hi.report.table.rows[r][0];
        if v_lo > 0.0 && v_hi <= 0.0 {
            if r == n {
                return Ok(0.0);
            }
            // Average the smooth preceding row across [lo, hi] to evaluate at K_crit.
            let row_lo = &int_lo.report.table.rows[r - 1];
            let row_hi = &int_hi.report.table.rows[r - 1];
            let avg: Vec<f64> = row_lo
                .iter()
                .zip(row_hi.iter())
                .map(|(&a, &b)| 0.5 * (a + b))
                .collect();
            return Ok(solve_aux_omega(&avg, poly_crit));
        }
    }

    // Case 3: Fallback — if n >= 2, check the s^2 row (index n - 2) of `int_lo`.
    if n >= 2 {
        let s2_row = &int_lo.report.table.rows[n - 2];
        return Ok(solve_aux_omega(s2_row, poly_crit));
    }
    Ok(0.0)
}
