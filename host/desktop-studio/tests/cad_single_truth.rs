//! GAP-09 Single-Truth CAD Studio E2E Verification.
//!
//! Verifies that ONE parametric `CadWorkspace` (`OcctPartSession` + live `OcctShape`) drives ALL
//! FIVE CAD Studio outputs — VisBuffer mesh, binary STL, STEP AP214, orthographic DXF R12, and
//! B-rep-driven RS-274 CAM G-code — across BOTH the initial flanged bracket and after editing
//! 1 driving dimension and regenerating in OCCT.

use adaptive_geom::ClusterDag;
use assemblies_drawings::{
    DxfEntity, OcctProjectionOptions, ViewKind, parse_dxf_r12, verify_dxf_round_trip,
};
use brep_kernel::occt_native::OcctShape;
use cam::{BrepCamOptions, Operation, parse_gcode_rs274};
use desktop_studio::cad_workspace::{
    CadAllDeliverables, CadWorkspace, parse_binary_stl_metrics, source_mesh_bounds_m,
    source_mesh_signed_volume_m3,
};
use desktop_studio::capability_pipeline::execute_real_cad_cam_bundle;
use desktop_studio::studio_shell::CadStudioState;
use live_link::{LengthUnit, LiveDocument, MaterialSpec, SpatialFrame};
use parametric_cad::occt::{BOSS_EXTRUDE_ID, FlangedBracketParams};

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

    // 2. Binary STL: independently parsed bytes match OCCT B-rep AND VisBuffer mesh identically
    let (stl_tris, stl_vol_mm3, stl_min, stl_max) =
        parse_binary_stl_metrics(&deliverables.stl.stl_bytes).expect("parse binary STL");
    assert_eq!(
        stl_tris,
        deliverables.visbuffer_mesh.indices.len(),
        "{label}: STL and VisBuffer must share exact triangle count"
    );
    let stl_rel_err = (stl_vol_mm3 - occt_vol_mm3).abs() / occt_vol_mm3;
    assert!(
        stl_rel_err < 5e-3,
        "{label}: STL signed volume {stl_vol_mm3:.4} mm^3 vs OCCT {occt_vol_mm3:.4} mm^3 (rel={stl_rel_err:.3e})"
    );
    assert!(
        (stl_vol_mm3 - vis_vol_mm3).abs() < 0.05,
        "{label}: STL volume {stl_vol_mm3:.4} mm^3 vs VisBuffer volume {vis_vol_mm3:.4} mm^3"
    );
    for axis in 0..3 {
        assert!(
            (stl_min[axis] - deliverables.mass_props.bbox_min[axis]).abs() < 0.05
                && (stl_max[axis] - deliverables.mass_props.bbox_max[axis]).abs() < 0.05,
            "{label}: STL bbox[{axis}] [{:.4}, {:.4}] vs OCCT [{:.4}, {:.4}]",
            stl_min[axis],
            stl_max[axis],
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
    let mut doc = LiveDocument::new();
    let mut cad = CadStudioState::default();
    let bundle = execute_real_cad_cam_bundle(&mut cad, &mut doc, MaterialSpec::aluminum_6061())
        .expect("execute_real_cad_cam_bundle");

    // Re-import STEP AP214 from bundle into OCCT
    let reimported = OcctShape::from_step_bytes(bundle.cad.step_text.as_bytes(), true)
        .expect("re-import Studio STEP AP214");
    let step_vol_mm3 = reimported
        .shape
        .mass_properties()
        .expect("STEP mass_properties")
        .volume_mm3;

    // Parse binary STL from bundle and verify it matches STEP volume (no split-brain!)
    let (_stl_tris, stl_vol_mm3, _stl_min, _stl_max) =
        parse_binary_stl_metrics(&bundle.stl_bytes).expect("parse Studio binary STL");
    let rel_err = (stl_vol_mm3 - step_vol_mm3).abs() / step_vol_mm3;
    assert!(
        rel_err < 5e-3,
        "Studio STL volume {stl_vol_mm3:.4} mm^3 must match Studio STEP volume {step_vol_mm3:.4} mm^3 (rel={rel_err:.3e})"
    );

    // Verify VisBuffer mesh generated from the same CadStudioState also matches STEP & STL
    let ws = CadWorkspace::from_cad_studio_state(&cad).expect("CadWorkspace from CadStudioState");
    let vis_mesh = ws.build_visbuffer_mesh().expect("build VisBuffer mesh");
    let vis_vol_mm3 = LengthUnit::Meters.convert_volume(
        LengthUnit::Millimeters,
        source_mesh_signed_volume_m3(&vis_mesh),
    );
    assert!(
        (vis_vol_mm3 - stl_vol_mm3).abs() < 0.5,
        "Studio VisBuffer volume {vis_vol_mm3:.4} mm^3 must match STL volume {stl_vol_mm3:.4} mm^3"
    );

    // Verify DXF and CAM artifacts were also published into AssetDb and CAM is B-rep verified
    assert!(
        doc.db
            .get_by_uri(&format!("cad://drawings/{}.dxf", bundle.cad.part_id))
            .is_some(),
        "expected DXF R12 drawing published in AssetDb"
    );
    assert!(
        bundle.gcode_text.contains("G81") || bundle.gcode_text.contains("G83"),
        "Studio CAM G-code must include B-rep drill cycle G81/G83"
    );
    assert_eq!(bundle.backplot.gouge_count, 0);
    assert_eq!(bundle.backplot.rapid_crash_count, 0);
}
