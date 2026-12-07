//! LAPACK-style numerical tolerance ratios and matrix/vector norms.

use crate::dense::{DMatrix, DVector};
use crate::NumericsError;

/// Standard LAPACK test ratio threshold (`ratio <= THRESH`).
pub const THRESH: f64 = 30.0;

/// IEEE-754 binary64 machine epsilon.
pub const EPS: f64 = f64::EPSILON;

/// Vector 1-norm: `sum_i |v_i|`.
pub fn vec_norm_1(v: &DVector) -> f64 {
    v.data.iter().map(|x| x.abs()).sum()
}

/// Vector Euclidean 2-norm: `sqrt(sum_i v_i^2)`.
pub fn vec_norm_2(v: &DVector) -> f64 {
    v.norm_l2()
}

/// Vector infinity-norm: `max_i |v_i|`.
pub fn vec_norm_inf(v: &DVector) -> f64 {
    v.data.iter().fold(0.0_f64, |acc, &x| acc.max(x.abs()))
}

/// Matrix 1-norm (maximum absolute column sum).
pub fn mat_norm_1(a: &DMatrix) -> f64 {
    let mut max_col = 0.0_f64;
    for c in 0..a.cols {
        let mut col_sum = 0.0_f64;
        for r in 0..a.rows {
            col_sum += a[(r, c)].abs();
        }
        if col_sum > max_col {
            max_col = col_sum;
        }
    }
    max_col
}

/// Matrix infinity-norm (maximum absolute row sum).
pub fn mat_norm_inf(a: &DMatrix) -> f64 {
    let mut max_row = 0.0_f64;
    for r in 0..a.rows {
        let mut row_sum = 0.0_f64;
        for c in 0..a.cols {
            row_sum += a[(r, c)].abs();
        }
        if row_sum > max_row {
            max_row = row_sum;
        }
    }
    max_row
}

/// Matrix Frobenius norm: `sqrt(sum_{i,j} a_{i,j}^2)`.
pub fn mat_norm_fro(a: &DMatrix) -> f64 {
    a.data.iter().map(|&x| x * x).sum::<f64>().sqrt()
}

/// Elementwise vector difference `a - b`.
pub fn vec_sub(a: &DVector, b: &DVector) -> Result<DVector, NumericsError> {
    if a.len() != b.len() {
        return Err(NumericsError::DimensionMismatch {
            expected: format!("{}", a.len()),
            got: format!("{}", b.len()),
        });
    }
    Ok(DVector::from_vec(
        a.data.iter().zip(&b.data).map(|(&x, &y)| x - y).collect(),
    ))
}

/// Elementwise matrix difference `a - b`.
pub fn mat_sub(a: &DMatrix, b: &DMatrix) -> Result<DMatrix, NumericsError> {
    if a.rows != b.rows || a.cols != b.cols {
        return Err(NumericsError::DimensionMismatch {
            expected: format!("{}x{}", a.rows, a.cols),
            got: format!("{}x{}", b.rows, b.cols),
        });
    }
    DMatrix::from_row_major(
        a.rows,
        a.cols,
        a.data.iter().zip(&b.data).map(|(&x, &y)| x - y).collect(),
    )
}

#[inline]
fn safe_ratio(numer: f64, denom: f64) -> f64 {
    if !numer.is_finite() {
        return f64::INFINITY;
    }
    if numer == 0.0 {
        return 0.0;
    }
    if denom == 0.0 || !denom.is_finite() {
        return f64::INFINITY;
    }
    numer / denom
}

/// Returns `true` if `ratio` is finite and within `THRESH`.
#[inline]
pub fn within_thresh(ratio: f64) -> bool {
    ratio.is_finite() && ratio <= THRESH
}

/// LAPACK-style linear solve residual ratio:
/// `||A x - b||_inf / (max(||A||_inf * ||x||_inf, ||b||_inf) * max(m, n, 1) * EPS)`.
pub fn solve_residual_ratio(
    a: &DMatrix,
    x: &DVector,
    b: &DVector,
) -> Result<f64, NumericsError> {
    let ax = a.mul_vec(x)?;
    let r = vec_sub(&ax, b)?;
    let r_norm = vec_norm_inf(&r);
    let scale = (mat_norm_inf(a) * vec_norm_inf(x)).max(vec_norm_inf(b));
    let n = a.rows.max(a.cols).max(1) as f64;
    Ok(safe_ratio(r_norm, scale * n * EPS))
}

/// LAPACK-style factorization backward error ratio (1-norm):
/// `||A - recon||_1 / (||A||_1 * max(m, n, 1) * EPS)`.
pub fn backward_factor_ratio(a: &DMatrix, recon: &DMatrix) -> Result<f64, NumericsError> {
    let diff = mat_sub(a, recon)?;
    let diff_norm = mat_norm_1(&diff);
    let a_norm = mat_norm_1(a);
    let n = a.rows.max(a.cols).max(1) as f64;
    Ok(safe_ratio(diff_norm, a_norm * n * EPS))
}

/// Factorization backward error ratio in Frobenius norm:
/// `||A - recon||_F / (||A||_F * max(m, n, 1) * EPS)`.
pub fn factor_residual_ratio_fro(a: &DMatrix, recon: &DMatrix) -> Result<f64, NumericsError> {
    let diff = mat_sub(a, recon)?;
    let diff_norm = mat_norm_fro(&diff);
    let a_norm = mat_norm_fro(a);
    let n = a.rows.max(a.cols).max(1) as f64;
    Ok(safe_ratio(diff_norm, a_norm * n * EPS))
}

/// LAPACK `dget03`-style inverse residual ratio:
/// `||A * A^{-1} - I||_1 / (max(n, 1) * ||A||_1 * ||A^{-1}||_1 * EPS)`.
pub fn inverse_residual_ratio(a: &DMatrix, a_inv: &DMatrix) -> Result<f64, NumericsError> {
    if a.rows != a.cols {
        return Err(NumericsError::NotSquare);
    }
    let prod = a.matmul(a_inv)?;
    let eye = DMatrix::identity(a.rows);
    let diff = mat_sub(&prod, &eye)?;
    let n = a.rows.max(1) as f64;
    let denom = n * mat_norm_1(a) * mat_norm_1(a_inv) * EPS;
    Ok(safe_ratio(mat_norm_1(&diff), denom))
}

/// LAPACK `dort01`-style column orthogonality ratio:
/// `||Q^T Q - I_k||_F / (max(m, k, 1) * EPS)`.
pub fn orthogonality_ratio(q: &DMatrix) -> Result<f64, NumericsError> {
    let qt = q.transpose();
    let qtq = qt.matmul(q)?;
    let eye = DMatrix::identity(q.cols);
    let diff = mat_sub(&qtq, &eye)?;
    let n = q.rows.max(q.cols).max(1) as f64;
    Ok(safe_ratio(mat_norm_fro(&diff), n * EPS))
}

/// Row orthogonality ratio for `V^T`:
/// `||Vt Vt^T - I_k||_F / (max(k, n, 1) * EPS)`.
pub fn row_orthogonality_ratio(vt: &DMatrix) -> Result<f64, NumericsError> {
    let v = vt.transpose();
    let vtv = vt.matmul(&v)?;
    let eye = DMatrix::identity(vt.rows);
    let diff = mat_sub(&vtv, &eye)?;
    let n = vt.rows.max(vt.cols).max(1) as f64;
    Ok(safe_ratio(mat_norm_fro(&diff), n * EPS))
}

/// Least-squares normal-equation optimality ratio:
/// `||A^T (A x - b)||_2 / (||A||_F * (||A||_F * ||x||_2 + ||b||_2) * max(m, n, 1) * EPS)`.
pub fn lstsq_normal_ratio(
    a: &DMatrix,
    x: &DVector,
    b: &DVector,
) -> Result<f64, NumericsError> {
    let ax = a.mul_vec(x)?;
    let r = vec_sub(&ax, b)?;
    let at_r = a.transpose().mul_vec(&r)?;
    let a_fro = mat_norm_fro(a);
    let denom_scale = a_fro * (a_fro * vec_norm_2(x) + vec_norm_2(b));
    let n = a.rows.max(a.cols).max(1) as f64;
    Ok(safe_ratio(vec_norm_2(&at_r), denom_scale * n * EPS))
}

/// Forward vector error ratio scaled by condition number:
/// `||x - x_ref||_inf / (scale * max(cond, 1) * max(n, 1) * EPS)`.
pub fn forward_vec_ratio(
    x: &DVector,
    x_ref: &DVector,
    cond: f64,
) -> Result<f64, NumericsError> {
    let diff = vec_sub(x, x_ref)?;
    let err = vec_norm_inf(&diff);
    let ref_norm = vec_norm_inf(x_ref);
    let scale = if ref_norm > 0.0 { ref_norm } else { 1.0 };
    let n = x.len().max(1) as f64;
    Ok(safe_ratio(err, scale * cond.max(1.0) * n * EPS))
}

/// Forward matrix error ratio scaled by condition number:
/// `||A - A_ref||_inf / (scale * max(cond, 1) * max(m, n, 1) * EPS)`.
pub fn forward_mat_ratio(
    a: &DMatrix,
    a_ref: &DMatrix,
    cond: f64,
) -> Result<f64, NumericsError> {
    let diff = mat_sub(a, a_ref)?;
    let err = mat_norm_inf(&diff);
    let ref_norm = mat_norm_inf(a_ref);
    let scale = if ref_norm > 0.0 { ref_norm } else { 1.0 };
    let n = a.rows.max(a.cols).max(1) as f64;
    Ok(safe_ratio(err, scale * cond.max(1.0) * n * EPS))
}

/// Forward scalar error ratio scaled by condition number:
/// `|actual - expected| / (scale * max(cond, 1) * max(scale_n, 1) * EPS)`.
pub fn forward_scalar_ratio(actual: f64, expected: f64, cond: f64, scale_n: usize) -> f64 {
    let err = (actual - expected).abs();
    let scale = if expected.abs() > 0.0 {
        expected.abs()
    } else {
        1.0
    };
    let n = scale_n.max(1) as f64;
    safe_ratio(err, scale * cond.max(1.0) * n * EPS)
}
