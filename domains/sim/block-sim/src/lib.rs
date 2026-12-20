//! Node 3.22: Block-diagram RK4 simulator, PID motor control, Scope, and FSM.

pub mod config;
pub mod freq_response;
pub mod graph_bridge;
pub mod lti;
pub mod metrics;
pub mod motor;
pub mod pid_controller;
pub mod rk45;
pub mod routh_hurwitz;
pub mod sim;
pub mod slew_limit;
pub mod tustin_discretize;
pub mod ziegler_nichols;

pub use config::{BlockSimConfig, ConfigError};
pub use lti::{
    BodePoint, C64, DiscreteStateSpace, LtiError, Margins, RouthReport, StateSpace,
    TransferFunction, bode, c2d_zoh, routh_hurwitz, stability_margins, step_response,
    to_state_space,
};
pub use metrics::{
    MetricsError, StepResponseMetrics, StepResponseSpec, TrackingIntegrals,
    analyze_graph_channel, analyze_step_response, graph_channel_integrals,
    tracking_error_integrals,
};
pub use sim::{
    BlockDiagram, BlockKind, MotorMode, MotorSupervisor, ScopeRow, SimError, SimTrace, StreamEnd,
};
