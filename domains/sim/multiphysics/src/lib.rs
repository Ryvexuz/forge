//! Node 3.21: Weak-form PDE solver and coupled thermo-elasticity.

pub mod config;
pub mod contact_resistance;
mod coupled;
pub mod fin_efficiency;
pub mod joule;
mod msh_study;
pub mod slab_transient;
pub mod solver;
pub mod stefan_melt;
mod thermal_box;
pub mod thermal_network;
mod thermo_elastic;
pub mod view_factor;

pub use joule::{
    CurrentFluxFace, ElectricalMaterial, ElectricalSolution, JouleCouplingOptions,
    JouleHeatingProblem, JouleThermalSolution, JouleThermoElasticSolution,
};

pub use msh_study::{
    GmshThermoElasticBuilder, MshStudyError, MshSurfaceMechanicalBc, MshSurfaceThermalBc,
};
pub use thermal_box::{AxialRestraint, ThermalBox, ThermalStudy};
pub use thermo_elastic::{
    CoupledThermoElasticProblem, ThermoElasticSolution, ThermoElasticTransientHistory,
    ThermoElasticTransientStep,
};

pub use coupled::{
    BoundaryFace, ConvectiveFace, CoupledThermalProblem, EnergyBalance, NonlinearThermalOptions,
    NonlinearThermalSolution, RadiativeFace, STEFAN_BOLTZMANN_W_M2_K4, ThermalGeometry,
    ThermalMaterial, ThermalSolution, WallCoupling, WallHeatFlux,
};

pub use config::{ConfigError, MultiPhysicsConfig};
pub use solver::{
    solve_bimetallic_strip, solve_coupled_thermo_bar, solve_weak_form_1d,
    timoshenko_bimetallic_tip_deflection, MultiPhysicsError, ThermoBarResult,
};
