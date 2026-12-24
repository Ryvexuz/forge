//! CAD Parametric <-> Sim Structural FEM Bridge (`IW7-B`).
//!
//! Bridges `parametric_cad` (parameter table evaluation, constrained 2D sketch,
//! extruded B-rep solid & exact mass properties), `mesh_kernel` (watertight
//! boundary surface topology verification), `fem` (3D conformal tetrahedral
//! meshing, linear static elasticity with consistent boundary tractions,
//! volume-weighted nodal stress recovery, Zienkiewicz-Zhu error estimation,
//! principal stresses/invariants, and von Mises / Tresca safety factors),
//! `mediaio` (deterministic RGBA8 PNG heatmap encoding), and `asset_db`
//! (versioned artifact registration with acyclic dependency edges).
//!
//! Pipeline stages:
//! 1. Strict fail-closed validation of [`CadFemBridgeSpec`] and `out_dir`
//!    (dimensions, aspect ratios, mesh subdivisions, material properties, load
//!    bounds, safety-factor target, path-safe part name, no `..` / control
//!    characters / symlinks).
//! 2. Parametric CAD evaluation via `parametric_cad::parameters::ParameterTable`
//!    and `parametric_cad::transaction::PartSession`, producing a verified B-rep
//!    solid, exact volume/surface area/centroid, and canonical CAD document text.
//! 3. Conformal 5-tet-per-hex tetrahedral meshing (`fem::TetMesh::structured_box`)
//!    in SI metres, verified by `TetMesh::validate`, `mesh_kernel::halfedge::Mesh`
//!    (watertightness and Euler characteristic `chi = 2`), exact volume parity
//!    with the CAD B-rep solid, and `fem::recovery::tet_quality`.
//! 4. Linear static 3D elasticity solve (`fem::solve_tet3d_elasticity_general`)
//!    with Dirichlet supports and consistent boundary triangle tractions,
//!    verified for static force and moment equilibrium.
//! 5. Stress post-processing: volume-weighted nodal stress recovery,
//!    Zienkiewicz-Zhu a posteriori error estimation, principal stresses & stress
//!    invariants (`fem::stress_analysis` + `fem::principal_stress`), and
//!    von Mises / Tresca safety factors against yield strength.
//! 6. Deterministic artifact generation:
//!    - `<part_name>.cad_part.txt` (canonical parametric CAD document + parameters)
//!    - `<part_name>.nodal_results.csv` (nodal displacements, stresses, principals, SF)
//!    - `<part_name>.von_mises_heatmap.png` (side-elevation inferno RGBA8 PNG)
//!    - `<part_name>.structural_report.json` (canonical JSON report with pass/fail verdict)
//! 7. Staged `AssetDb` publication with dependency edges and atomic staged disk
//!    writes with backup/rollback on error — neither `out_dir` nor `db` is
//!    mutated if any stage fails.
//!
//! This module only imports public external workspace crates so it compiles
//! identically both standalone and when registered in `desktop-studio`.

use std::collections::{BTreeMap, HashMap};
use std::fmt::{self, Write as _};
use std::fs;
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use asset_db::{AssetDb, AssetId, AssetKind, sha256_hex};
use fem::principal_stress::{
    Invariants as StressInvariants, StressTensor3, invariants as stress_invariants,
    max_shear as principal_max_shear, principal_3d,
};
use fem::{
    ElasticMaterial, FailureCriterion, FemConfig, MeshQualitySummary, PrincipalStresses,
    SafetyFactorReport, TetElasticProblem, TetMesh, TractionFace, Vec3 as FemVec3, ZzErrorReport,
    evaluate_field_safety, principal_stresses, quality_summary, recover_nodal_stress,
    solve_tet3d_elasticity_general, tet_quality, von_mises, zz_error_estimate,
};
use foundation::json::{JsonValue, to_json_pretty};
use mediaio::export_rgba_png_bytes;
use mesh_kernel::halfedge::Mesh as SurfaceMesh;
use mesh_kernel::vec3::Vec3 as MeshVec3;
use parametric_cad::history::Command as CadCommand;
use parametric_cad::model::{
    DimensionAxis, ExtrudeSpec, FeatureId, FeatureKind, FeatureNode, SketchConstraint, SketchPlane,
    SketchPoint, SketchSegment, SketchSpec,
};
use parametric_cad::parameters::{ParameterBinding, ParameterTable, apply_parameters};
use parametric_cad::settings::ParametricConfig;
use parametric_cad::transaction::PartSession;

/// Canonical JSON schema identifier for the CAD <-> FEM bridge report.
pub const CAD_FEM_BRIDGE_SCHEMA: &str = "forge.cad.fem_bridge.v1";
/// URI prefix for all artifacts registered in [`AssetDb`].
pub const CAD_FEM_URI_PREFIX: &str = "cad://fem_bridge";
/// Maximum allowed length (bytes) of `part_name`.
pub const MAX_PART_NAME_LEN: usize = 64;
/// Maximum allowed length (bytes) of `material.name`.
pub const MAX_MATERIAL_NAME_LEN: usize = 64;
/// Smallest accepted part dimension in millimetres.
pub const MIN_DIM_MM: f64 = 1.0;
/// Largest accepted part dimension in millimetres.
pub const MAX_DIM_MM: f64 = 5_000.0;
/// Largest accepted ratio between longest and shortest part dimension.
pub const MAX_ASPECT_RATIO: f64 = 200.0;
/// Minimum mesh subdivisions along any axis.
pub const MIN_SUBDIV: usize = 1;
/// Maximum mesh subdivisions along any axis.
pub const MAX_SUBDIV_AXIS: usize = 32;
/// Maximum total hexahedral cells (`nx * ny * nz`); keeps `5 * cells` tets bounded.
pub const MAX_TOTAL_CELLS: usize = 2_048;
/// Minimum accepted Young's modulus in Pascals (0.1 MPa).
pub const MIN_YOUNGS_PA: f64 = 1.0e5;
/// Maximum accepted Young's modulus in Pascals (10 TPa).
pub const MAX_YOUNGS_PA: f64 = 1.0e13;
/// Minimum accepted Poisson's ratio.
pub const MIN_POISSON: f64 = -0.5;
/// Maximum accepted Poisson's ratio.
pub const MAX_POISSON: f64 = 0.49;
/// Minimum accepted yield strength in Pascals (1 kPa).
pub const MIN_YIELD_PA: f64 = 1.0e3;
/// Maximum accepted yield strength in Pascals (1 TPa).
pub const MAX_YIELD_PA: f64 = 1.0e12;
/// Minimum accepted material density in kg/m^3.
pub const MIN_DENSITY_KG_M3: f64 = 1.0;
/// Maximum accepted material density in kg/m^3.
pub const MAX_DENSITY_KG_M3: f64 = 30_000.0;
/// Maximum accepted force magnitude in Newtons (1 GN).
pub const MAX_LOAD_MAGNITUDE_N: f64 = 1.0e9;
/// Maximum accepted top pressure magnitude in Pascals (10 GPa).
pub const MAX_PRESSURE_PA: f64 = 1.0e10;
/// Minimum accepted target safety factor.
pub const MIN_SAFETY_FACTOR_TARGET: f64 = 0.1;
/// Maximum accepted target safety factor.
pub const MAX_SAFETY_FACTOR_TARGET: f64 = 100.0;
/// Maximum heatmap dimension in pixels (longest edge).
pub const HEATMAP_MAX_PX: u32 = 384;
/// Minimum heatmap dimension in pixels (shortest edge).
pub const HEATMAP_MIN_PX: u32 = 32;
/// Maximum number of user-supplied extra parametric expressions.
pub const MAX_EXTRA_PARAMETERS: usize = 32;

/// Relative tolerance for CAD B-rep volume vs FEM tet mesh volume parity.
const VOLUME_PARITY_REL_TOL: f64 = 1e-7;
/// Maximum allowed static equilibrium force/moment relative residual.
const EQUILIBRIUM_REL_TOL: f64 = 1e-6;
/// Maximum DOFs granted to the FEM solver (`(32+1)^3` would exceed; `MAX_TOTAL_CELLS` stays well below).
const FEM_MAX_DOFS: usize = 65_536;
/// Standard 8-byte PNG magic header.
const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n'];

/// Windows reserved device stems rejected in part names for cross-platform safety.
const WINDOWS_RESERVED_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Errors returned by [`run_cad_fem_bridge`].
///
/// Every error is fail-closed: on failure no artifacts are committed to `out_dir`
/// and `db` is left unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CadFemBridgeError {
    /// Fail-closed validation failure on spec parameters, names, or paths.
    Validation(String),
    /// Parametric CAD parameter-table or feature-tree rebuild failure.
    Cad(String),
    /// Tetrahedral or surface mesh generation / topology verification failure.
    Mesh(String),
    /// Linear static FEM solver or equilibrium verification failure.
    FemSolve(String),
    /// Stress recovery, principal stress, or safety-factor computation failure.
    StressAnalysis(String),
    /// Heatmap PNG rendering or encoding failure.
    Render(String),
    /// Canonical JSON serialization failure.
    Serialization(String),
    /// Atomic filesystem write, symlink guard, or directory I/O failure.
    Io { path: PathBuf, message: String },
    /// [`AssetDb`] registration or dependency graph failure.
    AssetDb(String),
}

impl fmt::Display for CadFemBridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Validation(msg) => write!(f, "validation error: {msg}"),
            Self::Cad(msg) => write!(f, "parametric CAD error: {msg}"),
            Self::Mesh(msg) => write!(f, "mesh verification error: {msg}"),
            Self::FemSolve(msg) => write!(f, "FEM solver error: {msg}"),
            Self::StressAnalysis(msg) => write!(f, "stress analysis error: {msg}"),
            Self::Render(msg) => write!(f, "heatmap render error: {msg}"),
            Self::Serialization(msg) => write!(f, "serialization error: {msg}"),
            Self::Io { path, message } => {
                write!(f, "I/O error at `{}`: {message}", path.display())
            }
            Self::AssetDb(msg) => write!(f, "AssetDb error: {msg}"),
        }
    }
}

impl std::error::Error for CadFemBridgeError {}

/// Isotropic linear-elastic material definition in SI units.
#[derive(Debug, Clone, PartialEq)]
pub struct StructuralMaterialSpec {
    pub name: String,
    /// Young's modulus `E` in Pascals (Pa).
    pub youngs_pa: f64,
    /// Poisson's ratio `nu` in `[-0.5, 0.49]`.
    pub poisson: f64,
    /// Yield strength `sigma_y` in Pascals (Pa).
    pub yield_strength_pa: f64,
    /// Mass density `rho` in `kg/m^3`.
    pub density_kg_m3: f64,
}

impl StructuralMaterialSpec {
    /// Aluminum 6061-T6 structural alloy.
    #[must_use]
    pub fn aluminum_6061() -> Self {
        Self {
            name: "Aluminum_6061_T6".to_string(),
            youngs_pa: 68.9e9,
            poisson: 0.33,
            yield_strength_pa: 276.0e6,
            density_kg_m3: 2_700.0,
        }
    }

    /// AISI 1018 mild carbon steel.
    #[must_use]
    pub fn steel_1018() -> Self {
        Self {
            name: "Steel_1018".to_string(),
            youngs_pa: 205.0e9,
            poisson: 0.29,
            yield_strength_pa: 370.0e6,
            density_kg_m3: 7_870.0,
        }
    }

    /// Ti-6Al-4V Grade 5 titanium alloy.
    #[must_use]
    pub fn titanium_ti6al4v() -> Self {
        Self {
            name: "Titanium_Ti6Al4V".to_string(),
            youngs_pa: 113.8e9,
            poisson: 0.342,
            yield_strength_pa: 880.0e6,
            density_kg_m3: 4_430.0,
        }
    }

    /// Strict validation of material name and physical constants.
    pub fn validate(&self) -> Result<(), CadFemBridgeError> {
        validate_single_line_text("material.name", &self.name, MAX_MATERIAL_NAME_LEN)?;
        validate_range(
            "material.youngs_pa",
            self.youngs_pa,
            MIN_YOUNGS_PA,
            MAX_YOUNGS_PA,
        )?;
        validate_range("material.poisson", self.poisson, MIN_POISSON, MAX_POISSON)?;
        validate_range(
            "material.yield_strength_pa",
            self.yield_strength_pa,
            MIN_YIELD_PA,
            MAX_YIELD_PA,
        )?;
        validate_range(
            "material.density_kg_m3",
            self.density_kg_m3,
            MIN_DENSITY_KG_M3,
            MAX_DENSITY_KG_M3,
        )?;
        Ok(())
    }
}

/// Structural boundary support condition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SupportCondition {
    /// Clamped cantilever: `u = (0, 0, 0)` on the `x = 0` root face.
    /// `tip_force_n` is applied as uniform traction on the `x = L` free end face.
    CantileverFixedXMin,
    /// Fixed-fixed beam/bracket: `u = (0, 0, 0)` on both `x = 0` and `x = L` faces.
    /// `tip_force_n` is applied as uniform traction on the `z = H` top face.
    FixedBothEnds,
}

impl SupportCondition {
    /// Stable lowercase identifier used in JSON reports and metadata.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::CantileverFixedXMin => "cantilever_fixed_x_min",
            Self::FixedBothEnds => "fixed_both_ends",
        }
    }
}

/// External mechanical loads applied to the structural part.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StructuralLoadSpec {
    /// Total resultant force vector `[fx, fy, fz]` in Newtons distributed as a
    /// uniform surface traction on the loaded face (`x = L` for cantilever,
    /// `z = H` for fixed-both-ends).
    pub tip_force_n: [f64; 3],
    /// Additional uniform downward normal pressure in Pascals on the `z = H` top
    /// face (positive values push in the `-z` direction).
    pub top_pressure_pa: f64,
}

impl StructuralLoadSpec {
    /// Strict validation of force vector and top pressure bounds.
    pub fn validate(&self) -> Result<(), CadFemBridgeError> {
        for (idx, comp) in self.tip_force_n.iter().enumerate() {
            if !comp.is_finite() {
                return Err(CadFemBridgeError::Validation(format!(
                    "load.tip_force_n[{idx}] must be finite (got {comp})"
                )));
            }
            if comp.abs() > MAX_LOAD_MAGNITUDE_N {
                return Err(CadFemBridgeError::Validation(format!(
                    "load.tip_force_n[{idx}] magnitude {} exceeds {MAX_LOAD_MAGNITUDE_N}",
                    comp.abs()
                )));
            }
        }
        let mag = (self.tip_force_n[0].powi(2)
            + self.tip_force_n[1].powi(2)
            + self.tip_force_n[2].powi(2))
        .sqrt();
        if !mag.is_finite() || mag > MAX_LOAD_MAGNITUDE_N {
            return Err(CadFemBridgeError::Validation(format!(
                "load.tip_force_n resultant magnitude {mag} exceeds {MAX_LOAD_MAGNITUDE_N}"
            )));
        }
        if !self.top_pressure_pa.is_finite() || self.top_pressure_pa.abs() > MAX_PRESSURE_PA {
            return Err(CadFemBridgeError::Validation(format!(
                "load.top_pressure_pa must be finite and within [-{MAX_PRESSURE_PA}, {MAX_PRESSURE_PA}] (got {})",
                self.top_pressure_pa
            )));
        }
        Ok(())
    }
}

/// Complete parametric CAD + FEM specification for [`run_cad_fem_bridge`].
///
/// Geometry dimensions are authored in millimetres (matching `parametric_cad`'s
/// canonical unit) and converted to SI metres (`1e-3`) for the 3D FEM solve.
#[derive(Debug, Clone, PartialEq)]
pub struct CadFemBridgeSpec {
    /// Path-safe identifier `[A-Za-z0-9_-]{1,64}` used in output filenames and `AssetDb` URIs.
    pub part_name: String,
    /// Beam / bracket length along `+X` in millimetres.
    pub length_mm: f64,
    /// Beam / bracket width along `+Y` in millimetres.
    pub width_mm: f64,
    /// Beam / bracket height (thickness) along `+Z` in millimetres.
    pub height_mm: f64,
    /// Optional additional `parametric_cad` parameter expressions (`name -> expr`)
    /// evaluated together with `beam_length_mm`, `beam_width_mm`, `beam_height_mm`.
    /// Expressions may reference `beam_length_mm`, `beam_width_mm`, `beam_height_mm`
    /// or override them via derived formulas; cycles and unknown identifiers fail closed.
    pub extra_parameters: BTreeMap<String, String>,
    /// Mesh subdivisions along X (`1..=MAX_SUBDIV_AXIS`).
    pub nx: usize,
    /// Mesh subdivisions along Y (`1..=MAX_SUBDIV_AXIS`).
    pub ny: usize,
    /// Mesh subdivisions along Z (`1..=MAX_SUBDIV_AXIS`).
    pub nz: usize,
    /// Isotropic linear-elastic material specification.
    pub material: StructuralMaterialSpec,
    /// Structural boundary condition mode.
    pub support: SupportCondition,
    /// External traction / pressure loading.
    pub load: StructuralLoadSpec,
    /// Minimum required von Mises safety factor for `passed == true`.
    pub safety_factor_target: f64,
}

impl Default for CadFemBridgeSpec {
    fn default() -> Self {
        Self {
            part_name: "cantilever_bracket".to_string(),
            length_mm: 200.0,
            width_mm: 25.0,
            height_mm: 20.0,
            extra_parameters: BTreeMap::new(),
            nx: 10,
            ny: 2,
            nz: 2,
            material: StructuralMaterialSpec::aluminum_6061(),
            support: SupportCondition::CantileverFixedXMin,
            load: StructuralLoadSpec {
                tip_force_n: [0.0, 0.0, -500.0],
                top_pressure_pa: 0.0,
            },
            safety_factor_target: 2.0,
        }
    }
}

impl CadFemBridgeSpec {
    /// Strict fail-closed validation of all fields prior to CAD/FEM computation or I/O.
    pub fn validate(&self) -> Result<(), CadFemBridgeError> {
        validate_part_name(&self.part_name)?;

        validate_range("length_mm", self.length_mm, MIN_DIM_MM, MAX_DIM_MM)?;
        validate_range("width_mm", self.width_mm, MIN_DIM_MM, MAX_DIM_MM)?;
        validate_range("height_mm", self.height_mm, MIN_DIM_MM, MAX_DIM_MM)?;

        let min_dim = self.length_mm.min(self.width_mm).min(self.height_mm);
        let max_dim = self.length_mm.max(self.width_mm).max(self.height_mm);
        if max_dim / min_dim > MAX_ASPECT_RATIO {
            return Err(CadFemBridgeError::Validation(format!(
                "part aspect ratio {:.2} exceeds MAX_ASPECT_RATIO={MAX_ASPECT_RATIO}",
                max_dim / min_dim
            )));
        }

        if self.extra_parameters.len() > MAX_EXTRA_PARAMETERS {
            return Err(CadFemBridgeError::Validation(format!(
                "extra_parameters count {} exceeds MAX_EXTRA_PARAMETERS={MAX_EXTRA_PARAMETERS}",
                self.extra_parameters.len()
            )));
        }
        for (key, expr) in &self.extra_parameters {
            validate_single_line_text("extra_parameters.key", key, 64)?;
            validate_single_line_text("extra_parameters.expr", expr, 256)?;
        }

        for (axis, n) in [("nx", self.nx), ("ny", self.ny), ("nz", self.nz)] {
            if !(MIN_SUBDIV..=MAX_SUBDIV_AXIS).contains(&n) {
                return Err(CadFemBridgeError::Validation(format!(
                    "{axis} ({n}) must be in {MIN_SUBDIV}..={MAX_SUBDIV_AXIS}"
                )));
            }
        }
        let total_cells = self
            .nx
            .checked_mul(self.ny)
            .and_then(|v| v.checked_mul(self.nz))
            .ok_or_else(|| CadFemBridgeError::Validation("mesh cell count overflow".to_string()))?;
        if total_cells == 0 || total_cells > MAX_TOTAL_CELLS {
            return Err(CadFemBridgeError::Validation(format!(
                "total hex cells ({total_cells}) must be in 1..={MAX_TOTAL_CELLS}"
            )));
        }

        let n_nodes = (self.nx + 1)
            .checked_mul(self.ny + 1)
            .and_then(|v| v.checked_mul(self.nz + 1))
            .ok_or_else(|| CadFemBridgeError::Validation("mesh node count overflow".to_string()))?;
        let n_dofs = n_nodes
            .checked_mul(3)
            .ok_or_else(|| CadFemBridgeError::Validation("mesh DOF count overflow".to_string()))?;
        if n_dofs > FEM_MAX_DOFS {
            return Err(CadFemBridgeError::Validation(format!(
                "mesh DOF count ({n_dofs}) exceeds FEM_MAX_DOFS={FEM_MAX_DOFS}"
            )));
        }

        self.material.validate()?;
        self.load.validate()?;
        validate_range(
            "safety_factor_target",
            self.safety_factor_target,
            MIN_SAFETY_FACTOR_TARGET,
            MAX_SAFETY_FACTOR_TARGET,
        )?;
        Ok(())
    }
}

/// Summary of the evaluated parametric CAD solid.
#[derive(Debug, Clone, PartialEq)]
pub struct CadGeometrySummary {
    pub part_revision: u64,
    pub evaluated_parameters: BTreeMap<String, f64>,
    pub length_mm: f64,
    pub width_mm: f64,
    pub height_mm: f64,
    pub volume_mm3: f64,
    pub surface_area_mm2: f64,
    pub centroid_mm: [f64; 3],
    pub mass_kg: f64,
}

/// Summary of the tetrahedral FEM mesh and its `mesh_kernel` surface verification.
#[derive(Debug, Clone, PartialEq)]
pub struct FemMeshSummary {
    pub node_count: usize,
    pub tet_count: usize,
    pub dof_count: usize,
    pub fixed_dof_count: usize,
    pub loaded_face_count: usize,
    pub boundary_triangle_count: usize,
    pub surface_watertight: bool,
    pub surface_euler_characteristic: i128,
    pub mesh_volume_m3: f64,
    pub cad_volume_rel_diff: f64,
    pub quality: MeshQualitySummary,
}

/// Per-node displacement and recovered stress record emitted to the CSV artifact.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NodalResultRow {
    pub node_id: usize,
    pub position_m: [f64; 3],
    pub displacement_m: [f64; 3],
    pub displacement_mag_m: f64,
    pub stress_voigt_pa: [f64; 6],
    pub von_mises_pa: f64,
    pub principal_stresses_pa: [f64; 3],
    /// `yield_strength_pa / von_mises_pa`, or `f64::INFINITY` when `von_mises_pa == 0.0`.
    pub safety_factor: f64,
}

/// One emitted and [`AssetDb`]-registered bridge deliverable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredArtifact {
    pub role: &'static str,
    pub uri: String,
    pub path: PathBuf,
    pub asset_id: AssetId,
    pub kind: AssetKind,
    pub sha256: String,
    pub byte_len: usize,
}

/// Complete output of [`run_cad_fem_bridge`].
#[derive(Debug, Clone, PartialEq)]
pub struct CadFemBridgeReport {
    pub part_name: String,
    pub support: SupportCondition,
    pub cad: CadGeometrySummary,
    pub mesh: FemMeshSummary,
    /// Maximum nodal Euclidean displacement magnitude, in metres.
    pub max_displacement_m: f64,
    /// Node index achieving `max_displacement_m`.
    pub max_displacement_node: usize,
    /// Maximum displacement vector `[ux, uy, uz]` at `max_displacement_node`, metres.
    pub max_displacement_vec_m: [f64; 3],
    /// Conservative element-level peak von Mises stress across all tets, Pascals.
    pub peak_von_mises_pa: f64,
    /// Element index achieving `peak_von_mises_pa`.
    pub peak_von_mises_element: usize,
    /// Continuous volume-weighted nodal peak von Mises stress, Pascals.
    pub nodal_peak_von_mises_pa: f64,
    /// Principal stresses `(s1 >= s2 >= s3)` and orthonormal frame at the peak-stress element.
    pub peak_element_principals: PrincipalStresses,
    /// Stress invariants `(I1, I2, I3, J2, J3)` at the peak-stress element.
    pub peak_element_invariants: StressInvariants,
    /// Maximum shear stress `(s1 - s3) / 2` at the peak-stress element, Pascals.
    pub peak_element_max_shear_pa: f64,
    /// Von Mises safety factor report (`yield_strength_pa / peak_von_mises_pa`).
    pub von_mises_safety: SafetyFactorReport,
    /// Tresca safety factor report (`yield_strength_pa / peak_tresca_pa`).
    pub tresca_safety: SafetyFactorReport,
    /// Minimum von Mises safety factor (`von_mises_safety.min_safety_factor`).
    pub safety_factor: f64,
    /// Target safety factor from [`CadFemBridgeSpec::safety_factor_target`].
    pub safety_factor_target: f64,
    /// True iff `safety_factor >= safety_factor_target` (and zero yielding elements if target >= 1).
    pub passed: bool,
    /// Zienkiewicz-Zhu global relative energy-norm discretization error indicator `[0, 1]`.
    pub zz_global_relative_error: f64,
    /// Static equilibrium force residual `[fx, fy, fz]`, Newtons.
    pub force_residual_n: [f64; 3],
    /// Relative static force residual.
    pub relative_force_residual: f64,
    /// Relative static moment residual.
    pub relative_moment_residual: f64,
    /// Applied total force `[fx, fy, fz]`, Newtons.
    pub applied_force_n: [f64; 3],
    /// Total support reaction force `[rx, ry, rz]`, Newtons.
    pub reaction_force_n: [f64; 3],
    /// Classical Euler-Bernoulli cantilever tip deflection reference (metres), if applicable.
    pub euler_bernoulli_tip_deflection_m: Option<f64>,
    /// Classical Euler-Bernoulli cantilever root bending stress reference (Pa), if applicable.
    pub euler_bernoulli_root_stress_pa: Option<f64>,
    /// Per-node displacement and stress rows (in ascending `node_id` order).
    pub nodal_results: Vec<NodalResultRow>,
    /// Heatmap dimensions `(width_px, height_px)`.
    pub heatmap_size: (u32, u32),
    /// Rendered RGBA8 heatmap pixels (row-major, top-to-bottom).
    pub heatmap_rgba: Vec<u8>,
    /// Canonical CSV text written to `<part_name>.nodal_results.csv`.
    pub nodal_csv: String,
    /// Canonical JSON report text written to `<part_name>.structural_report.json`.
    pub report_json: String,
    /// Registered parametric CAD part artifact.
    pub cad_artifact: RegisteredArtifact,
    /// Registered nodal displacement & stress CSV artifact.
    pub csv_artifact: RegisteredArtifact,
    /// Registered von Mises heatmap PNG artifact.
    pub heatmap_artifact: RegisteredArtifact,
    /// Registered structural JSON report artifact.
    pub report_artifact: RegisteredArtifact,
}

// ---------------------------------------------------------------------------
// Validation helpers
// ---------------------------------------------------------------------------

/// Validates that `name` is a safe single-segment ASCII identifier with no path
/// separators, traversal segments, control characters, or Windows device names.
pub fn validate_part_name(name: &str) -> Result<(), CadFemBridgeError> {
    if name.is_empty() || name.len() > MAX_PART_NAME_LEN {
        return Err(CadFemBridgeError::Validation(format!(
            "part_name length must be in 1..={MAX_PART_NAME_LEN} (got {})",
            name.len()
        )));
    }
    if name.contains("..")
        || name.contains('/')
        || name.contains('\\')
        || name.contains(':')
        || name.chars().any(char::is_control)
    {
        return Err(CadFemBridgeError::Validation(format!(
            "part_name `{name}` contains forbidden path or control characters"
        )));
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(CadFemBridgeError::Validation(format!(
            "part_name `{name}` must match [A-Za-z0-9_-]+"
        )));
    }
    let upper = name.to_ascii_uppercase();
    if WINDOWS_RESERVED_NAMES.contains(&upper.as_str()) {
        return Err(CadFemBridgeError::Validation(format!(
            "part_name `{name}` is a reserved device name"
        )));
    }
    Ok(())
}

fn validate_single_line_text(
    field: &str,
    value: &str,
    max_len: usize,
) -> Result<(), CadFemBridgeError> {
    if value.trim().is_empty() || value.len() > max_len {
        return Err(CadFemBridgeError::Validation(format!(
            "{field} must be non-empty and at most {max_len} bytes"
        )));
    }
    if value.chars().any(char::is_control) {
        return Err(CadFemBridgeError::Validation(format!(
            "{field} must not contain control characters"
        )));
    }
    Ok(())
}

fn validate_range(field: &str, val: f64, lo: f64, hi: f64) -> Result<(), CadFemBridgeError> {
    if !val.is_finite() {
        return Err(CadFemBridgeError::Validation(format!(
            "{field} must be finite (got {val})"
        )));
    }
    if !(lo..=hi).contains(&val) {
        return Err(CadFemBridgeError::Validation(format!(
            "{field} ({val}) must be in [{lo}, {hi}]"
        )));
    }
    Ok(())
}

fn validate_out_dir(out_dir: &Path) -> Result<PathBuf, CadFemBridgeError> {
    if out_dir.as_os_str().is_empty() {
        return Err(CadFemBridgeError::Validation(
            "out_dir must not be empty".to_string(),
        ));
    }
    if let Some(s) = out_dir.to_str()
        && s.chars().any(char::is_control)
    {
        return Err(CadFemBridgeError::Validation(
            "out_dir must not contain control characters".to_string(),
        ));
    }
    for comp in out_dir.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(CadFemBridgeError::Validation(format!(
                "out_dir `{}` must not contain parent-directory traversal (`..`)",
                out_dir.display()
            )));
        }
    }
    let normalized: PathBuf = out_dir.components().collect();
    if normalized.as_os_str().is_empty() {
        return Err(CadFemBridgeError::Validation(
            "out_dir normalized to empty path".to_string(),
        ));
    }
    Ok(normalized)
}

fn safe_output_filename(part_name: &str, suffix: &str) -> Result<String, CadFemBridgeError> {
    let file_name = format!("{part_name}.{suffix}");
    let rel = Path::new(&file_name);
    let mut comps = rel.components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(_)), None) => Ok(file_name),
        _ => Err(CadFemBridgeError::Validation(format!(
            "unsafe output filename `{file_name}`"
        ))),
    }
}

#[inline]
fn clean_zero(v: f64) -> f64 {
    if v == 0.0 { 0.0 } else { v }
}

// ---------------------------------------------------------------------------
// Stage 1: Parametric CAD construction & evaluation
// ---------------------------------------------------------------------------

struct CadStageOutput {
    summary: CadGeometrySummary,
    canonical_doc: String,
}

fn build_parametric_cad_part(spec: &CadFemBridgeSpec) -> Result<CadStageOutput, CadFemBridgeError> {
    let mut table = ParameterTable::new();
    table
        .set("beam_length_mm", &format!("{:.12}", spec.length_mm))
        .map_err(|e| CadFemBridgeError::Cad(e.to_string()))?;
    table
        .set("beam_width_mm", &format!("{:.12}", spec.width_mm))
        .map_err(|e| CadFemBridgeError::Cad(e.to_string()))?;
    table
        .set("beam_height_mm", &format!("{:.12}", spec.height_mm))
        .map_err(|e| CadFemBridgeError::Cad(e.to_string()))?;
    table
        .set("cross_section_area_mm2", "beam_width_mm * beam_height_mm")
        .map_err(|e| CadFemBridgeError::Cad(e.to_string()))?;
    table
        .set(
            "moment_of_inertia_mm4",
            "beam_width_mm * beam_height_mm^3 / 12",
        )
        .map_err(|e| CadFemBridgeError::Cad(e.to_string()))?;
    table
        .set(
            "section_modulus_mm3",
            "beam_width_mm * beam_height_mm^2 / 6",
        )
        .map_err(|e| CadFemBridgeError::Cad(e.to_string()))?;

    for (name, expr) in &spec.extra_parameters {
        table
            .set(name.as_str(), expr.as_str())
            .map_err(|e| CadFemBridgeError::Cad(e.to_string()))?;
    }

    let evaluated = table
        .evaluate()
        .map_err(|e| CadFemBridgeError::Cad(e.to_string()))?;

    let length_mm = evaluated
        .get("beam_length_mm")
        .copied()
        .ok_or_else(|| CadFemBridgeError::Cad("missing evaluated beam_length_mm".to_string()))?;
    let width_mm = evaluated
        .get("beam_width_mm")
        .copied()
        .ok_or_else(|| CadFemBridgeError::Cad("missing evaluated beam_width_mm".to_string()))?;
    let height_mm = evaluated
        .get("beam_height_mm")
        .copied()
        .ok_or_else(|| CadFemBridgeError::Cad("missing evaluated beam_height_mm".to_string()))?;

    // Re-validate post-expression dimensions fail-closed in case extra_parameters overrode them.
    validate_range(
        "evaluated.beam_length_mm",
        length_mm,
        MIN_DIM_MM,
        MAX_DIM_MM,
    )?;
    validate_range("evaluated.beam_width_mm", width_mm, MIN_DIM_MM, MAX_DIM_MM)?;
    validate_range(
        "evaluated.beam_height_mm",
        height_mm,
        MIN_DIM_MM,
        MAX_DIM_MM,
    )?;
    let min_d = length_mm.min(width_mm).min(height_mm);
    let max_d = length_mm.max(width_mm).max(height_mm);
    if max_d / min_d > MAX_ASPECT_RATIO {
        return Err(CadFemBridgeError::Validation(format!(
            "evaluated part aspect ratio {:.2} exceeds MAX_ASPECT_RATIO={MAX_ASPECT_RATIO}",
            max_d / min_d
        )));
    }

    let cfg =
        ParametricConfig::default_config().map_err(|e| CadFemBridgeError::Cad(e.to_string()))?;
    let mut session = PartSession::new(cfg).map_err(|e| CadFemBridgeError::Cad(e.to_string()))?;

    // Build a nominal rectangular beam template and drive it via ParameterBindings.
    let init_l = 10.0_f64;
    let init_w = 10.0_f64;
    let init_h = 10.0_f64;

    let sketch_feature = FeatureNode {
        id: FeatureId(1),
        kind: FeatureKind::Sketch(SketchSpec {
            plane: SketchPlane::XY,
            points: vec![
                SketchPoint {
                    id: 0,
                    x: 0.0,
                    y: 0.0,
                },
                SketchPoint {
                    id: 1,
                    x: init_l,
                    y: 0.0,
                },
                SketchPoint {
                    id: 2,
                    x: init_l,
                    y: init_w,
                },
                SketchPoint {
                    id: 3,
                    x: 0.0,
                    y: init_w,
                },
            ],
            segments: vec![
                SketchSegment {
                    id: 0,
                    start: 0,
                    end: 1,
                },
                SketchSegment {
                    id: 1,
                    start: 1,
                    end: 2,
                },
                SketchSegment {
                    id: 2,
                    start: 2,
                    end: 3,
                },
                SketchSegment {
                    id: 3,
                    start: 3,
                    end: 0,
                },
            ],
            constraints: vec![
                SketchConstraint::FixedPoint {
                    point: 0,
                    x: 0.0,
                    y: 0.0,
                },
                SketchConstraint::Horizontal { p1: 0, p2: 1 },
                SketchConstraint::NamedDimension {
                    name: "length".to_string(),
                    p1: 0,
                    p2: 1,
                    axis: DimensionAxis::X,
                    value_mm: init_l,
                },
                SketchConstraint::Vertical { p1: 1, p2: 2 },
                SketchConstraint::NamedDimension {
                    name: "width".to_string(),
                    p1: 1,
                    p2: 2,
                    axis: DimensionAxis::Y,
                    value_mm: init_w,
                },
                SketchConstraint::Horizontal { p1: 3, p2: 2 },
                SketchConstraint::Vertical { p1: 0, p2: 3 },
            ],
        }),
    };

    let extrude_feature = FeatureNode {
        id: FeatureId(2),
        kind: FeatureKind::Extrude(ExtrudeSpec {
            sketch: FeatureId(1),
            base_solid: None,
            attach_face: None,
            height_mm: init_h,
            height_dim_name: Some("height".to_string()),
            direction_sign: 1,
        }),
    };

    session
        .apply_command(CadCommand::AddFeature(sketch_feature))
        .map_err(|e| CadFemBridgeError::Cad(e.to_string()))?;
    session
        .apply_command(CadCommand::AddFeature(extrude_feature))
        .map_err(|e| CadFemBridgeError::Cad(e.to_string()))?;

    let bindings = [
        ParameterBinding::new(FeatureId(1), "length", "beam_length_mm"),
        ParameterBinding::new(FeatureId(1), "width", "beam_width_mm"),
        ParameterBinding::new(FeatureId(2), "height", "beam_height_mm"),
    ];
    let _updated = apply_parameters(&mut session, &table, &bindings)
        .map_err(|e| CadFemBridgeError::Cad(e.to_string()))?;

    let solid = session.final_solid().ok_or_else(|| {
        CadFemBridgeError::Cad("parametric session produced no solid".to_string())
    })?;
    let mp = solid
        .mass_properties()
        .map_err(|e| CadFemBridgeError::Cad(e.to_string()))?;

    if !mp.volume_mm3.is_finite() || mp.volume_mm3 <= 0.0 {
        return Err(CadFemBridgeError::Cad(format!(
            "parametric CAD solid produced non-positive volume {}",
            mp.volume_mm3
        )));
    }
    let mass_kg = (mp.volume_mm3 * 1e-9) * spec.material.density_kg_m3;
    if !mass_kg.is_finite() || mass_kg <= 0.0 {
        return Err(CadFemBridgeError::Cad("non-finite part mass".to_string()));
    }

    let doc_text = session
        .save_to_string()
        .map_err(|e| CadFemBridgeError::Cad(e.to_string()))?;
    let mut canonical_doc = String::new();
    let _ = writeln!(canonical_doc, "# PARAMETERS");
    canonical_doc.push_str(&table.to_text());
    let _ = writeln!(canonical_doc, "# PART_DOCUMENT");
    canonical_doc.push_str(&doc_text);
    if !canonical_doc.ends_with('\n') {
        canonical_doc.push('\n');
    }

    let summary = CadGeometrySummary {
        part_revision: session.revision(),
        evaluated_parameters: evaluated,
        length_mm,
        width_mm,
        height_mm,
        volume_mm3: mp.volume_mm3,
        surface_area_mm2: mp.surface_area_mm2,
        centroid_mm: [
            clean_zero(mp.centroid_mm[0]),
            clean_zero(mp.centroid_mm[1]),
            clean_zero(mp.centroid_mm[2]),
        ],
        mass_kg,
    };

    Ok(CadStageOutput {
        summary,
        canonical_doc,
    })
}

// ---------------------------------------------------------------------------
// Stage 2: Conformal TetMesh generation & mesh_kernel surface verification
// ---------------------------------------------------------------------------

struct MeshStageOutput {
    tet_mesh: TetMesh,
    boundary_triangles: Vec<[usize; 3]>,
    quality: MeshQualitySummary,
    surface_watertight: bool,
    surface_euler_characteristic: i128,
    mesh_volume_m3: f64,
    cad_volume_rel_diff: f64,
}

fn extract_outward_boundary_triangles(mesh: &TetMesh) -> Vec<[usize; 3]> {
    // Outward-oriented faces for a positively oriented tet [a, b, c, d].
    let mut counts: HashMap<[usize; 3], ([usize; 3], u32)> =
        HashMap::with_capacity(2 * mesh.tets.len());
    for &[a, b, c, d] in &mesh.tets {
        for face in [[a, c, b], [a, b, d], [a, d, c], [b, c, d]] {
            let mut key = face;
            key.sort_unstable();
            let entry = counts.entry(key).or_insert((face, 0));
            entry.1 += 1;
        }
    }
    let mut boundary: Vec<[usize; 3]> = counts
        .into_values()
        .filter(|&(_, count)| count == 1)
        .map(|(face, _)| face)
        .collect();
    boundary.sort_unstable();
    boundary
}

fn build_and_verify_mesh(
    spec: &CadFemBridgeSpec,
    cad: &CadGeometrySummary,
) -> Result<MeshStageOutput, CadFemBridgeError> {
    let lx_m = cad.length_mm * 1e-3;
    let ly_m = cad.width_mm * 1e-3;
    let lz_m = cad.height_mm * 1e-3;

    let tet_mesh = TetMesh::structured_box(lx_m, ly_m, lz_m, spec.nx, spec.ny, spec.nz);
    tet_mesh
        .validate()
        .map_err(|e| CadFemBridgeError::Mesh(e.to_string()))?;

    let mesh_volume_m3 = tet_mesh.volume();
    let cad_volume_m3 = cad.volume_mm3 * 1e-9;
    let cad_volume_rel_diff = (mesh_volume_m3 - cad_volume_m3).abs() / cad_volume_m3;
    if !cad_volume_rel_diff.is_finite() || cad_volume_rel_diff > VOLUME_PARITY_REL_TOL {
        return Err(CadFemBridgeError::Mesh(format!(
            "tet mesh volume {mesh_volume_m3:.9e} m^3 diverged from CAD solid volume {cad_volume_m3:.9e} m^3 (rel diff {cad_volume_rel_diff:.3e})"
        )));
    }

    let boundary_triangles = extract_outward_boundary_triangles(&tet_mesh);
    // Compact surface vertices so mesh_kernel inspects only boundary topology.
    let mut node_to_surf: BTreeMap<usize, usize> = BTreeMap::new();
    let mut surf_verts: Vec<MeshVec3> = Vec::new();
    let mut surf_tris: Vec<[usize; 3]> = Vec::with_capacity(boundary_triangles.len());
    for &[a, b, c] in &boundary_triangles {
        let map_v =
            |nid: usize, map: &mut BTreeMap<usize, usize>, verts: &mut Vec<MeshVec3>| -> usize {
                if let Some(&idx) = map.get(&nid) {
                    idx
                } else {
                    let idx = verts.len();
                    verts.push(MeshVec3::from_dvec3(tet_mesh.nodes[nid]));
                    map.insert(nid, idx);
                    idx
                }
            };
        let sa = map_v(a, &mut node_to_surf, &mut surf_verts);
        let sb = map_v(b, &mut node_to_surf, &mut surf_verts);
        let sc = map_v(c, &mut node_to_surf, &mut surf_verts);
        surf_tris.push([sa, sb, sc]);
    }

    let surface_mesh = SurfaceMesh::from_triangles(surf_verts, &surf_tris)
        .map_err(|e| CadFemBridgeError::Mesh(format!("mesh_kernel surface check failed: {e}")))?;
    let surface_watertight = surface_mesh.is_watertight();
    let surface_euler_characteristic = surface_mesh.euler_characteristic();
    if !surface_watertight {
        return Err(CadFemBridgeError::Mesh(
            "extracted FEM boundary surface is not watertight".to_string(),
        ));
    }
    if surface_euler_characteristic != 2 {
        return Err(CadFemBridgeError::Mesh(format!(
            "expected genus-0 boundary surface Euler characteristic 2, got {surface_euler_characteristic}"
        )));
    }

    let qualities = tet_quality(&tet_mesh)
        .map_err(|e| CadFemBridgeError::Mesh(format!("tet quality evaluation failed: {e}")))?;
    let quality = quality_summary(&qualities)
        .map_err(|e| CadFemBridgeError::Mesh(format!("tet quality summary failed: {e}")))?;

    Ok(MeshStageOutput {
        tet_mesh,
        boundary_triangles,
        quality,
        surface_watertight,
        surface_euler_characteristic,
        mesh_volume_m3,
        cad_volume_rel_diff,
    })
}

// ---------------------------------------------------------------------------
// Stage 3: Linear Static Elasticity Solve & Stress Post-Processing
// ---------------------------------------------------------------------------

struct FemStageOutput {
    fixed_dof_count: usize,
    loaded_face_count: usize,
    max_displacement_m: f64,
    max_displacement_node: usize,
    max_displacement_vec_m: [f64; 3],
    peak_von_mises_pa: f64,
    peak_von_mises_element: usize,
    nodal_peak_von_mises_pa: f64,
    peak_element_principals: PrincipalStresses,
    peak_element_invariants: StressInvariants,
    peak_element_max_shear_pa: f64,
    von_mises_safety: SafetyFactorReport,
    tresca_safety: SafetyFactorReport,
    zz_report: ZzErrorReport,
    force_residual_n: [f64; 3],
    relative_force_residual: f64,
    relative_moment_residual: f64,
    applied_force_n: [f64; 3],
    reaction_force_n: [f64; 3],
    euler_bernoulli_tip_deflection_m: Option<f64>,
    euler_bernoulli_root_stress_pa: Option<f64>,
    nodal_results: Vec<NodalResultRow>,
}

fn default_fem_config() -> FemConfig {
    FemConfig {
        max_config_bytes: 65_536,
        max_dofs: FEM_MAX_DOFS,
        cg_max_iters: 5_000,
        cg_tol: 1e-10,
        deflection_tol_rel: 0.01,
        modal_tol_rel: 0.02,
        run_id: "iw7b-cad-fem".to_string(),
        artifact_subdir: "iw7b-cad-fem".to_string(),
    }
}

fn solve_structural_fem(
    spec: &CadFemBridgeSpec,
    cad: &CadGeometrySummary,
    mesh_stage: &MeshStageOutput,
) -> Result<FemStageOutput, CadFemBridgeError> {
    let mesh = &mesh_stage.tet_mesh;
    let lx_m = cad.length_mm * 1e-3;
    let ly_m = cad.width_mm * 1e-3;
    let lz_m = cad.height_mm * 1e-3;
    let coord_tol = 1e-12 * lx_m.max(ly_m).max(lz_m);

    // 1. Dirichlet displacement BCs
    let mut dirichlet: Vec<(usize, f64)> = Vec::new();
    for (nid, node) in mesh.nodes.iter().enumerate() {
        let clamped = match spec.support {
            SupportCondition::CantileverFixedXMin => node.x <= coord_tol,
            SupportCondition::FixedBothEnds => {
                node.x <= coord_tol || (lx_m - node.x).abs() <= coord_tol
            }
        };
        if clamped {
            dirichlet.push((3 * nid, 0.0));
            dirichlet.push((3 * nid + 1, 0.0));
            dirichlet.push((3 * nid + 2, 0.0));
        }
    }
    let fixed_dof_count = dirichlet.len();

    // 2. Consistent uniform boundary triangle tractions
    let tip_f = FemVec3::new(
        spec.load.tip_force_n[0],
        spec.load.tip_force_n[1],
        spec.load.tip_force_n[2],
    );
    let has_tip_force = tip_f.x != 0.0 || tip_f.y != 0.0 || tip_f.z != 0.0;
    let has_top_pressure = spec.load.top_pressure_pa != 0.0;

    let end_face_area_m2 = ly_m * lz_m;
    let top_face_area_m2 = lx_m * ly_m;

    let mut tractions: Vec<TractionFace> = Vec::new();
    for &tri in &mesh_stage.boundary_triangles {
        let on_x_max = tri
            .iter()
            .all(|&n| (lx_m - mesh.nodes[n].x).abs() <= coord_tol);
        let on_z_max = tri
            .iter()
            .all(|&n| (lz_m - mesh.nodes[n].z).abs() <= coord_tol);

        let mut t = FemVec3::ZERO;
        let mut active = false;

        match spec.support {
            SupportCondition::CantileverFixedXMin => {
                if has_tip_force && on_x_max {
                    t += tip_f * (1.0 / end_face_area_m2);
                    active = true;
                }
            }
            SupportCondition::FixedBothEnds => {
                if has_tip_force && on_z_max {
                    t += tip_f * (1.0 / top_face_area_m2);
                    active = true;
                }
            }
        }
        if has_top_pressure && on_z_max {
            t += FemVec3::new(0.0, 0.0, -spec.load.top_pressure_pa);
            active = true;
        }
        if active {
            tractions.push(TractionFace {
                nodes: tri,
                traction_pa: t,
            });
        }
    }
    let loaded_face_count = tractions.len();

    let materials = [ElasticMaterial {
        youngs_pa: spec.material.youngs_pa,
        poisson: spec.material.poisson,
        alpha_per_k: 0.0,
    }];
    let element_material = vec![0_usize; mesh.tets.len()];
    let problem = TetElasticProblem {
        mesh,
        materials: &materials,
        element_material: &element_material,
        dirichlet: &dirichlet,
        nodal_forces: &[],
        tractions: &tractions,
        thermal: None,
    };

    let fem_cfg = default_fem_config();
    let sol = solve_tet3d_elasticity_general(&problem, &fem_cfg)
        .map_err(|e| CadFemBridgeError::FemSolve(e.to_string()))?;

    if !sol.relative_force_residual.is_finite()
        || !sol.relative_moment_residual.is_finite()
        || sol.relative_force_residual > EQUILIBRIUM_REL_TOL
        || sol.relative_moment_residual > EQUILIBRIUM_REL_TOL
    {
        return Err(CadFemBridgeError::FemSolve(format!(
            "static equilibrium check failed: rel_force={:.3e}, rel_moment={:.3e}",
            sol.relative_force_residual, sol.relative_moment_residual
        )));
    }

    // 3. Conservative element-level safety factor analysis (von Mises & Tresca)
    let von_mises_safety = evaluate_field_safety(
        &sol.element_stress_pa,
        spec.material.yield_strength_pa,
        FailureCriterion::VonMises,
    )
    .map_err(|e| CadFemBridgeError::StressAnalysis(e.to_string()))?;
    let tresca_safety = evaluate_field_safety(
        &sol.element_stress_pa,
        spec.material.yield_strength_pa,
        FailureCriterion::Tresca,
    )
    .map_err(|e| CadFemBridgeError::StressAnalysis(e.to_string()))?;

    let peak_idx = von_mises_safety.peak_index;
    let peak_voigt = sol.element_stress_pa[peak_idx];
    let peak_element_principals = principal_stresses(&peak_voigt)
        .map_err(|e| CadFemBridgeError::StressAnalysis(e.to_string()))?;
    let peak_tensor = StressTensor3::new(
        peak_voigt[0],
        peak_voigt[1],
        peak_voigt[2],
        peak_voigt[3],
        peak_voigt[4],
        peak_voigt[5],
    );
    let peak_element_invariants = stress_invariants(&peak_tensor)
        .map_err(|e| CadFemBridgeError::StressAnalysis(e.to_string()))?;
    let peak_element_max_shear_pa = principal_max_shear(&peak_tensor)
        .map_err(|e| CadFemBridgeError::StressAnalysis(e.to_string()))?;

    // 4. Volume-weighted continuous nodal stress recovery & ZZ error estimation
    let nodal_stresses = recover_nodal_stress(mesh, &sol.element_stress_pa)
        .map_err(|e| CadFemBridgeError::StressAnalysis(e.to_string()))?;
    let zz_report = zz_error_estimate(mesh, &materials, &element_material, &sol.element_stress_pa)
        .map_err(|e| CadFemBridgeError::StressAnalysis(e.to_string()))?;

    // 5. Build deterministic per-node displacement & stress rows
    let mut max_displacement_m = 0.0_f64;
    let mut max_displacement_node = 0_usize;
    let mut max_displacement_vec_m = [0.0_f64; 3];
    let mut nodal_peak_von_mises_pa = 0.0_f64;
    let mut nodal_results = Vec::with_capacity(mesh.nodes.len());

    for (nid, (&pos, &sigma)) in mesh.nodes.iter().zip(&nodal_stresses).enumerate() {
        let u = sol.displacement(nid);
        if !u.is_finite() {
            return Err(CadFemBridgeError::FemSolve(format!(
                "non-finite displacement at node {nid}"
            )));
        }
        let u_mag = u.length();
        if u_mag > max_displacement_m {
            max_displacement_m = u_mag;
            max_displacement_node = nid;
            max_displacement_vec_m = [clean_zero(u.x), clean_zero(u.y), clean_zero(u.z)];
        }

        let vm = von_mises(&sigma);
        if !vm.is_finite() || vm < 0.0 {
            return Err(CadFemBridgeError::StressAnalysis(format!(
                "invalid nodal von Mises stress at node {nid}"
            )));
        }
        nodal_peak_von_mises_pa = nodal_peak_von_mises_pa.max(vm);

        let tensor = StressTensor3::new(sigma[0], sigma[1], sigma[2], sigma[3], sigma[4], sigma[5]);
        let principals =
            principal_3d(&tensor).map_err(|e| CadFemBridgeError::StressAnalysis(e.to_string()))?;
        let sf = if vm == 0.0 {
            f64::INFINITY
        } else {
            spec.material.yield_strength_pa / vm
        };

        nodal_results.push(NodalResultRow {
            node_id: nid,
            position_m: [clean_zero(pos.x), clean_zero(pos.y), clean_zero(pos.z)],
            displacement_m: [clean_zero(u.x), clean_zero(u.y), clean_zero(u.z)],
            displacement_mag_m: clean_zero(u_mag),
            stress_voigt_pa: sigma.map(clean_zero),
            von_mises_pa: clean_zero(vm),
            principal_stresses_pa: [
                clean_zero(principals.s1),
                clean_zero(principals.s2),
                clean_zero(principals.s3),
            ],
            safety_factor: sf,
        });
    }

    // 6. Analytical Euler-Bernoulli reference for pure vertical tip load on cantilever
    let (euler_bernoulli_tip_deflection_m, euler_bernoulli_root_stress_pa) = if spec.support
        == SupportCondition::CantileverFixedXMin
        && spec.load.tip_force_n[0] == 0.0
        && spec.load.tip_force_n[1] == 0.0
        && spec.load.tip_force_n[2] != 0.0
        && spec.load.top_pressure_pa == 0.0
    {
        let f_abs = spec.load.tip_force_n[2].abs();
        let inertia = ly_m * lz_m.powi(3) / 12.0;
        let delta = f_abs * lx_m.powi(3) / (3.0 * spec.material.youngs_pa * inertia);
        let sigma_root = 6.0 * f_abs * lx_m / (ly_m * lz_m.powi(2));
        (Some(delta), Some(sigma_root))
    } else {
        (None, None)
    };

    Ok(FemStageOutput {
        fixed_dof_count,
        loaded_face_count,
        max_displacement_m: clean_zero(max_displacement_m),
        max_displacement_node,
        max_displacement_vec_m,
        peak_von_mises_pa: clean_zero(von_mises_safety.peak_equivalent_stress_pa),
        peak_von_mises_element: peak_idx,
        nodal_peak_von_mises_pa: clean_zero(nodal_peak_von_mises_pa),
        peak_element_principals,
        peak_element_invariants,
        peak_element_max_shear_pa: clean_zero(peak_element_max_shear_pa),
        von_mises_safety,
        tresca_safety,
        zz_report,
        force_residual_n: [
            clean_zero(sol.force_residual.x),
            clean_zero(sol.force_residual.y),
            clean_zero(sol.force_residual.z),
        ],
        relative_force_residual: clean_zero(sol.relative_force_residual),
        relative_moment_residual: clean_zero(sol.relative_moment_residual),
        applied_force_n: [
            clean_zero(sol.applied_force.x),
            clean_zero(sol.applied_force.y),
            clean_zero(sol.applied_force.z),
        ],
        reaction_force_n: [
            clean_zero(sol.reaction_force.x),
            clean_zero(sol.reaction_force.y),
            clean_zero(sol.reaction_force.z),
        ],
        euler_bernoulli_tip_deflection_m,
        euler_bernoulli_root_stress_pa,
        nodal_results,
    })
}

// ---------------------------------------------------------------------------
// Stage 4: Deterministic Heatmap PNG, CSV, and JSON Generation
// ---------------------------------------------------------------------------

const INFERNO_STOPS: [[u8; 3]; 9] = [
    [0, 0, 4],
    [31, 12, 72],
    [85, 15, 109],
    [136, 34, 106],
    [186, 54, 85],
    [227, 89, 51],
    [249, 140, 10],
    [249, 201, 50],
    [252, 255, 164],
];

/// Maps `t` in `[0.0, 1.0]` onto the deterministic inferno RGBA8 colormap.
#[must_use]
pub fn inferno_colormap(t: f64) -> [u8; 4] {
    let t = if t.is_nan() { 0.0 } else { t.clamp(0.0, 1.0) };
    let pos = t * (INFERNO_STOPS.len() - 1) as f64;
    let lo = (pos.floor() as usize).min(INFERNO_STOPS.len() - 2);
    let frac = pos - lo as f64;
    let (a, b) = (INFERNO_STOPS[lo], INFERNO_STOPS[lo + 1]);
    let mix = |c: usize| -> u8 {
        (f64::from(a[c]) + (f64::from(b[c]) - f64::from(a[c])) * frac)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    [mix(0), mix(1), mix(2), 255]
}

/// Computes side-elevation (`length_mm x height_mm`) heatmap pixel dimensions
/// preserving aspect ratio while clamping to `[HEATMAP_MIN_PX, HEATMAP_MAX_PX]`.
#[must_use]
pub fn heatmap_dimensions(length_mm: f64, height_mm: f64) -> (u32, u32) {
    let max_edge = f64::from(HEATMAP_MAX_PX);
    let scale = max_edge / length_mm.max(height_mm);
    let px = |v: f64| ((v * scale).round() as u32).clamp(HEATMAP_MIN_PX, HEATMAP_MAX_PX);
    (px(length_mm), px(height_mm))
}

struct RenderedHeatmap {
    size: (u32, u32),
    rgba: Vec<u8>,
    png_bytes: Vec<u8>,
}

fn render_von_mises_heatmap(
    spec: &CadFemBridgeSpec,
    cad: &CadGeometrySummary,
    nodal_results: &[NodalResultRow],
) -> Result<RenderedHeatmap, CadFemBridgeError> {
    let (w, h) = heatmap_dimensions(cad.length_mm, cad.height_mm);
    let nx = spec.nx;
    let ny = spec.ny;
    let nz = spec.nz;

    // Project 3D nodal von Mises onto the X-Z side elevation by taking max across Y.
    let grid_w = nx + 1;
    let grid_h = nz + 1;
    let mut xz_grid = vec![0.0_f64; grid_w * grid_h];
    let mut max_vm = 0.0_f64;
    for k in 0..=nz {
        for i in 0..=nx {
            let mut peak_y = 0.0_f64;
            for j in 0..=ny {
                let nid = (k * (ny + 1) + j) * (nx + 1) + i;
                peak_y = peak_y.max(nodal_results[nid].von_mises_pa);
            }
            xz_grid[k * grid_w + i] = peak_y;
            max_vm = max_vm.max(peak_y);
        }
    }

    let sample_xz = |u: f64, v: f64| -> f64 {
        let gx = (u * nx as f64).clamp(0.0, nx as f64);
        let gz = (v * nz as f64).clamp(0.0, nz as f64);
        let i0 = (gx.floor() as usize).min(nx - 1);
        let k0 = (gz.floor() as usize).min(nz - 1);
        let fx = gx - i0 as f64;
        let fz = gz - k0 as f64;

        let s00 = xz_grid[k0 * grid_w + i0];
        let s10 = xz_grid[k0 * grid_w + (i0 + 1)];
        let s01 = xz_grid[(k0 + 1) * grid_w + i0];
        let s11 = xz_grid[(k0 + 1) * grid_w + (i0 + 1)];

        let bot = s00 * (1.0 - fx) + s10 * fx;
        let top = s01 * (1.0 - fx) + s11 * fx;
        bot * (1.0 - fz) + top * fz
    };

    let wu = w as usize;
    let hu = h as usize;
    let mut rgba = Vec::with_capacity(wu * hu * 4);
    for row in 0..hu {
        // row 0 = top of beam (z = H), row hu - 1 = bottom of beam (z = 0)
        let v = if hu > 1 {
            1.0 - (row as f64) / ((hu - 1) as f64)
        } else {
            0.5
        };
        for col in 0..wu {
            let u = if wu > 1 {
                (col as f64) / ((wu - 1) as f64)
            } else {
                0.5
            };
            let vm = sample_xz(u, v);
            let norm = if max_vm > 0.0 { vm / max_vm } else { 0.0 };
            rgba.extend_from_slice(&inferno_colormap(norm));
        }
    }

    let png_bytes = export_rgba_png_bytes(w, h, &rgba).map_err(CadFemBridgeError::Render)?;
    if !png_bytes.starts_with(&PNG_SIGNATURE) {
        return Err(CadFemBridgeError::Render(
            "encoded PNG failed signature self-check".to_string(),
        ));
    }

    Ok(RenderedHeatmap {
        size: (w, h),
        rgba,
        png_bytes,
    })
}

fn format_nodal_csv(rows: &[NodalResultRow]) -> String {
    let mut out = String::from(
        "node_id,x_m,y_m,z_m,ux_m,uy_m,uz_m,u_mag_m,sxx_pa,syy_pa,szz_pa,sxy_pa,syz_pa,szx_pa,von_mises_pa,s1_pa,s2_pa,s3_pa,safety_factor\n",
    );
    for r in rows {
        let sf_str = if r.safety_factor.is_finite() {
            format!("{:.9e}", clean_zero(r.safety_factor))
        } else {
            "INF".to_string()
        };
        let _ = writeln!(
            out,
            "{},{:.9e},{:.9e},{:.9e},{:.9e},{:.9e},{:.9e},{:.9e},{:.9e},{:.9e},{:.9e},{:.9e},{:.9e},{:.9e},{:.9e},{:.9e},{:.9e},{:.9e},{}",
            r.node_id,
            r.position_m[0],
            r.position_m[1],
            r.position_m[2],
            r.displacement_m[0],
            r.displacement_m[1],
            r.displacement_m[2],
            r.displacement_mag_m,
            r.stress_voigt_pa[0],
            r.stress_voigt_pa[1],
            r.stress_voigt_pa[2],
            r.stress_voigt_pa[3],
            r.stress_voigt_pa[4],
            r.stress_voigt_pa[5],
            r.von_mises_pa,
            r.principal_stresses_pa[0],
            r.principal_stresses_pa[1],
            r.principal_stresses_pa[2],
            sf_str
        );
    }
    out
}

fn j_float(v: f64) -> JsonValue {
    JsonValue::Float(clean_zero(v))
}

fn j_opt_finite_float(v: f64) -> JsonValue {
    if v.is_finite() {
        JsonValue::Float(clean_zero(v))
    } else {
        JsonValue::Null
    }
}

fn j_vec3(v: [f64; 3]) -> JsonValue {
    JsonValue::Array(vec![j_float(v[0]), j_float(v[1]), j_float(v[2])])
}

#[allow(clippy::too_many_arguments)]
fn build_structural_report_json(
    spec: &CadFemBridgeSpec,
    cad: &CadGeometrySummary,
    mesh: &FemMeshSummary,
    fem_out: &FemStageOutput,
    passed: bool,
    heatmap_size: (u32, u32),
    cad_uri: &str,
    cad_sha256: &str,
    csv_uri: &str,
    csv_sha256: &str,
    heatmap_uri: &str,
    heatmap_sha256: &str,
) -> Result<String, CadFemBridgeError> {
    let mut root = BTreeMap::new();
    root.insert(
        "schema".to_string(),
        JsonValue::String(CAD_FEM_BRIDGE_SCHEMA.to_string()),
    );
    root.insert(
        "part_name".to_string(),
        JsonValue::String(spec.part_name.clone()),
    );
    root.insert(
        "support".to_string(),
        JsonValue::String(spec.support.id().to_string()),
    );
    root.insert("passed".to_string(), JsonValue::Bool(passed));
    root.insert(
        "safety_factor_target".to_string(),
        j_float(spec.safety_factor_target),
    );
    root.insert(
        "safety_factor".to_string(),
        j_opt_finite_float(fem_out.von_mises_safety.min_safety_factor),
    );
    root.insert(
        "safety_factor_unbounded".to_string(),
        JsonValue::Bool(!fem_out.von_mises_safety.min_safety_factor.is_finite()),
    );

    // CAD section
    let mut cad_obj = BTreeMap::new();
    cad_obj.insert(
        "part_revision".to_string(),
        JsonValue::Int(cad.part_revision as i64),
    );
    cad_obj.insert("length_mm".to_string(), j_float(cad.length_mm));
    cad_obj.insert("width_mm".to_string(), j_float(cad.width_mm));
    cad_obj.insert("height_mm".to_string(), j_float(cad.height_mm));
    cad_obj.insert("volume_mm3".to_string(), j_float(cad.volume_mm3));
    cad_obj.insert(
        "surface_area_mm2".to_string(),
        j_float(cad.surface_area_mm2),
    );
    cad_obj.insert("centroid_mm".to_string(), j_vec3(cad.centroid_mm));
    cad_obj.insert("mass_kg".to_string(), j_float(cad.mass_kg));
    let mut params_obj = BTreeMap::new();
    for (k, &v) in &cad.evaluated_parameters {
        params_obj.insert(k.clone(), j_float(v));
    }
    cad_obj.insert(
        "evaluated_parameters".to_string(),
        JsonValue::Object(params_obj),
    );
    root.insert("cad".to_string(), JsonValue::Object(cad_obj));

    // Material section
    let mut mat_obj = BTreeMap::new();
    mat_obj.insert(
        "name".to_string(),
        JsonValue::String(spec.material.name.clone()),
    );
    mat_obj.insert("youngs_pa".to_string(), j_float(spec.material.youngs_pa));
    mat_obj.insert("poisson".to_string(), j_float(spec.material.poisson));
    mat_obj.insert(
        "yield_strength_pa".to_string(),
        j_float(spec.material.yield_strength_pa),
    );
    mat_obj.insert(
        "density_kg_m3".to_string(),
        j_float(spec.material.density_kg_m3),
    );
    root.insert("material".to_string(), JsonValue::Object(mat_obj));

    // Load section
    let mut load_obj = BTreeMap::new();
    load_obj.insert("tip_force_n".to_string(), j_vec3(spec.load.tip_force_n));
    load_obj.insert(
        "top_pressure_pa".to_string(),
        j_float(spec.load.top_pressure_pa),
    );
    load_obj.insert(
        "applied_force_n".to_string(),
        j_vec3(fem_out.applied_force_n),
    );
    load_obj.insert(
        "reaction_force_n".to_string(),
        j_vec3(fem_out.reaction_force_n),
    );
    load_obj.insert(
        "force_residual_n".to_string(),
        j_vec3(fem_out.force_residual_n),
    );
    load_obj.insert(
        "relative_force_residual".to_string(),
        j_float(fem_out.relative_force_residual),
    );
    load_obj.insert(
        "relative_moment_residual".to_string(),
        j_float(fem_out.relative_moment_residual),
    );
    root.insert(
        "loading_and_equilibrium".to_string(),
        JsonValue::Object(load_obj),
    );

    // Mesh section
    let mut mesh_obj = BTreeMap::new();
    mesh_obj.insert(
        "subdivisions".to_string(),
        JsonValue::Array(vec![
            JsonValue::Int(spec.nx as i64),
            JsonValue::Int(spec.ny as i64),
            JsonValue::Int(spec.nz as i64),
        ]),
    );
    mesh_obj.insert(
        "node_count".to_string(),
        JsonValue::Int(mesh.node_count as i64),
    );
    mesh_obj.insert(
        "tet_count".to_string(),
        JsonValue::Int(mesh.tet_count as i64),
    );
    mesh_obj.insert(
        "dof_count".to_string(),
        JsonValue::Int(mesh.dof_count as i64),
    );
    mesh_obj.insert(
        "fixed_dof_count".to_string(),
        JsonValue::Int(mesh.fixed_dof_count as i64),
    );
    mesh_obj.insert(
        "loaded_face_count".to_string(),
        JsonValue::Int(mesh.loaded_face_count as i64),
    );
    mesh_obj.insert(
        "boundary_triangle_count".to_string(),
        JsonValue::Int(mesh.boundary_triangle_count as i64),
    );
    mesh_obj.insert(
        "surface_watertight".to_string(),
        JsonValue::Bool(mesh.surface_watertight),
    );
    mesh_obj.insert(
        "surface_euler_characteristic".to_string(),
        JsonValue::Int(mesh.surface_euler_characteristic as i64),
    );
    mesh_obj.insert("mesh_volume_m3".to_string(), j_float(mesh.mesh_volume_m3));
    mesh_obj.insert(
        "cad_volume_rel_diff".to_string(),
        j_float(mesh.cad_volume_rel_diff),
    );
    mesh_obj.insert(
        "min_radius_ratio".to_string(),
        j_float(mesh.quality.min_radius_ratio),
    );
    mesh_obj.insert(
        "mean_radius_ratio".to_string(),
        j_float(mesh.quality.mean_radius_ratio),
    );
    mesh_obj.insert(
        "max_edge_ratio".to_string(),
        j_float(mesh.quality.max_edge_ratio),
    );
    mesh_obj.insert(
        "min_dihedral_deg".to_string(),
        j_float(mesh.quality.min_dihedral_deg),
    );
    mesh_obj.insert(
        "max_dihedral_deg".to_string(),
        j_float(mesh.quality.max_dihedral_deg),
    );
    root.insert("mesh".to_string(), JsonValue::Object(mesh_obj));

    // Structural results section
    let mut res_obj = BTreeMap::new();
    res_obj.insert(
        "max_displacement_m".to_string(),
        j_float(fem_out.max_displacement_m),
    );
    res_obj.insert(
        "max_displacement_node".to_string(),
        JsonValue::Int(fem_out.max_displacement_node as i64),
    );
    res_obj.insert(
        "max_displacement_vec_m".to_string(),
        j_vec3(fem_out.max_displacement_vec_m),
    );
    res_obj.insert(
        "peak_von_mises_pa".to_string(),
        j_float(fem_out.peak_von_mises_pa),
    );
    res_obj.insert(
        "peak_von_mises_element".to_string(),
        JsonValue::Int(fem_out.peak_von_mises_element as i64),
    );
    res_obj.insert(
        "nodal_peak_von_mises_pa".to_string(),
        j_float(fem_out.nodal_peak_von_mises_pa),
    );
    res_obj.insert(
        "peak_principal_stresses_pa".to_string(),
        j_vec3([
            fem_out.peak_element_principals.s1,
            fem_out.peak_element_principals.s2,
            fem_out.peak_element_principals.s3,
        ]),
    );
    res_obj.insert(
        "peak_max_shear_pa".to_string(),
        j_float(fem_out.peak_element_max_shear_pa),
    );
    res_obj.insert(
        "peak_invariant_i1_pa".to_string(),
        j_float(fem_out.peak_element_invariants.i1),
    );
    res_obj.insert(
        "peak_invariant_j2_pa2".to_string(),
        j_float(fem_out.peak_element_invariants.j2),
    );
    res_obj.insert(
        "von_mises_yielding_elements".to_string(),
        JsonValue::Int(fem_out.von_mises_safety.yielding_count as i64),
    );
    res_obj.insert(
        "tresca_peak_stress_pa".to_string(),
        j_float(fem_out.tresca_safety.peak_equivalent_stress_pa),
    );
    res_obj.insert(
        "tresca_safety_factor".to_string(),
        j_opt_finite_float(fem_out.tresca_safety.min_safety_factor),
    );
    res_obj.insert(
        "zz_global_relative_error".to_string(),
        j_float(fem_out.zz_report.global_relative_error),
    );
    res_obj.insert(
        "euler_bernoulli_tip_deflection_m".to_string(),
        fem_out
            .euler_bernoulli_tip_deflection_m
            .map_or(JsonValue::Null, j_float),
    );
    res_obj.insert(
        "euler_bernoulli_root_stress_pa".to_string(),
        fem_out
            .euler_bernoulli_root_stress_pa
            .map_or(JsonValue::Null, j_float),
    );
    root.insert("results".to_string(), JsonValue::Object(res_obj));

    // Heatmap section
    let mut hm_obj = BTreeMap::new();
    hm_obj.insert(
        "width_px".to_string(),
        JsonValue::Int(i64::from(heatmap_size.0)),
    );
    hm_obj.insert(
        "height_px".to_string(),
        JsonValue::Int(i64::from(heatmap_size.1)),
    );
    hm_obj.insert(
        "colormap".to_string(),
        JsonValue::String("inferno".to_string()),
    );
    hm_obj.insert(
        "projection".to_string(),
        JsonValue::String("xz_max_across_y".to_string()),
    );
    hm_obj.insert(
        "png_sha256".to_string(),
        JsonValue::String(heatmap_sha256.to_string()),
    );
    root.insert("heatmap".to_string(), JsonValue::Object(hm_obj));

    // Upstream artifact bindings
    let mk_ref = |role: &str, uri: &str, sha: &str| {
        let mut m = BTreeMap::new();
        m.insert("role".to_string(), JsonValue::String(role.to_string()));
        m.insert("uri".to_string(), JsonValue::String(uri.to_string()));
        m.insert("sha256".to_string(), JsonValue::String(sha.to_string()));
        JsonValue::Object(m)
    };
    root.insert(
        "artifacts".to_string(),
        JsonValue::Array(vec![
            mk_ref("cad_part", cad_uri, cad_sha256),
            mk_ref("nodal_csv", csv_uri, csv_sha256),
            mk_ref("von_mises_heatmap", heatmap_uri, heatmap_sha256),
        ]),
    );

    let mut json = to_json_pretty(&JsonValue::Object(root))
        .map_err(|e| CadFemBridgeError::Serialization(e.to_string()))?;
    json.push('\n');
    Ok(json)
}

// ---------------------------------------------------------------------------
// Stage 5: Symlink-guarded atomic file writes with rollback
// ---------------------------------------------------------------------------

fn io_err(path: &Path, err: std::io::Error) -> CadFemBridgeError {
    CadFemBridgeError::Io {
        path: path.to_path_buf(),
        message: err.to_string(),
    }
}

fn io_msg(path: &Path, msg: &str) -> CadFemBridgeError {
    CadFemBridgeError::Io {
        path: path.to_path_buf(),
        message: msg.to_string(),
    }
}

fn lstat(path: &Path) -> Result<Option<fs::Metadata>, CadFemBridgeError> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_err(path, e)),
    }
}

fn require_real_dir(path: &Path, meta: &fs::Metadata) -> Result<(), CadFemBridgeError> {
    if meta.file_type().is_symlink() {
        return Err(io_msg(
            path,
            "refusing to use a symbolic link as an output directory",
        ));
    }
    if !meta.is_dir() {
        return Err(io_msg(path, "path exists and is not a directory"));
    }
    Ok(())
}

/// Ensures `dir` exists as a real directory (never a symlink) and checks that
/// neither `dir` nor any newly created subdirectory nor its immediate existing
/// parent (unless it is the OS temp root) is a symlink.
fn ensure_real_out_dir(dir: &Path) -> Result<Vec<PathBuf>, CadFemBridgeError> {
    let mut missing: Vec<PathBuf> = Vec::new();
    let mut cur = dir;
    let temp_root: PathBuf = std::env::temp_dir().components().collect();

    loop {
        match lstat(cur)? {
            Some(meta) => {
                // Always forbid symlink on `dir` itself; also forbid symlink on the
                // deepest existing ancestor unless it is a root or OS temp root.
                let is_root = cur.parent().is_none() || cur == temp_root;
                if missing.is_empty() || !is_root {
                    require_real_dir(cur, &meta)?;
                }
                break;
            }
            None => {
                missing.push(cur.to_path_buf());
                match cur.parent() {
                    Some(parent) if !parent.as_os_str().is_empty() => cur = parent,
                    _ => break,
                }
            }
        }
    }

    let mut created: Vec<PathBuf> = Vec::new();
    for d in missing.into_iter().rev() {
        match fs::create_dir(&d) {
            Ok(()) => created.push(d.clone()),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => {
                for prev in created.into_iter().rev() {
                    let _ = fs::remove_dir(&prev);
                }
                return Err(io_err(&d, e));
            }
        }
        match lstat(&d) {
            Ok(Some(meta)) => {
                if let Err(e) = require_real_dir(&d, &meta) {
                    for prev in created.into_iter().rev() {
                        let _ = fs::remove_dir(&prev);
                    }
                    return Err(e);
                }
            }
            Ok(None) => {
                for prev in created.into_iter().rev() {
                    let _ = fs::remove_dir(&prev);
                }
                return Err(io_msg(&d, "output directory vanished after creation"));
            }
            Err(e) => {
                for prev in created.into_iter().rev() {
                    let _ = fs::remove_dir(&prev);
                }
                return Err(e);
            }
        }
    }
    Ok(created)
}

fn create_staging_dir(out_dir: &Path, part_name: &str) -> Result<PathBuf, CadFemBridgeError> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    for _ in 0..64 {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let candidate = out_dir.join(format!(".{part_name}.cad_fem_staging-{pid}-{n}"));
        match fs::create_dir(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(io_err(&candidate, e)),
        }
    }
    Err(io_msg(
        out_dir,
        "could not allocate a unique staging directory",
    ))
}

/// Record files actually acquired by this attempt. A recovery directory can
/// also hold un-restored originals and entries deposited by other writers.
#[derive(Clone)]
struct TrackedFile {
    id: foundation::file_id::FileId,
    meta: fs::Metadata,
}

impl TrackedFile {
    fn from_path(path: &Path) -> std::io::Result<Self> {
        let meta = fs::symlink_metadata(path)?;
        let id = foundation::file_id::FileId::from_path(path)?;
        Ok(Self { id, meta })
    }

    fn from_file(file: &fs::File) -> std::io::Result<Self> {
        let meta = file.metadata()?;
        let id = foundation::file_id::FileId::from_file(file)?;
        Ok(Self { id, meta })
    }
}

#[derive(Default)]
struct StageCleanup {
    files: BTreeMap<PathBuf, TrackedFile>,
    previous: bool,
    retain: bool,
}

fn check_publication_dir(path: &Path) -> Result<(), CadFemBridgeError> {
    let meta = lstat(path)?.ok_or_else(|| io_msg(path, "directory vanished during publication"))?;
    require_real_dir(path, &meta)
}

fn same_file(a: &TrackedFile, b: &TrackedFile) -> bool {
    a.id == b.id && a.meta.is_file() && b.meta.is_file()
}

fn unchanged_file(a: &TrackedFile, b: &TrackedFile) -> bool {
    same_file(a, b)
        && a.meta.len() == b.meta.len()
        && a.meta.modified().ok() == b.meta.modified().ok()
        && a.meta.permissions() == b.meta.permissions()
}

fn capture_renamed(path: &Path, owner: &mut TrackedFile) -> std::io::Result<()> {
    let current = TrackedFile::from_path(path)?;
    if !unchanged_file(&current, owner) {
        return Err(std::io::Error::other("artifact changed during rename"));
    }
    *owner = current;
    Ok(())
}

impl StageCleanup {
    fn check_file(&self, path: &Path) -> Result<(), CadFemBridgeError> {
        let changed = || io_msg(path, "staging file missing or changed");
        let expected = self.files.get(path).ok_or_else(changed)?;
        let Some(_) = lstat(path)? else {
            return Err(changed());
        };
        if !TrackedFile::from_path(path).is_ok_and(|current| unchanged_file(expected, &current)) {
            return Err(changed());
        }
        Ok(())
    }

    fn finish(&self, staging: &Path) -> Result<(), CadFemBridgeError> {
        if self.retain {
            return Ok(());
        }
        check_publication_dir(staging)?;
        let backup = staging.join(".backup");
        if self.previous {
            check_publication_dir(&backup)?;
        }
        for file in self.files.keys() {
            if lstat(file)?.is_some() {
                self.check_file(file)?;
                fs::remove_file(file).map_err(|e| io_err(file, e))?;
            }
        }
        if self.previous {
            fs::remove_dir(&backup).map_err(|e| io_err(&backup, e))?;
        }
        fs::remove_dir(staging).map_err(|e| io_err(staging, e))
    }
}

fn write_staged_file(
    path: &Path,
    bytes: &[u8],
    cleanup: &mut StageCleanup,
) -> Result<(), CadFemBridgeError> {
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| io_err(path, e))?;
    let written = f.write_all(bytes).and_then(|()| f.sync_all());
    let identity = TrackedFile::from_file(&f).map_err(|e| io_err(path, e))?;
    drop(f);
    let _ = lstat(path)?.ok_or_else(|| io_msg(path, "staging file disappeared"))?;
    let current = TrackedFile::from_path(path).map_err(|e| io_err(path, e))?;
    if !same_file(&identity, &current) {
        return Err(io_msg(path, "staging file replaced"));
    }
    cleanup.files.insert(path.to_owned(), current);
    written.map_err(|e| io_err(path, e))
}

/// Writes every `(filename, bytes)` pair into `out_dir` atomically via a private
/// staging directory with backup & rollback on failure. Refuses symlinks on
/// `out_dir` and on every target file.
fn write_artifacts_atomically(
    out_dir: &Path,
    part_name: &str,
    files: &[(&str, &[u8])],
) -> Result<(), CadFemBridgeError> {
    let created_dirs = ensure_real_out_dir(out_dir)?;

    // Reject symlinks or non-regular files at any destination target BEFORE mutating anything.
    for &(file, _) in files {
        let target = out_dir.join(file);
        if let Some(meta) = lstat(&target)? {
            if meta.file_type().is_symlink() {
                cleanup_created_dirs(&created_dirs);
                return Err(io_msg(&target, "refusing to overwrite a symbolic link"));
            }
            if !meta.is_file() {
                cleanup_created_dirs(&created_dirs);
                return Err(io_msg(&target, "target exists and is not a regular file"));
            }
        }
    }

    let staging = match create_staging_dir(out_dir, part_name) {
        Ok(dir) => dir,
        Err(err) => {
            cleanup_created_dirs(&created_dirs);
            return Err(err);
        }
    };

    #[cfg(test)]
    tests::before_writes(&staging);
    let mut cleanup = StageCleanup::default();
    let mut result = stage_and_commit_files(&staging, out_dir, files, &mut cleanup);

    if let Err(error) = cleanup.finish(&staging) {
        if let Err(CadFemBridgeError::Io { message, .. }) = &mut result {
            message.push_str(&format!(" (cleanup failed: {error})"));
        } else {
            // The new files are committed. Keep DB adoption possible even if
            // cleanup or the diagnostic stream itself is unavailable.
            let _ = writeln!(
                std::io::stderr().lock(),
                "CAD FEM published, cleanup failed: {error}"
            );
        }
    }
    if result.is_err() {
        cleanup_created_dirs(&created_dirs);
    }
    result
}

fn cleanup_created_dirs(created_dirs: &[PathBuf]) {
    for d in created_dirs.iter().rev() {
        let _ = fs::remove_dir(d);
    }
}

fn stage_and_commit_files(
    staging: &Path,
    out_dir: &Path,
    files: &[(&str, &[u8])],
    cleanup: &mut StageCleanup,
) -> Result<(), CadFemBridgeError> {
    check_publication_dir(staging)?;
    for &(file, bytes) in files {
        write_staged_file(&staging.join(file), bytes, cleanup)?;
    }

    let backup = staging.join(".backup");
    fs::create_dir(&backup).map_err(|e| io_err(&backup, e))?;
    cleanup.previous = true;
    let mut progress = Vec::with_capacity(files.len());
    let mut failure = None;
    for &(file, bytes) in files {
        let target = out_dir.join(file);
        let previous = backup.join(file);
        let staged = staging.join(file);
        let mut install = || {
            check_publication_dir(out_dir)?;
            check_publication_dir(&backup)?;
            let old = match lstat(&target)? {
                Some(meta) => Some(TrackedFile {
                    id: foundation::file_id::FileId::from_path(&target)
                        .map_err(|e| io_err(&target, e))?,
                    meta,
                }),
                None => None,
            };
            let had_previous = old.is_some();
            if let Some(entry) = &old {
                let meta = &entry.meta;
                if meta.file_type().is_symlink() {
                    return Err(io_msg(&target, "refusing to overwrite a symbolic link"));
                }
                if !meta.is_file() {
                    return Err(io_msg(&target, "target exists and is not a regular file"));
                }
                if lstat(&previous)?.is_some() {
                    return Err(io_msg(&previous, "backup path occupied"));
                }
                fs::rename(&target, &previous).map_err(|e| io_err(&target, e))?;
            }
            // Track even the final member between backup and installation.
            progress.push((file, had_previous, None));
            if let Some(meta) = old {
                let owner = cleanup.files.entry(previous.clone()).or_insert(meta);
                capture_renamed(&previous, owner).map_err(|e| io_err(&previous, e))?;
            }
            #[cfg(test)]
            if progress.len() == files.len() {
                tests::before_last_install(staging, &target);
            }
            check_publication_dir(out_dir)?;
            if lstat(&target)?.is_some() {
                return Err(io_msg(&target, "target appeared during publication"));
            }
            check_publication_dir(staging)?;
            cleanup.check_file(&staged)?;
            fs::rename(&staged, &target).map_err(|e| io_err(&target, e))?;
            let installed = cleanup.files.remove(&staged).expect("checked staged file");
            let (_, owner) = progress
                .last_mut()
                .expect("tracked install")
                .2
                .insert((bytes, installed));
            capture_renamed(&target, owner).map_err(|e| io_err(&target, e))?;
            Ok(())
        };
        if let Err(error) = install() {
            failure = Some(error);
            break;
        }
    }
    let Some(mut err) = failure else {
        return Ok(());
    };
    for (file, had_previous, installed) in progress.into_iter().rev() {
        if !had_previous && installed.is_none() {
            continue;
        }
        let target = out_dir.join(file);
        let previous = backup.join(file);
        let mut restore = || {
            check_publication_dir(out_dir)?;
            let current = lstat(&target)?;
            if lstat(&target)?.is_some() {
                let changed = || io_msg(&target, "target occupied or edited");
                let (expected, installed) = installed.as_ref().ok_or_else(changed)?;
                let current = TrackedFile::from_path(&target).map_err(|e| io_err(&target, e))?;
                if !unchanged_file(&current, installed) {
                    return Err(changed());
                }
                use std::io::Read as _;
                let mut input = fs::File::open(&target).map_err(|e| io_err(&target, e))?;
                let mut buf = [0; 8192];
                for part in expected.chunks(buf.len()) {
                    input
                        .read_exact(&mut buf[..part.len()])
                        .map_err(|e| io_err(&target, e))?;
                    if &buf[..part.len()] != part {
                        return Err(changed());
                    }
                }
            }
            if had_previous {
                check_publication_dir(&backup)?;
                cleanup.check_file(&previous)?;
                // Never unlink the current file to force a replacement.
                fs::rename(&previous, &target).map_err(|e| io_err(&target, e))?;
                cleanup.files.remove(&previous);
            } else if current.is_some() {
                fs::remove_file(&target).map_err(|e| io_err(&target, e))?;
            }
            Ok(())
        };
        if let Err(problem) = restore() {
            let detail = if had_previous {
                cleanup.retain = true;
                format!(
                    "restore of {} failed: {problem}. Recovery backup: {}",
                    target.display(),
                    previous.display()
                )
            } else {
                format!("rollback of {} failed: {problem}", target.display())
            };
            if let CadFemBridgeError::Io { message, .. } = &mut err {
                message.push_str(&format!(" ({detail})"));
            }
        }
    }
    Err(err)
}


// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

/// Runs the deterministic CAD Parametric <-> Sim Structural FEM Bridge.
///
/// Validates all inputs fail-closed, evaluates the parametric CAD model, meshes
/// and verifies the 3D tetrahedral solid, solves linear static elasticity,
/// computes displacements, von Mises/Tresca/principal stresses, safety factors,
/// and a von Mises heatmap PNG, registers all artifacts with dependency edges in
/// a staged copy of `db`, writes every file atomically to `out_dir`, and commits
/// `db` only after all files are safely in place.
pub fn run_cad_fem_bridge(
    spec: &CadFemBridgeSpec,
    out_dir: &Path,
    db: &mut AssetDb,
) -> Result<CadFemBridgeReport, CadFemBridgeError> {
    // 1. Fail-closed input & path validation before any computation, disk I/O, or DB mutation.
    spec.validate()?;
    let norm_out_dir = validate_out_dir(out_dir)?;

    let cad_filename = safe_output_filename(&spec.part_name, "cad_part.txt")?;
    let csv_filename = safe_output_filename(&spec.part_name, "nodal_results.csv")?;
    let heatmap_filename = safe_output_filename(&spec.part_name, "von_mises_heatmap.png")?;
    let report_filename = safe_output_filename(&spec.part_name, "structural_report.json")?;

    // 2. Parametric CAD evaluation -> B-rep Solid + mass properties + canonical doc.
    let cad_stage = build_parametric_cad_part(spec)?;

    // 3. Conformal 3D tetrahedral meshing + mesh_kernel watertight surface verification.
    let mesh_stage = build_and_verify_mesh(spec, &cad_stage.summary)?;

    // 4. Linear static 3D elasticity solve + nodal stress recovery + safety factors.
    let fem_stage = solve_structural_fem(spec, &cad_stage.summary, &mesh_stage)?;

    let mesh_summary = FemMeshSummary {
        node_count: mesh_stage.tet_mesh.nodes.len(),
        tet_count: mesh_stage.tet_mesh.tets.len(),
        dof_count: mesh_stage.tet_mesh.nodes.len() * 3,
        fixed_dof_count: fem_stage.fixed_dof_count,
        loaded_face_count: fem_stage.loaded_face_count,
        boundary_triangle_count: mesh_stage.boundary_triangles.len(),
        surface_watertight: mesh_stage.surface_watertight,
        surface_euler_characteristic: mesh_stage.surface_euler_characteristic,
        mesh_volume_m3: mesh_stage.mesh_volume_m3,
        cad_volume_rel_diff: mesh_stage.cad_volume_rel_diff,
        quality: mesh_stage.quality,
    };

    let safety_factor = fem_stage.von_mises_safety.min_safety_factor;
    let passed = safety_factor >= spec.safety_factor_target;

    // 5. Render deterministic von Mises heatmap PNG, nodal CSV, and structural JSON report.
    let RenderedHeatmap {
        size: heatmap_size,
        rgba: heatmap_rgba,
        png_bytes: heatmap_png_bytes,
    } = render_von_mises_heatmap(spec, &cad_stage.summary, &fem_stage.nodal_results)?;
    let nodal_csv = format_nodal_csv(&fem_stage.nodal_results);

    let base_uri = format!("{CAD_FEM_URI_PREFIX}/{}", spec.part_name);
    let cad_uri = format!("{base_uri}/{cad_filename}");
    let csv_uri = format!("{base_uri}/{csv_filename}");
    let heatmap_uri = format!("{base_uri}/{heatmap_filename}");
    let report_uri = format!("{base_uri}/{report_filename}");

    let cad_bytes = cad_stage.canonical_doc.into_bytes();
    let csv_bytes = nodal_csv.as_bytes().to_vec();
    let cad_sha256 = sha256_hex(&cad_bytes);
    let csv_sha256 = sha256_hex(&csv_bytes);
    let heatmap_sha256 = sha256_hex(&heatmap_png_bytes);

    let report_json = build_structural_report_json(
        spec,
        &cad_stage.summary,
        &mesh_summary,
        &fem_stage,
        passed,
        heatmap_size,
        &cad_uri,
        &cad_sha256,
        &csv_uri,
        &csv_sha256,
        &heatmap_uri,
        &heatmap_sha256,
    )?;
    let report_bytes = report_json.as_bytes().to_vec();

    // 6. Stage AssetDb registration and dependency edges on a clone first so any DB error
    //    leaves the caller's AssetDb untouched and writes nothing to disk.
    let mut staged_db = db.clone();
    let register = |target_db: &mut AssetDb,
                    role: &'static str,
                    uri: String,
                    filename: &str,
                    kind: AssetKind,
                    format: &str,
                    bytes: Vec<u8>|
     -> Result<RegisteredArtifact, CadFemBridgeError> {
        let sha256 = sha256_hex(&bytes);
        let byte_len = bytes.len();
        let metadata = BTreeMap::from([
            ("part".to_string(), spec.part_name.clone()),
            ("role".to_string(), role.to_string()),
            ("format".to_string(), format.to_string()),
            ("sha256".to_string(), sha256.clone()),
            ("source".to_string(), "cad_fem_bridge".to_string()),
        ]);
        let asset_id = target_db.upsert(uri.clone(), kind, bytes, metadata);
        let rec = target_db.get_by_uri(&uri).ok_or_else(|| {
            CadFemBridgeError::AssetDb(format!("artifact `{uri}` missing after upsert"))
        })?;
        if rec.id != asset_id || sha256_hex(&rec.payload) != sha256 {
            return Err(CadFemBridgeError::AssetDb(format!(
                "artifact `{uri}` digest mismatch after upsert"
            )));
        }
        Ok(RegisteredArtifact {
            role,
            uri,
            path: norm_out_dir.join(filename),
            asset_id,
            kind,
            sha256,
            byte_len,
        })
    };

    let cad_artifact = register(
        &mut staged_db,
        "cad_part",
        cad_uri,
        &cad_filename,
        AssetKind::BrepPart,
        "text/plain",
        cad_bytes.clone(),
    )?;
    let csv_artifact = register(
        &mut staged_db,
        "nodal_csv",
        csv_uri,
        &csv_filename,
        AssetKind::Generic,
        "text/csv",
        csv_bytes.clone(),
    )?;
    let heatmap_artifact = register(
        &mut staged_db,
        "von_mises_heatmap",
        heatmap_uri,
        &heatmap_filename,
        AssetKind::Texture,
        "image/png",
        heatmap_png_bytes.clone(),
    )?;
    let report_artifact = register(
        &mut staged_db,
        "structural_report",
        report_uri,
        &report_filename,
        AssetKind::Generic,
        "application/json",
        report_bytes.clone(),
    )?;

    // Acyclic dependency DAG:
    //   nodal_csv         -> cad_part
    //   von_mises_heatmap -> cad_part, nodal_csv
    //   structural_report -> cad_part, nodal_csv, von_mises_heatmap
    for (dependent, depends_on) in [
        (csv_artifact.asset_id, cad_artifact.asset_id),
        (heatmap_artifact.asset_id, cad_artifact.asset_id),
        (heatmap_artifact.asset_id, csv_artifact.asset_id),
        (report_artifact.asset_id, cad_artifact.asset_id),
        (report_artifact.asset_id, csv_artifact.asset_id),
        (report_artifact.asset_id, heatmap_artifact.asset_id),
    ] {
        staged_db
            .add_dependency(dependent, depends_on)
            .map_err(|e| CadFemBridgeError::AssetDb(e.to_string()))?;
    }

    // 7. Atomically write every artifact to disk with symlink guards and rollback, then commit DB.
    let files: [(&str, &[u8]); 4] = [
        (cad_filename.as_str(), cad_bytes.as_slice()),
        (csv_filename.as_str(), csv_bytes.as_slice()),
        (heatmap_filename.as_str(), heatmap_png_bytes.as_slice()),
        (report_filename.as_str(), report_bytes.as_slice()),
    ];
    write_artifacts_atomically(&norm_out_dir, &spec.part_name, &files)?;

    *db = staged_db;

    Ok(CadFemBridgeReport {
        part_name: spec.part_name.clone(),
        support: spec.support,
        cad: cad_stage.summary,
        mesh: mesh_summary,
        max_displacement_m: fem_stage.max_displacement_m,
        max_displacement_node: fem_stage.max_displacement_node,
        max_displacement_vec_m: fem_stage.max_displacement_vec_m,
        peak_von_mises_pa: fem_stage.peak_von_mises_pa,
        peak_von_mises_element: fem_stage.peak_von_mises_element,
        nodal_peak_von_mises_pa: fem_stage.nodal_peak_von_mises_pa,
        peak_element_principals: fem_stage.peak_element_principals,
        peak_element_invariants: fem_stage.peak_element_invariants,
        peak_element_max_shear_pa: fem_stage.peak_element_max_shear_pa,
        von_mises_safety: fem_stage.von_mises_safety,
        tresca_safety: fem_stage.tresca_safety,
        safety_factor,
        safety_factor_target: spec.safety_factor_target,
        passed,
        zz_global_relative_error: fem_stage.zz_report.global_relative_error,
        force_residual_n: fem_stage.force_residual_n,
        relative_force_residual: fem_stage.relative_force_residual,
        relative_moment_residual: fem_stage.relative_moment_residual,
        applied_force_n: fem_stage.applied_force_n,
        reaction_force_n: fem_stage.reaction_force_n,
        euler_bernoulli_tip_deflection_m: fem_stage.euler_bernoulli_tip_deflection_m,
        euler_bernoulli_root_stress_pa: fem_stage.euler_bernoulli_root_stress_pa,
        nodal_results: fem_stage.nodal_results,
        heatmap_size,
        heatmap_rgba,
        nodal_csv,
        report_json,
        cad_artifact,
        csv_artifact,
        heatmap_artifact,
        report_artifact,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inferno_colormap_clamps_and_handles_nan() {
        assert_eq!(inferno_colormap(0.0), [0, 0, 4, 255]);
        assert_eq!(inferno_colormap(1.0), [252, 255, 164, 255]);
        assert_eq!(inferno_colormap(-5.0), [0, 0, 4, 255]);
        assert_eq!(inferno_colormap(9.0), [252, 255, 164, 255]);
        assert_eq!(inferno_colormap(f64::NAN), [0, 0, 4, 255]);
    }

    #[test]
    fn heatmap_dimensions_preserve_aspect_within_bounds() {
        assert_eq!(heatmap_dimensions(200.0, 20.0), (384, 38));
        assert_eq!(heatmap_dimensions(100.0, 100.0), (384, 384));
        // Very slender beam clamps short side to HEATMAP_MIN_PX
        assert_eq!(heatmap_dimensions(1000.0, 10.0), (384, HEATMAP_MIN_PX));
    }

    #[test]
    fn validate_part_name_rejects_traversal_and_reserved() {
        assert!(validate_part_name("beam_01-revA").is_ok());
        assert!(validate_part_name("").is_err());
        assert!(validate_part_name("../escape").is_err());
        assert!(validate_part_name("a/b").is_err());
        assert!(validate_part_name("a\\b").is_err());
        assert!(validate_part_name("C:drive").is_err());
        assert!(validate_part_name("bad\0name").is_err());
        assert!(validate_part_name("bad name").is_err());
        assert!(validate_part_name("CON").is_err());
        assert!(validate_part_name("nul").is_err());
        assert!(validate_part_name(&"a".repeat(MAX_PART_NAME_LEN + 1)).is_err());
    }

    #[test]
    fn material_presets_are_valid() {
        StructuralMaterialSpec::aluminum_6061()
            .validate()
            .expect("aluminum valid");
        StructuralMaterialSpec::steel_1018()
            .validate()
            .expect("steel valid");
        StructuralMaterialSpec::titanium_ti6al4v()
            .validate()
            .expect("titanium valid");
    }

    // Synchronize a real filesystem change with a precise publication phase.
    // No operation or result in the bridge is stubbed.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Obstruction {
        LastWrite,
        MissingStage,
        Directory,
        RegularFile,
        EditedEarlier,
        Cleanup,
    }
    thread_local! { static CHANGE: std::cell::Cell<Option<Obstruction>> = const { std::cell::Cell::new(None) }; }
    const LAST: &str = "strut.structural_report.json";
    const EARLIER: &str = "strut.cad_part.txt";
    const PREVIOUS: &str = ".backup";
    pub(super) fn before_writes(stage: &Path) {
        if CHANGE.get() == Some(Obstruction::LastWrite) {
            CHANGE.take();
            std::fs::write(stage.join(LAST), b"another writer").unwrap();
        }
    }
    pub(super) fn before_last_install(stage: &Path, target: &Path) {
        use std::fs;
        if let Some(change) = CHANGE.take() {
            assert_eq!(target.file_name().unwrap(), LAST);
            match change {
                Obstruction::Directory => {
                    fs::create_dir(target).unwrap();
                    fs::write(target.join("notes"), b"another writer").unwrap();
                }
                Obstruction::RegularFile => fs::write(target, b"another writer").unwrap(),
                Obstruction::EditedEarlier | Obstruction::MissingStage => {
                    if change == Obstruction::EditedEarlier {
                        fs::write(target.with_file_name(EARLIER), b"another writer").unwrap();
                    }
                    fs::rename(stage.join(LAST), stage.parent().unwrap().join("held")).unwrap();
                }
                Obstruction::Cleanup => {
                    fs::write(stage.join(PREVIOUS).join("notes"), b"another writer").unwrap()
                }
                Obstruction::LastWrite => unreachable!(),
            }
        }
    }
    struct RollbackScratch(PathBuf);
    impl Drop for RollbackScratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn exercise_rollback(change: Obstruction) {
        use std::fs;
        let root = RollbackScratch(crate::scratch::create_dir(
            std::env::temp_dir(),
            "study-rollback",
        ));
        let mut spec = CadFemBridgeSpec {
            part_name: "strut".to_string(),
            nx: 4,
            ..CadFemBridgeSpec::default()
        };
        let mut db = AssetDb::new();
        let first = run_cad_fem_bridge(&spec, &root.0, &mut db).unwrap();
        let notes = root.0.join("unrelated");
        fs::write(&notes, b"user notes").unwrap();
        #[cfg(windows)]
        {
            use std::os::windows::fs::FileTimesExt;
            // Give the old file a distinct creation time so NTFS tunneling can
            // make it observably different from the fresh staged file.
            fs::OpenOptions::new()
                .write(true)
                .open(&first.cad_artifact.path)
                .unwrap()
                .set_times(fs::FileTimes::new().set_created(
                    std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000),
                ))
                .unwrap();
        }
        let old = db.clone();
        let modes: Vec<_> = [
            &first.cad_artifact,
            &first.csv_artifact,
            &first.heatmap_artifact,
            &first.report_artifact,
        ]
        .iter()
        .map(|a| fs::metadata(&a.path).unwrap().permissions())
        .collect();
        spec.length_mm += 10.0;
        spec.load.tip_force_n[2] *= 1.5;
        CHANGE.set(Some(change));
        let result = run_cad_fem_bridge(&spec, &root.0, &mut db);
        assert_eq!(CHANGE.take(), None, "did not reach the requested phase");
        let stages: Vec<_> = fs::read_dir(&root.0)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with("."))
            .collect();
        let mut retained = None;
        if change == Obstruction::Cleanup {
            let published = result.unwrap();
            assert_eq!(stages.len(), 1);
            let foreign = stages[0].join(PREVIOUS).join("notes");
            assert_eq!(fs::read(&foreign).unwrap(), b"another writer");
            for art in [
                &published.cad_artifact,
                &published.csv_artifact,
                &published.heatmap_artifact,
                &published.report_artifact,
            ] {
                assert!(
                    fs::read(&art.path).unwrap()
                        == db.get(art.asset_id).unwrap().payload.as_slice()
                );
            }
            retained = Some((foreign, b"another writer".to_vec()));
        } else {
            let error = result.expect_err("publication should have failed");
            assert!(matches!(error, CadFemBridgeError::Io { .. }));
            assert!(db.records().eq(old.records()));
            for record in old.records() {
                assert_eq!(db.dependencies(record.id), old.dependencies(record.id));
            }
            let blocked = match change {
                Obstruction::Directory | Obstruction::RegularFile => Some(LAST),
                Obstruction::EditedEarlier => Some(EARLIER),
                _ => None,
            };
            for (art, mode) in [
                &first.cad_artifact,
                &first.csv_artifact,
                &first.heatmap_artifact,
                &first.report_artifact,
            ]
            .iter()
            .zip(modes)
            {
                let old_data = old.get(art.asset_id).unwrap().payload.as_slice();
                let file = art.path.file_name().unwrap();
                let original = if Some(file) == blocked.map(std::ffi::OsStr::new) {
                    let occupied = if art.path.is_dir() {
                        art.path.join("notes")
                    } else {
                        art.path.clone()
                    };
                    assert_eq!(fs::read(&occupied).unwrap(), b"another writer");
                    assert_eq!(stages.len(), 1, "lost original: {error}");
                    let backup = stages[0].join(PREVIOUS).join(file);
                    assert!(
                        error.to_string().contains(&backup.display().to_string()),
                        "{error}"
                    );
                    assert!(
                        error.to_string().contains(&art.path.display().to_string()),
                        "{error}"
                    );
                    fs::rename(&art.path, root.0.join("moved")).unwrap();
                    retained = Some((backup.clone(), old_data.to_vec()));
                    backup
                } else {
                    art.path.clone()
                };
                assert!(
                    fs::read(&original).unwrap() == old_data,
                    "{}",
                    art.path.display()
                );
                assert_eq!(fs::metadata(&original).unwrap().permissions(), mode);
            }
            if change == Obstruction::LastWrite {
                assert_eq!(stages.len(), 1, "removed another writer’s file");
                let path = stages[0].join(LAST);
                assert_eq!(fs::read(&path).unwrap(), b"another writer");
                assert!(
                    error.to_string().contains(&path.display().to_string()),
                    "{error}"
                );
                retained = Some((path, b"another writer".to_vec()));
            } else if change == Obstruction::MissingStage {
                assert!(stages.is_empty());
            }
        }
        assert_eq!(fs::read(&notes).unwrap(), b"user notes");
        let retry = run_cad_fem_bridge(&spec, &root.0, &mut db).unwrap();
        assert_ne!(first.max_displacement_m, retry.max_displacement_m);
        for art in [
            &retry.cad_artifact,
            &retry.csv_artifact,
            &retry.heatmap_artifact,
            &retry.report_artifact,
        ] {
            let bytes = fs::read(&art.path).unwrap();
            assert_eq!(sha256_hex(&bytes), art.sha256);
            assert!(bytes == db.get_by_uri(&art.uri).unwrap().payload.as_slice());
        }
        if let Some((path, bytes)) = retained {
            assert!(fs::read(path).unwrap() == bytes);
        }
        assert_eq!(fs::read(&notes).unwrap(), b"user notes");
    }

    #[test]
    fn study_rollback_last_write_keeps_unrelated_stage_file() {
        exercise_rollback(Obstruction::LastWrite);
    }
    #[test]
    fn study_rollback_missing_final_install_restores_all_members() {
        exercise_rollback(Obstruction::MissingStage);
    }
    #[test]
    fn study_rollback_blocked_restore_retains_old_report() {
        exercise_rollback(Obstruction::Directory);
    }
    #[test]
    fn study_rollback_late_file_survives_install() {
        exercise_rollback(Obstruction::RegularFile);
    }
    #[test]
    fn study_rollback_earlier_edit_and_backup_survive_rollback() {
        exercise_rollback(Obstruction::EditedEarlier);
    }
    #[test]
    fn study_rollback_cleanup_retains_notes_after_success() {
        exercise_rollback(Obstruction::Cleanup);
    }
}
