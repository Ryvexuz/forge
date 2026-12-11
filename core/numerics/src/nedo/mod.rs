//! Domain-agnostic Neural Deformable Optimizer (NeDO) in pure `std` Rust.
//!
//! Gated behind the `nedo` Cargo feature (`default = []`) so unrelated `numerics`
//! consumers (`audio-dsp`, etc.) do not compile in the ~700 KB embedded weight blobs.
//! Provides verified `2026-12-05` Apache-2.0 weights (`k_his = 1`, `113,574` params),
//! 1-ring CSR graph construction and greedy graph coloring, an exact FP32 CPU reference
//! `NedoCpuOptimizer`, explicit `propose -> verify -> fallback` minimization, and
//! strong-comparator benchmarks (L-BFGS, PR-NCG, Jacobi-PCG, IC(0)-PCG, Chebyshev-GS, `faer` LLT).

#[cfg(feature = "nedo")]
pub mod cpu;
#[cfg(feature = "nedo")]
pub mod graph;
#[cfg(feature = "nedo")]
pub mod pilot;
#[cfg(feature = "nedo")]
pub mod weights;

#[cfg(feature = "nedo")]
pub use cpu::{
    compute_free_rms, GradSanitizePolicy, NedoConfig, NedoCpuOptimizer, NedoHistory,
    NedoMinimizeReport, NedoStepResult, NedoVerifiedReport, NedoVerifyFallbackConfig,
    MIN_LOG_SCALE,
};
#[cfg(feature = "nedo")]
pub use graph::{greedy_graph_coloring, MeshGraphCsr, VertexColoring};
#[cfg(feature = "nedo")]
pub use pilot::{
    compare_fairing_solvers, compare_fairing_solvers_strong, run_greg_e0_quadratic_suite,
    FairingComparison, FairingStrongComparison, QuadraticBenchmarkCase, QuadraticBenchmarkReport,
    SolverSummary, MeshFairingProblem,
};
#[cfg(feature = "nedo")]
pub use weights::{
    f16_to_f32, f32_to_f16, sha256, sha256_hex, NedoChecksums, NedoWeights, EMBEDDED_F16_BYTES,
    EMBEDDED_F32_BYTES, EMBEDDED_VECS_BYTES, NEDO_DEPTH, NEDO_F16_BYTES_LEN, NEDO_F32_BYTES_LEN,
    NEDO_MATRIX_ELEMS, NEDO_VECS_BYTES_LEN, NEDO_VECS_ELEMS, NEDO_WIDTH, SHA256_2026_12_05_F16,
    SHA256_2026_12_05_F32, SHA256_2026_12_05_VECS,
};
