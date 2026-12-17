use std::f64::consts::FRAC_PI_2;
use std::path::Path;

use assemblies_drawings::{
    AsmError, Assembly, BrepCurve3D, BrepMeshData, BrepPart, DrawingProjector, DxfEntity,
    EdgeVisibility, OcctProjectionOptions, PartId, PartShape, ProjectedEdge2D,
    RegeneratedBrepDrawing, RigidPart, Se3, SolvedAssembly, SolverOptions, ViewKind,
    ViewProjectionResult, export_dxf_r12, generate_occt_drawing_dxf, generate_orthographic_drawing,
    generate_orthographic_drawing_with_projector, parse_dxf_r12, solve_assembly,
    verify_dxf_round_trip,
};
use brep_kernel::brep::{Axis, EdgePredicate, Solid};
use brep_kernel::config::BrepConfig;
use brep_kernel::fillet::fillet_edge;
use brep_kernel::occt_native::{
    OcctEdgeCurve, OcctPlane, OcctProfile2D, OcctProfileLoop2D, OcctShape,
};
use parametric_cad::{model::FeatureId, settings::ParametricConfig, transaction::PartSession};

struct BracketParams {
    flange_w: f64,
    flange_d: f64,
    flange_h: f64,
    corner_r: f64,
    boss_r: f64,
    boss_h: f64,
    boss_fillet_r: f64,
    bore_r: f64,
    hole_r: f64,
    hole_x: f64,
    hole_y: f64,
}

/// Builds a multi-feature OCCT flanged bracket centered in XY at (0, 0), base Z in [0, flange_h]:
/// - Rectangular base flange (`flange_w x flange_d x flange_h`) with 4 vertical corner fillets (`corner_r`)
/// - Centered cylindrical boss (`boss_r`, height `boss_h` on top of flange)
/// - Boss-to-flange toroidal fillet (`boss_fillet_r`)
/// - Central through-bore (`bore_r`)
/// - 4 symmetric mounting through-holes (`hole_r`) at `(±hole_x, ±hole_y)`
fn build_occt_flanged_bracket(p: BracketParams) -> OcctShape {
    let BracketParams {
        flange_w,
        flange_d,
        flange_h,
        corner_r,
        boss_r,
        boss_h,
        boss_fillet_r,
        bore_r,
        hole_r,
        hole_x,
        hole_y,
    } = p;
    let hw = 0.5 * flange_w;
    let hd = 0.5 * flange_d;

    // 1. Base flange with 4 vertical corner fillets
    let base_box = OcctShape::box_at_mm([-hw, -hd, 0.0], [flange_w, flange_d, flange_h])
        .expect("base flange box");
    let corner_edges: Vec<u32> = base_box
        .inspect_edges(0.05)
        .expect("inspect base edges")
        .into_iter()
        .filter(|e| {
            matches!(
                e.curve,
                OcctEdgeCurve::Line { start, end }
                    if (start[0] - end[0]).abs() < 1e-6
                        && (start[1] - end[1]).abs() < 1e-6
                        && (end[2] - start[2]).abs() > 1e-3
            )
        })
        .map(|e| e.edge_id)
        .collect();
    assert_eq!(corner_edges.len(), 4, "expected 4 vertical flange corners");
    let flange = base_box
        .fillet_edges_by_indices(&corner_edges, corner_r)
        .expect("fillet flange corners");

    // 2. Fuse centered cylindrical boss on top of flange
    let boss_profile = OcctProfile2D::new(
        OcctPlane::xy_at_z(flange_h),
        OcctProfileLoop2D::circle([0.0, 0.0], boss_r).expect("boss circle"),
    );
    let boss = OcctShape::prism_profile(&boss_profile, [0.0, 0.0, boss_h]).expect("boss prism");
    let with_boss = flange.fuse(&boss, false).expect("fuse boss");

    // 3. Fillet the circular boss-to-flange junction edge at z = flange_h, r = boss_r
    let junction_edges: Vec<u32> = with_boss
        .inspect_edges(0.05)
        .expect("inspect boss junction edges")
        .into_iter()
        .filter(|e| {
            matches!(
                e.curve,
                OcctEdgeCurve::Circle { center, radius, is_full: true, .. }
                    if (center[2] - flange_h).abs() < 1e-4 && (radius - boss_r).abs() < 1e-4
            )
        })
        .map(|e| e.edge_id)
        .collect();
    assert_eq!(
        junction_edges.len(),
        1,
        "expected unique circular boss-flange junction edge"
    );
    let with_fillet = with_boss
        .fillet_edges_by_indices(&junction_edges, boss_fillet_r)
        .expect("boss-flange fillet");

    // 4. Cut central through-bore
    let total_h = flange_h + boss_h;
    let bore_tool =
        OcctShape::cylinder_mm([0.0, 0.0, -2.0], [0.0, 0.0, 1.0], bore_r, total_h + 4.0)
            .expect("bore tool");
    let mut part = with_fillet.cut(&bore_tool, false).expect("cut bore");

    // 5. Cut 4 mounting through-holes
    for &(hx, hy) in &[
        (-hole_x, -hole_y),
        (hole_x, -hole_y),
        (hole_x, hole_y),
        (-hole_x, hole_y),
    ] {
        let hole_tool =
            OcctShape::cylinder_mm([hx, hy, -2.0], [0.0, 0.0, 1.0], hole_r, flange_h + 4.0)
                .expect("hole tool");
        part = part.cut(&hole_tool, false).expect("cut mounting hole");
    }

    assert!(part.is_valid().expect("is_valid"), "bracket must be valid");
    part
}

fn find_circle_near(
    circles: &[(f64, f64, f64, &str)],
    cx: f64,
    cy: f64,
    radius: f64,
    layer: &str,
) -> Option<f64> {
    circles
        .iter()
        .filter(|&&(_, _, _, l)| l == layer)
        .map(|&(x, y, r, _)| (x - cx).hypot(y - cy).max((r - radius).abs()))
        .min_by(f64::total_cmp)
}

fn find_arc_near(
    arcs: &[(f64, f64, f64, f64, f64, &str)],
    cx: f64,
    cy: f64,
    radius: f64,
    layer: &str,
) -> Option<f64> {
    arcs.iter()
        .filter(|&&(_, _, _, _, _, l)| l == layer)
        .map(|&(x, y, r, _, _, _)| (x - cx).hypot(y - cy).max((r - radius).abs()))
        .min_by(f64::total_cmp)
}

fn find_vertical_line_near(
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

#[test]
fn occt_flanged_bracket_orthographic_dxf_arcs_circles_hidden_lines_and_dim_edit_regen() {
    let tol = 1e-5_f64;
    let opts = OcctProjectionOptions::default();

    // Baseline bracket: 80x60x10 flange, R5 corner fillets, R16x15 boss, R2.5 boss fillet, R8 bore, 4x R3 holes
    let bracket_a = build_occt_flanged_bracket(BracketParams {
        flange_w: 80.0,
        flange_d: 60.0,
        flange_h: 10.0,
        corner_r: 5.0,
        boss_r: 16.0,
        boss_h: 15.0,
        boss_fillet_r: 2.5,
        bore_r: 8.0,
        hole_r: 3.0,
        hole_x: 28.0,
        hole_y: 18.0,
    });
    let (sheet_a, dxf_a) = generate_occt_drawing_dxf(
        &bracket_a,
        &[ViewKind::Front, ViewKind::Top, ViewKind::Right],
        "Flanged Bracket A",
        &opts,
    )
    .expect("OCCT drawing DXF generation should succeed");

    let rt_a = verify_dxf_round_trip(&sheet_a, &dxf_a, tol).expect("DXF round trip");
    assert!(
        rt_a.max_coord_error_mm < tol,
        "DXF round-trip error {} >= {tol}",
        rt_a.max_coord_error_mm
    );
    assert!(
        rt_a.circle_count >= 7,
        "expected >= 7 DXF circles, got {}",
        rt_a.circle_count
    );
    assert!(
        rt_a.arc_count >= 8,
        "expected >= 8 DXF arcs (corner + torus fillets), got {}",
        rt_a.arc_count
    );

    let parsed_a = parse_dxf_r12(&dxf_a).expect("parse DXF R12");
    let dxf_circles: Vec<(f64, f64, f64, &str)> = parsed_a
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
    let dxf_arcs: Vec<(f64, f64, f64, f64, f64, &str)> = parsed_a
        .entities
        .iter()
        .filter_map(|e| match e {
            DxfEntity::Arc {
                layer,
                cx,
                cy,
                radius,
                start_angle_deg,
                end_angle_deg,
                ..
            } => Some((
                *cx,
                *cy,
                *radius,
                *start_angle_deg,
                *end_angle_deg,
                layer.as_str(),
            )),
            _ => None,
        })
        .collect();
    let dxf_lines: Vec<(f64, f64, f64, f64, &str, &str)> = parsed_a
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

    // --- Verify Top View projected CIRCLEs and corner fillet ARCs in DXF to < 1e-5 mm ---
    let top_view = sheet_a
        .views
        .iter()
        .find(|v| v.kind == ViewKind::Top)
        .expect("Top view");
    let top_off = top_view.offset_mm;

    for (label, cx, cy, r) in [
        ("boss top circle", 0.0, 0.0, 16.0),
        ("boss fillet outer tangent circle", 0.0, 0.0, 18.5),
        ("central bore circle", 0.0, 0.0, 8.0),
        ("mounting hole (-28,-18)", -28.0, -18.0, 3.0),
        ("mounting hole (28,-18)", 28.0, -18.0, 3.0),
        ("mounting hole (28,18)", 28.0, 18.0, 3.0),
        ("mounting hole (-28,18)", -28.0, 18.0, 3.0),
    ] {
        let err = find_circle_near(&dxf_circles, top_off[0] + cx, top_off[1] + cy, r, "VISIBLE")
            .expect("expected visible circles");
        assert!(err < tol, "{label} error {err:.3e} mm >= {tol}");
    }

    for &(cx, cy) in &[(-35.0, -25.0), (35.0, -25.0), (35.0, 25.0), (-35.0, 25.0)] {
        let err = find_arc_near(&dxf_arcs, top_off[0] + cx, top_off[1] + cy, 5.0, "VISIBLE")
            .expect("expected visible corner fillet arcs");
        assert!(
            err < tol,
            "corner fillet arc at ({cx},{cy}) error {err:.3e} mm >= {tol}"
        );
    }

    // --- Verify Front View visible silhouettes, hidden bore/hole lines, and torus fillet arcs ---
    let front_view = sheet_a
        .views
        .iter()
        .find(|v| v.kind == ViewKind::Front)
        .expect("Front view");
    let f_off = front_view.offset_mm;

    // Hidden central bore vertical walls: x = ±8.0, z in [0, 25]
    for &bx in &[-8.0, 8.0] {
        let err = find_vertical_line_near(
            &dxf_lines,
            f_off[0] + bx,
            f_off[1] + 0.0,
            f_off[1] + 25.0,
            "HIDDEN",
            "DASHED",
        )
        .expect("expected hidden bore wall line");
        assert!(
            err < tol,
            "Front hidden bore line x={bx} error {err:.3e} mm >= {tol}"
        );
    }

    // Hidden mounting hole vertical walls: x = ±28 ± 3, z in [0, 10]
    for &hx in &[-31.0, -25.0, 25.0, 31.0] {
        let err = find_vertical_line_near(
            &dxf_lines,
            f_off[0] + hx,
            f_off[1] + 0.0,
            f_off[1] + 10.0,
            "HIDDEN",
            "DASHED",
        )
        .expect("expected hidden mounting hole wall line");
        assert!(
            err < tol,
            "Front hidden mounting hole line x={hx} error {err:.3e} mm >= {tol}"
        );
    }

    // Visible boss outer vertical walls: x = ±16.0, z in [12.5, 25.0] (above R2.5 fillet)
    for &sx in &[-16.0, 16.0] {
        let err = find_vertical_line_near(
            &dxf_lines,
            f_off[0] + sx,
            f_off[1] + 12.5,
            f_off[1] + 25.0,
            "VISIBLE",
            "CONTINUOUS",
        )
        .expect("expected visible boss wall line");
        assert!(
            err < tol,
            "Front visible boss silhouette x={sx} error {err:.3e} mm >= {tol}"
        );
    }

    // Toroidal boss-to-flange fillet silhouette ARCs in Front view: centers (±18.5, 12.5), R=2.5
    for &tx in &[-18.5, 18.5] {
        let err = find_arc_near(&dxf_arcs, f_off[0] + tx, f_off[1] + 12.5, 2.5, "VISIBLE")
            .expect("expected torus fillet silhouette arc in Front view");
        assert!(
            err < tol,
            "Front boss fillet silhouette arc at x={tx} error {err:.3e} mm >= {tol}"
        );
    }

    // --- Verify Right View hidden central bore vertical walls ---
    let right_view = sheet_a
        .views
        .iter()
        .find(|v| v.kind == ViewKind::Right)
        .expect("Right view");
    let r_off = right_view.offset_mm;
    for &by in &[-8.0, 8.0] {
        let err = find_vertical_line_near(
            &dxf_lines,
            r_off[0] + by,
            r_off[1] + 0.0,
            r_off[1] + 25.0,
            "HIDDEN",
            "DASHED",
        )
        .expect("expected hidden bore wall in Right view");
        assert!(
            err < tol,
            "Right hidden bore line y={by} error {err:.3e} mm >= {tol}"
        );
    }

    // --- Regenerate after driving dimension change (flange_w: 80->96, boss_r: 16->19, bore_r: 8->10) ---
    let bracket_b = build_occt_flanged_bracket(BracketParams {
        flange_w: 96.0,
        flange_d: 60.0,
        flange_h: 10.0,
        corner_r: 5.0,
        boss_r: 19.0,
        boss_h: 15.0,
        boss_fillet_r: 2.5,
        bore_r: 10.0,
        hole_r: 3.0,
        hole_x: 34.0,
        hole_y: 18.0,
    });
    let (sheet_b, dxf_b) = generate_occt_drawing_dxf(
        &bracket_b,
        &[ViewKind::Front, ViewKind::Top, ViewKind::Right],
        "Flanged Bracket B",
        &opts,
    )
    .expect("regenerated OCCT drawing DXF should succeed");
    assert_ne!(dxf_a, dxf_b, "dimension edit must update DXF output");

    let rt_b = verify_dxf_round_trip(&sheet_b, &dxf_b, tol).expect("DXF B round trip");
    assert!(rt_b.max_coord_error_mm < tol);

    let parsed_b = parse_dxf_r12(&dxf_b).expect("parse DXF B");
    let circles_b: Vec<(f64, f64, f64, &str)> = parsed_b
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
    let lines_b: Vec<(f64, f64, f64, f64, &str, &str)> = parsed_b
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

    let top_b = sheet_b
        .views
        .iter()
        .find(|v| v.kind == ViewKind::Top)
        .unwrap()
        .offset_mm;
    assert!(
        find_circle_near(&circles_b, top_b[0], top_b[1], 19.0, "VISIBLE").unwrap() < tol,
        "updated boss circle R=19 must appear in Top view"
    );
    assert!(
        find_circle_near(&circles_b, top_b[0], top_b[1], 10.0, "VISIBLE").unwrap() < tol,
        "updated bore circle R=10 must appear in Top view"
    );

    let front_b = sheet_b
        .views
        .iter()
        .find(|v| v.kind == ViewKind::Front)
        .unwrap()
        .offset_mm;
    for &bx in &[-10.0, 10.0] {
        let err = find_vertical_line_near(
            &lines_b,
            front_b[0] + bx,
            front_b[1] + 0.0,
            front_b[1] + 25.0,
            "HIDDEN",
            "DASHED",
        )
        .unwrap();
        assert!(
            err < tol,
            "updated hidden bore wall x={bx} error {err:.3e} mm >= {tol}"
        );
    }
    assert!(
        parsed_b.entities.iter().any(|e| matches!(
            e,
            DxfEntity::Dimension { measurement, .. } if (measurement - 96.0).abs() < tol
        )),
        "expected updated 96.0 mm linear width dimension in regenerated DXF"
    );
}

fn load_parametric_session(name: &str) -> PartSession {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../parametric-cad");
    let cfg = ParametricConfig::load_from_crate_dir(&root).unwrap();
    let data =
        std::fs::read_to_string(root.join("tests/fixtures").join(format!("{name}.case"))).unwrap();
    let (_, doc) = data.split_once("--- PCAD_V1 ---").unwrap();
    PartSession::load_from_str(doc.trim_start(), cfg).unwrap()
}

#[test]
fn regenerated_brep_drawing_supports_revolved_cylinder_and_filleted_solid_with_dim_regen() {
    let tol = 1e-5_f64;

    // 1. Revolved cylinder from parametric-cad (non-box solid!)
    let mut cyl_session = load_parametric_session("cylinder");
    let parts_v1 = [BrepPart::from_session(
        PartId(1),
        "RevolvedCylinder",
        &cyl_session,
        true,
        Se3::identity(),
    )];
    let drawing_v1 = RegeneratedBrepDrawing::build(
        &parts_v1,
        &[],
        &[ViewKind::Front, ViewKind::Top, ViewKind::Right],
        "Revolved Cylinder",
    )
    .expect("general B-rep regenerated drawing must accept revolved cylinder");
    let dxf_v1 = drawing_v1
        .export_current(&parts_v1, &[])
        .expect("export current cylinder DXF");
    let rt_v1 = verify_dxf_round_trip(drawing_v1.sheet(), &dxf_v1, tol).unwrap();
    assert!(
        rt_v1.circle_count >= 1,
        "expected projected CIRCLE from revolved cylinder"
    );
    let parsed_v1 = parse_dxf_r12(&dxf_v1).unwrap();
    assert!(
        parsed_v1.entities.iter().any(|e| matches!(
            e,
            DxfEntity::Circle { radius, layer, .. }
                if layer == "VISIBLE" && (radius - 15.0).abs() < tol
        )),
        "expected visible CIRCLE with R=15.0 mm"
    );

    // Edit driving radius dimension R: 15 -> 20 mm
    cyl_session
        .edit_dimension(FeatureId(1), "R", 20.0)
        .expect("edit R to 20");
    let parts_v2 = [BrepPart::from_session(
        PartId(1),
        "RevolvedCylinder",
        &cyl_session,
        true,
        Se3::identity(),
    )];
    assert!(
        drawing_v1
            .export_current(&parts_v2, &[])
            .unwrap_err()
            .to_string()
            .contains("stale"),
        "stale drawing must fail closed after dimension edit"
    );
    let drawing_v2 = RegeneratedBrepDrawing::build(
        &parts_v2,
        &[],
        &[ViewKind::Front, ViewKind::Top, ViewKind::Right],
        "Revolved Cylinder Edited",
    )
    .expect("rebuild after edit");
    let dxf_v2 = drawing_v2.export_current(&parts_v2, &[]).unwrap();
    let parsed_v2 = parse_dxf_r12(&dxf_v2).unwrap();
    assert!(
        parsed_v2.entities.iter().any(|e| matches!(
            e,
            DxfEntity::Circle { radius, layer, .. }
                if layer == "VISIBLE" && (radius - 20.0).abs() < tol
        )),
        "expected updated visible CIRCLE with R=20.0 mm after dimension edit"
    );

    // 2. Pure-Rust filleted B-rep Solid -> PartShape::from_brep_solid -> exact ARC in Top view
    let brep_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../brep-kernel");
    let bcfg = BrepConfig::load_from_crate_dir(&brep_root).unwrap();
    let box_solid = Solid::box_mm(40.0, 30.0, 12.0, &bcfg).unwrap();
    let edge = box_solid
        .select_edge(&EdgePredicate::AxisAlignedThrough {
            axis: Axis::Z,
            coord_a: 40.0,
            coord_b: 30.0,
            tol: bcfg.length_tol_mm,
        })
        .unwrap();
    let filleted = fillet_edge(&box_solid, edge, 5.0, &bcfg).unwrap();
    let shape = PartShape::from_brep_solid(&filleted).expect("from_brep_solid");
    let parts_f = [BrepPart::from_shape(
        PartId(1),
        "FilletedBlock",
        &shape,
        true,
        Se3::identity(),
    )];
    let drawing_f = RegeneratedBrepDrawing::build(
        &parts_f,
        &[],
        &[ViewKind::Front, ViewKind::Top, ViewKind::Right],
        "Filleted Solid",
    )
    .expect("filleted solid regenerated drawing");
    let dxf_f = drawing_f.export_current(&parts_f, &[]).unwrap();
    let rt_f = verify_dxf_round_trip(drawing_f.sheet(), &dxf_f, tol).unwrap();
    assert!(
        rt_f.arc_count >= 1,
        "expected exact projected ARC for fillet"
    );
    let top_f = drawing_f
        .sheet()
        .views
        .iter()
        .find(|v| v.kind == ViewKind::Top)
        .unwrap();
    let expected_cx = top_f.offset_mm[0] + 35.0;
    let expected_cy = top_f.offset_mm[1] + 25.0;
    assert!(
        top_f.arcs.iter().any(|a| {
            a.visibility == EdgeVisibility::Visible
                && (a.center[0] - expected_cx).abs() < tol
                && (a.center[1] - expected_cy).abs() < tol
                && (a.radius - 5.0).abs() < tol
        }),
        "expected visible fillet arc at (35, 25) R=5.0 in Top view"
    );
}

#[test]
fn brep_mesh_fallback_occlusion_and_custom_projector_extensibility() {
    // 1. Mesh-only BrepMesh (no analytic_edges) occluding a Box behind it in Front view (+Y ray)
    let box_mesh_verts = vec![
        [10.0, 0.0, 0.0],
        [30.0, 0.0, 0.0],
        [30.0, 10.0, 0.0],
        [10.0, 10.0, 0.0],
        [10.0, 0.0, 20.0],
        [30.0, 0.0, 20.0],
        [30.0, 10.0, 20.0],
        [10.0, 10.0, 20.0],
    ];
    let box_mesh_tris = vec![
        // Bottom (-Z)
        [0, 3, 2],
        [0, 2, 1],
        // Top (+Z)
        [4, 5, 6],
        [4, 6, 7],
        // Front (-Y)
        [0, 1, 5],
        [0, 5, 4],
        // Back (+Y)
        [2, 3, 7],
        [2, 7, 6],
        // Left (-X)
        [0, 4, 7],
        [0, 7, 3],
        // Right (+X)
        [1, 2, 6],
        [1, 6, 5],
    ];
    let front_shield = BrepMeshData::from_mesh(box_mesh_verts, box_mesh_tris).unwrap();
    let mut asm = Assembly::new();
    asm.add_part(RigidPart {
        id: PartId(1),
        name: "FrontBrepShield".into(),
        grounded: true,
        initial_pose: Se3::identity(),
        shape: PartShape::BrepMesh(front_shield),
    })
    .unwrap();
    // Back bar spanning x in [0, 40], y in [20, 30], z in [5, 15] — middle [10, 30] is occluded!
    asm.add_part(RigidPart {
        id: PartId(2),
        name: "BackBar".into(),
        grounded: true,
        initial_pose: Se3::identity(),
        shape: PartShape::BrepMesh(BrepMeshData {
            vertices: vec![
                [0.0, 20.0, 5.0],
                [40.0, 20.0, 5.0],
                [40.0, 30.0, 5.0],
                [0.0, 30.0, 5.0],
                [0.0, 20.0, 15.0],
                [40.0, 20.0, 15.0],
                [40.0, 30.0, 15.0],
                [0.0, 30.0, 15.0],
            ],
            triangles: vec![
                [0, 3, 2],
                [0, 2, 1],
                [4, 5, 6],
                [4, 6, 7],
                [0, 1, 5],
                [0, 5, 4],
                [2, 3, 7],
                [2, 7, 6],
                [0, 4, 7],
                [0, 7, 3],
                [1, 2, 6],
                [1, 6, 5],
            ],
            face_ids: Vec::new(),
            analytic_edges: vec![BrepCurve3D::Line {
                start: [0.0, 20.0, 15.0],
                end: [40.0, 20.0, 15.0],
            }],
            analytic_surfaces: Vec::new(),
        }),
    })
    .unwrap();

    let solved = solve_assembly(&asm, &SolverOptions::default()).unwrap();
    let sheet = generate_orthographic_drawing(&solved, &[ViewKind::Front], "Split Occlusion")
        .expect("mixed mesh + analytic drawing");
    let front = &sheet.views[0];
    let off = front.offset_mm;

    // The top front edge of BackBar (z=15) must split at x=10 and x=30 to < 1e-5 mm!
    let back_bar_hidden: Vec<&ProjectedEdge2D> = front
        .edges
        .iter()
        .filter(|e| {
            e.part_id == PartId(2)
                && e.visibility == EdgeVisibility::Hidden
                && (e.start[1] - (off[1] + 15.0)).abs() < 1e-5
                && (e.end[1] - (off[1] + 15.0)).abs() < 1e-5
        })
        .collect();
    assert_eq!(
        back_bar_hidden.len(),
        1,
        "expected single hidden span [10, 30]"
    );
    let seg = back_bar_hidden[0];
    let x_lo = seg.start[0].min(seg.end[0]) - off[0];
    let x_hi = seg.start[0].max(seg.end[0]) - off[0];
    assert!(
        (x_lo - 10.0).abs() < 1e-5 && (x_hi - 30.0).abs() < 1e-5,
        "bisected hidden transition [{x_lo}, {x_hi}] must match [10.0, 30.0] within 1e-5 mm"
    );

    // 2. Custom DrawingProjector implementation plugs cleanly into DrawingSheet & DXF export
    struct StubCustomProjector;
    impl DrawingProjector for StubCustomProjector {
        fn project_view(
            &self,
            _solved: &SolvedAssembly,
            _kind: ViewKind,
        ) -> Result<ViewProjectionResult, AsmError> {
            Ok(ViewProjectionResult {
                edges: vec![ProjectedEdge2D {
                    start: [0.0, 0.0],
                    end: [25.0, 0.0],
                    visibility: EdgeVisibility::Visible,
                    part_id: PartId(1),
                }],
                circles: Vec::new(),
                arcs: Vec::new(),
            })
        }
    }
    let custom_sheet = generate_orthographic_drawing_with_projector(
        &solved,
        &[ViewKind::Front],
        "Custom Backend",
        &StubCustomProjector,
    )
    .expect("custom projector");
    let custom_dxf = export_dxf_r12(&custom_sheet).expect("export custom DXF");
    verify_dxf_round_trip(&custom_sheet, &custom_dxf, 1e-5).expect("custom round trip");
}

#[test]
fn brep_mesh_validation_rejects_degenerate_and_invalid_inputs() {
    assert!(matches!(
        BrepMeshData::from_mesh(vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0]], vec![[0, 1, 0]]),
        Err(AsmError::DegenerateGeometry { .. })
    ));
    assert!(matches!(
        BrepMeshData::from_mesh(
            vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            vec![[0, 1, 5]],
        ),
        Err(AsmError::InvalidInput { .. })
    ));
    assert!(matches!(
        BrepCurve3D::Arc {
            center: [0.0, 0.0, 0.0],
            axis: [0.0, 0.0, 1.0],
            ref_dir: [0.0, 0.0, 1.0],
            radius: 5.0,
            start_angle_rad: 0.0,
            end_angle_rad: FRAC_PI_2,
        }
        .validate(),
        Err(AsmError::InvalidInput { .. })
    ));
    assert!(matches!(
        BrepCurve3D::Arc {
            center: [0.0, 0.0, 0.0],
            axis: [0.0, 0.0, 1.0],
            ref_dir: [1.0, 0.0, 0.0],
            radius: 5.0,
            start_angle_rad: 1.0,
            end_angle_rad: 0.5,
        }
        .validate(),
        Err(AsmError::DegenerateGeometry { .. })
    ));
    assert!(matches!(
        OcctProjectionOptions {
            lin_deflection_mm: 0.0,
            ..OcctProjectionOptions::default()
        }
        .validate(),
        Err(AsmError::InvalidInput { .. })
    ));
}
