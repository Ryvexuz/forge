//! Node 3.20: Incompressible 2D MAC Navier-Stokes CFD solver and k-epsilon turbulence.

pub mod buoyancy;
mod cavity;
pub mod config;
pub mod diagnostics;
pub mod dimensionless;
pub mod ghia;
pub mod laminar_profiles;
pub mod lattice_boltzmann;
pub mod multigrid;
pub mod pipe_friction;
pub mod riemann_exact;
pub mod solver;
pub mod thermal;
pub mod turbulent;
pub mod wall;
pub mod weno5;

pub use buoyancy::{BoussinesqConfig, BuoyantFlow};
pub use cavity::{CavityReport, measure_cavity};
pub use config::{CfdConfig, ConfigError};
pub use diagnostics::{
    FlowFieldDiagnostics, ObstacleForces, compute_flow_diagnostics, compute_obstacle_forces,
};
pub use solver::{CfdError, DEFAULT_UPWIND, KEpsilonState, MacCavity, solve_poiseuille_channel};
pub use thermal::{
    ThermalBoundary, ThermalConfig, ThermalScalar, ThermalWallBc, ThermalWallDiagnostics,
    ThermalWallLaw, WallHeatSample,
};
pub use turbulent::{
    FlowBoundary, KEpsilonParams, TurbulenceModel, TurbulentFlow, TurbulentFlowConfig, XBoundary,
    rectangle_mask,
};
pub use wall::{
    WallDiagnostics, WallFunctionParams, WallPointInput, WallPointResult, WallSample, WallTreatment,
};
