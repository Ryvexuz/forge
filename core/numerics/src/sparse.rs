//! Compressed Sparse Row (CSR) matrix, iterative solvers (CG, BiCGSTAB), and `faer` sparse direct solvers.

use crate::dense::{DVector, check_cholesky_pair};
use crate::NumericsError;
use faer::linalg::solvers::Solve;
use faer::sparse::linalg::solvers::{Llt, Lu, SymbolicLlt, SymbolicLu};
use faer::sparse::{SparseColMat, Triplet};
use faer::{Mat, Side};

#[derive(Debug, Clone, PartialEq)]
pub struct CsrMatrix {
    pub rows: usize,
    pub cols: usize,
    pub row_ptr: Vec<usize>,
    pub col_idx: Vec<usize>,
    pub values: Vec<f64>,
}

impl CsrMatrix {
    pub fn from_triplets(
        rows: usize,
        cols: usize,
        triplets: &[(usize, usize, f64)],
    ) -> Result<Self, NumericsError> {
        let mut row_items: Vec<Vec<(usize, f64)>> = vec![Vec::new(); rows];
        for &(r, c, v) in triplets {
            if r >= rows || c >= cols {
                return Err(NumericsError::InvalidInput("triplet index out of bounds"));
            }
            if !v.is_finite() {
                return Err(NumericsError::InvalidInput("triplet contains non-finite value"));
            }
            row_items[r].push((c, v));
        }

        let mut row_ptr = Vec::with_capacity(rows + 1);
        let mut col_idx = Vec::new();
        let mut values: Vec<f64> = Vec::new();
        row_ptr.push(0);

        for mut items in row_items {
            items.sort_by_key(|&(c, _)| c);
            let mut prev_c: Option<usize> = None;
            for (c, v) in items {
                if prev_c == Some(c) {
                    if let Some(last) = values.last_mut() {
                        *last += v;
                        if !last.is_finite() {
                            return Err(NumericsError::InvalidInput("duplicate triplet sum overflowed"));
                        }
                    }
                } else {
                    col_idx.push(c);
                    values.push(v);
                    prev_c = Some(c);
                }
            }
            row_ptr.push(col_idx.len());
        }

        Ok(Self {
            rows,
            cols,
            row_ptr,
            col_idx,
            values,
        })
    }

    pub fn mul_vec(&self, x: &DVector) -> Result<DVector, NumericsError> {
        if self.cols != x.len() {
            return Err(NumericsError::DimensionMismatch {
                expected: format!("{}", self.cols),
                got: format!("{}", x.len()),
            });
        }
        if self.values.iter().any(|v| !v.is_finite()) || x.data.iter().any(|v| !v.is_finite()) {
            return Err(NumericsError::InvalidInput(
                "sparse matrix or vector contains non-finite values",
            ));
        }
        let mut y = vec![0.0; self.rows];
        for r in 0..self.rows {
            let mut sum = 0.0;
            for idx in self.row_ptr[r]..self.row_ptr[r + 1] {
                sum += self.values[idx] * x.data[self.col_idx[idx]];
            }
            if !sum.is_finite() {
                return Err(NumericsError::InvalidInput("sparse mul_vec produced non-finite output"));
            }
            y[r] = sum;
        }
        Ok(DVector::from_vec(y))
    }

    fn inv_diagonal_spd(&self) -> Result<Vec<f64>, NumericsError> {
        let n = self.rows.min(self.cols);
        let mut inv_d = Vec::with_capacity(n);
        for r in 0..n {
            let mut diag = None;
            for idx in self.row_ptr[r]..self.row_ptr[r + 1] {
                if self.col_idx[idx] == r {
                    diag = Some(self.values[idx]);
                    break;
                }
            }
            let d = diag.ok_or(NumericsError::NotPositiveDefinite)?;
            if !d.is_finite() {
                return Err(NumericsError::InvalidInput("sparse matrix contains non-finite diagonal"));
            }
            if d <= 0.0 {
                return Err(NumericsError::NotPositiveDefinite);
            }
            let inv = 1.0 / d;
            if !inv.is_finite() {
                return Err(NumericsError::NotPositiveDefinite);
            }
            inv_d.push(inv);
        }
        Ok(inv_d)
    }

    /// Jacobi-preconditioned Conjugate Gradient for symmetric positive definite systems.
    pub fn cg_solve(
        &self,
        b: &DVector,
        tol: f64,
        max_iter: usize,
    ) -> Result<(DVector, usize), NumericsError> {
        if self.rows != self.cols {
            return Err(NumericsError::NotSquare);
        }
        if self.rows != b.len() {
            return Err(NumericsError::DimensionMismatch {
                expected: format!("{}", self.rows),
                got: format!("{}", b.len()),
            });
        }
        if !tol.is_finite() || tol < 0.0 {
            return Err(NumericsError::InvalidInput("cg_solve requires finite tol >= 0"));
        }
        if self.values.iter().any(|v| !v.is_finite()) || b.data.iter().any(|v| !v.is_finite()) {
            return Err(NumericsError::InvalidInput("sparse matrix or rhs contains non-finite values"));
        }
        let n = self.rows;
        let inv_diag = self.inv_diagonal_spd()?;
        let mut x = DVector::zeros(n);
        let mut r = b.clone();
        if r.norm_l2() <= tol {
            return Ok((x, 0));
        }
        let mut z = DVector::from_vec((0..n).map(|i| r.data[i] * inv_diag[i]).collect());
        let mut p = z.clone();
        let mut rz_old = r.dot(&z)?;
        if !rz_old.is_finite() || rz_old <= 0.0 {
            return Err(NumericsError::NotPositiveDefinite);
        }

        for iter in 1..=max_iter {
            let ap = self.mul_vec(&p)?;
            let p_ap = p.dot(&ap)?;
            if p_ap <= 0.0 || !p_ap.is_finite() {
                return Err(NumericsError::NotPositiveDefinite);
            }
            let alpha = rz_old / p_ap;
            if !alpha.is_finite() {
                return Err(NumericsError::NotPositiveDefinite);
            }
            x.axpy(alpha, &p)?;
            r.axpy(-alpha, &ap)?;
            if r.norm_l2() <= tol {
                return Ok((x, iter));
            }
            for i in 0..n {
                z.data[i] = r.data[i] * inv_diag[i];
            }
            let rz_new = r.dot(&z)?;
            if !rz_new.is_finite() || rz_new < 0.0 {
                return Err(NumericsError::NotPositiveDefinite);
            }
            let beta = rz_new / rz_old;
            if !beta.is_finite() {
                return Err(NumericsError::NotPositiveDefinite);
            }
            for i in 0..n {
                p.data[i] = z.data[i] + beta * p.data[i];
            }
            rz_old = rz_new;
        }
        Err(NumericsError::DidNotConverge {
            iterations: max_iter,
        })
    }

    /// BiCGSTAB solver for general non-symmetric square sparse systems.
    pub fn bicgstab_solve(
        &self,
        b: &DVector,
        tol: f64,
        max_iter: usize,
    ) -> Result<(DVector, usize), NumericsError> {
        if self.rows != self.cols {
            return Err(NumericsError::NotSquare);
        }
        if self.rows != b.len() {
            return Err(NumericsError::DimensionMismatch {
                expected: format!("{}", self.rows),
                got: format!("{}", b.len()),
            });
        }
        if !tol.is_finite() || tol < 0.0 {
            return Err(NumericsError::InvalidInput("bicgstab_solve requires finite tol >= 0"));
        }
        if self.values.iter().any(|v| !v.is_finite()) || b.data.iter().any(|v| !v.is_finite()) {
            return Err(NumericsError::InvalidInput("sparse matrix or rhs contains non-finite values"));
        }
        let n = self.rows;
        let mut x = DVector::zeros(n);
        let mut r = b.clone();
        if r.norm_l2() <= tol {
            return Ok((x, 0));
        }
        let r_hat = r.clone();
        let mut rho_prev = 1.0_f64;
        let mut alpha = 1.0_f64;
        let mut omega = 1.0_f64;
        let mut v = DVector::zeros(n);
        let mut p = DVector::zeros(n);

        for iter in 1..=max_iter {
            let rho = r_hat.dot(&r)?;
            if !rho.is_finite() || rho.abs() <= 1e-30 {
                return Err(NumericsError::SingularMatrix);
            }
            let beta = (rho / rho_prev) * (alpha / omega);
            if !beta.is_finite() {
                return Err(NumericsError::SingularMatrix);
            }
            for i in 0..n {
                p.data[i] = r.data[i] + beta * (p.data[i] - omega * v.data[i]);
            }
            v = self.mul_vec(&p)?;
            let denom = r_hat.dot(&v)?;
            if !denom.is_finite() || denom.abs() <= 1e-30 {
                return Err(NumericsError::SingularMatrix);
            }
            alpha = rho / denom;
            let mut s = DVector::zeros(n);
            for i in 0..n {
                s.data[i] = r.data[i] - alpha * v.data[i];
            }
            if s.norm_l2() <= tol {
                x.axpy(alpha, &p)?;
                return Ok((x, iter));
            }
            let t = self.mul_vec(&s)?;
            let tt = t.dot(&t)?;
            if !tt.is_finite() || tt <= 1e-30 {
                return Err(NumericsError::SingularMatrix);
            }
            omega = t.dot(&s)? / tt;
            if !omega.is_finite() {
                return Err(NumericsError::SingularMatrix);
            }
            for i in 0..n {
                x.data[i] += alpha * p.data[i] + omega * s.data[i];
                r.data[i] = s.data[i] - omega * t.data[i];
            }
            if !x.data.iter().all(|xi| xi.is_finite()) || !r.data.iter().all(|ri| ri.is_finite()) {
                return Err(NumericsError::SingularMatrix);
            }
            if r.norm_l2() <= tol {
                return Ok((x, iter));
            }
            if omega.abs() <= 1e-30 {
                return Err(NumericsError::SingularMatrix);
            }
            rho_prev = rho;
        }

        Err(NumericsError::DidNotConverge {
            iterations: max_iter,
        })
    }

    fn to_faer_csc(&self) -> Result<SparseColMat<usize, f64>, NumericsError> {
        if self.values.iter().any(|v| !v.is_finite()) {
            return Err(NumericsError::InvalidInput(
                "sparse matrix contains non-finite values",
            ));
        }
        let mut triplets = Vec::with_capacity(self.values.len());
        for r in 0..self.rows {
            for idx in self.row_ptr[r]..self.row_ptr[r + 1] {
                triplets.push(Triplet::new(r, self.col_idx[idx], self.values[idx]));
            }
        }
        SparseColMat::try_new_from_triplets(self.rows, self.cols, &triplets)
            .map_err(|_| NumericsError::InvalidInput("failed to build sparse matrix"))
    }

    /// Direct sparse Cholesky (`LL^T`) solve via `faer` for symmetric positive definite systems.
    pub fn cholesky_solve_faer(&self, b: &DVector) -> Result<DVector, NumericsError> {
        if self.rows != self.cols {
            return Err(NumericsError::NotSquare);
        }
        if self.rows != b.len() {
            return Err(NumericsError::DimensionMismatch {
                expected: format!("{}", self.rows),
                got: format!("{}", b.len()),
            });
        }
        if b.data.iter().any(|v| !v.is_finite()) {
            return Err(NumericsError::InvalidInput("rhs contains non-finite values"));
        }
        if self.rows == 0 {
            return Ok(DVector::zeros(0));
        }
        let factor = SparseCholeskyFactor::factorize(self)?;
        factor.solve(b)
    }

    /// Direct sparse LU solve via `faer` for general square sparse systems.
    pub fn lu_solve_faer(&self, b: &DVector) -> Result<DVector, NumericsError> {
        if self.rows != self.cols {
            return Err(NumericsError::NotSquare);
        }
        if self.rows != b.len() {
            return Err(NumericsError::DimensionMismatch {
                expected: format!("{}", self.rows),
                got: format!("{}", b.len()),
            });
        }
        if b.data.iter().any(|v| !v.is_finite()) {
            return Err(NumericsError::InvalidInput("rhs contains non-finite values"));
        }
        if self.rows == 0 {
            return Ok(DVector::zeros(0));
        }
        let mat = self.to_faer_csc()?;
        let symbolic =
            SymbolicLu::try_new(mat.symbolic()).map_err(|_| NumericsError::SingularMatrix)?;
        let lu = Lu::try_new_with_symbolic(symbolic, mat.as_ref())
            .map_err(|_| NumericsError::SingularMatrix)?;
        let rhs = Mat::from_fn(self.rows, 1, |r, _| b.data[r]);
        let sol = lu.solve(rhs.as_ref());
        let mut out = Vec::with_capacity(self.rows);
        for r in 0..self.rows {
            let v = sol[(r, 0)];
            if !v.is_finite() {
                return Err(NumericsError::SingularMatrix);
            }
            out.push(v);
        }
        Ok(DVector::from_vec(out))
    }
}

/// Reusable `faer` sparse Cholesky (`LL^T`) factorization for repeated SPD solves.
pub struct SparseCholeskyFactor {
    n: usize,
    llt: Llt<usize, f64>,
}

impl SparseCholeskyFactor {
    /// Compute symbolic + numeric `LL^T` factorization of a square symmetric positive definite CSR matrix.
    /// Both triangles must be supplied. Missing entries are zero and mirrored
    /// values have the same relative roundoff allowance as dense Cholesky.
    pub fn factorize(matrix: &CsrMatrix) -> Result<Self, NumericsError> {
        if matrix.rows != matrix.cols {
            return Err(NumericsError::NotSquare);
        }
        let n = matrix.rows;
        let mat = matrix.to_faer_csc()?;
        // Check the assembled matrix so duplicate triplets are already summed.
        for entry in mat.triplet_iter() {
            if entry.row != entry.col {
                let mirror = mat.get(entry.col, entry.row).copied().unwrap_or(0.0);
                check_cholesky_pair(*entry.val, mirror)?;
            }
        }
        let symbolic = SymbolicLlt::try_new(mat.symbolic(), Side::Lower)
            .map_err(|_| NumericsError::NotPositiveDefinite)?;
        let llt = Llt::try_new_with_symbolic(symbolic, mat.as_ref(), Side::Lower)
            .map_err(|_| NumericsError::NotPositiveDefinite)?;
        Ok(Self { n, llt })
    }

    /// Solve `A * x = b` using the precomputed `LL^T` factor.
    pub fn solve(&self, b: &DVector) -> Result<DVector, NumericsError> {
        if self.n != b.len() {
            return Err(NumericsError::DimensionMismatch {
                expected: format!("{}", self.n),
                got: format!("{}", b.len()),
            });
        }
        if b.data.iter().any(|v| !v.is_finite()) {
            return Err(NumericsError::InvalidInput("rhs contains non-finite values"));
        }
        if self.n == 0 {
            return Ok(DVector::zeros(0));
        }
        let rhs = Mat::from_fn(self.n, 1, |r, _| b.data[r]);
        let sol = self.llt.solve(rhs.as_ref());
        let mut out = Vec::with_capacity(self.n);
        for r in 0..self.n {
            let v = sol[(r, 0)];
            if !v.is_finite() {
                return Err(NumericsError::NotPositiveDefinite);
            }
            out.push(v);
        }
        Ok(DVector::from_vec(out))
    }
}
