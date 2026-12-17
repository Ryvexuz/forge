//! Node 3.20: Incompressible 2D MAC Navier-Stokes CFD solver and k-epsilon turbulence.

mod cavity;
pub mod config;
pub mod solver;
pub mod turbulent;

pub use cavity::{measure_cavity, CavityReport};
pub use config::{CfdConfig, ConfigError};
pub use solver::{solve_poiseuille_channel, CfdError, KEpsilonState, MacCavity};
pub use turbulent::{
    FlowBoundary, KEpsilonParams, TurbulenceModel, TurbulentFlow, TurbulentFlowConfig, XBoundary,
    rectangle_mask,
};
