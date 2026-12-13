//! Node 3.20: Incompressible 2D MAC Navier-Stokes CFD solver and k-epsilon turbulence.

mod cavity;
pub mod config;
pub mod solver;

pub use cavity::{measure_cavity, CavityReport};
pub use config::{CfdConfig, ConfigError};
pub use solver::{solve_poiseuille_channel, CfdError, KEpsilonState, MacCavity};
