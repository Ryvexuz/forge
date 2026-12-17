//! Node 3.22: Block-diagram RK4 simulator, PID motor control, Scope, and FSM.

pub mod config;
pub mod graph_bridge;
pub mod motor;
pub mod sim;

pub use config::{BlockSimConfig, ConfigError};
pub use sim::{
    BlockDiagram, BlockKind, MotorMode, MotorSupervisor, ScopeRow, SimError, SimTrace, StreamEnd,
};
