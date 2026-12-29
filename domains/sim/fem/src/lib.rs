//! Node 3.19: Sparse CSR finite-element solver (elasticity, thermal, modal).

pub mod config;
pub mod elasticity;
pub mod mesh;
pub mod modal;
pub mod msh_import;
pub mod nonlinear;
pub mod principal_stress;
pub mod quadratic;
pub mod recovery;
pub mod section_props;
pub mod solid_modal;
pub mod solver;
pub mod stress_analysis;
pub mod thermal;
pub mod voxel_mesh;

pub use config::{ConfigError, FemConfig};
pub use elasticity::{
    ElasticMaterial, PreparedTetElastic, TetElasticProblem, TetElasticSolution, ThermalStrainLoad,
    TractionFace, solve_cantilever_beam, solve_tet3d_elasticity, solve_tet3d_elasticity_general,
    von_mises,
};
pub use elasticity::{PressureLoadError, pressure_traction_faces};
pub use mesh::{tet_det6, MeshError, TetMesh, Vec3};
pub use modal::cantilever_fundamental_omega1;
pub use msh_import::{
    MshBoundaryImport, MshSurfaceGroup, read_msh_file_with_boundary, read_msh_str_with_boundary,
};
pub use msh_import::{read_msh_file, read_msh_str, read_msh_str_with, MshError, MshImportOptions};
pub use nonlinear::{
    solve_tet3d_nonlinear_nedo, HyperelasticModel, NonlinearFemConfig, NonlinearFemResult,
};
pub use quadratic::{Tet10Mesh, Tet10Solution};
pub use recovery::{
    MeshQualitySummary, RecoveryError, TetQuality, ZzErrorReport, dorfler_mark, quality_summary,
    recover_nodal_stress, tet_quality, zz_error_estimate,
};
pub use solid_modal::{modal_3d_lowest_modes, SolidMaterial, SolidMode};
pub use solid_modal::{
    SolidModalOptions, SolidModalResult, SolidModalSystem, assemble_solid_tet10,
    modal_3d_lowest_modes_sparse, solve_solid_modal_system, to_numerics_csr,
};
pub use solver::{solve_dense, CsrBuilder, CsrMatrix, DirectFactor, DirichletFactor, SolverError};
pub use stress_analysis::{
    FailureCriterion, PrincipalStresses, SafetyFactorReport, StressAnalysisError,
    equivalent_stress, evaluate_field_safety, evaluate_von_mises_scalar_safety,
    hydrostatic_stress, principal_stresses, stress_triaxiality, tresca_stress,
};
pub use thermal::solve_tet3d_thermal;
pub use voxel_mesh::{
    VoxelMeshError, VoxelMeshReport, VoxelResolution, VoxelTetMesh, voxel_tet_mesh,
};
