//! Domain-agnostic Neural Deformable Optimizer (NeDO) in pure `std` Rust.
//!
//! Provides verified `2026-12-05` Apache-2.0 weights, 1-ring CSR graph construction and
//! greedy graph coloring, an exact FP32 CPU reference `NedoCpuOptimizer`, a generic
//! `minimize_energy` driver, and a non-physics geometric mesh fairing pilot.

pub mod cpu;
pub mod graph;
pub mod pilot;
pub mod weights;

pub use cpu::{
    compute_free_rms, GradSanitizePolicy, NedoConfig, NedoCpuOptimizer, NedoHistory,
    NedoMinimizeReport, NedoStepResult, MIN_LOG_SCALE,
};
pub use graph::{greedy_graph_coloring, MeshGraphCsr, VertexColoring};
pub use pilot::{compare_fairing_solvers, FairingComparison, MeshFairingProblem};
pub use weights::{
    f16_to_f32, f32_to_f16, sha256, sha256_hex, NedoChecksums, NedoWeights, EMBEDDED_F16_BYTES,
    EMBEDDED_F32_BYTES, EMBEDDED_VECS_BYTES, NEDO_DEPTH, NEDO_F16_BYTES_LEN, NEDO_F32_BYTES_LEN,
    NEDO_MATRIX_ELEMS, NEDO_VECS_BYTES_LEN, NEDO_VECS_ELEMS, NEDO_WIDTH, SHA256_2026_12_05_F16,
    SHA256_2026_12_05_F32, SHA256_2026_12_05_VECS,
};
