//! Single-truth CAD Studio workspace with runtime-optional OCCT and pure-Rust fallback.
//!
//! When the native OCCT bridge loads (`CadBackend::Occt`), ONE parametric `OcctPartSession` +
//! live `OcctShape` drives all five CAD Studio outputs:
//! 1. GPU VisBuffer `SourceMesh` (`m`/Y-up centered, preserving right-handed winding)
//! 2. Binary STL bytes (from the exact same `OcctTessellation`; `MetersYUp` by default,
//!    with explicit `MillimetersZUp` option via [`StlExportOptions`])
//! 3. STEP AP214 export (`OcctShape::to_step_bytes`, re-importable into OCCT with matching volume)
//! 4. Orthographic DXF R12 engineering drawing (`assemblies_drawings::generate_occt_drawing_dxf`)
//! 5. RS-274 CAM G-code + verified backplot (defaulting to the pre-GAP-09 fixed contour+pocket
//!    plan for legacy presets, and B-rep-derived `cam::extract_cam_plan_from_occt` for new B-rep
//!    presets or when explicitly requested via [`CamPlanMode::BrepDerived`])
//!
//! When OCCT cannot load at runtime (`CadBackend::PureRust`), `CadWorkspace` falls back cleanly to
//! a single pure-Rust `brep-kernel::brep::Solid` source (driving VisBuffer & STL via
//! `BrepMeshData::from_brep_solid`, STEP via `export_step_solid`, DXF via `assemblies-drawings`,
//! and CAM via `cam`) so every Studio entry point continues to work without split-brain and
//! without requiring native OCCT libraries.

use std::collections::BTreeMap;

use adaptive_geom::SourceMesh;
use assemblies_drawings::{
    BrepMeshData, DrawingSheet, OcctProjectionOptions, PartId, PartShape, RigidPart, Se3,
    SolvedAssembly, ViewKind, export_dxf_r12, generate_occt_drawing_dxf,
    generate_orthographic_drawing,
};
use asset_db::AssetKind;
use brep_kernel::brep::{Axis, EdgePredicate, Solid, TopoRole};
use brep_kernel::fillet::{chamfer_edge, fillet_edge};
use brep_kernel::occt_native::{
    OcctMassProps, OcctShape, OcctShapeCounts, OcctTessellation, StepWriteSchema, StepWriteUnit,
    loaded_bin_dir,
};
use brep_kernel::step::export_step_solid;
use cam::{
    BackplotConfig, BackplotReport, BrepCamFeatures, BrepCamOptions, BrepCamPlan, ContourSide,
    CuttingParams, Operation, PocketStrategy, Polygon2D, StockSpec, ToolSpec, export_gcode_rs274,
    extract_cam_plan_from_occt, generate_toolpath, simulate_and_verify_gcode,
    simulate_and_verify_gcode_against_occt,
};
use live_link::{
    LengthUnit, LiveDocument, MaterialSpec, PartGeometry, SpatialFrame, UpAxis,
    export_binary_stl_bytes,
};
use parametric_cad::history::Command;
use parametric_cad::model::{
    ChamferSpec, CircleSketchSpec, DimensionAxis, EdgeSelector, ExtrudeCutSpec, ExtrudeSpec,
    FeatureId, FeatureKind, FeatureNode, FilletSetSpec, HoleSpec, SemanticRef, SketchConstraint,
    SketchPlane, SketchPoint, SketchSegment, SketchSpec,
};
use parametric_cad::occt::{FlangedBracketParams, OcctPartSession, build_flanged_bracket_commands};
use parametric_cad::settings::ParametricConfig;
use parametric_cad::transaction::PartSession;

use crate::capability_pipeline::providers::studio_workflows::default_brep_config;
use crate::studio_shell::CadStudioState;

/// Default linear tessellation deflection (mm) for CAD Studio single-truth VisBuffer & STL output.
pub const DEFAULT_CAD_TESS_LIN_DEFLECTION_MM: f64 = 0.02;
/// Default angular tessellation deflection (rad) for CAD Studio single-truth VisBuffer & STL output.
pub const DEFAULT_CAD_TESS_ANG_DEFLECTION_RAD: f64 = 0.10;

/// Active geometric backend driving a [`CadWorkspace`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CadBackend {
    /// Native OpenCASCADE (`brep-kernel::occt_native`) B-rep kernel.
    Occt,
    /// Pure-Rust `brep-kernel` + `adaptive-geom` + `assemblies-drawings` + `cam` backend.
    PureRust,
}

impl CadBackend {
    pub fn step_engine_tag(self) -> &'static str {
        match self {
            Self::Occt => "brep-kernel::occt_native",
            Self::PureRust => "brep-kernel",
        }
    }

    pub fn stl_engine_tag(self) -> &'static str {
        match self {
            Self::Occt => "brep-kernel::occt_native",
            Self::PureRust => "brep-kernel",
        }
    }
}

/// Returns `true` if the native OCCT bridge library loads in the current process environment.
pub fn is_occt_available() -> bool {
    loaded_bin_dir().is_ok()
}

/// Returns the default active CAD backend for the current process environment
/// (`CadBackend::Occt` when the OCCT bridge loads, otherwise `CadBackend::PureRust`).
pub fn active_cad_backend() -> CadBackend {
    if is_occt_available() {
        CadBackend::Occt
    } else {
        CadBackend::PureRust
    }
}

/// Studio CAD solid presets.
///
/// Indices `0..=2` preserve the exact pre-GAP-09 preset names and geometries by default.
/// Indices `3..=4` are additive multi-feature B-rep presets (boss, bore, mounting holes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CadPreset {
    /// Legacy preset 0: L-shaped filleted bracket (no cylindrical boss/bore/holes).
    FilletedBracket,
    /// Legacy preset 1: stepped rectangular flanged plate (no cylindrical boss/bore/holes).
    FlangedPlate,
    /// Legacy preset 2: rectangular block with chamfered vertical edges (planar chamfers, no fillets).
    ChamferedBlock,
    /// Additive preset 3: multi-feature flanged bracket (flange + cylindrical boss + bore + 4 holes + fillet).
    FlangedBracketBrep,
    /// Additive preset 4: multi-feature flanged plate (base flange + central bore + 4 holes + outer fillets).
    BossFlangedPlate,
}

impl CadPreset {
    pub fn from_index(idx: usize) -> Self {
        match idx % 5 {
            0 => Self::FilletedBracket,
            1 => Self::FlangedPlate,
            2 => Self::ChamferedBlock,
            3 => Self::FlangedBracketBrep,
            _ => Self::BossFlangedPlate,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::FilletedBracket => "filleted_bracket",
            Self::FlangedPlate => "flanged_plate",
            Self::ChamferedBlock => "chamfered_block",
            Self::FlangedBracketBrep => "flanged_bracket_brep",
            Self::BossFlangedPlate => "boss_flanged_plate",
        }
    }

    /// Returns `true` for the new additive multi-feature B-rep presets (`flanged_bracket_brep`,
    /// `boss_flanged_plate`) that default to B-rep-derived CAM toolpaths when OCCT is active.
    pub fn is_brep_feature_preset(self) -> bool {
        matches!(self, Self::FlangedBracketBrep | Self::BossFlangedPlate)
    }
}

/// Coordinate frame and unit convention for binary STL export.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StlCoordFrame {
    /// Pre-GAP-09 Broadsword Studio default: metres, Y-up, bounding-box centered
    /// (matches `SourceMesh` / `SpatialFrame::rigid_body()`).
    #[default]
    MetersYUp,
    /// Native CAD B-rep coordinate frame: millimetres, Z-up, corner-min origin
    /// (matches `SpatialFrame::cad_brep()`, STEP AP214, DXF R12, and CAM).
    MillimetersZUp,
}

impl StlCoordFrame {
    pub fn unit_tag(self) -> &'static str {
        match self {
            Self::MetersYUp => "m",
            Self::MillimetersZUp => "mm",
        }
    }

    pub fn up_axis_tag(self) -> &'static str {
        match self {
            Self::MetersYUp => "Y",
            Self::MillimetersZUp => "Z",
        }
    }
}

/// Options controlling binary STL export coordinate frame and units.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StlExportOptions {
    pub coord_frame: StlCoordFrame,
}

impl StlExportOptions {
    pub fn meters_yup() -> Self {
        Self {
            coord_frame: StlCoordFrame::MetersYUp,
        }
    }

    pub fn millimeters_zup() -> Self {
        Self {
            coord_frame: StlCoordFrame::MillimetersZUp,
        }
    }
}

/// Strategy used to generate CNC CAM toolpaths and verify them via backplot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CamPlanMode {
    /// Uses [`Self::FixedContourPocket`] (exact pre-GAP-09 G-code plan) for existing legacy
    /// presets (`filleted_bracket`, `flanged_plate`, `chamfered_block`), and [`Self::BrepDerived`]
    /// for new multi-feature B-rep presets (`flanged_bracket_brep`, `boss_flanged_plate`) or
    /// custom OCCT sessions when OCCT is active (falling back to [`Self::FixedContourPocket`] in
    /// pure-Rust mode).
    #[default]
    Auto,
    /// Pre-GAP-09 fixed 2.5D outer contour + inner pocket plan verified with
    /// `cam::simulate_and_verify_gcode`. Works in both OCCT and pure-Rust modes.
    FixedContourPocket,
    /// Extracts B-rep machining features (`FaceMill`, `Drill` `G81`/`G83`, `Pocket2D`, `Contour2D`)
    /// directly from the live `OcctShape` and verifies against exact OCCT backplot. Requires OCCT.
    BrepDerived,
}

impl CamPlanMode {
    pub fn engine_tag(self) -> &'static str {
        match self {
            Self::BrepDerived => "cam::brep_cam+occt_backplot",
            Self::FixedContourPocket | Self::Auto => "cam::generate_toolpath+backplot",
        }
    }
}

/// STEP AP214 artifact generated directly from the workspace solid.
#[derive(Debug, Clone)]
pub struct CadStepArtifact {
    pub part_id: String,
    pub step_bytes: Vec<u8>,
    pub step_text: String,
    pub counts: OcctShapeCounts,
    pub mass_props: OcctMassProps,
}

/// Binary STL artifact generated from the exact same mesh/tessellation as the VisBuffer mesh.
#[derive(Debug, Clone)]
pub struct CadStlArtifact {
    pub part_id: String,
    pub stl_bytes: Vec<u8>,
    pub triangle_count: usize,
    pub vertex_count: usize,
    /// Signed volume of the exported STL solid in `mm^3` (normalized regardless of `coord_frame`).
    pub signed_volume_mm3: f64,
    pub coord_frame: StlCoordFrame,
}

/// Orthographic DXF R12 engineering drawing generated directly from the workspace solid.
#[derive(Debug, Clone)]
pub struct CadDxfArtifact {
    pub part_id: String,
    pub sheet: DrawingSheet,
    pub dxf_text: String,
}

/// CAM plan + verified backplot report generated directly from the workspace solid.
#[derive(Debug, Clone)]
pub struct CadCamArtifact {
    pub part_id: String,
    pub mode: CamPlanMode,
    pub plan: BrepCamPlan,
    pub backplot: BackplotReport,
}

/// All five synchronized deliverables produced from ONE `CadWorkspace`.
#[derive(Debug, Clone)]
pub struct CadAllDeliverables {
    pub part_id: String,
    pub revision: u64,
    pub mass_props: OcctMassProps,
    pub counts: OcctShapeCounts,
    pub visbuffer_mesh: SourceMesh,
    pub stl: CadStlArtifact,
    pub step: CadStepArtifact,
    pub dxf: CadDxfArtifact,
    pub cam: CadCamArtifact,
}

struct PureRustWorkspace {
    solid: Solid,
    brep_mesh: BrepMeshData,
    mesh: SourceMesh,
    mass_props: OcctMassProps,
    counts: OcctShapeCounts,
    geometry: PartGeometry,
    revision: u64,
}

enum WorkspaceBackend {
    Occt { session: Box<OcctPartSession> },
    PureRust(Box<PureRustWorkspace>),
}

/// Single-truth CAD Studio workspace backed by ONE `OcctPartSession` + live `OcctShape` when OCCT
/// is available, or ONE pure-Rust `brep-kernel` + `adaptive-geom` workspace when OCCT is absent.
pub struct CadWorkspace {
    part_id: String,
    preset: Option<CadPreset>,
    inner: WorkspaceBackend,
    tess_lin_deflection_mm: f64,
    tess_ang_deflection_rad: f64,
}

impl CadWorkspace {
    /// Creates a single-truth OCCT CAD workspace with the canonical multi-feature flanged bracket
    /// (base flange + cylindrical boss + central through-bore + 4 mounting holes + boss-to-flange fillet).
    pub fn flanged_bracket(
        part_id: impl Into<String>,
        params: FlangedBracketParams,
    ) -> Result<Self, String> {
        let cfg = ParametricConfig::default_config().map_err(|e| e.to_string())?;
        let session =
            OcctPartSession::flanged_bracket_preset(params, cfg).map_err(|e| e.to_string())?;
        Ok(Self {
            part_id: part_id.into(),
            preset: Some(CadPreset::FlangedBracketBrep),
            inner: WorkspaceBackend::Occt {
                session: Box::new(session),
            },
            tess_lin_deflection_mm: DEFAULT_CAD_TESS_LIN_DEFLECTION_MM,
            tess_ang_deflection_rad: DEFAULT_CAD_TESS_ANG_DEFLECTION_RAD,
        })
    }

    /// Wraps an already-constructed `OcctPartSession` as the single source of truth.
    pub fn from_occt_session(part_id: impl Into<String>, session: OcctPartSession) -> Self {
        Self {
            part_id: part_id.into(),
            preset: None,
            inner: WorkspaceBackend::Occt {
                session: Box::new(session),
            },
            tess_lin_deflection_mm: DEFAULT_CAD_TESS_LIN_DEFLECTION_MM,
            tess_ang_deflection_rad: DEFAULT_CAD_TESS_ANG_DEFLECTION_RAD,
        }
    }

    /// Upgrades a pure-Rust `PartSession` into a live OCCT-backed single-truth `CadWorkspace`.
    pub fn from_part_session(
        part_id: impl Into<String>,
        session: &PartSession,
    ) -> Result<Self, String> {
        let occt_session =
            OcctPartSession::from_part_session(session).map_err(|e| e.to_string())?;
        Ok(Self::from_occt_session(part_id, occt_session))
    }

    /// Builds a single-truth `CadWorkspace` deterministically from `CadStudioState` parameters
    /// using [`active_cad_backend()`]: OCCT when the native bridge loads, or the pure-Rust backend
    /// when OCCT cannot load.
    ///
    /// Never silently clamps dimensions or fillet/chamfer radii: builds the exact values shown in
    /// `cad` or returns a clear error if those values cannot be built.
    pub fn from_cad_studio_state(cad: &CadStudioState) -> Result<Self, String> {
        Self::from_cad_studio_state_with_backend(cad, active_cad_backend())
    }

    /// Builds a single-truth `CadWorkspace` from `CadStudioState` using an explicit [`CadBackend`].
    pub fn from_cad_studio_state_with_backend(
        cad: &CadStudioState,
        backend: CadBackend,
    ) -> Result<Self, String> {
        let preset = CadPreset::from_index(cad.solid_kind_idx);
        let part_id = preset.name().to_string();
        let (dims_mm, fillet_r_mm) = validate_studio_dims_and_fillet(cad)?;

        match backend {
            CadBackend::Occt => {
                let cfg = ParametricConfig::default_config().map_err(|e| e.to_string())?;
                let session = match preset {
                    CadPreset::FilletedBracket => {
                        build_legacy_filleted_bracket_session(dims_mm, fillet_r_mm, cfg)?
                    }
                    CadPreset::FlangedPlate => {
                        build_legacy_flanged_plate_session(dims_mm, fillet_r_mm, cfg)?
                    }
                    CadPreset::ChamferedBlock => {
                        build_chamfered_block_session(dims_mm, fillet_r_mm, cfg)?
                    }
                    CadPreset::FlangedBracketBrep => {
                        build_brep_flanged_bracket_session(dims_mm, fillet_r_mm, cfg)?
                    }
                    CadPreset::BossFlangedPlate => {
                        build_brep_boss_flanged_plate_session(dims_mm, fillet_r_mm, cfg)?
                    }
                };
                Ok(Self {
                    part_id,
                    preset: Some(preset),
                    inner: WorkspaceBackend::Occt {
                        session: Box::new(session),
                    },
                    tess_lin_deflection_mm: DEFAULT_CAD_TESS_LIN_DEFLECTION_MM,
                    tess_ang_deflection_rad: DEFAULT_CAD_TESS_ANG_DEFLECTION_RAD,
                })
            }
            CadBackend::PureRust => {
                let pr = build_pure_rust_workspace(preset, dims_mm, fillet_r_mm)?;
                Ok(Self {
                    part_id,
                    preset: Some(preset),
                    inner: WorkspaceBackend::PureRust(Box::new(pr)),
                    tess_lin_deflection_mm: DEFAULT_CAD_TESS_LIN_DEFLECTION_MM,
                    tess_ang_deflection_rad: DEFAULT_CAD_TESS_ANG_DEFLECTION_RAD,
                })
            }
        }
    }

    pub fn part_id(&self) -> &str {
        &self.part_id
    }

    pub fn backend(&self) -> CadBackend {
        match &self.inner {
            WorkspaceBackend::Occt { .. } => CadBackend::Occt,
            WorkspaceBackend::PureRust(_) => CadBackend::PureRust,
        }
    }

    pub fn preset(&self) -> Option<CadPreset> {
        self.preset
    }

    pub fn occt_session(&self) -> Option<&OcctPartSession> {
        match &self.inner {
            WorkspaceBackend::Occt { session } => Some(session.as_ref()),
            WorkspaceBackend::PureRust(_) => None,
        }
    }

    pub fn occt_session_mut(&mut self) -> Option<&mut OcctPartSession> {
        match &mut self.inner {
            WorkspaceBackend::Occt { session } => Some(session.as_mut()),
            WorkspaceBackend::PureRust(_) => None,
        }
    }

    pub fn pure_rust_solid(&self) -> Option<&Solid> {
        match &self.inner {
            WorkspaceBackend::Occt { .. } => None,
            WorkspaceBackend::PureRust(pr) => Some(&pr.solid),
        }
    }

    pub fn revision(&self) -> u64 {
        match &self.inner {
            WorkspaceBackend::Occt { session } => session.revision(),
            WorkspaceBackend::PureRust(pr) => pr.revision,
        }
    }

    /// Resolves [`CamPlanMode::Auto`] into a concrete CAM strategy for this workspace.
    pub fn resolve_cam_mode(&self, mode: CamPlanMode) -> Result<CamPlanMode, String> {
        match mode {
            CamPlanMode::FixedContourPocket => Ok(CamPlanMode::FixedContourPocket),
            CamPlanMode::BrepDerived => match &self.inner {
                WorkspaceBackend::Occt { .. } => Ok(CamPlanMode::BrepDerived),
                WorkspaceBackend::PureRust(_) => Err(
                    "B-rep-derived CAM requires the native OCCT backend; use CamPlanMode::FixedContourPocket in pure-Rust mode"
                        .into(),
                ),
            },
            CamPlanMode::Auto => match &self.inner {
                WorkspaceBackend::PureRust(_) => Ok(CamPlanMode::FixedContourPocket),
                WorkspaceBackend::Occt { .. } => match self.preset {
                    Some(p) if !p.is_brep_feature_preset() => Ok(CamPlanMode::FixedContourPocket),
                    _ => Ok(CamPlanMode::BrepDerived),
                },
            },
        }
    }

    /// Configures the tessellation deflections used for both VisBuffer and STL outputs in OCCT mode.
    pub fn set_tessellation_deflection(
        &mut self,
        lin_deflection_mm: f64,
        ang_deflection_rad: f64,
    ) -> Result<(), String> {
        if !lin_deflection_mm.is_finite() || lin_deflection_mm <= 0.0 {
            return Err(format!("invalid lin_deflection_mm: {lin_deflection_mm}"));
        }
        if !ang_deflection_rad.is_finite() || ang_deflection_rad <= 0.0 {
            return Err(format!("invalid ang_deflection_rad: {ang_deflection_rad}"));
        }
        self.tess_lin_deflection_mm = lin_deflection_mm;
        self.tess_ang_deflection_rad = ang_deflection_rad;
        Ok(())
    }

    /// Edits one driving dimension on the parametric feature tree and regenerates the live `OcctShape`.
    pub fn edit_dimension(
        &mut self,
        feature: FeatureId,
        name: &str,
        value_mm: f64,
    ) -> Result<(), String> {
        match &mut self.inner {
            WorkspaceBackend::Occt { session } => {
                session
                    .edit_dimension(feature, name, value_mm)
                    .map_err(|e| {
                        format!("parametric edit_dimension({feature:?}, {name}) failed: {e}")
                    })?;
                Ok(())
            }
            WorkspaceBackend::PureRust(_) => {
                Err("parametric feature-tree edit_dimension requires the OCCT backend".into())
            }
        }
    }

    /// Returns the single live regenerated `OcctShape` when backed by OCCT.
    pub fn shape(&self) -> Result<&OcctShape, String> {
        match &self.inner {
            WorkspaceBackend::Occt { session } => session.final_shape().ok_or_else(|| {
                format!(
                    "CAD workspace `{}` has no regenerated OCCT solid",
                    self.part_id
                )
            }),
            WorkspaceBackend::PureRust(_) => Err(format!(
                "CAD workspace `{}` is running in PureRust mode (no OCCT shape)",
                self.part_id
            )),
        }
    }

    pub fn mass_properties(&self) -> Result<OcctMassProps, String> {
        match &self.inner {
            WorkspaceBackend::Occt { .. } => self
                .shape()?
                .mass_properties()
                .map_err(|e| format!("OCCT mass_properties failed: {e}")),
            WorkspaceBackend::PureRust(pr) => Ok(pr.mass_props),
        }
    }

    pub fn counts(&self) -> Result<OcctShapeCounts, String> {
        match &self.inner {
            WorkspaceBackend::Occt { .. } => self
                .shape()?
                .counts()
                .map_err(|e| format!("OCCT counts failed: {e}")),
            WorkspaceBackend::PureRust(pr) => Ok(pr.counts),
        }
    }

    /// Returns adaptive B-rep CAM options appropriate for this workspace's bounding-box height.
    pub fn recommended_cam_options(&self) -> Result<BrepCamOptions, String> {
        let mass = self.mass_properties()?;
        Ok(recommended_cam_options_from_mass(&mass))
    }

    /// Tessellates the live `OcctShape` once in `mm`/Z-up (OCCT backend only).
    pub fn tessellate(&self) -> Result<OcctTessellation, String> {
        match &self.inner {
            WorkspaceBackend::Occt { session } => session
                .tessellate(self.tess_lin_deflection_mm, self.tess_ang_deflection_rad)
                .map_err(|e| format!("OCCT tessellation failed: {e}")),
            WorkspaceBackend::PureRust(_) => {
                Err("OcctTessellation is only available on the OCCT backend".into())
            }
        }
    }

    /// Output 1: Builds the GPU VisBuffer `SourceMesh` (`m`, Y-up, centered).
    pub fn build_visbuffer_mesh(&self) -> Result<SourceMesh, String> {
        match &self.inner {
            WorkspaceBackend::Occt { .. } => {
                let mass = self.mass_properties()?;
                let tess = self.tessellate()?;
                occt_tessellation_to_visbuffer_mesh(&tess, mass.bbox_min, mass.bbox_max)
            }
            WorkspaceBackend::PureRust(pr) => Ok(pr.mesh.clone()),
        }
    }

    /// Output 2: Exports binary STL using the default [`StlCoordFrame::MetersYUp`] frame
    /// (preserving pre-GAP-09 metres, Y-up STL output).
    pub fn export_stl(&self) -> Result<CadStlArtifact, String> {
        self.export_stl_with_options(StlExportOptions::default())
    }

    /// Output 2 (explicit frame): Exports binary STL in either [`StlCoordFrame::MetersYUp`] or
    /// [`StlCoordFrame::MillimetersZUp`].
    pub fn export_stl_with_options(
        &self,
        opts: StlExportOptions,
    ) -> Result<CadStlArtifact, String> {
        match &self.inner {
            WorkspaceBackend::Occt { .. } => {
                let mass = self.mass_properties()?;
                let tess = self.tessellate()?;
                let vis_mesh =
                    occt_tessellation_to_visbuffer_mesh(&tess, mass.bbox_min, mass.bbox_max)?;
                build_occt_stl_artifact(&self.part_id, &tess, &vis_mesh, opts)
            }
            WorkspaceBackend::PureRust(pr) => {
                build_pure_rust_stl_artifact(&self.part_id, &pr.brep_mesh, &pr.mesh, opts)
            }
        }
    }

    /// Output 3: Exports STEP AP214 directly from the workspace solid (`mm`/Z-up).
    pub fn export_step_ap214(&self) -> Result<CadStepArtifact, String> {
        match &self.inner {
            WorkspaceBackend::Occt { .. } => {
                let shape = self.shape()?;
                let counts = shape
                    .counts()
                    .map_err(|e| format!("OCCT counts failed: {e}"))?;
                let mass_props = shape
                    .mass_properties()
                    .map_err(|e| format!("OCCT mass_properties failed: {e}"))?;
                let step_bytes = shape
                    .to_step_bytes(StepWriteSchema::Ap214Is, StepWriteUnit::Mm)
                    .map_err(|e| format!("OCCT STEP AP214 export failed: {e}"))?;
                let step_text = String::from_utf8(step_bytes.clone())
                    .map_err(|e| format!("STEP AP214 bytes are not valid UTF-8: {e}"))?;
                Ok(CadStepArtifact {
                    part_id: self.part_id.clone(),
                    step_bytes,
                    step_text,
                    counts,
                    mass_props,
                })
            }
            WorkspaceBackend::PureRust(pr) => {
                let cfg = default_brep_config()?;
                let step_text = export_step_solid(&pr.solid, &cfg)
                    .map_err(|e| format!("brep-kernel STEP export: {e}"))?;
                let step_bytes = step_text.as_bytes().to_vec();
                Ok(CadStepArtifact {
                    part_id: self.part_id.clone(),
                    step_bytes,
                    step_text,
                    counts: pr.counts,
                    mass_props: pr.mass_props,
                })
            }
        }
    }

    /// Output 4: Projects the workspace solid into an orthographic `DrawingSheet` + DXF R12 text.
    pub fn export_dxf_r12(
        &self,
        views: &[ViewKind],
        options: &OcctProjectionOptions,
    ) -> Result<CadDxfArtifact, String> {
        match &self.inner {
            WorkspaceBackend::Occt { .. } => {
                let shape = self.shape()?;
                let (sheet, dxf_text) =
                    generate_occt_drawing_dxf(shape, views, &self.part_id, options)
                        .map_err(|e| format!("OCCT DXF R12 drawing projection failed: {e}"))?;
                Ok(CadDxfArtifact {
                    part_id: self.part_id.clone(),
                    sheet,
                    dxf_text,
                })
            }
            WorkspaceBackend::PureRust(pr) => {
                let part_id = PartId(1);
                let part = RigidPart {
                    id: part_id,
                    name: self.part_id.clone(),
                    grounded: true,
                    initial_pose: Se3::identity(),
                    shape: PartShape::BrepMesh(pr.brep_mesh.clone()),
                };
                let mut poses = BTreeMap::new();
                poses.insert(part_id, Se3::identity());
                let solved = SolvedAssembly {
                    parts: vec![part],
                    poses,
                    residual_inf: 0.0,
                    residual_l2: 0.0,
                    iterations: 0,
                    equation_count: 0,
                    moving_dof_count: 0,
                };
                let sheet = generate_orthographic_drawing(&solved, views, &self.part_id)
                    .map_err(|e| format!("pure-Rust DXF projection failed: {e}"))?;
                let dxf_text = export_dxf_r12(&sheet)
                    .map_err(|e| format!("pure-Rust DXF R12 export failed: {e}"))?;
                Ok(CadDxfArtifact {
                    part_id: self.part_id.clone(),
                    sheet,
                    dxf_text,
                })
            }
        }
    }

    /// Output 5: Generates and backplot-verifies RS-274 CAM G-code using [`CamPlanMode::Auto`]
    /// (pre-GAP-09 fixed contour+pocket for legacy presets; B-rep-derived for new B-rep presets
    /// or custom OCCT sessions).
    pub fn export_cam_gcode(&self, opts: &BrepCamOptions) -> Result<CadCamArtifact, String> {
        self.export_cam_gcode_with_mode(opts, CamPlanMode::Auto)
    }

    /// Output 5 (explicit CAM plan mode): Generates and backplot-verifies RS-274 CAM G-code using
    /// either [`CamPlanMode::FixedContourPocket`] or [`CamPlanMode::BrepDerived`].
    pub fn export_cam_gcode_with_mode(
        &self,
        opts: &BrepCamOptions,
        mode: CamPlanMode,
    ) -> Result<CadCamArtifact, String> {
        let resolved = self.resolve_cam_mode(mode)?;
        match resolved {
            CamPlanMode::BrepDerived => {
                let shape = self.shape()?;
                let plan = extract_cam_plan_from_occt(shape, opts)
                    .map_err(|e| format!("OCCT B-rep CAM planning failed: {e}"))?;
                let stock_w = plan.stock.max_x - plan.stock.min_x;
                let stock_h = plan.stock.max_y - plan.stock.min_y;
                let cell_mm = ((stock_w * stock_h) / 160_000.0).sqrt().clamp(0.35, 1.0);
                let backplot = simulate_and_verify_gcode_against_occt(
                    &plan.gcode,
                    shape,
                    &plan.stock,
                    &plan.tool,
                    &BackplotConfig {
                        cell_mm,
                        gouge_tol_mm: 0.05,
                    },
                )
                .map_err(|e| format!("OCCT B-rep CAM backplot failed: {e}"))?;
                if backplot.gouge_count > 0 || backplot.rapid_crash_count > 0 {
                    return Err(format!(
                        "CAM backplot failed verification: gouges={}, rapid_crashes={}",
                        backplot.gouge_count, backplot.rapid_crash_count
                    ));
                }
                if backplot.removed_volume_mm3 <= 0.0 {
                    return Err("CAM backplot removed zero material".into());
                }
                Ok(CadCamArtifact {
                    part_id: self.part_id.clone(),
                    mode: CamPlanMode::BrepDerived,
                    plan,
                    backplot,
                })
            }
            CamPlanMode::FixedContourPocket | CamPlanMode::Auto => {
                let mass = self.mass_properties()?;
                let dims_mm = [
                    mass.bbox_max[0] - mass.bbox_min[0],
                    mass.bbox_max[1] - mass.bbox_min[1],
                    mass.bbox_max[2] - mass.bbox_min[2],
                ];
                let (plan, backplot) = generate_fixed_contour_pocket_cam(dims_mm, mass)?;
                Ok(CadCamArtifact {
                    part_id: self.part_id.clone(),
                    mode: CamPlanMode::FixedContourPocket,
                    plan,
                    backplot,
                })
            }
        }
    }

    /// Generates all five synchronized CAD Studio deliverables from ONE `CadWorkspace`, using the
    /// default [`StlExportOptions::meters_yup()`] and [`CamPlanMode::Auto`].
    pub fn generate_all_deliverables(
        &self,
        views: &[ViewKind],
        dxf_opts: &OcctProjectionOptions,
        cam_opts: &BrepCamOptions,
    ) -> Result<CadAllDeliverables, String> {
        self.generate_all_deliverables_with_options(
            views,
            dxf_opts,
            cam_opts,
            StlExportOptions::default(),
            CamPlanMode::Auto,
        )
    }

    /// Generates all five synchronized CAD Studio deliverables with explicit STL coordinate frame
    /// and CAM plan strategy options.
    pub fn generate_all_deliverables_with_options(
        &self,
        views: &[ViewKind],
        dxf_opts: &OcctProjectionOptions,
        cam_opts: &BrepCamOptions,
        stl_opts: StlExportOptions,
        cam_mode: CamPlanMode,
    ) -> Result<CadAllDeliverables, String> {
        let mass_props = self.mass_properties()?;
        let counts = self.counts()?;
        let (visbuffer_mesh, stl) = match &self.inner {
            WorkspaceBackend::Occt { .. } => {
                let tess = self.tessellate()?;
                let vis = occt_tessellation_to_visbuffer_mesh(
                    &tess,
                    mass_props.bbox_min,
                    mass_props.bbox_max,
                )?;
                let stl = build_occt_stl_artifact(&self.part_id, &tess, &vis, stl_opts)?;
                (vis, stl)
            }
            WorkspaceBackend::PureRust(pr) => {
                let vis = pr.mesh.clone();
                let stl =
                    build_pure_rust_stl_artifact(&self.part_id, &pr.brep_mesh, &pr.mesh, stl_opts)?;
                (vis, stl)
            }
        };
        let step = self.export_step_ap214()?;
        let dxf = self.export_dxf_r12(views, dxf_opts)?;
        let cam = self.export_cam_gcode_with_mode(cam_opts, cam_mode)?;
        Ok(CadAllDeliverables {
            part_id: self.part_id.clone(),
            revision: self.revision(),
            mass_props,
            counts,
            visbuffer_mesh,
            stl,
            step,
            dxf,
            cam,
        })
    }

    /// Publishes STEP AP214, STL, DXF R12, and CAM G-code from `deliverables` into `LiveDocument`.
    pub fn publish_deliverables(
        &self,
        deliverables: &CadAllDeliverables,
        doc: &mut LiveDocument,
        material: MaterialSpec,
    ) -> Result<(), String> {
        let dims_mm = [
            (deliverables.mass_props.bbox_max[0] - deliverables.mass_props.bbox_min[0]).max(1e-3),
            (deliverables.mass_props.bbox_max[1] - deliverables.mass_props.bbox_min[1]).max(1e-3),
            (deliverables.mass_props.bbox_max[2] - deliverables.mass_props.bbox_min[2]).max(1e-3),
        ];
        let geometry = match &self.inner {
            WorkspaceBackend::PureRust(pr) => pr.geometry,
            WorkspaceBackend::Occt { .. } => {
                if deliverables.counts.faces == 6
                    && deliverables.counts.edges == 12
                    && deliverables.counts.vertices == 8
                {
                    PartGeometry::RectangularBox
                } else {
                    PartGeometry::UnsupportedBrep
                }
            }
        };
        let vol_m3 = LengthUnit::Millimeters
            .convert_volume(LengthUnit::Meters, deliverables.mass_props.volume_mm3);

        let part_id = &deliverables.part_id;
        let step_uri = format!("cad://exports/{part_id}.step");
        if let Some(previous) = doc.db.get_by_uri(&step_uri)
            && (previous.metadata.get("part") != Some(part_id)
                || !doc
                    .get_part(part_id)
                    .is_some_and(|p| doc.db.dependencies(previous.id) == [p.asset_id]))
        {
            return Err("STEP export URI already belongs to another source".into());
        }

        let rec = doc
            .publish_brep(
                part_id,
                dims_mm,
                material,
                (
                    deliverables.stl.vertex_count,
                    deliverables.stl.triangle_count,
                ),
                geometry,
                &deliverables.step.step_bytes,
            )
            .map_err(|e| e.to_string())?;

        let backend = self.backend();
        let mut step_meta = rec.source_metadata();
        step_meta.insert("origin".into(), "CornerMin".into());
        step_meta.insert("format".into(), "STEP-AP214".into());
        step_meta.insert("engine".into(), backend.step_engine_tag().into());
        step_meta.insert("part".into(), part_id.clone());
        step_meta.insert("unit".into(), "mm".into());
        step_meta.insert("up_axis".into(), "Z".into());
        step_meta.insert("step_faces".into(), deliverables.counts.faces.to_string());
        step_meta.insert("edges".into(), deliverables.counts.edges.to_string());
        step_meta.insert("verts".into(), deliverables.counts.vertices.to_string());
        step_meta.insert("tris".into(), deliverables.stl.triangle_count.to_string());
        step_meta.insert("volume_m3".into(), format!("{vol_m3:.9}"));
        let step_id = doc.db.upsert(
            &step_uri,
            AssetKind::Generic,
            deliverables.step.step_bytes.clone(),
            step_meta,
        );
        doc.db
            .add_dependency(step_id, rec.asset_id)
            .map_err(|e| e.to_string())?;

        let stl_uri = format!("cad://mfg/{part_id}.stl");
        let mut stl_meta = BTreeMap::new();
        stl_meta.insert("format".into(), "binary_stl".into());
        stl_meta.insert("engine".into(), backend.stl_engine_tag().into());
        stl_meta.insert("part".into(), part_id.clone());
        stl_meta.insert(
            "unit".into(),
            deliverables.stl.coord_frame.unit_tag().into(),
        );
        stl_meta.insert(
            "up_axis".into(),
            deliverables.stl.coord_frame.up_axis_tag().into(),
        );
        stl_meta.insert("tris".into(), deliverables.stl.triangle_count.to_string());
        stl_meta.insert(
            "signed_volume_mm3".into(),
            format!("{:.6}", deliverables.stl.signed_volume_mm3),
        );
        let stl_id = doc.db.upsert(
            &stl_uri,
            AssetKind::Generic,
            deliverables.stl.stl_bytes.clone(),
            stl_meta,
        );
        doc.db
            .add_dependency(stl_id, rec.asset_id)
            .map_err(|e| e.to_string())?;

        let dxf_uri = format!("cad://drawings/{part_id}.dxf");
        let mut dxf_meta = BTreeMap::new();
        dxf_meta.insert("format".into(), "DXF-R12".into());
        dxf_meta.insert("engine".into(), "assemblies-drawings".into());
        dxf_meta.insert("part".into(), part_id.clone());
        dxf_meta.insert("unit".into(), "mm".into());
        dxf_meta.insert(
            "views".into(),
            deliverables.dxf.sheet.views.len().to_string(),
        );
        let dxf_id = doc.db.upsert(
            &dxf_uri,
            AssetKind::Generic,
            deliverables.dxf.dxf_text.as_bytes().to_vec(),
            dxf_meta,
        );
        doc.db
            .add_dependency(dxf_id, rec.asset_id)
            .map_err(|e| e.to_string())?;

        let nc_uri = format!("cad://cam/{part_id}.nc");
        let mut nc_meta = BTreeMap::new();
        nc_meta.insert("format".into(), "RS274-GCODE".into());
        nc_meta.insert("engine".into(), deliverables.cam.mode.engine_tag().into());
        nc_meta.insert("part".into(), part_id.clone());
        nc_meta.insert("unit".into(), "mm".into());
        nc_meta.insert(
            "cut_moves".into(),
            deliverables.cam.backplot.cut_move_count.to_string(),
        );
        nc_meta.insert(
            "rapid_moves".into(),
            deliverables.cam.backplot.rapid_move_count.to_string(),
        );
        nc_meta.insert(
            "gouge_count".into(),
            deliverables.cam.backplot.gouge_count.to_string(),
        );
        nc_meta.insert(
            "rapid_crash_count".into(),
            deliverables.cam.backplot.rapid_crash_count.to_string(),
        );
        nc_meta.insert(
            "removed_volume_mm3".into(),
            format!("{:.3}", deliverables.cam.backplot.removed_volume_mm3),
        );
        let nc_id = doc.db.upsert(
            &nc_uri,
            AssetKind::Generic,
            deliverables.cam.plan.gcode.as_bytes().to_vec(),
            nc_meta,
        );
        doc.db
            .add_dependency(nc_id, rec.asset_id)
            .map_err(|e| e.to_string())?;

        Ok(())
    }
}

/// Returns adaptive CAM options appropriate for the part height so large studio presets stay fast
/// while maintaining full B-rep feature machining (`FaceMill` + `Drill` + `Pocket2D` + `Contour2D`).
pub fn recommended_cam_options_for_shape(shape: &OcctShape) -> Result<BrepCamOptions, String> {
    let mass = shape
        .mass_properties()
        .map_err(|e| format!("OCCT mass_properties failed: {e}"))?;
    Ok(recommended_cam_options_from_mass(&mass))
}

fn recommended_cam_options_from_mass(mass: &OcctMassProps) -> BrepCamOptions {
    let dz = (mass.bbox_max[2] - mass.bbox_min[2]).max(1.0);
    let mut opts = BrepCamOptions::default();
    if dz > 40.0 {
        opts.stepdown_mm = (dz * 0.25).clamp(2.5, 25.0);
    }
    opts
}

/// Converts an `OcctTessellation` (`mm`, Z-up) into a GPU VisBuffer `SourceMesh` (`m`, Y-up, centered).
pub fn occt_tessellation_to_visbuffer_mesh(
    tess: &OcctTessellation,
    bbox_min_mm: [f64; 3],
    bbox_max_mm: [f64; 3],
) -> Result<SourceMesh, String> {
    if tess.vertices.is_empty() || tess.triangles.is_empty() {
        return Err("OCCT tessellation is empty".into());
    }
    let center_mm = [
        0.5 * (bbox_min_mm[0] + bbox_max_mm[0]),
        0.5 * (bbox_min_mm[1] + bbox_max_mm[1]),
        0.5 * (bbox_min_mm[2] + bbox_max_mm[2]),
    ];
    let scale = LengthUnit::Millimeters.scale_to(LengthUnit::Meters);

    let mut positions = Vec::with_capacity(tess.vertices.len());
    for v in &tess.vertices {
        let rel = [
            (v.x - center_mm[0]) * scale,
            (v.y - center_mm[1]) * scale,
            (v.z - center_mm[2]) * scale,
        ];
        let yup = UpAxis::ZUp.convert_point(UpAxis::YUp, rel);
        positions.push([yup[0] as f32, yup[1] as f32, yup[2] as f32]);
    }

    let mut normals = Vec::with_capacity(tess.vertices.len());
    for i in 0..tess.vertices.len() {
        let n = tess
            .normals
            .get(i)
            .map(|nv| UpAxis::ZUp.convert_point(UpAxis::YUp, [nv.x, nv.y, nv.z]))
            .unwrap_or([0.0, 1.0, 0.0]);
        let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
        if len > 1e-12 && len.is_finite() {
            normals.push([
                (n[0] / len) as f32,
                (n[1] / len) as f32,
                (n[2] / len) as f32,
            ]);
        } else {
            normals.push([0.0, 1.0, 0.0]);
        }
    }

    let colors = vec![[0.72_f32, 0.76, 0.82]; tess.vertices.len()];

    let mut indices = Vec::with_capacity(tess.triangles.len());
    for &[a, b, c] in &tess.triangles {
        let ia = u32::try_from(a).map_err(|_| "vertex index exceeds u32".to_string())?;
        let ib = u32::try_from(b).map_err(|_| "vertex index exceeds u32".to_string())?;
        let ic = u32::try_from(c).map_err(|_| "vertex index exceeds u32".to_string())?;
        indices.push([ia, ib, ic]);
    }

    Ok(SourceMesh {
        positions,
        normals,
        colors,
        indices,
        is_foliage: false,
    })
}

fn brep_mesh_to_visbuffer_mesh(
    brep_mesh: &BrepMeshData,
    bbox_min_mm: [f64; 3],
    bbox_max_mm: [f64; 3],
) -> Result<SourceMesh, String> {
    if brep_mesh.vertices.is_empty() || brep_mesh.triangles.is_empty() {
        return Err("pure-Rust B-rep tessellation is empty".into());
    }
    let center_mm = [
        0.5 * (bbox_min_mm[0] + bbox_max_mm[0]),
        0.5 * (bbox_min_mm[1] + bbox_max_mm[1]),
        0.5 * (bbox_min_mm[2] + bbox_max_mm[2]),
    ];
    let scale = LengthUnit::Millimeters.scale_to(LengthUnit::Meters);

    let mut positions = Vec::with_capacity(brep_mesh.vertices.len());
    for v in &brep_mesh.vertices {
        let rel = [
            (v[0] - center_mm[0]) * scale,
            (v[1] - center_mm[1]) * scale,
            (v[2] - center_mm[2]) * scale,
        ];
        let yup = UpAxis::ZUp.convert_point(UpAxis::YUp, rel);
        positions.push([yup[0] as f32, yup[1] as f32, yup[2] as f32]);
    }

    let mut accum = vec![[0.0_f64; 3]; positions.len()];
    for &[ia, ib, ic] in &brep_mesh.triangles {
        let a = positions[ia as usize];
        let b = positions[ib as usize];
        let c = positions[ic as usize];
        let u = [
            f64::from(b[0] - a[0]),
            f64::from(b[1] - a[1]),
            f64::from(b[2] - a[2]),
        ];
        let v = [
            f64::from(c[0] - a[0]),
            f64::from(c[1] - a[1]),
            f64::from(c[2] - a[2]),
        ];
        let n = [
            u[1] * v[2] - u[2] * v[1],
            u[2] * v[0] - u[0] * v[2],
            u[0] * v[1] - u[1] * v[0],
        ];
        for idx in [ia as usize, ib as usize, ic as usize] {
            accum[idx][0] += n[0];
            accum[idx][1] += n[1];
            accum[idx][2] += n[2];
        }
    }

    let normals = accum
        .into_iter()
        .map(|n| {
            let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
            if len > 1e-12 && len.is_finite() {
                [
                    (n[0] / len) as f32,
                    (n[1] / len) as f32,
                    (n[2] / len) as f32,
                ]
            } else {
                [0.0, 1.0, 0.0]
            }
        })
        .collect();

    let colors = vec![[0.72_f32, 0.76, 0.82]; positions.len()];

    Ok(SourceMesh {
        positions,
        normals,
        colors,
        indices: brep_mesh.triangles.clone(),
        is_foliage: false,
    })
}

fn build_occt_stl_artifact(
    part_id: &str,
    tess: &OcctTessellation,
    vis_mesh: &SourceMesh,
    opts: StlExportOptions,
) -> Result<CadStlArtifact, String> {
    let signed_volume_mm3 = tess.signed_volume_mm3();
    let stl_bytes = match opts.coord_frame {
        StlCoordFrame::MetersYUp => {
            export_binary_stl_bytes(part_id, &vis_mesh.positions, &vis_mesh.indices)?
        }
        StlCoordFrame::MillimetersZUp => tess.to_binary_stl(),
    };
    Ok(CadStlArtifact {
        part_id: part_id.to_string(),
        stl_bytes,
        triangle_count: tess.triangles.len(),
        vertex_count: tess.vertices.len(),
        signed_volume_mm3,
        coord_frame: opts.coord_frame,
    })
}

fn build_pure_rust_stl_artifact(
    part_id: &str,
    brep_mesh: &BrepMeshData,
    vis_mesh: &SourceMesh,
    opts: StlExportOptions,
) -> Result<CadStlArtifact, String> {
    let signed_volume_mm3 = LengthUnit::Meters.convert_volume(
        LengthUnit::Millimeters,
        source_mesh_signed_volume_m3(vis_mesh),
    );
    let stl_bytes = match opts.coord_frame {
        StlCoordFrame::MetersYUp => {
            export_binary_stl_bytes(part_id, &vis_mesh.positions, &vis_mesh.indices)?
        }
        StlCoordFrame::MillimetersZUp => {
            let verts_f32: Vec<[f32; 3]> = brep_mesh
                .vertices
                .iter()
                .map(|v| [v[0] as f32, v[1] as f32, v[2] as f32])
                .collect();
            export_binary_stl_bytes(part_id, &verts_f32, &brep_mesh.triangles)?
        }
    };
    Ok(CadStlArtifact {
        part_id: part_id.to_string(),
        stl_bytes,
        triangle_count: brep_mesh.triangles.len(),
        vertex_count: brep_mesh.vertices.len(),
        signed_volume_mm3,
        coord_frame: opts.coord_frame,
    })
}

/// Computes the signed enclosed volume (`m^3`) of a VisBuffer `SourceMesh` using double precision.
pub fn source_mesh_signed_volume_m3(mesh: &SourceMesh) -> f64 {
    let mut vol6 = 0.0_f64;
    for &[ia, ib, ic] in &mesh.indices {
        let a = mesh.positions[ia as usize];
        let b = mesh.positions[ib as usize];
        let c = mesh.positions[ic as usize];
        let ax = f64::from(a[0]);
        let ay = f64::from(a[1]);
        let az = f64::from(a[2]);
        let bx = f64::from(b[0]);
        let by = f64::from(b[1]);
        let bz = f64::from(b[2]);
        let cx = f64::from(c[0]);
        let cy = f64::from(c[1]);
        let cz = f64::from(c[2]);
        vol6 += ax * (by * cz - bz * cy) - ay * (bx * cz - bz * cx) + az * (bx * cy - by * cx);
    }
    vol6 / 6.0
}

/// Computes the axis-aligned bounding box (`min_m`, `max_m`) of a VisBuffer `SourceMesh`.
pub fn source_mesh_bounds_m(mesh: &SourceMesh) -> Result<([f64; 3], [f64; 3]), String> {
    if mesh.positions.is_empty() {
        return Err("SourceMesh has no vertices".into());
    }
    let mut min = [f64::INFINITY; 3];
    let mut max = [f64::NEG_INFINITY; 3];
    for p in &mesh.positions {
        for i in 0..3 {
            let v = f64::from(p[i]);
            min[i] = min[i].min(v);
            max[i] = max[i].max(v);
        }
    }
    Ok((min, max))
}

/// Parses a little-endian binary STL buffer and returns `(triangle_count, signed_volume, bbox_min, bbox_max)`
/// in the native units of the STL file (`m` for [`StlCoordFrame::MetersYUp`], `mm` for [`StlCoordFrame::MillimetersZUp`]).
pub fn parse_binary_stl_metrics(stl: &[u8]) -> Result<(usize, f64, [f64; 3], [f64; 3]), String> {
    if stl.len() < 84 {
        return Err(format!("binary STL too short ({} bytes)", stl.len()));
    }
    let tri_count = u32::from_le_bytes([stl[80], stl[81], stl[82], stl[83]]) as usize;
    let expected_len = 84usize
        .checked_add(tri_count.checked_mul(50).ok_or("STL size overflow")?)
        .ok_or("STL size overflow")?;
    if stl.len() != expected_len {
        return Err(format!(
            "binary STL length {} does not match header count {} (expected {})",
            stl.len(),
            tri_count,
            expected_len
        ));
    }
    if tri_count == 0 {
        return Err("binary STL has zero triangles".into());
    }

    let read_f32 = |offset: usize| -> f64 {
        f64::from(f32::from_le_bytes([
            stl[offset],
            stl[offset + 1],
            stl[offset + 2],
            stl[offset + 3],
        ]))
    };

    let mut min = [f64::INFINITY; 3];
    let mut max = [f64::NEG_INFINITY; 3];
    let mut vol6 = 0.0_f64;

    for i in 0..tri_count {
        let base = 84 + i * 50;
        let v0 = [
            read_f32(base + 12),
            read_f32(base + 16),
            read_f32(base + 20),
        ];
        let v1 = [
            read_f32(base + 24),
            read_f32(base + 28),
            read_f32(base + 32),
        ];
        let v2 = [
            read_f32(base + 36),
            read_f32(base + 40),
            read_f32(base + 44),
        ];
        for v in [v0, v1, v2] {
            for axis in 0..3 {
                min[axis] = min[axis].min(v[axis]);
                max[axis] = max[axis].max(v[axis]);
            }
        }
        vol6 += v0[0] * (v1[1] * v2[2] - v1[2] * v2[1]) - v0[1] * (v1[0] * v2[2] - v1[2] * v2[0])
            + v0[2] * (v1[0] * v2[1] - v1[1] * v2[0]);
    }

    Ok((tri_count, vol6 / 6.0, min, max))
}

fn validate_studio_dims_and_fillet(cad: &CadStudioState) -> Result<([f64; 3], f64), String> {
    let dims_mm = SpatialFrame::rigid_body()
        .convert_dimensions(SpatialFrame::cad_brep(), cad.dims_m.map(f64::from))
        .map_err(|e| e.to_string())?;
    let fillet_r_mm = LengthUnit::Millimeters.from_meters(f64::from(cad.fillet_r_m));
    if !fillet_r_mm.is_finite() || fillet_r_mm < 0.0 {
        return Err(format!("invalid fillet radius ({fillet_r_mm} mm)"));
    }
    let min_xy = dims_mm[0].min(dims_mm[1]);
    if fillet_r_mm > 0.0 && (fillet_r_mm <= 0.01 || fillet_r_mm >= 0.45 * min_xy) {
        return Err(format!(
            "unsupported fillet radius ({fillet_r_mm:.3} mm for part min XY {min_xy:.3} mm)"
        ));
    }
    Ok((dims_mm, fillet_r_mm))
}

fn build_pure_rust_workspace(
    preset: CadPreset,
    dims_mm: [f64; 3],
    fillet_r_mm: f64,
) -> Result<PureRustWorkspace, String> {
    let cfg = default_brep_config()?;
    let base_solid = Solid::box_mm(dims_mm[0], dims_mm[1], dims_mm[2], &cfg)
        .map_err(|e| format!("brep-kernel box_mm failed: {e}"))?;
    let (solid, geometry) = if fillet_r_mm == 0.0 {
        (base_solid, PartGeometry::RectangularBox)
    } else {
        let edge = base_solid
            .select_edge(&EdgePredicate::AxisAlignedThrough {
                axis: Axis::Z,
                coord_a: dims_mm[0],
                coord_b: dims_mm[1],
                tol: cfg.length_tol_mm,
            })
            .map_err(|e| e.to_string())?;
        let modified = match preset {
            CadPreset::ChamferedBlock => chamfer_edge(&base_solid, edge, fillet_r_mm, &cfg)
                .map_err(|e| format!("brep-kernel chamfer: {e}"))?,
            _ => fillet_edge(&base_solid, edge, fillet_r_mm, &cfg)
                .map_err(|e| format!("brep-kernel fillet: {e}"))?,
        };
        (modified, PartGeometry::UnsupportedBrep)
    };

    let mp = solid
        .mass_properties()
        .map_err(|e| format!("brep-kernel mass_properties failed: {e}"))?;
    let bounds = solid
        .bounds()
        .map_err(|e| format!("brep-kernel bounds failed: {e}"))?;
    let mass_props = OcctMassProps {
        volume_mm3: mp.volume_mm3,
        surface_area_mm2: mp.surface_area_mm2,
        bbox_min: bounds.min,
        bbox_max: bounds.max,
    };
    let counts = OcctShapeCounts {
        solids: 1,
        shells: 1,
        faces: solid.faces().len() as u32,
        edges: solid.edges().len() as u32,
        vertices: solid.vertices().len() as u32,
        is_closed_solid: true,
    };

    let brep_mesh = BrepMeshData::from_brep_solid(&solid)
        .map_err(|e| format!("pure-Rust BrepMeshData::from_brep_solid failed: {e}"))?;
    let mesh = brep_mesh_to_visbuffer_mesh(&brep_mesh, mass_props.bbox_min, mass_props.bbox_max)?;

    Ok(PureRustWorkspace {
        solid,
        brep_mesh,
        mesh,
        mass_props,
        counts,
        geometry,
        revision: 1,
    })
}

fn generate_fixed_contour_pocket_cam(
    dims_mm: [f64; 3],
    mass: OcctMassProps,
) -> Result<(BrepCamPlan, BackplotReport), String> {
    let dx_mm = dims_mm[0].max(20.0);
    let dy_mm = dims_mm[1].max(20.0);
    let dz_mm = dims_mm[2].max(10.0);
    let tool_diam_mm = 6.0_f64.min(dx_mm.min(dy_mm) * 0.25).max(1.0);
    let margin = (tool_diam_mm * 2.0).max(12.0);
    let stock_w = dx_mm + 2.0 * margin;
    let stock_h = dy_mm + 2.0 * margin;
    let cut_depth = (dz_mm * 0.2).clamp(2.0, 5.0);

    let stock = StockSpec::new(0.0, stock_w, 0.0, stock_h, 0.0, -dz_mm)
        .map_err(|e| format!("cam StockSpec: {e}"))?;
    let tool = ToolSpec::new(1, tool_diam_mm, (dz_mm + 5.0).max(20.0))
        .map_err(|e| format!("cam ToolSpec: {e}"))?;
    let params = CuttingParams {
        stepover_mm: (tool_diam_mm * 0.4).max(0.5),
        stepdown_mm: (cut_depth * 0.5).max(1.0),
        safe_z_mm: 5.0,
        feed_xy_mm_min: 600.0,
        feed_z_mm_min: 200.0,
        spindle_rpm: 12_000,
        lead_in_radius_mm: (tool_diam_mm * 0.15).max(0.25),
    };

    let outer_poly = Polygon2D::rect(margin, margin, margin + dx_mm, margin + dy_mm)
        .map_err(|e| format!("cam outer Polygon2D: {e}"))?;
    let mut ops = vec![Operation::Contour2D {
        profile: outer_poly.clone(),
        side: ContourSide::Outer,
        z_top: 0.0,
        z_bottom: -cut_depth,
    }];

    if dx_mm >= 6.0 * tool_diam_mm && dy_mm >= 6.0 * tool_diam_mm {
        let wall = (dx_mm.min(dy_mm) * 0.22).max(tool_diam_mm * 1.5);
        let pocket_poly = Polygon2D::rect(
            margin + wall,
            margin + wall,
            margin + dx_mm - wall,
            margin + dy_mm - wall,
        )
        .map_err(|e| format!("cam pocket Polygon2D: {e}"))?;
        let pocket_depth = (cut_depth * 0.75).max(1.0);
        ops.push(Operation::Pocket2D {
            boundary: pocket_poly,
            islands: Vec::new(),
            strategy: PocketStrategy::OffsetContour,
            z_top: 0.0,
            z_bottom: -pocket_depth,
        });
    }

    let toolpath = generate_toolpath(&stock, &tool, &params, &ops)
        .map_err(|e| format!("cam generate_toolpath: {e}"))?;
    let gcode =
        export_gcode_rs274(&toolpath).map_err(|e| format!("cam export_gcode_rs274: {e}"))?;

    let cell_mm = ((stock_w * stock_h) / 160_000.0).sqrt().max(0.5);
    let backplot = simulate_and_verify_gcode(
        &gcode,
        &stock,
        &tool,
        &ops,
        &BackplotConfig {
            cell_mm,
            gouge_tol_mm: 0.05,
        },
    )
    .map_err(|e| format!("cam simulate_and_verify_gcode: {e}"))?;
    if backplot.gouge_count > 0 || backplot.rapid_crash_count > 0 {
        return Err(format!(
            "CAM backplot failed verification: gouges={}, rapid_crashes={}",
            backplot.gouge_count, backplot.rapid_crash_count
        ));
    }
    if backplot.removed_volume_mm3 <= 0.0 {
        return Err("CAM backplot removed zero material".to_string());
    }

    let features = BrepCamFeatures {
        part_bbox_min: mass.bbox_min,
        part_bbox_max: mass.bbox_max,
        top_plane_z: mass.bbox_max[2],
        bottom_plane_z: mass.bbox_min[2],
        planar_steps: Vec::new(),
        drill_holes: Vec::new(),
        milled_bores: Vec::new(),
        outer_silhouette: outer_poly,
        boss_islands: Vec::new(),
        recessed_pockets: Vec::new(),
    };
    let plan = BrepCamPlan {
        features,
        stock,
        tool,
        params,
        ops,
        toolpath,
        gcode,
    };
    Ok((plan, backplot))
}

fn rect_sketch_node_on_plane(
    id: FeatureId,
    plane: SketchPlane,
    ox: f64,
    oy: f64,
    w: f64,
    d: f64,
) -> FeatureNode {
    FeatureNode {
        id,
        kind: FeatureKind::Sketch(SketchSpec {
            plane,
            points: vec![
                SketchPoint {
                    id: 0,
                    x: ox,
                    y: oy,
                },
                SketchPoint {
                    id: 1,
                    x: ox + w,
                    y: oy,
                },
                SketchPoint {
                    id: 2,
                    x: ox + w,
                    y: oy + d,
                },
                SketchPoint {
                    id: 3,
                    x: ox,
                    y: oy + d,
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
                    x: ox,
                    y: oy,
                },
                SketchConstraint::Horizontal { p1: 0, p2: 1 },
                SketchConstraint::NamedDimension {
                    name: "w".into(),
                    p1: 0,
                    p2: 1,
                    axis: DimensionAxis::X,
                    value_mm: w,
                },
                SketchConstraint::Vertical { p1: 1, p2: 2 },
                SketchConstraint::NamedDimension {
                    name: "d".into(),
                    p1: 1,
                    p2: 2,
                    axis: DimensionAxis::Y,
                    value_mm: d,
                },
                SketchConstraint::Horizontal { p1: 3, p2: 2 },
                SketchConstraint::Vertical { p1: 0, p2: 3 },
            ],
        }),
    }
}

fn rect_sketch_node(id: FeatureId, w: f64, d: f64) -> FeatureNode {
    rect_sketch_node_on_plane(id, SketchPlane::XY, 0.0, 0.0, w, d)
}

/// Legacy preset 0 (`filleted_bracket`): extruded L-bracket with exact dimensions & exact corner
/// fillets (matching pre-GAP-09 shape — no surprise cylindrical boss, bore, or mounting holes).
fn build_legacy_filleted_bracket_session(
    dims_mm: [f64; 3],
    fillet_r_mm: f64,
    cfg: ParametricConfig,
) -> Result<OcctPartSession, String> {
    let [w, d, h] = dims_mm;
    let tx = w * 0.36;
    let tz = h * 0.36;

    if fillet_r_mm > 0.0 && fillet_r_mm >= 0.49 * tx.min(tz) {
        return Err(format!(
            "filleted_bracket fillet radius {fillet_r_mm:.3} mm exceeds L-leg thickness limit ({:.3} mm)",
            0.49 * tx.min(tz)
        ));
    }

    // L-profile on SketchPlane::XZ (u = +X, v = +Z, normal = -Y); direction_sign = -1 extrudes along +Y.
    let l_sketch = FeatureNode {
        id: FeatureId(1),
        kind: FeatureKind::Sketch(SketchSpec {
            plane: SketchPlane::XZ,
            points: vec![
                SketchPoint {
                    id: 0,
                    x: 0.0,
                    y: 0.0,
                },
                SketchPoint {
                    id: 1,
                    x: w,
                    y: 0.0,
                },
                SketchPoint { id: 2, x: w, y: tz },
                SketchPoint {
                    id: 3,
                    x: tx,
                    y: tz,
                },
                SketchPoint { id: 4, x: tx, y: h },
                SketchPoint {
                    id: 5,
                    x: 0.0,
                    y: h,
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
                    end: 4,
                },
                SketchSegment {
                    id: 4,
                    start: 4,
                    end: 5,
                },
                SketchSegment {
                    id: 5,
                    start: 5,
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
                    name: "w".into(),
                    p1: 0,
                    p2: 1,
                    axis: DimensionAxis::X,
                    value_mm: w,
                },
                SketchConstraint::Vertical { p1: 1, p2: 2 },
                SketchConstraint::NamedDimension {
                    name: "tz".into(),
                    p1: 1,
                    p2: 2,
                    axis: DimensionAxis::Y,
                    value_mm: tz,
                },
                SketchConstraint::Horizontal { p1: 3, p2: 2 },
                SketchConstraint::DistanceX {
                    p1: 3,
                    p2: 2,
                    value_mm: w - tx,
                },
                SketchConstraint::Vertical { p1: 3, p2: 4 },
                SketchConstraint::DistanceY {
                    p1: 3,
                    p2: 4,
                    value_mm: h - tz,
                },
                SketchConstraint::Horizontal { p1: 5, p2: 4 },
                SketchConstraint::NamedDimension {
                    name: "tx".into(),
                    p1: 5,
                    p2: 4,
                    axis: DimensionAxis::X,
                    value_mm: tx,
                },
                SketchConstraint::Vertical { p1: 0, p2: 5 },
                SketchConstraint::NamedDimension {
                    name: "h".into(),
                    p1: 0,
                    p2: 5,
                    axis: DimensionAxis::Y,
                    value_mm: h,
                },
            ],
        }),
    };

    let mut session = OcctPartSession::new(cfg).map_err(|e| e.to_string())?;
    let mut cmds = vec![
        Command::AddFeature(l_sketch),
        Command::AddFeature(FeatureNode {
            id: FeatureId(2),
            kind: FeatureKind::Extrude(ExtrudeSpec {
                sketch: FeatureId(1),
                base_solid: None,
                attach_face: None,
                height_mm: d,
                height_dim_name: Some("d".into()),
                direction_sign: -1,
            }),
        }),
    ];

    if fillet_r_mm > 0.0 {
        cmds.push(Command::AddFeature(FeatureNode {
            id: FeatureId(3),
            kind: FeatureKind::FilletSet(FilletSetSpec {
                target_solid: FeatureId(2),
                selector: EdgeSelector::PrismSideEdges {
                    prism_feature: FeatureId(2),
                },
                radius_mm: fillet_r_mm,
                radius_dim_name: Some("fillet_r".into()),
            }),
        }));
    }

    for cmd in cmds {
        session.apply_command(cmd).map_err(|e| e.to_string())?;
    }
    Ok(session)
}

/// Legacy preset 1 (`flanged_plate`): stepped rectangular flange + centered rectangular raised pad
/// with exact dimensions & exact vertical corner fillets (matching pre-GAP-09 shape — no bore or holes).
fn build_legacy_flanged_plate_session(
    dims_mm: [f64; 3],
    fillet_r_mm: f64,
    cfg: ParametricConfig,
) -> Result<OcctPartSession, String> {
    let [w, d, h] = dims_mm;
    let flange_h = h * 0.36;
    let pad_h = h - flange_h;
    let pad_w = w * 0.54;
    let pad_d = d * 0.54;
    let pad_ox = 0.5 * (w - pad_w);
    let pad_oy = 0.5 * (d - pad_d);

    if fillet_r_mm > 0.0 && fillet_r_mm >= 0.49 * pad_w.min(pad_d) {
        return Err(format!(
            "flanged_plate fillet radius {fillet_r_mm:.3} mm exceeds raised pad width/depth limit ({:.3} mm)",
            0.49 * pad_w.min(pad_d)
        ));
    }

    let top_ref = SemanticRef::FaceByProvenance {
        owner_feature: FeatureId(2),
        role: TopoRole::CapEnd,
        local_id: 0,
    };

    let mut session = OcctPartSession::new(cfg).map_err(|e| e.to_string())?;
    let mut cmds = vec![
        Command::AddFeature(rect_sketch_node(FeatureId(1), w, d)),
        Command::AddFeature(FeatureNode {
            id: FeatureId(2),
            kind: FeatureKind::Extrude(ExtrudeSpec {
                sketch: FeatureId(1),
                base_solid: None,
                attach_face: None,
                height_mm: flange_h,
                height_dim_name: Some("flange_h".into()),
                direction_sign: 1,
            }),
        }),
        Command::AddFeature(rect_sketch_node_on_plane(
            FeatureId(3),
            SketchPlane::OnParentFace {
                parent: FeatureId(2),
                face: top_ref.clone(),
            },
            pad_ox,
            pad_oy,
            pad_w,
            pad_d,
        )),
        Command::AddFeature(FeatureNode {
            id: FeatureId(4),
            kind: FeatureKind::Extrude(ExtrudeSpec {
                sketch: FeatureId(3),
                base_solid: Some(FeatureId(2)),
                attach_face: Some(top_ref),
                height_mm: pad_h,
                height_dim_name: Some("pad_h".into()),
                direction_sign: 1,
            }),
        }),
    ];

    if fillet_r_mm > 0.0 {
        cmds.push(Command::AddFeature(FeatureNode {
            id: FeatureId(5),
            kind: FeatureKind::FilletSet(FilletSetSpec {
                target_solid: FeatureId(4),
                selector: EdgeSelector::PrismSideEdges {
                    prism_feature: FeatureId(2),
                },
                radius_mm: fillet_r_mm,
                radius_dim_name: Some("fillet_r".into()),
            }),
        }));
        cmds.push(Command::AddFeature(FeatureNode {
            id: FeatureId(6),
            kind: FeatureKind::FilletSet(FilletSetSpec {
                target_solid: FeatureId(5),
                selector: EdgeSelector::PrismSideEdges {
                    prism_feature: FeatureId(4),
                },
                radius_mm: fillet_r_mm,
                radius_dim_name: Some("pad_fillet_r".into()),
            }),
        }));
    }

    for cmd in cmds {
        session.apply_command(cmd).map_err(|e| e.to_string())?;
    }
    Ok(session)
}

/// Legacy preset 2 (`chamfered_block`): rectangular block with exact dimensions and planar
/// `FeatureKind::Chamfer` features on all 4 vertical side edges (NOT `FilletSet`).
fn build_chamfered_block_session(
    dims_mm: [f64; 3],
    chamfer_mm: f64,
    cfg: ParametricConfig,
) -> Result<OcctPartSession, String> {
    let [w, d, h] = dims_mm;
    let min_xy = w.min(d);
    if chamfer_mm > 0.0 && 2.0 * chamfer_mm >= min_xy {
        return Err(format!(
            "chamfered_block chamfer distance {chamfer_mm:.3} mm exceeds half min XY ({:.3} mm)",
            0.5 * min_xy
        ));
    }

    let mut session = OcctPartSession::new(cfg).map_err(|e| e.to_string())?;
    let mut cmds = vec![
        Command::AddFeature(rect_sketch_node(FeatureId(1), w, d)),
        Command::AddFeature(FeatureNode {
            id: FeatureId(2),
            kind: FeatureKind::Extrude(ExtrudeSpec {
                sketch: FeatureId(1),
                base_solid: None,
                attach_face: None,
                height_mm: h,
                height_dim_name: Some("h".into()),
                direction_sign: 1,
            }),
        }),
    ];

    if chamfer_mm > 0.0 {
        for i in 0..4u32 {
            let next_i = (i + 1) % 4;
            let fid = FeatureId(3 + u64::from(i));
            let target_solid = FeatureId(2 + u64::from(i));
            cmds.push(Command::AddFeature(FeatureNode {
                id: fid,
                kind: FeatureKind::Chamfer(ChamferSpec {
                    target_solid,
                    edge: SemanticRef::EdgeBySharedFaces {
                        face_a: Box::new(SemanticRef::FaceByProvenance {
                            owner_feature: FeatureId(2),
                            role: TopoRole::SideWall(i),
                            local_id: i,
                        }),
                        face_b: Box::new(SemanticRef::FaceByProvenance {
                            owner_feature: FeatureId(2),
                            role: TopoRole::SideWall(next_i),
                            local_id: next_i,
                        }),
                        tag: None,
                    },
                    distance_mm: chamfer_mm,
                }),
            }));
        }
    }

    for cmd in cmds {
        session.apply_command(cmd).map_err(|e| e.to_string())?;
    }
    Ok(session)
}

/// Additive preset 3 (`flanged_bracket_brep`): multi-feature flanged bracket (base flange +
/// cylindrical boss + through-bore + 4 corner mounting holes + exact boss-to-flange fillet).
/// Never silently clamps dimensions or fillet radius.
fn build_brep_flanged_bracket_session(
    dims_mm: [f64; 3],
    fillet_r_mm: f64,
    cfg: ParametricConfig,
) -> Result<OcctPartSession, String> {
    let [w, d, total_h] = dims_mm;
    let min_xy = w.min(d);
    let flange_t = total_h * 0.40;
    let boss_h = total_h - flange_t;
    let boss_r = min_xy * 0.24;
    let bore_r = boss_r * 0.45;
    let hole_r = min_xy * 0.055;
    let hole_inset = min_xy * 0.16;

    if hole_inset <= hole_r {
        return Err(format!(
            "flanged_bracket_brep dimensions ({w:.2}x{d:.2} mm) are too small for mounting hole clearance"
        ));
    }
    let boss_to_edge_clearance = min_xy * 0.5 - boss_r;
    if fillet_r_mm > 0.0
        && (fillet_r_mm >= boss_to_edge_clearance
            || fillet_r_mm >= boss_h
            || fillet_r_mm >= flange_t)
    {
        return Err(format!(
            "flanged_bracket_brep fillet radius {fillet_r_mm:.3} mm exceeds geometric clearance (boss_edge={boss_to_edge_clearance:.3}, boss_h={boss_h:.3}, flange_t={flange_t:.3} mm)"
        ));
    }

    let use_fillet = fillet_r_mm > 0.0;
    let params = FlangedBracketParams {
        flange_width_mm: w,
        flange_depth_mm: d,
        flange_thickness_mm: flange_t,
        boss_radius_mm: boss_r,
        boss_height_mm: boss_h,
        bore_radius_mm: bore_r,
        mount_hole_radius_mm: hole_r,
        mount_hole_inset_mm: hole_inset,
        fillet_radius_mm: if use_fillet { fillet_r_mm } else { 1.0 },
    };

    if use_fillet {
        OcctPartSession::flanged_bracket_preset(params, cfg).map_err(|e| e.to_string())
    } else {
        let mut cmds = build_flanged_bracket_commands(params);
        cmds.pop(); // omit boss fillet when fillet_r_m == 0
        let mut session = OcctPartSession::new(cfg).map_err(|e| e.to_string())?;
        for cmd in cmds {
            session.apply_command(cmd).map_err(|e| e.to_string())?;
        }
        Ok(session)
    }
}

/// Additive preset 4 (`boss_flanged_plate`): base flange + central through-bore + 4 corner
/// mounting holes + exact outer vertical corner fillets. Never silently clamps dimensions or fillet.
fn build_brep_boss_flanged_plate_session(
    dims_mm: [f64; 3],
    fillet_r_mm: f64,
    cfg: ParametricConfig,
) -> Result<OcctPartSession, String> {
    let [w, d, h] = dims_mm;
    let min_xy = w.min(d);
    let bore_r = min_xy * 0.16;
    let hole_r = min_xy * 0.055;
    let inset = min_xy * 0.16;

    if inset <= hole_r {
        return Err(format!(
            "boss_flanged_plate dimensions ({w:.2}x{d:.2} mm) are too small for mounting holes"
        ));
    }

    let top_ref = SemanticRef::FaceByProvenance {
        owner_feature: FeatureId(2),
        role: TopoRole::CapEnd,
        local_id: 0,
    };

    let mut session = OcctPartSession::new(cfg).map_err(|e| e.to_string())?;
    let mut cmds = vec![
        Command::AddFeature(rect_sketch_node(FeatureId(1), w, d)),
        Command::AddFeature(FeatureNode {
            id: FeatureId(2),
            kind: FeatureKind::Extrude(ExtrudeSpec {
                sketch: FeatureId(1),
                base_solid: None,
                attach_face: None,
                height_mm: h,
                height_dim_name: Some("h".into()),
                direction_sign: 1,
            }),
        }),
        Command::AddFeature(FeatureNode {
            id: FeatureId(3),
            kind: FeatureKind::CircleSketch(CircleSketchSpec {
                plane: SketchPlane::OnParentFace {
                    parent: FeatureId(2),
                    face: top_ref.clone(),
                },
                center_u_mm: w * 0.5,
                center_v_mm: d * 0.5,
                radius_mm: bore_r,
                radius_dim_name: Some("bore_r".into()),
            }),
        }),
        Command::AddFeature(FeatureNode {
            id: FeatureId(4),
            kind: FeatureKind::ExtrudeCut(ExtrudeCutSpec {
                sketch: FeatureId(3),
                target_solid: FeatureId(2),
                depth_mm: h,
                depth_dim_name: Some("bore_depth".into()),
                direction_sign: -1,
                through_all: true,
            }),
        }),
        Command::AddFeature(FeatureNode {
            id: FeatureId(5),
            kind: FeatureKind::Hole(HoleSpec {
                target_solid: FeatureId(4),
                plane: SketchPlane::OnParentFace {
                    parent: FeatureId(2),
                    face: top_ref,
                },
                centers_uv: vec![
                    [inset, inset],
                    [w - inset, inset],
                    [w - inset, d - inset],
                    [inset, d - inset],
                ],
                radius_mm: hole_r,
                radius_dim_name: Some("hole_r".into()),
                depth_mm: h,
                depth_dim_name: Some("hole_depth".into()),
                direction_sign: -1,
                through_all: true,
            }),
        }),
    ];

    if fillet_r_mm > 0.0 {
        cmds.push(Command::AddFeature(FeatureNode {
            id: FeatureId(6),
            kind: FeatureKind::FilletSet(FilletSetSpec {
                target_solid: FeatureId(5),
                selector: EdgeSelector::PrismSideEdges {
                    prism_feature: FeatureId(2),
                },
                radius_mm: fillet_r_mm,
                radius_dim_name: Some("fillet_r".into()),
            }),
        }));
    }

    for cmd in cmds {
        session.apply_command(cmd).map_err(|e| e.to_string())?;
    }
    Ok(session)
}

#[cfg(test)]
mod tests {
    use super::*;
    use brep_kernel::step::import_step_solid;
    use live_link::step_brep_summary;

    #[test]
    fn pure_rust_all_presets_and_options_work_without_occt() {
        let views = [ViewKind::Top, ViewKind::Front, ViewKind::Right];
        let dxf_opts = OcctProjectionOptions::default();

        for idx in 0..5 {
            let cad = CadStudioState {
                solid_kind_idx: idx,
                ..CadStudioState::default()
            };
            let ws = CadWorkspace::from_cad_studio_state_with_backend(&cad, CadBackend::PureRust)
                .unwrap_or_else(|e| panic!("PureRust preset idx={idx} failed: {e}"));
            assert_eq!(ws.backend(), CadBackend::PureRust);

            let cam_opts = ws.recommended_cam_options().unwrap();
            let deliv = ws
                .generate_all_deliverables(&views, &dxf_opts, &cam_opts)
                .unwrap_or_else(|e| panic!("PureRust deliverables idx={idx} failed: {e}"));
            assert_eq!(deliv.stl.coord_frame, StlCoordFrame::MetersYUp);
            assert_eq!(deliv.cam.mode, CamPlanMode::FixedContourPocket);

            // STEP AP214 must round-trip cleanly through in-repo brep_kernel::step::import_step_solid
            let cfg = default_brep_config().unwrap();
            let imported = import_step_solid(&deliv.step.step_text, &cfg).unwrap();
            assert_eq!(imported.solid.faces().len(), deliv.counts.faces as usize);

            if ws.preset() == Some(CadPreset::ChamferedBlock) {
                assert!(
                    !deliv.step.step_text.contains("CYLINDRICAL_SURFACE("),
                    "PureRust chamfered_block must use planar chamfer, not cylindrical fillet"
                );
            } else {
                assert!(
                    deliv.step.step_text.contains("CYLINDRICAL_SURFACE("),
                    "PureRust filleted preset idx={idx} should contain CYLINDRICAL_SURFACE"
                );
            }

            // Single-truth verification inside PureRust mode: VisBuffer, STL, and B-rep Solid
            // must all agree on enclosed volume and build a valid ClusterDag.
            let dag = adaptive_geom::ClusterDag::build(&deliv.visbuffer_mesh);
            assert!(
                !dag.clusters.is_empty(),
                "PureRust preset idx={idx}: ClusterDag must be non-empty"
            );
            let vis_vol_mm3 = LengthUnit::Meters.convert_volume(
                LengthUnit::Millimeters,
                source_mesh_signed_volume_m3(&deliv.visbuffer_mesh),
            );
            let solid_vol_mm3 = deliv.mass_props.volume_mm3;
            let vis_rel = (vis_vol_mm3 - solid_vol_mm3).abs() / solid_vol_mm3;
            assert!(
                vis_rel < 5e-3,
                "PureRust preset idx={idx}: VisBuffer vol {vis_vol_mm3:.4} vs Solid vol {solid_vol_mm3:.4} (rel={vis_rel:.3e})"
            );
            let stl_solid_rel = (deliv.stl.signed_volume_mm3 - solid_vol_mm3).abs() / solid_vol_mm3;
            assert!(
                stl_solid_rel < 5e-3,
                "PureRust preset idx={idx}: STL vol {:.4} vs Solid vol {solid_vol_mm3:.4} (rel={stl_solid_rel:.3e})",
                deliv.stl.signed_volume_mm3
            );

            // Default STL is metres / Y-up; explicit MillimetersZUp is 1000x scale with Z-up axes.
            let (_tris_m, vol_m3, min_m, max_m) =
                parse_binary_stl_metrics(&deliv.stl.stl_bytes).unwrap();
            let stl_mm = ws
                .export_stl_with_options(StlExportOptions::millimeters_zup())
                .unwrap();
            assert_eq!(stl_mm.coord_frame, StlCoordFrame::MillimetersZUp);
            let (_tris_mm, vol_mm3, min_mm, max_mm) =
                parse_binary_stl_metrics(&stl_mm.stl_bytes).unwrap();
            let rel = ((vol_m3 * 1e9) - vol_mm3).abs() / vol_mm3;
            assert!(rel < 1e-4, "STL m^3 vs mm^3 mismatch: rel={rel}");
            assert!(((max_m[0] - min_m[0]) * 1000.0 - (max_mm[0] - min_mm[0])).abs() < 1e-2);
            assert!(((max_m[1] - min_m[1]) * 1000.0 - (max_mm[2] - min_mm[2])).abs() < 1e-2);
            assert!(((max_m[2] - min_m[2]) * 1000.0 - (max_mm[1] - min_mm[1])).abs() < 1e-2);

            // DXF R12 and CAM backplot sanity
            assert!(deliv.dxf.dxf_text.contains("ENTITIES"));
            assert_eq!(deliv.cam.backplot.gouge_count, 0);
            assert_eq!(deliv.cam.backplot.rapid_crash_count, 0);
        }
    }

    #[test]
    fn active_backend_builds_all_five_presets_exact_without_clamping() {
        let views = [ViewKind::Top, ViewKind::Front, ViewKind::Right];
        let dxf_opts = OcctProjectionOptions::default();

        for idx in 0..5 {
            let mut cad = CadStudioState {
                solid_kind_idx: idx,
                ..CadStudioState::default()
            };
            let ws = CadWorkspace::from_cad_studio_state(&cad)
                .unwrap_or_else(|e| panic!("active backend preset idx={idx} failed: {e}"));
            let cam_opts = ws.recommended_cam_options().unwrap();
            let deliv = ws
                .generate_all_deliverables(&views, &dxf_opts, &cam_opts)
                .unwrap_or_else(|e| panic!("deliverables idx={idx} failed: {e}"));

            // Exact dimensions: default [0.24, 0.14, 0.08] m Y-up -> [240, 80, 140] mm Z-up
            let ext = [
                deliv.mass_props.bbox_max[0] - deliv.mass_props.bbox_min[0],
                deliv.mass_props.bbox_max[1] - deliv.mass_props.bbox_min[1],
                deliv.mass_props.bbox_max[2] - deliv.mass_props.bbox_min[2],
            ];
            for (axis, (&got, exp)) in ext.iter().zip([240.0, 80.0, 140.0]).enumerate() {
                assert!(
                    (got - exp).abs() < 1e-3,
                    "preset idx={idx} bbox extent[{axis}]={got} != {exp}"
                );
            }

            // Chamfered block must be planar chamfered (zero cylindrical surfaces)
            if ws.preset() == Some(CadPreset::ChamferedBlock) {
                assert!(
                    !deliv.step.step_text.contains("CYLINDRICAL_SURFACE("),
                    "chamfered_block must not contain CYLINDRICAL_SURFACE"
                );
                if ws.backend() == CadBackend::Occt {
                    let w = f64::from(cad.dims_m[0]) * 1000.0;
                    let d = f64::from(cad.dims_m[2]) * 1000.0;
                    let h = f64::from(cad.dims_m[1]) * 1000.0;
                    let c = f64::from(cad.fillet_r_m) * 1000.0;
                    let expected_vol = (w * d - 2.0 * c * c) * h;
                    assert!(
                        (deliv.mass_props.volume_mm3 - expected_vol).abs() < 1e-4,
                        "OCCT chamfered_block vol={} vs exact {expected_vol}",
                        deliv.mass_props.volume_mm3
                    );
                }
            }

            // Legacy presets default to FixedContourPocket; new B-rep presets use BrepDerived in OCCT
            if idx < 3 {
                assert_eq!(deliv.cam.mode, CamPlanMode::FixedContourPocket);
            } else if ws.backend() == CadBackend::Occt {
                assert_eq!(deliv.cam.mode, CamPlanMode::BrepDerived);
                assert!(
                    deliv.cam.plan.gcode.contains("G81") || deliv.cam.plan.gcode.contains("G83"),
                    "B-rep preset idx={idx} must emit G81/G83 drill cycle"
                );
            }

            // Verify step_brep_summary returns non-zero face, vertex, and triangle counts
            let summary = step_brep_summary(&deliv.step.step_text);
            assert!(
                summary.face_count > 0 && summary.vertex_count > 0 && summary.triangle_count > 0,
                "preset idx={idx} step_brep_summary returned {:?}",
                summary
            );

            // Verify interactive export_step_and_publish produces the exact same B-rep geometry
            // as CadWorkspace::export_step_ap214 (ignoring OCCT's per-write header timestamp and
            // monotonic STEPControl_Writer product counter).
            let mut doc = LiveDocument::new();
            let (_uri, interactive_step) = cad.export_step_and_publish(&mut doc).unwrap();
            fn brep_body(s: &str) -> &str {
                s.find("ADVANCED_BREP_SHAPE_REPRESENTATION")
                    .map(|pos| &s[pos..])
                    .unwrap_or(s)
            }
            assert_eq!(
                brep_body(&interactive_step),
                brep_body(&deliv.step.step_text)
            );
            assert_eq!(cad.last_step_face_count, summary.face_count);
            assert_eq!(cad.last_vert_count, summary.vertex_count);
            assert_eq!(cad.last_tri_count, summary.triangle_count);
        }

        // Verify no silent clamping: unbuildable fillet radius returns Err
        let invalid_fillet = CadStudioState {
            solid_kind_idx: 0,
            dims_m: [0.02, 0.02, 0.02],
            fillet_r_m: 0.012,
            ..CadStudioState::default()
        };
        assert!(CadWorkspace::from_cad_studio_state(&invalid_fillet).is_err());
    }
}
