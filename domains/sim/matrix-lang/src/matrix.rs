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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MatrixError {
    ShapeMismatch,
    ElementLimitExceeded,
    SingularMatrix,
    InvalidValue,
}

impl fmt::Display for MatrixError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ShapeMismatch => write!(f, "matrix dimension mismatch"),
            Self::ElementLimitExceeded => write!(f, "matrix size exceeds max_elements"),
            Self::SingularMatrix => write!(f, "matrix is singular"),
            Self::InvalidValue => write!(f, "non-finite or invalid matrix value"),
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

fn finite(x: f64) -> Result<f64, MatrixError> {
    x.is_finite().then_some(x).ok_or(MatrixError::InvalidValue)
}
