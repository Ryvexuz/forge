//! Node 3.19: Sparse CSR finite-element solver (elasticity, thermal, modal).

pub mod config;
pub mod elasticity;
pub mod mesh;
pub mod modal;
pub mod solver;
pub mod thermal;

pub use config::{ConfigError, FemConfig};
pub use elasticity::{solve_cantilever_beam, solve_tet3d_elasticity};
pub use mesh::{tet_det6, TetMesh, Vec3};
pub use modal::cantilever_fundamental_omega1;
pub use solver::{solve_dense, CsrBuilder, CsrMatrix, DirectFactor, SolverError};
pub use thermal::solve_tet3d_thermal;
