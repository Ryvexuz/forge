//! Polynomial toolkit: Horner evaluation, differentiation, integration,
//! convolution/deconvolution, Householder QR least-squares fitting, and
//! companion-matrix eigenvalue root finding.

use std::fmt;

/// A univariate real polynomial stored in highest-degree-first (MATLAB) order
/// with leading zeros trimmed.
///
/// The zero polynomial is represented canonically as `vec![0.0]`.
#[derive(Debug, Clone, PartialEq)]
pub struct Poly {
    /// Coefficients `[a_n, a_{n-1}, ..., a_1, a_0]` for `a_n x^n + ... + a_0`.
    pub coeffs: Vec<f64>,
}

/// Errors returned by polynomial construction and operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolyError {
    /// Coefficient vector was empty.
    EmptyCoefficients,
    /// Input contained `NaN`, `+inf`, `-inf`, or an intermediate result overflowed.
    NonFiniteValue,
    /// `x` and `y` sample slices had different lengths.
    LengthMismatch { x_len: usize, y_len: usize },
    /// Sample `x` values were all identical across multiple points.
    DuplicateOnlyX,
    /// Polynomial degree `degree` must be strictly less than the number of
    /// distinct `x` sample points (`distinct`).
    InsufficientDistinctPoints { degree: usize, distinct: usize },
    /// Attempted polynomial division by the zero polynomial.
    DivisionByZero,
    /// Design matrix was numerically rank-deficient during least-squares solve.
    RankDeficient,
    /// Companion-matrix QR eigenvalue iteration did not converge.
    NoConvergence,
}

impl fmt::Display for PolyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyCoefficients => write!(f, "polynomial coefficients must not be empty"),
            Self::NonFiniteValue => write!(f, "non-finite value in polynomial input or result"),
            Self::LengthMismatch { x_len, y_len } => {
                write!(f, "x and y length mismatch ({x_len} vs {y_len})")
            }
            Self::DuplicateOnlyX => {
                write!(f, "polyfit requires non-duplicate x coordinates")
            }
            Self::InsufficientDistinctPoints { degree, distinct } => {
                write!(
                    f,
                    "degree {degree} requires at least {} distinct x points, got {distinct}",
                    degree.saturating_add(1)
                )
            }
            Self::DivisionByZero => write!(f, "division by zero polynomial"),
            Self::RankDeficient => write!(f, "Vandermonde system is numerically rank-deficient"),
            Self::NoConvergence => write!(f, "eigenvalue QR iteration did not converge"),
        }
    }
}

impl std::error::Error for PolyError {}

#[inline]
fn canonicalize_zero(v: f64) -> f64 {
    if v == 0.0 { 0.0 } else { v }
}

/// Multiplies `val` by `2^exp` in bounded power-of-2 steps so intermediate
/// powers never overflow or underflow `f64`.
fn scale_by_pow2(val: f64, exp: i64) -> f64 {
    if val == 0.0 || exp == 0 {
        return val;
    }
    let mut out = val;
    let mut rem = exp;
    while rem > 512 {
        out *= 2.0_f64.powi(512);
        rem -= 512;
        if !out.is_finite() {
            return out;
        }
    }
    while rem < -512 {
        out *= 2.0_f64.powi(-512);
        rem += 512;
        if out == 0.0 {
            return 0.0;
        }
    }
    out * 2.0_f64.powi(rem as i32)
}

/// Validates that `coeffs` is non-empty and all finite, returning the trimmed
/// slice (keeping a single element for the zero polynomial).
fn validate_and_trim(coeffs: &[f64]) -> Result<&[f64], PolyError> {
    if coeffs.is_empty() {
        return Err(PolyError::EmptyCoefficients);
    }
    if coeffs.iter().any(|v| !v.is_finite()) {
        return Err(PolyError::NonFiniteValue);
    }
    let first_nonzero = coeffs.iter().position(|&v| v != 0.0);
    match first_nonzero {
        Some(idx) => Ok(&coeffs[idx..]),
        None => Ok(&coeffs[coeffs.len() - 1..]),
    }
}

impl Poly {
    /// Constructs a polynomial from highest-degree-first coefficients,
    /// rejecting empty or non-finite inputs and trimming leading zeros.
    pub fn new(coeffs: Vec<f64>) -> Result<Self, PolyError> {
        let trimmed = validate_and_trim(&coeffs)?;
        let normalized: Vec<f64> = trimmed.iter().map(|&v| canonicalize_zero(v)).collect();
        Ok(Self { coeffs: normalized })
    }

    /// Constructs a polynomial from a coefficient slice.
    pub fn from_slice(coeffs: &[f64]) -> Result<Self, PolyError> {
        let trimmed = validate_and_trim(coeffs)?;
        let normalized: Vec<f64> = trimmed.iter().map(|&v| canonicalize_zero(v)).collect();
        Ok(Self { coeffs: normalized })
    }

    /// Returns the zero polynomial (`0`).
    #[must_use]
    pub fn zero() -> Self {
        Self { coeffs: vec![0.0] }
    }

    /// Constructs a constant polynomial `c`.
    pub fn constant(c: f64) -> Result<Self, PolyError> {
        if !c.is_finite() {
            return Err(PolyError::NonFiniteValue);
        }
        Ok(Self {
            coeffs: vec![canonicalize_zero(c)],
        })
    }

    /// Returns the stored coefficient slice (highest-degree-first).
    #[must_use]
    pub fn coeffs(&self) -> &[f64] {
        &self.coeffs
    }

    /// Returns the degree of the polynomial (0 for constants and zero).
    #[must_use]
    pub fn degree(&self) -> usize {
        match validate_and_trim(&self.coeffs) {
            Ok(trimmed) => trimmed.len().saturating_sub(1),
            Err(_) => 0,
        }
    }

    /// Returns `true` if all coefficients are zero (and the polynomial is valid).
    #[must_use]
    pub fn is_zero(&self) -> bool {
        match validate_and_trim(&self.coeffs) {
            Ok(trimmed) => trimmed.len() == 1 && trimmed[0] == 0.0,
            Err(_) => false,
        }
    }

    /// Evaluates the polynomial at real `x` using Horner's method.
    pub fn eval(&self, x: f64) -> Result<f64, PolyError> {
        polyval(self, x)
    }

    /// Evaluates the polynomial at complex `z = (re, im)` using Horner's method.
    pub fn eval_complex(&self, z: (f64, f64)) -> Result<(f64, f64), PolyError> {
        polyval_complex(self, z)
    }

    /// Returns the formal derivative `p'(x)`.
    pub fn derivative(&self) -> Result<Self, PolyError> {
        polyder(self)
    }

    /// Returns the formal antiderivative with constant of integration `constant`.
    pub fn integral(&self, constant: f64) -> Result<Self, PolyError> {
        polyint(self, constant)
    }

    /// Computes all complex roots `(re, im)` sorted deterministically by `re`, then `im`.
    pub fn roots(&self) -> Result<Vec<(f64, f64)>, PolyError> {
        roots(self)
    }
}

/// Evaluates polynomial `p` at real point `x` using Horner's method.
pub fn polyval(p: &Poly, x: f64) -> Result<f64, PolyError> {
    if !x.is_finite() {
        return Err(PolyError::NonFiniteValue);
    }
    let coeffs = validate_and_trim(&p.coeffs)?;
    let mut acc = coeffs[0];
    for &c in &coeffs[1..] {
        acc = acc * x + c;
        if !acc.is_finite() {
            return Err(PolyError::NonFiniteValue);
        }
    }
    Ok(canonicalize_zero(acc))
}

/// Evaluates polynomial `p` at complex point `z = (re, im)` using Horner's method.
pub fn polyval_complex(p: &Poly, z: (f64, f64)) -> Result<(f64, f64), PolyError> {
    if !z.0.is_finite() || !z.1.is_finite() {
        return Err(PolyError::NonFiniteValue);
    }
    let coeffs = validate_and_trim(&p.coeffs)?;
    let mut re = coeffs[0];
    let mut im = 0.0_f64;
    for &c in &coeffs[1..] {
        let next_re = re * z.0 - im * z.1 + c;
        let next_im = re * z.1 + im * z.0;
        if !next_re.is_finite() || !next_im.is_finite() {
            return Err(PolyError::NonFiniteValue);
        }
        re = next_re;
        im = next_im;
    }
    Ok((canonicalize_zero(re), canonicalize_zero(im)))
}

/// Evaluates polynomial `p` at each point in `xs`.
pub fn polyval_slice(p: &Poly, xs: &[f64]) -> Result<Vec<f64>, PolyError> {
    let coeffs = validate_and_trim(&p.coeffs)?;
    let mut out = Vec::with_capacity(xs.len());
    for &x in xs {
        if !x.is_finite() {
            return Err(PolyError::NonFiniteValue);
        }
        let mut acc = coeffs[0];
        for &c in &coeffs[1..] {
            acc = acc * x + c;
            if !acc.is_finite() {
                return Err(PolyError::NonFiniteValue);
            }
        }
        out.push(canonicalize_zero(acc));
    }
    Ok(out)
}

/// Computes the formal derivative `p'(x)` of polynomial `p`.
pub fn polyder(p: &Poly) -> Result<Poly, PolyError> {
    let coeffs = validate_and_trim(&p.coeffs)?;
    if coeffs.len() <= 1 {
        return Ok(Poly::zero());
    }
    let deg = coeffs.len() - 1;
    let mut out = Vec::with_capacity(deg);
    for (i, &c) in coeffs[..deg].iter().enumerate() {
        let power = (deg - i) as f64;
        let v = c * power;
        if !v.is_finite() {
            return Err(PolyError::NonFiniteValue);
        }
        out.push(v);
    }
    Poly::new(out)
}

/// Computes the formal antiderivative of `p` with constant of integration `constant`.
pub fn polyint(p: &Poly, constant: f64) -> Result<Poly, PolyError> {
    if !constant.is_finite() {
        return Err(PolyError::NonFiniteValue);
    }
    let coeffs = validate_and_trim(&p.coeffs)?;
    if coeffs.len() == 1 && coeffs[0] == 0.0 {
        return Poly::constant(constant);
    }
    let len = coeffs.len();
    let mut out = Vec::with_capacity(len + 1);
    for (i, &c) in coeffs.iter().enumerate() {
        let new_power = (len - i) as f64;
        let v = c / new_power;
        if !v.is_finite() {
            return Err(PolyError::NonFiniteValue);
        }
        out.push(v);
    }
    out.push(constant);
    Poly::new(out)
}

/// Polynomial multiplication via discrete convolution of coefficients.
pub fn conv(a: &Poly, b: &Poly) -> Result<Poly, PolyError> {
    let ca = validate_and_trim(&a.coeffs)?;
    let cb = validate_and_trim(&b.coeffs)?;
    if (ca.len() == 1 && ca[0] == 0.0) || (cb.len() == 1 && cb[0] == 0.0) {
        return Ok(Poly::zero());
    }
    let mut out = vec![0.0_f64; ca.len() + cb.len() - 1];
    for (i, &ai) in ca.iter().enumerate() {
        for (j, &bj) in cb.iter().enumerate() {
            out[i + j] += ai * bj;
        }
    }
    Poly::new(out)
}

/// Polynomial long division returning `(quotient, remainder)` such that
/// `dividend == conv(quotient, divisor) + remainder` and `deg(remainder) < deg(divisor)`.
pub fn deconv(dividend: &Poly, divisor: &Poly) -> Result<(Poly, Poly), PolyError> {
    let u = validate_and_trim(&dividend.coeffs)?;
    let v = validate_and_trim(&divisor.coeffs)?;
    if v.len() == 1 && v[0] == 0.0 {
        return Err(PolyError::DivisionByZero);
    }
    if (u.len() == 1 && u[0] == 0.0) || u.len() < v.len() {
        return Ok((Poly::zero(), Poly::from_slice(u)?));
    }

    let q_len = u.len() - v.len() + 1;
    let mut q = vec![0.0_f64; q_len];
    let mut rem = u.to_vec();
    let lead = v[0];

    for i in 0..q_len {
        let coeff = rem[i] / lead;
        if !coeff.is_finite() {
            return Err(PolyError::NonFiniteValue);
        }
        q[i] = coeff;
        rem[i] = 0.0;
        if coeff != 0.0 {
            for j in 1..v.len() {
                rem[i + j] -= coeff * v[j];
            }
        }
    }

    Ok((Poly::new(q)?, Poly::new(rem)?))
}

/// Fits a degree-`degree` polynomial to `(x, y)` samples using Householder QR
/// least squares on a column-scaled Vandermonde matrix.
pub fn polyfit(x: &[f64], y: &[f64], degree: usize) -> Result<Poly, PolyError> {
    if x.len() != y.len() {
        return Err(PolyError::LengthMismatch {
            x_len: x.len(),
            y_len: y.len(),
        });
    }
    if x.iter().any(|v| !v.is_finite()) || y.iter().any(|v| !v.is_finite()) {
        return Err(PolyError::NonFiniteValue);
    }
    if x.is_empty() {
        return Err(PolyError::InsufficientDistinctPoints {
            degree,
            distinct: 0,
        });
    }

    let mut sorted_x: Vec<f64> = x.iter().map(|&v| canonicalize_zero(v)).collect();
    sorted_x.sort_by(f64::total_cmp);
    let mut distinct = 1_usize;
    for pair in sorted_x.windows(2) {
        if pair[0] != pair[1] {
            distinct += 1;
        }
    }

    if x.len() > 1 && distinct == 1 {
        return Err(PolyError::DuplicateOnlyX);
    }
    if degree >= distinct {
        return Err(PolyError::InsufficientDistinctPoints { degree, distinct });
    }

    let m = x.len();
    let n_cols = degree + 1;

    // Affine normalization u = (x - mu) / h keeps powers bounded in [-1, 1],
    // preventing Vandermonde overflow/cancellation before column scaling.
    let (mu, h) = if degree == 0 {
        (0.0_f64, 1.0_f64)
    } else {
        let min_x = sorted_x[0];
        let max_x = sorted_x[sorted_x.len() - 1];
        let half_min = 0.5 * min_x;
        let half_max = 0.5 * max_x;
        let center = half_max + half_min;
        let half_span = half_max - half_min;
        if !center.is_finite() || !half_span.is_finite() || half_span == 0.0 {
            return Err(PolyError::RankDeficient);
        }
        (center, half_span)
    };

    // Build Vandermonde matrix V (m x n_cols) in column-major layout (col * m + row)
    // in highest-degree-first order so column scaling and Householder QR stream contiguously.
    let mut a = vec![0.0_f64; n_cols * m];
    let mut u_vals = Vec::with_capacity(m);
    for &xi in x {
        let u = (xi - mu) / h;
        if !u.is_finite() {
            return Err(PolyError::NonFiniteValue);
        }
        u_vals.push(u);
    }
    // Last column (degree 0) is all 1.0; build leftward by multiplying by u.
    let last_col = (n_cols - 1) * m;
    a[last_col..last_col + m].fill(1.0);
    for col in (0..n_cols - 1).rev() {
        let (left, right) = a.split_at_mut((col + 1) * m);
        let dst = &mut left[col * m..];
        let src = &right[..m];
        for ((d, &s), &u) in dst.iter_mut().zip(src).zip(&u_vals) {
            let p = s * u;
            if !p.is_finite() {
                return Err(PolyError::NonFiniteValue);
            }
            *d = p;
        }
    }

    // Column-scale the Vandermonde matrix to unit 2-norm per column.
    let mut col_norms = vec![0.0_f64; n_cols];
    for (col, cn) in col_norms.iter_mut().enumerate() {
        let col_slice = &mut a[col * m..(col + 1) * m];
        let mut max_abs = 0.0_f64;
        for &v in col_slice.iter() {
            max_abs = max_abs.max(v.abs());
        }
        if max_abs == 0.0 || !max_abs.is_finite() {
            return Err(PolyError::RankDeficient);
        }
        let inv_max = 1.0 / max_abs;
        let mut sum_sq = 0.0_f64;
        for &v in col_slice.iter() {
            let s = v * inv_max;
            sum_sq += s * s;
        }
        let norm = max_abs * sum_sq.sqrt();
        if norm == 0.0 || !norm.is_finite() {
            return Err(PolyError::RankDeficient);
        }
        *cn = norm;
        let inv_norm = 1.0 / norm;
        for v in col_slice.iter_mut() {
            *v *= inv_norm;
        }
    }

    let mut rhs = y.to_vec();
    let scaled_sol = householder_qr_solve_col_major(&mut a, &mut rhs, m, n_cols)?;

    let mut coeffs_u = Vec::with_capacity(n_cols);
    for (z, &cn) in scaled_sol.into_iter().zip(&col_norms) {
        let c = z / cn;
        if !c.is_finite() {
            return Err(PolyError::NonFiniteValue);
        }
        coeffs_u.push(c);
    }

    if degree == 0 {
        return Poly::new(coeffs_u);
    }

    // Transform polynomial from normalized coordinate u = (x - mu) / h back to x
    // via Horner composition with u(x) = inv_h * x + shift.
    let inv_h = 1.0 / h;
    let shift = -mu / h;
    if !inv_h.is_finite() || !shift.is_finite() {
        return Err(PolyError::NonFiniteValue);
    }
    let mut coeffs_x = vec![coeffs_u[0]];
    for &c in &coeffs_u[1..] {
        let mut next = vec![0.0_f64; coeffs_x.len() + 1];
        for (i, &prev) in coeffs_x.iter().enumerate() {
            next[i] += prev * inv_h;
            next[i + 1] += prev * shift;
        }
        if let Some(last) = next.last_mut() {
            *last += c;
        }
        if next.iter().any(|v| !v.is_finite()) {
            return Err(PolyError::NonFiniteValue);
        }
        coeffs_x = next;
    }

    Poly::new(coeffs_x)
}

/// Solves `min_x ||A x - b||_2` for column-major `A` (`m x n_cols`, `m >= n_cols`)
/// via Householder QR factorization and back-substitution.
fn householder_qr_solve_col_major(
    a: &mut [f64],
    b: &mut [f64],
    m: usize,
    n_cols: usize,
) -> Result<Vec<f64>, PolyError> {
    let mut u = vec![0.0_f64; m];

    for k in 0..n_cols {
        let (col_k, rest) = a[k * m..].split_at_mut(m);
        let tail_k = &mut col_k[k..m];
        let mut scale = 0.0_f64;
        for &v in tail_k.iter() {
            scale = scale.max(v.abs());
        }
        if scale == 0.0 || !scale.is_finite() {
            return Err(PolyError::RankDeficient);
        }

        let inv_scale = 1.0 / scale;
        let u_tail = &mut u[k..m];
        let mut norm_sq = 0.0_f64;
        for (ui, &ai) in u_tail.iter_mut().zip(tail_k.iter()) {
            let s = ai * inv_scale;
            *ui = s;
            norm_sq += s * s;
        }
        let norm = norm_sq.sqrt();
        let sigma = if u_tail[0] >= 0.0 { norm } else { -norm };
        let v0 = u_tail[0] + sigma;
        let tau = v0 / sigma;
        let inv_v0 = 1.0 / v0;
        u_tail[0] = 1.0;
        for val in &mut u_tail[1..] {
            *val *= inv_v0;
        }

        tail_k[0] = -sigma * scale;
        tail_k[1..].fill(0.0);

        let u_ro: &[f64] = &u[k..m];
        for j_rel in 0..(n_cols - 1 - k) {
            let col_j = &mut rest[j_rel * m + k..(j_rel + 1) * m];
            let mut dot0 = 0.0_f64;
            let mut dot1 = 0.0_f64;
            let mut dot2 = 0.0_f64;
            let mut dot3 = 0.0_f64;
            let (u4, u_rem) = u_ro.as_chunks::<4>();
            let (c4, c_rem) = col_j.as_chunks::<4>();
            for (uc, cc) in u4.iter().zip(c4.iter()) {
                dot0 += uc[0] * cc[0];
                dot1 += uc[1] * cc[1];
                dot2 += uc[2] * cc[2];
                dot3 += uc[3] * cc[3];
            }
            let mut dot = (dot0 + dot1) + (dot2 + dot3);
            for (&ui, &ci) in u_rem.iter().zip(c_rem.iter()) {
                dot += ui * ci;
            }
            let factor = tau * dot;
            for (ci, &ui) in col_j.iter_mut().zip(u_ro.iter()) {
                *ci -= factor * ui;
            }
        }

        let b_tail = &mut b[k..m];
        let mut dot_b = 0.0_f64;
        for (&ui, &bi) in u_ro.iter().zip(b_tail.iter()) {
            dot_b += ui * bi;
        }
        let factor_b = tau * dot_b;
        for (bi, &ui) in b_tail.iter_mut().zip(u_ro.iter()) {
            *bi -= factor_b * ui;
        }
    }

    let mut max_diag = 0.0_f64;
    for k in 0..n_cols {
        max_diag = max_diag.max(a[k * m + k].abs());
    }
    if max_diag == 0.0 || !max_diag.is_finite() {
        return Err(PolyError::RankDeficient);
    }
    let diag_tol = max_diag * 1e-15;
    for k in 0..n_cols {
        if a[k * m + k].abs() <= diag_tol {
            return Err(PolyError::RankDeficient);
        }
    }

    let mut sol = vec![0.0_f64; n_cols];
    for k in (0..n_cols).rev() {
        let mut sum = b[k];
        for j in (k + 1)..n_cols {
            sum -= a[j * m + k] * sol[j];
        }
        let val = sum / a[k * m + k];
        if !val.is_finite() {
            return Err(PolyError::RankDeficient);
        }
        sol[k] = val;
    }

    Ok(sol)
}

/// Computes all roots of polynomial `p` as complex pairs `(re, im)` using
/// companion-matrix eigenvalues (balancing, Hessenberg reduction, and Francis
/// implicit double-shift QR), sorted deterministically by `re` then `im`.
///
/// Roots of a constant (or zero) polynomial return an empty vector.
pub fn roots(p: &Poly) -> Result<Vec<(f64, f64)>, PolyError> {
    let trimmed = validate_and_trim(&p.coeffs)?;
    if trimmed.len() <= 1 {
        return Ok(Vec::new());
    }

    // Factor out exact roots at zero (trailing zero coefficients).
    let mut end = trimmed.len();
    let mut result = Vec::with_capacity(trimmed.len() - 1);
    while end > 1 && trimmed[end - 1] == 0.0 {
        result.push((0.0, 0.0));
        end -= 1;
    }

    let active = &trimmed[..end];
    let deg = active.len() - 1;

    match deg {
        0 => {}
        1 => {
            let r = -active[1] / active[0];
            if !r.is_finite() {
                return Err(PolyError::NonFiniteValue);
            }
            result.push((canonicalize_zero(r), 0.0));
        }
        2 => {
            let (r1, r2) = solve_quadratic(active[0], active[1], active[2])?;
            result.push(r1);
            result.push(r2);
        }
        _ => {
            // Exact power-of-2 root scaling: substitute x = 2^e * y so every
            // companion coefficient c_k / 2^(e*k) has magnitude <= 1.0,
            // avoiding overflow/underflow with zero rounding error.
            let log2_lead = active[0].abs().log2();
            let lead_exp = log2_lead.floor() as i64;
            let a0_norm = scale_by_pow2(active[0], -lead_exp);

            let mut max_log2_root = f64::NEG_INFINITY;
            for (k, &ck) in active[1..].iter().enumerate() {
                let mag = ck.abs();
                if mag > 0.0 {
                    let est = (mag.log2() - log2_lead) / (k + 1) as f64;
                    if est > max_log2_root {
                        max_log2_root = est;
                    }
                }
            }
            let exp_shift = if max_log2_root.is_finite() {
                max_log2_root.ceil().clamp(-1000.0, 1000.0) as i64
            } else {
                0
            };

            let mut comp = vec![0.0_f64; deg * deg];
            for k in 1..=deg {
                let total_shift = -lead_exp - exp_shift.saturating_mul(k as i64);
                let scaled_c = scale_by_pow2(active[k], total_shift) / a0_norm;
                if !scaled_c.is_finite() {
                    return Err(PolyError::NonFiniteValue);
                }
                comp[k - 1] = -scaled_c;
            }
            for i in 1..deg {
                comp[i * deg + (i - 1)] = 1.0;
            }

            balance_matrix(&mut comp, deg);
            reduce_to_hessenberg(&mut comp, deg);
            let eigs = francis_qr_eigenvalues(&mut comp, deg)?;

            for (re, im) in eigs {
                let sr = scale_by_pow2(re, exp_shift);
                let si = scale_by_pow2(im, exp_shift);
                if !sr.is_finite() || !si.is_finite() {
                    return Err(PolyError::NonFiniteValue);
                }
                result.push((canonicalize_zero(sr), canonicalize_zero(si)));
            }
        }
    }

    result.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
    Ok(result)
}

type ComplexRoot = (f64, f64);

/// Numerically stable quadratic solver for `a x^2 + b x + c = 0` (`a != 0`).
fn solve_quadratic(a: f64, b: f64, c: f64) -> Result<(ComplexRoot, ComplexRoot), PolyError> {
    let scale = a.abs().max(b.abs()).max(c.abs());
    let a = a / scale;
    let b = b / scale;
    let c = c / scale;

    let half_b = -0.5 * b;
    let disc = half_b * half_b - a * c;
    if !disc.is_finite() {
        return Err(PolyError::NonFiniteValue);
    }

    if disc >= 0.0 {
        let s = disc.sqrt();
        let q = if half_b >= 0.0 {
            half_b + s
        } else {
            half_b - s
        };
        let r1 = q / a;
        let r2 = if q != 0.0 { c / q } else { 0.0 };
        if !r1.is_finite() || !r2.is_finite() {
            return Err(PolyError::NonFiniteValue);
        }
        Ok(((canonicalize_zero(r1), 0.0), (canonicalize_zero(r2), 0.0)))
    } else {
        let re = half_b / a;
        let im = (-disc).sqrt() / a.abs();
        if !re.is_finite() || !im.is_finite() {
            return Err(PolyError::NonFiniteValue);
        }
        Ok((
            (canonicalize_zero(re), canonicalize_zero(-im)),
            (canonicalize_zero(re), canonicalize_zero(im)),
        ))
    }
}

/// Parlett-Reinsch diagonal balancing using exact powers of 2.
fn balance_matrix(a: &mut [f64], n: usize) {
    const RADIX: f64 = 2.0;
    const RADIX_SQ: f64 = RADIX * RADIX;
    const MAX_SWEEPS: usize = 64;

    for _ in 0..MAX_SWEEPS {
        let mut converged = true;
        for i in 0..n {
            let mut c = 0.0_f64;
            let mut r = 0.0_f64;
            for j in 0..n {
                if j != i {
                    c += a[j * n + i].abs();
                    r += a[i * n + j].abs();
                }
            }
            if c == 0.0 || r == 0.0 || !c.is_finite() || !r.is_finite() {
                continue;
            }
            let mut g = r / RADIX;
            let mut f = 1.0_f64;
            let s = c + r;
            while c < g && f < 1e150 && c > 0.0 {
                f *= RADIX;
                c *= RADIX_SQ;
            }
            g = r * RADIX;
            while c > g && f > 1e-150 {
                f /= RADIX;
                c /= RADIX_SQ;
            }
            if f.is_finite() && f > 0.0 && (c + r) / f < 0.95 * s {
                converged = false;
                let g_inv = 1.0 / f;
                for j in 0..n {
                    a[i * n + j] *= g_inv;
                }
                for j in 0..n {
                    a[j * n + i] *= f;
                }
            }
        }
        if converged {
            break;
        }
    }
}

/// Reduces an `n x n` real matrix to upper Hessenberg form in-place via
/// orthogonal Householder similarity transformations.
fn reduce_to_hessenberg(a: &mut [f64], n: usize) {
    if n <= 2 {
        return;
    }
    let mut v = vec![0.0_f64; n];
    for k in 0..(n - 2) {
        let mut tail_zero = true;
        for i in (k + 2)..n {
            if a[i * n + k] != 0.0 {
                tail_zero = false;
                break;
            }
        }
        if tail_zero {
            continue;
        }

        let mut scale = 0.0_f64;
        for i in (k + 1)..n {
            scale = scale.max(a[i * n + k].abs());
        }
        if scale == 0.0 {
            continue;
        }

        let mut norm_sq = 0.0_f64;
        for i in (k + 1)..n {
            let s = a[i * n + k] / scale;
            v[i] = s;
            norm_sq += s * s;
        }
        let norm = norm_sq.sqrt();
        let sigma = if v[k + 1] >= 0.0 { norm } else { -norm };
        let v0 = v[k + 1] + sigma;
        let tau = v0 / sigma;
        v[k + 1] = 1.0;
        for val in v.iter_mut().take(n).skip(k + 2) {
            *val /= v0;
        }

        a[(k + 1) * n + k] = -sigma * scale;
        for i in (k + 2)..n {
            a[i * n + k] = 0.0;
        }

        for j in (k + 1)..n {
            let mut dot = 0.0_f64;
            for i in (k + 1)..n {
                dot += v[i] * a[i * n + j];
            }
            let factor = tau * dot;
            for i in (k + 1)..n {
                a[i * n + j] -= factor * v[i];
            }
        }

        for i in 0..n {
            let mut dot = 0.0_f64;
            for j in (k + 1)..n {
                dot += a[i * n + j] * v[j];
            }
            let factor = tau * dot;
            for j in (k + 1)..n {
                a[i * n + j] -= factor * v[j];
            }
        }
    }
}

/// Computes eigenvalues of a 2x2 real block `[[a, b], [c, d]]`.
fn eigenvalues_2x2(a: f64, b: f64, c: f64, d: f64) -> (ComplexRoot, ComplexRoot) {
    let scale = a.abs().max(b.abs()).max(c.abs()).max(d.abs());
    if scale == 0.0 {
        return ((0.0, 0.0), (0.0, 0.0));
    }
    let a = a / scale;
    let b = b / scale;
    let c = c / scale;
    let d = d / scale;

    let tr_half = 0.5 * (a + d);
    let diff_half = 0.5 * (a - d);
    let disc = diff_half * diff_half + b * c;
    if disc >= 0.0 {
        let s = disc.sqrt();
        let r1 = if tr_half >= 0.0 {
            tr_half + s
        } else {
            tr_half - s
        };
        let det = a * d - b * c;
        let r2 = if r1 != 0.0 { det / r1 } else { 0.0 };
        ((r1 * scale, 0.0), (r2 * scale, 0.0))
    } else {
        let im = (-disc).sqrt() * scale;
        let re = tr_half * scale;
        ((re, -im), (re, im))
    }
}

/// Francis implicit double-shift QR algorithm on an `n x n` real upper
/// Hessenberg matrix `h`, returning all `n` eigenvalues as `(re, im)`.
fn francis_qr_eigenvalues(h: &mut [f64], n: usize) -> Result<Vec<(f64, f64)>, PolyError> {
    let eps = f64::EPSILON;
    let norm: f64 = h
        .iter()
        .map(|v| v.abs())
        .sum::<f64>()
        .max(f64::MIN_POSITIVE);

    let mut eigs = Vec::with_capacity(n);
    let mut hi = n - 1;
    let mut iter = 0_usize;
    let max_iter_per_eig = 100_usize;

    loop {
        // Deflation scan from bottom of active submatrix upward.
        let mut lo = 0_usize;
        for l in (1..=hi).rev() {
            let sub = h[l * n + (l - 1)].abs();
            if sub <= f64::MIN_POSITIVE {
                h[l * n + (l - 1)] = 0.0;
                lo = l;
                break;
            }
            let mut tst = h[(l - 1) * n + (l - 1)].abs() + h[l * n + l].abs();
            if tst == 0.0 {
                if l >= 2 {
                    tst += h[(l - 1) * n + (l - 2)].abs();
                }
                if l < hi {
                    tst += h[(l + 1) * n + l].abs();
                }
            }
            if tst == 0.0 {
                tst = norm;
            }
            if sub <= eps * tst {
                h[l * n + (l - 1)] = 0.0;
                lo = l;
                break;
            }
        }

        if lo == hi {
            eigs.push((h[hi * n + hi], 0.0));
            if hi == 0 {
                break;
            }
            hi -= 1;
            iter = 0;
            continue;
        }

        if lo + 1 == hi {
            let (e1, e2) = eigenvalues_2x2(
                h[lo * n + lo],
                h[lo * n + hi],
                h[hi * n + lo],
                h[hi * n + hi],
            );
            eigs.push(e1);
            eigs.push(e2);
            if lo == 0 {
                break;
            }
            hi = lo - 1;
            iter = 0;
            continue;
        }

        if iter >= max_iter_per_eig {
            return Err(PolyError::NoConvergence);
        }
        iter += 1;

        // Compute double-shift parameters (s = trace, t = det).
        let (s_shift, t_shift) = if iter.is_multiple_of(10) {
            // Exceptional shift to break cyclic/symmetric stagnation (LAPACK DLAHQR).
            let mut w = h[hi * n + (hi - 1)].abs() + h[(hi - 1) * n + (hi - 2)].abs();
            if w == 0.0 {
                w = norm;
            }
            let (dat1, dat2) = if iter.is_multiple_of(20) {
                (0.964_f64, -0.265_f64)
            } else {
                (0.75_f64, -0.4375_f64)
            };
            let h11 = dat1 * w + h[hi * n + hi];
            let h22 = h11;
            let h12 = dat2 * w;
            let h21 = w;
            (h11 + h22, h11 * h22 - h12 * h21)
        } else {
            let h11 = h[(hi - 1) * n + (hi - 1)];
            let h12 = h[(hi - 1) * n + hi];
            let h21 = h[hi * n + (hi - 1)];
            let h22 = h[hi * n + hi];
            (h11 + h22, h11 * h22 - h12 * h21)
        };

        // Locate starting row `m` for the implicit double-shift bulge.
        let mut m = lo;
        let mut p = 0.0_f64;
        let mut q = 0.0_f64;
        let mut r = 0.0_f64;
        for cand in (lo..=(hi - 2)).rev() {
            let h00 = h[cand * n + cand];
            let h01 = h[cand * n + (cand + 1)];
            let h10 = h[(cand + 1) * n + cand];
            let h11 = h[(cand + 1) * n + (cand + 1)];
            let h21 = h[(cand + 2) * n + (cand + 1)];

            let mut pc = h00 * (h00 - s_shift) + t_shift + h01 * h10;
            let mut qc = h10 * (h00 + h11 - s_shift);
            let mut rc = h10 * h21;
            let sc = pc.abs() + qc.abs() + rc.abs();
            if sc > 0.0 {
                pc /= sc;
                qc /= sc;
                rc /= sc;
            }
            m = cand;
            p = pc;
            q = qc;
            r = rc;

            if cand == lo {
                break;
            }
            let lhs = h[cand * n + (cand - 1)].abs() * (qc.abs() + rc.abs());
            let rhs =
                eps * pc.abs() * (h[(cand - 1) * n + (cand - 1)].abs() + h00.abs() + h11.abs());
            if lhs <= rhs {
                break;
            }
        }

        // Bulge chasing from row `m` down to `hi - 1`.
        for k in m..hi {
            let has_third = k + 2 <= hi;
            if k > m {
                p = h[k * n + (k - 1)];
                q = h[(k + 1) * n + (k - 1)];
                r = if has_third {
                    h[(k + 2) * n + (k - 1)]
                } else {
                    0.0
                };
            }

            let scale = p.abs() + q.abs() + r.abs();
            if scale == 0.0 {
                continue;
            }
            p /= scale;
            q /= scale;
            r /= scale;

            let mut s_norm = (p * p + q * q + r * r).sqrt();
            if p < 0.0 {
                s_norm = -s_norm;
            }
            let v0 = p + s_norm;
            let tau = v0 / s_norm;
            let u1 = q / v0;
            let u2 = r / v0;

            if k > m {
                h[k * n + (k - 1)] = -s_norm * scale;
                h[(k + 1) * n + (k - 1)] = 0.0;
                if has_third {
                    h[(k + 2) * n + (k - 1)] = 0.0;
                }
            } else if m > lo {
                h[m * n + (m - 1)] *= 1.0 - tau;
            }

            // Left multiplication: rows k, k+1 (, k+2), columns k..=hi.
            for j in k..=hi {
                let mut dot = h[k * n + j] + u1 * h[(k + 1) * n + j];
                if has_third {
                    dot += u2 * h[(k + 2) * n + j];
                }
                let factor = tau * dot;
                h[k * n + j] -= factor;
                h[(k + 1) * n + j] -= factor * u1;
                if has_third {
                    h[(k + 2) * n + j] -= factor * u2;
                }
            }

            // Right multiplication: columns k, k+1 (, k+2), rows lo..=(k+3).min(hi).
            let row_end = (k + 3).min(hi);
            for i in lo..=row_end {
                let mut dot = h[i * n + k] + u1 * h[i * n + (k + 1)];
                if has_third {
                    dot += u2 * h[i * n + (k + 2)];
                }
                let factor = tau * dot;
                h[i * n + k] -= factor;
                h[i * n + (k + 1)] -= factor * u1;
                if has_third {
                    h[i * n + (k + 2)] -= factor * u2;
                }
            }
        }
    }

    Ok(eigs)
}
