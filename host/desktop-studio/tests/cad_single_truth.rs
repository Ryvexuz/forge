//! GAP-09 & GAP-09b Single-Truth CAD Studio E2E Verification.
//!
//! Verifies:
//! 1. OCCT single truth across VisBuffer, binary STL (default `MetersYUp` + explicit
//!    `MillimetersZUp`), STEP AP214, orthographic DXF R12, B-rep CAM G-code, and
//!    `studio_shell/interactive.rs::export_step_and_publish` — including across 1 driving
//!    dimension edit (`boss_h: 18 -> 26 mm`).
//! 2. Runtime-optional OCCT / pure-Rust fallback across all 6 previously working Studio
//!    entry points (`load_parametric_cad_to_visbuffer`, `export_cad_stl_to_scratch`,
//!    `execute_real_cad_solid`, `execute_real_cad_gcode`, `execute_real_cad_cam_bundle`,
//!    and `export_step_and_publish`), exercised in a genuine OCCT-absent process.
//! 3. `chamfered_block` is genuinely planar-chamfered (not filleted) in both backends.
//! 4. Zero silent dimension or fillet clamping: exact UI dimensions/fillets are built,
//!    and unbuildable values return visible errors.
//! 5. STL defaults to pre-GAP-09 metres & Y-up; explicit `MillimetersZUp` produces mm & Z-up.
//! 6. Legacy presets (`filleted_bracket`, `flanged_plate`, `chamfered_block`) preserve
//!    pre-GAP-09 shapes and fixed contour+pocket G-code by default; additive B-rep presets
//!    (`flanged_bracket_brep`, `boss_flanged_plate`) provide boss/bore/hole B-rep geometry
//!    and B-rep-derived `G81`/`G83` CAM.

use std::process::Command;

use adaptive_geom::ClusterDag;
use assemblies_drawings::{
    DxfEntity, OcctProjectionOptions, ViewKind, parse_dxf_r12, verify_dxf_round_trip,
};
use brep_kernel::occt_native::{OcctShape, OcctSurfaceKind};
use brep_kernel::step::import_step_solid;
use cam::{BrepCamOptions, Operation, parse_gcode_rs274};
use desktop_studio::DesktopStudioApp;
use desktop_studio::cad_workspace::{
    CadAllDeliverables, CadBackend, CadPreset, CadWorkspace, CamPlanMode, StlCoordFrame,
    StlExportOptions, active_cad_backend, is_occt_available, parse_binary_stl_metrics,
    source_mesh_bounds_m, source_mesh_signed_volume_m3,
};
use desktop_studio::capability_pipeline::providers::studio_workflows::{
    execute_real_cad_cam_bundle_with_options, execute_real_cad_gcode_with_mode,
};
use desktop_studio::capability_pipeline::{
    default_brep_config, execute_real_cad_cam_bundle, execute_real_cad_gcode,
    execute_real_cad_solid,
};
use desktop_studio::studio_shell::CadStudioState;
use live_link::{LengthUnit, LiveDocument, MaterialSpec, SpatialFrame};
use parametric_cad::occt::{BOSS_EXTRUDE_ID, FlangedBracketParams};

/// Slices a STEP AP214 string from `ADVANCED_BREP_SHAPE_REPRESENTATION` onward so geometry
/// comparisons ignore OCCT's per-write header timestamp and monotonic writer counter.
fn step_brep_body(step_text: &str) -> &str {
    step_text
        .find("ADVANCED_BREP_SHAPE_REPRESENTATION")
        .map(|pos| &step_text[pos..])
        .unwrap_or(step_text)
}

fn find_circle_error(
    circles: &[(f64, f64, f64, &str)],
    cx_exp: f64,
    cy_exp: f64,
    r_exp: f64,
    layer: &str,
) -> Option<f64> {
    circles
        .iter()
        .filter(|&&(_, _, _, l)| l == layer)
        .map(|&(cx, cy, r, _)| ((cx - cx_exp).hypot(cy - cy_exp)).max((r - r_exp).abs()))
        .min_by(f64::total_cmp)
}

fn find_arc_error(
    arcs: &[(f64, f64, f64, &str)],
    cx_exp: f64,
    cy_exp: f64,
    r_exp: f64,
    layer: &str,
) -> Option<f64> {
    arcs.iter()
        .filter(|&&(_, _, _, l)| l == layer)
        .map(|&(cx, cy, r, _)| ((cx - cx_exp).hypot(cy - cy_exp)).max((r - r_exp).abs()))
        .min_by(f64::total_cmp)
}

fn find_vertical_line_error(
    lines: &[(f64, f64, f64, f64, &str, &str)],
    x_exp: f64,
    y0_exp: f64,
    y1_exp: f64,
    layer: &str,
    linetype: &str,
) -> Option<f64> {
    lines
        .iter()
        .filter(|&&(_, _, _, _, l, lt)| l == layer && lt == linetype)
        .map(|&(x1, y1, x2, y2, _, _)| {
            let (ya, yb) = if y1 <= y2 { (y1, y2) } else { (y2, y1) };
            let ex = (x1 - x_exp).abs().max((x2 - x_exp).abs());
            let ey = (ya - y0_exp).abs().max((yb - y1_exp).abs());
            ex.max(ey)
        })
        .min_by(f64::total_cmp)
}

fn assert_all_five_outputs_agree(
    label: &str,
    workspace: &CadWorkspace,
    deliverables: &CadAllDeliverables,
    expected: FlangedBracketParams,
) {
    let shape = workspace.shape().expect("live OCCT shape");
    assert!(
        shape.is_valid().expect("is_valid"),
        "{label}: OCCT shape invalid"
    );
    assert!(
        deliverables.counts.is_closed_solid,
        "{label}: expected closed solid"
    );

    // 0. Exact analytic vs OCCT B-rep volume and bounds
    let expected_vol_mm3 = expected.analytic_volume_mm3();
    let occt_vol_mm3 = deliverables.mass_props.volume_mm3;
    let rel_analytic_err = (occt_vol_mm3 - expected_vol_mm3).abs() / expected_vol_mm3;
    assert!(
        rel_analytic_err < 1e-4,
        "{label}: OCCT volume {occt_vol_mm3:.6} mm^3 vs analytic {expected_vol_mm3:.6} mm^3 (rel={rel_analytic_err:.3e})"
    );
    let total_h = expected.flange_thickness_mm + expected.boss_height_mm;
    let occt_extents_mm = [
        deliverables.mass_props.bbox_max[0] - deliverables.mass_props.bbox_min[0],
        deliverables.mass_props.bbox_max[1] - deliverables.mass_props.bbox_min[1],
        deliverables.mass_props.bbox_max[2] - deliverables.mass_props.bbox_min[2],
    ];
    for (axis, (&got, exp)) in occt_extents_mm
        .iter()
        .zip([expected.flange_width_mm, expected.flange_depth_mm, total_h])
        .enumerate()
    {
        assert!(
            (got - exp).abs() < 1e-4,
            "{label}: OCCT bbox extent[{axis}]={got:.6} vs expected {exp:.6}"
        );
    }

    // 1. VisBuffer mesh: builds ClusterDag, volume & bounds agree with OCCT B-rep
    let vis_dag = ClusterDag::build(&deliverables.visbuffer_mesh);
    assert!(
        !vis_dag.clusters.is_empty(),
        "{label}: VisBuffer ClusterDag must be non-empty"
    );
    let vis_vol_m3 = source_mesh_signed_volume_m3(&deliverables.visbuffer_mesh);
    let vis_vol_mm3 = LengthUnit::Meters.convert_volume(LengthUnit::Millimeters, vis_vol_m3);
    let vis_rel_err = (vis_vol_mm3 - occt_vol_mm3).abs() / occt_vol_mm3;
    assert!(
        vis_rel_err < 5e-3,
        "{label}: VisBuffer mesh volume {vis_vol_mm3:.4} mm^3 vs OCCT {occt_vol_mm3:.4} mm^3 (rel={vis_rel_err:.3e})"
    );
    let (vis_min_m, vis_max_m) =
        source_mesh_bounds_m(&deliverables.visbuffer_mesh).expect("visbuffer bounds");
    let vis_extents_m = [
        vis_max_m[0] - vis_min_m[0],
        vis_max_m[1] - vis_min_m[1],
        vis_max_m[2] - vis_min_m[2],
    ];
    let vis_extents_mm = SpatialFrame::rigid_body()
        .convert_dimensions(SpatialFrame::cad_brep(), vis_extents_m)
        .expect("convert visbuffer extents to CAD mm");
    for axis in 0..3 {
        assert!(
            (vis_extents_mm[axis] - occt_extents_mm[axis]).abs() < 0.05,
            "{label}: VisBuffer extent[{axis}]={:.4} mm vs OCCT {:.4} mm",
            vis_extents_mm[axis],
            occt_extents_mm[axis]
        );
    }

    // 2a. Default Binary STL (MetersYUp): matches VisBuffer mesh identically and OCCT volume
    assert_eq!(
        deliverables.stl.coord_frame,
        StlCoordFrame::MetersYUp,
        "{label}: default deliverable STL must preserve MetersYUp"
    );
    let (stl_tris, stl_vol_m3, stl_min_m, stl_max_m) =
        parse_binary_stl_metrics(&deliverables.stl.stl_bytes).expect("parse default binary STL");
    assert_eq!(
        stl_tris,
        deliverables.visbuffer_mesh.indices.len(),
        "{label}: default STL and VisBuffer must share exact triangle count"
    );
    let stl_vol_mm3 = LengthUnit::Meters.convert_volume(LengthUnit::Millimeters, stl_vol_m3);
    let stl_rel_err = (stl_vol_mm3 - occt_vol_mm3).abs() / occt_vol_mm3;
    assert!(
        stl_rel_err < 5e-3,
        "{label}: default STL signed volume {stl_vol_mm3:.4} mm^3 vs OCCT {occt_vol_mm3:.4} mm^3 (rel={stl_rel_err:.3e})"
    );
    assert!(
        (stl_vol_mm3 - vis_vol_mm3).abs() < 0.05,
        "{label}: default STL volume {stl_vol_mm3:.4} mm^3 vs VisBuffer volume {vis_vol_mm3:.4} mm^3"
    );
    for axis in 0..3 {
        assert!(
            (stl_min_m[axis] - vis_min_m[axis]).abs() < 1e-4
                && (stl_max_m[axis] - vis_max_m[axis]).abs() < 1e-4,
            "{label}: default MetersYUp STL bbox[{axis}] [{:.5}, {:.5}] m vs VisBuffer [{:.5}, {:.5}] m",
            stl_min_m[axis],
            stl_max_m[axis],
            vis_min_m[axis],
            vis_max_m[axis]
        );
    }

    // 2b. Explicit MillimetersZUp Binary STL: matches OCCT B-rep bbox & volume directly in mm/Z-up
    let stl_mm = workspace
        .export_stl_with_options(StlExportOptions::millimeters_zup())
        .expect("export explicit MillimetersZUp STL");
    assert_eq!(stl_mm.coord_frame, StlCoordFrame::MillimetersZUp);
    let (stl_mm_tris, stl_mm_vol_mm3, stl_mm_min, stl_mm_max) =
        parse_binary_stl_metrics(&stl_mm.stl_bytes).expect("parse mm/Z-up binary STL");
    assert_eq!(
        stl_mm_tris,
        deliverables.visbuffer_mesh.indices.len(),
        "{label}: mm/Z-up STL and VisBuffer must share exact triangle count"
    );
    assert!(
        (stl_mm_vol_mm3 - vis_vol_mm3).abs() < 0.05,
        "{label}: mm/Z-up STL volume {stl_mm_vol_mm3:.4} mm^3 vs VisBuffer {vis_vol_mm3:.4} mm^3"
    );
    for axis in 0..3 {
        assert!(
            (stl_mm_min[axis] - deliverables.mass_props.bbox_min[axis]).abs() < 0.05
                && (stl_mm_max[axis] - deliverables.mass_props.bbox_max[axis]).abs() < 0.05,
            "{label}: mm/Z-up STL bbox[{axis}] [{:.4}, {:.4}] vs OCCT [{:.4}, {:.4}]",
            stl_mm_min[axis],
            stl_mm_max[axis],
            deliverables.mass_props.bbox_min[axis],
            deliverables.mass_props.bbox_max[axis]
        );
    }

    // 3. STEP AP214: re-importable in OCCT with exact matching volume, topology & bounds
    assert!(
        deliverables.step.step_text.contains("ISO-10303-21")
            && deliverables.step.step_text.contains("AUTOMOTIVE_DESIGN"),
        "{label}: expected STEP AP214 header/schema"
    );
    let reimported = OcctShape::from_step_bytes(&deliverables.step.step_bytes, true)
        .expect("re-import STEP AP214 into OCCT");
    assert!(
        reimported.shape.is_valid().expect("reimported is_valid"),
        "{label}: re-imported STEP shape invalid"
    );
    let re_counts = reimported.shape.counts().expect("reimported counts");
    assert_eq!(
        re_counts.faces, deliverables.counts.faces,
        "{label}: STEP re-import face count mismatch"
    );
    let re_mass = reimported
        .shape
        .mass_properties()
        .expect("reimported mass_properties");
    let step_vol_err = (re_mass.volume_mm3 - occt_vol_mm3).abs();
    assert!(
        step_vol_err < 1e-3,
        "{label}: STEP re-imported volume {:.6} mm^3 vs OCCT {:.6} mm^3 (err={step_vol_err:.3e})",
        re_mass.volume_mm3,
        occt_vol_mm3
    );
    for axis in 0..3 {
        assert!(
            (re_mass.bbox_min[axis] - deliverables.mass_props.bbox_min[axis]).abs() < 1e-4
                && (re_mass.bbox_max[axis] - deliverables.mass_props.bbox_max[axis]).abs() < 1e-4,
            "{label}: STEP re-imported bbox[{axis}] mismatch"
        );
    }

    // 4. DXF R12: projected ARC/CIRCLE + HIDDEN lines accurate to < 1e-5 mm vs 3D B-rep
    let tol = 1e-5_f64;
    let rt = verify_dxf_round_trip(&deliverables.dxf.sheet, &deliverables.dxf.dxf_text, tol)
        .expect("DXF R12 round-trip verification");
    assert!(
        rt.max_coord_error_mm < tol,
        "{label}: DXF round-trip error {:.3e} >= {tol}",
        rt.max_coord_error_mm
    );
    assert!(
        rt.circle_count >= 7,
        "{label}: expected >= 7 projected DXF CIRCLEs (boss + fillet tangent + bore + 4 holes), got {}",
        rt.circle_count
    );
    assert!(
        rt.arc_count >= 4,
        "{label}: expected >= 4 projected DXF ARCs (boss-to-flange torus fillet in Front/Right views), got {}",
        rt.arc_count
    );

    let parsed_dxf = parse_dxf_r12(&deliverables.dxf.dxf_text).expect("parse DXF R12");
    let dxf_circles: Vec<(f64, f64, f64, &str)> = parsed_dxf
        .entities
        .iter()
        .filter_map(|e| match e {
            DxfEntity::Circle {
                layer,
                cx,
                cy,
                radius,
                ..
            } => Some((*cx, *cy, *radius, layer.as_str())),
            _ => None,
        })
        .collect();
    let dxf_arcs: Vec<(f64, f64, f64, &str)> = parsed_dxf
        .entities
        .iter()
        .filter_map(|e| match e {
            DxfEntity::Arc {
                layer,
                cx,
                cy,
                radius,
                ..
            } => Some((*cx, *cy, *radius, layer.as_str())),
            _ => None,
        })
        .collect();
    let dxf_lines: Vec<(f64, f64, f64, f64, &str, &str)> = parsed_dxf
        .entities
        .iter()
        .filter_map(|e| match e {
            DxfEntity::Line {
                layer,
                linetype,
                x1,
                y1,
                x2,
                y2,
            } => Some((*x1, *y1, *x2, *y2, layer.as_str(), linetype.as_str())),
            _ => None,
        })
        .collect();

    let cx = expected.flange_width_mm * 0.5;
    let cy = expected.flange_depth_mm * 0.5;
    let inset = expected.mount_hole_inset_mm;

    // Top view exact projected circles (< 1e-5 mm)
    let top_view = deliverables
        .dxf
        .sheet
        .views
        .iter()
        .find(|v| v.kind == ViewKind::Top)
        .expect("Top view");
    let top_off = top_view.offset_mm;
    for (name, exp_cx, exp_cy, exp_r) in [
        ("boss top circle", cx, cy, expected.boss_radius_mm),
        (
            "boss fillet tangent circle",
            cx,
            cy,
            expected.boss_radius_mm + expected.fillet_radius_mm,
        ),
        ("central bore circle", cx, cy, expected.bore_radius_mm),
        (
            "mount hole (0,0)",
            inset,
            inset,
            expected.mount_hole_radius_mm,
        ),
        (
            "mount hole (1,0)",
            expected.flange_width_mm - inset,
            inset,
            expected.mount_hole_radius_mm,
        ),
        (
            "mount hole (1,1)",
            expected.flange_width_mm - inset,
            expected.flange_depth_mm - inset,
            expected.mount_hole_radius_mm,
        ),
        (
            "mount hole (0,1)",
            inset,
            expected.flange_depth_mm - inset,
            expected.mount_hole_radius_mm,
        ),
    ] {
        let err = find_circle_error(
            &dxf_circles,
            top_off[0] + exp_cx,
            top_off[1] + exp_cy,
            exp_r,
            "VISIBLE",
        )
        .expect("expected visible circles in Top view");
        assert!(
            err < tol,
            "{label}: DXF Top {name} error {err:.3e} mm >= {tol}"
        );
    }

    // Front view hidden bore walls, hidden mounting hole walls, and torus fillet arcs (< 1e-5 mm)
    let front_view = deliverables
        .dxf
        .sheet
        .views
        .iter()
        .find(|v| v.kind == ViewKind::Front)
        .expect("Front view");
    let f_off = front_view.offset_mm;
    for bx in [cx - expected.bore_radius_mm, cx + expected.bore_radius_mm] {
        let err = find_vertical_line_error(
            &dxf_lines,
            f_off[0] + bx,
            f_off[1],
            f_off[1] + total_h,
            "HIDDEN",
            "DASHED",
        )
        .expect("expected Front HIDDEN bore wall line");
        assert!(
            err < tol,
            "{label}: DXF Front HIDDEN bore line x={bx} error {err:.3e} mm >= {tol}"
        );
    }
    for hx in [
        inset - expected.mount_hole_radius_mm,
        inset + expected.mount_hole_radius_mm,
        expected.flange_width_mm - inset - expected.mount_hole_radius_mm,
        expected.flange_width_mm - inset + expected.mount_hole_radius_mm,
    ] {
        let err = find_vertical_line_error(
            &dxf_lines,
            f_off[0] + hx,
            f_off[1],
            f_off[1] + expected.flange_thickness_mm,
            "HIDDEN",
            "DASHED",
        )
        .expect("expected Front HIDDEN mounting hole line");
        assert!(
            err < tol,
            "{label}: DXF Front HIDDEN hole line x={hx} error {err:.3e} mm >= {tol}"
        );
    }
    for side in [-1.0_f64, 1.0_f64] {
        let arc_cx = f_off[0] + cx + side * (expected.boss_radius_mm + expected.fillet_radius_mm);
        let arc_cy = f_off[1] + expected.flange_thickness_mm + expected.fillet_radius_mm;
        let err = find_arc_error(
            &dxf_arcs,
            arc_cx,
            arc_cy,
            expected.fillet_radius_mm,
            "VISIBLE",
        )
        .expect("expected Front torus fillet ARC");
        assert!(
            err < tol,
            "{label}: DXF Front torus fillet arc error {err:.3e} mm >= {tol}"
        );
    }

    // 5. CAM G-code + Exact OCCT B-rep Backplot: G81/G83 + Pocket + Contour + FaceMill, 0 gouges, 0 rapid crashes
    assert_eq!(deliverables.cam.mode, CamPlanMode::BrepDerived);
    let gcode = &deliverables.cam.plan.gcode;
    let parsed_nc = parse_gcode_rs274(gcode).expect("parse RS-274 G-code");
    assert!(
        !parsed_nc.moves.is_empty(),
        "{label}: CAM G-code must contain toolpath moves"
    );
    assert!(
        gcode.contains("G81") || gcode.contains("G83"),
        "{label}: CAM G-code must contain G81 or G83 canned drill cycle"
    );
    assert!(
        gcode.contains("G80"),
        "{label}: CAM G-code must cancel canned drill cycle with G80"
    );
    let has_facemill = deliverables
        .cam
        .plan
        .ops
        .iter()
        .any(|op| matches!(op, Operation::FaceMill { .. }));
    let has_drill = deliverables
        .cam
        .plan
        .ops
        .iter()
        .any(|op| matches!(op, Operation::Drill { .. }));
    let has_pocket = deliverables
        .cam
        .plan
        .ops
        .iter()
        .any(|op| matches!(op, Operation::Pocket2D { .. }));
    let has_contour = deliverables
        .cam
        .plan
        .ops
        .iter()
        .any(|op| matches!(op, Operation::Contour2D { .. }));
    assert!(
        has_facemill && has_drill && has_pocket && has_contour,
        "{label}: CAM plan must include FaceMill={has_facemill}, Drill={has_drill}, Pocket={has_pocket}, Contour={has_contour}"
    );
    assert!(
        (deliverables.cam.plan.features.top_plane_z - total_h).abs() < 1e-4,
        "{label}: CAM extracted top plane Z={:.4} vs B-rep total height {total_h:.4}",
        deliverables.cam.plan.features.top_plane_z
    );
    assert_eq!(
        deliverables.cam.backplot.gouge_count, 0,
        "{label}: CAM backplot must report 0 gouges"
    );
    assert_eq!(
        deliverables.cam.backplot.rapid_crash_count, 0,
        "{label}: CAM backplot must report 0 rapid crashes"
    );
    assert!(
        deliverables.cam.backplot.removed_volume_mm3 > 1000.0,
        "{label}: CAM backplot must remove real stock volume"
    );
}

#[test]
fn flanged_bracket_single_truth_initial_and_after_one_driving_dim_edit() {
    let params_a = FlangedBracketParams::default();
    let mut workspace =
        CadWorkspace::flanged_bracket("flanged_bracket_e2e", params_a).expect("create workspace");
    assert_eq!(workspace.backend(), CadBackend::Occt);
    let views = [ViewKind::Top, ViewKind::Front, ViewKind::Right];
    let dxf_opts = OcctProjectionOptions::default();
    let cam_opts = BrepCamOptions::default();

    // State A: Initial OCCT regeneration -> all 5 outputs
    let deliv_a = workspace
        .generate_all_deliverables(&views, &dxf_opts, &cam_opts)
        .expect("generate State A deliverables");
    assert_all_five_outputs_agree("State A (initial)", &workspace, &deliv_a, params_a);

    let mut doc = LiveDocument::new();
    workspace
        .publish_deliverables(&deliv_a, &mut doc, MaterialSpec::aluminum_6061())
        .expect("publish State A deliverables");
    assert!(
        doc.db
            .get_by_uri("cad://exports/flanged_bracket_e2e.step")
            .is_some()
    );
    assert!(
        doc.db
            .get_by_uri("cad://mfg/flanged_bracket_e2e.stl")
            .is_some()
    );
    assert!(
        doc.db
            .get_by_uri("cad://drawings/flanged_bracket_e2e.dxf")
            .is_some()
    );
    assert!(
        doc.db
            .get_by_uri("cad://cam/flanged_bracket_e2e.nc")
            .is_some()
    );

    // Edit 1 driving dimension (boss_h: 18.0 mm -> 26.0 mm) and regenerate in OCCT
    let new_boss_h = 26.0_f64;
    workspace
        .edit_dimension(BOSS_EXTRUDE_ID, "boss_h", new_boss_h)
        .expect("edit boss_h driving dimension");
    let params_b = FlangedBracketParams {
        boss_height_mm: new_boss_h,
        ..params_a
    };

    // State B: Post-edit OCCT regeneration -> all 5 outputs
    let deliv_b = workspace
        .generate_all_deliverables(&views, &dxf_opts, &cam_opts)
        .expect("generate State B deliverables");
    assert_all_five_outputs_agree("State B (boss_h=26mm)", &workspace, &deliv_b, params_b);

    // Cross-state proof that ALL 5 outputs moved together with the exact same B-rep delta
    let expected_delta_vol = params_b.analytic_volume_mm3() - params_a.analytic_volume_mm3();
    assert!(
        expected_delta_vol > 5_000.0,
        "dimension edit must produce substantial measurable volume change"
    );
    let occt_delta_vol = deliv_b.mass_props.volume_mm3 - deliv_a.mass_props.volume_mm3;
    assert!(
        (occt_delta_vol - expected_delta_vol).abs() < 1.0,
        "OCCT delta volume {occt_delta_vol:.4} vs analytic {expected_delta_vol:.4}"
    );
    let stl_delta_vol = deliv_b.stl.signed_volume_mm3 - deliv_a.stl.signed_volume_mm3;
    assert!(
        (stl_delta_vol - expected_delta_vol).abs() / expected_delta_vol < 1e-2,
        "STL delta volume {stl_delta_vol:.4} vs expected {expected_delta_vol:.4}"
    );
    let vis_delta_vol_mm3 = LengthUnit::Meters.convert_volume(
        LengthUnit::Millimeters,
        source_mesh_signed_volume_m3(&deliv_b.visbuffer_mesh)
            - source_mesh_signed_volume_m3(&deliv_a.visbuffer_mesh),
    );
    assert!(
        (vis_delta_vol_mm3 - expected_delta_vol).abs() / expected_delta_vol < 1e-2,
        "VisBuffer delta volume {vis_delta_vol_mm3:.4} vs expected {expected_delta_vol:.4}"
    );
    assert_ne!(
        deliv_a.step.step_bytes, deliv_b.step.step_bytes,
        "STEP AP214 bytes must update after dimension edit"
    );
    assert_ne!(
        deliv_a.dxf.dxf_text, deliv_b.dxf.dxf_text,
        "DXF R12 drawing must update after dimension edit"
    );
    assert_ne!(
        deliv_a.cam.plan.gcode, deliv_b.cam.plan.gcode,
        "CAM G-code must update after dimension edit"
    );
    assert!(
        (deliv_b.cam.plan.features.top_plane_z - deliv_a.cam.plan.features.top_plane_z - 8.0).abs()
            < 1e-4,
        "CAM extracted top Z must shift by exact +8.0 mm"
    );

    workspace
        .publish_deliverables(&deliv_b, &mut doc, MaterialSpec::aluminum_6061())
        .expect("re-publish State B deliverables");
}

#[test]
fn studio_cad_bundle_eliminates_split_brain_between_step_stl_dxf_cam_and_visbuffer() {
    let backend = active_cad_backend();

    // 1. Legacy default preset (`filleted_bracket`): preserves MetersYUp STL + FixedContourPocket CAM
    //    AND shares exact single truth across STEP, STL, VisBuffer, DXF, CAM, and interactive export_step_and_publish.
    let mut doc = LiveDocument::new();
    let mut cad = CadStudioState::default();
    let bundle = execute_real_cad_cam_bundle(&mut cad, &mut doc, MaterialSpec::aluminum_6061())
        .expect("execute_real_cad_cam_bundle");

    // Verify interactive export_step_and_publish produces the exact same B-rep STEP as bundle & execute_real_cad_solid
    let mut interactive_doc = LiveDocument::new();
    let mut interactive_cad = CadStudioState::default();
    let (step_uri, interactive_step) = interactive_cad
        .export_step_and_publish(&mut interactive_doc)
        .expect("interactive export_step_and_publish");
    assert_eq!(step_uri, "cad://exports/filleted_bracket.step");
    assert_eq!(
        step_brep_body(&interactive_step),
        step_brep_body(&bundle.cad.step_text),
        "interactive export_step_and_publish must publish the exact same STEP B-rep as execute_real_cad_cam_bundle"
    );

    let ws = CadWorkspace::from_cad_studio_state(&cad).expect("CadWorkspace from CadStudioState");
    assert_eq!(ws.backend(), backend);
    let vis_mesh = ws.build_visbuffer_mesh().expect("build VisBuffer mesh");
    let vis_vol_m3 = source_mesh_signed_volume_m3(&vis_mesh);
    let vis_vol_mm3 = LengthUnit::Meters.convert_volume(LengthUnit::Millimeters, vis_vol_m3);

    let (_stl_tris, stl_vol_m3, _stl_min_m, _stl_max_m) =
        parse_binary_stl_metrics(&bundle.stl_bytes).expect("parse default MetersYUp binary STL");
    let stl_vol_mm3 = LengthUnit::Meters.convert_volume(LengthUnit::Millimeters, stl_vol_m3);
    assert!(
        (vis_vol_mm3 - stl_vol_mm3).abs() < 0.5,
        "Studio VisBuffer volume {vis_vol_mm3:.4} mm^3 must match default STL volume {stl_vol_mm3:.4} mm^3"
    );

    match backend {
        CadBackend::Occt => {
            let reimported = OcctShape::from_step_bytes(bundle.cad.step_text.as_bytes(), true)
                .expect("re-import Studio STEP AP214");
            let step_vol_mm3 = reimported
                .shape
                .mass_properties()
                .expect("STEP mass_properties")
                .volume_mm3;
            let rel_err = (stl_vol_mm3 - step_vol_mm3).abs() / step_vol_mm3;
            assert!(
                rel_err < 5e-3,
                "Studio STL volume {stl_vol_mm3:.4} mm^3 must match OCCT STEP volume {step_vol_mm3:.4} mm^3 (rel={rel_err:.3e})"
            );
        }
        CadBackend::PureRust => {
            let brep_cfg = default_brep_config().expect("brep config");
            let imported = import_step_solid(&bundle.cad.step_text, &brep_cfg)
                .expect("re-import pure-Rust STEP AP214");
            assert_eq!(imported.solid.faces().len(), bundle.cad.face_count);
            let step_vol_mm3 = imported
                .solid
                .mass_properties()
                .expect("pure-Rust STEP mass_properties")
                .volume_mm3;
            let rel_err = (stl_vol_mm3 - step_vol_mm3).abs() / step_vol_mm3;
            assert!(
                rel_err < 5e-3,
                "PureRust Studio STL volume {stl_vol_mm3:.4} mm^3 must match STEP volume {step_vol_mm3:.4} mm^3 (rel={rel_err:.3e})"
            );
            let vis_dag = ClusterDag::build(&vis_mesh);
            assert!(
                !vis_dag.clusters.is_empty(),
                "PureRust VisBuffer ClusterDag must be non-empty"
            );
        }
    }

    assert!(
        doc.db
            .get_by_uri(&format!("cad://drawings/{}.dxf", bundle.cad.part_id))
            .is_some(),
        "expected DXF R12 drawing published in AssetDb"
    );
    assert!(
        !bundle.gcode_text.contains("G81") && !bundle.gcode_text.contains("G83"),
        "legacy filleted_bracket default CAM must keep fixed contour+pocket plan (no drill cycle)"
    );
    assert_eq!(bundle.backplot.gouge_count, 0);
    assert_eq!(bundle.backplot.rapid_crash_count, 0);

    // 2. Additive multi-feature B-rep preset (`flanged_bracket_brep`) with explicit MillimetersZUp STL
    let mut brep_doc = LiveDocument::new();
    let mut brep_cad = CadStudioState::default();
    brep_cad
        .select_solid_by_name("flanged_bracket_brep")
        .expect("select flanged_bracket_brep");
    let brep_bundle = execute_real_cad_cam_bundle_with_options(
        &mut brep_cad,
        &mut brep_doc,
        MaterialSpec::aluminum_6061(),
        StlExportOptions::millimeters_zup(),
        CamPlanMode::Auto,
    )
    .expect("execute_real_cad_cam_bundle_with_options for flanged_bracket_brep");

    let mut brep_int_doc = LiveDocument::new();
    let mut brep_int_cad = brep_cad.clone();
    let (brep_step_uri, brep_int_step) = brep_int_cad
        .export_step_and_publish(&mut brep_int_doc)
        .expect("interactive export_step_and_publish for flanged_bracket_brep");
    assert_eq!(brep_step_uri, "cad://exports/flanged_bracket_brep.step");
    assert_eq!(
        step_brep_body(&brep_int_step),
        step_brep_body(&brep_bundle.cad.step_text),
        "flanged_bracket_brep interactive STEP must match bundle STEP"
    );

    let (_mm_tris, stl_mm_vol_mm3, _mm_min, _mm_max) =
        parse_binary_stl_metrics(&brep_bundle.stl_bytes).expect("parse mm/Z-up STL");
    match backend {
        CadBackend::Occt => {
            let reimported = OcctShape::from_step_bytes(brep_bundle.cad.step_text.as_bytes(), true)
                .expect("re-import flanged_bracket_brep STEP");
            let step_vol_mm3 = reimported
                .shape
                .mass_properties()
                .expect("STEP mass_properties")
                .volume_mm3;
            let rel = (stl_mm_vol_mm3 - step_vol_mm3).abs() / step_vol_mm3;
            assert!(
                rel < 5e-3,
                "flanged_bracket_brep mm/Z-up STL {stl_mm_vol_mm3:.4} vs STEP {step_vol_mm3:.4} (rel={rel:.3e})"
            );
            assert!(
                brep_bundle.gcode_text.contains("G81") || brep_bundle.gcode_text.contains("G83"),
                "flanged_bracket_brep in OCCT mode must emit B-rep drill cycle G81/G83"
            );
            assert!(brep_bundle.gcode_text.contains("G80"));
        }
        CadBackend::PureRust => {
            let brep_cfg = default_brep_config().expect("brep config");
            let imported = import_step_solid(&brep_bundle.cad.step_text, &brep_cfg)
                .expect("re-import pure-Rust flanged_bracket_brep STEP");
            assert_eq!(imported.solid.faces().len(), brep_bundle.cad.face_count);
            let step_vol_mm3 = imported
                .solid
                .mass_properties()
                .expect("pure-Rust STEP mass_properties")
                .volume_mm3;
            let rel = (stl_mm_vol_mm3 - step_vol_mm3).abs() / step_vol_mm3;
            assert!(
                rel < 5e-3,
                "PureRust flanged_bracket_brep mm/Z-up STL {stl_mm_vol_mm3:.4} vs STEP {step_vol_mm3:.4} (rel={rel:.3e})"
            );
        }
    }
    assert_eq!(brep_bundle.backplot.gouge_count, 0);
    assert_eq!(brep_bundle.backplot.rapid_crash_count, 0);
}

#[test]
fn chamfered_block_uses_planar_chamfer_not_fillet_in_both_backends() {
    let mut cad = CadStudioState::default();
    cad.select_solid_by_name("chamfered_block")
        .expect("select chamfered_block");

    // 1. Pure-Rust backend (always exercised, even when OCCT is staged)
    let pr_ws = CadWorkspace::from_cad_studio_state_with_backend(&cad, CadBackend::PureRust)
        .expect("PureRust chamfered_block");
    assert_eq!(pr_ws.preset(), Some(CadPreset::ChamferedBlock));
    let pr_step = pr_ws
        .export_step_ap214()
        .expect("PureRust chamfered_block STEP");
    assert!(
        !pr_step.step_text.contains("CYLINDRICAL_SURFACE("),
        "PureRust chamfered_block must use planar chamfer, not cylindrical fillet"
    );
    assert!(
        pr_step.counts.faces > 6,
        "PureRust chamfered_block must create real chamfer face(s), got {}",
        pr_step.counts.faces
    );
    let brep_cfg = default_brep_config().expect("brep config");
    let imported = import_step_solid(&pr_step.step_text, &brep_cfg)
        .expect("brep-kernel STEP roundtrip for chamfered_block");
    assert_eq!(imported.solid.faces().len(), pr_step.counts.faces as usize);
    let w_mm = f64::from(cad.dims_m[0]) * 1000.0;
    let d_mm = f64::from(cad.dims_m[2]) * 1000.0;
    let h_mm = f64::from(cad.dims_m[1]) * 1000.0;
    let c_mm = f64::from(cad.fillet_r_m) * 1000.0;
    let expected_pr_vol = (w_mm * d_mm - 0.5 * c_mm * c_mm) * h_mm;
    assert!(
        (pr_step.mass_props.volume_mm3 - expected_pr_vol).abs() < 1e-2,
        "PureRust chamfered_block volume {:.4} vs exact single-edge chamfer {expected_pr_vol:.4}",
        pr_step.mass_props.volume_mm3
    );

    // 2. Active backend (OCCT when staged; verifies 4 planar vertical chamfers, 0 cylindrical/torus faces)
    let active_ws =
        CadWorkspace::from_cad_studio_state(&cad).expect("active backend chamfered_block");
    let active_step = active_ws
        .export_step_ap214()
        .expect("active backend chamfered_block STEP");
    assert!(
        !active_step.step_text.contains("CYLINDRICAL_SURFACE("),
        "active backend chamfered_block must NOT contain CYLINDRICAL_SURFACE"
    );
    assert!(
        active_step.counts.faces > 6,
        "active backend chamfered_block must have >6 faces"
    );
    if active_ws.backend() == CadBackend::Occt {
        let shape = active_ws.shape().expect("OCCT chamfered_block shape");
        let faces = shape
            .inspect_faces()
            .expect("inspect chamfered_block faces");
        assert!(
            faces
                .iter()
                .all(|f| matches!(f.surface, OcctSurfaceKind::Plane { .. })),
            "OCCT chamfered_block must have only planar faces (no cylindrical/torus fillets)"
        );
        let expected_occt_vol = (w_mm * d_mm - 2.0 * c_mm * c_mm) * h_mm;
        assert!(
            (active_step.mass_props.volume_mm3 - expected_occt_vol).abs() < 1e-4,
            "OCCT chamfered_block volume {:.6} vs exact 4-edge chamfer {expected_occt_vol:.6}",
            active_step.mass_props.volume_mm3
        );
    }
}

#[test]
fn no_silent_dimension_or_fillet_clamping_exact_geometry_or_visible_error() {
    // 1. Valid UI defaults ([0.24, 0.14, 0.08] m Y-up -> [240, 80, 140] mm Z-up, fillet 12 mm)
    //    must build exact requested dimensions & fillet across all 5 presets without clamping.
    for idx in 0..5 {
        let cad = CadStudioState {
            solid_kind_idx: idx,
            ..CadStudioState::default()
        };
        for backend in [CadBackend::PureRust, active_cad_backend()] {
            let ws = CadWorkspace::from_cad_studio_state_with_backend(&cad, backend)
                .unwrap_or_else(|e| panic!("preset idx={idx} backend={backend:?} failed: {e}"));
            let mass = ws.mass_properties().expect("mass_properties");
            let ext = [
                mass.bbox_max[0] - mass.bbox_min[0],
                mass.bbox_max[1] - mass.bbox_min[1],
                mass.bbox_max[2] - mass.bbox_min[2],
            ];
            for (axis, (&got, exp)) in ext.iter().zip([240.0, 80.0, 140.0]).enumerate() {
                assert!(
                    (got - exp).abs() < 1e-3,
                    "preset idx={idx} backend={backend:?} extent[{axis}]={got:.6} != {exp:.6}"
                );
            }
        }
    }

    // 2. Small valid dimensions well below the old 40 mm silent floor ([18, 14, 16] mm Z-up)
    //    must build at exact [18, 14, 16] mm rather than silently raising to 40 mm.
    let small_valid = CadStudioState {
        solid_kind_idx: 0,
        dims_m: [0.018, 0.016, 0.014],
        fillet_r_m: 0.001,
        ..CadStudioState::default()
    };
    for backend in [CadBackend::PureRust, active_cad_backend()] {
        let ws = CadWorkspace::from_cad_studio_state_with_backend(&small_valid, backend)
            .unwrap_or_else(|e| panic!("small valid dims backend={backend:?} failed: {e}"));
        let mass = ws.mass_properties().expect("mass_properties");
        let ext = [
            mass.bbox_max[0] - mass.bbox_min[0],
            mass.bbox_max[1] - mass.bbox_min[1],
            mass.bbox_max[2] - mass.bbox_min[2],
        ];
        for (axis, (&got, exp)) in ext.iter().zip([18.0, 14.0, 16.0]).enumerate() {
            assert!(
                (got - exp).abs() < 1e-3,
                "small valid dims backend={backend:?} extent[{axis}]={got:.6} != {exp:.6} (must not clamp up to 40 mm)"
            );
        }
    }

    // 3. Invalid/unbuildable dimensions and fillet radii must return visible errors (never silently clamp).
    let invalid_cases = [
        (
            "fillet exceeds 0.45 * min_xy",
            CadStudioState {
                solid_kind_idx: 0,
                dims_m: [0.02, 0.02, 0.02],
                fillet_r_m: 0.012,
                ..CadStudioState::default()
            },
        ),
        (
            "negative fillet radius",
            CadStudioState {
                solid_kind_idx: 0,
                dims_m: [0.24, 0.14, 0.08],
                fillet_r_m: -0.005,
                ..CadStudioState::default()
            },
        ),
        (
            "NaN fillet radius",
            CadStudioState {
                solid_kind_idx: 0,
                dims_m: [0.24, 0.14, 0.08],
                fillet_r_m: f32::NAN,
                ..CadStudioState::default()
            },
        ),
        (
            "zero dimension",
            CadStudioState {
                solid_kind_idx: 0,
                dims_m: [0.0, 0.14, 0.08],
                fillet_r_m: 0.0,
                ..CadStudioState::default()
            },
        ),
        (
            "negative dimension",
            CadStudioState {
                solid_kind_idx: 2,
                dims_m: [-0.10, 0.14, 0.08],
                fillet_r_m: 0.005,
                ..CadStudioState::default()
            },
        ),
    ];
    for (desc, bad_cad) in &invalid_cases {
        for backend in [CadBackend::PureRust, active_cad_backend()] {
            let err = CadWorkspace::from_cad_studio_state_with_backend(bad_cad, backend)
                .err()
                .unwrap_or_else(|| {
                    panic!("expected Err for `{desc}` under {backend:?}, got Ok (silent clamp?)")
                });
            assert!(
                !err.is_empty(),
                "error message for `{desc}` must be visible"
            );
        }
    }

    // 4. OCCT-specific geometric clearance limits (e.g., fillet exceeding L-leg thickness or
    //    flanged_bracket_brep boss clearance) must also return visible Err instead of clamping.
    if active_cad_backend() == CadBackend::Occt {
        let oversized_l_fillet = CadStudioState {
            solid_kind_idx: 0,
            dims_m: [0.24, 0.14, 0.08],
            fillet_r_m: 0.030, // 30 mm > 0.49 * min(tx, tz) = 24.7 mm
            ..CadStudioState::default()
        };
        assert!(
            CadWorkspace::from_cad_studio_state(&oversized_l_fillet).is_err(),
            "filleted_bracket oversized fillet must return Err, not silently clamp"
        );

        let oversized_boss_fillet = CadStudioState {
            solid_kind_idx: 3, // flanged_bracket_brep
            dims_m: [0.24, 0.14, 0.08],
            fillet_r_m: 0.025, // 25 mm > boss_to_edge_clearance (20.8 mm)
            ..CadStudioState::default()
        };
        assert!(
            CadWorkspace::from_cad_studio_state(&oversized_boss_fillet).is_err(),
            "flanged_bracket_brep oversized boss fillet must return Err, not silently clamp to 4 mm"
        );
    }
}

#[test]
fn stl_coord_frame_default_meters_yup_and_explicit_mm_zup_option() {
    let mut cad = CadStudioState::default();
    cad.select_solid_by_name("flanged_plate")
        .expect("select flanged_plate");

    for backend in [CadBackend::PureRust, active_cad_backend()] {
        let ws = CadWorkspace::from_cad_studio_state_with_backend(&cad, backend)
            .expect("create CadWorkspace");

        // Default STL: MetersYUp (matches pre-GAP-09 SourceMesh STL)
        let stl_default = ws.export_stl().expect("default export_stl");
        assert_eq!(stl_default.coord_frame, StlCoordFrame::MetersYUp);
        let (tris_m, vol_m3, min_m, max_m) =
            parse_binary_stl_metrics(&stl_default.stl_bytes).expect("parse MetersYUp STL");

        // Explicit MillimetersZUp STL: 1000x scale with Z-up axis convention
        let stl_mm = ws
            .export_stl_with_options(StlExportOptions::millimeters_zup())
            .expect("explicit MillimetersZUp export_stl");
        assert_eq!(stl_mm.coord_frame, StlCoordFrame::MillimetersZUp);
        let (tris_mm, vol_mm3, min_mm, max_mm) =
            parse_binary_stl_metrics(&stl_mm.stl_bytes).expect("parse MillimetersZUp STL");

        assert_eq!(
            tris_m, tris_mm,
            "triangle count must match across STL frames"
        );
        let vol_rel = ((vol_m3 * 1e9) - vol_mm3).abs() / vol_mm3;
        assert!(
            vol_rel < 1e-4,
            "backend={backend:?}: STL volume m^3*1e9 vs mm^3 mismatch (rel={vol_rel:.3e})"
        );

        // MetersYUp extents: [X=0.24, Y=0.14, Z=0.08] m, centered at origin
        for (axis, exp_m) in [0.24_f64, 0.14, 0.08].into_iter().enumerate() {
            let ext = max_m[axis] - min_m[axis];
            assert!(
                (ext - exp_m).abs() < 2e-3,
                "backend={backend:?}: default MetersYUp extent[{axis}]={ext:.5} m != {exp_m:.5} m"
            );
            assert!(
                min_m[axis] < 0.0 && max_m[axis] > 0.0,
                "backend={backend:?}: default MetersYUp STL must be centered around origin"
            );
        }

        // MillimetersZUp extents: [X=240, Y=80, Z=140] mm, corner-min origin [0..ext]
        for (axis, exp_mm) in [240.0_f64, 80.0, 140.0].into_iter().enumerate() {
            let ext = max_mm[axis] - min_mm[axis];
            assert!(
                (ext - exp_mm).abs() < 0.2,
                "backend={backend:?}: MillimetersZUp extent[{axis}]={ext:.4} mm != {exp_mm:.4} mm"
            );
            assert!(
                min_mm[axis].abs() < 0.2,
                "backend={backend:?}: MillimetersZUp min[{axis}]={:.4} mm should be near 0",
                min_mm[axis]
            );
        }
    }

    // Verify DesktopStudioApp::export_cad_stl_to_scratch (default) and _with_options (mm/Z-up)
    let mut app = DesktopStudioApp::new();
    app.workspace
        .interactive
        .cad
        .select_solid_by_name("flanged_plate")
        .expect("select flanged_plate");

    let (path_m, bytes_m) = app
        .export_cad_stl_to_scratch()
        .expect("export_cad_stl_to_scratch default");
    assert!(bytes_m > 84);
    let raw_m = std::fs::read(&path_m).expect("read default scratch STL");
    let (_, _, min_m, max_m) = parse_binary_stl_metrics(&raw_m).expect("parse scratch default STL");
    assert!((max_m[0] - min_m[0] - 0.24).abs() < 2e-3);
    assert!((max_m[1] - min_m[1] - 0.14).abs() < 2e-3);
    assert!((max_m[2] - min_m[2] - 0.08).abs() < 2e-3);
    let rec_m = app
        .workspace
        .context
        .doc
        .db
        .get_by_uri("cad://mfg/flanged_plate.stl")
        .expect("AssetDb default STL record");
    assert_eq!(rec_m.metadata.get("unit").map(String::as_str), Some("m"));
    assert_eq!(rec_m.metadata.get("up_axis").map(String::as_str), Some("Y"));

    let (path_mm, bytes_mm) = app
        .export_cad_stl_to_scratch_with_options(StlExportOptions::millimeters_zup())
        .expect("export_cad_stl_to_scratch_with_options mm/Z-up");
    assert!(bytes_mm > 84);
    let raw_mm = std::fs::read(&path_mm).expect("read mm/Z-up scratch STL");
    let (_, _, min_mm, max_mm) =
        parse_binary_stl_metrics(&raw_mm).expect("parse scratch mm/Z-up STL");
    assert!((max_mm[0] - min_mm[0] - 240.0).abs() < 0.2);
    assert!((max_mm[1] - min_mm[1] - 80.0).abs() < 0.2);
    assert!((max_mm[2] - min_mm[2] - 140.0).abs() < 0.2);
    let rec_mm = app
        .workspace
        .context
        .doc
        .db
        .get_by_uri("cad://mfg/flanged_plate.stl")
        .expect("AssetDb mm/Z-up STL record");
    assert_eq!(rec_mm.metadata.get("unit").map(String::as_str), Some("mm"));
    assert_eq!(
        rec_mm.metadata.get("up_axis").map(String::as_str),
        Some("Z")
    );
    let _ = std::fs::remove_file(&path_mm);
}

#[test]
fn legacy_presets_preserve_geometry_and_gcode_while_new_brep_presets_add_features_and_brep_cam() {
    // Unknown preset name must fail closed
    let mut probe = CadStudioState::default();
    assert!(probe.select_solid_by_name("nonexistent_preset").is_err());

    // 1. Legacy presets (0..=2) preserve pre-GAP-09 geometry & FixedContourPocket G-code by default
    for name in ["filleted_bracket", "flanged_plate", "chamfered_block"] {
        let mut cad = CadStudioState::default();
        cad.select_solid_by_name(name)
            .expect("select legacy preset");
        assert!(!cad.is_brep_feature_preset());

        let ws = CadWorkspace::from_cad_studio_state(&cad).expect("legacy CadWorkspace");
        let cam_opts = ws.recommended_cam_options().expect("cam opts");
        let cam = ws
            .export_cam_gcode(&cam_opts)
            .expect("legacy default CAM G-code");
        assert_eq!(
            cam.mode,
            CamPlanMode::FixedContourPocket,
            "legacy preset `{name}` must default to FixedContourPocket G-code"
        );
        assert!(
            cam.plan
                .ops
                .iter()
                .any(|op| matches!(op, Operation::Contour2D { .. })),
            "legacy preset `{name}` must include Contour2D"
        );
        assert!(
            cam.plan
                .ops
                .iter()
                .any(|op| matches!(op, Operation::Pocket2D { .. })),
            "legacy preset `{name}` must include Pocket2D"
        );
        assert!(
            !cam.plan.gcode.contains("G81") && !cam.plan.gcode.contains("G83"),
            "legacy preset `{name}` default G-code must not inject drill cycles"
        );
        assert_eq!(cam.backplot.gouge_count, 0);
        assert_eq!(cam.backplot.rapid_crash_count, 0);

        // In OCCT mode, verify legacy shapes have NO surprise boss/bore/torus fillet
        if ws.backend() == CadBackend::Occt {
            let faces = ws.shape().unwrap().inspect_faces().expect("inspect faces");
            let torus_count = faces
                .iter()
                .filter(|f| matches!(f.surface, OcctSurfaceKind::Torus { .. }))
                .count();
            assert_eq!(
                torus_count, 0,
                "legacy preset `{name}` must not add a toroidal boss fillet"
            );
        }
    }

    // 2. New additive B-rep presets (3..=4) provide boss/bore/hole B-rep geometry & B-rep CAM in OCCT mode
    for name in ["flanged_bracket_brep", "boss_flanged_plate"] {
        let mut cad = CadStudioState::default();
        cad.select_solid_by_name(name).expect("select B-rep preset");
        assert!(cad.is_brep_feature_preset());

        let ws = CadWorkspace::from_cad_studio_state(&cad).expect("B-rep CadWorkspace");
        let mut doc = LiveDocument::new();
        let (_uri, gcode, backplot) =
            execute_real_cad_gcode(&mut cad, &mut doc).expect("execute_real_cad_gcode");
        assert_eq!(backplot.gouge_count, 0);
        assert_eq!(backplot.rapid_crash_count, 0);

        // Explicit FixedContourPocket option still works on new presets too
        let mut fixed_doc = LiveDocument::new();
        let (_f_uri, fixed_gcode, fixed_bp) = execute_real_cad_gcode_with_mode(
            &mut cad,
            &mut fixed_doc,
            CamPlanMode::FixedContourPocket,
        )
        .expect("explicit FixedContourPocket on B-rep preset");
        assert!(!fixed_gcode.contains("G81") && !fixed_gcode.contains("G83"));
        assert_eq!(fixed_bp.gouge_count, 0);
        assert_eq!(fixed_bp.rapid_crash_count, 0);

        if ws.backend() == CadBackend::Occt {
            let faces = ws.shape().unwrap().inspect_faces().expect("inspect faces");
            let cyl_count = faces
                .iter()
                .filter(|f| matches!(f.surface, OcctSurfaceKind::Cylinder { .. }))
                .count();
            assert!(
                cyl_count >= 5,
                "B-rep preset `{name}` must contain cylindrical bore/hole/boss faces, got {cyl_count}"
            );
            if name == "flanged_bracket_brep" {
                let torus_count = faces
                    .iter()
                    .filter(|f| matches!(f.surface, OcctSurfaceKind::Torus { .. }))
                    .count();
                assert!(
                    torus_count >= 1,
                    "flanged_bracket_brep must contain toroidal boss-to-flange fillet"
                );
            }
            assert!(
                gcode.contains("G81") || gcode.contains("G83"),
                "B-rep preset `{name}` in OCCT mode must emit G81/G83 drill cycle"
            );
            assert!(gcode.contains("G80"));
        }
    }

    // 3. Explicit BrepDerived CAM in PureRust mode must fail closed with a clear error
    let mut brep_cad = CadStudioState::default();
    brep_cad
        .select_solid_by_name("flanged_bracket_brep")
        .unwrap();
    let pr_ws = CadWorkspace::from_cad_studio_state_with_backend(&brep_cad, CadBackend::PureRust)
        .expect("PureRust workspace");
    let cam_opts = pr_ws.recommended_cam_options().unwrap();
    let err = pr_ws
        .export_cam_gcode_with_mode(&cam_opts, CamPlanMode::BrepDerived)
        .expect_err("BrepDerived CAM must fail closed in PureRust mode");
    assert!(
        err.contains("OCCT"),
        "expected error mentioning OCCT requirement, got: {err}"
    );
}

fn verify_all_six_studio_entry_points_pure_rust_without_occt() {
    assert!(
        !is_occt_available(),
        "OCCT must genuinely fail to load in OCCT-absent verification"
    );
    assert_eq!(active_cad_backend(), CadBackend::PureRust);

    let brep_cfg = default_brep_config().expect("default_brep_config");

    // 1. load_parametric_cad_to_visbuffer
    let mut app = DesktopStudioApp::new();
    app.paused = true;
    app.load_parametric_cad_to_visbuffer()
        .expect("PureRust load_parametric_cad_to_visbuffer");
    let frame_hash = app.step_and_render().expect("render PureRust CAD mesh");
    assert_ne!(frame_hash, 0);

    // 2. export_cad_stl_to_scratch (default MetersYUp + explicit MillimetersZUp)
    let (stl_m_path, stl_m_len) = app
        .export_cad_stl_to_scratch()
        .expect("PureRust export_cad_stl_to_scratch");
    assert!(stl_m_len > 84);
    let stl_m_raw = std::fs::read(&stl_m_path).expect("read PureRust default STL");
    let (_, _, min_m, max_m) = parse_binary_stl_metrics(&stl_m_raw).expect("parse PureRust STL");
    assert!((max_m[0] - min_m[0] - 0.24).abs() < 2e-3);
    assert!((max_m[1] - min_m[1] - 0.14).abs() < 2e-3);
    assert!((max_m[2] - min_m[2] - 0.08).abs() < 2e-3);

    let (stl_mm_path, stl_mm_len) = app
        .export_cad_stl_to_scratch_with_options(StlExportOptions::millimeters_zup())
        .expect("PureRust export_cad_stl_to_scratch_with_options");
    assert!(stl_mm_len > 84);
    let stl_mm_raw = std::fs::read(&stl_mm_path).expect("read PureRust mm/Z-up STL");
    let (_, _, min_mm, max_mm) =
        parse_binary_stl_metrics(&stl_mm_raw).expect("parse PureRust mm/Z-up STL");
    assert!((max_mm[0] - min_mm[0] - 240.0).abs() < 0.2);
    assert!((max_mm[1] - min_mm[1] - 80.0).abs() < 0.2);
    assert!((max_mm[2] - min_mm[2] - 140.0).abs() < 0.2);
    let _ = std::fs::remove_file(&stl_mm_path);

    // 3. execute_real_cad_solid (+ brep_kernel::step::import_step_solid roundtrip)
    let mut doc = LiveDocument::new();
    let mut cad = CadStudioState::default();
    let solid_res = execute_real_cad_solid(&mut cad, &mut doc, MaterialSpec::aluminum_6061())
        .expect("PureRust execute_real_cad_solid");
    assert!(solid_res.face_count > 6);
    let imported = import_step_solid(&solid_res.step_text, &brep_cfg)
        .expect("PureRust STEP roundtrip via brep_kernel::step::import_step_solid");
    assert_eq!(imported.solid.faces().len(), solid_res.face_count);

    // 4. execute_real_cad_gcode
    let (nc_uri, gcode_text, backplot) =
        execute_real_cad_gcode(&mut cad, &mut doc).expect("PureRust execute_real_cad_gcode");
    assert_eq!(nc_uri, "cad://cam/filleted_bracket.nc");
    let parsed_nc = parse_gcode_rs274(&gcode_text).expect("parse PureRust RS-274 G-code");
    assert!(parsed_nc.moves.len() > 10);
    assert_eq!(backplot.gouge_count, 0);
    assert_eq!(backplot.rapid_crash_count, 0);

    // 5. execute_real_cad_cam_bundle (single truth across STEP, STL, VisBuffer, DXF, CAM)
    let mut bundle_doc = LiveDocument::new();
    let mut bundle_cad = CadStudioState::default();
    let bundle = execute_real_cad_cam_bundle(
        &mut bundle_cad,
        &mut bundle_doc,
        MaterialSpec::aluminum_6061(),
    )
    .expect("PureRust execute_real_cad_cam_bundle");
    assert_eq!(bundle.cad.step_text, solid_res.step_text);
    assert!(bundle.stl_bytes.len() > 84);
    let (_stl_tris, bundle_stl_vol_m3, _, _) =
        parse_binary_stl_metrics(&bundle.stl_bytes).expect("parse PureRust bundle STL");
    let bundle_stl_vol_mm3 =
        LengthUnit::Meters.convert_volume(LengthUnit::Millimeters, bundle_stl_vol_m3);
    let step_vol_mm3 = imported
        .solid
        .mass_properties()
        .expect("PureRust STEP mass_properties")
        .volume_mm3;
    let rel_err = (bundle_stl_vol_mm3 - step_vol_mm3).abs() / step_vol_mm3;
    assert!(
        rel_err < 5e-3,
        "PureRust bundle STL volume {bundle_stl_vol_mm3:.4} mm^3 must match STEP volume {step_vol_mm3:.4} mm^3 (rel={rel_err:.3e})"
    );
    assert!(
        bundle_doc
            .db
            .get_by_uri("cad://drawings/filleted_bracket.dxf")
            .is_some()
    );
    assert_eq!(bundle.backplot.gouge_count, 0);
    assert_eq!(bundle.backplot.rapid_crash_count, 0);

    // 6. studio_shell/interactive.rs::export_step_and_publish (exact same single-truth STEP!)
    let mut int_doc = LiveDocument::new();
    let mut int_cad = CadStudioState::default();
    let (step_uri, int_step) = int_cad
        .export_step_and_publish(&mut int_doc)
        .expect("PureRust export_step_and_publish");
    assert_eq!(step_uri, "cad://exports/filleted_bracket.step");
    assert_eq!(
        int_step, solid_res.step_text,
        "PureRust export_step_and_publish must produce byte-identical STEP to execute_real_cad_solid"
    );
    let body = int_doc
        .spawn_game_body("filleted_bracket")
        .expect("spawn_game_body after PureRust export_step_and_publish");
    assert!(body.mass_kg > 0.0);

    println!("PURE_RUST_ALL_6_ENTRY_POINTS_VERIFIED");
}

#[test]
fn pure_rust_fallback_all_studio_entry_points_without_occt() {
    if std::env::var("FORGE_TEST_REQUIRE_OCCT_ABSENT").as_deref() == Ok("1") || !is_occt_available()
    {
        verify_all_six_studio_entry_points_pure_rust_without_occt();
        return;
    }

    // When OCCT IS staged in the parent process, spawn an isolated child process with OCCT
    // disabled so the process-global OnceLock genuinely observes OCCT unavailable.
    let scratch_dir = std::env::temp_dir().join(format!(
        "forge_cad_pure_rust_fallback_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&scratch_dir);
    std::fs::create_dir_all(&scratch_dir).expect("create isolated scratch dir");

    let output = Command::new(std::env::current_exe().expect("current_exe"))
        .args([
            "--exact",
            "pure_rust_fallback_all_studio_entry_points_without_occt",
            "--nocapture",
        ])
        .env("FORGE_OCCT_DIR", "__disabled_occt__")
        .env("FORGE_OCCT_BRIDGE_DIR", "__disabled_occt_bridge__")
        .env("FORGE_SCRATCH_DIR", &scratch_dir)
        .env("FORGE_TEST_REQUIRE_OCCT_ABSENT", "1")
        .output()
        .expect("spawn OCCT-absent child test process");

    let _ = std::fs::remove_dir_all(&scratch_dir);

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("PURE_RUST_ALL_6_ENTRY_POINTS_VERIFIED"),
        "OCCT-absent child verification failed:\nstatus={:?}\nstdout={stdout}\nstderr={stderr}",
        output.status
    );
}
