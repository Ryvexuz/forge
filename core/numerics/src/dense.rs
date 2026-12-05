//! Dense linear algebra: `DVector`, `DMatrix`, LU, Cholesky, QR, and symmetric Jacobi eigensolver.

use crate::NumericsError;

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

    pub fn mul_vec(&self, v: &DVector) -> Result<DVector, NumericsError> {
        if self.cols != v.len() {
            return Err(NumericsError::DimensionMismatch {
                expected: format!("{}", self.cols),
                got: format!("{}", v.len()),
            });
        }
        let mut out = DVector::zeros(self.rows);
        for r in 0..self.rows {
            let mut sum = 0.0;
            for c in 0..self.cols {
                sum += self[(r, c)] * v.data[c];
            }
            out.data[r] = sum;
        }
        Ok(out)
    }

    /// LU decomposition with partial pivoting: `P * A = L * U`.
    pub fn lu(&self) -> Result<LuDecomposition, NumericsError> {
        if self.rows != self.cols {
            return Err(NumericsError::NotSquare);
        }
        let n = self.rows;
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
            if pivot_val <= 1e-14 || !pivot_val.is_finite() {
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
        Ok(LuDecomposition { n, lu, perm, sign })
    }

    pub fn solve_lu(&self, b: &DVector) -> Result<DVector, NumericsError> {
        self.lu()?.solve(b)
    }

    pub fn inverse(&self) -> Result<Self, NumericsError> {
        let lu = self.lu()?;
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

    /// Cholesky decomposition `A = L * L^T` for symmetric positive definite matrices.
    pub fn cholesky(&self) -> Result<Self, NumericsError> {
        if self.rows != self.cols {
            return Err(NumericsError::NotSquare);
        }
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
                    l[(i, j)] = sum / l[(j, j)];
                }
            }
        }
        Ok(l)
    }

    pub fn solve_cholesky(&self, b: &DVector) -> Result<DVector, NumericsError> {
        if self.rows != b.len() {
            return Err(NumericsError::DimensionMismatch {
                expected: format!("{}", self.rows),
                got: format!("{}", b.len()),
            });
        }
        let l = self.cholesky()?;
        let n = l.rows;
        let mut y = vec![0.0; n];
        for i in 0..n {
            let mut sum = b.data[i];
            for k in 0..i {
                sum -= l[(i, k)] * y[k];
            }
            y[i] = sum / l[(i, i)];
        }
        let mut x = vec![0.0; n];
        for i in (0..n).rev() {
            let mut sum = y[i];
            for k in (i + 1)..n {
                sum -= l[(k, i)] * x[k];
            }
            x[i] = sum / l[(i, i)];
        }
        Ok(DVector::from_vec(x))
    }

    /// Householder QR least-squares solve `min ||A x - b||_2` (`rows >= cols`).
    pub fn solve_qr_least_squares(&self, b: &DVector) -> Result<DVector, NumericsError> {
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

    /// Symmetric Jacobi eigensolver: returns `(eigenvalues_sorted_asc, eigenvectors_columns)`.
    pub fn symmetric_eigen_jacobi(
        &self,
        tol: f64,
        max_sweeps: usize,
    ) -> Result<(DVector, Self), NumericsError> {
        if self.rows != self.cols {
            return Err(NumericsError::NotSquare);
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

#[derive(Debug, Clone)]
pub struct LuDecomposition {
    n: usize,
    lu: DMatrix,
    perm: Vec<usize>,
    sign: f64,
}

impl LuDecomposition {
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
