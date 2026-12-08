//! Node 3.21: Weak-form PDE solver and coupled thermo-elasticity.

pub mod config;
pub mod solver;

pub use config::{ConfigError, MultiPhysicsConfig};
pub use solver::{
    solve_bimetallic_strip, solve_coupled_thermo_bar, solve_weak_form_1d,
    timoshenko_bimetallic_tip_deflection, MultiPhysicsError, ThermoBarResult,
};
