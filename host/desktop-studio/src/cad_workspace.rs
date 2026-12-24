//! Strictly OCCT-backed single-truth CAD Studio workspace (additive OCCT B-rep mode).
//!
//! Pre-GAP-09 CAD presets (`filleted_bracket`, `flanged_plate`, `chamfered_block`) and all
//! pre-GAP-09 Studio entry points keep their exact pre-GAP-09 pure-Rust behavior regardless of
//! whether OCCT is staged.
//!
//! When the user explicitly selects an additive OCCT B-rep preset ([`OcctBrepPreset`]) or
//! invokes an OCCT B-rep workflow/command, ONE parametric `OcctPartSession` + live `OcctShape`
//! drives all five CAD Studio outputs:
//! 1. GPU VisBuffer `SourceMesh` (`m`/Y-up centered, preserving right-handed winding)
//! 2. Binary STL bytes (from the exact same `OcctTessellation`; `MetersYUp` by default,
//!    with explicit `MillimetersZUp` option via [`StlExportOptions`])
//! 3. STEP AP214 export (`OcctShape::to_step_bytes`, tagged with the part/preset name in
//!    `MANIFOLD_SOLID_BREP('<part>'` and `PRODUCT('<part>','<part>'`, re-importable into OCCT
//!    with matching volume and topology)
//! 4. Orthographic DXF R12 engineering drawing (`assemblies_drawings::generate_occt_drawing_dxf`)
//! 5. RS-274 CAM G-code + verified backplot (defaulting to B-rep-derived
//!    `cam::extract_cam_plan_from_occt` for multi-feature B-rep presets or custom OCCT sessions,
//!    and fixed contour+pocket for simple extruded OCCT presets, with explicit [`CamPlanMode`]
//!    override)
//!
//! When the native OCCT library is unavailable at runtime, every [`CadWorkspace`] constructor
//! fails closed with a clear error message — never silently falling back to a plain box or
//! substituting a different geometry.

use std::collections::BTreeMap;

use adaptive_geom::SourceMesh;
use assemblies_drawings::{
    DrawingSheet, OcctProjectionOptions, ViewKind, generate_occt_drawing_dxf,
};
use asset_db::AssetKind;
use brep_kernel::brep::TopoRole;
use brep_kernel::occt_native::{
    OcctMassProps, OcctShape, OcctShapeCounts, OcctTessellation, StepWriteSchema, StepWriteUnit,
    loaded_bin_dir,
};
use cam::{
    BackplotConfig, BackplotReport, BrepCamFeatures, BrepCamOptions, BrepCamPlan, ContourSide,
    CuttingParams, Operation, PocketStrategy, Polygon2D, StockSpec, ToolSpec, export_gcode_rs274,
    extract_cam_plan_from_occt, generate_toolpath, simulate_and_verify_gcode,
    simulate_and_verify_gcode_against_occt,
};
use foundation::sha256::sha256;
use live_link::{
    LengthUnit, LiveDocument, MaterialSpec, PartGeometry, SpatialFrame, UpAxis,
    export_binary_stl_bytes,
};
use parametric_cad::codec::{decode_document, encode_document};
use parametric_cad::history::{Command, CommandHistory};
use parametric_cad::model::{
    ChamferSpec, CircleSketchSpec, DimensionAxis, EdgeSelector, ExtrudeCutSpec, ExtrudeSpec,
    FeatureId, FeatureKind, FeatureNode, FilletSetSpec, GeometricConstraint, HoleSpec,
    PartDocument, SemanticRef, SketchConstraint, SketchPlane, SketchPoint, SketchSegment,
    SketchSpec,
};
use parametric_cad::occt::{FlangedBracketParams, OcctPartSession, build_flanged_bracket_commands};
use parametric_cad::settings::{ParametricConfig, ParametricError};
use parametric_cad::transaction::PartSession;

use crate::studio_shell::CadStudioState;

/// Default linear tessellation deflection (mm) for OCCT B-rep single-truth VisBuffer & STL output.
pub const DEFAULT_CAD_TESS_LIN_DEFLECTION_MM: f64 = 0.02;
/// Default angular tessellation deflection (rad) for OCCT B-rep single-truth VisBuffer & STL output.
pub const DEFAULT_CAD_TESS_ANG_DEFLECTION_RAD: f64 = 0.10;
/// Maximum allowed UTF-8 byte length of a persisted CAD part identifier.
pub const MAX_CAD_PART_ID_LEN: usize = 128;
/// Minimum allowed linear tessellation deflection (mm) for persisted CAD parts.
pub const MIN_CAD_TESS_LIN_DEFLECTION_MM: f64 = 1e-5;
/// Maximum allowed linear tessellation deflection (mm) for persisted CAD parts.
pub const MAX_CAD_TESS_LIN_DEFLECTION_MM: f64 = 100.0;
/// Minimum allowed angular tessellation deflection (rad) for persisted CAD parts.
pub const MIN_CAD_TESS_ANG_DEFLECTION_RAD: f64 = 1e-4;
/// Maximum allowed angular tessellation deflection (rad) for persisted CAD parts.
pub const MAX_CAD_TESS_ANG_DEFLECTION_RAD: f64 = std::f64::consts::PI;

/// Validates a persisted CAD part identifier.
pub fn validate_cad_part_id(part_id: &str) -> Result<(), String> {
    if part_id.is_empty() || part_id.trim().is_empty() {
        return Err("CAD part_id must not be empty".into());
    }
    if part_id.len() > MAX_CAD_PART_ID_LEN {
        return Err(format!(
            "CAD part_id length {} exceeds limit {MAX_CAD_PART_ID_LEN}",
            part_id.len()
        ));
    }
    if part_id.chars().any(char::is_control) {
        return Err("CAD part_id must not contain control characters".into());
    }
    Ok(())
}

/// Validates linear and angular tessellation deflections for persisted CAD parts.
pub fn validate_cad_tessellation_deflection(
    lin_deflection_mm: f64,
    ang_deflection_rad: f64,
) -> Result<(), String> {
    if !lin_deflection_mm.is_finite()
        || !(MIN_CAD_TESS_LIN_DEFLECTION_MM..=MAX_CAD_TESS_LIN_DEFLECTION_MM)
            .contains(&lin_deflection_mm)
    {
        return Err(format!(
            "invalid CAD linear tessellation deflection {lin_deflection_mm} mm \
             (expected {MIN_CAD_TESS_LIN_DEFLECTION_MM}..={MAX_CAD_TESS_LIN_DEFLECTION_MM})"
        ));
    }
    if !ang_deflection_rad.is_finite()
        || !(MIN_CAD_TESS_ANG_DEFLECTION_RAD..=MAX_CAD_TESS_ANG_DEFLECTION_RAD)
            .contains(&ang_deflection_rad)
    {
        return Err(format!(
            "invalid CAD angular tessellation deflection {ang_deflection_rad} rad \
             (expected {MIN_CAD_TESS_ANG_DEFLECTION_RAD}..={MAX_CAD_TESS_ANG_DEFLECTION_RAD})"
        ));
    }
    Ok(())
}

/// Returns `true` if the native OCCT bridge library loads in the current process environment.
pub fn is_occt_available() -> bool {
    loaded_bin_dir().is_ok()
}

/// Checks that the native OCCT bridge library is available and returns an actionable error if not.
pub fn require_occt_available(context: &str) -> Result<(), String> {
    loaded_bin_dir().map(|_| ()).map_err(|e| {
        format!(
            "{context} requires the native OCCT library (unavailable: {e}); \
             pre-GAP-09 CAD presets remain available without OCCT"
        )
    })
}

/// Pre-GAP-09 legacy Studio CAD solid presets (`% 3` index wrapping preserved).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CadPreset {
    FilletedBracket,
    FlangedPlate,
    ChamferedBlock,
}

impl CadPreset {
    pub const ALL: [Self; 3] = [
        Self::FilletedBracket,
        Self::FlangedPlate,
        Self::ChamferedBlock,
    ];

    /// Maps an arbitrary `solid_kind_idx` to the 3 pre-GAP-09 presets via `% 3`, preserving
    /// wrapping of saved `solid_kind_idx >= 3` values.
    pub fn from_index(idx: usize) -> Self {
        match idx % 3 {
            0 => Self::FilletedBracket,
            1 => Self::FlangedPlate,
            _ => Self::ChamferedBlock,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::FilletedBracket => "filleted_bracket",
            Self::FlangedPlate => "flanged_plate",
            Self::ChamferedBlock => "chamfered_block",
        }
    }
}

/// Additive OCCT B-rep single-truth presets (explicit opt-in; require native OCCT).
///
/// Every preset in this enum drives VisBuffer, binary STL, STEP AP214, orthographic DXF R12,
/// and CAM G-code from ONE live `OcctPartSession` + `OcctShape`, and fails closed with a clear
/// error when OCCT is absent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OcctBrepPreset {
    /// Multi-feature flanged bracket: base flange + cylindrical boss + central through-bore
    /// + 4 corner mounting holes + toroidal boss-to-flange fillet.
    FlangedBracketBrep,
    /// Multi-feature flanged plate: base flange + central through-bore + 4 corner mounting holes
    /// + outer vertical corner fillets.
    BossFlangedPlate,
    /// Extruded L-profile bracket with exact OCCT fillets on all side edges.
    FilletedLBracket,
    /// Stepped rectangular flange + centered raised pad with exact OCCT vertical corner fillets.
    SteppedFlangedPlate,
    /// Rectangular block with true planar `FeatureKind::Chamfer` on all 4 vertical edges
    /// (zero cylindrical surfaces).
    ChamferedBlock,
}

impl OcctBrepPreset {
    pub const ALL: [Self; 5] = [
        Self::FlangedBracketBrep,
        Self::BossFlangedPlate,
        Self::FilletedLBracket,
        Self::SteppedFlangedPlate,
        Self::ChamferedBlock,
    ];

    pub fn from_index(idx: usize) -> Self {
        Self::ALL[idx % Self::ALL.len()]
    }

    pub fn from_name(name: &str) -> Result<Self, String> {
        Self::ALL
            .iter()
            .copied()
            .find(|preset| preset.name() == name)
            .ok_or_else(|| {
                let valid = Self::ALL
                    .iter()
                    .map(|p| p.name())
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("unknown OCCT B-rep preset `{name}` (expected one of: {valid})")
            })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::FlangedBracketBrep => "flanged_bracket_brep",
            Self::BossFlangedPlate => "boss_flanged_plate",
            Self::FilletedLBracket => "occt_filleted_bracket",
            Self::SteppedFlangedPlate => "occt_flanged_plate",
            Self::ChamferedBlock => "occt_chamfered_block",
        }
    }

    /// Returns `true` for multi-feature presets with holes/bores that default to B-rep-derived CAM.
    pub fn is_multi_feature(self) -> bool {
        matches!(self, Self::FlangedBracketBrep | Self::BossFlangedPlate)
    }

    /// Default CAM strategy for this OCCT B-rep preset when [`CamPlanMode::Auto`] is selected.
    pub fn default_cam_mode(self) -> CamPlanMode {
        if self.is_multi_feature() {
            CamPlanMode::BrepDerived
        } else {
            CamPlanMode::FixedContourPocket
        }
    }
}

/// Coordinate frame and unit convention for binary STL export.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StlCoordFrame {
    /// Metres, Y-up, bounding-box centered (matches `SourceMesh` / `SpatialFrame::rigid_body()`).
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

/// Strategy used to generate CNC CAM toolpaths and verify them via backplot in OCCT B-rep mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CamPlanMode {
    /// Uses [`Self::BrepDerived`] for multi-feature B-rep presets (`flanged_bracket_brep`,
    /// `boss_flanged_plate`) and custom OCCT sessions, and [`Self::FixedContourPocket`] for
    /// simple extruded OCCT presets (`occt_filleted_bracket`, `occt_flanged_plate`,
    /// `occt_chamfered_block`).
    #[default]
    Auto,
    /// Fixed 2.5D outer contour + inner pocket plan verified with
    /// `cam::simulate_and_verify_gcode`.
    FixedContourPocket,
    /// Extracts B-rep machining features (`FaceMill`, `Drill` `G81`/`G83`, `Pocket2D`, `Contour2D`)
    /// directly from the live `OcctShape` and verifies against exact OCCT backplot.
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

/// A driving dimension of the open part that can be edited by name.
#[derive(Debug, Clone, PartialEq)]
pub struct CadDimension {
    /// Unique within the part: the dimension's name, or `name@feature` when two features share it.
    pub key: String,
    pub feature: FeatureId,
    pub name: String,
    pub value_mm: f64,
}

/// Lists the named dimensions that drive `document`, in feature order.
///
/// Depths of through-all cuts and holes are left out, because changing them does not change the
/// part.
pub fn named_dimensions(document: &PartDocument) -> Vec<CadDimension> {
    let mut found: Vec<(FeatureId, &String, f64)> = Vec::new();
    for node in &document.features {
        let id = node.id;
        match &node.kind {
            FeatureKind::Sketch(sketch) => {
                found.extend(sketch.constraints.iter().filter_map(|c| match c {
                    SketchConstraint::NamedDimension { name, value_mm, .. } => {
                        Some((id, name, *value_mm))
                    }
                    _ => None,
                }));
            }
            FeatureKind::ConstrainedSketch(sketch) => {
                found.extend(sketch.constraints.iter().filter_map(|c| match c {
                    GeometricConstraint::Distance {
                        value_mm,
                        dim_name: Some(name),
                        ..
                    } => Some((id, name, *value_mm)),
                    _ => None,
                }));
            }
            FeatureKind::Extrude(e) => {
                found.extend(e.height_dim_name.iter().map(|n| (id, n, e.height_mm)));
            }
            FeatureKind::CircleSketch(c) => {
                found.extend(c.radius_dim_name.iter().map(|n| (id, n, c.radius_mm)));
            }
            FeatureKind::ExtrudeCut(c) if !c.through_all => {
                found.extend(c.depth_dim_name.iter().map(|n| (id, n, c.depth_mm)));
            }
            FeatureKind::Hole(h) => {
                found.extend(h.radius_dim_name.iter().map(|n| (id, n, h.radius_mm)));
                if !h.through_all {
                    found.extend(h.depth_dim_name.iter().map(|n| (id, n, h.depth_mm)));
                }
            }
            FeatureKind::FilletSet(f) => {
                found.extend(f.radius_dim_name.iter().map(|n| (id, n, f.radius_mm)));
            }
            _ => {}
        }
    }
    found
        .iter()
        .map(|&(feature, name, value_mm)| CadDimension {
            key: if found.iter().filter(|(_, n, _)| *n == name).count() > 1 {
                format!("{name}@{}", feature.0)
            } else {
                name.clone()
            },
            feature,
            name: name.clone(),
            value_mm,
        })
        .collect()
}

/// STEP AP214 artifact generated directly from the live OCCT solid.
#[derive(Debug, Clone)]
pub struct CadStepArtifact {
    pub part_id: String,
    pub step_bytes: Vec<u8>,
    pub step_text: String,
    pub counts: OcctShapeCounts,
    pub mass_props: OcctMassProps,
}

/// Binary STL artifact generated from the exact same `OcctTessellation` as the VisBuffer mesh.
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

/// Orthographic DXF R12 engineering drawing generated directly from the live OCCT solid.
#[derive(Debug, Clone)]
pub struct CadDxfArtifact {
    pub part_id: String,
    pub sheet: DrawingSheet,
    pub dxf_text: String,
}

/// CAM plan + verified backplot report generated directly from the live OCCT solid.
#[derive(Debug, Clone)]
pub struct CadCamArtifact {
    pub part_id: String,
    pub mode: CamPlanMode,
    pub plan: BrepCamPlan,
    pub backplot: BackplotReport,
}

/// All five synchronized deliverables produced from ONE OCCT `CadWorkspace`.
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

/// Strictly OCCT-backed single-truth CAD Studio workspace driven by ONE `OcctPartSession` +
/// live `OcctShape`.
///
/// Fails closed with a clear error when OCCT is absent — never substitutes a fallback box.
pub struct CadWorkspace {
    part_id: String,
    preset: Option<OcctBrepPreset>,
    session: Box<OcctPartSession>,
    tess_lin_deflection_mm: f64,
    tess_ang_deflection_rad: f64,
}

impl CadWorkspace {
    /// Creates a single-truth OCCT CAD workspace with the canonical multi-feature flanged bracket
    /// (base flange + cylindrical boss + central through-bore + 4 mounting holes + boss fillet).
    pub fn flanged_bracket(
        part_id: impl Into<String>,
        params: FlangedBracketParams,
    ) -> Result<Self, String> {
        let part_id = part_id.into();
        require_occt_available(&format!("OCCT B-rep workspace `{part_id}`"))?;
        let cfg = ParametricConfig::default_config().map_err(|e| e.to_string())?;
        let session =
            OcctPartSession::flanged_bracket_preset(params, cfg).map_err(|e| e.to_string())?;
        Ok(Self {
            part_id,
            preset: Some(OcctBrepPreset::FlangedBracketBrep),
            session: Box::new(session),
            tess_lin_deflection_mm: DEFAULT_CAD_TESS_LIN_DEFLECTION_MM,
            tess_ang_deflection_rad: DEFAULT_CAD_TESS_ANG_DEFLECTION_RAD,
        })
    }

    /// Wraps an already-constructed `OcctPartSession` as the single source of truth.
    pub fn from_occt_session(part_id: impl Into<String>, session: OcctPartSession) -> Self {
        Self {
            part_id: part_id.into(),
            preset: None,
            session: Box::new(session),
            tess_lin_deflection_mm: DEFAULT_CAD_TESS_LIN_DEFLECTION_MM,
            tess_ang_deflection_rad: DEFAULT_CAD_TESS_ANG_DEFLECTION_RAD,
        }
    }

    /// Upgrades a pure-Rust `PartSession` into a live OCCT-backed single-truth `CadWorkspace`.
    pub fn from_part_session(
        part_id: impl Into<String>,
        session: &PartSession,
    ) -> Result<Self, String> {
        let part_id = part_id.into();
        require_occt_available(&format!("OCCT B-rep workspace `{part_id}`"))?;
        let occt_session =
            OcctPartSession::from_part_session(session).map_err(|e| e.to_string())?;
        Ok(Self::from_occt_session(part_id, occt_session))
    }

    /// Builds a strictly OCCT-backed single-truth `CadWorkspace` for an explicit
    /// [`OcctBrepPreset`] using the dimensions and fillet/chamfer radius in `cad`.
    ///
    /// - Fails closed with a clear error when OCCT is absent (never falls back to a pure-Rust box).
    /// - Never silently clamps dimensions or fillet/chamfer radii: builds exact values or returns
    ///   a clear error if those values cannot be built.
    pub fn from_occt_brep_preset(
        preset: OcctBrepPreset,
        cad: &CadStudioState,
    ) -> Result<Self, String> {
        let part_id = preset.name().to_string();
        require_occt_available(&format!("OCCT B-rep preset `{part_id}`"))?;
        let (dims_mm, fillet_r_mm) = validate_occt_studio_dims_and_fillet(cad)?;
        let cfg = ParametricConfig::default_config().map_err(|e| e.to_string())?;
        let session = match preset {
            OcctBrepPreset::FlangedBracketBrep => {
                build_brep_flanged_bracket_session(dims_mm, fillet_r_mm, cfg)?
            }
            OcctBrepPreset::BossFlangedPlate => {
                build_brep_boss_flanged_plate_session(dims_mm, fillet_r_mm, cfg)?
            }
            OcctBrepPreset::FilletedLBracket => {
                build_occt_filleted_bracket_session(dims_mm, fillet_r_mm, cfg)?
            }
            OcctBrepPreset::SteppedFlangedPlate => {
                build_occt_flanged_plate_session(dims_mm, fillet_r_mm, cfg)?
            }
            OcctBrepPreset::ChamferedBlock => {
                build_chamfered_block_session(dims_mm, fillet_r_mm, cfg)?
            }
        };
        Ok(Self {
            part_id,
            preset: Some(preset),
            session: Box::new(session),
            tess_lin_deflection_mm: DEFAULT_CAD_TESS_LIN_DEFLECTION_MM,
            tess_ang_deflection_rad: DEFAULT_CAD_TESS_ANG_DEFLECTION_RAD,
        })
    }

    pub fn part_id(&self) -> &str {
        &self.part_id
    }

    pub fn preset(&self) -> Option<OcctBrepPreset> {
        self.preset
    }

    pub fn tess_lin_deflection_mm(&self) -> f64 {
        self.tess_lin_deflection_mm
    }

    pub fn tess_ang_deflection_rad(&self) -> f64 {
        self.tess_ang_deflection_rad
    }

    pub fn occt_session(&self) -> &OcctPartSession {
        self.session.as_ref()
    }

    pub fn occt_session_mut(&mut self) -> &mut OcctPartSession {
        self.session.as_mut()
    }

    pub fn revision(&self) -> u64 {
        self.session.revision()
    }

    /// Reconstructs a live [`CadWorkspace`] from an already-loaded `OcctPartSession` and
    /// persisted workspace metadata.
    pub fn from_restored_occt_session(
        part_id: impl Into<String>,
        preset: Option<OcctBrepPreset>,
        session: OcctPartSession,
        tess_lin_deflection_mm: f64,
        tess_ang_deflection_rad: f64,
    ) -> Result<Self, String> {
        let part_id = part_id.into();
        validate_cad_part_id(&part_id)?;
        validate_cad_tessellation_deflection(tess_lin_deflection_mm, tess_ang_deflection_rad)?;
        Ok(Self {
            part_id,
            preset,
            session: Box::new(session),
            tess_lin_deflection_mm,
            tess_ang_deflection_rad,
        })
    }

    /// Serializes the underlying `OcctPartSession` into canonical `PCAD_V1` text.
    pub fn save_pcad_string(&self) -> Result<String, String> {
        self.session
            .save_to_string()
            .map_err(|e| format!("failed to serialize OCCT part session: {e}"))
    }

    /// Restores a live [`CadWorkspace`] from canonical `PCAD_V1` text via
    /// [`OcctPartSession::load_from_str`]. Fails closed when native OCCT is unavailable or when
    /// the document is invalid.
    pub fn load_from_pcad_str(
        part_id: impl Into<String>,
        preset: Option<OcctBrepPreset>,
        pcad_v1: &str,
        tess_lin_deflection_mm: f64,
        tess_ang_deflection_rad: f64,
    ) -> Result<Self, String> {
        let part_id = part_id.into();
        validate_cad_part_id(&part_id)?;
        validate_cad_tessellation_deflection(tess_lin_deflection_mm, tess_ang_deflection_rad)?;
        require_occt_available(&format!("OCCT B-rep restore `{part_id}`"))?;
        let cfg = ParametricConfig::default_config().map_err(|e| e.to_string())?;
        let session = OcctPartSession::load_from_str(pcad_v1, cfg)
            .map_err(|e| format!("failed to load OCCT part session from PCAD_V1: {e}"))?;
        Self::from_restored_occt_session(
            part_id,
            preset,
            session,
            tess_lin_deflection_mm,
            tess_ang_deflection_rad,
        )
    }

    /// Deterministic SHA-256 digest of this workspace's persisted metadata and `PCAD_V1` state.
    pub fn state_digest(&self) -> Result<[u8; 32], String> {
        let pcad = self.save_pcad_string()?;
        Ok(compute_cad_part_digest(
            &self.part_id,
            self.preset,
            self.tess_lin_deflection_mm,
            self.tess_ang_deflection_rad,
            &pcad,
        ))
    }

    /// Resolves [`CamPlanMode::Auto`] into a concrete CAM strategy for this OCCT workspace.
    pub fn resolve_cam_mode(&self, mode: CamPlanMode) -> CamPlanMode {
        match mode {
            CamPlanMode::FixedContourPocket => CamPlanMode::FixedContourPocket,
            CamPlanMode::BrepDerived => CamPlanMode::BrepDerived,
            CamPlanMode::Auto => self
                .preset
                .map_or(CamPlanMode::BrepDerived, OcctBrepPreset::default_cam_mode),
        }
    }

    /// Configures the tessellation deflections used for both VisBuffer and STL outputs.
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
        self.session
            .edit_dimension(feature, name, value_mm)
            .map_err(|e| format!("parametric edit_dimension({feature:?}, {name}) failed: {e}"))?;
        Ok(())
    }

    /// The named dimensions [`Self::edit_named_dimension`] accepts.
    pub fn named_dimensions(&self) -> Vec<CadDimension> {
        named_dimensions(self.session.document())
    }

    /// Edits the dimension called `key` (see [`CadDimension::key`]) and returns it as it was.
    ///
    /// A refused edit leaves the part and its undo history unchanged.
    pub fn edit_named_dimension(
        &mut self,
        key: &str,
        value_mm: f64,
    ) -> Result<CadDimension, String> {
        let dimensions = self.named_dimensions();
        let Some(dimension) = dimensions.iter().find(|d| d.key == key) else {
            let keys: Vec<&str> = dimensions.iter().map(|d| d.key.as_str()).collect();
            return Err(format!(
                "CAD part `{}` has no dimension `{key}` (expected one of: {})",
                self.part_id,
                keys.join(", ")
            ));
        };
        // An edit that changes nothing must not discard the redo steps.
        if dimension.value_mm != value_mm {
            let solids = self.counts()?.solids;
            let part = &self.part_id;
            // The kernel still owns its old live shape, caches and redo
            // branch during this check. A rejected cut needs no reload.
            self.session.edit_dimension_checked(
                dimension.feature,
                &dimension.name,
                value_mm,
                |candidate| {
                    let shape = candidate.final_shape().ok_or_else(|| {
                        ParametricError::geometry(format!("CAD part `{part}` has no regenerated solid"))
                    })?;
                    let pieces = shape.counts()?.solids;
                    if pieces > solids {
                        return Err(ParametricError::geometry(format!(
                            "setting `{key}` to {value_mm} mm would cut CAD part `{part}` into {pieces} pieces"
                        )));
                    }
                    Ok(())
                },
            ).map_err(|e| format!(
                "parametric edit_dimension({:?}, {}) failed: {e}", dimension.feature, dimension.name
            ))?;
        }
        Ok(dimension.clone())
    }

    /// Number of leading history entries that built the part. Undo stops there: going further
    /// would take the part apart instead of reverting an edit.
    fn construction_steps(&self) -> usize {
        self.session
            .history()
            .entries()
            .iter()
            .take_while(|command| matches!(command, Command::AddFeature(_)))
            .count()
    }

    /// Returns `true` if there is an edit to undo.
    pub fn can_undo(&self) -> bool {
        self.session.history().cursor() > self.construction_steps()
    }

    /// Returns `true` if there is an undone edit to redo.
    pub fn can_redo(&self) -> bool {
        self.session.history().can_redo()
    }

    /// Reverts the latest edit and regenerates the live `OcctShape`.
    pub fn undo(&mut self) -> Result<(), String> {
        if !self.can_undo() {
            return Err(format!("CAD part `{}`: nothing to undo", self.part_id));
        }
        self.session
            .undo()
            .map_err(|e| format!("CAD part `{}`: undo failed: {e}", self.part_id))
    }

    /// Applies the latest undone edit again and regenerates the live `OcctShape`.
    pub fn redo(&mut self) -> Result<(), String> {
        if !self.can_redo() {
            return Err(format!("CAD part `{}`: nothing to redo", self.part_id));
        }
        self.session
            .redo()
            .map_err(|e| format!("CAD part `{}`: redo failed: {e}", self.part_id))
    }

    /// Returns the single live regenerated `OcctShape`.
    pub fn shape(&self) -> Result<&OcctShape, String> {
        self.session.final_shape().ok_or_else(|| {
            format!(
                "OCCT B-rep workspace `{}` has no regenerated OCCT solid",
                self.part_id
            )
        })
    }

    pub fn mass_properties(&self) -> Result<OcctMassProps, String> {
        self.shape()?
            .mass_properties()
            .map_err(|e| format!("OCCT mass_properties failed: {e}"))
    }

    pub fn counts(&self) -> Result<OcctShapeCounts, String> {
        self.shape()?
            .counts()
            .map_err(|e| format!("OCCT counts failed: {e}"))
    }

    /// Returns adaptive B-rep CAM options appropriate for this workspace's bounding-box height.
    pub fn recommended_cam_options(&self) -> Result<BrepCamOptions, String> {
        let mass = self.mass_properties()?;
        Ok(recommended_cam_options_from_mass(&mass))
    }

    /// Tessellates the live `OcctShape` once in `mm`/Z-up.
    pub fn tessellate(&self) -> Result<OcctTessellation, String> {
        self.session
            .tessellate(self.tess_lin_deflection_mm, self.tess_ang_deflection_rad)
            .map_err(|e| format!("OCCT tessellation failed: {e}"))
    }

    /// Output 1: Builds the GPU VisBuffer `SourceMesh` (`m`, Y-up, centered).
    pub fn build_visbuffer_mesh(&self) -> Result<SourceMesh, String> {
        let mass = self.mass_properties()?;
        let tess = self.tessellate()?;
        occt_tessellation_to_visbuffer_mesh(&tess, mass.bbox_min, mass.bbox_max)
    }

    /// Output 2: Exports binary STL using the default [`StlCoordFrame::MetersYUp`] frame.
    pub fn export_stl(&self) -> Result<CadStlArtifact, String> {
        self.export_stl_with_options(StlExportOptions::default())
    }

    /// Output 2 (explicit frame): Exports binary STL in either [`StlCoordFrame::MetersYUp`] or
    /// [`StlCoordFrame::MillimetersZUp`].
    pub fn export_stl_with_options(
        &self,
        opts: StlExportOptions,
    ) -> Result<CadStlArtifact, String> {
        let mass = self.mass_properties()?;
        let tess = self.tessellate()?;
        let vis_mesh = occt_tessellation_to_visbuffer_mesh(&tess, mass.bbox_min, mass.bbox_max)?;
        build_occt_stl_artifact(&self.part_id, &tess, &vis_mesh, opts)
    }

    /// Output 3: Exports STEP AP214 directly from the live `OcctShape` (`mm`/Z-up), writing
    /// the sanitized `part_id` into `MANIFOLD_SOLID_BREP('<part>'` and `PRODUCT('<part>','<part>'`.
    pub fn export_step_ap214(&self) -> Result<CadStepArtifact, String> {
        let shape = self.shape()?;
        let counts = shape
            .counts()
            .map_err(|e| format!("OCCT counts failed: {e}"))?;
        let mass_props = shape
            .mass_properties()
            .map_err(|e| format!("OCCT mass_properties failed: {e}"))?;
        let raw_bytes = shape
            .to_step_bytes(StepWriteSchema::Ap214Is, StepWriteUnit::Mm)
            .map_err(|e| format!("OCCT STEP AP214 export failed: {e}"))?;
        let raw_text = String::from_utf8(raw_bytes)
            .map_err(|e| format!("STEP AP214 bytes are not valid UTF-8: {e}"))?;
        let step_text = tag_step_part_name(&raw_text, &self.part_id)?;
        let step_bytes = step_text.as_bytes().to_vec();
        Ok(CadStepArtifact {
            part_id: self.part_id.clone(),
            step_bytes,
            step_text,
            counts,
            mass_props,
        })
    }

    /// Output 4: Projects the live `OcctShape` into an orthographic `DrawingSheet` + DXF R12 text.
    pub fn export_dxf_r12(
        &self,
        views: &[ViewKind],
        options: &OcctProjectionOptions,
    ) -> Result<CadDxfArtifact, String> {
        let shape = self.shape()?;
        let (sheet, dxf_text) = generate_occt_drawing_dxf(shape, views, &self.part_id, options)
            .map_err(|e| format!("OCCT DXF R12 drawing projection failed: {e}"))?;
        Ok(CadDxfArtifact {
            part_id: self.part_id.clone(),
            sheet,
            dxf_text,
        })
    }

    /// Output 5: Generates and backplot-verifies RS-274 CAM G-code using [`CamPlanMode::Auto`].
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
        match self.resolve_cam_mode(mode) {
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

    /// Generates all five synchronized CAD Studio deliverables from ONE OCCT `CadWorkspace`,
    /// using [`StlExportOptions::meters_yup()`] and [`CamPlanMode::Auto`].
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
        let tess = self.tessellate()?;
        let visbuffer_mesh =
            occt_tessellation_to_visbuffer_mesh(&tess, mass_props.bbox_min, mass_props.bbox_max)?;
        let stl = build_occt_stl_artifact(&self.part_id, &tess, &visbuffer_mesh, stl_opts)?;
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
    ///
    /// Mesh vertex and triangle counts (`verts`, `tris`) always come directly from the real OCCT
    /// tessellation (`deliverables.stl.vertex_count`, `deliverables.stl.triangle_count`); B-rep
    /// topology counts are recorded separately (`step_faces`, `edges`, `brep_verts`).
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
        let geometry = if deliverables.counts.faces == 6
            && deliverables.counts.edges == 12
            && deliverables.counts.vertices == 8
        {
            PartGeometry::RectangularBox
        } else {
            PartGeometry::UnsupportedBrep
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

        let mut step_meta = rec.source_metadata();
        step_meta.insert("origin".into(), "CornerMin".into());
        step_meta.insert("format".into(), "STEP-AP214".into());
        step_meta.insert("engine".into(), "brep-kernel::occt_native".into());
        step_meta.insert("part".into(), part_id.clone());
        step_meta.insert("unit".into(), "mm".into());
        step_meta.insert("up_axis".into(), "Z".into());
        step_meta.insert("step_faces".into(), deliverables.counts.faces.to_string());
        step_meta.insert("edges".into(), deliverables.counts.edges.to_string());
        step_meta.insert(
            "brep_verts".into(),
            deliverables.counts.vertices.to_string(),
        );
        step_meta.insert("verts".into(), deliverables.stl.vertex_count.to_string());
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
        stl_meta.insert("engine".into(), "brep-kernel::occt_native".into());
        stl_meta.insert("part".into(), part_id.clone());
        stl_meta.insert(
            "unit".into(),
            deliverables.stl.coord_frame.unit_tag().into(),
        );
        stl_meta.insert(
            "up_axis".into(),
            deliverables.stl.coord_frame.up_axis_tag().into(),
        );
        stl_meta.insert("verts".into(), deliverables.stl.vertex_count.to_string());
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

fn compute_cad_part_digest(
    part_id: &str,
    preset: Option<OcctBrepPreset>,
    tess_lin_deflection_mm: f64,
    tess_ang_deflection_rad: f64,
    pcad_v1: &str,
) -> [u8; 32] {
    let mut bytes = Vec::with_capacity(part_id.len() + pcad_v1.len() + 64);
    bytes.extend_from_slice(&(part_id.len() as u64).to_le_bytes());
    bytes.extend_from_slice(part_id.as_bytes());
    let preset_name = preset.map_or("", OcctBrepPreset::name);
    bytes.extend_from_slice(&(preset_name.len() as u64).to_le_bytes());
    bytes.extend_from_slice(preset_name.as_bytes());
    bytes.extend_from_slice(&tess_lin_deflection_mm.to_bits().to_le_bytes());
    bytes.extend_from_slice(&tess_ang_deflection_rad.to_bits().to_le_bytes());
    bytes.extend_from_slice(&(pcad_v1.len() as u64).to_le_bytes());
    bytes.extend_from_slice(pcad_v1.as_bytes());
    sha256(&bytes)
}

/// Validated parametric CAD part preserved when the native OCCT library is unavailable at runtime.
///
/// Even without native OCCT, `parametric_cad::codec::decode_document` has verified the `PCAD_V1`
/// wire format, feature specifications, DAG acyclicity, and command history so genuinely corrupt
/// payloads fail closed while valid parts round-trip cleanly without panicking or losing data.
#[derive(Debug, Clone)]
pub struct DeferredCadPart {
    part_id: String,
    preset: Option<OcctBrepPreset>,
    document: PartDocument,
    history: CommandHistory,
    pcad_v1: String,
    tess_lin_deflection_mm: f64,
    tess_ang_deflection_rad: f64,
}

impl DeferredCadPart {
    /// Parses and validates `PCAD_V1` text in pure Rust (without requiring native OCCT).
    pub fn from_pcad_str(
        part_id: impl Into<String>,
        preset: Option<OcctBrepPreset>,
        pcad_v1: &str,
        tess_lin_deflection_mm: f64,
        tess_ang_deflection_rad: f64,
    ) -> Result<Self, String> {
        let part_id = part_id.into();
        validate_cad_part_id(&part_id)?;
        validate_cad_tessellation_deflection(tess_lin_deflection_mm, tess_ang_deflection_rad)?;
        let cfg = ParametricConfig::default_config().map_err(|e| e.to_string())?;
        let (document, history) = decode_document(pcad_v1, &cfg)
            .map_err(|e| format!("invalid PCAD_V1 parametric CAD document: {e}"))?;
        let canonical = encode_document(&document, &history, &cfg)
            .map_err(|e| format!("failed to canonicalize PCAD_V1 parametric CAD document: {e}"))?;
        Ok(Self {
            part_id,
            preset,
            document,
            history,
            pcad_v1: canonical,
            tess_lin_deflection_mm,
            tess_ang_deflection_rad,
        })
    }

    pub fn part_id(&self) -> &str {
        &self.part_id
    }

    pub fn preset(&self) -> Option<OcctBrepPreset> {
        self.preset
    }

    pub fn document(&self) -> &PartDocument {
        &self.document
    }

    pub fn history(&self) -> &CommandHistory {
        &self.history
    }

    pub fn revision(&self) -> u64 {
        self.document.revision
    }

    pub fn pcad_v1(&self) -> &str {
        &self.pcad_v1
    }

    pub fn tess_lin_deflection_mm(&self) -> f64 {
        self.tess_lin_deflection_mm
    }

    pub fn tess_ang_deflection_rad(&self) -> f64 {
        self.tess_ang_deflection_rad
    }

    /// Evaluates this deferred part into a live OCCT [`CadWorkspace`] if OCCT is available.
    pub fn upgrade_to_live(&self) -> Result<CadWorkspace, String> {
        CadWorkspace::load_from_pcad_str(
            self.part_id.clone(),
            self.preset,
            &self.pcad_v1,
            self.tess_lin_deflection_mm,
            self.tess_ang_deflection_rad,
        )
    }

    pub fn state_digest(&self) -> [u8; 32] {
        compute_cad_part_digest(
            &self.part_id,
            self.preset,
            self.tess_lin_deflection_mm,
            self.tess_ang_deflection_rad,
            &self.pcad_v1,
        )
    }
}

/// Active parametric CAD part held by `DesktopStudioApp`.
///
/// Holds a live OCCT [`CadWorkspace`] whenever the native OCCT library is present, and degrades
/// gracefully to a validated [`DeferredCadPart`] when opening a project on a host without OCCT.
pub enum ActiveCadPart {
    Live(Box<CadWorkspace>),
    Deferred(DeferredCadPart),
}

impl ActiveCadPart {
    pub fn live(workspace: CadWorkspace) -> Self {
        Self::Live(Box::new(workspace))
    }

    pub fn deferred(part: DeferredCadPart) -> Self {
        Self::Deferred(part)
    }

    /// Restores an [`ActiveCadPart`] from persisted metadata and `PCAD_V1` text.
    ///
    /// Always validates the `PCAD_V1` document fail-closed in pure Rust first. When the native
    /// OCCT library is available, evaluates it via [`OcctPartSession::load_from_str`] into
    /// [`Self::Live`]; when OCCT is absent, preserves the validated [`Self::Deferred`] part
    /// without panicking.
    pub fn restore_from_pcad_str(
        part_id: impl Into<String>,
        preset: Option<OcctBrepPreset>,
        pcad_v1: &str,
        tess_lin_deflection_mm: f64,
        tess_ang_deflection_rad: f64,
    ) -> Result<Self, String> {
        Self::restore_from_pcad_str_with_occt(
            part_id,
            preset,
            pcad_v1,
            tess_lin_deflection_mm,
            tess_ang_deflection_rad,
            is_occt_available(),
        )
    }

    pub(crate) fn restore_from_pcad_str_with_occt(
        part_id: impl Into<String>,
        preset: Option<OcctBrepPreset>,
        pcad_v1: &str,
        tess_lin_deflection_mm: f64,
        tess_ang_deflection_rad: f64,
        allow_live_occt: bool,
    ) -> Result<Self, String> {
        let part_id = part_id.into();
        let deferred = DeferredCadPart::from_pcad_str(
            part_id.clone(),
            preset,
            pcad_v1,
            tess_lin_deflection_mm,
            tess_ang_deflection_rad,
        )?;
        if allow_live_occt && is_occt_available() {
            let ws = CadWorkspace::load_from_pcad_str(
                part_id,
                preset,
                pcad_v1,
                tess_lin_deflection_mm,
                tess_ang_deflection_rad,
            )?;
            Ok(Self::Live(Box::new(ws)))
        } else {
            Ok(Self::Deferred(deferred))
        }
    }

    pub fn is_live(&self) -> bool {
        matches!(self, Self::Live(_))
    }

    pub fn as_live(&self) -> Option<&CadWorkspace> {
        match self {
            Self::Live(ws) => Some(ws.as_ref()),
            Self::Deferred(_) => None,
        }
    }

    pub fn as_live_mut(&mut self) -> Option<&mut CadWorkspace> {
        match self {
            Self::Live(ws) => Some(ws.as_mut()),
            Self::Deferred(_) => None,
        }
    }

    pub fn as_deferred(&self) -> Option<&DeferredCadPart> {
        match self {
            Self::Live(_) => None,
            Self::Deferred(part) => Some(part),
        }
    }

    pub fn part_id(&self) -> &str {
        match self {
            Self::Live(ws) => ws.part_id(),
            Self::Deferred(part) => part.part_id(),
        }
    }

    pub fn preset(&self) -> Option<OcctBrepPreset> {
        match self {
            Self::Live(ws) => ws.preset(),
            Self::Deferred(part) => part.preset(),
        }
    }

    pub fn document(&self) -> &PartDocument {
        match self {
            Self::Live(ws) => ws.occt_session().document(),
            Self::Deferred(part) => part.document(),
        }
    }

    pub fn named_dimensions(&self) -> Vec<CadDimension> {
        named_dimensions(self.document())
    }

    pub fn history(&self) -> &CommandHistory {
        match self {
            Self::Live(ws) => ws.occt_session().history(),
            Self::Deferred(part) => part.history(),
        }
    }

    pub fn revision(&self) -> u64 {
        match self {
            Self::Live(ws) => ws.revision(),
            Self::Deferred(part) => part.revision(),
        }
    }

    pub fn tess_lin_deflection_mm(&self) -> f64 {
        match self {
            Self::Live(ws) => ws.tess_lin_deflection_mm(),
            Self::Deferred(part) => part.tess_lin_deflection_mm(),
        }
    }

    pub fn tess_ang_deflection_rad(&self) -> f64 {
        match self {
            Self::Live(ws) => ws.tess_ang_deflection_rad(),
            Self::Deferred(part) => part.tess_ang_deflection_rad(),
        }
    }

    pub fn save_pcad_string(&self) -> Result<String, String> {
        match self {
            Self::Live(ws) => ws.save_pcad_string(),
            Self::Deferred(part) => Ok(part.pcad_v1().to_string()),
        }
    }

    pub fn state_digest(&self) -> Result<[u8; 32], String> {
        match self {
            Self::Live(ws) => ws.state_digest(),
            Self::Deferred(part) => Ok(part.state_digest()),
        }
    }
}

/// Sanitizes a part/preset identifier for ISO-10303-21 STEP string literals.
fn sanitize_step_name(part_id: &str) -> String {
    let sanitized: String = part_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if sanitized.is_empty() {
        "part".to_string()
    } else {
        sanitized
    }
}

/// Consumes one ISO-10303-21 single-quoted string literal (`'...'` with `''` escapes) starting
/// at `bytes[idx] == b'\''`, returning the index immediately after the closing `'`.
fn scan_step_string_literal(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes.get(start) != Some(&b'\'') {
        return None;
    }
    let mut i = start + 1;
    while i < bytes.len() {
        if bytes[i] == b'\'' {
            if bytes.get(i + 1) == Some(&b'\'') {
                i += 2;
                continue;
            }
            return Some(i + 1);
        }
        i += 1;
    }
    None
}

/// Replaces the leading `replacement_args.len()` string arguments of every top-level STEP entity
/// matching `= <entity_keyword>(` (whitespace-tolerant).
fn replace_step_entity_leading_strings(
    step_text: &str,
    entity_keyword: &str,
    replacement_args: &[&str],
) -> (String, usize) {
    let bytes = step_text.as_bytes();
    let kw_len = entity_keyword.len();
    let mut out = String::with_capacity(step_text.len() + 64);
    let mut cursor = 0usize;
    let mut search_from = 0usize;
    let mut replaced = 0usize;

    while let Some(rel) = step_text[search_from..].find(entity_keyword) {
        let kw_start = search_from + rel;
        let kw_end = kw_start + kw_len;

        // Require `=` (ignoring ASCII whitespace) immediately before the entity keyword so we
        // never touch comments or longer entity identifiers.
        let mut prev = kw_start;
        while prev > 0 && bytes[prev - 1].is_ascii_whitespace() {
            prev -= 1;
        }
        let preceded_by_eq = prev > 0 && bytes[prev - 1] == b'=';

        // Require `(` (ignoring ASCII whitespace) immediately after the entity keyword.
        let mut paren = kw_end;
        while paren < bytes.len() && bytes[paren].is_ascii_whitespace() {
            paren += 1;
        }
        if !preceded_by_eq || bytes.get(paren) != Some(&b'(') {
            search_from = kw_end;
            continue;
        }

        // Parse the first `replacement_args.len()` comma-separated STEP string literals.
        let args_start = paren + 1;
        let mut p = args_start;
        let mut ok = true;
        for arg_idx in 0..replacement_args.len() {
            while p < bytes.len() && bytes[p].is_ascii_whitespace() {
                p += 1;
            }
            let Some(after_str) = scan_step_string_literal(bytes, p) else {
                ok = false;
                break;
            };
            p = after_str;
            if arg_idx + 1 < replacement_args.len() {
                while p < bytes.len() && bytes[p].is_ascii_whitespace() {
                    p += 1;
                }
                if bytes.get(p) != Some(&b',') {
                    ok = false;
                    break;
                }
                p += 1;
            }
        }
        if !ok {
            search_from = kw_end;
            continue;
        }

        out.push_str(&step_text[cursor..args_start]);
        for (i, arg) in replacement_args.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push('\'');
            out.push_str(arg);
            out.push('\'');
        }
        cursor = p;
        search_from = p;
        replaced += 1;
    }

    out.push_str(&step_text[cursor..]);
    (out, replaced)
}

/// Tags an OCCT-exported STEP AP214 document with the sanitized `part_id` on its
/// `MANIFOLD_SOLID_BREP` and `PRODUCT` entities.
pub fn tag_step_part_name(step_text: &str, part_id: &str) -> Result<String, String> {
    let safe = sanitize_step_name(part_id);
    let (with_solid, msb_count) =
        replace_step_entity_leading_strings(step_text, "MANIFOLD_SOLID_BREP", &[&safe]);
    if msb_count == 0 {
        return Err(
            "OCCT STEP AP214 output does not contain a MANIFOLD_SOLID_BREP entity to tag".into(),
        );
    }
    let (with_product, _) =
        replace_step_entity_leading_strings(&with_solid, "PRODUCT", &[&safe, &safe]);
    Ok(with_product)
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

fn validate_occt_studio_dims_and_fillet(cad: &CadStudioState) -> Result<([f64; 3], f64), String> {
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

fn generate_fixed_contour_pocket_cam(
    dims_mm: [f64; 3],
    mass: OcctMassProps,
) -> Result<(BrepCamPlan, BackplotReport), String> {
    // Matches the pre-GAP-09 `execute_real_cad_gcode` minimum stock floors (`20x20x10 mm`).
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

/// OCCT B-rep `occt_filleted_bracket`: extruded L-bracket with exact dimensions & exact corner fillets.
fn build_occt_filleted_bracket_session(
    dims_mm: [f64; 3],
    fillet_r_mm: f64,
    cfg: ParametricConfig,
) -> Result<OcctPartSession, String> {
    let [w, d, h] = dims_mm;
    let tx = w * 0.36;
    let tz = h * 0.36;

    if fillet_r_mm > 0.0 && fillet_r_mm >= 0.49 * tx.min(tz) {
        return Err(format!(
            "occt_filleted_bracket fillet radius {fillet_r_mm:.3} mm exceeds L-leg thickness limit ({:.3} mm)",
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
            // Only the four named dimensions size the profile. A distance derived from them, such
            // as `w - tx`, would contradict every later edit of `w` or `tx`.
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
                SketchConstraint::Vertical { p1: 3, p2: 4 },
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

/// OCCT B-rep `occt_flanged_plate`: stepped rectangular flange + centered rectangular raised pad
/// with exact dimensions & exact vertical corner fillets.
fn build_occt_flanged_plate_session(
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
            "occt_flanged_plate fillet radius {fillet_r_mm:.3} mm exceeds raised pad width/depth limit ({:.3} mm)",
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

/// OCCT B-rep `occt_chamfered_block`: rectangular block with exact dimensions and planar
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
            "occt_chamfered_block chamfer distance {chamfer_mm:.3} mm exceeds half min XY ({:.3} mm)",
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

/// OCCT B-rep `flanged_bracket_brep`: multi-feature flanged bracket (base flange +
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

/// OCCT B-rep `boss_flanged_plate`: base flange + central through-bore + 4 corner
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

    #[test]
    fn late_mass_check_can_reject_a_valid_larger_shape_without_losing_redo() {
        let mut part = CadWorkspace::from_occt_brep_preset(
            OcctBrepPreset::ChamferedBlock,
            &CadStudioState::default(),
        )
        .unwrap();
        let d = part
            .named_dimensions()
            .into_iter()
            .find(|d| d.key == "h")
            .unwrap();
        part.edit_named_dimension(&d.key, d.value_mm + 10.).unwrap();
        let accepted = part.mass_properties().unwrap().volume_mm3;
        part.undo().unwrap();
        let before = part.mass_properties().unwrap().volume_mm3;
        let session = part.occt_session();
        let version = part.state_digest().unwrap();
        let revisions = session.feature_revisions().clone();
        let stats = session.last_regen_stats().unwrap().clone();
        let history = session.history().entries().as_ptr();
        let error = part
            .occt_session_mut()
            .edit_dimension_checked(d.feature, &d.name, d.value_mm + 5., |candidate| {
                let shape = candidate.final_shape().unwrap();
                assert!(shape.is_valid()?);
                assert_eq!(shape.counts()?.solids, 1);
                if shape.mass_properties()?.volume_mm3 > before {
                    return Err(ParametricError::geometry("volume increased"));
                }
                Ok(())
            })
            .unwrap_err();
        assert!(error.to_string().contains("volume increased"), "{error}");
        assert_eq!(part.state_digest().unwrap(), version);
        let session = part.occt_session();
        assert_eq!(session.last_regen_stats(), Some(&stats));
        assert_eq!(session.feature_revisions(), &revisions);
        assert_eq!(session.history().entries().as_ptr(), history);
        assert_eq!(part.mass_properties().unwrap().volume_mm3, before);
        part.redo().unwrap();
        assert_eq!(part.mass_properties().unwrap().volume_mm3, accepted);
    }

    #[test]
    fn legacy_cad_preset_wraps_modulo_three() {
        assert_eq!(CadPreset::from_index(0), CadPreset::FilletedBracket);
        assert_eq!(CadPreset::from_index(1), CadPreset::FlangedPlate);
        assert_eq!(CadPreset::from_index(2), CadPreset::ChamferedBlock);
        assert_eq!(CadPreset::from_index(3), CadPreset::FilletedBracket);
        assert_eq!(CadPreset::from_index(4), CadPreset::FlangedPlate);
        assert_eq!(CadPreset::from_index(5), CadPreset::ChamferedBlock);
    }

    #[test]
    fn step_part_name_tagging_sets_manifold_solid_brep_and_product() {
        let sample = "ISO-10303-21;\nDATA;\n\
            #5 = PRODUCT('Open CASCADE STEP translator 7.8 1','Open CASCADE STEP translator 7.8 1','',(#8));\n\
            #10 = MANIFOLD_SOLID_BREP('',#11);\n\
            ENDSEC;\nEND-ISO-10303-21;\n";
        let tagged = tag_step_part_name(sample, "flanged_bracket_brep").expect("tag STEP");
        assert!(
            tagged.contains("#5 = PRODUCT('flanged_bracket_brep','flanged_bracket_brep','',(#8));")
        );
        assert!(tagged.contains("#10 = MANIFOLD_SOLID_BREP('flanged_bracket_brep',#11);"));
        assert!(tag_step_part_name("ISO-10303-21;\nDATA;\nENDSEC;\n", "x").is_err());
    }

    #[test]
    fn occt_brep_presets_build_exact_with_occt_or_fail_closed_without_it() {
        let cad = CadStudioState::default();
        if !is_occt_available() {
            for preset in OcctBrepPreset::ALL {
                let err = CadWorkspace::from_occt_brep_preset(preset, &cad)
                    .err()
                    .expect("OCCT B-rep preset must fail closed without OCCT");
                assert!(
                    err.contains("OCCT"),
                    "error for `{}` must mention OCCT, got: {err}",
                    preset.name()
                );
            }
            return;
        }

        let views = [ViewKind::Top, ViewKind::Front, ViewKind::Right];
        let dxf_opts = OcctProjectionOptions::default();

        for preset in OcctBrepPreset::ALL {
            let ws = CadWorkspace::from_occt_brep_preset(preset, &cad)
                .unwrap_or_else(|e| panic!("OCCT preset `{}` failed: {e}", preset.name()));
            let cam_opts = ws.recommended_cam_options().unwrap();
            let deliv = ws
                .generate_all_deliverables(&views, &dxf_opts, &cam_opts)
                .unwrap_or_else(|e| panic!("deliverables `{}` failed: {e}", preset.name()));

            // Exact dimensions: default [0.24, 0.14, 0.08] m Y-up -> [240, 80, 140] mm Z-up
            let ext = [
                deliv.mass_props.bbox_max[0] - deliv.mass_props.bbox_min[0],
                deliv.mass_props.bbox_max[1] - deliv.mass_props.bbox_min[1],
                deliv.mass_props.bbox_max[2] - deliv.mass_props.bbox_min[2],
            ];
            for (axis, (&got, exp)) in ext.iter().zip([240.0, 80.0, 140.0]).enumerate() {
                assert!(
                    (got - exp).abs() < 1e-3,
                    "preset `{}` bbox extent[{axis}]={got} != {exp}",
                    preset.name()
                );
            }

            // STEP AP214 must contain the preset name in MANIFOLD_SOLID_BREP and PRODUCT
            assert!(
                deliv
                    .step
                    .step_text
                    .contains(&format!("MANIFOLD_SOLID_BREP('{}'", preset.name())),
                "preset `{}` STEP missing MANIFOLD_SOLID_BREP part name",
                preset.name()
            );
            assert!(
                deliv.step.step_text.contains(&format!(
                    "PRODUCT('{}','{}'",
                    preset.name(),
                    preset.name()
                )),
                "preset `{}` STEP missing PRODUCT part name",
                preset.name()
            );

            // Real tessellated mesh counts (never faces * 2 or B-rep vertex count)
            assert_eq!(deliv.stl.triangle_count, deliv.visbuffer_mesh.indices.len());
            assert_eq!(deliv.stl.vertex_count, deliv.visbuffer_mesh.positions.len());

            if preset == OcctBrepPreset::ChamferedBlock {
                assert!(
                    !deliv.step.step_text.contains("CYLINDRICAL_SURFACE("),
                    "occt_chamfered_block must not contain CYLINDRICAL_SURFACE"
                );
                let w = f64::from(cad.dims_m[0]) * 1000.0;
                let d = f64::from(cad.dims_m[2]) * 1000.0;
                let h = f64::from(cad.dims_m[1]) * 1000.0;
                let c = f64::from(cad.fillet_r_m) * 1000.0;
                let expected_vol = (w * d - 2.0 * c * c) * h;
                assert!(
                    (deliv.mass_props.volume_mm3 - expected_vol).abs() < 1e-4,
                    "occt_chamfered_block vol={} vs exact {expected_vol}",
                    deliv.mass_props.volume_mm3
                );
            }

            assert_eq!(deliv.cam.mode, preset.default_cam_mode());
            if preset.is_multi_feature() {
                assert!(
                    deliv.cam.plan.gcode.contains("G81") || deliv.cam.plan.gcode.contains("G83"),
                    "multi-feature OCCT preset `{}` must emit G81/G83 drill cycle",
                    preset.name()
                );
            }
        }

        // Verify no silent clamping: unbuildable fillet radius returns Err
        let invalid_fillet = CadStudioState {
            dims_m: [0.02, 0.02, 0.02],
            fillet_r_m: 0.012,
            ..CadStudioState::default()
        };
        assert!(
            CadWorkspace::from_occt_brep_preset(
                OcctBrepPreset::FlangedBracketBrep,
                &invalid_fillet
            )
            .is_err()
        );
    }
}
