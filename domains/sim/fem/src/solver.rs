//! Sparse CSR assembler, `faer` direct sparse/dense solvers, and Preconditioned Conjugate Gradient.

use numerics::dense::{DMatrix, DVector};
use numerics::sparse::{CsrMatrix as NumericsCsr, SparseCholeskyFactor};
use numerics::NumericsError;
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
    rows: Vec<Vec<(usize, f64)>>,
}

impl CsrBuilder {
    pub fn new(n: usize, max_dofs: usize) -> Result<Self, SolverError> {
        Self::with_capacity(n, max_dofs, 0)
    }

    pub fn with_capacity(n: usize, max_dofs: usize, nnz_est: usize) -> Result<Self, SolverError> {
        if n == 0 {
            return Err(SolverError::InvalidInput("empty DOF count"));
        }
        if n > max_dofs {
            return Err(SolverError::DofLimitExceeded);
        }
        let per_row = if nnz_est > 0 {
            (nnz_est / n).clamp(8, 128)
        } else {
            0
        };
        let rows = if per_row > 0 {
            (0..n).map(|_| Vec::with_capacity(per_row)).collect()
        } else {
            vec![Vec::new(); n]
        };
        Ok(Self { n, rows })
    }

    #[inline]
    pub fn add_entry(&mut self, r: usize, c: usize, val: f64) {
        if val != 0.0 {
            let row = &mut self.rows[r];
            match row.binary_search_by_key(&c, |&(col, _)| col) {
                Ok(pos) => row[pos].1 += val,
                Err(pos) => row.insert(pos, (c, val)),
            }
        }
    }

    pub fn add_local_matrix(&mut self, dofs: &[usize], k_loc: &[f64]) {
        let m = dofs.len();
        for (i, &ri) in dofs.iter().enumerate() {
            let row = &mut self.rows[ri];
            let row_off = i * m;
            for (j, &cj) in dofs.iter().enumerate() {
                let v = k_loc[row_off + j];
                if v != 0.0 {
                    match row.binary_search_by_key(&cj, |&(col, _)| col) {
                        Ok(pos) => row[pos].1 += v,
                        Err(pos) => row.insert(pos, (cj, v)),
                    }
                }
            }
        }
    }

    /// Factorizes the system with symmetric Dirichlet elimination, saving the
    /// original constrained rows and RHS shifts for repeated solves with exact reactions.
    pub fn factorize_with_dirichlet(
        self,
        bcs: &[(usize, f64)],
    ) -> Result<DirichletFactor, SolverError> {
        let mat = self.finish();
        DirichletFactor::from_csr(&mat, bcs)
    }

    /// Solve and recover K u - f on the constrained DOFs, in boundary-condition order.
    /// Only those original rows are needed after symmetric elimination.
    pub fn solve_with_reactions(
        self,
        rhs: Vec<f64>,
        bcs: &[(usize, f64)],
    ) -> Result<(Vec<f64>, Vec<f64>), SolverError> {
        if rhs.len() != self.n {
            return Err(SolverError::DimensionMismatch);
        }
        let mut seen = vec![false; self.n];
        for &(dof, _) in bcs {
            if dof >= self.n || seen[dof] || !rhs[dof].is_finite() {
                return Err(SolverError::InvalidInput("invalid or repeated constrained DOF"));
            }
            seen[dof] = true;
        }
        let factor = self.factorize_with_dirichlet(bcs)?;
        factor.solve_with_reactions(&rhs)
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
        for (r, row) in self.rows.iter_mut().enumerate() {
            if let Some(val) = fixed[r] {
                row.clear();
                row.push((r, 1.0));
                rhs[r] = val;
            } else {
                if !rhs[r].is_finite() {
                    return Err(SolverError::InvalidInput("rhs contains non-finite value"));
                }
                for &(c, krc) in row.iter() {
                    if !krc.is_finite() {
                        return Err(SolverError::InvalidInput("matrix contains non-finite entry"));
                    }
                    if let Some(val) = fixed[c] {
                        rhs[r] -= krc * val;
                    }
                }
                row.retain(|&(c, _)| fixed[c].is_none());
            }
        }
        Ok(())
    }

    #[must_use]
    pub fn finish(self) -> CsrMatrix {
        let total_nnz: usize = self.rows.iter().map(Vec::len).sum();
        let mut row_ptr = Vec::with_capacity(self.n + 1);
        let mut col_idx = Vec::with_capacity(total_nnz);
        let mut values = Vec::with_capacity(total_nnz);
        row_ptr.push(0);
        for row in self.rows {
            for (c, v) in row {
                col_idx.push(c);
                values.push(v);
            }
            row_ptr.push(col_idx.len());
        }
        CsrMatrix {
            n: self.n,
            row_ptr,
            col_idx,
            values,
        }
    }
}

/// Symbolic node-graph CSR for 3-DOF-per-node block finite-element assembly.
///
/// Precomputes the unique sorted node-to-node sparsity pattern once from element
/// connectivity, then expands it to the final 3x3 DOF-block CSR matrix so element
/// stiffness matrices scatter directly into contiguous `values` with zero per-entry
/// allocations or sorting, while preserving exact element-index summation order.
pub(crate) struct Block3CsrAssembler {
    node_row_ptr: Vec<usize>,
    node_col_idx: Vec<usize>,
    csr: CsrMatrix,
}

impl Block3CsrAssembler {
    pub(crate) fn from_elements<const K: usize>(
        n_nodes: usize,
        elements: &[[usize; K]],
        max_dofs: usize,
    ) -> Result<Self, SolverError> {
        let n_dofs = n_nodes * 3;
        if n_dofs == 0 {
            return Err(SolverError::InvalidInput("empty DOF count"));
        }
        if n_dofs > max_dofs {
            return Err(SolverError::DofLimitExceeded);
        }
        let mut counts = vec![0usize; n_nodes];
        for el in elements {
            for &a in el {
                counts[a] += K;
            }
        }
        let mut raw_ptr = vec![0usize; n_nodes + 1];
        for r in 0..n_nodes {
            raw_ptr[r + 1] = raw_ptr[r] + counts[r];
        }
        let mut raw_cols = vec![0usize; raw_ptr[n_nodes]];
        let mut offsets = raw_ptr[..n_nodes].to_vec();
        for el in elements {
            for &a in el {
                let pos = offsets[a];
                raw_cols[pos..pos + K].copy_from_slice(el);
                offsets[a] = pos + K;
            }
        }

        let mut node_row_ptr = Vec::with_capacity(n_nodes + 1);
        let mut node_col_idx = Vec::with_capacity(raw_cols.len() / 2);
        node_row_ptr.push(0);
        for r in 0..n_nodes {
            let slice = &mut raw_cols[raw_ptr[r]..raw_ptr[r + 1]];
            slice.sort_unstable();
            let mut prev = usize::MAX;
            for &c in slice.iter() {
                if c != prev {
                    node_col_idx.push(c);
                    prev = c;
                }
            }
            node_row_ptr.push(node_col_idx.len());
        }

        let total_dof_nnz = node_col_idx.len() * 9;
        let mut row_ptr = Vec::with_capacity(n_dofs + 1);
        let mut col_idx = Vec::with_capacity(total_dof_nnz);
        row_ptr.push(0);
        for na in 0..n_nodes {
            let nbs = &node_col_idx[node_row_ptr[na]..node_row_ptr[na + 1]];
            for _ in 0..3 {
                for &nb in nbs {
                    let b3 = nb * 3;
                    col_idx.push(b3);
                    col_idx.push(b3 + 1);
                    col_idx.push(b3 + 2);
                }
                row_ptr.push(col_idx.len());
            }
        }
        let values = vec![0.0_f64; total_dof_nnz];
        Ok(Self {
            node_row_ptr,
            node_col_idx,
            csr: CsrMatrix {
                n: n_dofs,
                row_ptr,
                col_idx,
                values,
            },
        })
    }

    #[inline]
    pub(crate) fn add_element_block<const K: usize>(&mut self, nodes: &[usize; K], ke: &[f64]) {
        let m = K * 3;
        let mut col_offsets = [0usize; K];
        for (a, &na) in nodes.iter().enumerate() {
            let adj = &self.node_col_idx[self.node_row_ptr[na]..self.node_row_ptr[na + 1]];
            for (b, &nb) in nodes.iter().enumerate() {
                // `adj` is sorted and typically 10..60 entries; binary search hits L1.
                let pos = adj
                    .binary_search(&nb)
                    .expect("element node pair must exist in symbolic graph");
                col_offsets[b] = pos * 3;
            }
            let ra = a * 3;
            for i in 0..3 {
                let dst_row = self.csr.row_ptr[na * 3 + i];
                let src_row = (ra + i) * m;
                for (b, &off) in col_offsets.iter().enumerate() {
                    let dst = dst_row + off;
                    let src = src_row + b * 3;
                    self.csr.values[dst] += ke[src];
                    self.csr.values[dst + 1] += ke[src + 1];
                    self.csr.values[dst + 2] += ke[src + 2];
                }
            }
        }
    }

    /// Finalizes the matrix, pruning any structural zeros so output matches `CsrBuilder`
    /// when a zero stiffness entry (e.g. `nu = 0` off-diagonal) was never populated.
    #[must_use]
    pub(crate) fn finish(self) -> CsrMatrix {
        let mut csr = self.csr;
        if !csr.values.contains(&0.0) {
            return csr;
        }
        let n = csr.n;
        let mut new_row_ptr = Vec::with_capacity(n + 1);
        let mut write = 0usize;
        new_row_ptr.push(0);
        for r in 0..n {
            for idx in csr.row_ptr[r]..csr.row_ptr[r + 1] {
                let v = csr.values[idx];
                if v != 0.0 {
                    csr.col_idx[write] = csr.col_idx[idx];
                    csr.values[write] = v;
                    write += 1;
                }
            }
            new_row_ptr.push(write);
        }
        csr.col_idx.truncate(write);
        csr.values.truncate(write);
        csr.row_ptr = new_row_ptr;
        csr
    }
}

/// Applies symmetric Dirichlet elimination in place to an assembled [`CsrMatrix`].
pub(crate) fn apply_dirichlet_csr(
    mat: &mut CsrMatrix,
    rhs: &mut [f64],
    bcs: &[(usize, f64)],
) -> Result<(), SolverError> {
    if rhs.len() != mat.n {
        return Err(SolverError::DimensionMismatch);
    }
    let mut fixed = vec![None::<f64>; mat.n];
    for &(d, val) in bcs {
        if d >= mat.n || !val.is_finite() {
            return Err(SolverError::InvalidInput("invalid Dirichlet BC"));
        }
        fixed[d] = Some(val);
    }
    let mut row_ptr = Vec::with_capacity(mat.n + 1);
    let mut col_idx = Vec::with_capacity(mat.col_idx.len());
    let mut values = Vec::with_capacity(mat.values.len());
    row_ptr.push(0);
    for r in 0..mat.n {
        if let Some(val) = fixed[r] {
            col_idx.push(r);
            values.push(1.0);
            rhs[r] = val;
        } else {
            if !rhs[r].is_finite() {
                return Err(SolverError::InvalidInput("rhs contains non-finite value"));
            }
            for idx in mat.row_ptr[r]..mat.row_ptr[r + 1] {
                let c = mat.col_idx[idx];
                let krc = mat.values[idx];
                if !krc.is_finite() {
                    return Err(SolverError::InvalidInput("matrix contains non-finite entry"));
                }
                if let Some(val) = fixed[c] {
                    rhs[r] -= krc * val;
                } else {
                    col_idx.push(c);
                    values.push(krc);
                }
            }
        }
        row_ptr.push(col_idx.len());
    }
    mat.row_ptr = row_ptr;
    mat.col_idx = col_idx;
    mat.values = values;
    Ok(())
}

/// Reusable sparse Cholesky factorization with symmetric Dirichlet BCs applied,
/// supporting repeated right-hand-side solves with exact support reaction recovery.
pub struct DirichletFactor {
    n: usize,
    factor: DirectFactor,
    bcs: Vec<(usize, f64)>,
    constrained_rows: Vec<Vec<(usize, f64)>>,
    bc_rhs_shift: Vec<f64>,
}

impl DirichletFactor {
    pub fn from_csr(mat: &CsrMatrix, bcs: &[(usize, f64)]) -> Result<Self, SolverError> {
        let n = mat.n;
        let mut fixed = vec![None::<f64>; n];
        let mut constrained_rows = Vec::with_capacity(bcs.len());
        for &(dof, val) in bcs {
            if dof >= n || fixed[dof].is_some() {
                return Err(SolverError::InvalidInput("invalid or repeated constrained DOF"));
            }
            if !val.is_finite() {
                return Err(SolverError::InvalidInput("invalid Dirichlet BC"));
            }
            fixed[dof] = Some(val);
            let start = mat.row_ptr[dof];
            let end = mat.row_ptr[dof + 1];
            let mut row = Vec::with_capacity(end - start);
            for idx in start..end {
                row.push((mat.col_idx[idx], mat.values[idx]));
            }
            constrained_rows.push(row);
        }

        let mut bc_rhs_shift = vec![0.0_f64; n];
        let mut row_ptr = Vec::with_capacity(n + 1);
        let mut col_idx = Vec::with_capacity(mat.col_idx.len());
        let mut values = Vec::with_capacity(mat.values.len());
        row_ptr.push(0);
        for r in 0..n {
            if fixed[r].is_some() {
                col_idx.push(r);
                values.push(1.0);
            } else {
                let mut shift = 0.0_f64;
                for idx in mat.row_ptr[r]..mat.row_ptr[r + 1] {
                    let c = mat.col_idx[idx];
                    let krc = mat.values[idx];
                    if !krc.is_finite() {
                        return Err(SolverError::InvalidInput("matrix contains non-finite entry"));
                    }
                    if let Some(val) = fixed[c] {
                        shift += krc * val;
                    } else {
                        col_idx.push(c);
                        values.push(krc);
                    }
                }
                bc_rhs_shift[r] = shift;
            }
            row_ptr.push(col_idx.len());
        }

        let reduced = CsrMatrix {
            n,
            row_ptr,
            col_idx,
            values,
        };
        let factor = reduced.into_factorize_direct()?;
        Ok(Self {
            n,
            factor,
            bcs: bcs.to_vec(),
            constrained_rows,
            bc_rhs_shift,
        })
    }

    pub fn solve_with_reactions(&self, rhs: &[f64]) -> Result<(Vec<f64>, Vec<f64>), SolverError> {
        if rhs.len() != self.n {
            return Err(SolverError::DimensionMismatch);
        }
        let mut rhs_mod = Vec::with_capacity(self.n);
        for r in 0..self.n {
            let b = rhs[r];
            if !b.is_finite() {
                return Err(SolverError::InvalidInput("rhs contains non-finite value"));
            }
            rhs_mod.push(b - self.bc_rhs_shift[r]);
        }
        for &(dof, val) in &self.bcs {
            rhs_mod[dof] = val;
        }
        let u = self.factor.solve(&rhs_mod)?;
        let mut reactions = Vec::with_capacity(self.bcs.len());
        for (&(dof, _), row) in self.bcs.iter().zip(&self.constrained_rows) {
            let force = row.iter().map(|&(j, k)| k * u[j]).sum::<f64>() - rhs[dof];
            if !force.is_finite() {
                return Err(SolverError::InvalidInput("non-finite reaction"));
            }
            reactions.push(force);
        }
        Ok((u, reactions))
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
    pub fn mul_vec_into(&self, x: &[f64], y: &mut [f64]) {
        for (r, yr) in y.iter_mut().enumerate().take(self.n) {
            let start = self.row_ptr[r];
            let end = self.row_ptr[r + 1];
            let vals = &self.values[start..end];
            let cols = &self.col_idx[start..end];
            let mut sum = 0.0;
            for (&v, &c) in vals.iter().zip(cols) {
                sum += v * x[c];
            }
            *yr = sum;
        }
    }

    #[must_use]
    pub fn mul_vec(&self, x: &[f64]) -> Vec<f64> {
        let mut y = vec![0.0_f64; self.n];
        self.mul_vec_into(x, &mut y);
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
        for (r, inv_d) in inv_diag.iter_mut().enumerate() {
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
            *inv_d = 1.0 / d;
        }

        let mut x = vec![0.0_f64; self.n];
        let mut r_vec = rhs.to_vec();
        let b_norm = dot(&r_vec, &r_vec).sqrt().max(1.0);
        if !b_norm.is_finite() {
            return Err(SolverError::InvalidInput("rhs norm is not finite"));
        }
        let tol_b_norm = tol * b_norm;
        let mut z_vec: Vec<f64> = r_vec.iter().zip(&inv_diag).map(|(r, d)| r * d).collect();
        let mut p_vec = z_vec.clone();
        let mut ap = vec![0.0_f64; self.n];
        let mut rz_old = dot(&r_vec, &z_vec);
        if !rz_old.is_finite() {
            return Err(SolverError::InvalidInput("non-finite initial CG inner product"));
        }
        if rz_old.sqrt() <= tol_b_norm {
            return Ok(x);
        }

        for _ in 0..max_iters {
            let mut denom = 0.0;
            for r in 0..self.n {
                let start = self.row_ptr[r];
                let end = self.row_ptr[r + 1];
                let mut sum = 0.0;
                for (&v, &c) in self.values[start..end].iter().zip(&self.col_idx[start..end]) {
                    sum += v * p_vec[c];
                }
                ap[r] = sum;
                denom += p_vec[r] * sum;
            }
            if !denom.is_finite() || denom <= 1e-30 {
                return Err(SolverError::SingularSystem);
            }
            let alpha = rz_old / denom;
            if !alpha.is_finite() {
                return Err(SolverError::SingularSystem);
            }
            let mut r_norm_sq = 0.0;
            let mut rz_new = 0.0;
            for i in 0..self.n {
                x[i] += alpha * p_vec[i];
                let ri = r_vec[i] - alpha * ap[i];
                r_vec[i] = ri;
                r_norm_sq += ri * ri;
                let zi = ri * inv_diag[i];
                z_vec[i] = zi;
                rz_new += ri * zi;
            }
            let r_norm = r_norm_sq.sqrt();
            if !r_norm.is_finite() {
                return Err(SolverError::SingularSystem);
            }
            if r_norm <= tol_b_norm {
                return Ok(x);
            }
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

    /// Consumes `self` to factorize without cloning the CSR storage.
    pub fn into_factorize_direct(self) -> Result<DirectFactor, SolverError> {
        let n = self.n;
        let num_mat = NumericsCsr {
            rows: n,
            cols: n,
            row_ptr: self.row_ptr,
            col_idx: self.col_idx,
            values: self.values,
        };
        let inner = SparseCholeskyFactor::factorize(&num_mat).map_err(map_numerics_err)?;
        Ok(DirectFactor { n, inner })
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
