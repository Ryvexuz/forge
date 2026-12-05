//! Compressed Sparse Row (CSR) matrix and iterative solvers (CG, BiCGSTAB).

use crate::dense::DVector;
use crate::NumericsError;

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
            row_items[r].push((c, v));
        }

        let mut row_ptr = Vec::with_capacity(rows + 1);
        let mut col_idx = Vec::new();
        let mut values = Vec::new();
        row_ptr.push(0);

        for mut items in row_items {
            items.sort_by_key(|&(c, _)| c);
            let mut prev_c: Option<usize> = None;
            for (c, v) in items {
                if prev_c == Some(c) {
                    if let Some(last) = values.last_mut() {
                        *last += v;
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
        let mut y = vec![0.0; self.rows];
        for r in 0..self.rows {
            let mut sum = 0.0;
            for idx in self.row_ptr[r]..self.row_ptr[r + 1] {
                sum += self.values[idx] * x.data[self.col_idx[idx]];
            }
            y[r] = sum;
        }
        Ok(DVector::from_vec(y))
    }

    fn diagonal(&self) -> Vec<f64> {
        let n = self.rows.min(self.cols);
        let mut d = vec![1.0; n];
        for r in 0..n {
            for idx in self.row_ptr[r]..self.row_ptr[r + 1] {
                if self.col_idx[idx] == r && self.values[idx].abs() > 1e-15 {
                    d[r] = self.values[idx];
                    break;
                }
            }
        }
        d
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
        let n = self.rows;
        let inv_diag: Vec<f64> = self.diagonal().into_iter().map(|d| 1.0 / d).collect();
        let mut x = DVector::zeros(n);
        let mut r = b.clone();
        if r.norm_l2() <= tol {
            return Ok((x, 0));
        }
        let mut z = DVector::from_vec((0..n).map(|i| r.data[i] * inv_diag[i]).collect());
        let mut p = z.clone();
        let mut rz_old = r.dot(&z)?;

        for iter in 1..=max_iter {
            let ap = self.mul_vec(&p)?;
            let p_ap = p.dot(&ap)?;
            if p_ap <= 0.0 || !p_ap.is_finite() {
                return Err(NumericsError::NotPositiveDefinite);
            }
            let alpha = rz_old / p_ap;
            x.axpy(alpha, &p)?;
            r.axpy(-alpha, &ap)?;
            if r.norm_l2() <= tol {
                return Ok((x, iter));
            }
            for i in 0..n {
                z.data[i] = r.data[i] * inv_diag[i];
            }
            let rz_new = r.dot(&z)?;
            let beta = rz_new / rz_old;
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
            if rho.abs() <= 1e-30 {
                return Err(NumericsError::SingularMatrix);
            }
            let beta = (rho / rho_prev) * (alpha / omega);
            for i in 0..n {
                p.data[i] = r.data[i] + beta * (p.data[i] - omega * v.data[i]);
            }
            v = self.mul_vec(&p)?;
            let denom = r_hat.dot(&v)?;
            if denom.abs() <= 1e-30 {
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
            if tt <= 1e-30 {
                return Err(NumericsError::SingularMatrix);
            }
            omega = t.dot(&s)? / tt;
            for i in 0..n {
                x.data[i] += alpha * p.data[i] + omega * s.data[i];
                r.data[i] = s.data[i] - omega * t.data[i];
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
}
