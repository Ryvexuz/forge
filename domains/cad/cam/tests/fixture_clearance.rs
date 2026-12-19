use cam::{
    CamError, ClampBox, ClearanceOptions, ContourSide, CuttingParams, DrillCycle, DrillHole,
    DrillRetractMode, FixtureMoveKind, FixtureSet, HolderSpec, MAX_FIXTURE_BOXES, Operation,
    ParsedGcodeProgram, PocketStrategy, Polygon2D, StockSpec, ToolBody, ToolMove, ToolSpec,
    Toolpath, check_gcode_fixture_clearance, check_toolpath_fixture_clearance,
    enforce_fixture_clearance, export_gcode_rs274, generate_toolpath, parse_gcode_rs274,
};

fn default_stock() -> StockSpec {
    StockSpec::new(0.0, 100.0, 0.0, 80.0, 0.0, -20.0).unwrap()
}

fn default_tool() -> ToolSpec {
    ToolSpec::new(1, 6.0, 20.0).unwrap()
}

fn default_holder() -> HolderSpec {
    HolderSpec::new(6.0, 35.0, 30.0, 40.0).unwrap()
}

fn default_params() -> CuttingParams {
    CuttingParams {
        stepover_mm: 2.5,
        stepdown_mm: 2.0,
        safe_z_mm: 15.0,
        feed_xy_mm_min: 600.0,
        feed_z_mm_min: 200.0,
        spindle_rpm: 12_000,
        lead_in_radius_mm: 1.0,
    }
}

fn manual_toolpath(
    stock: StockSpec,
    tool: ToolSpec,
    safe_z_mm: f64,
    moves: Vec<ToolMove>,
) -> Toolpath {
    Toolpath {
        tool,
        stock,
        safe_z_mm,
        operations: Vec::new(),
        moves,
    }
}

#[test]
fn clear_path_exact_analytical_min_clearance() {
    // Stock well below holder so clamp clearance is the strict global minimum.
    let stock = StockSpec::new(0.0, 100.0, 0.0, 100.0, -20.0, -40.0).unwrap();
    // Cutter r = 3.0, flute = 15.0; shank r = 3.0, z in [15, 35]; holder r = 15.0, z in [35, 75].
    let tool = ToolSpec::new(1, 6.0, 15.0).unwrap();
    let holder = HolderSpec::new(6.0, 35.0, 30.0, 40.0).unwrap();

    // Clamp box at [20..30, 20..30, 0..10].
    let mut fixtures = FixtureSet::new();
    fixtures
        .clamps
        .push(ClampBox::new("clamp_a", [20.0, 20.0, 0.0], [30.0, 30.0, 10.0]).unwrap());

    // 1. Horizontal path along x = 15.0 at z = 5.0 (within clamp Z [0..10]):
    //    Cutter edge is at x = 15 + 3 = 18 -> exact clearance = 20 - 18 = 2.0 mm.
    //    Holder is at z in [40..80] -> Z gap above clamp is 30.0 mm, XY gap to stock is irrelevant (Z gap = 60 mm).
    let tp_edge = manual_toolpath(
        stock.clone(),
        tool.clone(),
        25.0,
        vec![
            ToolMove::SpindleOn { rpm: 10_000 },
            ToolMove::Rapid {
                x: 15.0,
                y: 0.0,
                z: 5.0,
            },
            ToolMove::Linear {
                x: 15.0,
                y: 40.0,
                z: 5.0,
                feed: 500.0,
            },
            ToolMove::SpindleOff,
            ToolMove::ProgramEnd,
        ],
    );
    let opts = ClearanceOptions::default();
    let rep_edge = check_toolpath_fixture_clearance(&tp_edge, &holder, &fixtures, &opts).unwrap();
    assert!(rep_edge.violations.is_empty());
    assert!(
        (rep_edge.min_clearance_mm - 2.0).abs() < 1e-9,
        "expected exact 2.0 mm edge clearance, got {:.12}",
        rep_edge.min_clearance_mm
    );
    enforce_fixture_clearance(&rep_edge).unwrap();

    // 2. Diagonal horizontal pass grazing corner (20, 20) along line x + y = 32 from (12, 20) to (20, 12):
    //    Closest point on line to (20, 20) is (16, 16), Euclidean distance = sqrt(4^2 + 4^2) = sqrt(32).
    //    Cutter radius = 3.0 -> exact clearance = sqrt(32) - 3.0.
    let tp_corner = manual_toolpath(
        stock.clone(),
        tool.clone(),
        25.0,
        vec![
            ToolMove::SpindleOn { rpm: 10_000 },
            ToolMove::Rapid {
                x: 12.0,
                y: 20.0,
                z: 5.0,
            },
            ToolMove::Linear {
                x: 20.0,
                y: 12.0,
                z: 5.0,
                feed: 500.0,
            },
            ToolMove::SpindleOff,
            ToolMove::ProgramEnd,
        ],
    );
    let rep_corner =
        check_toolpath_fixture_clearance(&tp_corner, &holder, &fixtures, &opts).unwrap();
    let expected_corner = 32.0_f64.sqrt() - 3.0;
    assert!(rep_corner.violations.is_empty());
    assert!(
        (rep_corner.min_clearance_mm - expected_corner).abs() < 1e-9,
        "expected exact {expected_corner:.12}, got {:.12}",
        rep_corner.min_clearance_mm
    );
    enforce_fixture_clearance(&rep_corner).unwrap();

    // 3. Vertical plunge directly above the clamp stopping at tip_z = 11.75 (clamp top = 10.0):
    //    Exact clearance = 1.75 mm.
    let tp_vertical = manual_toolpath(
        stock,
        tool,
        25.0,
        vec![
            ToolMove::SpindleOn { rpm: 10_000 },
            ToolMove::Rapid {
                x: 25.0,
                y: 25.0,
                z: 25.0,
            },
            ToolMove::Linear {
                x: 25.0,
                y: 25.0,
                z: 11.75,
                feed: 200.0,
            },
            ToolMove::Rapid {
                x: 25.0,
                y: 25.0,
                z: 25.0,
            },
            ToolMove::SpindleOff,
            ToolMove::ProgramEnd,
        ],
    );
    let rep_vert =
        check_toolpath_fixture_clearance(&tp_vertical, &holder, &fixtures, &opts).unwrap();
    assert!(rep_vert.violations.is_empty());
    assert!(
        (rep_vert.min_clearance_mm - 1.75).abs() < 1e-9,
        "expected exact 1.75 mm vertical clearance, got {:.12}",
        rep_vert.min_clearance_mm
    );
    enforce_fixture_clearance(&rep_vert).unwrap();
}

#[test]
fn rapid_move_through_clamp_reports_exact_violation_and_enforce_fails() {
    let stock = default_stock();
    let tool = default_tool(); // r = 3.0, flute = 20.0
    let holder = default_holder();

    // Strap clamp spanning x=[40..60], y=[15..35], z=[0..12].
    let mut fixtures = FixtureSet::new();
    fixtures
        .clamps
        .push(ClampBox::new("strap_clamp_west", [40.0, 15.0, 0.0], [60.0, 35.0, 12.0]).unwrap());

    // Move indices:
    // 0: SpindleOn
    // 1: Rapid to (10, 25, 20) — clear (tip_z = 20 > 12)
    // 2: Linear plunge to (10, 25, 4) — clear in XY (x = 10, r = 3 -> 27 mm from clamp x=40)
    // 3: Rapid laterally through clamp to (90, 25, 4) — COLLIDES!
    //    At (50, 25, 4): cutter [4..24] vs clamp [0..12] -> Z overlap = 8.0 mm (s_z = -8.0),
    //    XY inner dist to edge = 10.0 mm -> s_xy = -(3 + 10) = -13.0.
    //    3D signed clearance = max(s_xy, s_z) = max(-13.0, -8.0) = -8.0 -> penetration = 8.0 mm.
    let tp = manual_toolpath(
        stock,
        tool,
        20.0,
        vec![
            ToolMove::SpindleOn { rpm: 12_000 },
            ToolMove::Rapid {
                x: 10.0,
                y: 25.0,
                z: 20.0,
            },
            ToolMove::Linear {
                x: 10.0,
                y: 25.0,
                z: 4.0,
                feed: 200.0,
            },
            ToolMove::Rapid {
                x: 90.0,
                y: 25.0,
                z: 4.0,
            },
            ToolMove::SpindleOff,
            ToolMove::ProgramEnd,
        ],
    );

    let report =
        check_toolpath_fixture_clearance(&tp, &holder, &fixtures, &ClearanceOptions::default())
            .unwrap();
    assert_eq!(
        report.violations.len(),
        1,
        "violations: {:?}",
        report.violations
    );
    let v = &report.violations[0];
    assert_eq!(v.move_index, 3);
    assert_eq!(v.kind, FixtureMoveKind::Rapid);
    assert_eq!(v.body, ToolBody::Cutter);
    assert_eq!(v.fixture, "strap_clamp_west");
    assert!(
        (v.penetration_mm - 8.0).abs() < 1e-9,
        "expected 8.0 mm penetration, got {:.12}",
        v.penetration_mm
    );
    assert!(
        (report.min_clearance_mm - (-8.0)).abs() < 1e-9,
        "expected min_clearance_mm = -8.0, got {:.12}",
        report.min_clearance_mm
    );

    let err = enforce_fixture_clearance(&report).unwrap_err();
    match err {
        CamError::VerificationFailed { detail } => {
            assert!(
                detail.contains("strap_clamp_west") && detail.contains("move 3"),
                "unexpected VerificationFailed detail: {detail}"
            );
        }
        other => panic!("expected CamError::VerificationFailed, got {other:?}"),
    }
}

#[test]
fn deep_pocket_short_gauge_length_detects_holder_into_stock_and_clamp() {
    let stock = StockSpec::new(0.0, 100.0, 0.0, 80.0, 0.0, -35.0).unwrap();
    // Cutter diameter 8 mm, flute 12 mm; short gauge length 15 mm (holder face is only 15 mm above tip).
    let tool = ToolSpec::new(1, 8.0, 12.0).unwrap();
    let short_holder = HolderSpec::new(8.0, 15.0, 32.0, 40.0).unwrap();
    let opts = ClearanceOptions::default();

    // 1. Generated deep stepped pocket (z_top = -10.0 to z_bottom = -20.0, cut depth 10 <= flute 12)
    //    inside stock with stock.top_z = 0.0: holder bottom drops to -20 + 15 = -5.0 mm below
    //    stock.top_z while overlapping the stock XY footprint -> 5.0 mm Holder-into-stock violation.
    let params = CuttingParams {
        stepover_mm: 3.5,
        stepdown_mm: 5.0,
        safe_z_mm: 10.0,
        feed_xy_mm_min: 600.0,
        feed_z_mm_min: 200.0,
        spindle_rpm: 10_000,
        lead_in_radius_mm: 0.0,
    };
    let ops = vec![Operation::Pocket2D {
        boundary: Polygon2D::rect(25.0, 20.0, 75.0, 60.0).unwrap(),
        islands: vec![],
        strategy: PocketStrategy::ZigZag,
        z_top: -10.0,
        z_bottom: -20.0,
    }];
    let tp_pocket = generate_toolpath(&stock, &tool, &params, &ops).unwrap();
    let rep_stock =
        check_toolpath_fixture_clearance(&tp_pocket, &short_holder, &FixtureSet::new(), &opts)
            .unwrap();
    assert!(!rep_stock.violations.is_empty());
    // Every violation must be Holder vs "stock" (Cutter and Shank must NEVER violate stock).
    assert!(
        rep_stock
            .violations
            .iter()
            .all(|v| v.body == ToolBody::Holder && v.fixture == "stock"),
        "expected only Holder-vs-stock violations, got {:?}",
        rep_stock.violations
    );
    let max_pen = rep_stock
        .violations
        .iter()
        .map(|v| v.penetration_mm)
        .fold(0.0_f64, f64::max);
    assert!(
        (max_pen - 5.0).abs() < 1e-6,
        "expected 5.0 mm holder-into-stock penetration, got {max_pen:.9}"
    );
    assert!(matches!(
        enforce_fixture_clearance(&rep_stock),
        Err(CamError::VerificationFailed { .. })
    ));

    // 2. Verify holder dropping below stock.top_z OUTSIDE stock XY footprint does NOT violate stock:
    //    Holder radius = 16 mm, stock min_x = 0.0 -> at x = -20.0, XY gap = 4.0 mm -> clear.
    let tp_outside = manual_toolpath(
        stock.clone(),
        tool.clone(),
        10.0,
        vec![
            ToolMove::SpindleOn { rpm: 10_000 },
            ToolMove::Rapid {
                x: -20.0,
                y: 40.0,
                z: 10.0,
            },
            ToolMove::Linear {
                x: -20.0,
                y: 40.0,
                z: -20.0,
                feed: 200.0,
            },
            ToolMove::SpindleOff,
            ToolMove::ProgramEnd,
        ],
    );
    let rep_out =
        check_toolpath_fixture_clearance(&tp_outside, &short_holder, &FixtureSet::new(), &opts)
            .unwrap();
    assert!(rep_out.violations.is_empty());
    assert!(
        (rep_out.min_clearance_mm - 4.0).abs() < 1e-9,
        "expected 4.0 mm XY clearance outside stock, got {:.12}",
        rep_out.min_clearance_mm
    );

    // 3. Holder-into-clamp and holder-into-vise-jaw while cutter and shank remain clear:
    //    Tool descends to tip_z = -10.0 at (50, 40).
    //    Cutter r = 4.0 (z in [-10..2]), Shank r = 4.0 (z in [2..5]), Holder r = 16.0 (z in [5..45]).
    //    Wait: use gauge = 15.0 so Holder is z in [5..45] (above stock.top_z = 0.0, so stock is clear!).
    //    Place clamp at x=[62..80], y=[30..50], z=[10..30] (holder reaches x=50+16=66 -> penetrates 4.0 mm;
    //    cutter/shank only reach x=54 -> 8 mm clear in XY AND below z=10!).
    //    Place vise jaw at x=[20..36], y=[30..50], z=[10..30] (holder reaches x=50-16=34 -> penetrates 2.0 mm).
    let mut fixtures = FixtureSet::new();
    fixtures
        .clamps
        .push(ClampBox::new("tall_clamp", [62.0, 30.0, 10.0], [80.0, 50.0, 30.0]).unwrap());
    fixtures
        .vise_jaws
        .push(ClampBox::new("tall_vise_jaw", [20.0, 30.0, 10.0], [36.0, 50.0, 30.0]).unwrap());

    let tp_holder_fixtures = manual_toolpath(
        stock,
        tool,
        30.0,
        vec![
            ToolMove::SpindleOn { rpm: 10_000 },
            ToolMove::Rapid {
                x: 50.0,
                y: 40.0,
                z: 30.0, // holder z=[45..85] clears [10..30]
            },
            ToolMove::Linear {
                x: 50.0,
                y: 40.0,
                z: -10.0, // holder z=[5..45] hits both clamp (pen 4.0) and vise jaw (pen 2.0), clears stock (z>=5>0)
                feed: 200.0,
            },
            ToolMove::SpindleOff,
            ToolMove::ProgramEnd,
        ],
    );
    let rep_hf =
        check_toolpath_fixture_clearance(&tp_holder_fixtures, &short_holder, &fixtures, &opts)
            .unwrap();
    assert_eq!(
        rep_hf.violations.len(),
        2,
        "violations: {:?}",
        rep_hf.violations
    );
    let v_clamp = rep_hf
        .violations
        .iter()
        .find(|v| v.fixture == "tall_clamp")
        .expect("missing tall_clamp violation");
    assert_eq!(v_clamp.move_index, 2);
    assert_eq!(v_clamp.body, ToolBody::Holder);
    assert_eq!(v_clamp.kind, FixtureMoveKind::Feed);
    assert!(
        (v_clamp.penetration_mm - 4.0).abs() < 1e-9,
        "expected 4.0 mm holder-vs-clamp penetration, got {:.12}",
        v_clamp.penetration_mm
    );

    let v_jaw = rep_hf
        .violations
        .iter()
        .find(|v| v.fixture == "tall_vise_jaw")
        .expect("missing tall_vise_jaw violation");
    assert_eq!(v_jaw.move_index, 2);
    assert_eq!(v_jaw.body, ToolBody::Holder);
    assert_eq!(v_jaw.kind, FixtureMoveKind::Feed);
    assert!(
        (v_jaw.penetration_mm - 2.0).abs() < 1e-9,
        "expected 2.0 mm holder-vs-vise-jaw penetration, got {:.12}",
        v_jaw.penetration_mm
    );
}

#[test]
fn grazing_arc_detected_with_coarse_linearization_and_documents_sagitta_tolerance() {
    // Arc geometry:
    //   90-degree CCW arc centered at (0, 0), radius R = 20.0 mm, from angle 45° to 135°.
    //   Start p0 = (20/sqrt(2), 20/sqrt(2)) = (14.1421356237, 14.1421356237).
    //   End   p1 = (-20/sqrt(2), 20/sqrt(2)).
    //   True arc apex at x = 0 reaches y = R = 20.0 mm; with cutter r = 3.0 mm, outer edge reaches y = 23.0 mm.
    //
    // Conservative sagitta tolerance used by `fixture.rs`:
    //   Arc segment count matches `post.rs`: `dphi = 2 * acos(clamp(1 - arc_tolerance_mm / R, -1, 1))`,
    //   `N = ceil(|sweep| / dphi)`.
    //   Each linearized chord inflates cylinder XY radius by exact chord sagitta:
    //       sagitta = R * (1 - cos(dphi_actual / 2)) = 2 * R * sin^2(dphi_actual / 4) <= arc_tolerance_mm.
    //   This guarantees conservative detection whenever a true arc grazes or approaches within `sagitta`.
    let r_arc = 20.0_f64;
    let coord = r_arc * std::f64::consts::FRAC_1_SQRT_2;
    let stock = StockSpec::new(-50.0, 50.0, -50.0, 50.0, -20.0, -40.0).unwrap();
    let tool = ToolSpec::new(1, 6.0, 15.0).unwrap(); // r = 3.0
    let holder = HolderSpec::new(6.0, 35.0, 20.0, 30.0).unwrap();

    let tp = manual_toolpath(
        stock,
        tool,
        20.0,
        vec![
            ToolMove::SpindleOn { rpm: 10_000 },
            ToolMove::Rapid {
                x: coord,
                y: coord,
                z: 5.0,
            },
            ToolMove::ArcCcw {
                x: -coord,
                y: coord,
                z: 5.0,
                i: -coord,
                j: -coord,
                feed: 500.0,
            },
            ToolMove::SpindleOff,
            ToolMove::ProgramEnd,
        ],
    );

    // Case A: Clamp at y in [22.5, 30.0] — true arc penetrates by 23.0 - 22.5 = 0.5 mm.
    // With coarse arc_tolerance_mm = 6.0 mm:
    //   dphi = 2 * acos(1 - 6/20) = 1.5908 rad > pi/2 -> N = 1 single chord at y = 14.1421 mm!
    //   A naive chord check without sagitta would see a +5.358 mm gap and MISS the collision.
    //   With exact sagitta inflation = 20 * (1 - cos(45°)) = 5.857864376 mm,
    //   effective reach is 14.142135624 + 3.0 + 5.857864376 = 23.0 mm -> detects exact 0.5 mm penetration!
    let mut fixtures_pen = FixtureSet::new();
    fixtures_pen
        .clamps
        .push(ClampBox::new("arc_graze_clamp", [-5.0, 22.5, 0.0], [5.0, 30.0, 10.0]).unwrap());

    let coarse_opts = ClearanceOptions {
        min_clearance_mm: 0.0,
        arc_tolerance_mm: 6.0,
        max_samples: 1024,
    };
    let rep_pen =
        check_toolpath_fixture_clearance(&tp, &holder, &fixtures_pen, &coarse_opts).unwrap();
    assert_eq!(
        rep_pen.violations.len(),
        1,
        "violations: {:?}",
        rep_pen.violations
    );
    let v = &rep_pen.violations[0];
    assert_eq!(v.move_index, 2);
    assert_eq!(v.body, ToolBody::Cutter);
    assert_eq!(v.fixture, "arc_graze_clamp");
    assert_eq!(v.kind, FixtureMoveKind::Feed);
    assert!(
        (v.penetration_mm - 0.5).abs() < 1e-9,
        "expected exact 0.5 mm grazing penetration under 1-chord conservative sagitta, got {:.12}",
        v.penetration_mm
    );

    // Case B: Clamp near chord endpoint where true arc has a tiny positive gap (0.15 mm) that is
    // smaller than coarse arc_tolerance_mm = 1.0 mm:
    //   With arc_tolerance_mm = 1.0 mm on R=20, 90° sweep -> N = 3 chords of 30° each,
    //   chord sagitta = 20 * (1 - cos(15°)) ≈ 0.6815 mm > 0.15 mm gap.
    //   At endpoint angle 75° (x = 20*sin(15°) ≈ 5.1764, y = 20*cos(15°) ≈ 19.3185),
    //   true cutter top reaches y = 22.3185; clamp at x=[5.0, 6.0], y=[22.4685, 30.0] has true gap ~0.15 mm.
    //   Coarse linearization conservatively flags it (sagitta 0.6815 > 0.15), while fine linearization
    //   (arc_tolerance_mm = 0.01 mm, sagitta <= 0.01 mm) clears it!
    let ang_75 = 75.0_f64.to_radians();
    let px = r_arc * ang_75.cos(); // 5.17638...
    let py = r_arc * ang_75.sin(); // 19.31851...
    let clamp_y = py + 3.0 + 0.15;
    let mut fixtures_near = FixtureSet::new();
    fixtures_near.clamps.push(
        ClampBox::new(
            "arc_near_clamp",
            [px, clamp_y, 0.0],
            [px + 2.0, clamp_y + 5.0, 10.0],
        )
        .unwrap(),
    );

    let medium_coarse = ClearanceOptions {
        min_clearance_mm: 0.0,
        arc_tolerance_mm: 1.0,
        max_samples: 1024,
    };
    let rep_coarse =
        check_toolpath_fixture_clearance(&tp, &holder, &fixtures_near, &medium_coarse).unwrap();
    assert_eq!(
        rep_coarse.violations.len(),
        1,
        "coarse linearization (sagitta ~0.68 mm > 0.15 mm gap) must conservatively detect near-grazing arc"
    );
    assert_eq!(rep_coarse.violations[0].move_index, 2);
    assert_eq!(rep_coarse.violations[0].fixture, "arc_near_clamp");

    let fine_opts = ClearanceOptions {
        min_clearance_mm: 0.0,
        arc_tolerance_mm: 0.01,
        max_samples: 4096,
    };
    let rep_fine =
        check_toolpath_fixture_clearance(&tp, &holder, &fixtures_near, &fine_opts).unwrap();
    assert!(
        rep_fine.violations.is_empty(),
        "fine linearization (tol 0.01 mm < 0.15 mm gap) should pass, got {:?}",
        rep_fine.violations
    );
    assert!(
        rep_fine.min_clearance_mm > 0.0 && rep_fine.min_clearance_mm <= 0.15 + 1e-6,
        "expected small positive clearance <= 0.15 mm, got {}",
        rep_fine.min_clearance_mm
    );
}

#[test]
fn peck_drill_retract_into_clamp_detected_via_toolpath_and_gcode() {
    let stock = default_stock();
    let tool = default_tool(); // r = 3.0, flute = 20.0
    let holder = default_holder(); // gauge = 35.0, holder_d = 30.0, holder_len = 40.0
    let opts = ClearanceOptions::default();

    // Scenario A: G99 (RPlane) peck drill between two holes.
    //   Initial safe Z = 20.0 clears clamp at x=[45..55], y=[15..25], z=[0..10].
    //   Move 2 (hole 1 at (20, 20)): rapids at Z=20, peck-drills to -12, retracts to R=2.0 -> CLEAR.
    //   Move 3 (hole 2 at (80, 20)): traverses laterally at R=2.0 directly through the clamp -> RAPID VIOLATION!
    //   At (50, 20, 2.0): cutter z=[2..22] vs clamp z=[0..10] -> Z overlap = 8.0 mm;
    //   XY inner dist at (50, 20) to [45..55, 15..25] is 5.0 -> s_xy = -(3 + 5) = -8.0.
    //   Signed clearance = max(-8.0, -8.0) = -8.0 -> exact penetration = 8.0 mm.
    let mut fixtures_lateral = FixtureSet::new();
    fixtures_lateral
        .clamps
        .push(ClampBox::new("mid_bridge_clamp", [45.0, 15.0, 0.0], [55.0, 25.0, 10.0]).unwrap());

    let tp_rplane = manual_toolpath(
        stock.clone(),
        tool.clone(),
        20.0,
        vec![
            ToolMove::SpindleOn { rpm: 10_000 },
            ToolMove::Rapid {
                x: 20.0,
                y: 20.0,
                z: 20.0,
            },
            ToolMove::DrillPeck {
                x: 20.0,
                y: 20.0,
                z: -12.0,
                retract_z: 2.0,
                peck_q: 3.0,
                retract_mode: DrillRetractMode::RPlane,
                feed: 200.0,
            },
            ToolMove::DrillPeck {
                x: 80.0,
                y: 20.0,
                z: -12.0,
                retract_z: 2.0,
                peck_q: 3.0,
                retract_mode: DrillRetractMode::RPlane,
                feed: 200.0,
            },
            ToolMove::CycleCancel,
            ToolMove::SpindleOff,
            ToolMove::ProgramEnd,
        ],
    );

    let rep_tp =
        check_toolpath_fixture_clearance(&tp_rplane, &holder, &fixtures_lateral, &opts).unwrap();
    assert_eq!(
        rep_tp.violations.len(),
        1,
        "violations: {:?}",
        rep_tp.violations
    );
    let v_tp = &rep_tp.violations[0];
    assert_eq!(v_tp.move_index, 3);
    assert_eq!(v_tp.kind, FixtureMoveKind::Rapid);
    assert_eq!(v_tp.body, ToolBody::Cutter);
    assert_eq!(v_tp.fixture, "mid_bridge_clamp");
    assert!(
        (v_tp.penetration_mm - 8.0).abs() < 1e-9,
        "expected 8.0 mm penetration, got {:.12}",
        v_tp.penetration_mm
    );

    // Round-trip through RS-274 G-code (G99 G83) and verify identical detection.
    let nc = export_gcode_rs274(&tp_rplane).unwrap();
    assert!(nc.contains("G99 G83"), "expected G99 G83 in:\n{nc}");
    let parsed = parse_gcode_rs274(&nc).unwrap();
    let rep_gc =
        check_gcode_fixture_clearance(&parsed, &tool, &holder, &fixtures_lateral, &stock, &opts)
            .unwrap();
    assert_eq!(rep_gc.violations.len(), rep_tp.violations.len());
    assert_eq!(rep_gc.violations[0].move_index, v_tp.move_index);
    assert_eq!(rep_gc.violations[0].kind, v_tp.kind);
    assert_eq!(rep_gc.violations[0].body, v_tp.body);
    assert_eq!(rep_gc.violations[0].fixture, v_tp.fixture);
    assert!((rep_gc.violations[0].penetration_mm - v_tp.penetration_mm).abs() < 1e-5);
    assert!((rep_gc.min_clearance_mm - rep_tp.min_clearance_mm).abs() < 1e-5);

    // Scenario B: Vertical peck-drill retract into an overhead fixture clamp.
    //   Start at (20, 20, 2.0): holder top is 2 + 35 + 40 = 77.0 mm (clears overhead clamp z=[80..95] by 3 mm).
    //   Move 2: DrillPeck with retract_z = 8.0, z = -10.0, peck_q = 4.0, retract_mode = RPlane.
    //   During peck retract to retract_z = 8.0, holder top reaches 8 + 35 + 40 = 83.0 mm -> penetrates 3.0 mm!
    let mut fixtures_overhead = FixtureSet::new();
    fixtures_overhead
        .clamps
        .push(ClampBox::new("overhead_clamp", [10.0, 10.0, 80.0], [30.0, 30.0, 95.0]).unwrap());
    let tp_overhead = manual_toolpath(
        stock.clone(),
        tool.clone(),
        10.0,
        vec![
            ToolMove::SpindleOn { rpm: 10_000 },
            ToolMove::Rapid {
                x: 20.0,
                y: 20.0,
                z: 2.0,
            },
            ToolMove::DrillPeck {
                x: 20.0,
                y: 20.0,
                z: -10.0,
                retract_z: 8.0,
                peck_q: 4.0,
                retract_mode: DrillRetractMode::RPlane,
                feed: 200.0,
            },
            ToolMove::CycleCancel,
            ToolMove::SpindleOff,
            ToolMove::ProgramEnd,
        ],
    );
    let rep_ov_tp =
        check_toolpath_fixture_clearance(&tp_overhead, &holder, &fixtures_overhead, &opts).unwrap();
    // Both the rapid retract to R=8.0 and the feed plunge starting from R=8.0 hit overhead_clamp by 3.0 mm.
    let v_ov_rapid = rep_ov_tp
        .violations
        .iter()
        .find(|v| v.kind == FixtureMoveKind::Rapid)
        .expect("expected Rapid peck-retract violation into overhead_clamp");
    assert_eq!(v_ov_rapid.move_index, 2);
    assert_eq!(v_ov_rapid.body, ToolBody::Holder);
    assert_eq!(v_ov_rapid.fixture, "overhead_clamp");
    assert!(
        (v_ov_rapid.penetration_mm - 3.0).abs() < 1e-9,
        "expected 3.0 mm overhead retract penetration, got {:.12}",
        v_ov_rapid.penetration_mm
    );
    assert!(
        rep_ov_tp.violations.iter().all(|v| v.move_index == 2
            && v.body == ToolBody::Holder
            && v.fixture == "overhead_clamp"),
        "unexpected violations: {:?}",
        rep_ov_tp.violations
    );

    let nc_ov = export_gcode_rs274(&tp_overhead).unwrap();
    let parsed_ov = parse_gcode_rs274(&nc_ov).unwrap();
    let rep_ov_gc = check_gcode_fixture_clearance(
        &parsed_ov,
        &tool,
        &holder,
        &fixtures_overhead,
        &stock,
        &opts,
    )
    .unwrap();
    assert_eq!(rep_ov_gc.violations.len(), rep_ov_tp.violations.len());
    for (vt, vg) in rep_ov_tp.violations.iter().zip(rep_ov_gc.violations.iter()) {
        assert_eq!(vt.move_index, vg.move_index);
        assert_eq!(vt.body, vg.body);
        assert_eq!(vt.kind, vg.kind);
        assert_eq!(vt.fixture, vg.fixture);
        assert!((vt.penetration_mm - vg.penetration_mm).abs() < 1e-5);
    }
}

#[test]
fn validation_errors_return_typed_cam_errors() {
    let stock = default_stock();
    let tool = default_tool(); // diameter=6, flute=20
    let holder = default_holder();
    let opts = ClearanceOptions::default();
    let tp_ok = manual_toolpath(
        stock.clone(),
        tool.clone(),
        15.0,
        vec![
            ToolMove::SpindleOn { rpm: 10_000 },
            ToolMove::Rapid {
                x: 50.0,
                y: 40.0,
                z: 15.0,
            },
            ToolMove::SpindleOff,
            ToolMove::ProgramEnd,
        ],
    );

    // --- 1. Invalid HolderSpec ---
    // Non-positive fields
    for bad_holder in [
        HolderSpec {
            shank_diameter_mm: 0.0,
            ..holder.clone()
        },
        HolderSpec {
            shank_diameter_mm: -2.0,
            ..holder.clone()
        },
        HolderSpec {
            gauge_length_mm: 0.0,
            ..holder.clone()
        },
        HolderSpec {
            gauge_length_mm: -5.0,
            ..holder.clone()
        },
        HolderSpec {
            holder_diameter_mm: 0.0,
            ..holder.clone()
        },
        HolderSpec {
            holder_length_mm: -1.0,
            ..holder.clone()
        },
        // gauge_length_mm < tool.flute_length_mm (19.0 < 20.0)
        HolderSpec {
            gauge_length_mm: 19.0,
            ..holder.clone()
        },
        // holder_diameter_mm < shank_diameter_mm (10.0 < 12.0)
        HolderSpec {
            shank_diameter_mm: 12.0,
            holder_diameter_mm: 10.0,
            ..holder.clone()
        },
    ] {
        assert!(
            matches!(
                bad_holder.validate(&tool),
                Err(CamError::InvalidInput { .. })
            ),
            "expected InvalidInput for {bad_holder:?}"
        );
        assert!(
            matches!(
                check_toolpath_fixture_clearance(&tp_ok, &bad_holder, &FixtureSet::new(), &opts),
                Err(CamError::InvalidInput { .. })
            ),
            "expected InvalidInput from check_toolpath for {bad_holder:?}"
        );
    }

    // NaN / Inf in HolderSpec
    for non_finite_holder in [
        HolderSpec {
            shank_diameter_mm: f64::NAN,
            ..holder.clone()
        },
        HolderSpec {
            gauge_length_mm: f64::INFINITY,
            ..holder.clone()
        },
        HolderSpec {
            holder_diameter_mm: f64::NEG_INFINITY,
            ..holder.clone()
        },
        HolderSpec {
            holder_length_mm: f64::NAN,
            ..holder.clone()
        },
    ] {
        assert!(matches!(
            non_finite_holder.validate(&tool),
            Err(CamError::NonFinite { .. })
        ));
        assert!(matches!(
            check_toolpath_fixture_clearance(&tp_ok, &non_finite_holder, &FixtureSet::new(), &opts),
            Err(CamError::NonFinite { .. })
        ));
    }

    // --- 2. NaN / Inf and degenerate ClampBox ---
    for bad_box in [
        ClampBox {
            name: "nan_min".into(),
            min: [f64::NAN, 0.0, 0.0],
            max: [10.0, 10.0, 10.0],
        },
        ClampBox {
            name: "inf_max".into(),
            min: [0.0, 0.0, 0.0],
            max: [10.0, f64::INFINITY, 10.0],
        },
        ClampBox {
            name: "neg_inf".into(),
            min: [0.0, 0.0, f64::NEG_INFINITY],
            max: [10.0, 10.0, 10.0],
        },
    ] {
        assert!(matches!(
            bad_box.validate(),
            Err(CamError::NonFinite { .. })
        ));
        let fs = FixtureSet {
            clamps: vec![bad_box],
            vise_jaws: vec![],
        };
        assert!(matches!(
            check_toolpath_fixture_clearance(&tp_ok, &holder, &fs, &opts),
            Err(CamError::NonFinite { .. })
        ));
    }

    // Inverted and zero-volume boxes (clamps and vise jaws)
    for (label, min, max) in [
        ("inverted_x", [10.0, 0.0, 0.0], [5.0, 10.0, 10.0]),
        ("inverted_y", [0.0, 10.0, 0.0], [10.0, 5.0, 10.0]),
        ("inverted_z", [0.0, 0.0, 10.0], [10.0, 10.0, 5.0]),
        ("zero_x", [5.0, 0.0, 0.0], [5.0, 10.0, 10.0]),
        ("zero_y", [0.0, 5.0, 0.0], [10.0, 5.0, 10.0]),
        ("zero_z", [0.0, 0.0, 5.0], [10.0, 10.0, 5.0]),
    ] {
        assert!(
            matches!(
                ClampBox::new(label, min, max),
                Err(CamError::InvalidInput { .. })
            ),
            "expected InvalidInput for degenerate box `{label}`"
        );
        let raw_box = ClampBox {
            name: label.into(),
            min,
            max,
        };
        let fs = FixtureSet {
            clamps: vec![],
            vise_jaws: vec![raw_box],
        };
        assert!(matches!(
            check_toolpath_fixture_clearance(&tp_ok, &holder, &fs, &opts),
            Err(CamError::InvalidInput { .. })
        ));
    }

    // --- 3. ClearanceOptions errors ---
    for non_finite_opts in [
        ClearanceOptions {
            min_clearance_mm: f64::NAN,
            ..opts.clone()
        },
        ClearanceOptions {
            arc_tolerance_mm: f64::INFINITY,
            ..opts.clone()
        },
    ] {
        assert!(matches!(
            check_toolpath_fixture_clearance(&tp_ok, &holder, &FixtureSet::new(), &non_finite_opts),
            Err(CamError::NonFinite { .. })
        ));
    }
    for invalid_opts in [
        ClearanceOptions {
            min_clearance_mm: -0.1,
            ..opts.clone()
        },
        ClearanceOptions {
            arc_tolerance_mm: 0.0,
            ..opts.clone()
        },
        ClearanceOptions {
            arc_tolerance_mm: -0.05,
            ..opts.clone()
        },
        ClearanceOptions {
            max_samples: 0,
            ..opts.clone()
        },
    ] {
        assert!(matches!(
            check_toolpath_fixture_clearance(&tp_ok, &holder, &FixtureSet::new(), &invalid_opts),
            Err(CamError::InvalidInput { .. })
        ));
    }

    // --- 4. Non-finite coordinates in Toolpath moves ---
    for bad_move in [
        ToolMove::Rapid {
            x: f64::NAN,
            y: 0.0,
            z: 10.0,
        },
        ToolMove::Linear {
            x: 10.0,
            y: f64::INFINITY,
            z: 10.0,
            feed: 500.0,
        },
        ToolMove::ArcCw {
            x: 10.0,
            y: 0.0,
            z: 10.0,
            i: f64::NAN,
            j: 0.0,
            feed: 500.0,
        },
        ToolMove::DrillPeck {
            x: 10.0,
            y: 10.0,
            z: -5.0,
            retract_z: f64::INFINITY,
            peck_q: 2.0,
            retract_mode: DrillRetractMode::InitialLevel,
            feed: 200.0,
        },
    ] {
        let tp_bad = manual_toolpath(
            stock.clone(),
            tool.clone(),
            15.0,
            vec![
                ToolMove::SpindleOn { rpm: 10_000 },
                ToolMove::Rapid {
                    x: 0.0,
                    y: 0.0,
                    z: 10.0,
                },
                bad_move,
                ToolMove::SpindleOff,
                ToolMove::ProgramEnd,
            ],
        );
        assert!(matches!(
            check_toolpath_fixture_clearance(&tp_bad, &holder, &FixtureSet::new(), &opts),
            Err(CamError::NonFinite { .. })
        ));
    }

    // --- 5. Fixture count limit (> 256 boxes) ---
    let make_box = |idx: usize| {
        let x0 = 200.0 + (idx as f64) * 2.0;
        ClampBox::new(format!("b_{idx}"), [x0, 200.0, 0.0], [x0 + 1.0, 201.0, 1.0]).unwrap()
    };
    let mut fs_256 = FixtureSet::new();
    for idx in 0..200 {
        fs_256.clamps.push(make_box(idx));
    }
    for idx in 200..MAX_FIXTURE_BOXES {
        fs_256.vise_jaws.push(make_box(idx));
    }
    assert_eq!(fs_256.total_box_count(), MAX_FIXTURE_BOXES);
    assert!(check_toolpath_fixture_clearance(&tp_ok, &holder, &fs_256, &opts).is_ok());

    let mut fs_257 = fs_256;
    fs_257.vise_jaws.push(make_box(MAX_FIXTURE_BOXES));
    assert_eq!(fs_257.total_box_count(), MAX_FIXTURE_BOXES + 1);
    assert!(matches!(
        check_toolpath_fixture_clearance(&tp_ok, &holder, &fs_257, &opts),
        Err(CamError::ResourceLimit { .. })
    ));

    // --- 6. max_samples exhaustion (linear, arc, and peck drill) ---
    let tp_many_linear = manual_toolpath(
        stock.clone(),
        tool.clone(),
        15.0,
        vec![
            ToolMove::SpindleOn { rpm: 10_000 },
            ToolMove::Rapid {
                x: 10.0,
                y: 10.0,
                z: 15.0,
            },
            ToolMove::Linear {
                x: 20.0,
                y: 10.0,
                z: 15.0,
                feed: 500.0,
            },
            ToolMove::Linear {
                x: 30.0,
                y: 10.0,
                z: 15.0,
                feed: 500.0,
            },
            ToolMove::Linear {
                x: 40.0,
                y: 10.0,
                z: 15.0,
                feed: 500.0,
            },
            ToolMove::SpindleOff,
            ToolMove::ProgramEnd,
        ],
    );
    let tight_linear_opts = ClearanceOptions {
        min_clearance_mm: 0.0,
        arc_tolerance_mm: 0.05,
        max_samples: 3, // 4 swept segments needed -> fails
    };
    assert!(matches!(
        check_toolpath_fixture_clearance(
            &tp_many_linear,
            &holder,
            &FixtureSet::new(),
            &tight_linear_opts
        ),
        Err(CamError::ResourceLimit { .. })
    ));

    // Arc linearization exceeding max_samples
    let tp_arc = manual_toolpath(
        stock.clone(),
        tool.clone(),
        15.0,
        vec![
            ToolMove::SpindleOn { rpm: 10_000 },
            ToolMove::Rapid {
                x: 100.0,
                y: 0.0,
                z: 15.0,
            },
            ToolMove::ArcCcw {
                x: 100.0,
                y: 0.0,
                z: 15.0,
                i: -100.0,
                j: 0.0,
                feed: 500.0,
            },
            ToolMove::SpindleOff,
            ToolMove::ProgramEnd,
        ],
    );
    let tight_arc_opts = ClearanceOptions {
        min_clearance_mm: 0.0,
        arc_tolerance_mm: 0.001, // R=100, tol=0.001 -> ~703 segments
        max_samples: 50,
    };
    assert!(matches!(
        check_toolpath_fixture_clearance(&tp_arc, &holder, &FixtureSet::new(), &tight_arc_opts),
        Err(CamError::ResourceLimit { .. })
    ));

    // Peck-drill sub-moves exceeding max_samples
    let tp_peck = manual_toolpath(
        stock.clone(),
        tool.clone(),
        15.0,
        vec![
            ToolMove::SpindleOn { rpm: 10_000 },
            ToolMove::Rapid {
                x: 20.0,
                y: 20.0,
                z: 15.0,
            },
            ToolMove::DrillPeck {
                x: 20.0,
                y: 20.0,
                z: -18.0,
                retract_z: 2.0,
                peck_q: 1.0, // 20 pecks -> ~60 sub-moves
                retract_mode: DrillRetractMode::InitialLevel,
                feed: 200.0,
            },
            ToolMove::CycleCancel,
            ToolMove::SpindleOff,
            ToolMove::ProgramEnd,
        ],
    );
    let tight_peck_opts = ClearanceOptions {
        min_clearance_mm: 0.0,
        arc_tolerance_mm: 0.05,
        max_samples: 10,
    };
    assert!(matches!(
        check_toolpath_fixture_clearance(&tp_peck, &holder, &FixtureSet::new(), &tight_peck_opts),
        Err(CamError::ResourceLimit { .. })
    ));

    // Empty moves and non-metric G-code rejected with InvalidInput
    let tp_empty = manual_toolpath(stock.clone(), tool.clone(), 15.0, vec![]);
    assert!(matches!(
        check_toolpath_fixture_clearance(&tp_empty, &holder, &FixtureSet::new(), &opts),
        Err(CamError::InvalidInput { .. })
    ));
    let non_metric_prog = ParsedGcodeProgram {
        metric_mm: false,
        absolute_mode: true,
        has_program_end: true,
        spindle_rpm: Some(10_000),
        moves: tp_ok.moves.clone(),
        line_count: 5,
    };
    assert!(matches!(
        check_gcode_fixture_clearance(
            &non_metric_prog,
            &tool,
            &holder,
            &FixtureSet::new(),
            &stock,
            &opts
        ),
        Err(CamError::InvalidInput { .. })
    ));
}

#[test]
fn end_to_end_toolpath_and_gcode_checks_agree_on_clear_and_colliding_programs() {
    let stock = StockSpec::new(0.0, 120.0, 0.0, 90.0, 0.0, -20.0).unwrap();
    let tool = ToolSpec::new(1, 6.0, 20.0).unwrap();
    let holder = HolderSpec::new(6.0, 35.0, 24.0, 40.0).unwrap();
    let params = default_params(); // safe_z_mm = 15.0
    let opts = ClearanceOptions {
        min_clearance_mm: 0.0,
        arc_tolerance_mm: 0.02,
        max_samples: 65_536,
    };

    let ops = vec![
        Operation::Pocket2D {
            boundary: Polygon2D::rect(35.0, 25.0, 85.0, 65.0).unwrap(),
            islands: vec![],
            strategy: PocketStrategy::OffsetContour,
            z_top: 0.0,
            z_bottom: -6.0,
        },
        Operation::Contour2D {
            profile: Polygon2D::rect(20.0, 15.0, 100.0, 75.0).unwrap(),
            side: ContourSide::Outer,
            z_top: 0.0,
            z_bottom: -6.0,
        },
        Operation::Drill {
            holes: vec![
                DrillHole::with_diameter(30.0, 45.0, 6.0),
                DrillHole::with_diameter(90.0, 45.0, 6.0),
            ],
            cycle: DrillCycle::Peck { peck_depth_mm: 3.0 },
            z_top: 0.0,
            z_bottom: -9.0,
            retract_z: 3.0,
        },
    ];

    let tp = generate_toolpath(&stock, &tool, &params, &ops).unwrap();
    let nc = export_gcode_rs274(&tp).unwrap();
    let parsed = parse_gcode_rs274(&nc).unwrap();

    // 1. Clear fixture setup: vise jaws outside stock in Y (clear of contour + holder radius),
    //    and a low toe clamp near x=[112..120], y=[82..90], z=[0..6] well outside tool moves.
    let mut clear_fixtures = FixtureSet::new();
    clear_fixtures
        .vise_jaws
        .push(ClampBox::new("jaw_south", [0.0, -30.0, -20.0], [120.0, -10.0, 10.0]).unwrap());
    clear_fixtures
        .vise_jaws
        .push(ClampBox::new("jaw_north", [0.0, 100.0, -20.0], [120.0, 120.0, 10.0]).unwrap());
    clear_fixtures
        .clamps
        .push(ClampBox::new("corner_toe", [112.0, 82.0, 0.0], [120.0, 90.0, 6.0]).unwrap());

    let rep_tp_clear =
        check_toolpath_fixture_clearance(&tp, &holder, &clear_fixtures, &opts).unwrap();
    let rep_gc_clear =
        check_gcode_fixture_clearance(&parsed, &tool, &holder, &clear_fixtures, &stock, &opts)
            .unwrap();

    assert!(
        rep_tp_clear.violations.is_empty(),
        "expected clear toolpath, got {:?}",
        rep_tp_clear.violations
    );
    assert!(
        rep_gc_clear.violations.is_empty(),
        "expected clear gcode, got {:?}",
        rep_gc_clear.violations
    );
    enforce_fixture_clearance(&rep_tp_clear).unwrap();
    enforce_fixture_clearance(&rep_gc_clear).unwrap();
    assert!(
        rep_tp_clear.min_clearance_mm > 0.0,
        "expected positive clearance, got {}",
        rep_tp_clear.min_clearance_mm
    );
    // Export formats coordinates to 5 decimal places (<= 5e-6 mm quantization).
    assert!(
        (rep_tp_clear.min_clearance_mm - rep_gc_clear.min_clearance_mm).abs() < 1e-4,
        "toolpath min_clearance={} vs gcode min_clearance={}",
        rep_tp_clear.min_clearance_mm,
        rep_gc_clear.min_clearance_mm
    );

    // 2. Colliding fixture setup: add a clamp right across the contour & drill transit path.
    let mut colliding_fixtures = clear_fixtures;
    colliding_fixtures
        .clamps
        .push(ClampBox::new("blocking_clamp", [55.0, 68.0, 0.0], [70.0, 82.0, 18.0]).unwrap());

    let rep_tp_hit =
        check_toolpath_fixture_clearance(&tp, &holder, &colliding_fixtures, &opts).unwrap();
    let rep_gc_hit =
        check_gcode_fixture_clearance(&parsed, &tool, &holder, &colliding_fixtures, &stock, &opts)
            .unwrap();

    assert!(!rep_tp_hit.violations.is_empty());
    assert_eq!(rep_tp_hit.violations.len(), rep_gc_hit.violations.len());
    assert!(
        (rep_tp_hit.min_clearance_mm - rep_gc_hit.min_clearance_mm).abs() < 1e-4,
        "toolpath min_clearance={} vs gcode min_clearance={}",
        rep_tp_hit.min_clearance_mm,
        rep_gc_hit.min_clearance_mm
    );
    for (vt, vg) in rep_tp_hit
        .violations
        .iter()
        .zip(rep_gc_hit.violations.iter())
    {
        assert_eq!(vt.move_index, vg.move_index);
        assert_eq!(vt.body, vg.body);
        assert_eq!(vt.fixture, vg.fixture);
        assert_eq!(vt.kind, vg.kind);
        assert!(
            (vt.penetration_mm - vg.penetration_mm).abs() < 1e-4,
            "penetration mismatch on move {}: toolpath={} vs gcode={}",
            vt.move_index,
            vt.penetration_mm,
            vg.penetration_mm
        );
    }
    assert!(matches!(
        enforce_fixture_clearance(&rep_tp_hit),
        Err(CamError::VerificationFailed { .. })
    ));
    assert!(matches!(
        enforce_fixture_clearance(&rep_gc_hit),
        Err(CamError::VerificationFailed { .. })
    ));
}

#[test]
fn shank_only_and_vise_jaw_collisions_isolated_accurately() {
    let stock = StockSpec::new(0.0, 100.0, 0.0, 100.0, -30.0, -50.0).unwrap();
    // Narrow cutter (d=4 -> r=2, flute=8), wider shank (d=10 -> r=5, z in [8..25]),
    // holder (d=24 -> r=12, z in [25..65]).
    let tool = ToolSpec::new(1, 4.0, 8.0).unwrap();
    let holder = HolderSpec::new(10.0, 25.0, 24.0, 40.0).unwrap();
    let opts = ClearanceOptions::default();

    // Place a vise jaw strictly inside the shank Z band [12..22] at x=[24..34], y=[10..50].
    // Tool moves along x = 20.0 at tip_z = 0.0:
    //   Cutter z=[0..8], r=2 -> misses jaw in BOTH XY (gap 2) and Z (gap 4).
    //   Shank  z=[8..25], r=5 -> overlaps jaw in Z [12..22] (Z margin >= 3), reaches x=25 -> penetrates 1.0 mm!
    //   Holder z=[25..65], r=12 -> misses jaw in Z (gap 3).
    let mut fixtures = FixtureSet::new();
    fixtures
        .vise_jaws
        .push(ClampBox::new("step_jaw_east", [24.0, 10.0, 12.0], [34.0, 50.0, 22.0]).unwrap());

    let tp = manual_toolpath(
        stock.clone(),
        tool.clone(),
        30.0,
        vec![
            ToolMove::SpindleOn { rpm: 12_000 },
            ToolMove::Rapid {
                x: 20.0,
                y: 0.0,
                z: 0.0,
            },
            ToolMove::Linear {
                x: 20.0,
                y: 60.0,
                z: 0.0,
                feed: 400.0,
            },
            ToolMove::SpindleOff,
            ToolMove::ProgramEnd,
        ],
    );

    let rep = check_toolpath_fixture_clearance(&tp, &holder, &fixtures, &opts).unwrap();
    assert_eq!(rep.violations.len(), 1, "violations: {:?}", rep.violations);
    let v = &rep.violations[0];
    assert_eq!(v.move_index, 2);
    assert_eq!(v.body, ToolBody::Shank);
    assert_eq!(v.fixture, "step_jaw_east");
    assert_eq!(v.kind, FixtureMoveKind::Feed);
    assert!(
        (v.penetration_mm - 1.0).abs() < 1e-9,
        "expected exact 1.0 mm shank penetration, got {:.12}",
        v.penetration_mm
    );

    // Zero-length shank (gauge_length_mm == flute_length_mm) is valid and omitted:
    // Moving the jaw into [8..22] where holder starts at z=8 would hit Holder, not Shank;
    // with flute=8, gauge=8, holder z=[8..48], shank is never reported.
    let no_shank_holder = HolderSpec::new(10.0, 8.0, 10.0, 40.0).unwrap();
    let rep_no_shank =
        check_toolpath_fixture_clearance(&tp, &no_shank_holder, &fixtures, &opts).unwrap();
    assert_eq!(rep_no_shank.violations.len(), 1);
    assert_eq!(rep_no_shank.violations[0].body, ToolBody::Holder);
    assert!((rep_no_shank.violations[0].penetration_mm - 1.0).abs() < 1e-9);
}

#[test]
fn min_clearance_threshold_enforced_without_physical_penetration() {
    let stock = StockSpec::new(0.0, 100.0, 0.0, 100.0, -30.0, -50.0).unwrap();
    let tool = ToolSpec::new(1, 6.0, 15.0).unwrap(); // r = 3.0
    let holder = HolderSpec::new(6.0, 35.0, 20.0, 30.0).unwrap();

    // Clamp at x=[20..30], y=[10..30], z=[0..10].
    // Path along x = 15.5, z = 5.0 -> physical signed clearance = 20.0 - (15.5 + 3.0) = +1.5 mm.
    let mut fixtures = FixtureSet::new();
    fixtures
        .clamps
        .push(ClampBox::new("margin_clamp", [20.0, 10.0, 0.0], [30.0, 30.0, 10.0]).unwrap());

    let tp = manual_toolpath(
        stock,
        tool,
        20.0,
        vec![
            ToolMove::SpindleOn { rpm: 10_000 },
            ToolMove::Rapid {
                x: 15.5,
                y: 0.0,
                z: 5.0,
            },
            ToolMove::Linear {
                x: 15.5,
                y: 40.0,
                z: 5.0,
                feed: 500.0,
            },
            ToolMove::SpindleOff,
            ToolMove::ProgramEnd,
        ],
    );

    // Threshold 1.0 mm (< 1.5 mm) -> PASS
    let rep_pass = check_toolpath_fixture_clearance(
        &tp,
        &holder,
        &fixtures,
        &ClearanceOptions {
            min_clearance_mm: 1.0,
            ..ClearanceOptions::default()
        },
    )
    .unwrap();
    assert!(rep_pass.violations.is_empty());
    assert!((rep_pass.min_clearance_mm - 1.5).abs() < 1e-9);
    enforce_fixture_clearance(&rep_pass).unwrap();

    // Exact boundary threshold 1.5 mm == 1.5 mm -> PASS
    let rep_exact = check_toolpath_fixture_clearance(
        &tp,
        &holder,
        &fixtures,
        &ClearanceOptions {
            min_clearance_mm: 1.5,
            ..ClearanceOptions::default()
        },
    )
    .unwrap();
    assert!(rep_exact.violations.is_empty());
    assert!((rep_exact.min_clearance_mm - 1.5).abs() < 1e-9);

    // Threshold 2.0 mm (> 1.5 mm) -> VIOLATION with penetration = 2.0 - 1.5 = 0.5 mm
    let rep_fail = check_toolpath_fixture_clearance(
        &tp,
        &holder,
        &fixtures,
        &ClearanceOptions {
            min_clearance_mm: 2.0,
            ..ClearanceOptions::default()
        },
    )
    .unwrap();
    assert_eq!(rep_fail.violations.len(), 1);
    let v = &rep_fail.violations[0];
    assert_eq!(v.move_index, 2);
    assert_eq!(v.body, ToolBody::Cutter);
    assert_eq!(v.fixture, "margin_clamp");
    assert_eq!(v.kind, FixtureMoveKind::Feed);
    assert!(
        (v.penetration_mm - 0.5).abs() < 1e-9,
        "expected 0.5 mm clearance-zone intrusion, got {:.12}",
        v.penetration_mm
    );
    assert!((rep_fail.min_clearance_mm - 1.5).abs() < 1e-9);
    assert!(matches!(
        enforce_fixture_clearance(&rep_fail),
        Err(CamError::VerificationFailed { .. })
    ));
}

#[test]
fn sloped_3d_ramp_move_exact_clearance_and_mid_ramp_collision() {
    let stock = StockSpec::new(0.0, 100.0, -20.0, 20.0, -30.0, -50.0).unwrap();
    let tool = ToolSpec::new(1, 4.0, 10.0).unwrap(); // r = 2.0, flute = 10.0
    let holder = HolderSpec::new(4.0, 35.0, 16.0, 30.0).unwrap();
    let opts = ClearanceOptions::default();

    // 45-degree upward ramp: p0 = (0, 0, 0) -> p1 = (20, 0, 20), so x(t) = 20t, z(t) = 20t.
    let tp = manual_toolpath(
        stock,
        tool,
        25.0,
        vec![
            ToolMove::SpindleOn { rpm: 10_000 },
            ToolMove::Rapid {
                x: 0.0,
                y: 0.0,
                z: 0.0,
            },
            ToolMove::Linear {
                x: 20.0,
                y: 0.0,
                z: 20.0,
                feed: 400.0,
            },
            ToolMove::SpindleOff,
            ToolMove::ProgramEnd,
        ],
    );

    // 1. Clear 3D ramp over clamp [16..26, -5..5, 0..10]:
    //    Note that the ramp's XY projection [0..20] overlaps [16..26] AND its Z projection [0..20]
    //    overlaps [0..10], so a naive Z-decoupled check would falsely report a collision!
    //    Exact 3D analysis:
    //      s_xy(t) = 16 - 20t - 2 = 14 - 20t;  s_z(t) = 20t - 10.
    //      On t in [0.5, 0.7], s_xy + s_z = 4.0 > 0, minimized at t = 0.6 where s_xy = s_z = 2.0
    //      -> exact 3D Euclidean clearance = sqrt(2^2 + 2^2) = 2 * sqrt(2) mm.
    let mut clear_fixtures = FixtureSet::new();
    clear_fixtures
        .clamps
        .push(ClampBox::new("ramp_clear_clamp", [16.0, -5.0, 0.0], [26.0, 5.0, 10.0]).unwrap());
    let rep_clear = check_toolpath_fixture_clearance(&tp, &holder, &clear_fixtures, &opts).unwrap();
    assert!(
        rep_clear.violations.is_empty(),
        "3D ramp clears clamp diagonally; unexpected violations: {:?}",
        rep_clear.violations
    );
    let expected_clear = 2.0 * std::f64::consts::SQRT_2;
    assert!(
        (rep_clear.min_clearance_mm - expected_clear).abs() < 1e-9,
        "expected exact 2*sqrt(2)={expected_clear:.12}, got {:.12}",
        rep_clear.min_clearance_mm
    );

    // 2. Colliding 3D ramp: raise clamp top to z = 16.0 -> [16..26, -5..5, 0..16].
    //    s_xy(t) = 14 - 20t; s_z(t) = 20t - 16.
    //    Minimizing max(s_xy, s_z) gives 14 - 20t = 20t - 16 -> t = 0.75 (x=15, z=15),
    //    where s_xy = s_z = -1.0 -> exact penetration = 1.0 mm.
    let mut hit_fixtures = FixtureSet::new();
    hit_fixtures
        .clamps
        .push(ClampBox::new("ramp_hit_clamp", [16.0, -5.0, 0.0], [26.0, 5.0, 16.0]).unwrap());
    let rep_hit = check_toolpath_fixture_clearance(&tp, &holder, &hit_fixtures, &opts).unwrap();
    assert_eq!(
        rep_hit.violations.len(),
        1,
        "violations: {:?}",
        rep_hit.violations
    );
    let v = &rep_hit.violations[0];
    assert_eq!(v.move_index, 2);
    assert_eq!(v.body, ToolBody::Cutter);
    assert_eq!(v.fixture, "ramp_hit_clamp");
    assert_eq!(v.kind, FixtureMoveKind::Feed);
    assert!(
        (v.penetration_mm - 1.0).abs() < 1e-9,
        "expected exact 1.0 mm 3D ramp penetration, got {:.12}",
        v.penetration_mm
    );
    assert!((rep_hit.min_clearance_mm - (-1.0)).abs() < 1e-9);
}
