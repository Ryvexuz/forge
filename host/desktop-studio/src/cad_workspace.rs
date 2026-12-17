//! Single-truth CAD Studio workspace backed by ONE parametric `OcctPartSession` + live `OcctShape`.
//!
//! All five CAD Studio outputs derive from the exact same regenerated OCCT B-rep solid:
//! 1. GPU VisBuffer `SourceMesh` (converted `mm`/Z-up -> `m`/Y-up centered, preserving right-handed winding)
//! 2. Binary STL bytes (from the exact same `OcctTessellation`, in `mm`/Z-up)
//! 3. STEP AP214 export (`OcctShape::to_step_bytes`, re-importable into OCCT with matching volume)
//! 4. Orthographic DXF R12 engineering drawing (`assemblies_drawings::generate_occt_drawing_dxf`)
//! 5. B-rep feature-driven RS-274 CAM G-code + exact OCCT backplot (`cam::extract_cam_plan_from_occt`)

use std::collections::BTreeMap;

use adaptive_geom::SourceMesh;
use assemblies_drawings::{
    DrawingSheet, OcctProjectionOptions, ViewKind, generate_occt_drawing_dxf,
};
use asset_db::AssetKind;
use brep_kernel::brep::TopoRole;
use brep_kernel::occt_native::{
    OcctMassProps, OcctShape, OcctShapeCounts, OcctTessellation, StepWriteSchema, StepWriteUnit,
};
use cam::{
    BackplotConfig, BackplotReport, BrepCamOptions, BrepCamPlan, extract_cam_plan_from_occt,
    simulate_and_verify_gcode_against_occt,
};
use live_link::{LengthUnit, LiveDocument, MaterialSpec, PartGeometry, SpatialFrame, UpAxis};
use parametric_cad::history::Command;
use parametric_cad::model::{
    CircleSketchSpec, DimensionAxis, EdgeSelector, ExtrudeCutSpec, ExtrudeSpec, FeatureId,
    FeatureKind, FeatureNode, FilletSetSpec, HoleSpec, SemanticRef, SketchConstraint, SketchPlane,
    SketchPoint, SketchSegment, SketchSpec,
};
use parametric_cad::occt::{FlangedBracketParams, OcctPartSession, build_flanged_bracket_commands};
use parametric_cad::settings::ParametricConfig;
use parametric_cad::transaction::PartSession;

use crate::studio_shell::CadStudioState;

/// Default linear tessellation deflection (mm) for CAD Studio single-truth VisBuffer & STL output.
pub const DEFAULT_CAD_TESS_LIN_DEFLECTION_MM: f64 = 0.02;
/// Default angular tessellation deflection (rad) for CAD Studio single-truth VisBuffer & STL output.
pub const DEFAULT_CAD_TESS_ANG_DEFLECTION_RAD: f64 = 0.10;

/// STEP AP214 artifact generated directly from the live `OcctShape`.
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
    pub signed_volume_mm3: f64,
}

/// Orthographic DXF R12 engineering drawing generated directly from the live `OcctShape`.
#[derive(Debug, Clone)]
pub struct CadDxfArtifact {
    pub part_id: String,
    pub sheet: DrawingSheet,
    pub dxf_text: String,
}

/// B-rep feature-driven CAM plan + exact OCCT B-rep backplot report.
#[derive(Debug, Clone)]
pub struct CadCamArtifact {
    pub part_id: String,
    pub plan: BrepCamPlan,
    pub backplot: BackplotReport,
}

/// All five synchronized deliverables produced from ONE `CadWorkspace` (`OcctPartSession` + `OcctShape`).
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

/// Single-truth CAD Studio workspace wrapping ONE parametric `OcctPartSession` + live `OcctShape`.
pub struct CadWorkspace {
    part_id: String,
    session: OcctPartSession,
    tess_lin_deflection_mm: f64,
    tess_ang_deflection_rad: f64,
}

impl CadWorkspace {
    /// Creates a single-truth CAD workspace with the canonical multi-feature flanged bracket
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
            session,
            tess_lin_deflection_mm: DEFAULT_CAD_TESS_LIN_DEFLECTION_MM,
            tess_ang_deflection_rad: DEFAULT_CAD_TESS_ANG_DEFLECTION_RAD,
        })
    }

    /// Wraps an already-constructed `OcctPartSession` as the single source of truth.
    pub fn from_occt_session(part_id: impl Into<String>, session: OcctPartSession) -> Self {
        Self {
            part_id: part_id.into(),
            session,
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
    /// (`solid_kind_idx % 3`, `dims_m`, `fillet_r_m`), replacing all legacy split-brain geometry paths.
    pub fn from_cad_studio_state(cad: &CadStudioState) -> Result<Self, String> {
        let part_id = cad.solid_name().to_string();
        let dims_mm = SpatialFrame::rigid_body()
            .convert_dimensions(SpatialFrame::cad_brep(), cad.dims_m.map(f64::from))
            .map_err(|e| e.to_string())?;
        let fillet_r_mm = LengthUnit::Millimeters.from_meters(f64::from(cad.fillet_r_m));
        if !fillet_r_mm.is_finite() || fillet_r_mm < 0.0 {
            return Err("invalid fillet radius".into());
        }
        let min_xy = dims_mm[0].min(dims_mm[1]);
        if fillet_r_mm > 0.0 && fillet_r_mm >= 0.45 * min_xy {
            return Err("unsupported fillet radius".into());
        }

        let cfg = ParametricConfig::default_config().map_err(|e| e.to_string())?;
        let session = match cad.solid_kind_idx % 3 {
            0 => build_bracket_session_from_dims(dims_mm, fillet_r_mm, cfg)?,
            1 => build_flanged_plate_session(dims_mm, fillet_r_mm, cfg)?,
            _ => build_block_session(dims_mm, fillet_r_mm, cfg)?,
        };
        Ok(Self::from_occt_session(part_id, session))
    }

    pub fn part_id(&self) -> &str {
        &self.part_id
    }

    pub fn session(&self) -> &OcctPartSession {
        &self.session
    }

    pub fn session_mut(&mut self) -> &mut OcctPartSession {
        &mut self.session
    }

    pub fn revision(&self) -> u64 {
        self.session.revision()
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

    /// Returns the single live regenerated `OcctShape` driving all five CAD Studio outputs.
    pub fn shape(&self) -> Result<&OcctShape, String> {
        self.session.final_shape().ok_or_else(|| {
            format!(
                "CAD workspace `{}` has no regenerated OCCT solid",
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

    /// Tessellates the live `OcctShape` once in `mm`/Z-up (shared by VisBuffer and STL).
    pub fn tessellate(&self) -> Result<OcctTessellation, String> {
        self.session
            .tessellate(self.tess_lin_deflection_mm, self.tess_ang_deflection_rad)
            .map_err(|e| format!("OCCT tessellation failed: {e}"))
    }

    /// Output 1: Builds the GPU VisBuffer `SourceMesh` directly from the live `OcctShape` tessellation.
    ///
    /// Converts coordinates from `SpatialFrame::cad_brep()` (`mm`, Z-up) to `SpatialFrame::rigid_body()`
    /// (`m`, Y-up, centered at the B-rep bounding-box center). Because `ZUp -> YUp` is a proper `+1`
    /// determinant rotation `(x, y, z) -> (x, z, -y)`, triangle winding remains outward-facing and
    /// signed volume in `m^3` matches `OcctTessellation::signed_volume_mm3() * 1e-9`.
    pub fn build_visbuffer_mesh(&self) -> Result<SourceMesh, String> {
        let mass = self.mass_properties()?;
        let tess = self.tessellate()?;
        occt_tessellation_to_visbuffer_mesh(&tess, mass.bbox_min, mass.bbox_max)
    }

    /// Output 2: Exports little-endian binary STL directly from the live `OcctShape` tessellation (`mm`/Z-up).
    pub fn export_stl(&self) -> Result<CadStlArtifact, String> {
        let tess = self.tessellate()?;
        let signed_volume_mm3 = tess.signed_volume_mm3();
        let stl_bytes = tess.to_binary_stl();
        Ok(CadStlArtifact {
            part_id: self.part_id.clone(),
            stl_bytes,
            triangle_count: tess.triangles.len(),
            vertex_count: tess.vertices.len(),
            signed_volume_mm3,
        })
    }

    /// Output 3: Exports STEP AP214 directly from the live `OcctShape` (`mm`/Z-up).
    pub fn export_step_ap214(&self) -> Result<CadStepArtifact, String> {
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

    /// Output 5: Extracts B-rep CAM features, generates RS-274 G-code (`FaceMill`, `Drill` `G81`/`G83`,
    /// `Pocket2D`, `Contour2D`), and verifies 0 gouges / 0 rapid crashes against the exact `OcctShape`.
    pub fn export_cam_gcode(&self, opts: &BrepCamOptions) -> Result<CadCamArtifact, String> {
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
            plan,
            backplot,
        })
    }

    /// Generates all five synchronized CAD Studio deliverables from the single live `OcctShape`.
    pub fn generate_all_deliverables(
        &self,
        views: &[ViewKind],
        dxf_opts: &OcctProjectionOptions,
        cam_opts: &BrepCamOptions,
    ) -> Result<CadAllDeliverables, String> {
        let mass_props = self.mass_properties()?;
        let counts = self.counts()?;
        let tess = self.tessellate()?;
        let visbuffer_mesh =
            occt_tessellation_to_visbuffer_mesh(&tess, mass_props.bbox_min, mass_props.bbox_max)?;
        let stl = CadStlArtifact {
            part_id: self.part_id.clone(),
            stl_bytes: tess.to_binary_stl(),
            triangle_count: tess.triangles.len(),
            vertex_count: tess.vertices.len(),
            signed_volume_mm3: tess.signed_volume_mm3(),
        };
        let step = self.export_step_ap214()?;
        let dxf = self.export_dxf_r12(views, dxf_opts)?;
        let cam = self.export_cam_gcode(cam_opts)?;
        Ok(CadAllDeliverables {
            part_id: self.part_id.clone(),
            revision: self.session.revision(),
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
        stl_meta.insert("engine".into(), "brep-kernel::occt_native".into());
        stl_meta.insert("part".into(), part_id.clone());
        stl_meta.insert("unit".into(), "mm".into());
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
        nc_meta.insert("engine".into(), "cam::brep_cam+occt_backplot".into());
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
    let dz = (mass.bbox_max[2] - mass.bbox_min[2]).max(1.0);
    let mut opts = BrepCamOptions::default();
    if dz > 40.0 {
        opts.stepdown_mm = (dz * 0.25).clamp(2.5, 25.0);
    }
    Ok(opts)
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

/// Parses a little-endian binary STL buffer and returns `(triangle_count, signed_volume_mm3, bbox_min, bbox_max)`.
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

fn build_bracket_session_from_dims(
    dims_mm: [f64; 3],
    fillet_r_mm: f64,
    cfg: ParametricConfig,
) -> Result<OcctPartSession, String> {
    let w = dims_mm[0].max(40.0);
    let d = dims_mm[1].max(40.0);
    let total_h = dims_mm[2].max(16.0);
    let min_xy = w.min(d);

    let flange_t = (total_h * 0.40).max(6.0);
    let boss_h = (total_h - flange_t).max(6.0);
    let boss_r = (min_xy * 0.24).clamp(8.0, min_xy * 0.32);
    let bore_r = (boss_r * 0.45).clamp(3.0, boss_r - 3.0);
    let hole_r = (min_xy * 0.055).clamp(2.0, 5.5);
    let max_inset = ((min_xy * 0.5 - boss_r - hole_r - 4.0) * 0.5).max(hole_r + 3.0);
    let hole_inset = (min_xy * 0.16).clamp(hole_r + 3.0, max_inset.max(hole_r + 3.0));
    let max_fillet = (min_xy * 0.5 - boss_r - hole_r - hole_inset)
        .min(boss_h * 0.4)
        .min(flange_t * 0.4)
        .clamp(0.5, 4.0);
    let use_fillet = fillet_r_mm > 0.01;
    let clamped_fillet = if use_fillet {
        fillet_r_mm.clamp(0.5, max_fillet)
    } else {
        1.0
    };

    let params = FlangedBracketParams {
        flange_width_mm: w,
        flange_depth_mm: d,
        flange_thickness_mm: flange_t,
        boss_radius_mm: boss_r,
        boss_height_mm: boss_h,
        bore_radius_mm: bore_r,
        mount_hole_radius_mm: hole_r,
        mount_hole_inset_mm: hole_inset,
        fillet_radius_mm: clamped_fillet,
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

fn rect_sketch_node(id: FeatureId, w: f64, d: f64) -> FeatureNode {
    FeatureNode {
        id,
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
                    x: w,
                    y: 0.0,
                },
                SketchPoint { id: 2, x: w, y: d },
                SketchPoint {
                    id: 3,
                    x: 0.0,
                    y: d,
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

fn build_flanged_plate_session(
    dims_mm: [f64; 3],
    fillet_r_mm: f64,
    cfg: ParametricConfig,
) -> Result<OcctPartSession, String> {
    let w = dims_mm[0].max(40.0);
    let d = dims_mm[1].max(40.0);
    let h = dims_mm[2].max(6.0);
    let min_xy = w.min(d);
    let bore_r = (min_xy * 0.16).clamp(4.0, min_xy * 0.24);
    let hole_r = (min_xy * 0.055).clamp(2.0, 5.5);
    let inset = (min_xy * 0.16).max(hole_r + 3.0);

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

    if fillet_r_mm > 0.01 {
        let clamped = fillet_r_mm
            .min((inset - hole_r - 1.5).max(0.5))
            .min(min_xy * 0.2);
        cmds.push(Command::AddFeature(FeatureNode {
            id: FeatureId(6),
            kind: FeatureKind::FilletSet(FilletSetSpec {
                target_solid: FeatureId(5),
                selector: EdgeSelector::PrismSideEdges {
                    prism_feature: FeatureId(2),
                },
                radius_mm: clamped,
                radius_dim_name: Some("fillet_r".into()),
            }),
        }));
    }

    for cmd in cmds {
        session.apply_command(cmd).map_err(|e| e.to_string())?;
    }
    Ok(session)
}

fn build_block_session(
    dims_mm: [f64; 3],
    fillet_r_mm: f64,
    cfg: ParametricConfig,
) -> Result<OcctPartSession, String> {
    let w = dims_mm[0].max(10.0);
    let d = dims_mm[1].max(10.0);
    let h = dims_mm[2].max(4.0);
    let min_xy = w.min(d);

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

    if fillet_r_mm > 0.01 {
        let clamped = fillet_r_mm.min(min_xy * 0.35);
        cmds.push(Command::AddFeature(FeatureNode {
            id: FeatureId(3),
            kind: FeatureKind::FilletSet(FilletSetSpec {
                target_solid: FeatureId(2),
                selector: EdgeSelector::PrismSideEdges {
                    prism_feature: FeatureId(2),
                },
                radius_mm: clamped,
                radius_dim_name: Some("fillet_r".into()),
            }),
        }));
    }

    for cmd in cmds {
        session.apply_command(cmd).map_err(|e| e.to_string())?;
    }
    Ok(session)
}
