//! Serialization, LS-DYNA `.k` ingest, mesh/skin/sculpt, glTF export, mediaio replay,
//! trajectory output, studio session, and diagnostic prototype evaluation (`domains/physics/crash-sim-io`).

pub mod diagnostic;
pub mod format;
pub mod gltf_export;
pub mod input;
pub mod lsdyna;
pub mod mesh;
pub mod pipeline;
pub mod replay;
pub mod sculpt;
pub mod skin;
pub mod studio;
pub mod trajectory;
