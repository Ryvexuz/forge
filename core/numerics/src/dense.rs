//! Dense linear algebra: `DVector`, `DMatrix`, LU, Cholesky, QR, SVD, least squares, and symmetric eigensolvers.
//!
//! Primary decompositions (`lu`, `cholesky`, `solve_qr_least_squares`, `svd`, `lstsq`,
//! `symmetric_eigen_faer`) are backed by `faer` (0.24), with `*_std` reference
//! implementations preserved alongside for parity checks and benchmarking.

use crate::NumericsError;
use faer::linalg::matmul::matmul as faer_matmul;
use faer::linalg::solvers::{DenseSolveCore, Solve, SolveLstsq};
use faer::{Accum, MatMut, MatRef, Par, Side};

/// Fast dot product using runtime-dispatched AVX2+FMA on x86_64 with safe 4-way
/// unrolled scalar fallback. Every element is multiplied so non-finite inputs
/// always propagate into the sum.
#[inline]
fn dot_slice_f64(a: &[f64], b: &[f64]) -> f64 {
    debug_assert_eq!(a.len(), b.len());
    #[cfg(target_arch = "x86_64")]
    {
        if a.len() >= 16
            && std::arch::is_x86_feature_detected!("avx2")
            && std::arch::is_x86_feature_detected!("fma")
        {
            // SAFETY: AVX2 and FMA support was just verified at runtime.
            return unsafe { dot_slice_f64_avx2(a, b) };
        }
    }
    dot_slice_f64_scalar(a, b)
}

#[inline]
fn dot_slice_f64_scalar(a: &[f64], b: &[f64]) -> f64 {
    let mut s0 = 0.0;
    let mut s1 = 0.0;
    let mut s2 = 0.0;
    let mut s3 = 0.0;
    let (ac, ar) = a.as_chunks::<4>();
    let (bc, br) = b.as_chunks::<4>();
    for (x, y) in ac.iter().zip(bc.iter()) {
        s0 += x[0] * y[0];
        s1 += x[1] * y[1];
        s2 += x[2] * y[2];
        s3 += x[3] * y[3];
    }
    let mut sum = (s0 + s1) + (s2 + s3);
    for (&x, &y) in ar.iter().zip(br.iter()) {
        sum += x * y;
    }
    sum
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2", enable = "fma")]
unsafe fn dot_slice_f64_avx2(a: &[f64], b: &[f64]) -> f64 {
    use core::arch::x86_64::*;
    let len = a.len();
    let pa = a.as_ptr();
    let pb = b.as_ptr();
    let mut acc0 = _mm256_setzero_pd();
    let mut acc1 = _mm256_setzero_pd();
    let mut acc2 = _mm256_setzero_pd();
    let mut acc3 = _mm256_setzero_pd();
    let mut i = 0usize;
    while i + 16 <= len {
        // SAFETY: `i + 16 <= len`, so all 16 f64 elements at `pa.add(i)` and `pb.add(i)` are in bounds.
        unsafe {
            let a0 = _mm256_loadu_pd(pa.add(i));
            let b0 = _mm256_loadu_pd(pb.add(i));
            acc0 = _mm256_fmadd_pd(a0, b0, acc0);

            let a1 = _mm256_loadu_pd(pa.add(i + 4));
            let b1 = _mm256_loadu_pd(pb.add(i + 4));
            acc1 = _mm256_fmadd_pd(a1, b1, acc1);

            let a2 = _mm256_loadu_pd(pa.add(i + 8));
            let b2 = _mm256_loadu_pd(pb.add(i + 8));
            acc2 = _mm256_fmadd_pd(a2, b2, acc2);

            let a3 = _mm256_loadu_pd(pa.add(i + 12));
            let b3 = _mm256_loadu_pd(pb.add(i + 12));
            acc3 = _mm256_fmadd_pd(a3, b3, acc3);
        }
        i += 16;
    }
    acc0 = _mm256_add_pd(_mm256_add_pd(acc0, acc1), _mm256_add_pd(acc2, acc3));
    while i + 4 <= len {
        // SAFETY: `i + 4 <= len`, so 4 f64 elements at `pa.add(i)` and `pb.add(i)` are in bounds.
        unsafe {
            let av = _mm256_loadu_pd(pa.add(i));
            let bv = _mm256_loadu_pd(pb.add(i));
            acc0 = _mm256_fmadd_pd(av, bv, acc0);
        }
        i += 4;
    }
    let lo = _mm256_castpd256_pd128(acc0);
    let hi = _mm256_extractf128_pd(acc0, 1);
    let sum2 = _mm_add_pd(lo, hi);
    let shuf = _mm_unpackhi_pd(sum2, sum2);
    let mut sum = _mm_cvtsd_f64(_mm_add_sd(sum2, shuf));
    while i < len {
        // SAFETY: `i < len`, so both reads are in bounds.
        sum += unsafe { *pa.add(i) * *pb.add(i) };
        i += 1;
    }
    sum
}

// A few rounding operations in assembly may differ between mirrored entries.
// No absolute floor: a missing mirror must not pass just because the units are small.
pub(crate) fn check_cholesky_pair(a: f64, b: f64) -> Result<(), NumericsError> {
    if (a - b).abs() > (8.0 * f64::EPSILON) * a.abs().max(b.abs()) {
        return Err(NumericsError::NotPositiveDefinite);
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq)]
pub struct DVector {
    pub data: Vec<f64>,
}

impl DVector {
    pub fn zeros(n: usize) -> Self {
        Self { data: vec![0.0; n] }
    }

    pub fn from_vec(data: Vec<f64>) -> Self {
        Self { data }
    }

    pub fn len(&self) -> usize {
        self.data.len()
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    pub fn dot(&self, rhs: &Self) -> Result<f64, NumericsError> {
        if self.len() != rhs.len() {
            return Err(NumericsError::DimensionMismatch {
                expected: format!("{}", self.len()),
                got: format!("{}", rhs.len()),
            });
        }
        Ok(dot_slice_f64(&self.data, &rhs.data))
    }

    pub fn norm_l2(&self) -> f64 {
        dot_slice_f64(&self.data, &self.data).sqrt()
    }

    pub fn axpy(&mut self, alpha: f64, x: &Self) -> Result<(), NumericsError> {
        if self.len() != x.len() {
            return Err(NumericsError::DimensionMismatch {
                expected: format!("{}", self.len()),
                got: format!("{}", x.len()),
            });
        }
        for (y, xi) in self.data.iter_mut().zip(&x.data) {
            *y += alpha * xi;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DMatrix {
    pub rows: usize,
    pub cols: usize,
    /// Row-major storage.
    pub data: Vec<f64>,
}

impl DMatrix {
    pub fn zeros(rows: usize, cols: usize) -> Self {
        Self {
            rows,
            cols,
            data: vec![0.0; rows * cols],
        }
    }

    pub fn identity(n: usize) -> Self {
        let mut m = Self::zeros(n, n);
        for i in 0..n {
            m[(i, i)] = 1.0;
        }
        m
    }

    /// Construct a square diagonal matrix from a vector.
    pub fn from_diag(diag: &DVector) -> Self {
        let n = diag.len();
        let mut m = Self::zeros(n, n);
        for i in 0..n {
            m[(i, i)] = diag.data[i];
        }
        m
    }

    pub fn from_row_major(rows: usize, cols: usize, data: Vec<f64>) -> Result<Self, NumericsError> {
        if rows * cols != data.len() {
            return Err(NumericsError::DimensionMismatch {
                expected: format!("{}", rows * cols),
                got: format!("{}", data.len()),
            });
        }
        Ok(Self { rows, cols, data })
    }

    pub fn transpose(&self) -> Self {
        let mut out = Self::zeros(self.cols, self.rows);
        const TILE: usize = 32;
        for r0 in (0..self.rows).step_by(TILE) {
            let r_end = (r0 + TILE).min(self.rows);
            for c0 in (0..self.cols).step_by(TILE) {
                let c_end = (c0 + TILE).min(self.cols);
                for r in r0..r_end {
                    let src_row = r * self.cols;
                    for c in c0..c_end {
                        out.data[c * self.rows + r] = self.data[src_row + c];
                    }
                }
            }
        }
        out
    }

    pub fn matmul(&self, rhs: &Self) -> Result<Self, NumericsError> {
        self.matmul_faer(rhs)
    }

    pub fn matmul_faer(&self, rhs: &Self) -> Result<Self, NumericsError> {
        if self.cols != rhs.rows {
            return Err(NumericsError::DimensionMismatch {
                expected: format!("{}x*", self.cols),
                got: format!("{}x{}", rhs.rows, rhs.cols),
            });
        }
        let mut data = vec![0.0_f64; self.rows * rhs.cols];
        if self.rows > 0 && rhs.cols > 0 && self.cols > 0 {
            let a = self.as_faer_ref();
            let b = rhs.as_faer_ref();
            let c = MatMut::from_row_major_slice_mut(&mut data, self.rows, rhs.cols);
            faer_matmul(c, Accum::Replace, a, b, 1.0, Par::Seq);
        }
        Ok(Self {
            rows: self.rows,
            cols: rhs.cols,
            data,
        })
    }

    pub fn matmul_std(&self, rhs: &Self) -> Result<Self, NumericsError> {
        if self.cols != rhs.rows {
            return Err(NumericsError::DimensionMismatch {
                expected: format!("{}x*", self.cols),
                got: format!("{}x{}", rhs.rows, rhs.cols),
            });
        }
        let mut out = Self::zeros(self.rows, rhs.cols);
        for i in 0..self.rows {
            for k in 0..self.cols {
                let a = self[(i, k)];
                if a == 0.0 {
                    continue;
                }
                for j in 0..rhs.cols {
                    out[(i, j)] += a * rhs[(k, j)];
                }
            }
        }
        Ok(out)
    }

    #[inline]
    pub(crate) fn as_faer_ref(&self) -> MatRef<'_, f64> {
        MatRef::from_row_major_slice(&self.data, self.rows, self.cols)
    }

    #[inline]
    pub(crate) fn from_faer(mat: MatRef<'_, f64>) -> Self {
        let rows = mat.nrows();
        let cols = mat.ncols();
        let mut data = vec![0.0_f64; rows * cols];
        const TILE: usize = 32;
        for c0 in (0..cols).step_by(TILE) {
            let c_end = (c0 + TILE).min(cols);
            for r0 in (0..rows).step_by(TILE) {
                let r_end = (r0 + TILE).min(rows);
                for c in c0..c_end {
                    for r in r0..r_end {
                        data[r * cols + c] = mat[(r, c)];
                    }
                }
            }
        }
        Self { rows, cols, data }
    }

    pub fn mul_vec(&self, v: &DVector) -> Result<DVector, NumericsError> {
        if self.cols != v.len() {
            return Err(NumericsError::DimensionMismatch {
                expected: format!("{}", self.cols),
                got: format!("{}", v.len()),
            });
        }
        if v.data.iter().any(|x| !x.is_finite()) {
            return Err(NumericsError::InvalidInput(
                "matrix or vector contains non-finite values",
            ));
        }
        let cols = self.cols;
        let mut out = vec![0.0_f64; self.rows];
        if cols > 0 {
            let vx = &v.data;
            for (r, y_slot) in out.iter_mut().enumerate() {
                let row = &self.data[r * cols..(r + 1) * cols];
                let sum = dot_slice_f64(row, vx);
                if !sum.is_finite() {
                    if self.data.iter().any(|x| !x.is_finite()) {
                        return Err(NumericsError::InvalidInput(
                            "matrix or vector contains non-finite values",
                        ));
                    }
                    return Err(NumericsError::InvalidInput(
                        "mul_vec produced non-finite output",
                    ));
                }
                *y_slot = sum;
            }
        }
        Ok(DVector::from_vec(out))
    }

    /// LU decomposition with partial pivoting (`faer`-backed): `P * A = L * U`.
    pub fn lu(&self) -> Result<LuDecomposition, NumericsError> {
        self.lu_faer()
    }

    /// LU decomposition with partial pivoting using `faer`.
    pub fn lu_faer(&self) -> Result<LuDecomposition, NumericsError> {
        if self.rows != self.cols {
            return Err(NumericsError::NotSquare);
        }
        let n = self.rows;
        let mut max_abs = 0.0_f64;
        for &x in &self.data {
            if !x.is_finite() {
                return Err(NumericsError::InvalidInput(
                    "matrix contains non-finite values",
                ));
            }
            let ax = x.abs();
            if ax > max_abs {
                max_abs = ax;
            }
        }
        if n > 0 && max_abs == 0.0 {
            return Err(NumericsError::SingularMatrix);
        }
        let inner = self.as_faer_ref().partial_piv_lu();
        let u = inner.U();
        let pivot_tol = 1e-14 * max_abs;
        let mut diag_prod = 1.0_f64;
        for i in 0..n {
            let d = u[(i, i)];
            if !d.is_finite() || d.abs() <= pivot_tol {
                return Err(NumericsError::SingularMatrix);
            }
            diag_prod *= d;
        }
        let sign = perm_sign(inner.P().arrays().0);
        Ok(LuDecomposition {
            n,
            inner,
            det: sign * diag_prod,
        })
    }

    /// Reference `std`-only LU decomposition with partial pivoting (`P * A = L * U`).
    pub fn lu_std(&self) -> Result<LuDecompositionStd, NumericsError> {
        if self.rows != self.cols {
            return Err(NumericsError::NotSquare);
        }
        let n = self.rows;
        if self.data.iter().any(|x| !x.is_finite()) {
            return Err(NumericsError::InvalidInput("matrix contains non-finite values"));
        }
        let max_abs = self.data.iter().fold(0.0_f64, |acc, &x| acc.max(x.abs()));
        if n > 0 && max_abs == 0.0 {
            return Err(NumericsError::SingularMatrix);
        }
        let pivot_tol = 1e-14 * max_abs;
        let mut lu = self.clone();
        let mut perm: Vec<usize> = (0..n).collect();
        let mut sign = 1.0_f64;

        for k in 0..n {
            let mut pivot_row = k;
            let mut pivot_val = lu[(k, k)].abs();
            for i in (k + 1)..n {
                let v = lu[(i, k)].abs();
                if v > pivot_val {
                    pivot_val = v;
                    pivot_row = i;
                }
            }
            if pivot_val <= pivot_tol || !pivot_val.is_finite() {
                return Err(NumericsError::SingularMatrix);
            }
            if pivot_row != k {
                for j in 0..n {
                    let tmp = lu[(k, j)];
                    lu[(k, j)] = lu[(pivot_row, j)];
                    lu[(pivot_row, j)] = tmp;
                }
                perm.swap(k, pivot_row);
                sign = -sign;
            }
            let diag = lu[(k, k)];
            for i in (k + 1)..n {
                let factor = lu[(i, k)] / diag;
                lu[(i, k)] = factor;
                for j in (k + 1)..n {
                    lu[(i, j)] -= factor * lu[(k, j)];
                }
            }
        }
        Ok(LuDecompositionStd { n, lu, perm, sign })
    }

    pub fn solve_lu(&self, b: &DVector) -> Result<DVector, NumericsError> {
        self.solve_lu_faer(b)
    }

    pub fn solve_lu_faer(&self, b: &DVector) -> Result<DVector, NumericsError> {
        if self.rows != self.cols {
            return Err(NumericsError::NotSquare);
        }
        if self.rows != b.len() {
            return Err(NumericsError::DimensionMismatch {
                expected: format!("{}", self.rows),
                got: format!("{}", b.len()),
            });
        }
        if b.data.iter().any(|x| !x.is_finite()) {
            return Err(NumericsError::InvalidInput("rhs contains non-finite values"));
        }
        self.lu_faer()?.solve(b)
    }

    pub fn solve_lu_std(&self, b: &DVector) -> Result<DVector, NumericsError> {
        if b.data.iter().any(|x| !x.is_finite()) {
            return Err(NumericsError::InvalidInput("rhs contains non-finite values"));
        }
        self.lu_std()?.solve(b)
    }

    /// Determinant via partial-pivoted LU (`0.0` if singular).
    pub fn det(&self) -> Result<f64, NumericsError> {
        match self.lu() {
            Ok(lu) => Ok(lu.determinant()),
            Err(NumericsError::SingularMatrix) => Ok(0.0),
            Err(e) => Err(e),
        }
    }

    pub fn inverse(&self) -> Result<Self, NumericsError> {
        self.inverse_faer()
    }

    pub fn inverse_faer(&self) -> Result<Self, NumericsError> {
        let lu = self.lu_faer()?;
        let inv = lu.inner.inverse();
        Ok(Self::from_faer(inv.as_ref()))
    }

    pub fn inverse_std(&self) -> Result<Self, NumericsError> {
        let lu = self.lu_std()?;
        let n = lu.n;
        let mut inv = Self::zeros(n, n);
        for col in 0..n {
            let mut e = DVector::zeros(n);
            e.data[col] = 1.0;
            let x = lu.solve(&e)?;
            for row in 0..n {
                inv[(row, col)] = x.data[row];
            }
        }
        Ok(inv)
    }

    fn check_cholesky_matrix(&self) -> Result<(), NumericsError> {
        if self.rows != self.cols {
            return Err(NumericsError::NotSquare);
        }
        if self.data.iter().any(|x| !x.is_finite()) {
            return Err(NumericsError::InvalidInput("matrix contains non-finite values"));
        }
        for i in 0..self.rows {
            for j in 0..i {
                check_cholesky_pair(self[(i, j)], self[(j, i)])?;
            }
        }
        Ok(())
    }

    /// Cholesky decomposition `A = L * L^T` for a full symmetric positive definite matrix.
    /// Mirrored entries must agree within eight machine epsilons relative to
    /// the larger magnitude. The lower triangle is used after validation.
    pub fn cholesky(&self) -> Result<Self, NumericsError> {
        self.cholesky_faer()
    }

    /// `faer`-backed Cholesky decomposition `A = L * L^T`.
    pub fn cholesky_faer(&self) -> Result<Self, NumericsError> {
        self.check_cholesky_matrix()?;
        let n = self.rows;
        if n == 0 {
            return Ok(Self::zeros(0, 0));
        }
        let llt = self
            .as_faer_ref()
            .llt(Side::Lower)
            .map_err(|_| NumericsError::NotPositiveDefinite)?;
        let l_ref = llt.L();
        let mut out = Self::zeros(n, n);
        for i in 0..n {
            let d = l_ref[(i, i)];
            if !d.is_finite() || d <= 0.0 {
                return Err(NumericsError::NotPositiveDefinite);
            }
            for j in 0..=i {
                out[(i, j)] = l_ref[(i, j)];
            }
        }
        Ok(out)
    }

    /// Reference `std`-only Cholesky decomposition `A = L * L^T`.
    pub fn cholesky_std(&self) -> Result<Self, NumericsError> {
        self.check_cholesky_matrix()?;
        let n = self.rows;
        let mut l = Self::zeros(n, n);
        for i in 0..n {
            for j in 0..=i {
                let mut sum = self[(i, j)];
                for k in 0..j {
                    sum -= l[(i, k)] * l[(j, k)];
                }
                if i == j {
                    if sum <= 0.0 || !sum.is_finite() {
                        return Err(NumericsError::NotPositiveDefinite);
                    }
                    l[(i, j)] = sum.sqrt();
                } else {
                    let v = sum / l[(j, j)];
                    if !v.is_finite() {
                        return Err(NumericsError::NotPositiveDefinite);
                    }
                    l[(i, j)] = v;
                }
            }
        }
        Ok(l)
    }

    /// Solve `A x = b` with the full-matrix symmetry checks of [Self::cholesky].
    pub fn solve_cholesky(&self, b: &DVector) -> Result<DVector, NumericsError> {
        self.solve_cholesky_faer(b)
    }

    pub fn solve_cholesky_faer(&self, b: &DVector) -> Result<DVector, NumericsError> {
        if self.rows != self.cols {
            return Err(NumericsError::NotSquare);
        }
        if self.rows != b.len() {
            return Err(NumericsError::DimensionMismatch {
                expected: format!("{}", self.rows),
                got: format!("{}", b.len()),
            });
        }
        if b.data.iter().any(|x| !x.is_finite()) {
            return Err(NumericsError::InvalidInput("rhs contains non-finite values"));
        }
        self.check_cholesky_matrix()?;
        if self.rows == 0 {
            return Ok(DVector::zeros(0));
        }
        let llt = self
            .as_faer_ref()
            .llt(Side::Lower)
            .map_err(|_| NumericsError::NotPositiveDefinite)?;
        let mut out = b.data.clone();
        llt.solve_in_place(MatMut::from_column_major_slice_mut(&mut out, self.rows, 1));
        if out.iter().any(|v| !v.is_finite()) {
            return Err(NumericsError::NotPositiveDefinite);
        }
        Ok(DVector::from_vec(out))
    }

    pub fn solve_cholesky_std(&self, b: &DVector) -> Result<DVector, NumericsError> {
        if self.rows != b.len() {
            return Err(NumericsError::DimensionMismatch {
                expected: format!("{}", self.rows),
                got: format!("{}", b.len()),
            });
        }
        if b.data.iter().any(|x| !x.is_finite()) {
            return Err(NumericsError::InvalidInput("rhs contains non-finite values"));
        }
        let l = self.cholesky_std()?;
        let n = l.rows;
        let mut y = vec![0.0; n];
        for i in 0..n {
            let mut sum = b.data[i];
            for k in 0..i {
                sum -= l[(i, k)] * y[k];
            }
            y[i] = sum / l[(i, i)];
            if !y[i].is_finite() {
                return Err(NumericsError::NotPositiveDefinite);
            }
        }
        let mut x = vec![0.0; n];
        for i in (0..n).rev() {
            let mut sum = y[i];
            for k in (i + 1)..n {
                sum -= l[(k, i)] * x[k];
            }
            x[i] = sum / l[(i, i)];
            if !x[i].is_finite() {
                return Err(NumericsError::NotPositiveDefinite);
            }
        }
        Ok(DVector::from_vec(x))
    }

    /// Householder QR least-squares solve `min ||A x - b||_2` (`rows >= cols`, `faer`-backed).
    pub fn solve_qr_least_squares(&self, b: &DVector) -> Result<DVector, NumericsError> {
        self.solve_qr_least_squares_faer(b)
    }

    /// `faer`-backed QR least-squares solve `min ||A x - b||_2` (`rows >= cols`).
    pub fn solve_qr_least_squares_faer(&self, b: &DVector) -> Result<DVector, NumericsError> {
        if self.rows < self.cols {
            return Err(NumericsError::InvalidInput("QR least squares requires rows >= cols"));
        }
        if self.rows != b.len() {
            return Err(NumericsError::DimensionMismatch {
                expected: format!("{}", self.rows),
                got: format!("{}", b.len()),
            });
        }
        if b.data.iter().any(|x| !x.is_finite()) {
            return Err(NumericsError::InvalidInput(
                "matrix or rhs contains non-finite values",
            ));
        }
        let mut max_abs = 0.0_f64;
        for &x in &self.data {
            if !x.is_finite() {
                return Err(NumericsError::InvalidInput(
                    "matrix or rhs contains non-finite values",
                ));
            }
            let ax = x.abs();
            if ax > max_abs {
                max_abs = ax;
            }
        }
        if self.cols == 0 {
            return Ok(DVector::zeros(0));
        }
        if max_abs == 0.0 {
            return Err(NumericsError::SingularMatrix);
        }
        let qr = self.as_faer_ref().qr();
        let r = qr.R();
        let tol = 1e-14 * max_abs;
        for i in 0..self.cols {
            let d = r[(i, i)];
            if !d.is_finite() || d.abs() <= tol {
                return Err(NumericsError::SingularMatrix);
            }
        }
        let rhs = MatRef::from_column_major_slice(&b.data, self.rows, 1);
        let sol = qr.solve_lstsq(rhs);
        let mut x = Vec::with_capacity(self.cols);
        for i in 0..self.cols {
            let v = sol[(i, 0)];
            if !v.is_finite() {
                return Err(NumericsError::SingularMatrix);
            }
            x.push(v);
        }
        Ok(DVector::from_vec(x))
    }

    /// Reference `std`-only Householder QR least-squares solve `min ||A x - b||_2`.
    pub fn solve_qr_least_squares_std(&self, b: &DVector) -> Result<DVector, NumericsError> {
        if self.rows < self.cols {
            return Err(NumericsError::InvalidInput("QR least squares requires rows >= cols"));
        }
        if self.rows != b.len() {
            return Err(NumericsError::DimensionMismatch {
                expected: format!("{}", self.rows),
                got: format!("{}", b.len()),
            });
        }
        let m = self.rows;
        let n = self.cols;
        let mut r = self.clone();
        let mut qty = b.data.clone();

        for k in 0..n {
            let mut norm_x_sq = 0.0;
            for i in k..m {
                norm_x_sq += r[(i, k)] * r[(i, k)];
            }
            let norm_x = norm_x_sq.sqrt();
            if norm_x <= 1e-14 {
                return Err(NumericsError::SingularMatrix);
            }
            let alpha = if r[(k, k)] >= 0.0 { -norm_x } else { norm_x };
            let mut v = vec![0.0; m - k];
            v[0] = r[(k, k)] - alpha;
            for i in (k + 1)..m {
                v[i - k] = r[(i, k)];
            }
            let v_norm_sq: f64 = v.iter().map(|x| x * x).sum();
            if v_norm_sq <= 1e-30 {
                continue;
            }
            for j in k..n {
                let mut dot = 0.0;
                for i in k..m {
                    dot += v[i - k] * r[(i, j)];
                }
                let scale = 2.0 * dot / v_norm_sq;
                for i in k..m {
                    r[(i, j)] -= scale * v[i - k];
                }
            }
            let mut dot_b = 0.0;
            for i in k..m {
                dot_b += v[i - k] * qty[i];
            }
            let scale_b = 2.0 * dot_b / v_norm_sq;
            for i in k..m {
                qty[i] -= scale_b * v[i - k];
            }
        }

        let mut x = vec![0.0; n];
        for i in (0..n).rev() {
            let mut sum = qty[i];
            for j in (i + 1)..n {
                sum -= r[(i, j)] * x[j];
            }
            if r[(i, i)].abs() <= 1e-14 {
                return Err(NumericsError::SingularMatrix);
            }
            x[i] = sum / r[(i, i)];
        }
        Ok(DVector::from_vec(x))
    }

    /// `faer`-backed symmetric eigendecomposition: returns `(eigenvalues_sorted_asc, eigenvectors_columns)`.
    pub fn symmetric_eigen_faer(&self) -> Result<(DVector, Self), NumericsError> {
        if self.rows != self.cols {
            return Err(NumericsError::NotSquare);
        }
        if self.data.iter().any(|x| !x.is_finite()) {
            return Err(NumericsError::InvalidInput("matrix contains non-finite values"));
        }
        let n = self.rows;
        if n == 0 {
            return Ok((DVector::zeros(0), Self::zeros(0, 0)));
        }
        let evd = self
            .as_faer_ref()
            .self_adjoint_eigen(Side::Lower)
            .map_err(|_| NumericsError::DidNotConverge { iterations: 0 })?;
        let s = evd.S().column_vector();
        let evals: Vec<f64> = (0..n).map(|i| s[i]).collect();
        let evecs = Self::from_faer(evd.U());
        Ok((DVector::from_vec(evals), evecs))
    }

    /// Symmetric Jacobi eigensolver: returns `(eigenvalues_sorted_asc, eigenvectors_columns)`.
    pub fn symmetric_eigen_jacobi(
        &self,
        tol: f64,
        max_sweeps: usize,
    ) -> Result<(DVector, Self), NumericsError> {
        if self.rows != self.cols {
            return Err(NumericsError::NotSquare);
        }
        if self.data.iter().any(|x| !x.is_finite()) || !tol.is_finite() || tol <= 0.0 {
            return Err(NumericsError::InvalidInput("matrix or tol is non-finite / invalid"));
        }
        let n = self.rows;
        let mut a = self.clone();
        let mut v = Self::identity(n);
        if n <= 1 {
            let evals = if n == 1 { vec![a[(0, 0)]] } else { vec![] };
            return Ok((DVector::from_vec(evals), v));
        }

        for _sweep in 0..max_sweeps {
            let mut max_off = 0.0_f64;
            let mut p = 0;
            let mut q = 1;
            for i in 0..n {
                for j in (i + 1)..n {
                    let val = a[(i, j)].abs();
                    if val > max_off {
                        max_off = val;
                        p = i;
                        q = j;
                    }
                }
            }
            if max_off <= tol {
                let mut pairs: Vec<(f64, usize)> = (0..n).map(|i| (a[(i, i)], i)).collect();
                pairs.sort_by(|x, y| x.0.total_cmp(&y.0));
                let mut evals = Vec::with_capacity(n);
                let mut evecs = Self::zeros(n, n);
                for (new_c, (eval, old_c)) in pairs.into_iter().enumerate() {
                    evals.push(eval);
                    for row in 0..n {
                        evecs[(row, new_c)] = v[(row, old_c)];
                    }
                }
                return Ok((DVector::from_vec(evals), evecs));
            }

            let app = a[(p, p)];
            let aqq = a[(q, q)];
            let apq = a[(p, q)];
            let tau = (aqq - app) / (2.0 * apq);
            let t = if tau >= 0.0 {
                1.0 / (tau + (1.0 + tau * tau).sqrt())
            } else {
                -1.0 / (-tau + (1.0 + tau * tau).sqrt())
            };
            let c = 1.0 / (1.0 + t * t).sqrt();
            let s = t * c;

            a[(p, p)] = app - t * apq;
            a[(q, q)] = aqq + t * apq;
            a[(p, q)] = 0.0;
            a[(q, p)] = 0.0;
            for r in 0..n {
                if r != p && r != q {
                    let arp = a[(r, p)];
                    let arq = a[(r, q)];
                    a[(r, p)] = c * arp - s * arq;
                    a[(p, r)] = a[(r, p)];
                    a[(r, q)] = s * arp + c * arq;
                    a[(q, r)] = a[(r, q)];
                }
            }
            for r in 0..n {
                let vrp = v[(r, p)];
                let vrq = v[(r, q)];
                v[(r, p)] = c * vrp - s * vrq;
                v[(r, q)] = s * vrp + c * vrq;
            }
        }
        Err(NumericsError::DidNotConverge {
            iterations: max_sweeps,
        })
    }

    /// Thin Singular Value Decomposition (`faer`-backed):
    /// returns `(U, sigma, Vt)` where `A = U * DMatrix::from_diag(&sigma) * Vt`,
    /// `U` is `m x k`, `sigma` has length `k = min(m, n)` (non-negative, descending),
    /// and `Vt` is `k x n`, with `U^T U = I_k` and `Vt Vt^T = I_k`.
    pub fn svd(&self) -> Result<(Self, DVector, Self), NumericsError> {
        self.svd_faer()
    }

    /// `faer`-backed thin SVD.
    pub fn svd_faer(&self) -> Result<(Self, DVector, Self), NumericsError> {
        if self.data.iter().any(|x| !x.is_finite()) {
            return Err(NumericsError::InvalidInput("matrix contains non-finite values"));
        }
        let m = self.rows;
        let n = self.cols;
        if m == 0 || n == 0 {
            return Ok((Self::zeros(m, 0), DVector::zeros(0), Self::zeros(0, n)));
        }
        let svd = self
            .as_faer_ref()
            .thin_svd()
            .map_err(|_| NumericsError::DidNotConverge { iterations: 60 })?;
        let k = m.min(n);
        let s_col = svd.S().column_vector();
        let sigma: Vec<f64> = (0..k).map(|i| s_col[i]).collect();
        let u = Self::from_faer(svd.U());
        let vt = Self::from_faer(svd.V().transpose());
        Ok((u, DVector::from_vec(sigma), vt))
    }

    /// Reference `std`-only thin Singular Value Decomposition via one-sided Jacobi rotations.
    pub fn svd_std(&self) -> Result<(Self, DVector, Self), NumericsError> {
        if self.data.iter().any(|x| !x.is_finite()) {
            return Err(NumericsError::InvalidInput("matrix contains non-finite values"));
        }
        let m = self.rows;
        let n = self.cols;
        if m == 0 || n == 0 {
            return Ok((Self::zeros(m, 0), DVector::zeros(0), Self::zeros(0, n)));
        }
        if m < n {
            let (u_t, sigma, vt_t) = self.transpose().svd_std()?;
            return Ok((vt_t.transpose(), sigma, u_t.transpose()));
        }

        let scale = self.data.iter().fold(0.0_f64, |acc, &x| acc.max(x.abs()));
        if scale == 0.0 {
            let mut u = Self::zeros(m, n);
            for i in 0..n {
                u[(i, i)] = 1.0;
            }
            return Ok((u, DVector::zeros(n), Self::identity(n)));
        }

        let mut w = Self::from_row_major(
            m,
            n,
            self.data.iter().map(|&x| x / scale).collect(),
        )?;
        let mut v = Self::identity(n);
        let max_sweeps = 60_usize;
        let tol = (n.max(4) as f64) * f64::EPSILON;
        let mut converged = n <= 1;

        for _sweep in 0..max_sweeps {
            let mut rotated = false;
            for p in 0..n {
                for q in (p + 1)..n {
                    let mut alpha = 0.0_f64;
                    let mut beta = 0.0_f64;
                    let mut gamma = 0.0_f64;
                    for i in 0..m {
                        let wp = w[(i, p)];
                        let wq = w[(i, q)];
                        alpha += wp * wp;
                        beta += wq * wq;
                        gamma += wp * wq;
                    }
                    let anorm = alpha.sqrt();
                    let bnorm = beta.sqrt();
                    if anorm == 0.0 || bnorm == 0.0 {
                        continue;
                    }
                    if (gamma.abs() / anorm) / bnorm <= tol {
                        continue;
                    }
                    rotated = true;
                    let zeta = (beta - alpha) / (2.0 * gamma);
                    let t = if zeta >= 0.0 {
                        1.0 / (zeta + (1.0 + zeta * zeta).sqrt())
                    } else {
                        -1.0 / (-zeta + (1.0 + zeta * zeta).sqrt())
                    };
                    let c = 1.0 / (1.0 + t * t).sqrt();
                    let s = t * c;
                    for i in 0..m {
                        let wp = w[(i, p)];
                        let wq = w[(i, q)];
                        w[(i, p)] = c * wp - s * wq;
                        w[(i, q)] = s * wp + c * wq;
                    }
                    for i in 0..n {
                        let vp = v[(i, p)];
                        let vq = v[(i, q)];
                        v[(i, p)] = c * vp - s * vq;
                        v[(i, q)] = s * vp + c * vq;
                    }
                }
            }
            if !rotated {
                converged = true;
                break;
            }
        }
        if !converged {
            return Err(NumericsError::DidNotConverge {
                iterations: max_sweeps,
            });
        }

        let mut pairs: Vec<(f64, usize)> = (0..n)
            .map(|j| {
                let mut sq = 0.0_f64;
                for i in 0..m {
                    let val = w[(i, j)];
                    sq += val * val;
                }
                (sq.sqrt(), j)
            })
            .collect();
        pairs.sort_by(|a, b| b.0.total_cmp(&a.0));

        let sigma_max = pairs[0].0;
        let mut sigma = Vec::with_capacity(n);
        let mut u = Self::zeros(m, n);
        let mut vt = Self::zeros(n, n);

        for (new_j, &(s_val, old_j)) in pairs.iter().enumerate() {
            sigma.push(s_val * scale);
            for i in 0..n {
                vt[(new_j, i)] = v[(i, old_j)];
            }
            let mut placed = false;
            if s_val > 1e-10 * sigma_max && s_val > 0.0 {
                for i in 0..m {
                    u[(i, new_j)] = w[(i, old_j)] / s_val;
                }
                placed = true;
            } else if s_val > 0.0 {
                let mut cand: Vec<f64> = (0..m).map(|i| w[(i, old_j)] / s_val).collect();
                let norm = orthogonalize_against(&mut cand, &u, new_j);
                if norm > 0.5 {
                    for i in 0..m {
                        u[(i, new_j)] = cand[i] / norm;
                    }
                    placed = true;
                }
            }
            if !placed {
                let mut best_cand = vec![0.0; m];
                let mut best_norm = -1.0_f64;
                for e in 0..m {
                    let mut cand = vec![0.0; m];
                    cand[e] = 1.0;
                    let norm = orthogonalize_against(&mut cand, &u, new_j);
                    if norm > best_norm {
                        best_norm = norm;
                        best_cand = cand;
                        if norm > 0.9 {
                            break;
                        }
                    }
                }
                for i in 0..m {
                    u[(i, new_j)] = best_cand[i] / best_norm;
                }
            }
        }

        Ok((u, DVector::from_vec(sigma), vt))
    }

    /// Minimum-norm least-squares solution `min ||A x - b||_2` via thin SVD.
    ///
    /// Singular values `<= cutoff` are treated as zero, where `cutoff = rcond * sigma_max`
    /// for `rcond >= 0.0`, or `max(m, n) * f64::EPSILON * sigma_max` when `rcond < 0.0`.
    pub fn lstsq(&self, b: &DVector, rcond: f64) -> Result<DVector, NumericsError> {
        if self.rows != b.len() {
            return Err(NumericsError::DimensionMismatch {
                expected: format!("{}", self.rows),
                got: format!("{}", b.len()),
            });
        }
        if !rcond.is_finite() {
            return Err(NumericsError::InvalidInput("rcond must be finite"));
        }
        let (u, sigma, vt) = self.svd()?;
        let k = sigma.len();
        if k == 0 {
            return Ok(DVector::zeros(self.cols));
        }
        let sigma_max = sigma.data[0];
        let cutoff = if rcond < 0.0 {
            (self.rows.max(self.cols) as f64) * f64::EPSILON * sigma_max
        } else {
            rcond * sigma_max
        };

        let ut_b = u.transpose().mul_vec(b)?;
        let mut y = DVector::zeros(k);
        for i in 0..k {
            if sigma.data[i] > cutoff {
                y.data[i] = ut_b.data[i] / sigma.data[i];
            }
        }
        vt.transpose().mul_vec(&y)
    }
}

/// Two-pass Modified Gram-Schmidt orthogonalization of `cand` against `u[:, 0..ncols]`.
fn orthogonalize_against(cand: &mut [f64], u: &DMatrix, ncols: usize) -> f64 {
    let m = cand.len();
    for _pass in 0..2 {
        for col in 0..ncols {
            let mut dot = 0.0_f64;
            for i in 0..m {
                dot += cand[i] * u[(i, col)];
            }
            for i in 0..m {
                cand[i] -= dot * u[(i, col)];
            }
        }
    }
    cand.iter().map(|&x| x * x).sum::<f64>().sqrt()
}

impl core::ops::Index<(usize, usize)> for DMatrix {
    type Output = f64;
    #[inline]
    fn index(&self, (r, c): (usize, usize)) -> &f64 {
        &self.data[r * self.cols + c]
    }
}

impl core::ops::IndexMut<(usize, usize)> for DMatrix {
    #[inline]
    fn index_mut(&mut self, (r, c): (usize, usize)) -> &mut f64 {
        &mut self.data[r * self.cols + c]
    }
}

fn perm_sign(perm: &[usize]) -> f64 {
    let n = perm.len();
    let mut visited = vec![false; n];
    let mut sign = 1.0_f64;
    for i in 0..n {
        if visited[i] {
            continue;
        }
        let mut cycle_len = 0usize;
        let mut cur = i;
        while !visited[cur] {
            visited[cur] = true;
            cur = perm[cur];
            cycle_len += 1;
        }
        if cycle_len.is_multiple_of(2) {
            sign = -sign;
        }
    }
    sign
}

#[derive(Debug, Clone)]
pub struct LuDecomposition {
    n: usize,
    inner: faer::linalg::solvers::PartialPivLu<f64>,
    det: f64,
}

impl LuDecomposition {
    pub fn determinant(&self) -> f64 {
        self.det
    }

    pub fn solve(&self, b: &DVector) -> Result<DVector, NumericsError> {
        if self.n != b.len() {
            return Err(NumericsError::DimensionMismatch {
                expected: format!("{}", self.n),
                got: format!("{}", b.len()),
            });
        }
        if b.data.iter().any(|x| !x.is_finite()) {
            return Err(NumericsError::InvalidInput("rhs contains non-finite values"));
        }
        if self.n == 0 {
            return Ok(DVector::zeros(0));
        }
        let mut out = b.data.clone();
        self.inner
            .solve_in_place(MatMut::from_column_major_slice_mut(&mut out, self.n, 1));
        if out.iter().any(|v| !v.is_finite()) {
            return Err(NumericsError::SingularMatrix);
        }
        Ok(DVector::from_vec(out))
    }
}

#[derive(Debug, Clone)]
pub struct LuDecompositionStd {
    n: usize,
    lu: DMatrix,
    perm: Vec<usize>,
    sign: f64,
}

impl LuDecompositionStd {
    pub fn determinant(&self) -> f64 {
        let mut d = self.sign;
        for i in 0..self.n {
            d *= self.lu[(i, i)];
        }
        d
    }

    pub fn solve(&self, b: &DVector) -> Result<DVector, NumericsError> {
        if self.n != b.len() {
            return Err(NumericsError::DimensionMismatch {
                expected: format!("{}", self.n),
                got: format!("{}", b.len()),
            });
        }
        let mut x = vec![0.0; self.n];
        for i in 0..self.n {
            let mut sum = b.data[self.perm[i]];
            for j in 0..i {
                sum -= self.lu[(i, j)] * x[j];
            }
            x[i] = sum;
        }
        for i in (0..self.n).rev() {
            let mut sum = x[i];
            for j in (i + 1)..self.n {
                sum -= self.lu[(i, j)] * x[j];
            }
            x[i] = sum / self.lu[(i, i)];
        }
        Ok(DVector::from_vec(x))
    }
}
