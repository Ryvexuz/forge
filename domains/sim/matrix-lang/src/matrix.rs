//! Dense matrix algebra backed by core numerics.

use numerics::{
    NumericsError,
    dense::{DMatrix, DVector},
};

use std::fmt;

#[derive(Debug, Clone, PartialEq)]
pub struct Matrix {
    pub rows: usize,
    pub cols: usize,
    pub data: Vec<f64>,
}

/// A complex matrix as two real matrices of the same shape.
#[derive(Debug, Clone, PartialEq)]
pub struct ComplexMatrix {
    pub re: Matrix,
    pub im: Matrix,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MatrixError {
    ShapeMismatch,
    ElementLimitExceeded,
    SingularMatrix,
    InvalidValue,
    /// A 1-based index fell outside `1..=extent` for the indexed dimension.
    IndexOutOfBounds {
        index: i64,
        extent: usize,
    },
    /// `cholesky` requires a symmetric positive definite matrix.
    NotPositiveDefinite,
    /// The input must be square and symmetric (e.g. `eig_sym`).
    NotSymmetric,
    /// An iterative decomposition (SVD / eigen) failed to converge.
    NoConvergence,
}

impl fmt::Display for MatrixError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ShapeMismatch => write!(f, "matrix dimension mismatch"),
            Self::ElementLimitExceeded => write!(f, "matrix size exceeds max_elements"),
            Self::SingularMatrix => write!(f, "matrix is singular"),
            Self::InvalidValue => write!(f, "non-finite or invalid matrix value"),
            Self::IndexOutOfBounds { index, extent } => {
                write!(
                    f,
                    "index {index} out of bounds for extent {extent} (1-based)"
                )
            }
            Self::NotPositiveDefinite => write!(f, "matrix is not symmetric positive definite"),
            Self::NotSymmetric => write!(f, "matrix is not square and symmetric"),
            Self::NoConvergence => write!(f, "decomposition did not converge"),
        }
    }
}

impl std::error::Error for MatrixError {}

impl Matrix {
    pub fn from_vec(
        rows: usize,
        cols: usize,
        data: Vec<f64>,
        max_elements: usize,
    ) -> Result<Self, MatrixError> {
        let len = rows
            .checked_mul(cols)
            .ok_or(MatrixError::ElementLimitExceeded)?;
        if len == 0 || len != data.len() {
            return Err(MatrixError::ShapeMismatch);
        }
        if len > max_elements {
            return Err(MatrixError::ElementLimitExceeded);
        }
        if data.iter().any(|v| !v.is_finite()) {
            return Err(MatrixError::InvalidValue);
        }
        Ok(Self { rows, cols, data })
    }

    #[must_use]
    pub fn scalar(v: f64) -> Self {
        Self {
            rows: 1,
            cols: 1,
            data: vec![v],
        }
    }

    pub fn zeros(rows: usize, cols: usize, max_elements: usize) -> Result<Self, MatrixError> {
        let len = rows
            .checked_mul(cols)
            .ok_or(MatrixError::ElementLimitExceeded)?;
        if len == 0 {
            return Err(MatrixError::ShapeMismatch);
        }
        if len > max_elements {
            return Err(MatrixError::ElementLimitExceeded);
        }
        Ok(Self {
            rows,
            cols,
            data: vec![0.0; len],
        })
    }

    pub fn linspace(
        start: f64,
        end: f64,
        count: usize,
        max_elements: usize,
    ) -> Result<Self, MatrixError> {
        if count == 0 || !start.is_finite() || !end.is_finite() {
            return Err(MatrixError::InvalidValue);
        }
        if count > max_elements {
            return Err(MatrixError::ElementLimitExceeded);
        }
        let mut data = Vec::with_capacity(count);
        if count == 1 {
            data.push(start);
        } else {
            for i in 0..count {
                let u = i as f64 / (count - 1) as f64;
                data.push(finite(start + (end - start) * u)?);
            }
        }
        Ok(Self {
            rows: 1,
            cols: count,
            data,
        })
    }

    pub fn eye(n: usize, max_elements: usize) -> Result<Self, MatrixError> {
        let mut m = Self::zeros(n, n, max_elements)?;
        for i in 0..n {
            m.data[i * n + i] = 1.0;
        }
        Ok(m)
    }

    #[must_use]
    pub fn is_scalar(&self) -> bool {
        self.rows == 1 && self.cols == 1
    }

    #[must_use]
    pub fn norm(&self) -> f64 {
        self.data.iter().map(|v| v * v).sum::<f64>().sqrt()
    }

    #[must_use]
    pub fn mean(&self) -> f64 {
        self.data.iter().sum::<f64>() / self.data.len() as f64
    }

    pub fn map(&self, f: impl Fn(f64) -> f64) -> Self {
        Self {
            rows: self.rows,
            cols: self.cols,
            data: self.data.iter().map(|&v| f(v)).collect(),
        }
    }

    pub fn elementwise(
        &self,
        rhs: &Self,
        op: impl Fn(f64, f64) -> Result<f64, MatrixError>,
    ) -> Result<Self, MatrixError> {
        self.validate()?;
        rhs.validate()?;
        if self.is_scalar() {
            let s = self.data[0];
            let mut out = Vec::with_capacity(rhs.data.len());
            for &v in &rhs.data {
                out.push(finite(op(s, v)?)?);
            }
            return Ok(Self {
                rows: rhs.rows,
                cols: rhs.cols,
                data: out,
            });
        }
        if rhs.is_scalar() {
            let s = rhs.data[0];
            let mut out = Vec::with_capacity(self.data.len());
            for &v in &self.data {
                out.push(finite(op(v, s)?)?);
            }
            return Ok(Self {
                rows: self.rows,
                cols: self.cols,
                data: out,
            });
        }
        if self.rows != rhs.rows || self.cols != rhs.cols {
            return Err(MatrixError::ShapeMismatch);
        }
        let mut out = Vec::with_capacity(self.data.len());
        for (&a, &b) in self.data.iter().zip(rhs.data.iter()) {
            out.push(finite(op(a, b)?)?);
        }
        Ok(Self {
            rows: self.rows,
            cols: self.cols,
            data: out,
        })
    }

    pub(crate) fn validate(&self) -> Result<(), MatrixError> {
        if self.data.is_empty() || self.rows.checked_mul(self.cols) != Some(self.data.len()) {
            return Err(MatrixError::ShapeMismatch);
        }
        if !self.data.iter().all(|x| x.is_finite()) {
            return Err(MatrixError::InvalidValue);
        }
        Ok(())
    }

    fn dense(&self) -> Result<DMatrix, MatrixError> {
        self.validate()?;
        DMatrix::from_row_major(self.rows, self.cols, self.data.clone())
            .map_err(|_| MatrixError::ShapeMismatch)
    }

    pub fn matmul(&self, rhs: &Self) -> Result<Self, MatrixError> {
        if self.is_scalar() || rhs.is_scalar() {
            return self.elementwise(rhs, |a, b| Ok(a * b));
        }
        if self.cols != rhs.rows {
            return Err(MatrixError::ShapeMismatch);
        }
        let limit = crate::MAX_ELEMENTS;
        if self.rows.checked_mul(rhs.cols).is_none_or(|n| n > limit) {
            return Err(MatrixError::ElementLimitExceeded);
        }
        let out = self
            .dense()?
            .matmul(&rhs.dense()?)
            .map_err(|_| MatrixError::ShapeMismatch)?;
        Self::from_vec(out.rows, out.cols, out.data, limit)
    }

    pub fn solve(&self, rhs: &Self) -> Result<Self, MatrixError> {
        if self.rows != self.cols || rhs.rows != self.rows || rhs.cols != 1 {
            return Err(MatrixError::ShapeMismatch);
        }
        rhs.validate()?;
        let solution = self
            .dense()?
            .solve_lu(&DVector::from_vec(rhs.data.clone()))
            .map_err(|err| match err {
                NumericsError::SingularMatrix => MatrixError::SingularMatrix,
                _ => MatrixError::InvalidValue,
            })?;
        Self::from_vec(self.rows, 1, solution.data, self.rows)
    }
}

/// One index argument of `A(...)`: `:` selects the whole extent.
#[derive(Debug, Clone, PartialEq)]
pub enum Index {
    All,
    At(Matrix),
}

impl Index {
    /// Resolve 1-based indices against `extent` into 0-based positions.
    fn resolve(&self, extent: usize) -> Result<Vec<usize>, MatrixError> {
        match self {
            Self::All => Ok((0..extent).collect()),
            Self::At(m) => {
                m.validate()?;
                m.data
                    .iter()
                    .map(|&v| {
                        if v.fract() != 0.0 {
                            return Err(MatrixError::InvalidValue);
                        }
                        if v < 1.0 || v > extent as f64 {
                            return Err(MatrixError::IndexOutOfBounds {
                                index: v as i64,
                                extent,
                            });
                        }
                        Ok(v as usize - 1)
                    })
                    .collect()
            }
        }
    }

    /// Number of positions this index selects in a dimension of `extent`.
    #[must_use]
    pub fn count(&self, extent: usize) -> usize {
        match self {
            Self::All => extent,
            Self::At(m) => m.data.len(),
        }
    }
}

impl Matrix {
    #[must_use]
    pub fn transpose(&self) -> Self {
        let rows = self.rows;
        let cols = self.cols;
        let len = self.data.len();
        if rows <= 1 || cols <= 1 {
            return Self {
                rows: cols,
                cols: rows,
                data: self.data.clone(),
            };
        }
        let mut data = vec![0.0_f64; len];
        const TILE: usize = 32;
        let mut r0 = 0usize;
        while r0 < rows {
            let r_end = (r0 + TILE).min(rows);
            let mut c0 = 0usize;
            while c0 < cols {
                let c_end = (c0 + TILE).min(cols);
                for r in r0..r_end {
                    let src_row = &self.data[r * cols..];
                    for c in c0..c_end {
                        data[c * rows + r] = src_row[c];
                    }
                }
                c0 += TILE;
            }
            r0 += TILE;
        }
        Self {
            rows: cols,
            cols: rows,
            data,
        }
    }

    /// MATLAB-style `A(I, J)` with 1-based row and column indices.
    pub fn index2(
        &self,
        rows: &Index,
        cols: &Index,
        max_elements: usize,
    ) -> Result<Self, MatrixError> {
        let len = rows
            .count(self.rows)
            .checked_mul(cols.count(self.cols))
            .ok_or(MatrixError::ElementLimitExceeded)?;
        if len > max_elements {
            return Err(MatrixError::ElementLimitExceeded);
        }
        let r = rows.resolve(self.rows)?;
        let c = cols.resolve(self.cols)?;
        let mut data = Vec::with_capacity(len);
        for &i in &r {
            for &j in &c {
                data.push(self.data[i * self.cols + j]);
            }
        }
        Self::from_vec(r.len(), c.len(), data, max_elements)
    }

    /// MATLAB-style linear `A(I)`. Linear positions are column-major as in
    /// MATLAB (`A(2)` of `[1 2; 3 4]` is `3`). `A(:)` is a column of every
    /// element; a vector `A` keeps its orientation; otherwise the result takes
    /// the shape of `I`.
    pub fn index1(&self, idx: &Index, max_elements: usize) -> Result<Self, MatrixError> {
        let n = self.data.len();
        let picks = idx.resolve(n)?;
        let mut data = Vec::with_capacity(picks.len());
        for &k in &picks {
            let (r, c) = (k % self.rows, k / self.rows);
            data.push(self.data[r * self.cols + c]);
        }
        let len = data.len();
        let (rows, cols) = match idx {
            Index::All => (len, 1),
            Index::At(_) if self.rows == 1 => (1, len),
            Index::At(_) if self.cols == 1 => (len, 1),
            Index::At(m) => (m.rows, m.cols),
        };
        Self::from_vec(rows, cols, data, max_elements)
    }

    /// MATLAB's `fftshift`: rotate every dimension by half its length, rounded
    /// down, so the zero-frequency element moves to the middle.
    #[must_use]
    pub fn fftshift(&self) -> Self {
        let mut data = vec![0.0; self.data.len()];
        for r in 0..self.rows {
            for c in 0..self.cols {
                let to =
                    (r + self.rows / 2) % self.rows * self.cols + (c + self.cols / 2) % self.cols;
                data[to] = self.data[r * self.cols + c];
            }
        }
        Self {
            rows: self.rows,
            cols: self.cols,
            data,
        }
    }

    /// Concatenate a literal `[a b; c d]`: blocks in a row share their row
    /// count, and every assembled row shares its column count.
    pub fn concat(blocks: &[Vec<Self>], max_elements: usize) -> Result<Self, MatrixError> {
        let mut total = 0usize;
        for b in blocks.iter().flatten() {
            b.validate()?;
            total = total
                .checked_add(b.data.len())
                .ok_or(MatrixError::ElementLimitExceeded)?;
        }
        if total > max_elements {
            return Err(MatrixError::ElementLimitExceeded);
        }
        let mut data = Vec::with_capacity(total);
        let mut rows = 0usize;
        let mut cols = None;
        for row in blocks {
            let height = row.first().ok_or(MatrixError::ShapeMismatch)?.rows;
            if row.iter().any(|b| b.rows != height) {
                return Err(MatrixError::ShapeMismatch);
            }
            let width: usize = row.iter().map(|b| b.cols).sum();
            if *cols.get_or_insert(width) != width {
                return Err(MatrixError::ShapeMismatch);
            }
            for r in 0..height {
                for b in row {
                    data.extend_from_slice(&b.data[r * b.cols..(r + 1) * b.cols]);
                }
            }
            rows += height;
        }
        Self::from_vec(
            rows,
            cols.ok_or(MatrixError::ShapeMismatch)?,
            data,
            max_elements,
        )
    }

    /// Singular values in descending order as a `min(m, n) x 1` column.
    pub fn svd_s(&self) -> Result<Self, MatrixError> {
        let (_, sigma, _) = self.dense()?.svd().map_err(numerics_err)?;
        let k = sigma.data.len();
        Self::from_vec(k, 1, sigma.data, k)
    }

    /// Eigenvalues of a real symmetric matrix, ascending, as an `n x 1` column.
    /// Mirrored entries must agree to `1e-12` relative to the largest entry.
    pub fn eig_sym(&self) -> Result<Self, MatrixError> {
        let n = self.validate_symmetric()?;
        let (vals, _) = self.dense()?.symmetric_eigen_faer().map_err(numerics_err)?;
        Self::from_vec(n, 1, vals.data, n)
    }

    /// Square, finite and symmetric to `1e-12` relative to the largest entry.
    /// Returns the order `n`.
    fn validate_symmetric(&self) -> Result<usize, MatrixError> {
        self.validate()?;
        if self.rows != self.cols {
            return Err(MatrixError::NotSymmetric);
        }
        let n = self.rows;
        let scale = self.data.iter().fold(0.0_f64, |a, v| a.max(v.abs()));
        for i in 0..n {
            for j in 0..i {
                let (a, b) = (self.data[i * n + j], self.data[j * n + i]);
                if (a - b).abs() > 1e-12 * scale {
                    return Err(MatrixError::NotSymmetric);
                }
            }
        }
        Ok(n)
    }

    /// Minimum-norm least-squares solution of `A x = b` (`b` is an `m x 1`
    /// column) through the thin SVD with the default `max(m,n)*eps` cutoff.
    pub fn lstsq(&self, rhs: &Self) -> Result<Self, MatrixError> {
        if rhs.rows != self.rows || rhs.cols != 1 {
            return Err(MatrixError::ShapeMismatch);
        }
        rhs.validate()?;
        let x = self
            .dense()?
            .lstsq(&DVector::from_vec(rhs.data.clone()), -1.0)
            .map_err(numerics_err)?;
        Self::from_vec(self.cols, 1, x.data, self.cols)
    }

    /// Lower-triangular Cholesky factor `L` with `A = L * L'`.
    pub fn cholesky(&self) -> Result<Self, MatrixError> {
        if self.rows != self.cols {
            return Err(MatrixError::ShapeMismatch);
        }
        let l = self.dense()?.cholesky().map_err(numerics_err)?;
        Self::from_vec(l.rows, l.cols, l.data, self.data.len())
    }
}

/// Linear algebra completeness: determinant, inverse, trace, diagonal, full
/// decompositions and SVD-based conditioning, rank and pseudo-inverse.
impl Matrix {
    fn require_square(&self) -> Result<usize, MatrixError> {
        self.validate()?;
        if self.rows != self.cols {
            return Err(MatrixError::ShapeMismatch);
        }
        Ok(self.rows)
    }

    /// Determinant of a square matrix via partially pivoted LU; `0.0` when the
    /// matrix is singular. An overflowing determinant is [`MatrixError::InvalidValue`].
    pub fn det(&self) -> Result<f64, MatrixError> {
        self.require_square()?;
        finite(self.dense()?.det().map_err(numerics_err)?)
    }

    /// Inverse of a square matrix. Singular (or numerically singular, i.e. an
    /// inverse that overflows) input is [`MatrixError::SingularMatrix`].
    pub fn inv(&self) -> Result<Self, MatrixError> {
        let n = self.require_square()?;
        let inv = self.dense()?.inverse().map_err(numerics_err)?;
        if inv.data.iter().any(|v| !v.is_finite()) {
            return Err(MatrixError::SingularMatrix);
        }
        Self::from_vec(n, n, inv.data, self.data.len())
    }

    /// Sum of the main diagonal of a square matrix.
    pub fn trace(&self) -> Result<f64, MatrixError> {
        let n = self.require_square()?;
        finite((0..n).map(|i| self.data[i * n + i]).sum())
    }

    /// MATLAB-style `diag`: a vector becomes the `len x len` diagonal matrix;
    /// any other matrix yields its main diagonal as a `min(m, n) x 1` column.
    /// A scalar is a vector, so `diag(s)` is the `1 x 1` matrix `s`.
    pub fn diag(&self, max_elements: usize) -> Result<Self, MatrixError> {
        self.validate()?;
        if self.rows == 1 || self.cols == 1 {
            let n = self.data.len();
            let len = n.checked_mul(n).ok_or(MatrixError::ElementLimitExceeded)?;
            if len > max_elements {
                return Err(MatrixError::ElementLimitExceeded);
            }
            let mut out = Self::zeros(n, n, max_elements)?;
            for (i, &v) in self.data.iter().enumerate() {
                out.data[i * n + i] = v;
            }
            return Ok(out);
        }
        let k = self.rows.min(self.cols);
        let data = (0..k).map(|i| self.data[i * self.cols + i]).collect();
        Self::from_vec(k, 1, data, max_elements)
    }

    /// Full thin SVD `A = U * diag(sigma) * Vt` with `k = min(m, n)`: `U` is
    /// `m x k`, `sigma` a descending `k x 1` column and `Vt` is `k x n`.
    /// All three together must fit in `max_elements`.
    pub fn svd_full(&self, max_elements: usize) -> Result<(Self, Self, Self), MatrixError> {
        self.validate()?;
        let (m, n) = (self.rows, self.cols);
        let k = m.min(n);
        let total = m
            .checked_mul(k)
            .and_then(|a| a.checked_add(k))
            .and_then(|a| n.checked_mul(k).and_then(|b| a.checked_add(b)))
            .ok_or(MatrixError::ElementLimitExceeded)?;
        if total > max_elements {
            return Err(MatrixError::ElementLimitExceeded);
        }
        let (u, sigma, vt) = self.dense()?.svd().map_err(numerics_err)?;
        if u.rows != m || u.cols != k || sigma.data.len() != k || vt.rows != k || vt.cols != n {
            return Err(MatrixError::ShapeMismatch);
        }
        Ok((
            Self::from_vec(m, k, u.data, max_elements)?,
            Self::from_vec(k, 1, sigma.data, max_elements)?,
            Self::from_vec(k, n, vt.data, max_elements)?,
        ))
    }

    /// Eigen-decomposition of a real symmetric matrix: ascending eigenvalues as
    /// an `n x 1` column and the matching orthonormal eigenvectors as the
    /// columns of an `n x n` matrix, so `A * V = V * diag(vals)`. Both together
    /// must fit in `max_elements`.
    pub fn eig_sym_full(&self, max_elements: usize) -> Result<(Self, Self), MatrixError> {
        let n = self.validate_symmetric()?;
        let total = n
            .checked_mul(n)
            .and_then(|a| a.checked_add(n))
            .ok_or(MatrixError::ElementLimitExceeded)?;
        if total > max_elements {
            return Err(MatrixError::ElementLimitExceeded);
        }
        let (vals, vecs) = self.dense()?.symmetric_eigen_faer().map_err(numerics_err)?;
        if vals.data.len() != n || vecs.rows != n || vecs.cols != n {
            return Err(MatrixError::ShapeMismatch);
        }
        Ok((
            Self::from_vec(n, 1, vals.data, max_elements)?,
            Self::from_vec(n, n, vecs.data, max_elements)?,
        ))
    }

    /// Singular values, descending.
    fn singular_values(&self) -> Result<Vec<f64>, MatrixError> {
        let (_, sigma, _) = self.dense()?.svd().map_err(numerics_err)?;
        Ok(sigma.data)
    }

    /// Singular-value cutoff: an explicit `tol` (finite and `>= 0`) or the
    /// default `max(m, n) * eps * s_max`.
    fn sv_cutoff(&self, tol: Option<f64>, s_max: f64) -> Result<f64, MatrixError> {
        match tol {
            Some(t) if !t.is_finite() || t < 0.0 => Err(MatrixError::InvalidValue),
            Some(t) => Ok(t),
            None => Ok(self.rows.max(self.cols) as f64 * f64::EPSILON * s_max),
        }
    }

    /// 2-norm condition number `s_max / s_min` over the `min(m, n)` singular
    /// values. Rank-deficient input is [`MatrixError::SingularMatrix`].
    pub fn cond(&self) -> Result<f64, MatrixError> {
        let s = self.singular_values()?;
        let s_max = s.iter().copied().fold(0.0_f64, f64::max);
        let s_min = s.iter().copied().fold(f64::INFINITY, f64::min);
        if s.is_empty() || s_min == 0.0 {
            return Err(MatrixError::SingularMatrix);
        }
        let ratio = s_max / s_min;
        ratio
            .is_finite()
            .then_some(ratio)
            .ok_or(MatrixError::SingularMatrix)
    }

    /// Numerical rank: the number of singular values strictly above `tol`
    /// (default `max(m, n) * eps * s_max`). A negative or non-finite `tol` is
    /// [`MatrixError::InvalidValue`].
    pub fn rank(&self, tol: Option<f64>) -> Result<usize, MatrixError> {
        self.validate()?;
        let s = self.singular_values()?;
        let s_max = s.iter().copied().fold(0.0_f64, f64::max);
        let cutoff = self.sv_cutoff(tol, s_max)?;
        Ok(s.iter().filter(|&&v| v > cutoff).count())
    }

    /// Moore-Penrose pseudo-inverse (`n x m`) via the thin SVD, inverting only
    /// singular values strictly above `tol` (default `max(m, n) * eps * s_max`).
    pub fn pinv(&self, tol: Option<f64>, max_elements: usize) -> Result<Self, MatrixError> {
        self.validate()?;
        let (m, n) = (self.rows, self.cols);
        if n.checked_mul(m).is_none_or(|len| len > max_elements) {
            return Err(MatrixError::ElementLimitExceeded);
        }
        if let Some(t) = tol {
            self.sv_cutoff(Some(t), 0.0)?;
        }
        let (u, sigma, vt) = self.dense()?.svd().map_err(numerics_err)?;
        let s = &sigma.data;
        let s_max = s.iter().copied().fold(0.0_f64, f64::max);
        let cutoff = self.sv_cutoff(tol, s_max)?;
        let active: Vec<(usize, f64)> = s
            .iter()
            .enumerate()
            .filter_map(|(r, &sv)| (sv > cutoff).then_some((r, 1.0 / sv)))
            .collect();
        if active.is_empty() {
            return Self::zeros(n, m, max_elements);
        }
        let k_act = active.len();
        // Build V_scaled (n x k_act) and U_t (k_act x m), then multiply via faer DGEMM.
        let mut v_scaled = vec![0.0_f64; n * k_act];
        for (a_idx, &(r, inv)) in active.iter().enumerate() {
            let vt_row = &vt.data[r * n..(r + 1) * n];
            for j in 0..n {
                v_scaled[j * k_act + a_idx] = vt_row[j] * inv;
            }
        }
        let mut u_t = vec![0.0_f64; k_act * m];
        let u_cols = u.cols;
        for i in 0..m {
            let u_row = &u.data[i * u_cols..(i + 1) * u_cols];
            for (a_idx, &(r, _)) in active.iter().enumerate() {
                u_t[a_idx * m + i] = u_row[r];
            }
        }
        let lhs = DMatrix::from_row_major(n, k_act, v_scaled).map_err(|_| MatrixError::ShapeMismatch)?;
        let rhs = DMatrix::from_row_major(k_act, m, u_t).map_err(|_| MatrixError::ShapeMismatch)?;
        let prod = lhs.matmul(&rhs).map_err(|_| MatrixError::ShapeMismatch)?;
        Self::from_vec(n, m, prod.data, max_elements)
    }
}

fn numerics_err(err: NumericsError) -> MatrixError {
    match err {
        NumericsError::SingularMatrix => MatrixError::SingularMatrix,
        NumericsError::NotPositiveDefinite => MatrixError::NotPositiveDefinite,
        NumericsError::NotSquare | NumericsError::DimensionMismatch { .. } => {
            MatrixError::ShapeMismatch
        }
        NumericsError::DidNotConverge { .. } => MatrixError::NoConvergence,
        _ => MatrixError::InvalidValue,
    }
}

fn finite(x: f64) -> Result<f64, MatrixError> {
    x.is_finite().then_some(x).ok_or(MatrixError::InvalidValue)
}
