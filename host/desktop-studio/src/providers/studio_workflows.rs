//! Real Desktop Studio domain workflows (CAD/CAM, EDA, GIS, Audio DSP) reused by `CapabilityPipeline` & UI.

use std::collections::BTreeMap;
use std::f64::consts::TAU;
use std::fmt::Write as _;

use crate::cad_workspace::{
    CadStepArtifact, CadWorkspace, CamPlanMode, OcctBrepPreset, StlExportOptions,
};
use adaptive_geom::{ParametricSolidKind, SourceMesh};
use assemblies_drawings::{OcctProjectionOptions, ViewKind};
use asset_db::{AssetDb, AssetKind};
use audio_dsp::block::Block;
use audio_dsp::effect::{BiquadEffect, DelayEffect, GainEffect};
use audio_dsp::graph::{MixerGraph, NodeId, NodeKind};
use audio_dsp::midi::{MidiNote, schedule_notes, tick_to_sample};
use audio_dsp::processor::Processor;
use audio_dsp::sink::{NullSink, Sink};
use brep_kernel::brep::{Axis, EdgePredicate, Solid};
use brep_kernel::config::{BrepConfig, BrepLimits};
use brep_kernel::fillet::fillet_edge;
use brep_kernel::step::export_step_solid;
use cam::{
    BackplotConfig, BackplotReport, ContourSide, CuttingParams, Operation, PocketStrategy,
    Polygon2D, StockSpec, ToolSpec, export_gcode_rs274, generate_toolpath,
    simulate_and_verify_gcode,
};
use eda_pcb::{
    DesignRules, FootprintPlacement, Layer, Netlist, PadDef, PadLayers, PadShape, PcbBoard,
    PinDirection, PinRef, Schematic, SchematicComponent, SchematicNet, SchematicPin,
    compile_netlist, export_fab_files, run_drc,
};
use gis_core::{Crs, DemGrid, LonLat, UtmCoord, reproject_point, wgs84_to_utm};
use live_link::{
    LengthUnit, LiveDocument, MaterialSpec, PartGeometry, PlayableLevel, SpatialFrame, export_binary_stl_bytes,
};
use crate::studio_shell::{AudioMasterFx, AudioPatternState, CadStudioState, EdaStudioState, GeoStudioState};

pub fn default_brep_config() -> Result<BrepConfig, String> {
    BrepConfig::from_limits(BrepLimits {
        max_input_bytes: 4_194_304,
        max_output_bytes: 16_777_216,
        max_entities: 65_536,
        max_faces: 4_096,
        max_edges: 16_384,
        max_vertices: 16_384,
        max_nurbs_degree: 12,
        max_nurbs_poles: 256,
        coord_abs_max_mm: 1.0e6,
        length_min_mm: 1.0e-4,
        length_max_mm: 1.0e5,
        radius_min_mm: 1.0e-3,
        radius_max_mm: 1.0e4,
        weight_min: 1.0e-6,
        weight_max: 1.0e6,
        length_tol_mm: 1.0e-5,
        normal_tol: 1.0e-6,
        volume_abs_tol_mm3: 1.0e-4,
        volume_rel_tol: 1.0e-8,
        area_abs_tol_mm2: 1.0e-4,
        area_rel_tol: 1.0e-8,
        seed: 2026_1206,
    })
    .map_err(|e| e.to_string())
}

#[derive(Debug, Clone)]
pub struct CadPipelineResult {
    pub part_id: String,
    pub step_text: String,
    pub face_count: usize,
    pub edge_count: usize,
    pub vertex_count: usize,
    pub volume_m3: f64,
    pub mass_kg: f64,
}

/// Builds a real `brep-kernel` manifold solid in `mm`/Z-up, converts physical bounds via
/// `SpatialFrame::cad_brep()` -> `SpatialFrame::rigid_body()` (`m`/Y-up), exports STEP AP214,
/// and publishes into `LiveDocument`.
pub fn execute_real_cad_solid(
    cad: &mut CadStudioState,
    doc: &mut LiveDocument,
    material: MaterialSpec,
) -> Result<CadPipelineResult, String> {
    execute_real_cad_solid_for_part(cad, doc, None, material)
}

pub(crate) fn execute_real_cad_solid_for_part(
    cad: &mut CadStudioState,
    doc: &mut LiveDocument,
    explicit_part: Option<(&str, [f64; 3])>,
    material: MaterialSpec,
) -> Result<CadPipelineResult, String> {
    let (part_id, dims_mm) = match explicit_part {
        Some((id, dims_mm)) => (id.to_string(), dims_mm),
        None => {
            let dims_mm = SpatialFrame::rigid_body()
                .convert_dimensions(SpatialFrame::cad_brep(), cad.dims_m.map(f64::from))
                .map_err(|e| e.to_string())?;
            (cad.solid_name().to_string(), dims_mm)
        }
    };
    let fillet_r_mm = LengthUnit::Millimeters.from_meters(f64::from(cad.fillet_r_m));
    let cfg = default_brep_config()?;

    let base_solid = Solid::box_mm(dims_mm[0], dims_mm[1], dims_mm[2], &cfg)
        .map_err(|e| format!("brep-kernel box_mm failed: {e}"))?;
    let (solid, geometry) = if fillet_r_mm == 0.0 {
        (base_solid, PartGeometry::RectangularBox)
    } else {
        if !fillet_r_mm.is_finite() || fillet_r_mm <= 0.01
            || fillet_r_mm >= 0.45 * dims_mm[0].min(dims_mm[1])
        {
            return Err("unsupported fillet radius".into());
        }
        let edge = base_solid.select_edge(&EdgePredicate::AxisAlignedThrough {
            axis: Axis::Z,
            coord_a: dims_mm[0],
            coord_b: dims_mm[1],
            tol: cfg.length_tol_mm,
        }).map_err(|e| e.to_string())?;
        let fillet = fillet_edge(&base_solid, edge, fillet_r_mm, &cfg)
            .map_err(|e| format!("brep-kernel fillet: {e}"))?;
        (fillet, PartGeometry::UnsupportedBrep)
    };

    let step_text =
        export_step_solid(&solid, &cfg).map_err(|e| format!("brep-kernel STEP export: {e}"))?;
    let result = publish_cad_solid(doc, part_id, dims_mm, material, geometry, &solid, step_text)?;
    cad.apply_real_brep_metrics(
        result.face_count, result.vertex_count, result.face_count * 2, result.step_text.len(),
    );
    Ok(result)
}

pub(crate) fn publish_cad_solid(
    doc: &mut LiveDocument,
    part_id: String,
    dims_mm: [f64; 3],
    material: MaterialSpec,
    geometry: PartGeometry,
    solid: &Solid,
    step_text: String,
) -> Result<CadPipelineResult, String> {
    let mp = solid
        .mass_properties()
        .map_err(|e| format!("brep-kernel mass_properties failed: {e}"))?;
    let face_count = solid.faces().len();
    let edge_count = solid.edges().len();
    let vertex_count = solid.vertices().len();
    let tri_count = face_count * 2;
    let vol_m3 = LengthUnit::Millimeters.convert_volume(LengthUnit::Meters, mp.volume_mm3);

    let uri = format!("cad://exports/{part_id}.step");
    if let Some(previous) = doc.db.get_by_uri(&uri)
        && (previous.metadata.get("part") != Some(&part_id)
            || !doc.get_part(&part_id).is_some_and(|p| doc.db.dependencies(previous.id) == [p.asset_id]))
    {
        return Err("STEP export URI already belongs to another source".into());
    }
    let rec = doc
        .publish_brep(
            &part_id, dims_mm, material, (vertex_count, tri_count), geometry, step_text.as_bytes(),
        )
        .map_err(|e| e.to_string())?;
    let mut meta = rec.source_metadata();
    meta.insert("origin".into(), "CornerMin".into());
    meta.insert("format".into(), "STEP-AP214".into());
    meta.insert("engine".into(), "brep-kernel".into());
    meta.insert("part".into(), part_id.clone());
    meta.insert("unit".into(), "mm".into());
    meta.insert("up_axis".into(), "Z".into());
    meta.insert("step_faces".into(), face_count.to_string());
    meta.insert("edges".into(), edge_count.to_string());
    meta.insert("verts".into(), vertex_count.to_string());
    meta.insert("tris".into(), tri_count.to_string());
    meta.insert("volume_m3".into(), format!("{vol_m3:.9}"));

    let step_bytes = step_text.as_bytes().to_vec();
    let step_id = doc.db.upsert(&uri, AssetKind::Generic, step_bytes, meta);
    doc.db.add_dependency(step_id, rec.asset_id).map_err(|e| e.to_string())?;

    Ok(CadPipelineResult {
        part_id,
        step_text,
        face_count,
        edge_count,
        vertex_count,
        volume_m3: vol_m3,
        mass_kg: vol_m3 * rec.phys.material.density_kg_m3,
    })
}

#[derive(Debug, Clone)]
pub struct CadCamDeliverableResult {
    pub cad: CadPipelineResult,
    pub stl_bytes: Vec<u8>,
    pub gcode_text: String,
    pub backplot: BackplotReport,
}

/// Generates and backplot-verifies real 2.5D RS-274 CNC G-code using `domains/cad/cam`
/// from `CadStudioState` dimensions (`SpatialFrame::rigid_body()` -> `SpatialFrame::cad_brep()` mm).
pub fn execute_real_cad_gcode(
    cad: &mut CadStudioState,
    doc: &mut LiveDocument,
) -> Result<(String, String, BackplotReport), String> {
    let part_id = cad.solid_name();
    let dims_m = [
        f64::from(cad.dims_m[0]),
        f64::from(cad.dims_m[1]),
        f64::from(cad.dims_m[2]),
    ];
    let dims_mm = SpatialFrame::rigid_body()
        .convert_dimensions(SpatialFrame::cad_brep(), dims_m)
        .map_err(|e| e.to_string())?;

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
        profile: outer_poly,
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

    let bytes = gcode.as_bytes().to_vec();
    cad.last_gcode_bytes = bytes.len();
    let uri = format!("cad://cam/{part_id}.nc");
    let mut meta = BTreeMap::new();
    meta.insert("format".into(), "RS274-GCODE".into());
    meta.insert("engine".into(), "cam::generate_toolpath+backplot".into());
    meta.insert("part".into(), part_id.to_string());
    meta.insert("unit".into(), "mm".into());
    meta.insert("cut_moves".into(), backplot.cut_move_count.to_string());
    meta.insert("rapid_moves".into(), backplot.rapid_move_count.to_string());
    meta.insert("gouge_count".into(), backplot.gouge_count.to_string());
    meta.insert(
        "rapid_crash_count".into(),
        backplot.rapid_crash_count.to_string(),
    );
    meta.insert(
        "removed_volume_mm3".into(),
        format!("{:.3}", backplot.removed_volume_mm3),
    );
    doc.db.upsert(&uri, AssetKind::Generic, bytes, meta);

    Ok((uri, gcode, backplot))
}

/// Executes full real CAD/CAM deliverables: `brep-kernel` B-Rep STEP AP214, binary STL,
/// and `domains/cad/cam` toolpath + RS-274 G-code + backplot verification.
pub fn execute_real_cad_cam_bundle(
    cad: &mut CadStudioState,
    doc: &mut LiveDocument,
    material: MaterialSpec,
) -> Result<CadCamDeliverableResult, String> {
    let cad_res = execute_real_cad_solid(cad, doc, material)?;

    let kind = match cad.solid_kind_idx % 3 {
        0 => ParametricSolidKind::FilletedBracket,
        1 => ParametricSolidKind::FlangedPlate,
        _ => ParametricSolidKind::ChamferedBlock,
    };
    let mesh = SourceMesh::parametric_solid(kind, cad.dims_m, cad.fillet_r_m, 6)?;
    let stl_bytes = export_binary_stl_bytes(&cad_res.part_id, &mesh.positions, &mesh.indices)?;
    cad.last_stl_bytes = stl_bytes.len();
    cad.last_tri_count = mesh.indices.len();
    let stl_uri = format!("cad://mfg/{}.stl", cad_res.part_id);
    let mut stl_meta = BTreeMap::new();
    stl_meta.insert("format".into(), "binary_stl".into());
    stl_meta.insert("tris".into(), mesh.indices.len().to_string());
    doc.db
        .upsert(&stl_uri, AssetKind::Generic, stl_bytes.clone(), stl_meta);

    let (_nc_uri, gcode_text, backplot) = execute_real_cad_gcode(cad, doc)?;

    Ok(CadCamDeliverableResult {
        cad: cad_res,
        stl_bytes,
        gcode_text,
        backplot,
    })
}

fn publish_occt_cad_solid(
    doc: &mut LiveDocument,
    material: MaterialSpec,
    step: &CadStepArtifact,
    mesh_vert_count: usize,
    mesh_tri_count: usize,
) -> Result<CadPipelineResult, String> {
    let dims_mm = [
        (step.mass_props.bbox_max[0] - step.mass_props.bbox_min[0]).max(1e-3),
        (step.mass_props.bbox_max[1] - step.mass_props.bbox_min[1]).max(1e-3),
        (step.mass_props.bbox_max[2] - step.mass_props.bbox_min[2]).max(1e-3),
    ];
    let geometry = if step.counts.faces == 6 && step.counts.edges == 12 && step.counts.vertices == 8
    {
        PartGeometry::RectangularBox
    } else {
        PartGeometry::UnsupportedBrep
    };
    let vol_m3 =
        LengthUnit::Millimeters.convert_volume(LengthUnit::Meters, step.mass_props.volume_mm3);

    let uri = format!("cad://exports/{}.step", step.part_id);
    if let Some(previous) = doc.db.get_by_uri(&uri)
        && (previous.metadata.get("part") != Some(&step.part_id)
            || !doc
                .get_part(&step.part_id)
                .is_some_and(|p| doc.db.dependencies(previous.id) == [p.asset_id]))
    {
        return Err("STEP export URI already belongs to another source".into());
    }
    let rec = doc
        .publish_brep(
            &step.part_id,
            dims_mm,
            material,
            (mesh_vert_count, mesh_tri_count),
            geometry,
            &step.step_bytes,
        )
        .map_err(|e| e.to_string())?;
    let mut meta = rec.source_metadata();
    meta.insert("origin".into(), "CornerMin".into());
    meta.insert("format".into(), "STEP-AP214".into());
    meta.insert("engine".into(), "brep-kernel::occt_native".into());
    meta.insert("part".into(), step.part_id.clone());
    meta.insert("unit".into(), "mm".into());
    meta.insert("up_axis".into(), "Z".into());
    meta.insert("step_faces".into(), step.counts.faces.to_string());
    meta.insert("edges".into(), step.counts.edges.to_string());
    meta.insert("brep_verts".into(), step.counts.vertices.to_string());
    meta.insert("verts".into(), mesh_vert_count.to_string());
    meta.insert("tris".into(), mesh_tri_count.to_string());
    meta.insert("volume_m3".into(), format!("{vol_m3:.9}"));

    let step_id = doc
        .db
        .upsert(&uri, AssetKind::Generic, step.step_bytes.clone(), meta);
    doc.db
        .add_dependency(step_id, rec.asset_id)
        .map_err(|e| e.to_string())?;

    Ok(CadPipelineResult {
        part_id: step.part_id.clone(),
        step_text: step.step_text.clone(),
        face_count: step.counts.faces as usize,
        edge_count: step.counts.edges as usize,
        vertex_count: step.counts.vertices as usize,
        volume_m3: vol_m3,
        mass_kg: vol_m3 * rec.phys.material.density_kg_m3,
    })
}

/// Additive OCCT B-rep single-truth STEP export for an explicit [`OcctBrepPreset`].
///
/// Fails closed with a clear error when OCCT is absent, tags `MANIFOLD_SOLID_BREP` with the
/// preset name, and publishes real tessellated mesh vertex/triangle counts.
pub fn execute_occt_brep_cad_solid(
    preset: OcctBrepPreset,
    cad: &mut CadStudioState,
    doc: &mut LiveDocument,
    material: MaterialSpec,
) -> Result<CadPipelineResult, String> {
    let workspace = CadWorkspace::from_occt_brep_preset(preset, cad)?;
    let step = workspace.export_step_ap214()?;
    let tess = workspace.tessellate()?;
    let mesh_vert_count = tess.vertices.len();
    let mesh_tri_count = tess.triangles.len();
    let result = publish_occt_cad_solid(doc, material, &step, mesh_vert_count, mesh_tri_count)?;
    cad.apply_real_brep_metrics(
        result.face_count,
        mesh_vert_count,
        mesh_tri_count,
        result.step_text.len(),
    );
    Ok(result)
}

/// Additive OCCT B-rep single-truth CAM G-code generation + backplot verification for an
/// explicit [`OcctBrepPreset`]. Fails closed with a clear error when OCCT is absent.
pub fn execute_occt_brep_cad_gcode(
    preset: OcctBrepPreset,
    cad: &mut CadStudioState,
    doc: &mut LiveDocument,
    mode: CamPlanMode,
) -> Result<(String, String, BackplotReport), String> {
    let workspace = CadWorkspace::from_occt_brep_preset(preset, cad)?;
    let cam_opts = workspace.recommended_cam_options()?;
    let cam_art = workspace.export_cam_gcode_with_mode(&cam_opts, mode)?;
    let part_id = workspace.part_id();
    let gcode = cam_art.plan.gcode;
    let backplot = cam_art.backplot;

    let bytes = gcode.as_bytes().to_vec();
    cad.last_gcode_bytes = bytes.len();
    let uri = format!("cad://cam/{part_id}.nc");
    let mut meta = BTreeMap::new();
    meta.insert("format".into(), "RS274-GCODE".into());
    meta.insert("engine".into(), cam_art.mode.engine_tag().into());
    meta.insert("part".into(), part_id.to_string());
    meta.insert("unit".into(), "mm".into());
    meta.insert("cut_moves".into(), backplot.cut_move_count.to_string());
    meta.insert("rapid_moves".into(), backplot.rapid_move_count.to_string());
    meta.insert("gouge_count".into(), backplot.gouge_count.to_string());
    meta.insert(
        "rapid_crash_count".into(),
        backplot.rapid_crash_count.to_string(),
    );
    meta.insert(
        "removed_volume_mm3".into(),
        format!("{:.3}", backplot.removed_volume_mm3),
    );
    doc.db.upsert(&uri, AssetKind::Generic, bytes, meta);

    Ok((uri, gcode, backplot))
}

/// Additive OCCT B-rep single-truth full CAD/CAM deliverables (VisBuffer, STL, STEP AP214,
/// DXF R12, and CAM G-code + backplot) from ONE `CadWorkspace`.
///
/// Fails closed with a clear error when OCCT is absent.
pub fn execute_occt_brep_cad_cam_bundle(
    preset: OcctBrepPreset,
    cad: &mut CadStudioState,
    doc: &mut LiveDocument,
    material: MaterialSpec,
    stl_opts: StlExportOptions,
    cam_mode: CamPlanMode,
) -> Result<CadCamDeliverableResult, String> {
    let workspace = CadWorkspace::from_occt_brep_preset(preset, cad)?;
    let cam_opts = workspace.recommended_cam_options()?;
    let deliverables = workspace.generate_all_deliverables_with_options(
        &[ViewKind::Top, ViewKind::Front, ViewKind::Right],
        &OcctProjectionOptions::default(),
        &cam_opts,
        stl_opts,
        cam_mode,
    )?;
    workspace.publish_deliverables(&deliverables, doc, material.clone())?;

    let vol_m3 = LengthUnit::Millimeters
        .convert_volume(LengthUnit::Meters, deliverables.mass_props.volume_mm3);
    cad.apply_real_brep_metrics(
        deliverables.counts.faces as usize,
        deliverables.stl.vertex_count,
        deliverables.stl.triangle_count,
        deliverables.step.step_text.len(),
    );
    cad.last_stl_bytes = deliverables.stl.stl_bytes.len();
    cad.last_gcode_bytes = deliverables.cam.plan.gcode.len();

    let cad_res = CadPipelineResult {
        part_id: deliverables.part_id,
        step_text: deliverables.step.step_text,
        face_count: deliverables.counts.faces as usize,
        edge_count: deliverables.counts.edges as usize,
        vertex_count: deliverables.counts.vertices as usize,
        volume_m3: vol_m3,
        mass_kg: vol_m3 * material.density_kg_m3,
    };

    Ok(CadCamDeliverableResult {
        cad: cad_res,
        stl_bytes: deliverables.stl.stl_bytes,
        gcode_text: deliverables.cam.plan.gcode,
        backplot: deliverables.cam.backplot,
    })
}

pub(crate) fn build_eda_pcb_board(eda: &EdaStudioState) -> Result<PcbBoard, String> {
    crate::eda_project::validate(eda)?;
    let pitch = 2.54_f64;
    let margin = 0.50_f64;
    let board_w = (eda.width.saturating_sub(1) as f64) * pitch + 2.0 * margin;
    let board_h = (eda.height.saturating_sub(1) as f64) * pitch + 2.0 * margin;
    let cell_xy = |gx: usize, gy: usize| -> [f64; 2] {
        [gx as f64 * pitch + margin, gy as f64 * pitch + margin]
    };

    let mut schematic = Schematic::new();
    schematic
        .add_component(SchematicComponent {
            refdes: "U1".to_string(),
            footprint: "HDR2".to_string(),
            value: "CTRL".to_string(),
            pins: vec![
                SchematicPin {
                    name: "VCC".to_string(),
                    direction: PinDirection::PowerIn,
                },
                SchematicPin {
                    name: "GND".to_string(),
                    direction: PinDirection::Passive,
                },
            ],
        })
        .map_err(|e| e.to_string())?;
    schematic
        .add_component(SchematicComponent {
            refdes: "J1".to_string(),
            footprint: "HDR2".to_string(),
            value: "PWR".to_string(),
            pins: vec![
                SchematicPin {
                    name: "VCC".to_string(),
                    direction: PinDirection::PowerOut,
                },
                SchematicPin {
                    name: "GND".to_string(),
                    direction: PinDirection::Passive,
                },
            ],
        })
        .map_err(|e| e.to_string())?;

    // Clearing copper creates two opens. It never deletes schematic nets.
    schematic
        .add_net(SchematicNet {
            name: "VCC".to_string(),
            pins: vec![PinRef::new("U1", "VCC"), PinRef::new("J1", "VCC")],
        })
        .map_err(|e| e.to_string())?;
    schematic
        .add_net(SchematicNet {
            name: "GND".to_string(),
            pins: vec![PinRef::new("U1", "GND"), PinRef::new("J1", "GND")],
        })
        .map_err(|e| e.to_string())?;

    let netlist: Netlist = compile_netlist(&schematic).map_err(|e| e.to_string())?;
    let vcc_net = netlist.nets.iter().find(|n| n.name == "VCC").ok_or("missing VCC net")?.id;
    let gnd_net = netlist.nets.iter().find(|n| n.name == "GND").ok_or("missing GND net")?.id;

    let mut board = PcbBoard::new(board_w, board_h, netlist).map_err(|e| e.to_string())?;

    let u1_vcc = cell_xy(2, 2);
    let u1_gnd = cell_xy(2, 7);
    let j1_vcc = cell_xy(13, 2);
    let j1_gnd = cell_xy(13, 7);

    board
        .add_placement(FootprintPlacement {
            refdes: "U1".to_string(),
            x_mm: u1_vcc[0],
            y_mm: u1_vcc[1],
            rotation_deg: 0.0,
            side: Layer::TopCopper,
            pads: vec![
                PadDef {
                    pin: "VCC".to_string(),
                    rel_x_mm: 0.0,
                    rel_y_mm: 0.0,
                    shape: PadShape::Circle { diameter_mm: 1.4 },
                    drill_mm: Some(0.7),
                    layers: PadLayers::ThroughHole,
                },
                PadDef {
                    pin: "GND".to_string(),
                    rel_x_mm: 0.0,
                    rel_y_mm: u1_gnd[1] - u1_vcc[1],
                    shape: PadShape::Circle { diameter_mm: 1.4 },
                    drill_mm: Some(0.7),
                    layers: PadLayers::ThroughHole,
                },
            ],
        })
        .map_err(|e| e.to_string())?;

    board
        .add_placement(FootprintPlacement {
            refdes: "J1".to_string(),
            x_mm: j1_vcc[0],
            y_mm: j1_vcc[1],
            rotation_deg: 0.0,
            side: Layer::TopCopper,
            pads: vec![
                PadDef {
                    pin: "VCC".to_string(),
                    rel_x_mm: 0.0,
                    rel_y_mm: 0.0,
                    shape: PadShape::Circle { diameter_mm: 1.4 },
                    drill_mm: Some(0.7),
                    layers: PadLayers::ThroughHole,
                },
                PadDef {
                    pin: "GND".to_string(),
                    rel_x_mm: 0.0,
                    rel_y_mm: j1_gnd[1] - j1_vcc[1],
                    shape: PadShape::Circle { diameter_mm: 1.4 },
                    drill_mm: Some(0.7),
                    layers: PadLayers::ThroughHole,
                },
            ],
        })
        .map_err(|e| e.to_string())?;

    for (layer, grid) in [
        (Layer::TopCopper, &eda.top_copper),
        (Layer::BottomCopper, &eda.bottom_copper),
    ] {
        for gy in 0..eda.height {
            let mut run_start: Option<usize> = None;
            for gx in 0..=eda.width {
                let on = gx < eda.width && grid[gy * eda.width + gx];
                match (run_start, on) {
                    (None, true) => run_start = Some(gx),
                    (Some(x0), false) => {
                        let x1 = gx - 1;
                        let net_id = if gy >= 5 {
                            gnd_net
                        } else {
                            vcc_net
                        };
                        let seg_start_x = if x0 == 3 && (gy == 2 || gy == 7) {
                            2
                        } else {
                            x0
                        };
                        let seg_end_x = if x1 == 12 && (gy == 2 || gy == 7) {
                            13
                        } else {
                            x1
                        };
                        let p0 = cell_xy(seg_start_x, gy);
                        let mut p1 = cell_xy(seg_end_x, gy);
                        if (p1[0] - p0[0]).abs() < 1e-6 && (p1[1] - p0[1]).abs() < 1e-6 {
                            p1[0] += 0.20;
                        }
                        board.traces.push(eda_pcb::TraceSegment {
                            net_id,
                            layer,
                            start: p0,
                            end: p1,
                            width_mm: 0.60,
                        });
                        run_start = None;
                    }
                    _ => {}
                }
            }
        }
    }

    Ok(board)
}

/// Runs real `eda_pcb::run_drc` over the current EDA board state.
pub fn execute_real_eda_drc(eda: &mut EdaStudioState) -> Result<usize, String> {
    let board = build_eda_pcb_board(eda)?;
    let report = run_drc(&board, &DesignRules::default()).map_err(|e| e.to_string())?;
    // The continuity fixture supports only direct lanes between the headers.
    // Kernel DRC counts disconnected pads, but ignores orphan segments.
    let extra = board.traces.iter().filter(|trace| {
        let row = (trace.start[1] - 0.5) / 2.54;
        ![2., 7.].iter().any(|r| (row - r).abs() < 1e-8)
            || (trace.start[0] - (2. * 2.54 + 0.5)).abs() > 1e-8
            || (trace.end[0] - (13. * 2.54 + 0.5)).abs() > 1e-8
    }).count();
    let count = report.violations.len() + extra;
    eda.apply_real_drc_report(count, "eda-pcb::drc");
    Ok(count)
}

/// Runs real `eda_pcb::run_drc` + `eda_pcb::export_fab_files` and publishes RS-274X & Excellon to `LiveDocument`.
pub fn execute_real_eda_gerber(
    eda: &mut EdaStudioState,
    doc: &mut LiveDocument,
) -> Result<(String, String, String), String> {
    if execute_real_eda_drc(eda)? != 0 {
        return Err("EDA export blocked by DRC or incomplete direct lanes".into());
    }
    let board = build_eda_pcb_board(eda)?;
    let fab = export_fab_files(&board).map_err(|e| e.to_string())?;
    eda_pcb::verify_fab_round_trip(&board, &fab, 1e-6).map_err(|e| e.to_string())?;
    for (layer, bytes) in [("top", &fab.top_copper_gbr), ("bottom", &fab.bottom_copper_gbr)] {
        let uri = format!("eda://boards/main_{layer}.gbr");
        let mut meta = BTreeMap::new();
        meta.insert("format".into(), "rs274x".into());
        meta.insert("engine".into(), "eda-pcb::export_fab_files".into());
        meta.insert("layer".into(), layer.to_string());
        meta.insert("drc_engine".into(), eda.drc_engine.clone());
        meta.insert("drc_violations".into(), eda.drc_violations.to_string());
        doc.db.upsert(&uri, AssetKind::Generic, bytes.as_bytes().to_vec(), meta);
    }
    let (uri, gbr) = if eda.active_layer == 0 {
        ("eda://boards/main_top.gbr".to_string(), fab.top_copper_gbr)
    } else {
        ("eda://boards/main_bottom.gbr".to_string(), fab.bottom_copper_gbr)
    };
    let drl = fab.drill_excellon;
    eda.last_gerber_bytes = gbr.len() + drl.len();
    let mut dmeta = BTreeMap::new();
    dmeta.insert("format".into(), "excellon".into());
    dmeta.insert("engine".into(), "eda-pcb::export_fab_files".into());
    doc.db.upsert(
        "eda://boards/main.drl",
        AssetKind::Generic,
        drl.as_bytes().to_vec(),
        dmeta,
    );
    Ok((uri, gbr, drl))
}

/// Runs real ERC + DRC + Gerber X2 `export_fab_package` + `verify_fab_package` on an
/// [`crate::eda_board_doc::EdaBoardDocument`] and publishes all fabrication artifacts to `LiveDocument`.
pub fn execute_real_eda_board_fab_package(
    board_doc: &mut crate::eda_board_doc::EdaBoardDocument,
    doc: &mut LiveDocument,
) -> Result<
    (
        String,
        eda_pcb::FabPackage,
        eda_pcb::FabPackageVerificationReport,
    ),
    String,
> {
    let (package, report) = board_doc.build_verified_fab_package()?;
    let board_slug = board_doc.name.as_str();
    let files = [
        (
            crate::eda_board_doc::FAB_BUNDLE_GTL,
            "gerber-x2",
            &package.top_copper_gtl,
        ),
        (
            crate::eda_board_doc::FAB_BUNDLE_GBL,
            "gerber-x2",
            &package.bottom_copper_gbl,
        ),
        (
            crate::eda_board_doc::FAB_BUNDLE_GTS,
            "gerber-x2",
            &package.top_solder_mask_gts,
        ),
        (
            crate::eda_board_doc::FAB_BUNDLE_GBS,
            "gerber-x2",
            &package.bottom_solder_mask_gbs,
        ),
        (
            crate::eda_board_doc::FAB_BUNDLE_GTO,
            "gerber-x2",
            &package.top_silkscreen_gto,
        ),
        (
            crate::eda_board_doc::FAB_BUNDLE_GBO,
            "gerber-x2",
            &package.bottom_silkscreen_gbo,
        ),
        (
            crate::eda_board_doc::FAB_BUNDLE_GTP,
            "gerber-x2",
            &package.top_solder_paste_gtp,
        ),
        (
            crate::eda_board_doc::FAB_BUNDLE_GBP,
            "gerber-x2",
            &package.bottom_solder_paste_gbp,
        ),
        (
            crate::eda_board_doc::FAB_BUNDLE_GKO,
            "gerber-x2",
            &package.board_outline_gko,
        ),
        (
            crate::eda_board_doc::FAB_BUNDLE_PTH_DRL,
            "excellon-pth",
            &package.pth_drill_excellon,
        ),
        (
            crate::eda_board_doc::FAB_BUNDLE_NPTH_DRL,
            "excellon-npth",
            &package.npth_drill_excellon,
        ),
        (
            crate::eda_board_doc::FAB_BUNDLE_BOM_CSV,
            "csv-bom",
            &package.bom_csv,
        ),
        (
            crate::eda_board_doc::FAB_BUNDLE_CENTROID_CSV,
            "csv-centroid",
            &package.centroid_csv,
        ),
    ];
    for (filename, format_tag, content) in files {
        let uri = format!("eda://boards/{board_slug}/{filename}");
        let mut meta = BTreeMap::new();
        meta.insert("format".into(), format_tag.into());
        meta.insert("engine".into(), "eda-pcb::export_fab_package".into());
        meta.insert("board".into(), board_slug.to_string());
        meta.insert("drc_violations".into(), "0".into());
        doc.db
            .upsert(&uri, AssetKind::Generic, content.as_bytes().to_vec(), meta);
    }
    let primary_uri = format!(
        "eda://boards/{board_slug}/{}",
        crate::eda_board_doc::FAB_BUNDLE_GTL
    );
    Ok((primary_uri, package, report))
}

#[derive(Debug, Clone)]
pub struct GeoPipelineResult {
    pub level: PlayableLevel,
    pub svg_uri: String,
    pub svg_text: String,
    pub utm_zone: u8,
    pub origin_utm: UtmCoord,
    pub origin_wgs84: LonLat,
    pub roundtrip_err_deg: f64,
    pub mean_slope_deg: f64,
}

fn geo_preset_anchor_wgs84(preset: &str) -> LonLat {
    match preset {
        "alpine_ridge" => LonLat::new(-121.7603, 46.8523),
        "volcanic_caldera" => LonLat::new(-122.1090, 42.9446),
        _ => LonLat::new(-112.1129, 36.1069),
    }
}

fn build_real_geo_dem_grid(
    geo: &GeoStudioState,
) -> Result<(DemGrid, LonLat, UtmCoord, f64), String> {
    let preset = geo.preset_name();
    let origin_wgs84 = geo_preset_anchor_wgs84(preset);
    let origin_utm = wgs84_to_utm(origin_wgs84);
    let (rt_lon, rt_lat) = reproject_point(
        origin_utm.easting_m,
        origin_utm.northing_m,
        Crs::Utm {
            zone: origin_utm.zone,
            northern: origin_utm.northern,
        },
        Crs::Wgs84,
    );
    let roundtrip_err_deg = (rt_lon - origin_wgs84.lon_deg)
        .abs()
        .max((rt_lat - origin_wgs84.lat_deg).abs());

    let size = 33usize;
    let cellsize = 30.0_f64;
    let half_span = 0.5 * (size as f64) * cellsize;
    let xllcorner = origin_utm.easting_m - half_span;
    let yllcorner = origin_utm.northing_m - half_span;

    let phase_a = ((geo.seed.wrapping_mul(6364136223846793005).wrapping_add(1)) % 1000) as f64
        * 0.00628;
    let phase_b = (((geo.seed >> 12)
        .wrapping_mul(1442695040888963407)
        .wrapping_add(7))
        % 1000) as f64
        * 0.00628;

    let denom = (size - 1) as f64;
    let mut data = Vec::with_capacity(size * size);
    for r in 0..size {
        let ny = (r as f64 / denom) * 2.0 - 1.0;
        for c in 0..size {
            let nx = (c as f64 / denom) * 2.0 - 1.0;
            let elev = match preset {
                "alpine_ridge" => {
                    let ridge =
                        (1.0 - (ny - 0.22 * (nx * 3.1 + phase_a).sin()).abs()).max(0.0);
                    let detail = 0.25 * (nx * 5.0 + phase_a).sin() * (ny * 4.5 + phase_b).cos()
                        + 0.12 * ((nx + ny) * 9.0 + phase_b).sin();
                    400.0 + 950.0 * ridge.powf(1.35) + 180.0 * detail
                }
                "volcanic_caldera" => {
                    let dist = (nx * nx + ny * ny).sqrt();
                    let cone = (1.0 - dist * 0.88).max(0.0) * 1200.0;
                    let crater = (-((dist - 0.05) / 0.24).powi(2)).exp() * 520.0;
                    let rim = (-((dist - 0.30) / 0.11).powi(2)).exp() * 260.0;
                    let flutes =
                        65.0 * (nx.atan2(ny) * 7.0 + phase_a).sin() * dist.min(1.0);
                    320.0 + cone + rim - crater + flutes
                }
                _ => {
                    let meander = 0.26 * (ny * 2.8 + phase_a).sin()
                        + 0.09 * (ny * 6.0 + phase_b).cos();
                    let dist_river = (nx - meander).abs();
                    let canyon_cut = (-((dist_river) / 0.20).powi(2)).exp() * 580.0;
                    let terrace = 110.0 * (dist_river * 10.0).sin().abs();
                    let plateau = 780.0 + 70.0 * (nx * 3.0 + phase_b).cos() * (ny * 3.0).sin();
                    (plateau + terrace - canyon_cut).max(40.0)
                }
            };
            data.push(elev);
        }
    }

    let dem = DemGrid {
        ncols: size,
        nrows: size,
        xllcorner,
        yllcorner,
        cellsize,
        nodata: -9999.0,
        data,
    };
    Ok((dem, origin_wgs84, origin_utm, roundtrip_err_deg))
}

fn render_dem_contour_svg_gis(
    title: &str,
    dem: &DemGrid,
    biome_label: &str,
    origin_wgs84: LonLat,
    origin_utm: UtmCoord,
    mean_slope_deg: f64,
) -> Result<String, String> {
    if dem.ncols < 2 || dem.nrows < 2 {
        return Err("DemGrid contour SVG requires at least 2x2 grid".into());
    }
    let mut min_h = f64::INFINITY;
    let mut max_h = f64::NEG_INFINITY;
    for &h in &dem.data {
        if !h.is_finite() {
            return Err("DemGrid contains non-finite elevation".into());
        }
        min_h = min_h.min(h);
        max_h = max_h.max(h);
    }
    let span = (max_h - min_h).max(1e-4);

    let (mx, my, mw, mh) = (40.0_f64, 68.0_f64, 590.0_f64, 470.0_f64);
    let cell_w = mw / (dem.ncols - 1) as f64;
    let cell_h = mh / (dem.nrows - 1) as f64;

    let mut out = String::with_capacity(dem.data.len() * 48 + 2048);
    out.push_str("<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"800\" height=\"600\" viewBox=\"0 0 800 600\">\n");
    out.push_str("<rect width=\"800\" height=\"600\" fill=\"#0f141e\"/>\n");
    out.push_str("<rect x=\"16\" y=\"16\" width=\"768\" height=\"568\" rx=\"8\" fill=\"#151c2a\" stroke=\"#3a4b68\" stroke-width=\"2\"/>\n");
    let _ = writeln!(
        out,
        "<text x=\"40\" y=\"46\" fill=\"#e8f1ff\" font-family=\"monospace\" font-size=\"17\" font-weight=\"bold\">BROADSWORD GIS TOPO: {} [{}]</text>",
        title.trim(),
        biome_label.trim()
    );

    for r in 0..(dem.nrows - 1) {
        for c in 0..(dem.ncols - 1) {
            let h_avg = 0.25
                * (dem.data[r * dem.ncols + c]
                    + dem.data[r * dem.ncols + c + 1]
                    + dem.data[(r + 1) * dem.ncols + c]
                    + dem.data[(r + 1) * dem.ncols + c + 1]);
            let t = ((h_avg - min_h) / span).clamp(0.0, 1.0);
            let cr = (28.0 + t * 145.0).round() as u8;
            let cg = (62.0 + t * 130.0).round() as u8;
            let cb = (56.0 + t * 90.0).round() as u8;
            let x = mx + c as f64 * cell_w;
            let y = my + r as f64 * cell_h;
            let _ = writeln!(
                out,
                "<rect x=\"{x:.1}\" y=\"{y:.1}\" width=\"{:.1}\" height=\"{:.1}\" fill=\"rgb({cr},{cg},{cb})\"/>",
                cell_w + 0.6,
                cell_h + 0.6
            );
        }
    }

    const CONTOUR_LEVELS: usize = 8;
    for lvl in 1..CONTOUR_LEVELS {
        let iso = min_h + span * (lvl as f64 / CONTOUR_LEVELS as f64);
        let major = lvl % 2 == 0;
        let stroke = if major { "#f4e8b8" } else { "#22303c" };
        let sw = if major { "1.4" } else { "0.8" };

        for r in 0..(dem.nrows - 1) {
            for c in 0..(dem.ncols - 1) {
                let h0 = dem.data[r * dem.ncols + c];
                let h1 = dem.data[r * dem.ncols + c + 1];
                let h2 = dem.data[(r + 1) * dem.ncols + c + 1];
                let h3 = dem.data[(r + 1) * dem.ncols + c];
                let x0 = mx + c as f64 * cell_w;
                let y0 = my + r as f64 * cell_h;

                let mut pts = Vec::with_capacity(4);
                let edges = [
                    (h0, h1, (x0, y0), (x0 + cell_w, y0)),
                    (h1, h2, (x0 + cell_w, y0), (x0 + cell_w, y0 + cell_h)),
                    (h2, h3, (x0 + cell_w, y0 + cell_h), (x0, y0 + cell_h)),
                    (h3, h0, (x0, y0 + cell_h), (x0, y0)),
                ];
                for (va, vb, pa, pb) in edges {
                    if (va < iso && vb >= iso) || (vb < iso && va >= iso) {
                        let denom = (vb - va).abs().max(1e-6);
                        let frac = ((iso - va).abs() / denom).clamp(0.0, 1.0);
                        pts.push((pa.0 + (pb.0 - pa.0) * frac, pa.1 + (pb.1 - pa.1) * frac));
                    }
                }
                if pts.len() >= 2 {
                    let _ = writeln!(
                        out,
                        "<line x1=\"{:.1}\" y1=\"{:.1}\" x2=\"{:.1}\" y2=\"{:.1}\" stroke=\"{stroke}\" stroke-width=\"{sw}\"/>",
                        pts[0].0, pts[0].1, pts[1].0, pts[1].1
                    );
                }
            }
        }
    }

    let _ = writeln!(
        out,
        "<rect x=\"{mx:.1}\" y=\"{my:.1}\" width=\"{mw:.1}\" height=\"{mh:.1}\" fill=\"none\" stroke=\"#94b2d8\" stroke-width=\"1.5\"/>"
    );
    let hemi = if origin_utm.northern { 'N' } else { 'S' };
    out.push_str("<polygon points=\"705,95 693,132 705,122 717,132\" fill=\"#8ce8ff\"/>\n");
    out.push_str("<text x=\"700\" y=\"88\" fill=\"#e8f1ff\" font-family=\"monospace\" font-size=\"14\">N</text>\n");
    let _ = writeln!(
        out,
        "<text x=\"644\" y=\"172\" fill=\"#c8daf2\" font-family=\"monospace\" font-size=\"11\">GRID: {}x{}</text>",
        dem.ncols, dem.nrows
    );
    let _ = writeln!(
        out,
        "<text x=\"644\" y=\"192\" fill=\"#c8daf2\" font-family=\"monospace\" font-size=\"11\">MIN: {min_h:.1} m</text>"
    );
    let _ = writeln!(
        out,
        "<text x=\"644\" y=\"212\" fill=\"#c8daf2\" font-family=\"monospace\" font-size=\"11\">MAX: {max_h:.1} m</text>"
    );
    let _ = writeln!(
        out,
        "<text x=\"644\" y=\"232\" fill=\"#c8daf2\" font-family=\"monospace\" font-size=\"11\">SLOPE: {mean_slope_deg:.1} deg</text>"
    );
    let _ = writeln!(
        out,
        "<text x=\"644\" y=\"252\" fill=\"#c8daf2\" font-family=\"monospace\" font-size=\"11\">UTM: Z{}{hemi}</text>",
        origin_utm.zone
    );
    let _ = writeln!(
        out,
        "<text x=\"644\" y=\"272\" fill=\"#c8daf2\" font-family=\"monospace\" font-size=\"10\">E:{:.0}m</text>",
        origin_utm.easting_m
    );
    let _ = writeln!(
        out,
        "<text x=\"644\" y=\"290\" fill=\"#c8daf2\" font-family=\"monospace\" font-size=\"10\">N:{:.0}m</text>",
        origin_utm.northing_m
    );
    let _ = writeln!(
        out,
        "<text x=\"644\" y=\"310\" fill=\"#8ce8ff\" font-family=\"monospace\" font-size=\"10\">WGS84: {:.3},{:.3}</text>",
        origin_wgs84.lat_deg, origin_wgs84.lon_deg
    );
    out.push_str(
        "<text x=\"644\" y=\"332\" fill=\"#94b2d8\" font-family=\"monospace\" font-size=\"10\">ENGINE: gis-core</text>\n",
    );
    out.push_str("<line x1=\"40\" y1=\"560\" x2=\"160\" y2=\"560\" stroke=\"#e8f1ff\" stroke-width=\"3\"/>\n");
    let _ = writeln!(
        out,
        "<text x=\"170\" y=\"564\" fill=\"#b8cce8\" font-family=\"monospace\" font-size=\"12\">SCALE 0 — {:.0} m (CRS UTM Z{}{hemi} / WGS84)</text>",
        dem.cellsize * 6.0,
        origin_utm.zone
    );
    out.push_str("</svg>\n");
    Ok(out)
}

/// Builds a `PlayableLevel` (`.bslevel`) backed by `gis_core::DemGrid` and WGS84/UTM provenance.
pub fn build_real_geo_level(
    geo: &mut GeoStudioState,
    doc: &mut LiveDocument,
) -> Result<PlayableLevel, String> {
    let res = execute_real_geo_deliverable(geo, doc)?;
    Ok(res.level)
}

/// Executes real `domains/geo/gis-core` DEM construction, WGS84<->UTM reprojection provenance,
/// `DemGrid::slope_aspect_rad` terrain analytics, `.bslevel` persistence, and marching-squares contour SVG.
pub fn execute_real_geo_deliverable(
    geo: &mut GeoStudioState,
    doc: &mut LiveDocument,
) -> Result<GeoPipelineResult, String> {
    let preset = geo.preset_name();
    let (dem, origin_wgs84, origin_utm, roundtrip_err_deg) = build_real_geo_dem_grid(geo)?;
    if roundtrip_err_deg > 1e-6 {
        return Err(format!(
            "gis-core WGS84<->UTM reprojection drift {roundtrip_err_deg:.3e} deg exceeded tolerance"
        ));
    }

    let mut slope_sum_rad = 0.0_f64;
    let mut slope_samples = 0usize;
    for r in 2..(dem.nrows - 2) {
        let wy = dem.yllcorner + (dem.nrows - 1 - r) as f64 * dem.cellsize + 0.5 * dem.cellsize;
        for c in 2..(dem.ncols - 2) {
            let wx = dem.xllcorner + c as f64 * dem.cellsize + 0.5 * dem.cellsize;
            if let Some((slope_rad, _aspect)) = dem.slope_aspect_rad(wx, wy) {
                slope_sum_rad += slope_rad;
                slope_samples += 1;
            }
        }
    }
    let mean_slope_deg = if slope_samples > 0 {
        (slope_sum_rad / slope_samples as f64).to_degrees()
    } else {
        0.0
    };

    let asc = dem.to_ascii_grid();
    let mut level = PlayableLevel::from_esri_ascii_dem(preset, &asc, 96.0, geo.elevation_scale)
        .map_err(|e| e.to_string())?;
    level.biome = geo.biome();
    let level_text = level.to_text().map_err(|e| e.to_string())?;

    let level_uri = format!("geo://levels/{preset}.bslevel");
    let mut lmeta = BTreeMap::new();
    lmeta.insert("preset".into(), preset.into());
    lmeta.insert("biome".into(), level.biome.as_str().into());
    lmeta.insert("engine".into(), "gis-core::DemGrid+proj".into());
    lmeta.insert("dims".into(), format!("{}x{}", dem.ncols, dem.nrows));
    lmeta.insert("utm_zone".into(), origin_utm.zone.to_string());
    lmeta.insert(
        "wgs84_origin".into(),
        format!("{:.6},{:.6}", origin_wgs84.lon_deg, origin_wgs84.lat_deg),
    );
    lmeta.insert(
        "utm_origin".into(),
        format!("{:.2},{:.2}", origin_utm.easting_m, origin_utm.northing_m),
    );
    doc.db
        .upsert(&level_uri, AssetKind::Scene, level_text.into_bytes(), lmeta);

    geo.loaded_dem_name = preset.to_string();
    geo.last_dem_dims = (dem.ncols, dem.nrows);

    let svg_text = render_dem_contour_svg_gis(
        &level.name,
        &dem,
        level.biome.as_str(),
        origin_wgs84,
        origin_utm,
        mean_slope_deg,
    )?;
    geo.last_svg_bytes = svg_text.len();

    let svg_uri = format!("geo://maps/{}.svg", level.name);
    let mut smeta = BTreeMap::new();
    smeta.insert("format".into(), "svg_topo_contours".into());
    smeta.insert("engine".into(), "gis-core::DemGrid+proj".into());
    smeta.insert("biome".into(), level.biome.as_str().into());
    smeta.insert("grid".into(), format!("{}x{}", dem.ncols, dem.nrows));
    smeta.insert("utm_zone".into(), origin_utm.zone.to_string());
    smeta.insert("mean_slope_deg".into(), format!("{mean_slope_deg:.3}"));
    doc.db
        .upsert(&svg_uri, AssetKind::Generic, svg_text.as_bytes().to_vec(), smeta);

    Ok(GeoPipelineResult {
        level,
        svg_uri,
        svg_text,
        utm_zone: origin_utm.zone,
        origin_utm,
        origin_wgs84,
        roundtrip_err_deg,
        mean_slope_deg,
    })
}

#[derive(Debug, Clone)]
pub struct AudioDspResult {
    pub wav_bytes: Vec<u8>,
    pub sample_rate: u32,
    pub channels: usize,
    pub total_frames: usize,
    pub peak: f32,
    pub graph_eval_order: Vec<NodeId>,
    pub scheduled_notes: usize,
}

fn encode_block_stereo_pcm16_wav(block: &Block) -> Vec<u8> {
    let samples = block.samples();
    let mut data = Vec::with_capacity(samples.len() * 2);
    for &s in samples {
        let clamped = s.clamp(-1.0, 1.0);
        let q = (clamped * f32::from(i16::MAX)).round() as i16;
        data.extend_from_slice(&q.to_le_bytes());
    }
    mediaio::wav::encode_wav(&mediaio::audio::AudioBuffer {
        sample_rate: block.sample_rate(),
        channels: block.channels() as u16,
        format: mediaio::audio::AudioSampleFormat::I16,
        data,
    })
    .expect("valid audio-dsp PCM16 WAV buffer")
}

/// Synthesizes multi-track stereo audio using `domains/audio/audio-dsp` (`MidiNote` scheduling,
/// `MixerGraph` DAG routing, `GainEffect`, `BiquadEffect` EQ/LPF, `DelayEffect` echo, `NullSink`),
/// updates `AudioPatternState` metering, and publishes stereo PCM16 WAV to `AssetDb`.
pub fn execute_real_audio_dsp_wav(
    audio: &mut AudioPatternState,
    db: &mut AssetDb,
) -> Result<AudioDspResult, String> {
    let sample_rate: u32 = 22_050;
    let channels: usize = 2;
    // Use the same integer MIDI tempo for notes and the end of the four beats.
    // Rounding sixteen steps separately otherwise shortens a 120 BPM bar by four samples.
    let bpm_u32 = audio.bpm.clamp(40.0, 240.0).round() as u32;
    let ppqn = 480u32;
    let step_ticks = u64::from(ppqn / 4);
    let total_frames = tick_to_sample(16 * step_ticks, ppqn, bpm_u32, sample_rate)
        .map_err(|e| e.to_string())? as usize;
    let bass_keys = [33u8, 36, 38, 40];
    let lead_keys = [69u8, 72, 74, 76];
    let mut notes = Vec::new();
    for step in 0..16 {
        let tick = (step as u64) * step_ticks;
        for track in 0..4 {
            if audio.steps[track][step] && !audio.track_muted[track] {
                let key = match track {
                    0 => 36,
                    1 => 38,
                    2 => bass_keys[(step / 4) % bass_keys.len()],
                    _ => lead_keys[step % lead_keys.len()],
                };
                notes.push(MidiNote {
                    track: track as u32,
                    tick,
                    length: step_ticks,
                    key,
                    velocity: 110,
                });
            }
        }
    }
    let scheduled =
        schedule_notes(&notes, ppqn, bpm_u32, sample_rate).map_err(|e| e.to_string())?;

    let mut track_blocks = [
        Block::new(total_frames, channels, sample_rate).map_err(|e| e.to_string())?,
        Block::new(total_frames, channels, sample_rate).map_err(|e| e.to_string())?,
        Block::new(total_frames, channels, sample_rate).map_err(|e| e.to_string())?,
        Block::new(total_frames, channels, sample_rate).map_err(|e| e.to_string())?,
    ];
    for ev in &scheduled {
        let track = ev.track as usize;
        if track >= 4 {
            continue;
        }
        let start = (ev.start_sample as usize).min(total_frames);
        let end = (ev.end_sample as usize).min(total_frames);
        let freq_hz = 440.0_f64 * 2.0_f64.powf((f64::from(ev.key) - 69.0) / 12.0);
        let (pan_l, pan_r) = match track {
            0 | 2 => (0.75_f32, 0.75_f32),
            1 => (0.88_f32, 0.52_f32),
            _ => (0.52_f32, 0.88_f32),
        };
        let out = track_blocks[track].samples_mut();
        for f in start..end {
            let local = f - start;
            let t = local as f64 / f64::from(sample_rate);
            let mono = match track {
                0 => {
                    let env = (-t * 22.0).exp();
                    let sweep = 48.0 + 120.0 * (-t * 36.0).exp();
                    ((TAU * sweep * t).sin() * env * 0.55) as f32
                }
                1 => {
                    let env = (-t * 28.0).exp();
                    let noise = ((local as u32)
                        .wrapping_mul(1664525)
                        .wrapping_add(1013904223)
                        >> 16) as f32
                        / 32768.0
                        - 1.0;
                    let body = (TAU * 190.0 * t).sin() as f32;
                    (noise * 0.65 + body * 0.35) * env as f32 * 0.40
                }
                2 => {
                    let env = (-t * 9.0).exp();
                    ((TAU * freq_hz * t).sin() * env * 0.35) as f32
                }
                _ => {
                    let env = (-t * 11.0).exp();
                    let tone =
                        (TAU * freq_hz * t).sin() + 0.25 * (TAU * freq_hz * 2.0 * t).sin();
                    (tone * env * 0.28) as f32
                }
            };
            out[f * 2] += mono * pan_l;
            out[f * 2 + 1] += mono * pan_r;
        }
    }

    let mut graph = MixerGraph::new();
    let n_kck = graph.add_node("kick", NodeKind::Track(0)).map_err(|e| e.to_string())?;
    let n_snr = graph.add_node("snare", NodeKind::Track(1)).map_err(|e| e.to_string())?;
    let n_bas = graph.add_node("bass", NodeKind::Track(2)).map_err(|e| e.to_string())?;
    let n_led = graph.add_node("lead", NodeKind::Track(3)).map_err(|e| e.to_string())?;
    let n_drums = graph.add_node("drums_bus", NodeKind::Bus(0)).map_err(|e| e.to_string())?;
    let n_synth = graph.add_node("synth_bus", NodeKind::Bus(1)).map_err(|e| e.to_string())?;
    let n_echo = graph.add_node("lead_echo", NodeKind::Bus(2)).map_err(|e| e.to_string())?;
    let n_echo_gain = graph
        .add_node("lead_echo_trim", NodeKind::Bus(3))
        .map_err(|e| e.to_string())?;
    let n_master = graph.add_node("master", NodeKind::Master).map_err(|e| e.to_string())?;

    graph.add_edge(n_kck, n_drums).map_err(|e| e.to_string())?;
    graph.add_edge(n_snr, n_drums).map_err(|e| e.to_string())?;
    graph.add_edge(n_bas, n_synth).map_err(|e| e.to_string())?;
    graph.add_edge(n_led, n_synth).map_err(|e| e.to_string())?;
    graph.add_edge(n_led, n_echo).map_err(|e| e.to_string())?;
    graph.add_edge(n_echo, n_echo_gain).map_err(|e| e.to_string())?;
    graph.add_edge(n_drums, n_master).map_err(|e| e.to_string())?;
    graph.add_edge(n_synth, n_master).map_err(|e| e.to_string())?;
    graph.add_edge(n_echo_gain, n_master).map_err(|e| e.to_string())?;

    let mut processors: Vec<Option<Box<dyn Processor>>> =
        (0..graph.node_count()).map(|_| None).collect();
    for (idx, nid) in [n_kck, n_snr, n_bas, n_led].into_iter().enumerate() {
        let gain = if audio.track_muted[idx] {
            0.0
        } else {
            audio.track_gain[idx].clamp(0.0, 1.5)
        };
        let mut fx = GainEffect::new(gain).map_err(|e| e.to_string())?;
        fx.prepare(sample_rate, total_frames).map_err(|e| e.to_string())?;
        processors[nid] = Some(Box::new(fx));
    }

    let mut drums_eq = BiquadEffect::new(5200.0, 0.707).map_err(|e| e.to_string())?;
    drums_eq.prepare(sample_rate, total_frames).map_err(|e| e.to_string())?;
    processors[n_drums] = Some(Box::new(drums_eq));

    let mut synth_eq = BiquadEffect::new(4400.0, 0.85).map_err(|e| e.to_string())?;
    synth_eq.prepare(sample_rate, total_frames).map_err(|e| e.to_string())?;
    processors[n_synth] = Some(Box::new(synth_eq));

    let mut echo_delay = DelayEffect::with_channels((sample_rate as usize / 18).max(64), channels);
    echo_delay.prepare(sample_rate, total_frames).map_err(|e| e.to_string())?;
    processors[n_echo] = Some(Box::new(echo_delay));

    let mut echo_trim = GainEffect::new(0.22).map_err(|e| e.to_string())?;
    echo_trim.prepare(sample_rate, total_frames).map_err(|e| e.to_string())?;
    processors[n_echo_gain] = Some(Box::new(echo_trim));

    match audio.master_fx {
        AudioMasterFx::Clean => {
            let mut g = GainEffect::new(0.95).map_err(|e| e.to_string())?;
            g.prepare(sample_rate, total_frames).map_err(|e| e.to_string())?;
            processors[n_master] = Some(Box::new(g));
        }
        AudioMasterFx::WarmDrive => {
            let mut g = GainEffect::new(1.15).map_err(|e| e.to_string())?;
            g.prepare(sample_rate, total_frames).map_err(|e| e.to_string())?;
            processors[n_master] = Some(Box::new(g));
        }
        AudioMasterFx::LowPass => {
            let mut lpf = BiquadEffect::new(900.0, 0.707).map_err(|e| e.to_string())?;
            lpf.prepare(sample_rate, total_frames).map_err(|e| e.to_string())?;
            processors[n_master] = Some(Box::new(lpf));
        }
    }

    let mut master_out =
        Block::new(total_frames, channels, sample_rate).map_err(|e| e.to_string())?;
    let track_inputs = [
        (n_kck, &track_blocks[0]),
        (n_snr, &track_blocks[1]),
        (n_bas, &track_blocks[2]),
        (n_led, &track_blocks[3]),
    ];
    let eval_order = graph
        .evaluate(&track_inputs, &mut processors, &mut master_out)
        .map_err(|e| e.to_string())?;

    if audio.master_fx == AudioMasterFx::WarmDrive {
        let norm = 2.2_f32.tanh();
        for s in master_out.samples_mut() {
            *s = ((*s * 2.2).tanh() / norm).clamp(-1.0, 1.0);
        }
    } else {
        for s in master_out.samples_mut() {
            *s = s.clamp(-0.98, 0.98);
        }
    }

    let mut sink = NullSink::new(sample_rate, total_frames).map_err(|e| e.to_string())?;
    sink.write_block(&master_out).map_err(|e| e.to_string())?;

    let mut peak = 0.0_f32;
    let mut bands = [0.0_f32; 8];
    let samples = master_out.samples();
    let band_chunk = (samples.len() / 8).max(1);
    for (idx, &v) in samples.iter().enumerate() {
        let av = v.abs();
        if av > peak {
            peak = av;
        }
        let b = (idx / band_chunk).min(7);
        if av > bands[b] {
            bands[b] = av;
        }
    }

    let wav_bytes = encode_block_stereo_pcm16_wav(&master_out);
    audio.last_wav_bytes = wav_bytes.len();
    audio.last_peak = peak;
    audio.spectrum_bands = bands;

    let mut meta = BTreeMap::new();
    meta.insert("format".into(), "wav_pcm16_stereo".into());
    meta.insert(
        "engine".into(),
        "audio-dsp::MixerGraph+BiquadEffect+DelayEffect".into(),
    );
    meta.insert("sample_rate".into(), sample_rate.to_string());
    meta.insert("channels".into(), channels.to_string());
    meta.insert("bpm".into(), format!("{bpm_u32}.0"));
    meta.insert("graph_nodes".into(), graph.node_count().to_string());
    meta.insert("midi_events".into(), scheduled.len().to_string());
    meta.insert("bytes".into(), wav_bytes.len().to_string());

    db.upsert(
        "audio://masters/track_01_master.wav",
        AssetKind::Audio,
        wav_bytes.clone(),
        meta.clone(),
    );
    db.upsert(
        "audio://studio/pattern_stereo.wav",
        AssetKind::Audio,
        wav_bytes.clone(),
        meta,
    );

    Ok(AudioDspResult {
        wav_bytes,
        sample_rate,
        channels,
        total_frames,
        peak,
        graph_eval_order: eval_order,
        scheduled_notes: scheduled.len(),
    })
}
