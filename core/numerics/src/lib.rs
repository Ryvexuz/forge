//! Broadsword node 2.8: std-only numerics core.

pub mod ad;
pub mod dense;
pub mod fft;
pub mod nedo;
pub mod ode;
pub mod optimize;
pub mod sparse;
pub mod sparse_eigen;
pub mod tol;

use core::fmt;

#[derive(Debug, Clone, PartialEq)]
pub enum NumericsError {
    DimensionMismatch { expected: String, got: String },
    SingularMatrix,
    NotPositiveDefinite,
    NotSquare,
    DidNotConverge { iterations: usize },
    InvalidInput(&'static str),
}

impl fmt::Display for NumericsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DimensionMismatch { expected, got } => {
                write!(f, "dimension mismatch: expected {expected}, got {got}")
            }
            Self::SingularMatrix => write!(f, "matrix is singular"),
            Self::NotPositiveDefinite => write!(f, "matrix is not symmetric positive definite"),
            Self::NotSquare => write!(f, "matrix must be square"),
            Self::DidNotConverge { iterations } => {
                write!(f, "iterative solver did not converge in {iterations} iterations")
            }
            Self::InvalidInput(msg) => write!(f, "invalid input: {msg}"),
        }
    }
}

impl std::error::Error for NumericsError {}
