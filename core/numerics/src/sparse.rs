//! Compressed Sparse Row (CSR) matrix, iterative solvers (CG, BiCGSTAB), and `faer` sparse direct solvers.

use crate::NumericsError;
use crate::dense::{DVector, check_cholesky_pair};
use faer::linalg::solvers::Solve;
use faer::sparse::linalg::solvers::{Llt, Lu, SymbolicLlt, SymbolicLu};
use faer::sparse::{SparseColMat, SymbolicSparseColMat, Triplet};
use faer::{MatMut, Side};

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
        let mut row_counts = vec![0usize; rows + 1];
        for &(r, c, v) in triplets {
            if r >= rows || c >= cols {
                return Err(NumericsError::InvalidInput("triplet index out of bounds"));
            }
            if !v.is_finite() {
                return Err(NumericsError::InvalidInput(
                    "triplet contains non-finite value",
                ));
            }
            row_counts[r + 1] += 1;
        }
        for r in 0..rows {
            row_counts[r + 1] += row_counts[r];
        }

        let total = triplets.len();
        let mut entries = vec![(0usize, 0.0_f64); total];
        let mut cursor = row_counts[..rows].to_vec();
        for &(r, c, v) in triplets {
            let pos = cursor[r];
            entries[pos] = (c, v);
            cursor[r] = pos + 1;
        }

        let mut row_ptr = Vec::with_capacity(rows + 1);
        let mut col_idx = Vec::with_capacity(total);
        let mut values: Vec<f64> = Vec::with_capacity(total);
        row_ptr.push(0);

        for r in 0..rows {
            let start = row_counts[r];
            let end = row_counts[r + 1];
            let slice = &mut entries[start..end];
            // Stable sort preserves triplet summation order for duplicate (r, c) entries.
            if slice.len() > 1 {
                slice.sort_by_key(|&(c, _)| c);
            }
            let mut prev_c: Option<usize> = None;
            for &(c, v) in slice.iter() {
                if prev_c == Some(c) {
                    if let Some(last) = values.last_mut() {
                        *last += v;
                        if !last.is_finite() {
                            return Err(NumericsError::InvalidInput(
                                "duplicate triplet sum overflowed",
                            ));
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

    /// Computes `out = self * x` assuming `self.values` and `x` were already validated finite
    /// and dimensions match (`out.len() == self.rows`, `x.len() == self.cols`).
    pub(crate) fn spmv_unchecked_into(
        &self,
        x: &[f64],
        out: &mut [f64],
    ) -> Result<(), NumericsError> {
        let values = &self.values;
        let col_idx = &self.col_idx;
        let row_ptr = &self.row_ptr;
        for (r, y_slot) in out.iter_mut().enumerate() {
            let start = row_ptr[r];
            let end = row_ptr[r + 1];
            let vals = &values[start..end];
            let cols = &col_idx[start..end];
            let mut sum = 0.0;
            for (&v, &c) in vals.iter().zip(cols.iter()) {
                sum += v * x[c];
            }
            if !sum.is_finite() {
                return Err(NumericsError::InvalidInput(
                    "sparse mul_vec produced non-finite output",
                ));
            }
            *y_slot = sum;
        }
        Ok(())
    }

    /// Computes `out = self * x` and returns `x^T * out`, fusing the dot product with SpMV.
    fn spmv_unchecked_into_with_dot(
        &self,
        x: &[f64],
        out: &mut [f64],
    ) -> Result<f64, NumericsError> {
        let values = &self.values;
        let col_idx = &self.col_idx;
        let row_ptr = &self.row_ptr;
        let mut x_dot_out = 0.0;
        for (r, (y_slot, &xr)) in out.iter_mut().zip(x.iter()).enumerate() {
            let start = row_ptr[r];
            let end = row_ptr[r + 1];
            let vals = &values[start..end];
            let cols = &col_idx[start..end];
            let mut sum = 0.0;
            for (&v, &c) in vals.iter().zip(cols.iter()) {
                sum += v * x[c];
            }
            if !sum.is_finite() {
                return Err(NumericsError::InvalidInput(
                    "sparse mul_vec produced non-finite output",
                ));
            }
            *y_slot = sum;
            x_dot_out += xr * sum;
        }
        Ok(x_dot_out)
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
        self.spmv_unchecked_into(&x.data, &mut y)?;
        Ok(DVector::from_vec(y))
    }

    fn inv_diagonal_spd(&self) -> Result<Vec<f64>, NumericsError> {
        let n = self.rows.min(self.cols);
        let mut inv_d = Vec::with_capacity(n);
        for r in 0..n {
            let mut diag = None;
            let start = self.row_ptr[r];
            let end = self.row_ptr[r + 1];
            let cols = &self.col_idx[start..end];
            let vals = &self.values[start..end];
            for (&c, &v) in cols.iter().zip(vals.iter()) {
                if c == r {
                    diag = Some(v);
                    break;
                }
            }
            let d = diag.ok_or(NumericsError::NotPositiveDefinite)?;
            if !d.is_finite() {
                return Err(NumericsError::InvalidInput(
                    "sparse matrix contains non-finite diagonal",
                ));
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
            return Err(NumericsError::InvalidInput(
                "cg_solve requires finite tol >= 0",
            ));
        }
        if self.values.iter().any(|v| !v.is_finite()) || b.data.iter().any(|v| !v.is_finite()) {
            return Err(NumericsError::InvalidInput(
                "sparse matrix or rhs contains non-finite values",
            ));
        }
        let n = self.rows;
        let inv_diag = self.inv_diagonal_spd()?;
        let mut x = vec![0.0_f64; n];
        let mut r = b.data.clone();
        let r_norm0 = r.iter().map(|v| v * v).sum::<f64>().sqrt();
        if r_norm0 <= tol {
            return Ok((DVector::from_vec(x), 0));
        }
        let mut z = vec![0.0_f64; n];
        let mut rz_old = 0.0;
        for i in 0..n {
            let zi = r[i] * inv_diag[i];
            z[i] = zi;
            rz_old += r[i] * zi;
        }
        if !rz_old.is_finite() || rz_old <= 0.0 {
            return Err(NumericsError::NotPositiveDefinite);
        }
        let mut p = z.clone();
        let mut ap = vec![0.0_f64; n];
        let tol_sq = tol * tol;

        for iter in 1..=max_iter {
            let p_ap = self.spmv_unchecked_into_with_dot(&p, &mut ap)?;
            if p_ap <= 0.0 || !p_ap.is_finite() {
                return Err(NumericsError::NotPositiveDefinite);
            }
            let alpha = rz_old / p_ap;
            if !alpha.is_finite() {
                return Err(NumericsError::NotPositiveDefinite);
            }
            let mut r_sq = 0.0;
            for i in 0..n {
                x[i] += alpha * p[i];
                let ri = r[i] - alpha * ap[i];
                r[i] = ri;
                r_sq += ri * ri;
            }
            if r_sq <= tol_sq && r_sq.sqrt() <= tol {
                return Ok((DVector::from_vec(x), iter));
            }
            let mut rz_new = 0.0;
            for i in 0..n {
                let ri = r[i];
                let zi = ri * inv_diag[i];
                z[i] = zi;
                rz_new += ri * zi;
            }
            if !rz_new.is_finite() || rz_new < 0.0 {
                return Err(NumericsError::NotPositiveDefinite);
            }
            let beta = rz_new / rz_old;
            if !beta.is_finite() {
                return Err(NumericsError::NotPositiveDefinite);
            }
            for i in 0..n {
                p[i] = z[i] + beta * p[i];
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
            return Err(NumericsError::InvalidInput(
                "bicgstab_solve requires finite tol >= 0",
            ));
        }
        if self.values.iter().any(|v| !v.is_finite()) || b.data.iter().any(|v| !v.is_finite()) {
            return Err(NumericsError::InvalidInput(
                "sparse matrix or rhs contains non-finite values",
            ));
        }
        let n = self.rows;
        let mut x = vec![0.0_f64; n];
        let mut r = b.data.clone();
        if r.iter().map(|v| v * v).sum::<f64>().sqrt() <= tol {
            return Ok((DVector::from_vec(x), 0));
        }
        let r_hat = r.clone();
        let mut rho_prev = 1.0_f64;
        let mut alpha = 1.0_f64;
        let mut omega = 1.0_f64;
        let mut v = vec![0.0_f64; n];
        let mut p = vec![0.0_f64; n];
        let mut s = vec![0.0_f64; n];
        let mut t = vec![0.0_f64; n];
        let tol_sq = tol * tol;

        for iter in 1..=max_iter {
            let rho: f64 = r_hat.iter().zip(&r).map(|(a, b)| a * b).sum();
            if !rho.is_finite() || rho.abs() <= 1e-30 {
                return Err(NumericsError::SingularMatrix);
            }
            let beta = (rho / rho_prev) * (alpha / omega);
            if !beta.is_finite() {
                return Err(NumericsError::SingularMatrix);
            }
            for i in 0..n {
                p[i] = r[i] + beta * (p[i] - omega * v[i]);
            }
            self.spmv_unchecked_into(&p, &mut v)?;
            let denom: f64 = r_hat.iter().zip(&v).map(|(a, b)| a * b).sum();
            if !denom.is_finite() || denom.abs() <= 1e-30 {
                return Err(NumericsError::SingularMatrix);
            }
            alpha = rho / denom;
            let mut s_sq = 0.0;
            for i in 0..n {
                let si = r[i] - alpha * v[i];
                s[i] = si;
                s_sq += si * si;
            }
            if s_sq <= tol_sq && s_sq.sqrt() <= tol {
                for i in 0..n {
                    x[i] += alpha * p[i];
                }
                return Ok((DVector::from_vec(x), iter));
            }
            self.spmv_unchecked_into(&s, &mut t)?;
            let mut tt = 0.0;
            let mut ts = 0.0;
            for i in 0..n {
                let ti = t[i];
                tt += ti * ti;
                ts += ti * s[i];
            }
            if !tt.is_finite() || tt <= 1e-30 {
                return Err(NumericsError::SingularMatrix);
            }
            omega = ts / tt;
            if !omega.is_finite() {
                return Err(NumericsError::SingularMatrix);
            }
            let mut r_sq = 0.0;
            let mut all_finite = true;
            for i in 0..n {
                let xi = x[i] + alpha * p[i] + omega * s[i];
                let ri = s[i] - omega * t[i];
                x[i] = xi;
                r[i] = ri;
                all_finite &= xi.is_finite() && ri.is_finite();
                r_sq += ri * ri;
            }
            if !all_finite {
                return Err(NumericsError::SingularMatrix);
            }
            if r_sq <= tol_sq && r_sq.sqrt() <= tol {
                return Ok((DVector::from_vec(x), iter));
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

    /// Returns `true` if the CSR structure is valid, strictly sorted per row (no duplicates),
    /// and every value is finite.
    pub(crate) fn is_strictly_sorted_finite(&self) -> Result<bool, NumericsError> {
        if self.values.iter().any(|v| !v.is_finite()) {
            return Err(NumericsError::InvalidInput(
                "sparse matrix contains non-finite values",
            ));
        }
        if self.row_ptr.len() != self.rows + 1
            || self.row_ptr.first() != Some(&0)
            || self.row_ptr.last() != Some(&self.col_idx.len())
            || self.col_idx.len() != self.values.len()
        {
            return Ok(false);
        }
        for r in 0..self.rows {
            let start = self.row_ptr[r];
            let end = self.row_ptr[r + 1];
            if start > end {
                return Ok(false);
            }
            let row_cols = &self.col_idx[start..end];
            let mut prev: Option<usize> = None;
            for &c in row_cols {
                if c >= self.cols {
                    return Ok(false);
                }
                if let Some(p) = prev
                    && c <= p
                {
                    return Ok(false);
                }
                prev = Some(c);
            }
        }
        Ok(true)
    }

    /// Direct O(nnz) CSR-to-CSC transpose for a validated strictly-sorted CSR matrix.
    fn to_faer_csc_sorted(&self) -> SparseColMat<usize, f64> {
        let nnz = self.values.len();
        let mut col_ptr = vec![0usize; self.cols + 1];
        for &c in &self.col_idx {
            col_ptr[c + 1] += 1;
        }
        for c in 0..self.cols {
            col_ptr[c + 1] += col_ptr[c];
        }
        let mut row_idx = vec![0usize; nnz];
        let mut csc_vals = vec![0.0_f64; nnz];
        let mut cursor = col_ptr[..self.cols].to_vec();
        for r in 0..self.rows {
            let start = self.row_ptr[r];
            let end = self.row_ptr[r + 1];
            for (&c, &v) in self.col_idx[start..end]
                .iter()
                .zip(&self.values[start..end])
            {
                let pos = cursor[c];
                row_idx[pos] = r;
                csc_vals[pos] = v;
                cursor[c] = pos + 1;
            }
        }
        let symbolic =
            SymbolicSparseColMat::new_checked(self.rows, self.cols, col_ptr, None, row_idx);
        SparseColMat::new(symbolic, csc_vals)
    }

    /// O(nnz) symmetry check comparing strictly-sorted CSR against its CSC transpose.
    pub(crate) fn check_symmetry_sorted_csc(
        &self,
        csc: &SparseColMat<usize, f64>,
    ) -> Result<(), NumericsError> {
        let (sym, csc_vals) = csc.parts();
        let col_ptr = sym.col_ptr();
        let row_idx = sym.row_idx();
        for i in 0..self.rows {
            let mut p = self.row_ptr[i];
            let p_end = self.row_ptr[i + 1];
            let mut q = col_ptr[i];
            let q_end = col_ptr[i + 1];
            while p < p_end && q < q_end {
                let c = self.col_idx[p];
                let r = row_idx[q];
                if c == r {
                    if c > i {
                        check_cholesky_pair(self.values[p], csc_vals[q])?;
                    }
                    p += 1;
                    q += 1;
                } else if c < r {
                    check_cholesky_pair(self.values[p], 0.0)?;
                    p += 1;
                } else {
                    check_cholesky_pair(0.0, csc_vals[q])?;
                    q += 1;
                }
            }
            while p < p_end {
                check_cholesky_pair(self.values[p], 0.0)?;
                p += 1;
            }
            while q < q_end {
                check_cholesky_pair(0.0, csc_vals[q])?;
                q += 1;
            }
        }
        Ok(())
    }

    pub(crate) fn to_faer_csc(&self) -> Result<(SparseColMat<usize, f64>, bool), NumericsError> {
        if self.is_strictly_sorted_finite()? {
            return Ok((self.to_faer_csc_sorted(), true));
        }
        let mut triplets = Vec::with_capacity(self.values.len());
        for r in 0..self.rows {
            for idx in self.row_ptr[r]..self.row_ptr[r + 1] {
                triplets.push(Triplet::new(r, self.col_idx[idx], self.values[idx]));
            }
        }
        let mat = SparseColMat::try_new_from_triplets(self.rows, self.cols, &triplets)
            .map_err(|_| NumericsError::InvalidInput("failed to build sparse matrix"))?;
        Ok((mat, false))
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
            return Err(NumericsError::InvalidInput(
                "rhs contains non-finite values",
            ));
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
            return Err(NumericsError::InvalidInput(
                "rhs contains non-finite values",
            ));
        }
        if self.rows == 0 {
            return Ok(DVector::zeros(0));
        }
        let (mat, _) = self.to_faer_csc()?;
        let symbolic =
            SymbolicLu::try_new(mat.symbolic()).map_err(|_| NumericsError::SingularMatrix)?;
        let lu = Lu::try_new_with_symbolic(symbolic, mat.as_ref())
            .map_err(|_| NumericsError::SingularMatrix)?;
        let mut out = b.data.clone();
        lu.solve_in_place(MatMut::from_column_major_slice_mut(&mut out, self.rows, 1));
        if out.iter().any(|v| !v.is_finite()) {
            return Err(NumericsError::SingularMatrix);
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
        let (mat, is_sorted) = matrix.to_faer_csc()?;
        if is_sorted {
            matrix.check_symmetry_sorted_csc(&mat)?;
        } else {
            // Check the assembled matrix so duplicate triplets are already summed.
            for entry in mat.triplet_iter() {
                if entry.row != entry.col {
                    let mirror = mat.get(entry.col, entry.row).copied().unwrap_or(0.0);
                    check_cholesky_pair(*entry.val, mirror)?;
                }
            }
        }
        let symbolic = SymbolicLlt::try_new(mat.symbolic(), Side::Lower)
            .map_err(|_| NumericsError::NotPositiveDefinite)?;
        let llt = Llt::try_new_with_symbolic(symbolic, mat.as_ref(), Side::Lower)
            .map_err(|_| NumericsError::NotPositiveDefinite)?;
        Ok(Self { n, llt })
    }

    /// Solve `A * x = b` in-place on `rhs_and_out` (already validated finite and of length `n`).
    pub(crate) fn solve_in_place_slice(&self, rhs_and_out: &mut [f64]) -> Result<(), NumericsError> {
        if self.n == 0 {
            return Ok(());
        }
        self.llt
            .solve_in_place(MatMut::from_column_major_slice_mut(rhs_and_out, self.n, 1));
        if rhs_and_out.iter().any(|v| !v.is_finite()) {
            return Err(NumericsError::NotPositiveDefinite);
        }
        Ok(())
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
            return Err(NumericsError::InvalidInput(
                "rhs contains non-finite values",
            ));
        }
        if self.n == 0 {
            return Ok(DVector::zeros(0));
        }
        let mut out = b.data.clone();
        self.solve_in_place_slice(&mut out)?;
        Ok(DVector::from_vec(out))
    }
}
