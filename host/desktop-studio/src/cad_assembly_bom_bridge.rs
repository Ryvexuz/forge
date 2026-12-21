//! CAD Assembly <-> BOM, Interference & Tolerance Bridge (`IW6-F`).
//!
//! Bridges `assemblies_drawings` (assembly mate solver, BOM generator, interference detection,
//! 1D/RSS tolerance stack-up analysis, framed orthographic drawing & DXF R12 export) with
//! `asset_db::AssetDb` and deterministic disk emission:
//!
//! 1. Validates [`CadAssemblyBridgeSpec`] and target `out_dir` fail-closed before creating files
//!    or mutating [`AssetDb`].
//! 2. Builds a real 5-part mechanical [`Assembly`] (`HousingBase`, `EndWall_Left`, `EndWall_Right`,
//!    `SpacerBlock`, `GuideShaft`) constrained by 4 rigid mates (`Revolute` & `Slider`, 24
//!    equations for 24 moving DOFs) and solves it with `assemblies_drawings::solve_assembly`.
//! 3. Runs exact 3D solid interference detection on the solved world poses, accurately reporting
//!    both clear and colliding part pairs (with overlap volume and world overlap bounding boxes).
//! 4. Evaluates a 1D tolerance stack-up (worst-case, RSS, Bender modified-RSS, variance shares,
//!    specification margins, and `Cpk`) on the closing axial gap.
//! 5. Generates a deterministic RFC 4180 BOM CSV (verified via round-trip parse), a framed ISO
//!    2D orthographic engineering drawing exported to ASCII DXF R12 (verified via
//!    `verify_framed_dxf_round_trip`), and a canonical JSON report binding all analysis results.
//! 6. Writes `<name>.bom.csv`, `<name>.drawing.dxf`, and `<name>.report.json` into `out_dir` and
//!    registers all three in [`AssetDb`] with acyclic dependency edges.
//!
//! This module only uses public workspace crate APIs (`assemblies_drawings`, `asset_db`,
//! `foundation`, `std`) so it compiles both standalone (via `#[path]` in integration tests) and
//! when registered as `pub mod cad_assembly_bom_bridge;` in `desktop-studio`.

use std::collections::BTreeMap;
use std::f64::consts::PI;
use std::fmt;
use std::fs;
use std::path::{Component, Path, PathBuf};

use assemblies_drawings::tolerance_stack::{
    Contributor, Direction, Distribution, StackResult, StackSpec, StackVerdict,
    ToleranceStackError, check as check_tolerance_stack, contributions as tolerance_contributions,
    modified_rss, rss, worst_case,
};
use assemblies_drawings::{
    AsmError, Assembly, BillOfMaterials, BomGrouping, BomPartMetadata, InterferenceOptions,
    LocalDatum, Mate, MateId, MateKind, PartId, PartShape, ProjectionStandard, RigidPart,
    RoundTripReport, Se3, SheetFrameOptions, SheetStandard, SolvedAssembly, SolverOptions,
    TitleBlockMetadata, Vec3, ViewKind, compose_framed_drawing, evaluate_mate_residuals,
    export_framed_dxf_r12, generate_orthographic_drawing, solve_assembly,
    verify_framed_dxf_round_trip,
};
use asset_db::{AssetDb, AssetId, AssetKind, sha256_hex};
use foundation::json::{JsonValue, to_json_pretty};

/// Canonical JSON schema version for the CAD assembly bridge report.
pub const CAD_ASSEMBLY_BRIDGE_SCHEMA: &str = "forge.cad.assembly_bom_bridge.v1";
/// URI prefix for all artifacts registered in [`AssetDb`].
pub const CAD_ASSEMBLY_URI_PREFIX: &str = "cad://assembly_bom";
/// Maximum allowed length (bytes) of `assembly_name`.
pub const MAX_ASSEMBLY_NAME_LEN: usize = 64;
/// Maximum allowed length (bytes) of title-block text fields.
pub const MAX_TEXT_FIELD_LEN: usize = 64;
/// Maximum accepted positive geometry dimension in millimetres.
pub const MAX_DIMENSION_MM: f64 = 5_000.0;
/// Maximum accepted tolerance magnitude in millimetres.
pub const MAX_TOLERANCE_MM: f64 = 500.0;
/// Maximum accepted Bender modified-RSS inflation factor.
pub const MAX_MODIFIED_RSS_FACTOR: f64 = 10.0;
/// Coordinate tolerance used when verifying DXF R12 round-trip fidelity (mm).
pub const DEFAULT_DXF_ROUND_TRIP_TOL_MM: f64 = 1e-4;

/// Flush-face contact tolerance (mm) so numerically mated tangent faces (`<= 1e-6` mm solver
/// residual) are not misreported as solid penetrations.
const FLUSH_CONTACT_TOL_MM: f64 = 1e-6;
/// Tolerance for recognizing an orthogonal axis-aligned rotation matrix.
const AXIS_ALIGN_TOL: f64 = 1e-7;
/// Grid resolution per axis for general non-axis-aligned convex overlap fallback.
const GENERAL_OVERLAP_GRID_N: usize = 24;

/// Errors returned by the CAD assembly <-> BOM, interference & tolerance bridge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CadAssemblyBridgeError {
    /// Fail-closed input validation error (bad dimensions, tolerances, names, or paths).
    Validation(String),
    /// Assembly construction or mate solver failure.
    Assembly(String),
    /// Tolerance stack calculation or limit check failure.
    ToleranceStack(String),
    /// Drawing generation, framing, or DXF round-trip failure.
    Drawing(String),
    /// JSON serialization failure.
    Serialization(String),
    /// Filesystem I/O error writing bridge deliverables.
    Io { path: PathBuf, message: String },
    /// [`AssetDb`] registration or dependency graph failure.
    AssetDb(String),
}

impl fmt::Display for CadAssemblyBridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Validation(msg) => write!(f, "validation error: {msg}"),
            Self::Assembly(msg) => write!(f, "assembly error: {msg}"),
            Self::ToleranceStack(msg) => write!(f, "tolerance stack error: {msg}"),
            Self::Drawing(msg) => write!(f, "drawing/DXF error: {msg}"),
            Self::Serialization(msg) => write!(f, "serialization error: {msg}"),
            Self::Io { path, message } => {
                write!(f, "I/O error at `{}`: {message}", path.display())
            }
            Self::AssetDb(msg) => write!(f, "AssetDb error: {msg}"),
        }
    }
}

impl std::error::Error for CadAssemblyBridgeError {}

impl From<AsmError> for CadAssemblyBridgeError {
    fn from(err: AsmError) -> Self {
        Self::Assembly(err.to_string())
    }
}

impl From<ToleranceStackError> for CadAssemblyBridgeError {
    fn from(err: ToleranceStackError) -> Self {
        Self::ToleranceStack(err.to_string())
    }
}

/// Nonnegative bilateral tolerance band `(+plus_mm / -minus_mm)` in millimetres.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BilateralTolerance {
    pub plus_mm: f64,
    pub minus_mm: f64,
}

impl BilateralTolerance {
    /// Creates an asymmetric bilateral tolerance.
    #[must_use]
    pub const fn new(plus_mm: f64, minus_mm: f64) -> Self {
        Self { plus_mm, minus_mm }
    }

    /// Creates a symmetric `±tol_mm` tolerance band.
    #[must_use]
    pub const fn symmetric(tol_mm: f64) -> Self {
        Self {
            plus_mm: tol_mm,
            minus_mm: tol_mm,
        }
    }

    /// Validates that both magnitudes are finite and within `[0.0, MAX_TOLERANCE_MM]`.
    pub fn validate(&self, field: &str) -> Result<(), CadAssemblyBridgeError> {
        for (sub, val) in [("plus_mm", self.plus_mm), ("minus_mm", self.minus_mm)] {
            if !val.is_finite() {
                return Err(CadAssemblyBridgeError::Validation(format!(
                    "{field}.{sub} must be finite (got {val})"
                )));
            }
            if val < 0.0 || val > MAX_TOLERANCE_MM {
                return Err(CadAssemblyBridgeError::Validation(format!(
                    "{field}.{sub} must be in [0.0, {MAX_TOLERANCE_MM}] (got {val})"
                )));
            }
        }
        Ok(())
    }
}

/// Parametric specification for a 5-part Housing / End-Wall / Spacer / Guide-Shaft assembly
/// analyzed for BOM, 3D interference, 1D/RSS tolerance stack-up, and 2D ISO DXF drawings.
///
/// Along the X axis:
/// - `HousingBase` spans `[0, housing_length_mm]`.
/// - `EndWall_Left` sits on the base at `[0, wall_thickness_mm]`.
/// - `EndWall_Right` (identical part number to `EndWall_Left`) sits on the base at
///   `[housing_length_mm - wall_thickness_mm, housing_length_mm]`.
/// - `SpacerBlock` mates against `EndWall_Left` at
///   `[wall_thickness_mm, wall_thickness_mm + spacer_length_mm]`.
/// - `GuideShaft` (cylinder along `+X`) mates to `SpacerBlock` at
///   `[wall_thickness_mm + spacer_length_mm, wall_thickness_mm + spacer_length_mm + shaft_length_mm]`.
///
/// The closing axial gap between `GuideShaft` and `EndWall_Right` is:
/// `housing_length_mm - 2 * wall_thickness_mm - spacer_length_mm - shaft_length_mm`.
/// Positive closing gap yields a clear assembly; negative closing gap (e.g. an oversized shaft
/// or spacer) produces intentional physical interference that is detected and measured.
#[derive(Debug, Clone, PartialEq)]
pub struct CadAssemblyBridgeSpec {
    /// Safe assembly identifier `[A-Za-z0-9_-]{1,64}` used in filenames and `AssetDb` URIs.
    pub assembly_name: String,
    pub drawing_number: String,
    pub revision: String,
    pub author: String,
    pub date: String,
    pub housing_length_mm: f64,
    pub housing_width_mm: f64,
    pub base_thickness_mm: f64,
    pub wall_thickness_mm: f64,
    pub wall_height_mm: f64,
    pub spacer_length_mm: f64,
    pub spacer_width_mm: f64,
    pub spacer_height_mm: f64,
    pub shaft_radius_mm: f64,
    pub shaft_length_mm: f64,
    pub housing_length_tol_mm: BilateralTolerance,
    pub wall_thickness_tol_mm: BilateralTolerance,
    pub spacer_length_tol_mm: BilateralTolerance,
    pub shaft_length_tol_mm: BilateralTolerance,
    pub gap_lower_limit_mm: Option<f64>,
    pub gap_upper_limit_mm: Option<f64>,
    pub modified_rss_factor: f64,
    pub bom_grouping: BomGrouping,
    pub interference_options: InterferenceOptions,
    pub sheet_standard: SheetStandard,
    pub projection_standard: ProjectionStandard,
}

impl Default for CadAssemblyBridgeSpec {
    fn default() -> Self {
        Self {
            assembly_name: "bearing_housing_assy".to_string(),
            drawing_number: "DWG-ASM-1001".to_string(),
            revision: "A".to_string(),
            author: "Forge CAD Studio".to_string(),
            date: "2026-12-20".to_string(),
            housing_length_mm: 120.0,
            housing_width_mm: 60.0,
            base_thickness_mm: 15.0,
            wall_thickness_mm: 15.0,
            wall_height_mm: 45.0,
            spacer_length_mm: 45.0,
            spacer_width_mm: 36.0,
            spacer_height_mm: 30.0,
            shaft_radius_mm: 8.0,
            shaft_length_mm: 40.0,
            housing_length_tol_mm: BilateralTolerance::symmetric(0.20),
            wall_thickness_tol_mm: BilateralTolerance::symmetric(0.10),
            spacer_length_tol_mm: BilateralTolerance::symmetric(0.10),
            shaft_length_tol_mm: BilateralTolerance::symmetric(0.10),
            gap_lower_limit_mm: Some(3.5),
            gap_upper_limit_mm: Some(6.5),
            modified_rss_factor: 1.5,
            bom_grouping: BomGrouping::ByPartKey,
            interference_options: InterferenceOptions {
                min_overlap_volume_mm3: 1e-6,
                aabb_pad_mm: 0.0,
                run_parallel: false,
                retain_overlap_shapes: false,
            },
            sheet_standard: SheetStandard::IsoA3Landscape,
            projection_standard: ProjectionStandard::ThirdAngle,
        }
    }
}

impl CadAssemblyBridgeSpec {
    /// Nominal closing axial gap between `GuideShaft` right end and `EndWall_Right` inner face.
    #[must_use]
    pub fn nominal_closing_gap_mm(&self) -> f64 {
        self.housing_length_mm
            - 2.0 * self.wall_thickness_mm
            - self.spacer_length_mm
            - self.shaft_length_mm
    }

    /// Strict fail-closed validation of names, dimensions, tolerances, limits, and options.
    pub fn validate(&self) -> Result<(), CadAssemblyBridgeError> {
        validate_safe_assembly_name(&self.assembly_name)?;
        validate_single_line_text("drawing_number", &self.drawing_number, MAX_TEXT_FIELD_LEN)?;
        validate_single_line_text("revision", &self.revision, 16)?;
        validate_single_line_text("author", &self.author, MAX_TEXT_FIELD_LEN)?;
        validate_single_line_text("date", &self.date, 32)?;

        let dims = [
            ("housing_length_mm", self.housing_length_mm),
            ("housing_width_mm", self.housing_width_mm),
            ("base_thickness_mm", self.base_thickness_mm),
            ("wall_thickness_mm", self.wall_thickness_mm),
            ("wall_height_mm", self.wall_height_mm),
            ("spacer_length_mm", self.spacer_length_mm),
            ("spacer_width_mm", self.spacer_width_mm),
            ("spacer_height_mm", self.spacer_height_mm),
            ("shaft_radius_mm", self.shaft_radius_mm),
            ("shaft_length_mm", self.shaft_length_mm),
        ];
        for (name, val) in dims {
            if !val.is_finite() {
                return Err(CadAssemblyBridgeError::Validation(format!(
                    "{name} must be finite (got {val})"
                )));
            }
            if val <= 0.0 || val > MAX_DIMENSION_MM {
                return Err(CadAssemblyBridgeError::Validation(format!(
                    "{name} must be in (0.0, {MAX_DIMENSION_MM}] (got {val})"
                )));
            }
        }

        if 2.0 * self.wall_thickness_mm >= self.housing_length_mm {
            return Err(CadAssemblyBridgeError::Validation(format!(
                "2 * wall_thickness_mm ({}) must be < housing_length_mm ({})",
                2.0 * self.wall_thickness_mm,
                self.housing_length_mm
            )));
        }
        if self.spacer_width_mm > self.housing_width_mm {
            return Err(CadAssemblyBridgeError::Validation(format!(
                "spacer_width_mm ({}) exceeds housing_width_mm ({})",
                self.spacer_width_mm, self.housing_width_mm
            )));
        }

        self.housing_length_tol_mm
            .validate("housing_length_tol_mm")?;
        self.wall_thickness_tol_mm
            .validate("wall_thickness_tol_mm")?;
        self.spacer_length_tol_mm.validate("spacer_length_tol_mm")?;
        self.shaft_length_tol_mm.validate("shaft_length_tol_mm")?;

        if let Some(lo) = self.gap_lower_limit_mm
            && !lo.is_finite()
        {
            return Err(CadAssemblyBridgeError::Validation(format!(
                "gap_lower_limit_mm must be finite (got {lo})"
            )));
        }
        if let Some(hi) = self.gap_upper_limit_mm
            && !hi.is_finite()
        {
            return Err(CadAssemblyBridgeError::Validation(format!(
                "gap_upper_limit_mm must be finite (got {hi})"
            )));
        }
        match (self.gap_lower_limit_mm, self.gap_upper_limit_mm) {
            (None, None) => {
                return Err(CadAssemblyBridgeError::Validation(
                    "at least one of gap_lower_limit_mm or gap_upper_limit_mm must be specified"
                        .to_string(),
                ));
            }
            (Some(lo), Some(hi)) if lo >= hi => {
                return Err(CadAssemblyBridgeError::Validation(format!(
                    "gap_lower_limit_mm ({lo}) must be < gap_upper_limit_mm ({hi})"
                )));
            }
            _ => {}
        }

        if !self.modified_rss_factor.is_finite()
            || self.modified_rss_factor < 1.0
            || self.modified_rss_factor > MAX_MODIFIED_RSS_FACTOR
        {
            return Err(CadAssemblyBridgeError::Validation(format!(
                "modified_rss_factor must be finite and in [1.0, {MAX_MODIFIED_RSS_FACTOR}] (got {})",
                self.modified_rss_factor
            )));
        }

        self.interference_options
            .validate()
            .map_err(|e| CadAssemblyBridgeError::Validation(e.to_string()))?;

        self.sheet_standard
            .size_mm()
            .map_err(|e| CadAssemblyBridgeError::Validation(e.to_string()))?;

        Ok(())
    }
}

/// Ordered pair of distinct assembly parts (`part_a < part_b`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssemblyPartPair {
    pub part_a: PartId,
    pub part_b: PartId,
    pub part_a_name: String,
    pub part_b_name: String,
}

/// Exact solid interference between two assembly parts in world coordinates.
#[derive(Debug, Clone, PartialEq)]
pub struct AssemblyClash {
    pub part_a: PartId,
    pub part_b: PartId,
    pub part_a_name: String,
    pub part_b_name: String,
    pub overlap_volume_mm3: f64,
    pub bbox_min: Vec3,
    pub bbox_max: Vec3,
}

/// Complete pairwise interference summary across all parts in a [`SolvedAssembly`].
#[derive(Debug, Clone, PartialEq)]
pub struct AssemblyInterferenceSummary {
    pub total_part_pairs: usize,
    pub candidate_pairs: usize,
    pub clear_pairs: Vec<AssemblyPartPair>,
    pub clashes: Vec<AssemblyClash>,
    pub total_overlap_volume_mm3: f64,
    pub is_interference_free: bool,
}

/// Per-contributor percentage share of the RSS tolerance stack variance.
#[derive(Debug, Clone, PartialEq)]
pub struct VarianceShare {
    pub contributor_name: String,
    pub percent: f64,
}

/// Summary of the 1D worst-case, RSS, and modified-RSS tolerance stack-up analysis.
#[derive(Debug, Clone, PartialEq)]
pub struct ToleranceStackSummary {
    pub closing_dimension_name: String,
    pub contributor_count: usize,
    pub worst_case: StackResult,
    pub rss: StackResult,
    pub modified_rss: StackResult,
    pub modified_rss_factor: f64,
    pub variance_contributions_pct: Vec<VarianceShare>,
    pub spec: StackSpec,
    pub worst_case_verdict: StackVerdict,
    pub rss_verdict: StackVerdict,
    pub modified_rss_verdict: StackVerdict,
}

/// One emitted and [`AssetDb`]-registered bridge deliverable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredArtifact {
    pub uri: String,
    pub path: PathBuf,
    pub asset_id: AssetId,
    pub kind: AssetKind,
    pub sha256: String,
    pub byte_len: usize,
}

/// Complete output of [`run_cad_assembly_bom_bridge`].
#[derive(Debug, Clone, PartialEq)]
pub struct CadAssemblyBridgeReport {
    pub assembly_name: String,
    pub part_count: usize,
    pub mate_count: usize,
    pub solver_iterations: usize,
    pub solver_residual_inf: f64,
    pub solver_residual_l2: f64,
    pub solver_equation_count: usize,
    pub solver_moving_dof_count: usize,
    pub solved_poses: BTreeMap<PartId, Se3>,
    pub bom: BillOfMaterials,
    pub bom_csv: String,
    pub interference: AssemblyInterferenceSummary,
    pub tolerance_stack: ToleranceStackSummary,
    pub dxf_text: String,
    pub dxf_round_trip: RoundTripReport,
    pub drawing_view_scale: f64,
    pub drawing_sheet_size_mm: [f64; 2],
    pub report_json: String,
    pub bom_artifact: RegisteredArtifact,
    pub dxf_artifact: RegisteredArtifact,
    pub report_artifact: RegisteredArtifact,
}

/// Validates that `name` is a safe single-segment identifier with no path traversal or control
/// characters.
pub fn validate_safe_assembly_name(name: &str) -> Result<(), CadAssemblyBridgeError> {
    if name.is_empty() || name.len() > MAX_ASSEMBLY_NAME_LEN {
        return Err(CadAssemblyBridgeError::Validation(format!(
            "assembly_name length must be in 1..={MAX_ASSEMBLY_NAME_LEN} (got {})",
            name.len()
        )));
    }
    if name.contains("..") || name.contains('/') || name.contains('\\') || name.contains(':') {
        return Err(CadAssemblyBridgeError::Validation(format!(
            "assembly_name `{name}` contains forbidden path characters"
        )));
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(CadAssemblyBridgeError::Validation(format!(
            "assembly_name `{name}` must match [A-Za-z0-9_-]+"
        )));
    }
    Ok(())
}

fn validate_single_line_text(
    field: &str,
    value: &str,
    max_len: usize,
) -> Result<(), CadAssemblyBridgeError> {
    if value.trim().is_empty() || value.len() > max_len {
        return Err(CadAssemblyBridgeError::Validation(format!(
            "{field} must be non-empty and at most {max_len} bytes"
        )));
    }
    if value.chars().any(char::is_control) {
        return Err(CadAssemblyBridgeError::Validation(format!(
            "{field} must not contain control characters"
        )));
    }
    Ok(())
}

fn validate_out_dir(out_dir: &Path) -> Result<(), CadAssemblyBridgeError> {
    if out_dir.as_os_str().is_empty() {
        return Err(CadAssemblyBridgeError::Validation(
            "out_dir must not be empty".to_string(),
        ));
    }
    if let Some(as_str) = out_dir.to_str()
        && as_str.chars().any(char::is_control)
    {
        return Err(CadAssemblyBridgeError::Validation(
            "out_dir must not contain control characters".to_string(),
        ));
    }
    for comp in out_dir.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(CadAssemblyBridgeError::Validation(format!(
                "out_dir `{}` must not contain parent-directory traversal (`..`)",
                out_dir.display()
            )));
        }
    }
    Ok(())
}

fn safe_output_file(
    out_dir: &Path,
    assembly_name: &str,
    suffix: &str,
) -> Result<PathBuf, CadAssemblyBridgeError> {
    let file_name = format!("{assembly_name}.{suffix}");
    let rel = Path::new(&file_name);
    let mut comps = rel.components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(_)), None) => Ok(out_dir.join(rel)),
        _ => Err(CadAssemblyBridgeError::Validation(format!(
            "unsafe output filename `{file_name}`"
        ))),
    }
}

/// Builds the 5-part mated [`Assembly`] and per-part [`BomPartMetadata`] from `spec`.
pub fn build_assembly(
    spec: &CadAssemblyBridgeSpec,
) -> Result<(Assembly, BTreeMap<PartId, BomPartMetadata>), CadAssemblyBridgeError> {
    spec.validate()?;

    let mut asm = Assembly::new();
    let x_axis: Vec3 = [1.0, 0.0, 0.0];
    let y_axis: Vec3 = [0.0, 1.0, 0.0];
    let z_axis: Vec3 = [0.0, 0.0, 1.0];

    // Part 1: Grounded HousingBase
    asm.add_part(RigidPart {
        id: PartId(1),
        name: "HousingBase".to_string(),
        grounded: true,
        initial_pose: Se3::identity(),
        shape: PartShape::Box {
            min: [0.0, 0.0, 0.0],
            max: [
                spec.housing_length_mm,
                spec.housing_width_mm,
                spec.base_thickness_mm,
            ],
        },
    })?;

    // Part 2: EndWall_Left (perturbed initial pose so the LM mate solver performs real work)
    asm.add_part(RigidPart {
        id: PartId(2),
        name: "EndWall_Left".to_string(),
        grounded: false,
        initial_pose: Se3::from_axis_angle(
            z_axis,
            0.18,
            [2.5, -3.0, spec.base_thickness_mm + 4.0],
        )?,
        shape: PartShape::Box {
            min: [0.0, 0.0, 0.0],
            max: [
                spec.wall_thickness_mm,
                spec.housing_width_mm,
                spec.wall_height_mm,
            ],
        },
    })?;

    // Part 3: EndWall_Right (identical part geometry & PN to EndWall_Left -> BOM qty = 2)
    asm.add_part(RigidPart {
        id: PartId(3),
        name: "EndWall_Right".to_string(),
        grounded: false,
        initial_pose: Se3::from_axis_angle(
            y_axis,
            -0.15,
            [
                spec.housing_length_mm - spec.wall_thickness_mm + 5.0,
                2.0,
                spec.base_thickness_mm + 3.0,
            ],
        )?,
        shape: PartShape::Box {
            min: [0.0, 0.0, 0.0],
            max: [
                spec.wall_thickness_mm,
                spec.housing_width_mm,
                spec.wall_height_mm,
            ],
        },
    })?;

    // Part 4: SpacerBlock (sits flush against EndWall_Left, centered in Y on top of HousingBase)
    let spacer_y_offset = 0.5 * (spec.housing_width_mm - spec.spacer_width_mm);
    asm.add_part(RigidPart {
        id: PartId(4),
        name: "SpacerBlock".to_string(),
        grounded: false,
        initial_pose: Se3::from_axis_angle(
            [0.2, 0.1, 1.0],
            0.12,
            [
                spec.wall_thickness_mm + 4.0,
                spacer_y_offset - 2.5,
                spec.base_thickness_mm + 5.0,
            ],
        )?,
        shape: PartShape::Box {
            min: [0.0, 0.0, 0.0],
            max: [
                spec.spacer_length_mm,
                spec.spacer_width_mm,
                spec.spacer_height_mm,
            ],
        },
    })?;

    // Part 5: GuideShaft (cylinder along +X, mated to SpacerBlock right face center)
    asm.add_part(RigidPart {
        id: PartId(5),
        name: "GuideShaft".to_string(),
        grounded: false,
        initial_pose: Se3::from_axis_angle(
            [0.0, 1.0, 0.2],
            -0.14,
            [
                spec.wall_thickness_mm + spec.spacer_length_mm + 3.0,
                0.5 * spec.housing_width_mm + 2.0,
                spec.base_thickness_mm + 0.5 * spec.spacer_height_mm + 4.0,
            ],
        )?,
        shape: PartShape::Cylinder {
            origin: [0.0, 0.0, 0.0],
            axis: x_axis,
            radius: spec.shaft_radius_mm,
            length: spec.shaft_length_mm,
        },
    })?;

    // Mate 1 (6 eqs): HousingBase -> EndWall_Left flush on top at X = 0
    asm.add_mate(Mate {
        id: MateId(1),
        part_a: PartId(1),
        part_b: PartId(2),
        kind: MateKind::Revolute {
            datum_a: LocalDatum::with_ref([0.0, 0.0, spec.base_thickness_mm], z_axis, x_axis)?,
            datum_b: LocalDatum::with_ref([0.0, 0.0, 0.0], z_axis, x_axis)?,
            angle_rad: Some(0.0),
        },
    })?;

    // Mate 2 (6 eqs): HousingBase -> EndWall_Right slid along +X to right end of housing
    asm.add_mate(Mate {
        id: MateId(2),
        part_a: PartId(1),
        part_b: PartId(3),
        kind: MateKind::Slider {
            datum_a: LocalDatum::with_ref([0.0, 0.0, spec.base_thickness_mm], x_axis, y_axis)?,
            datum_b: LocalDatum::with_ref([0.0, 0.0, 0.0], x_axis, y_axis)?,
            offset_mm: Some(spec.housing_length_mm - spec.wall_thickness_mm),
        },
    })?;

    // Mate 3 (6 eqs): EndWall_Left -> SpacerBlock flush against inner face, centered in Y
    asm.add_mate(Mate {
        id: MateId(3),
        part_a: PartId(2),
        part_b: PartId(4),
        kind: MateKind::Slider {
            datum_a: LocalDatum::with_ref(
                [spec.wall_thickness_mm, spacer_y_offset, 0.0],
                x_axis,
                y_axis,
            )?,
            datum_b: LocalDatum::with_ref([0.0, 0.0, 0.0], x_axis, y_axis)?,
            offset_mm: Some(0.0),
        },
    })?;

    // Mate 4 (6 eqs): SpacerBlock -> GuideShaft coaxially seated on SpacerBlock right face
    asm.add_mate(Mate {
        id: MateId(4),
        part_a: PartId(4),
        part_b: PartId(5),
        kind: MateKind::Revolute {
            datum_a: LocalDatum::with_ref(
                [
                    spec.spacer_length_mm,
                    0.5 * spec.spacer_width_mm,
                    0.5 * spec.spacer_height_mm,
                ],
                x_axis,
                y_axis,
            )?,
            datum_b: LocalDatum::with_ref([0.0, 0.0, 0.0], x_axis, y_axis)?,
            angle_rad: Some(0.0),
        },
    })?;

    let mut metadata = BTreeMap::new();
    metadata.insert(
        PartId(1),
        BomPartMetadata {
            part_number: "ASM-HSG-100".to_string(),
            material: "Aluminum 6061-T6".to_string(),
            description: "Machined housing base plate".to_string(),
            unit_mass_g: None,
            density_g_cm3: Some(2.70),
        },
    );
    let wall_meta = BomPartMetadata {
        part_number: "ASM-WAL-200".to_string(),
        material: "Steel 1018".to_string(),
        description: "End retention wall bracket".to_string(),
        unit_mass_g: None,
        density_g_cm3: Some(7.87),
    };
    metadata.insert(PartId(2), wall_meta.clone());
    metadata.insert(PartId(3), wall_meta);
    metadata.insert(
        PartId(4),
        BomPartMetadata {
            part_number: "ASM-SPC-300".to_string(),
            material: "Brass C360".to_string(),
            description: "Precision axial spacer block".to_string(),
            unit_mass_g: None,
            density_g_cm3: Some(8.49),
        },
    );
    metadata.insert(
        PartId(5),
        BomPartMetadata {
            part_number: "ASM-SHF-400".to_string(),
            material: "Stainless 304".to_string(),
            description: "Hardened cylindrical guide shaft".to_string(),
            unit_mass_g: None,
            density_g_cm3: Some(8.00),
        },
    );

    Ok((asm, metadata))
}

#[derive(Debug, Clone)]
enum WorldSolid {
    AxisAlignedBox {
        min: Vec3,
        max: Vec3,
    },
    AxisAlignedCylinder {
        /// Primary axis index: 0 = X, 1 = Y, 2 = Z.
        axis_idx: usize,
        /// Axial interval `[axial_min, axial_max]`.
        axial_min: f64,
        axial_max: f64,
        /// Center in the two transverse axes `(c_u, c_v)` where `(u, v)` are the remaining two
        /// axes in ascending index order.
        center_uv: [f64; 2],
        radius: f64,
    },
    General {
        inv_pose: Se3,
        shape: PartShape,
    },
}

struct PlacedPart<'a> {
    id: PartId,
    name: &'a str,
    aabb_min: Vec3,
    aabb_max: Vec3,
    solid: WorldSolid,
}

fn transverse_axes(axis_idx: usize) -> (usize, usize) {
    match axis_idx {
        0 => (1, 2),
        1 => (0, 2),
        _ => (0, 1),
    }
}

fn detect_signed_axis(dir: Vec3) -> Option<(usize, f64)> {
    let mut best_axis = 0usize;
    let mut best_abs = dir[0].abs();
    for (idx, &v) in dir.iter().enumerate().skip(1) {
        if v.abs() > best_abs {
            best_abs = v.abs();
            best_axis = idx;
        }
    }
    if (best_abs - 1.0).abs() > AXIS_ALIGN_TOL {
        return None;
    }
    for (idx, &v) in dir.iter().enumerate() {
        if idx != best_axis && v.abs() > AXIS_ALIGN_TOL {
            return None;
        }
    }
    Some((best_axis, dir[best_axis].signum()))
}

fn axis_aligned_column_map(rot: &[[f64; 3]; 3]) -> Option<[usize; 3]> {
    let mut used = [false; 3];
    let mut col_to_world = [0usize; 3];
    for (col, slot) in col_to_world.iter_mut().enumerate() {
        let dir = [rot[0][col], rot[1][col], rot[2][col]];
        let (axis, _) = detect_signed_axis(dir)?;
        if used[axis] {
            return None;
        }
        used[axis] = true;
        *slot = axis;
    }
    Some(col_to_world)
}

fn world_aabb_of_box(pose: &Se3, min: Vec3, max: Vec3) -> (Vec3, Vec3) {
    let mut wmin = [f64::INFINITY; 3];
    let mut wmax = [f64::NEG_INFINITY; 3];
    for ix in 0..2 {
        let x = if ix == 0 { min[0] } else { max[0] };
        for iy in 0..2 {
            let y = if iy == 0 { min[1] } else { max[1] };
            for iz in 0..2 {
                let z = if iz == 0 { min[2] } else { max[2] };
                let p = pose.transform_point([x, y, z]);
                for k in 0..3 {
                    wmin[k] = wmin[k].min(p[k]);
                    wmax[k] = wmax[k].max(p[k]);
                }
            }
        }
    }
    (wmin, wmax)
}

fn world_aabb_of_cylinder(
    pose: &Se3,
    origin: Vec3,
    axis: Vec3,
    radius: f64,
    length: f64,
) -> (Vec3, Vec3) {
    let norm = (axis[0] * axis[0] + axis[1] * axis[1] + axis[2] * axis[2]).sqrt();
    let u_local = [axis[0] / norm, axis[1] / norm, axis[2] / norm];
    let p0 = pose.transform_point(origin);
    let p1 = pose.transform_point([
        origin[0] + length * u_local[0],
        origin[1] + length * u_local[1],
        origin[2] + length * u_local[2],
    ]);
    let u = pose.transform_dir(u_local);
    let mut wmin = [0.0; 3];
    let mut wmax = [0.0; 3];
    for k in 0..3 {
        let radial = radius * (1.0 - u[k] * u[k]).max(0.0).sqrt();
        wmin[k] = p0[k].min(p1[k]) - radial;
        wmax[k] = p0[k].max(p1[k]) + radial;
    }
    (wmin, wmax)
}

fn place_world_part<'a>(
    part: &'a RigidPart,
    pose: &Se3,
) -> Result<PlacedPart<'a>, CadAssemblyBridgeError> {
    pose.validate()?;
    part.shape.validate()?;
    match &part.shape {
        PartShape::Box { min, max } => {
            let (aabb_min, aabb_max) = world_aabb_of_box(pose, *min, *max);
            let solid = if let Some(col_map) = axis_aligned_column_map(&pose.rotation) {
                let c_local = [
                    0.5 * (min[0] + max[0]),
                    0.5 * (min[1] + max[1]),
                    0.5 * (min[2] + max[2]),
                ];
                let h_local = [
                    0.5 * (max[0] - min[0]),
                    0.5 * (max[1] - min[1]),
                    0.5 * (max[2] - min[2]),
                ];
                let c_world = pose.transform_point(c_local);
                let mut h_world = [0.0; 3];
                for col in 0..3 {
                    h_world[col_map[col]] = h_local[col];
                }
                let exact_min = [
                    c_world[0] - h_world[0],
                    c_world[1] - h_world[1],
                    c_world[2] - h_world[2],
                ];
                let exact_max = [
                    c_world[0] + h_world[0],
                    c_world[1] + h_world[1],
                    c_world[2] + h_world[2],
                ];
                WorldSolid::AxisAlignedBox {
                    min: exact_min,
                    max: exact_max,
                }
            } else {
                WorldSolid::General {
                    inv_pose: pose.inverse(),
                    shape: part.shape.clone(),
                }
            };
            Ok(PlacedPart {
                id: part.id,
                name: &part.name,
                aabb_min,
                aabb_max,
                solid,
            })
        }
        PartShape::Cylinder {
            origin,
            axis,
            radius,
            length,
        } => {
            let (aabb_min, aabb_max) =
                world_aabb_of_cylinder(pose, *origin, *axis, *radius, *length);
            let norm = (axis[0] * axis[0] + axis[1] * axis[1] + axis[2] * axis[2]).sqrt();
            let u_local = [axis[0] / norm, axis[1] / norm, axis[2] / norm];
            let u_world = pose.transform_dir(u_local);
            let solid = if let Some((axis_idx, _)) = detect_signed_axis(u_world) {
                let p0 = pose.transform_point(*origin);
                let p1 = pose.transform_point([
                    origin[0] + length * u_local[0],
                    origin[1] + length * u_local[1],
                    origin[2] + length * u_local[2],
                ]);
                let (u_idx, v_idx) = transverse_axes(axis_idx);
                WorldSolid::AxisAlignedCylinder {
                    axis_idx,
                    axial_min: p0[axis_idx].min(p1[axis_idx]),
                    axial_max: p0[axis_idx].max(p1[axis_idx]),
                    center_uv: [0.5 * (p0[u_idx] + p1[u_idx]), 0.5 * (p0[v_idx] + p1[v_idx])],
                    radius: *radius,
                }
            } else {
                WorldSolid::General {
                    inv_pose: pose.inverse(),
                    shape: part.shape.clone(),
                }
            };
            Ok(PlacedPart {
                id: part.id,
                name: &part.name,
                aabb_min,
                aabb_max,
                solid,
            })
        }
        PartShape::BrepMesh(mesh) => {
            let mut wmin = [f64::INFINITY; 3];
            let mut wmax = [f64::NEG_INFINITY; 3];
            for &v in &mesh.vertices {
                let p = pose.transform_point(v);
                for k in 0..3 {
                    wmin[k] = wmin[k].min(p[k]);
                    wmax[k] = wmax[k].max(p[k]);
                }
            }
            Ok(PlacedPart {
                id: part.id,
                name: &part.name,
                aabb_min: wmin,
                aabb_max: wmax,
                solid: WorldSolid::General {
                    inv_pose: pose.inverse(),
                    shape: part.shape.clone(),
                },
            })
        }
    }
}

fn aabbs_overlap(a_min: Vec3, a_max: Vec3, b_min: Vec3, b_max: Vec3, pad: f64) -> bool {
    (0..3).all(|k| a_min[k] - pad <= b_max[k] + pad && b_min[k] - pad <= a_max[k] + pad)
}

/// Exact antiderivative of `sqrt(r^2 - u^2)` for `u in [0, r]`.
fn circle_chord_antideriv(u: f64, r: f64) -> f64 {
    let clamped = u.clamp(0.0, r);
    let root = (r * r - clamped * clamped).max(0.0).sqrt();
    0.5 * (clamped * root + r * r * (clamped / r).clamp(-1.0, 1.0).asin())
}

/// Exact area of first-quadrant rectangle `[a, b] x [c, d]` (`0 <= a <= b`, `0 <= c <= d`)
/// intersected with disk `u^2 + v^2 <= r^2`.
fn quadrant_circle_rect_area(a: f64, b: f64, c: f64, d: f64, r: f64) -> f64 {
    if b <= a || d <= c || a >= r || c >= r || a * a + c * c >= r * r {
        return 0.0;
    }
    let b_eff = b.min((r * r - c * c).max(0.0).sqrt());
    if b_eff <= a {
        return 0.0;
    }
    let u_d = if d < r {
        (r * r - d * d).max(0.0).sqrt()
    } else {
        0.0
    };
    let u_split = u_d.clamp(a, b_eff);
    let rect_part = (u_split - a) * (d - c);
    let curved_part = (circle_chord_antideriv(b_eff, r) - circle_chord_antideriv(u_split, r))
        - c * (b_eff - u_split);
    (rect_part + curved_part).max(0.0)
}

fn split_nonneg_intervals(lo: f64, hi: f64) -> [(f64, f64); 2] {
    if hi <= lo {
        return [(0.0, 0.0), (0.0, 0.0)];
    }
    let neg = if lo < 0.0 {
        ((-hi).max(0.0), -lo)
    } else {
        (0.0, 0.0)
    };
    let pos = if hi > 0.0 {
        (lo.max(0.0), hi)
    } else {
        (0.0, 0.0)
    };
    [neg, pos]
}

/// Exact area and 2D bounding box of disk `(cu, cv, r)` intersected with rectangle
/// `[u0, u1] x [v0, v1]`.
fn circle_rect_intersection_2d(
    cu: f64,
    cv: f64,
    r: f64,
    u0: f64,
    u1: f64,
    v0: f64,
    v1: f64,
) -> Option<(f64, [f64; 2], [f64; 2])> {
    let du_min = (u0 - cu).max(cu - u1).max(0.0);
    let dv_min = (v0 - cv).max(cv - v1).max(0.0);
    let radial_penetration = r - (du_min * du_min + dv_min * dv_min).sqrt();
    if radial_penetration <= FLUSH_CONTACT_TOL_MM {
        return None;
    }

    let u_segs = split_nonneg_intervals(u0 - cu, u1 - cu);
    let v_segs = split_nonneg_intervals(v0 - cv, v1 - cv);
    let mut area = 0.0;
    for (a, b) in u_segs {
        for (c, d) in v_segs {
            area += quadrant_circle_rect_area(a, b, c, d, r);
        }
    }
    if area <= 0.0 {
        return None;
    }

    let half_u = (r * r - dv_min * dv_min).max(0.0).sqrt();
    let half_v = (r * r - du_min * du_min).max(0.0).sqrt();
    let min_u = u0.max(cu - half_u);
    let max_u = u1.min(cu + half_u);
    let min_v = v0.max(cv - half_v);
    let max_v = v1.min(cv + half_v);
    if max_u - min_u <= FLUSH_CONTACT_TOL_MM || max_v - min_v <= FLUSH_CONTACT_TOL_MM {
        return None;
    }
    Some((area, [min_u, min_v], [max_u, max_v]))
}

/// Exact 2D disk-disk intersection area and bounding box.
fn circle_circle_intersection_2d(
    c1: [f64; 2],
    r1: f64,
    c2: [f64; 2],
    r2: f64,
) -> Option<(f64, [f64; 2], [f64; 2])> {
    let du = c2[0] - c1[0];
    let dv = c2[1] - c1[1];
    let d = du.hypot(dv);
    if d >= r1 + r2 - FLUSH_CONTACT_TOL_MM {
        return None;
    }
    if d + r1.min(r2) <= r1.max(r2) {
        let (c_small, r_small) = if r1 <= r2 { (c1, r1) } else { (c2, r2) };
        let area = PI * r_small * r_small;
        return Some((
            area,
            [c_small[0] - r_small, c_small[1] - r_small],
            [c_small[0] + r_small, c_small[1] + r_small],
        ));
    }
    let cos1 = ((d * d + r1 * r1 - r2 * r2) / (2.0 * d * r1)).clamp(-1.0, 1.0);
    let cos2 = ((d * d + r2 * r2 - r1 * r1) / (2.0 * d * r2)).clamp(-1.0, 1.0);
    let heron = ((-d + r1 + r2) * (d + r1 - r2) * (d - r1 + r2) * (d + r1 + r2))
        .max(0.0)
        .sqrt();
    let area = r1 * r1 * cos1.acos() + r2 * r2 * cos2.acos() - 0.5 * heron;
    if area <= 0.0 {
        return None;
    }
    let bmin = [(c1[0] - r1).max(c2[0] - r2), (c1[1] - r1).max(c2[1] - r2)];
    let bmax = [(c1[0] + r1).min(c2[0] + r2), (c1[1] + r1).min(c2[1] + r2)];
    Some((area, bmin, bmax))
}

fn exact_box_box_overlap(
    a_min: Vec3,
    a_max: Vec3,
    b_min: Vec3,
    b_max: Vec3,
) -> Option<(f64, Vec3, Vec3)> {
    let mut o_min = [0.0; 3];
    let mut o_max = [0.0; 3];
    let mut vol = 1.0;
    for k in 0..3 {
        o_min[k] = a_min[k].max(b_min[k]);
        o_max[k] = a_max[k].min(b_max[k]);
        let span = o_max[k] - o_min[k];
        if span <= FLUSH_CONTACT_TOL_MM {
            return None;
        }
        vol *= span;
    }
    Some((vol, o_min, o_max))
}

fn exact_cyl_box_overlap(
    axis_idx: usize,
    axial_min: f64,
    axial_max: f64,
    center_uv: [f64; 2],
    radius: f64,
    box_min: Vec3,
    box_max: Vec3,
) -> Option<(f64, Vec3, Vec3)> {
    let ax_lo = axial_min.max(box_min[axis_idx]);
    let ax_hi = axial_max.min(box_max[axis_idx]);
    let axial_span = ax_hi - ax_lo;
    if axial_span <= FLUSH_CONTACT_TOL_MM {
        return None;
    }
    let (u_idx, v_idx) = transverse_axes(axis_idx);
    let (area, uv_min, uv_max) = circle_rect_intersection_2d(
        center_uv[0],
        center_uv[1],
        radius,
        box_min[u_idx],
        box_max[u_idx],
        box_min[v_idx],
        box_max[v_idx],
    )?;
    let vol = area * axial_span;
    let mut o_min = [0.0; 3];
    let mut o_max = [0.0; 3];
    o_min[axis_idx] = ax_lo;
    o_max[axis_idx] = ax_hi;
    o_min[u_idx] = uv_min[0];
    o_max[u_idx] = uv_max[0];
    o_min[v_idx] = uv_min[1];
    o_max[v_idx] = uv_max[1];
    Some((vol, o_min, o_max))
}

fn point_in_local_shape(shape: &PartShape, p: Vec3) -> bool {
    match shape {
        PartShape::Box { min, max } => (0..3)
            .all(|k| p[k] > min[k] + FLUSH_CONTACT_TOL_MM && p[k] < max[k] - FLUSH_CONTACT_TOL_MM),
        PartShape::Cylinder {
            origin,
            axis,
            radius,
            length,
        } => {
            let norm = (axis[0] * axis[0] + axis[1] * axis[1] + axis[2] * axis[2]).sqrt();
            if norm <= 1e-12 {
                return false;
            }
            let u = [axis[0] / norm, axis[1] / norm, axis[2] / norm];
            let rel = [p[0] - origin[0], p[1] - origin[1], p[2] - origin[2]];
            let t = rel[0] * u[0] + rel[1] * u[1] + rel[2] * u[2];
            if t <= FLUSH_CONTACT_TOL_MM || t >= length - FLUSH_CONTACT_TOL_MM {
                return false;
            }
            let perp = [rel[0] - t * u[0], rel[1] - t * u[1], rel[2] - t * u[2]];
            let r_sq = perp[0] * perp[0] + perp[1] * perp[1] + perp[2] * perp[2];
            let r_eff = (radius - FLUSH_CONTACT_TOL_MM).max(0.0);
            r_sq < r_eff * r_eff
        }
        PartShape::BrepMesh(mesh) => {
            let (bmin, bmax) = mesh.bounds();
            (0..3).all(|k| {
                p[k] > bmin[k] + FLUSH_CONTACT_TOL_MM && p[k] < bmax[k] - FLUSH_CONTACT_TOL_MM
            })
        }
    }
}

fn point_in_world_solid(solid: &WorldSolid, p: Vec3) -> bool {
    match solid {
        WorldSolid::AxisAlignedBox { min, max } => (0..3)
            .all(|k| p[k] > min[k] + FLUSH_CONTACT_TOL_MM && p[k] < max[k] - FLUSH_CONTACT_TOL_MM),
        WorldSolid::AxisAlignedCylinder {
            axis_idx,
            axial_min,
            axial_max,
            center_uv,
            radius,
        } => {
            if p[*axis_idx] <= axial_min + FLUSH_CONTACT_TOL_MM
                || p[*axis_idx] >= axial_max - FLUSH_CONTACT_TOL_MM
            {
                return false;
            }
            let (u_idx, v_idx) = transverse_axes(*axis_idx);
            let du = p[u_idx] - center_uv[0];
            let dv = p[v_idx] - center_uv[1];
            let r_eff = (radius - FLUSH_CONTACT_TOL_MM).max(0.0);
            du * du + dv * dv < r_eff * r_eff
        }
        WorldSolid::General {
            inv_pose, shape, ..
        } => {
            let local = inv_pose.transform_point(p);
            point_in_local_shape(shape, local)
        }
    }
}

fn general_solid_overlap(a: &PlacedPart<'_>, b: &PlacedPart<'_>) -> Option<(f64, Vec3, Vec3)> {
    let (_, o_min, o_max) = exact_box_box_overlap(a.aabb_min, a.aabb_max, b.aabb_min, b.aabb_max)?;
    let n = GENERAL_OVERLAP_GRID_N;
    let dx = (o_max[0] - o_min[0]) / n as f64;
    let dy = (o_max[1] - o_min[1]) / n as f64;
    let dz = (o_max[2] - o_min[2]) / n as f64;
    let cell_vol = dx * dy * dz;
    let mut hits = 0usize;
    let mut h_min = [f64::INFINITY; 3];
    let mut h_max = [f64::NEG_INFINITY; 3];
    for ix in 0..n {
        let x = o_min[0] + (ix as f64 + 0.5) * dx;
        for iy in 0..n {
            let y = o_min[1] + (iy as f64 + 0.5) * dy;
            for iz in 0..n {
                let z = o_min[2] + (iz as f64 + 0.5) * dz;
                let p = [x, y, z];
                if point_in_world_solid(&a.solid, p) && point_in_world_solid(&b.solid, p) {
                    hits += 1;
                    h_min[0] = h_min[0].min(x - 0.5 * dx);
                    h_min[1] = h_min[1].min(y - 0.5 * dy);
                    h_min[2] = h_min[2].min(z - 0.5 * dz);
                    h_max[0] = h_max[0].max(x + 0.5 * dx);
                    h_max[1] = h_max[1].max(y + 0.5 * dy);
                    h_max[2] = h_max[2].max(z + 0.5 * dz);
                }
            }
        }
    }
    if hits == 0 {
        return None;
    }
    Some((hits as f64 * cell_vol, h_min, h_max))
}

fn compute_pair_overlap(a: &PlacedPart<'_>, b: &PlacedPart<'_>) -> Option<(f64, Vec3, Vec3)> {
    match (&a.solid, &b.solid) {
        (
            WorldSolid::AxisAlignedBox {
                min: a_min,
                max: a_max,
            },
            WorldSolid::AxisAlignedBox {
                min: b_min,
                max: b_max,
            },
        ) => exact_box_box_overlap(*a_min, *a_max, *b_min, *b_max),
        (
            WorldSolid::AxisAlignedCylinder {
                axis_idx,
                axial_min,
                axial_max,
                center_uv,
                radius,
            },
            WorldSolid::AxisAlignedBox {
                min: b_min,
                max: b_max,
            },
        ) => exact_cyl_box_overlap(
            *axis_idx, *axial_min, *axial_max, *center_uv, *radius, *b_min, *b_max,
        ),
        (
            WorldSolid::AxisAlignedBox {
                min: a_min,
                max: a_max,
            },
            WorldSolid::AxisAlignedCylinder {
                axis_idx,
                axial_min,
                axial_max,
                center_uv,
                radius,
            },
        ) => exact_cyl_box_overlap(
            *axis_idx, *axial_min, *axial_max, *center_uv, *radius, *a_min, *a_max,
        ),
        (
            WorldSolid::AxisAlignedCylinder {
                axis_idx: ax_a,
                axial_min: min_a,
                axial_max: max_a,
                center_uv: c_a,
                radius: r_a,
            },
            WorldSolid::AxisAlignedCylinder {
                axis_idx: ax_b,
                axial_min: min_b,
                axial_max: max_b,
                center_uv: c_b,
                radius: r_b,
            },
        ) if ax_a == ax_b => {
            let ax_lo = min_a.max(*min_b);
            let ax_hi = max_a.min(*max_b);
            let span = ax_hi - ax_lo;
            if span <= FLUSH_CONTACT_TOL_MM {
                return None;
            }
            let (area, uv_min, uv_max) = circle_circle_intersection_2d(*c_a, *r_a, *c_b, *r_b)?;
            let (u_idx, v_idx) = transverse_axes(*ax_a);
            let mut o_min = [0.0; 3];
            let mut o_max = [0.0; 3];
            o_min[*ax_a] = ax_lo;
            o_max[*ax_a] = ax_hi;
            o_min[u_idx] = uv_min[0];
            o_max[u_idx] = uv_max[0];
            o_min[v_idx] = uv_min[1];
            o_max[v_idx] = uv_max[1];
            Some((area * span, o_min, o_max))
        }
        _ => general_solid_overlap(a, b),
    }
}

/// Runs deterministic 3D solid interference detection across all part pairs of a
/// [`SolvedAssembly`], honoring [`InterferenceOptions`] (`aabb_pad_mm`,
/// `min_overlap_volume_mm3`).
pub fn analyze_assembly_interference(
    solved: &SolvedAssembly,
    options: &InterferenceOptions,
) -> Result<AssemblyInterferenceSummary, CadAssemblyBridgeError> {
    options
        .validate()
        .map_err(|e| CadAssemblyBridgeError::Validation(e.to_string()))?;

    let mut placed: Vec<PlacedPart<'_>> = Vec::with_capacity(solved.parts.len());
    for part in &solved.parts {
        let pose = solved.poses.get(&part.id).ok_or_else(|| {
            CadAssemblyBridgeError::Assembly(format!(
                "missing solved pose for PartId({})",
                part.id.0
            ))
        })?;
        placed.push(place_world_part(part, pose)?);
    }
    placed.sort_by_key(|p| p.id);
    if let Some(dup) = placed.windows(2).find(|w| w[0].id == w[1].id) {
        return Err(CadAssemblyBridgeError::Assembly(format!(
            "duplicate PartId({}) in solved assembly",
            dup[0].id.0
        )));
    }

    let n = placed.len();
    let total_part_pairs = n.saturating_mul(n.saturating_sub(1)) / 2;
    let mut candidate_pairs = 0usize;
    let mut clear_pairs = Vec::new();
    let mut clashes = Vec::new();
    let mut total_overlap_volume_mm3 = 0.0_f64;

    for i in 0..n {
        for j in (i + 1)..n {
            let a = &placed[i];
            let b = &placed[j];
            let aabb_hit = aabbs_overlap(
                a.aabb_min,
                a.aabb_max,
                b.aabb_min,
                b.aabb_max,
                options.aabb_pad_mm,
            );
            if aabb_hit {
                candidate_pairs += 1;
                if let Some((vol, bbox_min, bbox_max)) = compute_pair_overlap(a, b)
                    && vol.is_finite()
                    && vol > options.min_overlap_volume_mm3
                {
                    total_overlap_volume_mm3 += vol;
                    clashes.push(AssemblyClash {
                        part_a: a.id,
                        part_b: b.id,
                        part_a_name: a.name.to_string(),
                        part_b_name: b.name.to_string(),
                        overlap_volume_mm3: vol,
                        bbox_min,
                        bbox_max,
                    });
                    continue;
                }
            }
            clear_pairs.push(AssemblyPartPair {
                part_a: a.id,
                part_b: b.id,
                part_a_name: a.name.to_string(),
                part_b_name: b.name.to_string(),
            });
        }
    }

    let is_interference_free = clashes.is_empty();
    Ok(AssemblyInterferenceSummary {
        total_part_pairs,
        candidate_pairs,
        clear_pairs,
        clashes,
        total_overlap_volume_mm3,
        is_interference_free,
    })
}

/// Evaluates the 1D worst-case, RSS, and Bender modified-RSS tolerance stack on the closing axial
/// gap (`+housing_length - wall_left - wall_right - spacer_length - shaft_length`).
pub fn analyze_tolerance_stack(
    spec: &CadAssemblyBridgeSpec,
) -> Result<ToleranceStackSummary, CadAssemblyBridgeError> {
    spec.validate()?;

    let dist = Distribution::Normal { sigmas: 3.0 };
    let contributors = vec![
        Contributor::new(
            "housing_length",
            spec.housing_length_mm,
            spec.housing_length_tol_mm.plus_mm,
            spec.housing_length_tol_mm.minus_mm,
            Direction::Positive,
        )
        .with_distribution(dist),
        Contributor::new(
            "end_wall_left_thickness",
            spec.wall_thickness_mm,
            spec.wall_thickness_tol_mm.plus_mm,
            spec.wall_thickness_tol_mm.minus_mm,
            Direction::Negative,
        )
        .with_distribution(dist),
        Contributor::new(
            "end_wall_right_thickness",
            spec.wall_thickness_mm,
            spec.wall_thickness_tol_mm.plus_mm,
            spec.wall_thickness_tol_mm.minus_mm,
            Direction::Negative,
        )
        .with_distribution(dist),
        Contributor::new(
            "spacer_length",
            spec.spacer_length_mm,
            spec.spacer_length_tol_mm.plus_mm,
            spec.spacer_length_tol_mm.minus_mm,
            Direction::Negative,
        )
        .with_distribution(dist),
        Contributor::new(
            "shaft_length",
            spec.shaft_length_mm,
            spec.shaft_length_tol_mm.plus_mm,
            spec.shaft_length_tol_mm.minus_mm,
            Direction::Negative,
        )
        .with_distribution(dist),
    ];

    let wc = worst_case(&contributors)?;
    let rss_res = rss(&contributors)?;
    let mod_rss_res = modified_rss(&contributors, spec.modified_rss_factor)?;
    let variance_contributions_pct = match tolerance_contributions(&contributors) {
        Ok(list) => list
            .into_iter()
            .map(|(contributor_name, percent)| VarianceShare {
                contributor_name,
                percent,
            })
            .collect(),
        Err(ToleranceStackError::ZeroVariance) => Vec::new(),
        Err(other) => return Err(other.into()),
    };

    let stack_spec = StackSpec {
        lower_limit: spec.gap_lower_limit_mm,
        upper_limit: spec.gap_upper_limit_mm,
    };
    let worst_case_verdict = check_tolerance_stack(&wc, &stack_spec)?;
    let rss_verdict = check_tolerance_stack(&rss_res, &stack_spec)?;
    let modified_rss_verdict = check_tolerance_stack(&mod_rss_res, &stack_spec)?;

    Ok(ToleranceStackSummary {
        closing_dimension_name: "axial_shaft_to_right_wall_gap_mm".to_string(),
        contributor_count: contributors.len(),
        worst_case: wc,
        rss: rss_res,
        modified_rss: mod_rss_res,
        modified_rss_factor: spec.modified_rss_factor,
        variance_contributions_pct,
        spec: stack_spec,
        worst_case_verdict,
        rss_verdict,
        modified_rss_verdict,
    })
}

fn j_float(v: f64) -> JsonValue {
    let clean = if v.abs() < 1e-12 { 0.0 } else { v };
    JsonValue::Float(clean)
}

fn j_opt_float(v: Option<f64>) -> JsonValue {
    match v {
        Some(x) => j_float(x),
        None => JsonValue::Null,
    }
}

fn j_vec3(v: Vec3) -> JsonValue {
    JsonValue::Array(vec![j_float(v[0]), j_float(v[1]), j_float(v[2])])
}

fn j_stack_result(r: &StackResult) -> JsonValue {
    let mut m = BTreeMap::new();
    m.insert("nominal_mm".to_string(), j_float(r.nominal));
    m.insert("mean_mm".to_string(), j_float(r.mean));
    m.insert("min_mm".to_string(), j_float(r.min));
    m.insert("max_mm".to_string(), j_float(r.max));
    m.insert("sigma_mm".to_string(), j_opt_float(r.sigma));
    JsonValue::Object(m)
}

fn j_stack_verdict(v: &StackVerdict) -> JsonValue {
    let mut m = BTreeMap::new();
    m.insert("passes".to_string(), JsonValue::Bool(v.passes));
    m.insert("margin_low_mm".to_string(), j_opt_float(v.margin_low));
    m.insert("margin_high_mm".to_string(), j_opt_float(v.margin_high));
    m.insert("cpk".to_string(), j_opt_float(v.cpk));
    JsonValue::Object(m)
}

#[allow(clippy::too_many_arguments)]
fn build_report_json(
    spec: &CadAssemblyBridgeSpec,
    solved: &SolvedAssembly,
    mate_count: usize,
    bom: &BillOfMaterials,
    interference: &AssemblyInterferenceSummary,
    tol: &ToleranceStackSummary,
    dxf_rt: &RoundTripReport,
    view_scale: f64,
    sheet_size_mm: [f64; 2],
    bom_uri: &str,
    bom_sha256: &str,
    dxf_uri: &str,
    dxf_sha256: &str,
) -> Result<String, CadAssemblyBridgeError> {
    let mut root = BTreeMap::new();
    root.insert(
        "schema".to_string(),
        JsonValue::String(CAD_ASSEMBLY_BRIDGE_SCHEMA.to_string()),
    );
    root.insert(
        "assembly_name".to_string(),
        JsonValue::String(spec.assembly_name.clone()),
    );
    root.insert(
        "drawing_number".to_string(),
        JsonValue::String(spec.drawing_number.clone()),
    );
    root.insert(
        "revision".to_string(),
        JsonValue::String(spec.revision.clone()),
    );

    // Solver section
    let mut solver_obj = BTreeMap::new();
    solver_obj.insert(
        "part_count".to_string(),
        JsonValue::Int(solved.parts.len() as i64),
    );
    solver_obj.insert("mate_count".to_string(), JsonValue::Int(mate_count as i64));
    solver_obj.insert(
        "iterations".to_string(),
        JsonValue::Int(solved.iterations as i64),
    );
    solver_obj.insert("residual_inf".to_string(), j_float(solved.residual_inf));
    solver_obj.insert("residual_l2".to_string(), j_float(solved.residual_l2));
    solver_obj.insert(
        "equation_count".to_string(),
        JsonValue::Int(solved.equation_count as i64),
    );
    solver_obj.insert(
        "moving_dof_count".to_string(),
        JsonValue::Int(solved.moving_dof_count as i64),
    );
    root.insert("solver".to_string(), JsonValue::Object(solver_obj));

    // BOM section
    let mut bom_obj = BTreeMap::new();
    bom_obj.insert(
        "grouping".to_string(),
        JsonValue::String(
            match spec.bom_grouping {
                BomGrouping::ByInstance => "by_instance",
                BomGrouping::ByPartKey => "by_part_key",
            }
            .to_string(),
        ),
    );
    bom_obj.insert(
        "unique_items".to_string(),
        JsonValue::Int(bom.unique_items as i64),
    );
    bom_obj.insert(
        "total_instances".to_string(),
        JsonValue::Int(bom.total_instances as i64),
    );
    bom_obj.insert(
        "total_volume_mm3".to_string(),
        j_float(bom.total_volume_mm3),
    );
    bom_obj.insert("total_mass_g".to_string(), j_opt_float(bom.total_mass_g));
    let bom_rows = bom
        .rows
        .iter()
        .map(|row| {
            let mut r = BTreeMap::new();
            r.insert("item_no".to_string(), JsonValue::Int(row.item_no as i64));
            r.insert(
                "part_ids".to_string(),
                JsonValue::Array(
                    row.part_ids
                        .iter()
                        .map(|pid| JsonValue::Int(pid.0 as i64))
                        .collect(),
                ),
            );
            r.insert(
                "part_number".to_string(),
                JsonValue::String(row.part_number.clone()),
            );
            r.insert("name".to_string(), JsonValue::String(row.name.clone()));
            r.insert(
                "material".to_string(),
                JsonValue::String(row.material.clone()),
            );
            r.insert(
                "shape_kind".to_string(),
                JsonValue::String(row.shape_kind.clone()),
            );
            r.insert("quantity".to_string(), JsonValue::Int(row.quantity as i64));
            r.insert("envelope_mm".to_string(), j_vec3(row.envelope_mm));
            r.insert("unit_volume_mm3".to_string(), j_float(row.unit_volume_mm3));
            r.insert(
                "total_volume_mm3".to_string(),
                j_float(row.total_volume_mm3),
            );
            r.insert("unit_mass_g".to_string(), j_opt_float(row.unit_mass_g));
            r.insert("total_mass_g".to_string(), j_opt_float(row.total_mass_g));
            JsonValue::Object(r)
        })
        .collect();
    bom_obj.insert("rows".to_string(), JsonValue::Array(bom_rows));
    root.insert("bom".to_string(), JsonValue::Object(bom_obj));

    // Interference section
    let mut int_obj = BTreeMap::new();
    int_obj.insert(
        "is_interference_free".to_string(),
        JsonValue::Bool(interference.is_interference_free),
    );
    int_obj.insert(
        "total_part_pairs".to_string(),
        JsonValue::Int(interference.total_part_pairs as i64),
    );
    int_obj.insert(
        "candidate_pairs".to_string(),
        JsonValue::Int(interference.candidate_pairs as i64),
    );
    int_obj.insert(
        "clear_pair_count".to_string(),
        JsonValue::Int(interference.clear_pairs.len() as i64),
    );
    int_obj.insert(
        "clash_count".to_string(),
        JsonValue::Int(interference.clashes.len() as i64),
    );
    int_obj.insert(
        "total_overlap_volume_mm3".to_string(),
        j_float(interference.total_overlap_volume_mm3),
    );
    let clashes_json = interference
        .clashes
        .iter()
        .map(|c| {
            let mut m = BTreeMap::new();
            m.insert("part_a".to_string(), JsonValue::Int(c.part_a.0 as i64));
            m.insert("part_b".to_string(), JsonValue::Int(c.part_b.0 as i64));
            m.insert(
                "part_a_name".to_string(),
                JsonValue::String(c.part_a_name.clone()),
            );
            m.insert(
                "part_b_name".to_string(),
                JsonValue::String(c.part_b_name.clone()),
            );
            m.insert(
                "overlap_volume_mm3".to_string(),
                j_float(c.overlap_volume_mm3),
            );
            m.insert("bbox_min_mm".to_string(), j_vec3(c.bbox_min));
            m.insert("bbox_max_mm".to_string(), j_vec3(c.bbox_max));
            JsonValue::Object(m)
        })
        .collect();
    int_obj.insert("clashes".to_string(), JsonValue::Array(clashes_json));
    let clear_json = interference
        .clear_pairs
        .iter()
        .map(|p| {
            let mut m = BTreeMap::new();
            m.insert("part_a".to_string(), JsonValue::Int(p.part_a.0 as i64));
            m.insert("part_b".to_string(), JsonValue::Int(p.part_b.0 as i64));
            m.insert(
                "part_a_name".to_string(),
                JsonValue::String(p.part_a_name.clone()),
            );
            m.insert(
                "part_b_name".to_string(),
                JsonValue::String(p.part_b_name.clone()),
            );
            JsonValue::Object(m)
        })
        .collect();
    int_obj.insert("clear_pairs".to_string(), JsonValue::Array(clear_json));
    root.insert("interference".to_string(), JsonValue::Object(int_obj));

    // Tolerance stack section
    let mut tol_obj = BTreeMap::new();
    tol_obj.insert(
        "closing_dimension_name".to_string(),
        JsonValue::String(tol.closing_dimension_name.clone()),
    );
    tol_obj.insert(
        "contributor_count".to_string(),
        JsonValue::Int(tol.contributor_count as i64),
    );
    tol_obj.insert("worst_case".to_string(), j_stack_result(&tol.worst_case));
    tol_obj.insert("rss".to_string(), j_stack_result(&tol.rss));
    tol_obj.insert(
        "modified_rss".to_string(),
        j_stack_result(&tol.modified_rss),
    );
    tol_obj.insert(
        "modified_rss_factor".to_string(),
        j_float(tol.modified_rss_factor),
    );
    let mut limits_obj = BTreeMap::new();
    limits_obj.insert(
        "lower_limit_mm".to_string(),
        j_opt_float(tol.spec.lower_limit),
    );
    limits_obj.insert(
        "upper_limit_mm".to_string(),
        j_opt_float(tol.spec.upper_limit),
    );
    tol_obj.insert("limits".to_string(), JsonValue::Object(limits_obj));
    tol_obj.insert(
        "worst_case_verdict".to_string(),
        j_stack_verdict(&tol.worst_case_verdict),
    );
    tol_obj.insert("rss_verdict".to_string(), j_stack_verdict(&tol.rss_verdict));
    tol_obj.insert(
        "modified_rss_verdict".to_string(),
        j_stack_verdict(&tol.modified_rss_verdict),
    );
    let shares_json = tol
        .variance_contributions_pct
        .iter()
        .map(|s| {
            let mut m = BTreeMap::new();
            m.insert(
                "contributor".to_string(),
                JsonValue::String(s.contributor_name.clone()),
            );
            m.insert("percent".to_string(), j_float(s.percent));
            JsonValue::Object(m)
        })
        .collect();
    tol_obj.insert(
        "variance_contributions_pct".to_string(),
        JsonValue::Array(shares_json),
    );
    root.insert("tolerance_stack".to_string(), JsonValue::Object(tol_obj));

    // Drawing / DXF section
    let mut dwg_obj = BTreeMap::new();
    dwg_obj.insert("view_scale".to_string(), j_float(view_scale));
    dwg_obj.insert(
        "sheet_size_mm".to_string(),
        JsonValue::Array(vec![j_float(sheet_size_mm[0]), j_float(sheet_size_mm[1])]),
    );
    dwg_obj.insert(
        "entity_count".to_string(),
        JsonValue::Int(dxf_rt.entity_count as i64),
    );
    dwg_obj.insert(
        "line_count".to_string(),
        JsonValue::Int(dxf_rt.line_count as i64),
    );
    dwg_obj.insert(
        "circle_count".to_string(),
        JsonValue::Int(dxf_rt.circle_count as i64),
    );
    dwg_obj.insert(
        "arc_count".to_string(),
        JsonValue::Int(dxf_rt.arc_count as i64),
    );
    dwg_obj.insert(
        "text_count".to_string(),
        JsonValue::Int(dxf_rt.text_count as i64),
    );
    dwg_obj.insert(
        "dimension_count".to_string(),
        JsonValue::Int(dxf_rt.dimension_count as i64),
    );
    dwg_obj.insert(
        "max_round_trip_error_mm".to_string(),
        j_float(dxf_rt.max_coord_error_mm),
    );
    root.insert("drawing".to_string(), JsonValue::Object(dwg_obj));

    // Upstream artifact digest bindings
    let mut bom_ref = BTreeMap::new();
    bom_ref.insert("uri".to_string(), JsonValue::String(bom_uri.to_string()));
    bom_ref.insert(
        "sha256".to_string(),
        JsonValue::String(bom_sha256.to_string()),
    );
    let mut dxf_ref = BTreeMap::new();
    dxf_ref.insert("uri".to_string(), JsonValue::String(dxf_uri.to_string()));
    dxf_ref.insert(
        "sha256".to_string(),
        JsonValue::String(dxf_sha256.to_string()),
    );
    root.insert(
        "artifacts".to_string(),
        JsonValue::Array(vec![JsonValue::Object(bom_ref), JsonValue::Object(dxf_ref)]),
    );

    let mut json = to_json_pretty(&JsonValue::Object(root))
        .map_err(|e| CadAssemblyBridgeError::Serialization(e.to_string()))?;
    json.push('\n');
    Ok(json)
}

fn write_artifact_file(path: &Path, bytes: &[u8]) -> Result<(), CadAssemblyBridgeError> {
    fs::write(path, bytes).map_err(|err| CadAssemblyBridgeError::Io {
        path: path.to_path_buf(),
        message: err.to_string(),
    })
}

fn register_artifact(
    db: &mut AssetDb,
    uri: String,
    path: PathBuf,
    kind: AssetKind,
    format: &str,
    assembly_name: &str,
    bytes: Vec<u8>,
) -> Result<RegisteredArtifact, CadAssemblyBridgeError> {
    let sha256 = sha256_hex(&bytes);
    let byte_len = bytes.len();
    let metadata = BTreeMap::from([
        ("assembly".to_string(), assembly_name.to_string()),
        ("format".to_string(), format.to_string()),
        ("sha256".to_string(), sha256.clone()),
        ("source".to_string(), "cad_assembly_bom_bridge".to_string()),
    ]);
    let asset_id = db.upsert(uri.clone(), kind, bytes, metadata);
    let rec = db.get_by_uri(&uri).ok_or_else(|| {
        CadAssemblyBridgeError::AssetDb(format!("artifact `{uri}` missing after upsert"))
    })?;
    if rec.id != asset_id || sha256_hex(&rec.payload) != sha256 {
        return Err(CadAssemblyBridgeError::AssetDb(format!(
            "artifact `{uri}` payload digest mismatch after upsert"
        )));
    }
    Ok(RegisteredArtifact {
        uri,
        path,
        asset_id,
        kind,
        sha256,
        byte_len,
    })
}

/// Runs the end-to-end CAD Assembly <-> BOM, Interference & Tolerance Bridge.
///
/// Validates all inputs fail-closed, assembles and solves the mated multi-part assembly, runs
/// interference detection and 1D/RSS tolerance stack-up analysis, emits deterministic BOM CSV,
/// framed ISO DXF R12, and canonical JSON report files into `out_dir`, and registers all three
/// artifacts with dependency edges in `db`.
pub fn run_cad_assembly_bom_bridge(
    spec: &CadAssemblyBridgeSpec,
    out_dir: &Path,
    db: &mut AssetDb,
) -> Result<CadAssemblyBridgeReport, CadAssemblyBridgeError> {
    // 1. Fail-closed validation before any computation, disk I/O, or AssetDb mutation.
    spec.validate()?;
    validate_out_dir(out_dir)?;
    let bom_path = safe_output_file(out_dir, &spec.assembly_name, "bom.csv")?;
    let dxf_path = safe_output_file(out_dir, &spec.assembly_name, "drawing.dxf")?;
    let report_path = safe_output_file(out_dir, &spec.assembly_name, "report.json")?;

    // 2. Build and solve the real multi-part assembly with mates.
    let (assembly, bom_metadata) = build_assembly(spec)?;
    let mate_count = assembly.mates.len();
    let solver_opts = SolverOptions {
        residual_tol: 1e-12,
        ..SolverOptions::default()
    };
    let solved = solve_assembly(&assembly, &solver_opts)?;
    let residuals = evaluate_mate_residuals(&assembly, &solved.poses)?;
    if residuals.iter().any(|r| !r.is_finite()) {
        return Err(CadAssemblyBridgeError::Assembly(
            "solved assembly produced non-finite mate residual".to_string(),
        ));
    }
    let eval_inf = residuals.iter().map(|r| r.abs()).fold(0.0_f64, f64::max);
    if eval_inf > solver_opts.residual_tol * 10.0 {
        return Err(CadAssemblyBridgeError::Assembly(format!(
            "solved assembly mate residual {eval_inf:.3e} exceeded tolerance"
        )));
    }

    // 3. Run exact pairwise interference detection on solved poses.
    let interference = analyze_assembly_interference(&solved, &spec.interference_options)?;

    // 4. Run 1D worst-case / RSS / modified-RSS tolerance stack analysis.
    let tolerance_stack = analyze_tolerance_stack(spec)?;

    // 5. Generate deterministic BOM CSV and verify strict RFC 4180 round-trip parse.
    let bom = BillOfMaterials::from_solved_assembly(
        &solved,
        &spec.assembly_name,
        &bom_metadata,
        spec.bom_grouping,
    )?;
    let bom_csv = bom.to_csv();
    let parsed_bom_rows = BillOfMaterials::parse_csv(&bom_csv)?;
    if parsed_bom_rows.len() != bom.rows.len() {
        return Err(CadAssemblyBridgeError::Assembly(format!(
            "BOM CSV round-trip row count mismatch: expected {}, parsed {}",
            bom.rows.len(),
            parsed_bom_rows.len()
        )));
    }

    // 6. Generate 4-view orthographic drawing, frame with title block & BOM table, export DXF R12,
    //    and verify exact DXF round-trip fidelity.
    let raw_sheet = generate_orthographic_drawing(
        &solved,
        &[
            ViewKind::Front,
            ViewKind::Top,
            ViewKind::Right,
            ViewKind::Iso,
        ],
        &spec.assembly_name,
    )
    .map_err(|e| CadAssemblyBridgeError::Drawing(e.to_string()))?;

    let title_block = TitleBlockMetadata {
        drawing_title: spec.assembly_name.clone(),
        drawing_number: spec.drawing_number.clone(),
        revision: spec.revision.clone(),
        author: spec.author.clone(),
        date: spec.date.clone(),
        material: "MULTI-MATERIAL (SEE BOM)".to_string(),
        scale_label: "AUTO".to_string(),
        units: "MM".to_string(),
        projection: spec.projection_standard,
        sheet_index: 1,
        sheet_total: 1,
    };
    let frame_opts = SheetFrameOptions {
        standard: spec.sheet_standard,
        ..SheetFrameOptions::default()
    };
    let framed = compose_framed_drawing(&raw_sheet, title_block, Some(bom.clone()), &frame_opts)
        .map_err(|e| CadAssemblyBridgeError::Drawing(e.to_string()))?;
    let dxf_text = export_framed_dxf_r12(&framed)
        .map_err(|e| CadAssemblyBridgeError::Drawing(e.to_string()))?;
    let dxf_round_trip =
        verify_framed_dxf_round_trip(&framed, &dxf_text, DEFAULT_DXF_ROUND_TRIP_TOL_MM)
            .map_err(|e| CadAssemblyBridgeError::Drawing(e.to_string()))?;

    // 7. Build deterministic JSON report binding BOM, interference, tolerance stack, and DXF.
    let base_uri = format!("{CAD_ASSEMBLY_URI_PREFIX}/{}", spec.assembly_name);
    let bom_uri = format!("{base_uri}/bom.csv");
    let dxf_uri = format!("{base_uri}/drawing.dxf");
    let report_uri = format!("{base_uri}/report.json");
    let bom_sha256 = sha256_hex(bom_csv.as_bytes());
    let dxf_sha256 = sha256_hex(dxf_text.as_bytes());

    let report_json = build_report_json(
        spec,
        &solved,
        mate_count,
        &bom,
        &interference,
        &tolerance_stack,
        &dxf_round_trip,
        framed.view_scale,
        framed.sheet_size_mm,
        &bom_uri,
        &bom_sha256,
        &dxf_uri,
        &dxf_sha256,
    )?;

    // 8. Emit all verified files to `out_dir` now that every stage has succeeded.
    fs::create_dir_all(out_dir).map_err(|err| CadAssemblyBridgeError::Io {
        path: out_dir.to_path_buf(),
        message: err.to_string(),
    })?;
    write_artifact_file(&bom_path, bom_csv.as_bytes())?;
    write_artifact_file(&dxf_path, dxf_text.as_bytes())?;
    write_artifact_file(&report_path, report_json.as_bytes())?;

    // 9. Register artifacts in AssetDb with acyclic dependency edges:
    //    drawing.dxf -> bom.csv
    //    report.json -> bom.csv, drawing.dxf
    let bom_artifact = register_artifact(
        db,
        bom_uri,
        bom_path,
        AssetKind::Generic,
        "text/csv",
        &spec.assembly_name,
        bom_csv.as_bytes().to_vec(),
    )?;
    let dxf_artifact = register_artifact(
        db,
        dxf_uri,
        dxf_path,
        AssetKind::Generic,
        "DXF-R12",
        &spec.assembly_name,
        dxf_text.as_bytes().to_vec(),
    )?;
    let report_artifact = register_artifact(
        db,
        report_uri,
        report_path,
        AssetKind::Generic,
        "application/json",
        &spec.assembly_name,
        report_json.as_bytes().to_vec(),
    )?;

    for (dependent, depends_on) in [
        (dxf_artifact.asset_id, bom_artifact.asset_id),
        (report_artifact.asset_id, bom_artifact.asset_id),
        (report_artifact.asset_id, dxf_artifact.asset_id),
    ] {
        db.add_dependency(dependent, depends_on)
            .map_err(|e| CadAssemblyBridgeError::AssetDb(e.to_string()))?;
    }

    Ok(CadAssemblyBridgeReport {
        assembly_name: spec.assembly_name.clone(),
        part_count: solved.parts.len(),
        mate_count,
        solver_iterations: solved.iterations,
        solver_residual_inf: solved.residual_inf,
        solver_residual_l2: solved.residual_l2,
        solver_equation_count: solved.equation_count,
        solver_moving_dof_count: solved.moving_dof_count,
        solved_poses: solved.poses,
        bom,
        bom_csv,
        interference,
        tolerance_stack,
        dxf_text,
        dxf_round_trip,
        drawing_view_scale: framed.view_scale,
        drawing_sheet_size_mm: framed.sheet_size_mm,
        report_json,
        bom_artifact,
        dxf_artifact,
        report_artifact,
    })
}
