//! Node 3.21: Weak-form PDE solver and coupled thermo-elasticity.

pub mod config;
mod coupled;
pub mod solver;
mod thermal_box;
mod thermo_elastic;

pub use thermal_box::{AxialRestraint, ThermalBox, ThermalStudy};
pub use thermo_elastic::{CoupledThermoElasticProblem, ThermoElasticSolution};

pub use coupled::{
    BoundaryFace, ConvectiveFace, CoupledThermalProblem, EnergyBalance, ThermalGeometry,
    ThermalMaterial, ThermalSolution, WallCoupling, WallHeatFlux,
};

pub use config::{ConfigError, MultiPhysicsConfig};
pub use solver::{
    solve_bimetallic_strip, solve_coupled_thermo_bar, solve_weak_form_1d,
    timoshenko_bimetallic_tip_deflection, MultiPhysicsError, ThermoBarResult,
};
