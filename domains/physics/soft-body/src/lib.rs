#![forbid(unsafe_code)]

//! Node 3.2: Dynamic articulated character, soft-tissue, cloth, and hair physics solver.

pub mod cloth;
pub mod collision;
pub mod config;
pub mod hair;
pub mod math;
pub mod multibody;
pub mod nedo_backend;
pub mod shape_matching;
pub mod solver;
pub mod spatial_hash;
pub mod tissue;

pub use config::{
    CorrectionAblationConfig, PanelPhysicsStats, PhysicsReport, SoftBodyConfig, SoftBodyError,
};
pub use nedo_backend::{
    ClothMatParams, DihedralHinge, NedoExecMode, NedoSoftBodyBackend, NedoSoftBodyConfig,
    NedoSoftBodyProblem, NedoSoftBodyReport, SphereCollider, TetMatParams,
};
pub use solver::{compute_settled_hash, simulate_bundle, simulate_panel};
