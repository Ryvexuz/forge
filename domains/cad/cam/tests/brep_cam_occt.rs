use brep_kernel::occt_native::{OcctEdgeCurve, OcctShape};
use cam::{
    BackplotConfig, BrepCamOptions, CamError, Operation, extract_cam_plan_from_occt,
    parse_gcode_rs274, simulate_and_verify_gcode, simulate_and_verify_gcode_against_occt,
};

struct BracketSpec {
    flange_w: f64,
    flange_h: f64,
    flange_t: f64,
    boss_r: f64,
    boss_h: f64,
    bore_r: f64,
    hole_r: f64,
    fillet_r: f64,
}

fn build_flanged_bracket(spec: BracketSpec) -> OcctShape {
    let BracketSpec {
        flange_w,
        flange_h,
        flange_t,
        boss_r,
        boss_h,
        bore_r,
        hole_r,
        fillet_r,
    } = spec;
    let cx = 0.5 * flange_w;
    let cy = 0.5 * flange_h;

    let flange = OcctShape::box_mm(flange_w, flange_h, flange_t).expect("flange box");
    let boss = OcctShape::cylinder_mm([cx, cy, flange_t], [0.0, 0.0, 1.0], boss_r, boss_h)
        .expect("boss cylinder");
    let fused = flange.fuse(&boss, false).expect("fuse boss onto flange");

    // Fillet the circular boss-to-flange junction edge at z = flange_t.
    let edges = fused.inspect_edges(0.05).expect("inspect edges");
    let junction_ids: Vec<u32> = edges
        .iter()
        .filter_map(|e| match e.curve {
            OcctEdgeCurve::Circle {
                center,
                normal,
                radius,
                ..
            } if normal[2].abs() > 0.99
                && (center[2] - flange_t).abs() < 0.05
                && (radius - boss_r).abs() < 0.05 =>
            {
                Some(e.edge_id)
            }
            _ => None,
        })
        .collect();
    assert!(
        !junction_ids.is_empty(),
        "expected circular boss-to-flange junction edge"
    );
    let mut part = fused
        .fillet_edges_by_indices(&junction_ids, fillet_r)
        .expect("fillet boss-to-flange junction");

    // Cut central through bore.
    let bore_tool = OcctShape::cylinder_mm(
        [cx, cy, -1.0],
        [0.0, 0.0, 1.0],
        bore_r,
        flange_t + boss_h + 2.0,
    )
    .expect("bore cylinder");
    part = part.cut(&bore_tool, false).expect("cut central bore");

    // Cut 4 mounting holes through the flange.
    let inset = 10.0;
    let hole_centers = [
        [inset, inset],
        [flange_w - inset, inset],
        [flange_w - inset, flange_h - inset],
        [inset, flange_h - inset],
    ];
    for [hx, hy] in hole_centers {
        let h_tool =
            OcctShape::cylinder_mm([hx, hy, -1.0], [0.0, 0.0, 1.0], hole_r, flange_t + 2.0)
                .expect("mounting hole cylinder");
        part = part.cut(&h_tool, false).expect("cut mounting hole");
    }

    assert!(part.is_valid().expect("is_valid"));
    part
}

fn std_bracket_spec(flange_w: f64) -> BracketSpec {
    BracketSpec {
        flange_w,
        flange_h: 60.0,
        flange_t: 8.0,
        boss_r: 16.0,
        boss_h: 12.0,
        bore_r: 8.0,
        hole_r: 3.0,
        fillet_r: 2.0,
    }
}

#[test]
fn brep_flanged_bracket_extracts_all_features_and_verifies_zero_gouges_g81_and_g83() {
    let bracket = build_flanged_bracket(std_bracket_spec(80.0));

    // 1. Default options (depth 8.0 / D 6.0 = 1.33 <= peck_depth_ratio 1.5 -> G81 standard drill)
    let opts_g81 = BrepCamOptions::default();
    let plan_g81 = extract_cam_plan_from_occt(&bracket, &opts_g81).expect("extract CAM plan G81");

    assert!((plan_g81.features.top_plane_z - 20.0).abs() < 1e-3);
    assert!((plan_g81.features.bottom_plane_z - 0.0).abs() < 1e-3);
    assert_eq!(plan_g81.features.drill_holes.len(), 4);
    assert_eq!(plan_g81.features.milled_bores.len(), 1);
    assert_eq!(plan_g81.features.boss_islands.len(), 1);
    assert!((plan_g81.features.boss_islands[0].0 - 8.0).abs() < 0.05);

    // Verify all 4 operations types are present.
    assert!(
        plan_g81
            .ops
            .iter()
            .any(|op| matches!(op, Operation::FaceMill { .. }))
    );
    assert!(
        plan_g81
            .ops
            .iter()
            .any(|op| matches!(op, Operation::Drill { .. }))
    );
    assert!(
        plan_g81
            .ops
            .iter()
            .any(|op| matches!(op, Operation::Pocket2D { .. }))
    );
    assert!(
        plan_g81
            .ops
            .iter()
            .any(|op| matches!(op, Operation::Contour2D { .. }))
    );

    assert!(plan_g81.gcode.contains("G81"), "expected G81 in G-code");
    assert!(plan_g81.gcode.contains("G80"), "expected G80 in G-code");
    let parsed = parse_gcode_rs274(&plan_g81.gcode).expect("parse G-code");
    assert!(parsed.metric_mm && parsed.absolute_mode && parsed.has_program_end);

    let cfg = BackplotConfig {
        cell_mm: 0.5,
        gouge_tol_mm: 0.05,
    };
    let brep_rep = simulate_and_verify_gcode_against_occt(
        &plan_g81.gcode,
        &bracket,
        &plan_g81.stock,
        &plan_g81.tool,
        &cfg,
    )
    .expect("exact OCCT B-rep backplot must pass with 0 gouges / 0 rapid crashes");
    assert_eq!(brep_rep.gouge_count, 0);
    assert_eq!(brep_rep.rapid_crash_count, 0);
    assert!(brep_rep.removed_volume_mm3 > 50_000.0);

    // Operation-level backplot must also pass cleanly.
    let op_rep = simulate_and_verify_gcode(
        &plan_g81.gcode,
        &plan_g81.stock,
        &plan_g81.tool,
        &plan_g81.ops,
        &cfg,
    )
    .expect("operation-level backplot must pass");
    assert_eq!(op_rep.gouge_count, 0);
    assert_eq!(op_rep.rapid_crash_count, 0);

    // 2. With lower peck_depth_ratio -> emits G83 peck drill + Q + G80 and passes OCCT backplot.
    let opts_g83 = BrepCamOptions {
        peck_depth_ratio: 1.0,
        ..BrepCamOptions::default()
    };
    let plan_g83 = extract_cam_plan_from_occt(&bracket, &opts_g83).expect("extract CAM plan G83");
    assert!(plan_g83.gcode.contains("G83"), "expected G83 in G-code");
    assert!(plan_g83.gcode.contains("G80"), "expected G80 in G-code");
    let brep_rep_g83 = simulate_and_verify_gcode_against_occt(
        &plan_g83.gcode,
        &bracket,
        &plan_g83.stock,
        &plan_g83.tool,
        &cfg,
    )
    .expect("G83 OCCT B-rep backplot must pass");
    assert_eq!(brep_rep_g83.gouge_count, 0);
    assert_eq!(brep_rep_g83.rapid_crash_count, 0);
}

#[test]
fn brep_flanged_bracket_dimension_edit_updates_toolpath_with_zero_gouges() {
    let bracket_a = build_flanged_bracket(std_bracket_spec(80.0));
    let bracket_b = build_flanged_bracket(std_bracket_spec(100.0));

    let opts = BrepCamOptions::default();
    let plan_a = extract_cam_plan_from_occt(&bracket_a, &opts).unwrap();
    let plan_b = extract_cam_plan_from_occt(&bracket_b, &opts).unwrap();

    assert!(
        (plan_b.features.part_bbox_max[0] - plan_a.features.part_bbox_max[0] - 20.0).abs() < 1e-3
    );
    assert_ne!(plan_a.gcode, plan_b.gcode);

    let cfg = BackplotConfig {
        cell_mm: 0.5,
        gouge_tol_mm: 0.05,
    };
    let rep_b = simulate_and_verify_gcode_against_occt(
        &plan_b.gcode,
        &bracket_b,
        &plan_b.stock,
        &plan_b.tool,
        &cfg,
    )
    .unwrap();
    assert_eq!(rep_b.gouge_count, 0);
    assert_eq!(rep_b.rapid_crash_count, 0);
}

#[test]
fn brep_backplot_negative_controls_detect_boss_gouge_flange_gouge_and_rapid_crash() {
    let bracket = build_flanged_bracket(std_bracket_spec(80.0));
    let plan = extract_cam_plan_from_occt(&bracket, &BrepCamOptions::default()).unwrap();
    let cfg = BackplotConfig {
        cell_mm: 0.5,
        gouge_tol_mm: 0.05,
    };

    // 1. Cut right through the raised boss at z=12 -> GougeDetected
    let boss_gouge_nc = "\
%
G21
G90
M03 S12000
G00 Z27.0
G00 X20.0 Y30.0 Z27.0
G01 Z12.0 F200.0
G01 X60.0 Y30.0 Z12.0 F600.0
G00 Z27.0
M05
M30
%
";
    assert!(matches!(
        simulate_and_verify_gcode_against_occt(
            boss_gouge_nc,
            &bracket,
            &plan.stock,
            &plan.tool,
            &cfg
        ),
        Err(CamError::GougeDetected { .. })
    ));

    // 2. Drill into solid flange away from any mounting hole -> GougeDetected
    let flange_drill_gouge_nc = "\
%
G21
G90
M03 S12000
G00 Z27.0
G00 X15.0 Y30.0 Z27.0
G98 G81 X15.0 Y30.0 Z0.0 R24.0 F200.0
G80
M05
M30
%
";
    assert!(matches!(
        simulate_and_verify_gcode_against_occt(
            flange_drill_gouge_nc,
            &bracket,
            &plan.stock,
            &plan.tool,
            &cfg
        ),
        Err(CamError::GougeDetected { .. })
    ));

    // 3. Lateral rapid at z=18.0 <= stock.top_z=22.0 -> RapidCrashDetected
    let rapid_crash_nc = "\
%
G21
G90
M03 S12000
G00 Z27.0
G00 X0.0 Y0.0 Z27.0
G01 Z18.0 F200.0
G00 X60.0 Y30.0 Z18.0
M05
M30
%
";
    assert!(matches!(
        simulate_and_verify_gcode_against_occt(
            rapid_crash_nc,
            &bracket,
            &plan.stock,
            &plan.tool,
            &cfg
        ),
        Err(CamError::RapidCrashDetected { .. })
    ));
}

#[test]
fn brep_recessed_blind_pocket_and_holes_extract_and_verify() {
    let base = OcctShape::box_mm(80.0, 60.0, 16.0).expect("block");
    let pocket_cut = OcctShape::box_at_mm([22.0, 16.0, 10.0], [36.0, 28.0, 8.0]).expect("pocket");
    let mut part = base.cut(&pocket_cut, false).expect("cut blind pocket");
    for [hx, hy] in [[10.0, 30.0], [70.0, 30.0]] {
        let hole = OcctShape::cylinder_mm([hx, hy, -1.0], [0.0, 0.0, 1.0], 3.0, 18.0).unwrap();
        part = part.cut(&hole, false).unwrap();
    }

    let plan = extract_cam_plan_from_occt(&part, &BrepCamOptions::default()).unwrap();
    assert_eq!(plan.features.recessed_pockets.len(), 1);
    assert_eq!(plan.features.drill_holes.len(), 2);
    assert!(plan.gcode.contains("G83") || plan.gcode.contains("G81"));
    assert!(plan.gcode.contains("G80"));

    let cfg = BackplotConfig {
        cell_mm: 0.5,
        gouge_tol_mm: 0.05,
    };
    let rep =
        simulate_and_verify_gcode_against_occt(&plan.gcode, &part, &plan.stock, &plan.tool, &cfg)
            .expect("blind pocket OCCT backplot must pass");
    assert_eq!(rep.gouge_count, 0);
    assert_eq!(rep.rapid_crash_count, 0);
}

#[test]
fn brep_centered_origin_corner_filleted_bracket_passes_occt_backplot() {
    // Shift bracket so origin (0, 0) lies at its center (negative XY coords) and fillet all 4
    // vertical flange corners as well as the boss-to-flange junction.
    let base = OcctShape::box_at_mm([-40.0, -30.0, 0.0], [80.0, 60.0, 8.0]).unwrap();
    let base_edges = base.inspect_edges(0.05).unwrap();
    let vert_corner_ids: Vec<u32> = base_edges
        .iter()
        .filter_map(|e| match e.curve {
            OcctEdgeCurve::Line { start, end }
                if (start[0] - end[0]).abs() < 1e-4 && (start[1] - end[1]).abs() < 1e-4 =>
            {
                Some(e.edge_id)
            }
            _ => None,
        })
        .collect();
    assert_eq!(vert_corner_ids.len(), 4);
    let flange = base.fillet_edges_by_indices(&vert_corner_ids, 6.0).unwrap();

    let boss = OcctShape::cylinder_mm([0.0, 0.0, 8.0], [0.0, 0.0, 1.0], 15.0, 10.0).unwrap();
    let fused = flange.fuse(&boss, false).unwrap();
    let bore = OcctShape::cylinder_mm([0.0, 0.0, -1.0], [0.0, 0.0, 1.0], 7.0, 20.0).unwrap();
    let mut part = fused.cut(&bore, false).unwrap();
    for [hx, hy] in [[-28.0, -18.0], [28.0, -18.0], [28.0, 18.0], [-28.0, 18.0]] {
        let h = OcctShape::cylinder_mm([hx, hy, -1.0], [0.0, 0.0, 1.0], 3.0, 10.0).unwrap();
        part = part.cut(&h, false).unwrap();
    }

    let plan = extract_cam_plan_from_occt(&part, &BrepCamOptions::default()).unwrap();
    assert!(plan.stock.min_x < -40.0 && plan.stock.max_x > 40.0);
    assert_eq!(plan.features.drill_holes.len(), 4);
    assert_eq!(plan.features.milled_bores.len(), 1);
    assert_eq!(plan.features.boss_islands.len(), 1);
    assert!(plan.features.outer_silhouette.vertices.len() > 8);

    let cfg = BackplotConfig {
        cell_mm: 0.5,
        gouge_tol_mm: 0.05,
    };
    let rep =
        simulate_and_verify_gcode_against_occt(&plan.gcode, &part, &plan.stock, &plan.tool, &cfg)
            .expect("centered corner-filleted bracket OCCT backplot must pass");
    assert_eq!(rep.gouge_count, 0);
    assert_eq!(rep.rapid_crash_count, 0);
}
