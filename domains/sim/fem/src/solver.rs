//! Sparse CSR assembler, `faer` direct sparse/dense solvers, and Preconditioned Conjugate Gradient.

use numerics::dense::{DMatrix, DVector};
use numerics::sparse::{CsrMatrix as NumericsCsr, SparseCholeskyFactor};
use numerics::NumericsError;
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

    /// Solve and recover K u - f on the constrained DOFs, in boundary-condition order.
    /// Only those original rows are needed after symmetric elimination.
    pub fn solve_with_reactions(
        mut self,
        mut rhs: Vec<f64>,
        bcs: &[(usize, f64)],
    ) -> Result<(Vec<f64>, Vec<f64>), SolverError> {
        if rhs.len() != self.n {
            return Err(SolverError::DimensionMismatch);
        }
        let mut constrained = Vec::with_capacity(bcs.len());
        let mut seen = vec![false; self.n];
        for &(dof, _) in bcs {
            if dof >= self.n || seen[dof] || !rhs[dof].is_finite() {
                return Err(SolverError::InvalidInput("invalid or repeated constrained DOF"));
            }
            seen[dof] = true;
            constrained.push((self.rows[dof].clone(), rhs[dof]));
        }
        self.apply_dirichlet(&mut rhs, bcs)?;
        let u = self.finish().solve_direct(&rhs)?;
        let mut reactions = Vec::with_capacity(bcs.len());
        for (row, load) in constrained {
            let force = row.iter().map(|(&j, &k)| k * u[j]).sum::<f64>() - load;
            if !force.is_finite() {
                return Err(SolverError::InvalidInput("non-finite reaction"));
            }
            reactions.push(force);
        }
        Ok((u, reactions))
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
            if !rhs[r].is_finite() {
                return Err(SolverError::InvalidInput("rhs contains non-finite value"));
            }
            for (&c, &krc) in row {
                if !krc.is_finite() {
                    return Err(SolverError::InvalidInput("matrix contains non-finite entry"));
                }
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
                for &v in self.rows[r].values() {
                    if !v.is_finite() {
                        return Err(SolverError::InvalidInput("matrix contains non-finite entry"));
                    }
                }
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
        if !tol.is_finite() || tol < 0.0 {
            return Err(SolverError::InvalidInput("solve_cg requires finite tol >= 0"));
        }
        if self.values.iter().any(|v| !v.is_finite()) || rhs.iter().any(|v| !v.is_finite()) {
            return Err(SolverError::InvalidInput("matrix or rhs contains non-finite values"));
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
        if !b_norm.is_finite() {
            return Err(SolverError::InvalidInput("rhs norm is not finite"));
        }
        let mut z_vec: Vec<f64> = r_vec.iter().zip(&inv_diag).map(|(r, d)| r * d).collect();
        let mut p_vec = z_vec.clone();
        let mut rz_old = dot(&r_vec, &z_vec);
        if !rz_old.is_finite() {
            return Err(SolverError::InvalidInput("non-finite initial CG inner product"));
        }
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
            if !alpha.is_finite() {
                return Err(SolverError::SingularSystem);
            }
            for i in 0..self.n {
                x[i] += alpha * p_vec[i];
                r_vec[i] -= alpha * ap[i];
            }
            let r_norm = dot(&r_vec, &r_vec).sqrt();
            if !r_norm.is_finite() {
                return Err(SolverError::SingularSystem);
            }
            if r_norm <= tol * b_norm {
                return Ok(x);
            }
            for i in 0..self.n {
                z_vec[i] = r_vec[i] * inv_diag[i];
            }
            let rz_new = dot(&r_vec, &z_vec);
            if !rz_new.is_finite() || rz_new < 0.0 {
                return Err(SolverError::SingularSystem);
            }
            let beta = rz_new / rz_old;
            if !beta.is_finite() {
                return Err(SolverError::SingularSystem);
            }
            for i in 0..self.n {
                p_vec[i] = z_vec[i] + beta * p_vec[i];
            }
            rz_old = rz_new;
        }
        Err(SolverError::DidNotConverge)
    }

    /// Direct sparse Cholesky (`LL^T`) solve backed by `core/numerics` (`faer`).
    pub fn solve_direct(&self, rhs: &[f64]) -> Result<Vec<f64>, SolverError> {
        let factor = self.factorize_direct()?;
        factor.solve(rhs)
    }

    /// Computes a reusable sparse Cholesky (`LL^T`) factorization backed by `core/numerics` (`faer`).
    pub fn factorize_direct(&self) -> Result<DirectFactor, SolverError> {
        let num_mat = NumericsCsr {
            rows: self.n,
            cols: self.n,
            row_ptr: self.row_ptr.clone(),
            col_idx: self.col_idx.clone(),
            values: self.values.clone(),
        };
        let inner = SparseCholeskyFactor::factorize(&num_mat).map_err(map_numerics_err)?;
        Ok(DirectFactor { n: self.n, inner })
    }
}

/// Reusable `faer` sparse Cholesky (`LL^T`) factorization for multi-loadcase FEM solves.
pub struct DirectFactor {
    n: usize,
    inner: SparseCholeskyFactor,
}

impl DirectFactor {
    pub fn solve(&self, rhs: &[f64]) -> Result<Vec<f64>, SolverError> {
        if rhs.len() != self.n {
            return Err(SolverError::DimensionMismatch);
        }
        let b = DVector::from_vec(rhs.to_vec());
        self.inner
            .solve(&b)
            .map(|x| x.data)
            .map_err(map_numerics_err)
    }
}

fn map_numerics_err(err: NumericsError) -> SolverError {
    match err {
        NumericsError::DimensionMismatch { .. } => SolverError::DimensionMismatch,
        NumericsError::SingularMatrix | NumericsError::NotPositiveDefinite => {
            SolverError::SingularSystem
        }
        NumericsError::DidNotConverge { .. } => SolverError::DidNotConverge,
        NumericsError::NotSquare => SolverError::DimensionMismatch,
        NumericsError::InvalidInput(msg) => SolverError::InvalidInput(msg),
    }
}

/// Dense LU solve backed by `core/numerics` (`faer`) for small/modal linear systems.
pub fn solve_dense(n: usize, a_in: &[f64], b_in: &[f64]) -> Result<Vec<f64>, SolverError> {
    if a_in.len() != n * n || b_in.len() != n {
        return Err(SolverError::DimensionMismatch);
    }
    let a = DMatrix::from_row_major(n, n, a_in.to_vec()).map_err(map_numerics_err)?;
    let b = DVector::from_vec(b_in.to_vec());
    a.solve_lu_faer(&b)
        .map(|x| x.data)
        .map_err(map_numerics_err)
}

#[inline]
fn dot(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}
