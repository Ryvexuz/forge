//! GAP-09c Additive OCCT B-rep Single-Truth CAD Studio E2E Verification.
//!
//! Verifies:
//! 1. In the new additive OCCT B-rep mode (`CadWorkspace` + `OcctBrepPreset`), ONE live
//!    `OcctPartSession` + `OcctShape` drives all five outputs (VisBuffer, binary STL in
//!    `MetersYUp` and `MillimetersZUp`, STEP AP214 tagged with `MANIFOLD_SOLID_BREP('<part>'`,
//!    orthographic DXF R12, and CAM G-code + backplot) — including across a driving dimension
//!    edit (`boss_h: 18 -> 26 mm`) and interactive `export_occt_brep_step_and_publish`.
//! 2. Real tessellated mesh counts (`verts`, `tris`) are published everywhere in OCCT B-rep
//!    mode — never invented `faces * 2` triangle counts or B-rep vertex counts as mesh counts.
//! 3. `OcctBrepPreset::ChamferedBlock` uses true planar chamfers (zero cylindrical surfaces).
//! 4. Zero silent dimension or fillet clamping: exact dimensions/fillets are built, and
//!    unbuildable values return visible errors.
//! 5. When OCCT is absent (verified in a genuine OCCT-absent process), EVERY OCCT B-rep
//!    preset/command/entry point fails closed with a clear `Err` mentioning OCCT (NO silent
//!    fallback box!), while ALL pre-GAP-09 Studio presets and entry points continue to work.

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
    CadAllDeliverables, CadPreset, CadWorkspace, CamPlanMode, OcctBrepPreset, StlCoordFrame,
    StlExportOptions, is_occt_available, parse_binary_stl_metrics, source_mesh_bounds_m,
    source_mesh_signed_volume_m3,
};
use desktop_studio::capability_pipeline::{
    default_brep_config, execute_occt_brep_cad_cam_bundle, execute_occt_brep_cad_gcode,
    execute_occt_brep_cad_solid, execute_real_cad_cam_bundle, execute_real_cad_gcode,
    execute_real_cad_solid,
};
use desktop_studio::studio_shell::{
    CadStudioState, StudioAction, StudioWorkspace, apply_studio_action,
};
use live_link::{LengthUnit, LiveDocument, MaterialSpec, SpatialFrame};
use parametric_cad::occt::{BOSS_EXTRUDE_ID, FlangedBracketParams};

/// Slices a STEP AP214 string from `ADVANCED_BREP_SHAPE_REPRESENTATION` onward so geometry
/// comparisons ignore OCCT's per-write header timestamp and monotonic writer counter.
/// Asserts the marker is actually present (OP-G09b NIT #2).
fn step_brep_body(step_text: &str) -> &str {
    let pos = step_text
        .find("ADVANCED_BREP_SHAPE_REPRESENTATION")
        .expect("STEP AP214 document must contain ADVANCED_BREP_SHAPE_REPRESENTATION marker");
    &step_text[pos..]
}

fn assert_occt_absent_err<T>(res: Result<T, String>, label: &str) {
    let err = res
        .err()
        .unwrap_or_else(|| panic!("{label}: expected clear Err when OCCT is absent, got Ok"));
    assert!(
        err.contains("OCCT"),
        "{label}: expected error mentioning OCCT requirement, got: {err}"
    );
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
    assert_eq!(
        deliverables.stl.vertex_count,
        deliverables.visbuffer_mesh.positions.len(),
        "{label}: default STL and VisBuffer must share exact vertex count"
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

    // 3. STEP AP214: carries actual part name in MANIFOLD_SOLID_BREP & PRODUCT, and re-imports cleanly
    assert!(
        deliverables.step.step_text.contains("ISO-10303-21")
            && deliverables.step.step_text.contains("AUTOMOTIVE_DESIGN"),
        "{label}: expected STEP AP214 header/schema"
    );
    assert!(
        deliverables
            .step
            .step_text
            .contains(&format!("MANIFOLD_SOLID_BREP('{}'", deliverables.part_id)),
        "{label}: STEP AP214 must contain MANIFOLD_SOLID_BREP('{}'",
        deliverables.part_id
    );
    assert!(
        deliverables.step.step_text.contains(&format!(
            "PRODUCT('{}','{}'",
            deliverables.part_id, deliverables.part_id
        )),
        "{label}: STEP AP214 must contain PRODUCT('{}','{}'",
        deliverables.part_id,
        deliverables.part_id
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
    if !is_occt_available() {
        assert_occt_absent_err(
            CadWorkspace::flanged_bracket("flanged_bracket_e2e", params_a),
            "CadWorkspace::flanged_bracket",
        );
        return;
    }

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
    let step_rec = doc
        .db
        .get_by_uri("cad://exports/flanged_bracket_e2e.step")
        .expect("STEP record");
    assert_eq!(
        step_rec.metadata.get("verts").map(String::as_str),
        Some(deliv_a.stl.vertex_count.to_string().as_str()),
        "published STEP metadata verts must be real tessellated mesh vertex count, not B-rep vertices"
    );
    assert_eq!(
        step_rec.metadata.get("tris").map(String::as_str),
        Some(deliv_a.stl.triangle_count.to_string().as_str()),
        "published STEP metadata tris must be real tessellated mesh triangle count, not faces * 2"
    );
    assert_ne!(
        deliv_a.stl.triangle_count,
        deliv_a.counts.faces as usize * 2,
        "OCCT tessellated triangle count must not be invented faces * 2"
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
fn occt_brep_mode_single_truth_across_all_outputs_and_interactive_publish() {
    if !is_occt_available() {
        let mut doc = LiveDocument::new();
        let mut cad = CadStudioState::default();
        assert_occt_absent_err(
            execute_occt_brep_cad_cam_bundle(
                OcctBrepPreset::FlangedBracketBrep,
                &mut cad,
                &mut doc,
                MaterialSpec::aluminum_6061(),
                StlExportOptions::default(),
                CamPlanMode::Auto,
            ),
            "execute_occt_brep_cad_cam_bundle",
        );
        return;
    }

    for preset in [
        OcctBrepPreset::FlangedBracketBrep,
        OcctBrepPreset::BossFlangedPlate,
        OcctBrepPreset::FilletedLBracket,
        OcctBrepPreset::SteppedFlangedPlate,
        OcctBrepPreset::ChamferedBlock,
    ] {
        let mut doc = LiveDocument::new();
        let mut cad = CadStudioState::default();
        let bundle = execute_occt_brep_cad_cam_bundle(
            preset,
            &mut cad,
            &mut doc,
            MaterialSpec::aluminum_6061(),
            StlExportOptions::default(),
            CamPlanMode::Auto,
        )
        .unwrap_or_else(|e| panic!("OCCT bundle for `{}` failed: {e}", preset.name()));

        // STEP AP214 carries the exact preset name in MANIFOLD_SOLID_BREP & PRODUCT
        assert!(
            bundle
                .cad
                .step_text
                .contains(&format!("MANIFOLD_SOLID_BREP('{}'", preset.name())),
            "preset `{}` STEP missing MANIFOLD_SOLID_BREP part name",
            preset.name()
        );

        // Interactive OCCT B-rep STEP publish matches bundle STEP B-rep geometry and real mesh counts
        let mut int_doc = LiveDocument::new();
        let mut int_cad = CadStudioState::default();
        let (step_uri, int_step) = int_cad
            .export_occt_brep_step_and_publish(preset, &mut int_doc)
            .expect("interactive export_occt_brep_step_and_publish");
        assert_eq!(step_uri, format!("cad://exports/{}.step", preset.name()));
        assert_eq!(
            step_brep_body(&int_step),
            step_brep_body(&bundle.cad.step_text),
            "interactive OCCT B-rep STEP must match bundle STEP B-rep geometry"
        );
        assert_eq!(int_cad.last_step_face_count, bundle.cad.face_count);
        assert_eq!(int_cad.last_vert_count, cad.last_vert_count);
        assert_eq!(int_cad.last_tri_count, cad.last_tri_count);

        // execute_occt_brep_cad_solid publishes exact real mesh counts (no faces * 2)
        let mut solid_doc = LiveDocument::new();
        let mut solid_cad = CadStudioState::default();
        let solid_res = execute_occt_brep_cad_solid(
            preset,
            &mut solid_cad,
            &mut solid_doc,
            MaterialSpec::aluminum_6061(),
        )
        .expect("execute_occt_brep_cad_solid");
        assert_eq!(
            step_brep_body(&solid_res.step_text),
            step_brep_body(&bundle.cad.step_text)
        );
        assert_eq!(solid_cad.last_vert_count, cad.last_vert_count);
        assert_eq!(solid_cad.last_tri_count, cad.last_tri_count);

        // Additive StudioAction::CadOcctBrepExportStep & CadOcctBrepExportGcode work end-to-end
        let mut studio_ws = StudioWorkspace::default();
        let act_step_uri =
            apply_studio_action(&mut studio_ws, StudioAction::CadOcctBrepExportStep(preset))
                .expect("StudioAction::CadOcctBrepExportStep");
        assert_eq!(act_step_uri, step_uri);
        let act_nc_uri =
            apply_studio_action(&mut studio_ws, StudioAction::CadOcctBrepExportGcode(preset))
                .expect("StudioAction::CadOcctBrepExportGcode");
        assert_eq!(act_nc_uri, format!("cad://cam/{}.nc", preset.name()));

        // VisBuffer, STL, and re-imported STEP volumes all agree
        let ws = CadWorkspace::from_occt_brep_preset(preset, &cad).expect("CadWorkspace");
        let vis_mesh = ws.build_visbuffer_mesh().expect("VisBuffer mesh");
        assert_eq!(cad.last_vert_count, vis_mesh.positions.len());
        assert_eq!(cad.last_tri_count, vis_mesh.indices.len());
        let vis_vol_mm3 = LengthUnit::Meters.convert_volume(
            LengthUnit::Millimeters,
            source_mesh_signed_volume_m3(&vis_mesh),
        );
        let (_stl_tris, stl_vol_m3, _, _) =
            parse_binary_stl_metrics(&bundle.stl_bytes).expect("parse MetersYUp STL");
        let stl_vol_mm3 = LengthUnit::Meters.convert_volume(LengthUnit::Millimeters, stl_vol_m3);
        let reimported = OcctShape::from_step_bytes(bundle.cad.step_text.as_bytes(), true)
            .expect("OCCT STEP re-import");
        let step_vol_mm3 = reimported
            .shape
            .mass_properties()
            .expect("STEP mass_properties")
            .volume_mm3;
        assert!(
            (vis_vol_mm3 - stl_vol_mm3).abs() < 0.5,
            "preset `{}` VisBuffer vol {vis_vol_mm3:.4} vs STL {stl_vol_mm3:.4}",
            preset.name()
        );
        let rel = (stl_vol_mm3 - step_vol_mm3).abs() / step_vol_mm3;
        assert!(
            rel < 5e-3,
            "preset `{}` STL vol {stl_vol_mm3:.4} vs STEP {step_vol_mm3:.4} (rel={rel:.3e})",
            preset.name()
        );
        assert!(
            doc.db
                .get_by_uri(&format!("cad://drawings/{}.dxf", preset.name()))
                .is_some()
        );
        assert_eq!(bundle.backplot.gouge_count, 0);
        assert_eq!(bundle.backplot.rapid_crash_count, 0);
        if preset.is_multi_feature() {
            assert!(
                bundle.gcode_text.contains("G81") || bundle.gcode_text.contains("G83"),
                "multi-feature OCCT preset `{}` must emit G81/G83 drill cycle",
                preset.name()
            );
            assert!(bundle.gcode_text.contains("G80"));
        }
    }
}

#[test]
fn occt_brep_chamfered_block_uses_planar_chamfer_not_fillet() {
    let cad = CadStudioState::default();
    if !is_occt_available() {
        assert_occt_absent_err(
            CadWorkspace::from_occt_brep_preset(OcctBrepPreset::ChamferedBlock, &cad),
            "OcctBrepPreset::ChamferedBlock",
        );
        return;
    }

    let ws = CadWorkspace::from_occt_brep_preset(OcctBrepPreset::ChamferedBlock, &cad)
        .expect("OCCT chamfered_block");
    let step = ws.export_step_ap214().expect("chamfered_block STEP");
    assert!(
        !step.step_text.contains("CYLINDRICAL_SURFACE("),
        "occt_chamfered_block must NOT contain CYLINDRICAL_SURFACE"
    );
    assert!(step.counts.faces > 6);
    let shape = ws.shape().expect("OCCT shape");
    let faces = shape.inspect_faces().expect("inspect faces");
    assert!(
        faces
            .iter()
            .all(|f| matches!(f.surface, OcctSurfaceKind::Plane { .. })),
        "occt_chamfered_block must have only planar faces (no cylindrical/torus fillets)"
    );
    let w_mm = f64::from(cad.dims_m[0]) * 1000.0;
    let d_mm = f64::from(cad.dims_m[2]) * 1000.0;
    let h_mm = f64::from(cad.dims_m[1]) * 1000.0;
    let c_mm = f64::from(cad.fillet_r_m) * 1000.0;
    let expected_vol = (w_mm * d_mm - 2.0 * c_mm * c_mm) * h_mm;
    assert!(
        (step.mass_props.volume_mm3 - expected_vol).abs() < 1e-4,
        "occt_chamfered_block vol {:.6} vs exact 4-edge chamfer {expected_vol:.6}",
        step.mass_props.volume_mm3
    );
}

#[test]
fn occt_brep_no_silent_dimension_or_fillet_clamping() {
    assert!(OcctBrepPreset::from_name("nonexistent_preset").is_err());

    if !is_occt_available() {
        assert_occt_absent_err(
            CadWorkspace::from_occt_brep_preset(
                OcctBrepPreset::FilletedLBracket,
                &CadStudioState::default(),
            ),
            "OCCT clamping test when OCCT absent",
        );
        return;
    }

    // Small valid dimensions below 40 mm build at exact requested size (no clamping up to 40 mm)
    let small_valid = CadStudioState {
        dims_m: [0.018, 0.016, 0.014],
        fillet_r_m: 0.001,
        ..CadStudioState::default()
    };
    let ws = CadWorkspace::from_occt_brep_preset(OcctBrepPreset::FilletedLBracket, &small_valid)
        .expect("small valid OCCT dims");
    let mass = ws.mass_properties().expect("mass_properties");
    let ext = [
        mass.bbox_max[0] - mass.bbox_min[0],
        mass.bbox_max[1] - mass.bbox_min[1],
        mass.bbox_max[2] - mass.bbox_min[2],
    ];
    for (axis, (&got, exp)) in ext.iter().zip([18.0, 14.0, 16.0]).enumerate() {
        assert!(
            (got - exp).abs() < 1e-3,
            "small valid dims extent[{axis}]={got:.6} != {exp:.6} (must not clamp up to 40 mm)"
        );
    }

    // Invalid / oversized cases return visible Err instead of clamping
    let invalid_cases = [
        (
            "fillet exceeds 0.45 * min_xy",
            OcctBrepPreset::FilletedLBracket,
            CadStudioState {
                dims_m: [0.02, 0.02, 0.02],
                fillet_r_m: 0.012,
                ..CadStudioState::default()
            },
        ),
        (
            "oversized L-leg fillet",
            OcctBrepPreset::FilletedLBracket,
            CadStudioState {
                dims_m: [0.24, 0.14, 0.08],
                fillet_r_m: 0.030,
                ..CadStudioState::default()
            },
        ),
        (
            "oversized boss fillet",
            OcctBrepPreset::FlangedBracketBrep,
            CadStudioState {
                dims_m: [0.24, 0.14, 0.08],
                fillet_r_m: 0.025,
                ..CadStudioState::default()
            },
        ),
        (
            "negative fillet radius",
            OcctBrepPreset::FlangedBracketBrep,
            CadStudioState {
                fillet_r_m: -0.005,
                ..CadStudioState::default()
            },
        ),
        (
            "NaN fillet radius",
            OcctBrepPreset::FlangedBracketBrep,
            CadStudioState {
                fillet_r_m: f32::NAN,
                ..CadStudioState::default()
            },
        ),
        (
            "zero dimension",
            OcctBrepPreset::ChamferedBlock,
            CadStudioState {
                dims_m: [0.0, 0.14, 0.08],
                fillet_r_m: 0.0,
                ..CadStudioState::default()
            },
        ),
    ];
    for (desc, preset, bad_cad) in &invalid_cases {
        let err = CadWorkspace::from_occt_brep_preset(*preset, bad_cad)
            .err()
            .unwrap_or_else(|| panic!("expected Err for `{desc}`, got Ok (silent clamp?)"));
        assert!(!err.is_empty(), "error for `{desc}` must be visible");
    }
}

#[test]
fn occt_brep_stl_coord_frame_meters_yup_and_mm_zup() {
    if !is_occt_available() {
        let mut app = DesktopStudioApp::new();
        assert_occt_absent_err(
            app.export_occt_brep_stl_to_scratch(
                OcctBrepPreset::SteppedFlangedPlate,
                StlExportOptions::meters_yup(),
            ),
            "DesktopStudioApp::export_occt_brep_stl_to_scratch",
        );
        return;
    }

    let mut app = DesktopStudioApp::new();
    let (path_m, bytes_m) = app
        .export_occt_brep_stl_to_scratch(
            OcctBrepPreset::SteppedFlangedPlate,
            StlExportOptions::meters_yup(),
        )
        .expect("export OCCT MetersYUp STL");
    assert!(bytes_m > 84);
    let raw_m = std::fs::read(&path_m).expect("read MetersYUp scratch STL");
    let (tris_m, vol_m3, min_m, max_m) =
        parse_binary_stl_metrics(&raw_m).expect("parse MetersYUp STL");
    assert!((max_m[0] - min_m[0] - 0.24).abs() < 2e-3);
    assert!((max_m[1] - min_m[1] - 0.14).abs() < 2e-3);
    assert!((max_m[2] - min_m[2] - 0.08).abs() < 2e-3);
    let rec_m = app
        .workspace
        .context
        .doc
        .db
        .get_by_uri("cad://mfg/occt_flanged_plate.stl")
        .expect("AssetDb MetersYUp STL");
    assert_eq!(rec_m.metadata.get("unit").map(String::as_str), Some("m"));
    assert_eq!(rec_m.metadata.get("up_axis").map(String::as_str), Some("Y"));

    let (path_mm, bytes_mm) = app
        .export_occt_brep_stl_to_scratch(
            OcctBrepPreset::SteppedFlangedPlate,
            StlExportOptions::millimeters_zup(),
        )
        .expect("export OCCT MillimetersZUp STL");
    assert!(bytes_mm > 84);
    let raw_mm = std::fs::read(&path_mm).expect("read MillimetersZUp scratch STL");
    let (tris_mm, vol_mm3, min_mm, max_mm) =
        parse_binary_stl_metrics(&raw_mm).expect("parse MillimetersZUp STL");
    assert_eq!(tris_m, tris_mm);
    let vol_rel = ((vol_m3 * 1e9) - vol_mm3).abs() / vol_mm3;
    assert!(vol_rel < 1e-4, "STL m^3 vs mm^3 mismatch: rel={vol_rel}");
    assert!((max_mm[0] - min_mm[0] - 240.0).abs() < 0.2);
    assert!((max_mm[1] - min_mm[1] - 80.0).abs() < 0.2);
    assert!((max_mm[2] - min_mm[2] - 140.0).abs() < 0.2);
    let rec_mm = app
        .workspace
        .context
        .doc
        .db
        .get_by_uri("cad://mfg/occt_flanged_plate.stl")
        .expect("AssetDb MillimetersZUp STL");
    assert_eq!(rec_mm.metadata.get("unit").map(String::as_str), Some("mm"));
    assert_eq!(
        rec_mm.metadata.get("up_axis").map(String::as_str),
        Some("Z")
    );
    let _ = std::fs::remove_file(&path_mm);
}

fn verify_occt_absent_fail_closed_and_legacy_presets_working() {
    assert!(
        !is_occt_available(),
        "OCCT must genuinely fail to load in OCCT-absent verification"
    );

    // 1. EVERY new OCCT B-rep preset & entry point MUST return a clear Err (NO fallback box!)
    let mut doc = LiveDocument::new();
    let mut cad = CadStudioState::default();
    let mut app = DesktopStudioApp::new();
    app.paused = true;
    let mut studio_ws = StudioWorkspace::default();

    for preset in OcctBrepPreset::ALL {
        let name = preset.name();
        assert_occt_absent_err(
            CadWorkspace::from_occt_brep_preset(preset, &cad),
            &format!("CadWorkspace::from_occt_brep_preset({name})"),
        );
        assert_occt_absent_err(
            execute_occt_brep_cad_solid(preset, &mut cad, &mut doc, MaterialSpec::aluminum_6061()),
            &format!("execute_occt_brep_cad_solid({name})"),
        );
        assert_occt_absent_err(
            execute_occt_brep_cad_gcode(preset, &mut cad, &mut doc, CamPlanMode::Auto),
            &format!("execute_occt_brep_cad_gcode({name})"),
        );
        assert_occt_absent_err(
            execute_occt_brep_cad_cam_bundle(
                preset,
                &mut cad,
                &mut doc,
                MaterialSpec::aluminum_6061(),
                StlExportOptions::default(),
                CamPlanMode::Auto,
            ),
            &format!("execute_occt_brep_cad_cam_bundle({name})"),
        );
        assert_occt_absent_err(
            cad.export_occt_brep_step_and_publish(preset, &mut doc),
            &format!("export_occt_brep_step_and_publish({name})"),
        );
        assert_occt_absent_err(
            cad.export_occt_brep_gcode_and_publish(preset, &mut doc, CamPlanMode::Auto),
            &format!("export_occt_brep_gcode_and_publish({name})"),
        );
        assert_occt_absent_err(
            apply_studio_action(&mut studio_ws, StudioAction::CadOcctBrepExportStep(preset)),
            &format!("StudioAction::CadOcctBrepExportStep({name})"),
        );
        assert_occt_absent_err(
            app.load_occt_brep_cad_to_visbuffer(preset),
            &format!("DesktopStudioApp::load_occt_brep_cad_to_visbuffer({name})"),
        );
        assert_occt_absent_err(
            app.export_occt_brep_step_to_scratch(preset),
            &format!("DesktopStudioApp::export_occt_brep_step_to_scratch({name})"),
        );
        assert_occt_absent_err(
            app.export_occt_brep_stl_to_scratch(preset, StlExportOptions::default()),
            &format!("DesktopStudioApp::export_occt_brep_stl_to_scratch({name})"),
        );
        assert_occt_absent_err(
            app.export_occt_brep_dxf_to_scratch(preset),
            &format!("DesktopStudioApp::export_occt_brep_dxf_to_scratch({name})"),
        );
        assert_occt_absent_err(
            app.export_occt_brep_gcode_to_scratch(preset, CamPlanMode::Auto),
            &format!("DesktopStudioApp::export_occt_brep_gcode_to_scratch({name})"),
        );
        assert_occt_absent_err(
            app.export_occt_brep_bundle_to_scratch(
                preset,
                StlExportOptions::default(),
                CamPlanMode::Auto,
            ),
            &format!("DesktopStudioApp::export_occt_brep_bundle_to_scratch({name})"),
        );
    }
    assert_occt_absent_err(
        CadWorkspace::flanged_bracket("bracket", FlangedBracketParams::default()),
        "CadWorkspace::flanged_bracket",
    );

    // 2. ALL pre-GAP-09 Studio presets & entry points work cleanly without OCCT
    assert_eq!(CadPreset::from_index(3), CadPreset::FilletedBracket);
    let brep_cfg = default_brep_config().expect("default_brep_config");

    app.load_parametric_cad_to_visbuffer()
        .expect("legacy load_parametric_cad_to_visbuffer");
    let frame_hash = app.step_and_render().expect("render legacy CAD mesh");
    assert_ne!(frame_hash, 0);

    let (stl_path, stl_len) = app
        .export_cad_stl_to_scratch()
        .expect("legacy export_cad_stl_to_scratch");
    assert!(stl_len > 84);
    let _ = std::fs::remove_file(&stl_path);

    let mut leg_doc = LiveDocument::new();
    let mut leg_cad = CadStudioState::default();
    let solid_res =
        execute_real_cad_solid(&mut leg_cad, &mut leg_doc, MaterialSpec::aluminum_6061())
            .expect("legacy execute_real_cad_solid");
    let imported =
        import_step_solid(&solid_res.step_text, &brep_cfg).expect("brep-kernel STEP roundtrip");
    assert_eq!(imported.solid.faces().len(), solid_res.face_count);

    let (nc_uri, gcode_text, backplot) =
        execute_real_cad_gcode(&mut leg_cad, &mut leg_doc).expect("legacy execute_real_cad_gcode");
    assert_eq!(nc_uri, "cad://cam/filleted_bracket.nc");
    assert!(parse_gcode_rs274(&gcode_text).unwrap().moves.len() > 10);
    assert_eq!(backplot.gouge_count, 0);
    assert_eq!(backplot.rapid_crash_count, 0);

    let mut bundle_doc = LiveDocument::new();
    let mut bundle_cad = CadStudioState::default();
    let bundle = execute_real_cad_cam_bundle(
        &mut bundle_cad,
        &mut bundle_doc,
        MaterialSpec::aluminum_6061(),
    )
    .expect("legacy execute_real_cad_cam_bundle");
    assert_eq!(bundle.cad.step_text, solid_res.step_text);

    let mut int_doc = LiveDocument::new();
    let mut int_cad = CadStudioState::default();
    let (step_uri, int_step) = int_cad
        .export_step_and_publish(&mut int_doc)
        .expect("legacy export_step_and_publish");
    assert_eq!(step_uri, "cad://exports/filleted_bracket.step");
    assert!(int_step.contains("MANIFOLD_SOLID_BREP('filleted_bracket'"));
    let (gcode_uri, int_gcode) = int_cad
        .export_gcode_and_publish(&mut int_doc)
        .expect("legacy export_gcode_and_publish");
    assert_eq!(gcode_uri, "cad://cam/filleted_bracket.nc");
    assert!(!int_gcode.is_empty());

    println!("OCCT_ABSENT_FAIL_CLOSED_AND_LEGACY_VERIFIED");
}

#[test]
fn occt_brep_fails_closed_without_occt_while_legacy_presets_work() {
    if std::env::var("FORGE_TEST_REQUIRE_OCCT_ABSENT").as_deref() == Ok("1") || !is_occt_available()
    {
        verify_occt_absent_fail_closed_and_legacy_presets_working();
        return;
    }

    let scratch_dir = std::env::temp_dir().join(format!(
        "forge_cad_occt_absent_fail_closed_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&scratch_dir);
    std::fs::create_dir_all(&scratch_dir).expect("create isolated scratch dir");

    let output = Command::new(std::env::current_exe().expect("current_exe"))
        .args([
            "--exact",
            &crate::child_test::exact(
                module_path!(),
                "occt_brep_fails_closed_without_occt_while_legacy_presets_work",
            ),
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
        output.status.success() && stdout.contains("OCCT_ABSENT_FAIL_CLOSED_AND_LEGACY_VERIFIED"),
        "OCCT-absent child verification failed:\nstatus={:?}\nstdout={stdout}\nstderr={stderr}",
        output.status
    );
}
