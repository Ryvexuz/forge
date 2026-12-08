//! Sparse CSR assembler, Preconditioned Conjugate Gradient, and dense SPD Cholesky solver.

use std::collections::BTreeMap;
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SolverError {
    DimensionMismatch,
    DofLimitExceeded,
    SingularSystem,
    DidNotConverge,
    InvalidInput(&'static str),
}

impl fmt::Display for SolverError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DimensionMismatch => write!(f, "matrix/vector dimension mismatch"),
            Self::DofLimitExceeded => write!(f, "DOF count exceeds max_dofs"),
            Self::SingularSystem => write!(f, "singular or non-positive-definite linear system"),
            Self::DidNotConverge => write!(f, "CG solver did not converge within max_iters"),
            Self::InvalidInput(m) => write!(f, "invalid FEM input: {m}"),
        }
    }
}

impl std::error::Error for SolverError {}

pub struct CsrBuilder {
    pub n: usize,
    rows: Vec<BTreeMap<usize, f64>>,
}

impl CsrBuilder {
    pub fn new(n: usize, max_dofs: usize) -> Result<Self, SolverError> {
        if n == 0 {
            return Err(SolverError::InvalidInput("empty DOF count"));
        }
        if n > max_dofs {
            return Err(SolverError::DofLimitExceeded);
        }
        Ok(Self { n, rows: vec![BTreeMap::new(); n] })
    }

    pub fn add_entry(&mut self, r: usize, c: usize, val: f64) {
        if val != 0.0 {
            *self.rows[r].entry(c).or_insert(0.0) += val;
        }
    }

    pub fn add_local_matrix(&mut self, dofs: &[usize], k_loc: &[f64]) {
        let m = dofs.len();
        for (i, &ri) in dofs.iter().enumerate() {
            for (j, &cj) in dofs.iter().enumerate() {
                let v = k_loc[i * m + j];
                if v != 0.0 {
                    self.add_entry(ri, cj, v);
                }
            }
        }
    }

    /// Eliminates fixed Dirichlet DOFs symmetrically (`K[d,:] = 0, K[:,d] = 0, K[d,d] = 1`, `rhs` updated).
    pub fn apply_dirichlet(&mut self, rhs: &mut [f64], bcs: &[(usize, f64)]) -> Result<(), SolverError> {
        if rhs.len() != self.n {
            return Err(SolverError::DimensionMismatch);
        }
        let mut fixed = vec![None::<f64>; self.n];
        for &(d, val) in bcs {
            if d >= self.n || !val.is_finite() {
                return Err(SolverError::InvalidInput("invalid Dirichlet BC"));
            }
            fixed[d] = Some(val);
        }
        for (r, row) in self.rows.iter().enumerate() {
            if fixed[r].is_some() {
                continue;
            }
            for (&c, &krc) in row {
                if let Some(val) = fixed[c] {
                    rhs[r] -= krc * val;
                }
            }
        }
        for r in 0..self.n {
            if let Some(val) = fixed[r] {
                self.rows[r].clear();
                self.rows[r].insert(r, 1.0);
                rhs[r] = val;
            } else {
                self.rows[r].retain(|&c, _| fixed[c].is_none());
            }
        }
        Ok(())
    }

    #[must_use]
    pub fn finish(self) -> CsrMatrix {
        let mut row_ptr = Vec::with_capacity(self.n + 1);
        let mut col_idx = Vec::new();
        let mut values = Vec::new();
        row_ptr.push(0);
        for row in self.rows {
            for (c, v) in row {
                col_idx.push(c);
                values.push(v);
            }
            row_ptr.push(col_idx.len());
        }
        CsrMatrix { n: self.n, row_ptr, col_idx, values }
    }
}

#[derive(Debug, Clone)]
pub struct CsrMatrix {
    pub n: usize,
    pub row_ptr: Vec<usize>,
    pub col_idx: Vec<usize>,
    pub values: Vec<f64>,
}

impl CsrMatrix {
    #[must_use]
    pub fn mul_vec(&self, x: &[f64]) -> Vec<f64> {
        let mut y = vec![0.0_f64; self.n];
        for r in 0..self.n {
            let mut sum = 0.0;
            for k in self.row_ptr[r]..self.row_ptr[r + 1] {
                sum += self.values[k] * x[self.col_idx[k]];
            }
            y[r] = sum;
        }
        y
    }

    /// Jacobi-preconditioned Conjugate Gradient solver for SPD sparse systems.
    pub fn solve_cg(&self, rhs: &[f64], max_iters: usize, tol: f64) -> Result<Vec<f64>, SolverError> {
        if rhs.len() != self.n {
            return Err(SolverError::DimensionMismatch);
        }
        let mut inv_diag = vec![0.0_f64; self.n];
        for r in 0..self.n {
            let mut d = 0.0;
            for k in self.row_ptr[r]..self.row_ptr[r + 1] {
                if self.col_idx[k] == r {
                    d = self.values[k];
                    break;
                }
            }
            if !d.is_finite() || d <= 1e-18 {
                return Err(SolverError::SingularSystem);
            }
            inv_diag[r] = 1.0 / d;
        }

        let mut x = vec![0.0_f64; self.n];
        let mut r_vec = rhs.to_vec();
        let b_norm = dot(&r_vec, &r_vec).sqrt().max(1.0);
        let mut z_vec: Vec<f64> = r_vec.iter().zip(&inv_diag).map(|(r, d)| r * d).collect();
        let mut p_vec = z_vec.clone();
        let mut rz_old = dot(&r_vec, &z_vec);
        if rz_old.sqrt() <= tol * b_norm {
            return Ok(x);
        }

        for _ in 0..max_iters {
            let ap = self.mul_vec(&p_vec);
            let denom = dot(&p_vec, &ap);
            if !denom.is_finite() || denom <= 1e-30 {
                return Err(SolverError::SingularSystem);
            }
            let alpha = rz_old / denom;
            for i in 0..self.n {
                x[i] += alpha * p_vec[i];
                r_vec[i] -= alpha * ap[i];
            }
            if dot(&r_vec, &r_vec).sqrt() <= tol * b_norm {
                return Ok(x);
            }
            for i in 0..self.n {
                z_vec[i] = r_vec[i] * inv_diag[i];
            }
            let rz_new = dot(&r_vec, &z_vec);
            let beta = rz_new / rz_old;
            for i in 0..self.n {
                p_vec[i] = z_vec[i] + beta * p_vec[i];
            }
            rz_old = rz_new;
        }
        Err(SolverError::DidNotConverge)
    }
}

/// Dense Gaussian elimination with partial pivoting for small/modal linear solves.
pub fn solve_dense(n: usize, a_in: &[f64], b_in: &[f64]) -> Result<Vec<f64>, SolverError> {
    if a_in.len() != n * n || b_in.len() != n {
        return Err(SolverError::DimensionMismatch);
    }
    let mut a = a_in.to_vec();
    let mut b = b_in.to_vec();
    for k in 0..n {
        let mut piv = k;
        let mut best = a[k * n + k].abs();
        for i in (k + 1)..n {
            let v = a[i * n + k].abs();
            if v > best {
                best = v;
                piv = i;
            }
        }
        if !best.is_finite() || best <= 1e-18 {
            return Err(SolverError::SingularSystem);
        }
        if piv != k {
            for j in k..n {
                a.swap(k * n + j, piv * n + j);
            }
            b.swap(k, piv);
        }
        let diag = a[k * n + k];
        for i in (k + 1)..n {
            let factor = a[i * n + k] / diag;
            if factor != 0.0 {
                for j in k..n {
                    a[i * n + j] -= factor * a[k * n + j];
                }
                b[i] -= factor * b[k];
            }
        }
    }
    let mut x = vec![0.0_f64; n];
    for i in (0..n).rev() {
        let mut sum = b[i];
        for j in (i + 1)..n {
            sum -= a[i * n + j] * x[j];
        }
        x[i] = sum / a[i * n + i];
    }
    Ok(x)
}

#[inline]
fn dot(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}
