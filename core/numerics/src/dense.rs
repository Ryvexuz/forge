//! Dense linear algebra: `DVector`, `DMatrix`, LU, Cholesky, QR, SVD, least squares, and symmetric eigensolvers.
//!
//! Primary decompositions (`lu`, `cholesky`, `solve_qr_least_squares`, `svd`, `lstsq`,
//! `symmetric_eigen_faer`) are backed by `faer` (0.24), with `*_std` reference
//! implementations preserved alongside for parity checks and benchmarking.

use crate::NumericsError;
use faer::linalg::solvers::{DenseSolveCore, Solve, SolveLstsq};
use faer::{Mat, MatRef, Side};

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
        Ok(self.data.iter().zip(&rhs.data).map(|(a, b)| a * b).sum())
    }

    pub fn norm_l2(&self) -> f64 {
        self.data.iter().map(|x| x * x).sum::<f64>().sqrt()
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
        for r in 0..self.rows {
            for c in 0..self.cols {
                out[(c, r)] = self[(r, c)];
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
        let a = self.to_faer();
        let b = rhs.to_faer();
        Ok(Self::from_faer((&a * &b).as_ref()))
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
    pub(crate) fn to_faer(&self) -> Mat<f64> {
        Mat::from_fn(self.rows, self.cols, |r, c| self[(r, c)])
    }

    #[inline]
    pub(crate) fn from_faer(mat: MatRef<'_, f64>) -> Self {
        let rows = mat.nrows();
        let cols = mat.ncols();
        let mut data = Vec::with_capacity(rows * cols);
        for r in 0..rows {
            for c in 0..cols {
                data.push(mat[(r, c)]);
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
        if self.data.iter().any(|x| !x.is_finite()) || v.data.iter().any(|x| !x.is_finite()) {
            return Err(NumericsError::InvalidInput(
                "matrix or vector contains non-finite values",
            ));
        }
        let mut out = DVector::zeros(self.rows);
        for r in 0..self.rows {
            let mut sum = 0.0;
            for c in 0..self.cols {
                sum += self[(r, c)] * v.data[c];
            }
            if !sum.is_finite() {
                return Err(NumericsError::InvalidInput("mul_vec produced non-finite output"));
            }
            out.data[r] = sum;
        }
        Ok(out)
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
        if self.data.iter().any(|x| !x.is_finite()) {
            return Err(NumericsError::InvalidInput("matrix contains non-finite values"));
        }
        let max_abs = self.data.iter().fold(0.0_f64, |acc, &x| acc.max(x.abs()));
        if n > 0 && max_abs == 0.0 {
            return Err(NumericsError::SingularMatrix);
        }
        let mat = self.to_faer();
        let inner = mat.partial_piv_lu();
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
        let mat = self.to_faer();
        let llt = mat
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
        let mat = self.to_faer();
        let llt = mat
            .llt(Side::Lower)
            .map_err(|_| NumericsError::NotPositiveDefinite)?;
        let rhs = vec_to_faer_col(b);
        let x = llt.solve(rhs.as_ref());
        let out = faer_col_to_vec(x.as_ref());
        if out.data.iter().any(|v| !v.is_finite()) {
            return Err(NumericsError::NotPositiveDefinite);
        }
        Ok(out)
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
        if self.data.iter().any(|x| !x.is_finite()) || b.data.iter().any(|x| !x.is_finite()) {
            return Err(NumericsError::InvalidInput("matrix or rhs contains non-finite values"));
        }
        let max_abs = self.data.iter().fold(0.0_f64, |acc, &x| acc.max(x.abs()));
        if self.cols == 0 {
            return Ok(DVector::zeros(0));
        }
        if max_abs == 0.0 {
            return Err(NumericsError::SingularMatrix);
        }
        let mat = self.to_faer();
        let qr = mat.qr();
        let r = qr.R();
        let tol = 1e-14 * max_abs;
        for i in 0..self.cols {
            let d = r[(i, i)];
            if !d.is_finite() || d.abs() <= tol {
                return Err(NumericsError::SingularMatrix);
            }
        }
        let rhs = vec_to_faer_col(b);
        let sol = qr.solve_lstsq(rhs.as_ref());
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
        let mat = self.to_faer();
        let evd = mat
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
        let mat = self.to_faer();
        let svd = mat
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

#[inline]
fn vec_to_faer_col(v: &DVector) -> Mat<f64> {
    Mat::from_fn(v.len(), 1, |r, _| v.data[r])
}

#[inline]
fn faer_col_to_vec(col: MatRef<'_, f64>) -> DVector {
    DVector::from_vec((0..col.nrows()).map(|r| col[(r, 0)]).collect())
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
        let rhs = vec_to_faer_col(b);
        let sol = self.inner.solve(rhs.as_ref());
        let out = faer_col_to_vec(sol.as_ref());
        if out.data.iter().any(|v| !v.is_finite()) {
            return Err(NumericsError::SingularMatrix);
        }
        Ok(out)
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
