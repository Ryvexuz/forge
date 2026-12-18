//! Node 3.20: Incompressible 2D MAC Navier-Stokes CFD solver and k-epsilon turbulence.

mod cavity;
pub mod config;
pub mod solver;
pub mod turbulent;
pub mod wall;

pub use cavity::{CavityReport, measure_cavity};
pub use config::{CfdConfig, ConfigError};
pub use solver::{CfdError, KEpsilonState, MacCavity, solve_poiseuille_channel};
pub use turbulent::{
    FlowBoundary, KEpsilonParams, TurbulenceModel, TurbulentFlow, TurbulentFlowConfig, XBoundary,
    rectangle_mask,
};
pub use wall::{
    WallDiagnostics, WallFunctionParams, WallPointInput, WallPointResult, WallSample, WallTreatment,
};
