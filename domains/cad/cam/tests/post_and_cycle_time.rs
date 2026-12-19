use std::f64::consts::{FRAC_PI_2, PI, TAU};

use cam::{
    BackplotConfig, CamError, ContourSide, CuttingParams, CycleTimeOptions, DrillCycle, DrillHole,
    DrillRetractMode, MAX_POST_MOVES, Operation, PocketStrategy, Polygon2D, PostDialect,
    PostOptions, StockSpec, ToolMove, ToolSpec, Toolpath, WorkOffset, estimate_gcode_cycle_time,
    estimate_toolpath_cycle_time, generate_toolpath, parse_gcode_rs274, post_process_toolpath,
    simulate_and_verify_gcode,
};

fn std_stock() -> StockSpec {
    StockSpec::new(0.0, 120.0, 0.0, 90.0, 0.0, -20.0).unwrap()
}

fn std_tool() -> ToolSpec {
    ToolSpec::new(1, 6.0, 25.0).unwrap()
}

fn std_params() -> CuttingParams {
    CuttingParams {
        stepover_mm: 2.5,
        stepdown_mm: 2.0,
        safe_z_mm: 5.0,
        feed_xy_mm_min: 600.0,
        feed_z_mm_min: 200.0,
        spindle_rpm: 12000,
        lead_in_radius_mm: 1.0,
    }
}

fn minimal_toolpath(moves: Vec<ToolMove>) -> Toolpath {
    Toolpath {
        tool: std_tool(),
        stock: std_stock(),
        safe_z_mm: 5.0,
        operations: Vec::new(),
        moves,
    }
}

fn simple_linear_toolpath() -> Toolpath {
    minimal_toolpath(vec![
        ToolMove::SpindleOn { rpm: 10000 },
        ToolMove::Rapid {
            x: 0.0,
            y: 0.0,
            z: 5.0,
        },
        ToolMove::Linear {
            x: 20.0,
            y: 0.0,
            z: -2.0,
            feed: 500.0,
        },
        ToolMove::SpindleOff,
        ToolMove::ProgramEnd,
    ])
}

fn collect_code_tokens(gcode: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    for line in gcode.lines() {
        let mut in_paren = false;
        let mut stripped = String::new();
        for ch in line.chars() {
            if in_paren {
                if ch == ')' {
                    in_paren = false;
                    stripped.push(' ');
                }
            } else if ch == '(' {
                in_paren = true;
            } else if ch == ';' {
                break;
            } else {
                stripped.push(ch);
            }
        }
        for tok in stripped.split_whitespace() {
            tokens.push(tok.to_ascii_uppercase());
        }
    }
    tokens
}

fn assert_approx(actual: f64, expected: f64, tol: f64, label: &str) {
    assert!(
        (actual - expected).abs() <= tol,
        "{label}: expected {expected:.6}, got {actual:.6} (diff {:.6} > tol {tol:.6})",
        (actual - expected).abs()
    );
}

#[test]
fn grbl_contour_pocket_g81_g83_passes_parser_and_backplot_without_forbidden_words() {
    let stock = StockSpec::new(0.0, 120.0, 0.0, 90.0, 2.0, -20.0).unwrap();
    let tool = std_tool();
    let params = CuttingParams {
        safe_z_mm: 7.0,
        ..std_params()
    };
    let cfg = BackplotConfig::default();

    let ops = vec![
        Operation::Pocket2D {
            boundary: Polygon2D::rect(40.0, 25.0, 80.0, 65.0).unwrap(),
            islands: vec![Polygon2D::rect(55.0, 40.0, 65.0, 50.0).unwrap()],
            strategy: PocketStrategy::OffsetContour,
            z_top: 2.0,
            z_bottom: -2.0,
        },
        Operation::Drill {
            holes: vec![
                DrillHole::with_diameter(20.0, 20.0, 6.0),
                DrillHole::with_diameter(100.0, 20.0, 6.0),
            ],
            cycle: DrillCycle::Standard,
            z_top: 2.0,
            z_bottom: -6.0,
            retract_z: 4.0,
        },
        Operation::Drill {
            holes: vec![
                DrillHole::with_diameter(100.0, 70.0, 6.0),
                DrillHole::with_diameter(20.0, 70.0, 6.0),
            ],
            cycle: DrillCycle::Peck { peck_depth_mm: 3.0 },
            z_top: 2.0,
            z_bottom: -10.0,
            retract_z: 4.0,
        },
        Operation::Contour2D {
            profile: Polygon2D::rect(12.0, 12.0, 108.0, 78.0).unwrap(),
            side: ContourSide::Outer,
            z_top: 2.0,
            z_bottom: -4.0,
        },
    ];

    let tp = generate_toolpath(&stock, &tool, &params, &ops).unwrap();
    let nc = post_process_toolpath(&tp, &PostOptions::for_dialect(PostDialect::Grbl)).unwrap();

    let tokens = collect_code_tokens(&nc);
    for forbidden in [
        "%", "G81", "G83", "G80", "M06", "M6", "G43", "G49", "M08", "M8", "M09", "M9", "G54",
        "G55", "G56", "G57", "G58", "G59", "G64",
    ] {
        assert!(
            !tokens.iter().any(|t| t == forbidden),
            "Grbl output must not contain token `{forbidden}`:\n{nc}"
        );
    }

    let parsed = parse_gcode_rs274(&nc).unwrap();
    assert!(parsed.metric_mm);
    assert!(parsed.absolute_mode);
    assert!(parsed.has_program_end);
    assert_eq!(parsed.spindle_rpm, Some(12000));
    assert!(
        !parsed.moves.iter().any(|m| matches!(
            m,
            ToolMove::DrillStandard { .. } | ToolMove::DrillPeck { .. } | ToolMove::CycleCancel
        )),
        "Grbl output must expand all canned cycles into G00/G01"
    );

    let report = simulate_and_verify_gcode(&nc, &stock, &tool, &ops, &cfg).unwrap();
    assert_eq!(report.gouge_count, 0);
    assert_eq!(report.rapid_crash_count, 0);
    assert_approx(report.max_cut_depth_mm, 12.0, cfg.gouge_tol_mm, "max depth");

    // Setting program_number on Grbl emits a comment `(O0042)` instead of bare `O0042`.
    let mut grbl_num = PostOptions::for_dialect(PostDialect::Grbl);
    grbl_num.program_number = Some(42);
    let nc_num = post_process_toolpath(&tp, &grbl_num).unwrap();
    assert!(nc_num.contains("(O0042)"), "expected (O0042) in:\n{nc_num}");
    assert!(!collect_code_tokens(&nc_num).iter().any(|t| t == "O0042"));
    parse_gcode_rs274(&nc_num).unwrap();
}

#[test]
fn arc_linearization_respects_chord_tolerance_helix_z_full_circle_and_segment_cap() {
    let tol = 0.01_f64;

    // 1. Quarter CW, 270-deg CCW, full 360-deg CCW, and helical CCW arc.
    let tp = minimal_toolpath(vec![
        ToolMove::SpindleOn { rpm: 10000 },
        ToolMove::Rapid {
            x: 10.0,
            y: 0.0,
            z: 5.0,
        },
        ToolMove::Linear {
            x: 10.0,
            y: 0.0,
            z: -1.0,
            feed: 200.0,
        },
        // Quarter CW: center (0, 0), r = 10, (10, 0) -> (0, -10)
        ToolMove::ArcCw {
            x: 0.0,
            y: -10.0,
            z: -1.0,
            i: -10.0,
            j: 0.0,
            feed: 400.0,
        },
        // 270-deg CCW: center (0, 0), r = 10, (0, -10) -> (-10, 0)
        ToolMove::ArcCcw {
            x: -10.0,
            y: 0.0,
            z: -1.0,
            i: 0.0,
            j: 10.0,
            feed: 400.0,
        },
        // Full 360-deg CCW circle: center (0, 0), r = 10, (-10, 0) -> (-10, 0)
        ToolMove::ArcCcw {
            x: -10.0,
            y: 0.0,
            z: -1.0,
            i: 10.0,
            j: 0.0,
            feed: 400.0,
        },
        // Helical CCW 180-deg: center (0, 0), r = 10, (-10, 0, -1) -> (10, 0, -5)
        ToolMove::ArcCcw {
            x: 10.0,
            y: 0.0,
            z: -5.0,
            i: 10.0,
            j: 0.0,
            feed: 300.0,
        },
        ToolMove::SpindleOff,
        ToolMove::ProgramEnd,
    ]);

    let mut opts = PostOptions::for_dialect(PostDialect::Grbl);
    opts.linearize_arcs_tol_mm = Some(tol);
    let nc = post_process_toolpath(&tp, &opts).unwrap();

    let tokens = collect_code_tokens(&nc);
    for forbidden in ["G02", "G2", "G03", "G3"] {
        assert!(
            !tokens.iter().any(|t| t == forbidden),
            "linearized output must not contain {forbidden}:\n{nc}"
        );
    }

    let parsed = parse_gcode_rs274(&nc).unwrap();
    assert!(
        !parsed
            .moves
            .iter()
            .any(|m| matches!(m, ToolMove::ArcCw { .. } | ToolMove::ArcCcw { .. }))
    );

    let lin_moves: Vec<(f64, f64, f64, f64)> = parsed
        .moves
        .iter()
        .filter_map(|m| match *m {
            ToolMove::Linear { x, y, z, feed } => Some((x, y, z, feed)),
            _ => None,
        })
        .collect();

    // First linear move is the plunge to (10, 0, -1).
    let expected_segs = |r: f64, sweep: f64| -> usize {
        let dphi = 2.0 * (1.0 - tol / r).clamp(-1.0, 1.0).acos();
        (sweep / dphi).ceil() as usize
    };
    let n_qtr = expected_segs(10.0, FRAC_PI_2);
    let n_270 = expected_segs(10.0, 1.5 * PI);
    let n_full = expected_segs(10.0, TAU);
    let n_helix = expected_segs(10.0, PI);
    assert_eq!(lin_moves.len(), 1 + n_qtr + n_270 + n_full + n_helix);

    // Every linearized point lies on r = 10, and every chord sagitta <= tol.
    let mut prev = (lin_moves[0].0, lin_moves[0].1, lin_moves[0].2);
    let mut max_chord_err = 0.0_f64;
    for &(x, y, z, _) in &lin_moves[1..] {
        let r = x.hypot(y);
        assert_approx(r, 10.0, 1e-4, "linearized vertex radius");
        let mx = 0.5 * (prev.0 + x);
        let my = 0.5 * (prev.1 + y);
        let err = (10.0 - mx.hypot(my)).abs();
        if err > max_chord_err {
            max_chord_err = err;
        }
        prev = (x, y, z);
    }
    assert!(
        max_chord_err <= tol + 1e-4,
        "max chord error {max_chord_err:.6} exceeded tol {tol:.6}"
    );
    assert!(
        max_chord_err > 0.0,
        "expected non-zero chord error on curved segments"
    );

    // Check full-circle arc closes back at (-10, 0).
    let full_end = lin_moves[n_qtr + n_270 + n_full];
    assert_approx(full_end.0, -10.0, 1e-5, "full circle end x");
    assert_approx(full_end.1, 0.0, 1e-5, "full circle end y");

    // Check helical arc Z interpolation matches angular progress monotonically.
    let helix_start_idx = 1 + n_qtr + n_270 + n_full;
    let helix_slice = &lin_moves[helix_start_idx..];
    assert_eq!(helix_slice.len(), n_helix);
    let mut prev_z = -1.0_f64;
    for (k, &(x, y, z, feed)) in helix_slice.iter().enumerate() {
        assert_approx(feed, 300.0, 1e-3, "helix feed");
        let t = (k + 1) as f64 / n_helix as f64;
        let expected_z = -1.0 + t * (-5.0 - (-1.0));
        assert_approx(z, expected_z, 1e-4, "helix Z interpolation");
        assert!(z < prev_z, "helix Z must decrease monotonically");
        prev_z = z;
        // CCW from (-10, 0) goes through the -Y half-plane to (+10, 0).
        if k + 1 < n_helix {
            assert!(y < 0.0, "expected CCW helix lower half-plane y < 0, got {y}");
        }
        let expected_ang = PI + t * PI;
        assert_approx(x, 10.0 * expected_ang.cos(), 1e-4, "helix x");
        assert_approx(y, 10.0 * expected_ang.sin(), 1e-4, "helix y");
    }
    assert_approx(helix_slice.last().unwrap().0, 10.0, 1e-5, "helix end x");
    assert_approx(helix_slice.last().unwrap().1, 0.0, 1e-5, "helix end y");
    assert_approx(helix_slice.last().unwrap().2, -5.0, 1e-5, "helix end z");

    // 2. Large radius arc segment cap sanity: exact cap at 4096 segments per arc.
    let r_huge = 1_000_000.0_f64;
    let cap_tp = minimal_toolpath(vec![
        ToolMove::SpindleOn { rpm: 10000 },
        ToolMove::Rapid {
            x: r_huge,
            y: 0.0,
            z: 5.0,
        },
        ToolMove::Linear {
            x: r_huge,
            y: 0.0,
            z: -1.0,
            feed: 200.0,
        },
        ToolMove::ArcCcw {
            x: r_huge,
            y: 0.0,
            z: -1.0,
            i: -r_huge,
            j: 0.0,
            feed: 500.0,
        },
        ToolMove::SpindleOff,
        ToolMove::ProgramEnd,
    ]);
    let mut cap_opts = PostOptions::for_dialect(PostDialect::Grbl);
    cap_opts.linearize_arcs_tol_mm = Some(1e-6);
    let cap_nc = post_process_toolpath(&cap_tp, &cap_opts).unwrap();
    let cap_parsed = parse_gcode_rs274(&cap_nc).unwrap();
    let cap_lin = cap_parsed
        .moves
        .iter()
        .filter(|m| matches!(m, ToolMove::Linear { .. }))
        .count();
    // 1 plunge + 4096 capped arc segments
    assert_eq!(cap_lin, 1 + 4096);
}

#[test]
fn multi_dialect_headers_work_offsets_safe_retract_and_line_numbering() {
    let tp = minimal_toolpath(vec![
        ToolMove::SpindleOn { rpm: 12000 },
        ToolMove::Rapid {
            x: 10.0,
            y: 10.0,
            z: 5.0,
        },
        ToolMove::DrillStandard {
            x: 10.0,
            y: 10.0,
            z: -5.0,
            retract_z: 2.0,
            retract_mode: DrillRetractMode::InitialLevel,
            feed: 200.0,
        },
        ToolMove::DrillStandard {
            x: 20.0,
            y: 10.0,
            z: -5.0,
            retract_z: 2.0,
            retract_mode: DrillRetractMode::InitialLevel,
            feed: 200.0,
        },
        ToolMove::CycleCancel,
        ToolMove::SpindleOff,
        ToolMove::ProgramEnd,
    ]);

    // GenericRs274
    let generic =
        post_process_toolpath(&tp, &PostOptions::for_dialect(PostDialect::GenericRs274)).unwrap();
    assert!(generic.starts_with("%\n"));
    assert!(generic.trim_end().ends_with("%"));
    assert!(generic.contains("(BROADSWORD CAM RS-274)"));
    assert!(generic.contains("T1 M06"));
    assert!(generic.contains("G98 G81"));
    assert!(generic.contains("\nX20.00000 Y10.00000\n"));
    assert!(generic.contains("G80"));
    for absent in ["G54", "G43", "G49", "M08", "M09", "G64"] {
        assert!(
            !collect_code_tokens(&generic).iter().any(|t| t == absent),
            "GenericRs274 should not emit {absent}"
        );
    }

    // LinuxCnc with G64 P..., G54-G59, G43 H..., M08/M09, G49
    for (wcs, expected_code) in [
        (WorkOffset::G54, Some("G54")),
        (WorkOffset::G55, Some("G55")),
        (WorkOffset::G56, Some("G56")),
        (WorkOffset::G57, Some("G57")),
        (WorkOffset::G58, Some("G58")),
        (WorkOffset::G59, Some("G59")),
        (WorkOffset::None, None),
    ] {
        let mut opts = PostOptions::for_dialect(PostDialect::LinuxCnc);
        opts.work_offset = wcs;
        let nc = post_process_toolpath(&tp, &opts).unwrap();
        assert!(nc.starts_with("%\n") && nc.trim_end().ends_with("%"));
        assert!(nc.contains("G64 P0.0500"), "missing G64 P0.0500 in:\n{nc}");
        assert!(nc.contains("T1 M06"));
        assert!(nc.contains("G43 H1"));
        assert!(nc.contains("G49"));
        let idx_m03 = nc.find("M03 S12000").unwrap();
        let idx_m08 = nc.find("M08").unwrap();
        let idx_m09 = nc.find("M09").unwrap();
        let idx_m05 = nc.find("M05").unwrap();
        let idx_g49 = nc.find("G49").unwrap();
        let idx_m30 = nc.find("M30").unwrap();
        assert!(idx_m03 < idx_m08 && idx_m08 < idx_m09 && idx_m09 < idx_m05);
        assert!(idx_m05 < idx_g49 && idx_g49 < idx_m30);

        let toks = collect_code_tokens(&nc);
        if let Some(code) = expected_code {
            assert!(toks.iter().any(|t| t == code), "missing {code} in:\n{nc}");
        } else {
            for code in ["G54", "G55", "G56", "G57", "G58", "G59"] {
                assert!(!toks.iter().any(|t| t == code));
            }
        }
    }

    // Fanuc & Haas
    for (dialect, num, expected_o) in [
        (PostDialect::Fanuc, 1234, "O1234"),
        (PostDialect::Haas, 4321, "O4321"),
    ] {
        let default_nc = post_process_toolpath(&tp, &PostOptions::for_dialect(dialect)).unwrap();
        assert!(default_nc.starts_with("%\nO0001\n"));
        assert!(default_nc.trim_end().ends_with("%"));
        assert!(default_nc.contains("G54"));
        assert!(default_nc.contains("T1 M06"));
        assert!(default_nc.contains("G43 H1"));
        assert!(default_nc.contains("M08"));
        assert!(default_nc.contains("M09"));
        assert!(default_nc.contains("G49"));
        assert!(!default_nc.contains("G64"));

        let mut opts = PostOptions::for_dialect(dialect);
        opts.program_number = Some(num);
        opts.safe_retract_end_mm = Some(50.0);
        opts.line_numbers = true;
        opts.line_number_step = 10;
        let nc = post_process_toolpath(&tp, &opts).unwrap();
        assert!(nc.starts_with(&format!("%\n{expected_o}\n")));

        let idx_retract = nc.find("G00 Z50.00000").unwrap();
        assert!(idx_retract < nc.find("M09").unwrap());
        assert!(idx_retract < nc.find("M05").unwrap());
        assert!(idx_retract < nc.find("G49").unwrap());
        assert!(idx_retract < nc.find("M30").unwrap());

        let mut expected_n = 10u32;
        for line in nc.lines() {
            if line == "%" || line.starts_with('O') || line.starts_with('(') {
                assert!(
                    !line.starts_with('N'),
                    "header/footer line must not have N word: `{line}`"
                );
            } else {
                let prefix = format!("N{expected_n} ");
                assert!(
                    line.starts_with(&prefix),
                    "expected prefix `{prefix}` on line `{line}`"
                );
                expected_n += 10;
            }
        }
        assert!(expected_n > 100);
    }

    // safe_retract_end_mm emitted even when toolpath omits SpindleOff and ProgramEnd.
    let bare_tp = minimal_toolpath(vec![
        ToolMove::SpindleOn { rpm: 8000 },
        ToolMove::Rapid {
            x: 5.0,
            y: 5.0,
            z: 5.0,
        },
        ToolMove::Linear {
            x: 15.0,
            y: 5.0,
            z: -1.0,
            feed: 400.0,
        },
    ]);
    let mut bare_opts = PostOptions::for_dialect(PostDialect::GenericRs274);
    bare_opts.safe_retract_end_mm = Some(35.0);
    let bare_nc = post_process_toolpath(&bare_tp, &bare_opts).unwrap();
    let idx_r = bare_nc.find("G00 Z35.00000").unwrap();
    assert!(idx_r < bare_nc.find("M05").unwrap());
    assert!(bare_nc.find("M05").unwrap() < bare_nc.find("M30").unwrap());
}

#[test]
fn cycle_time_analytical_rapid_modes_cuts_arcs_and_overhead() {
    // 1. Diagonal XY-dominated rapid: (0,0,0) -> (300,400,50)
    let tp_diag = minimal_toolpath(vec![
        ToolMove::SpindleOn { rpm: 10000 },
        ToolMove::Rapid {
            x: 300.0,
            y: 400.0,
            z: 50.0,
        },
        ToolMove::SpindleOff,
        ToolMove::ProgramEnd,
    ]);
    let opts_per_axis = CycleTimeOptions {
        rapid_rate_xy_mm_min: 3000.0,
        rapid_rate_z_mm_min: 1500.0,
        per_axis_rapid: true,
        tool_change_seconds: 12.5,
        spindle_spinup_seconds: 3.5,
        peck_retract_clearance_mm: 0.5,
    };
    let rep_pa = estimate_toolpath_cycle_time(&tp_diag, &opts_per_axis).unwrap();
    let diag_dist = 300.0_f64.hypot(400.0).hypot(50.0);
    assert_approx(rep_pa.rapid_distance_mm, diag_dist, 1e-9, "rapid dist");
    assert_approx(rep_pa.total_distance_mm, diag_dist, 1e-9, "total dist");
    // max(300/3000, 400/3000, 50/1500) * 60 = 8.0 s
    assert_approx(rep_pa.rapid_time_s, 8.0, 1e-9, "per-axis rapid time");
    assert_approx(rep_pa.cut_time_s, 0.0, 1e-9, "cut time");
    assert_approx(rep_pa.overhead_time_s, 16.0, 1e-9, "overhead");
    assert_approx(rep_pa.total_time_s, 24.0, 1e-9, "total time");
    assert_eq!(rep_pa.rapid_move_count, 1);
    assert_eq!(rep_pa.cut_move_count, 0);
    assert_eq!(rep_pa.min_feed_mm_min, 0.0);
    assert_eq!(rep_pa.max_feed_mm_min, 0.0);

    let opts_combined = CycleTimeOptions {
        per_axis_rapid: false,
        ..opts_per_axis.clone()
    };
    let rep_comb = estimate_toolpath_cycle_time(&tp_diag, &opts_combined).unwrap();
    // max(hypot(300,400)/3000, 50/1500) * 60 = max(500/3000, 1/30) * 60 = 10.0 s
    assert_approx(rep_comb.rapid_time_s, 10.0, 1e-9, "combined rapid time");
    assert_approx(rep_comb.total_time_s, 26.0, 1e-9, "combined total time");

    // 2. Z-dominated rapid: (0,0,0) -> (10,10,150) => Z takes 150/1500 * 60 = 6.0 s.
    let tp_zdom = minimal_toolpath(vec![
        ToolMove::SpindleOn { rpm: 10000 },
        ToolMove::Rapid {
            x: 10.0,
            y: 10.0,
            z: 150.0,
        },
        ToolMove::ProgramEnd,
    ]);
    let rep_zdom = estimate_toolpath_cycle_time(&tp_zdom, &opts_per_axis).unwrap();
    assert_approx(rep_zdom.rapid_time_s, 6.0, 1e-9, "Z-dominated rapid time");

    // 3. Linear cut + plunge + helical arc + two SpindleOn moves.
    let tp_mix = minimal_toolpath(vec![
        ToolMove::SpindleOn { rpm: 10000 },
        ToolMove::Rapid {
            x: 10.0,
            y: 0.0,
            z: 5.0,
        },
        // Plunge: 10 mm @ 200 mm/min => 3.0 s
        ToolMove::Linear {
            x: 10.0,
            y: 0.0,
            z: -5.0,
            feed: 200.0,
        },
        // Linear cut: 30 mm @ 600 mm/min => 3.0 s
        ToolMove::Linear {
            x: 40.0,
            y: 0.0,
            z: -5.0,
            feed: 600.0,
        },
        // Restart spindle (charges spinup twice)
        ToolMove::SpindleOn { rpm: 12000 },
        // Helical CCW semicircle around (30, 0), r=10, dz=5 => hypot(10*pi, 5) @ 300 mm/min
        ToolMove::ArcCcw {
            x: 20.0,
            y: 0.0,
            z: 0.0,
            i: -10.0,
            j: 0.0,
            feed: 300.0,
        },
        ToolMove::SpindleOff,
        ToolMove::ProgramEnd,
    ]);
    let ct_opts = CycleTimeOptions {
        rapid_rate_xy_mm_min: 3000.0,
        rapid_rate_z_mm_min: 1500.0,
        per_axis_rapid: true,
        tool_change_seconds: 5.0,
        spindle_spinup_seconds: 2.0,
        peck_retract_clearance_mm: 0.5,
    };
    let rep_mix = estimate_toolpath_cycle_time(&tp_mix, &ct_opts).unwrap();
    let expected_arc = (10.0 * PI).hypot(5.0);
    assert_approx(rep_mix.plunge_distance_mm, 10.0, 1e-9, "plunge dist");
    assert_approx(rep_mix.linear_cut_distance_mm, 30.0, 1e-9, "linear dist");
    assert_approx(rep_mix.arc_cut_distance_mm, expected_arc, 1e-9, "arc dist");
    assert_approx(rep_mix.drill_cut_distance_mm, 0.0, 1e-9, "drill dist");
    let expected_cut_t = 3.0 + 3.0 + (expected_arc / 300.0) * 60.0;
    assert_approx(rep_mix.cut_time_s, expected_cut_t, 1e-9, "cut time");
    // 1 tool change (5.0) + 2 spindle spinups (2 * 2.0) = 9.0
    assert_approx(rep_mix.overhead_time_s, 9.0, 1e-9, "overhead 2x spinup");
    assert_eq!(rep_mix.rapid_move_count, 1);
    assert_eq!(rep_mix.cut_move_count, 3);
    assert_approx(rep_mix.min_feed_mm_min, 200.0, 1e-9, "min feed");
    assert_approx(rep_mix.max_feed_mm_min, 600.0, 1e-9, "max feed");
}

#[test]
fn cycle_time_g81_and_g83_peck_kinematics_match_backplot() {
    let ct_opts = CycleTimeOptions {
        rapid_rate_xy_mm_min: 3000.0,
        rapid_rate_z_mm_min: 1500.0,
        per_axis_rapid: true,
        tool_change_seconds: 0.0,
        spindle_spinup_seconds: 0.0,
        peck_retract_clearance_mm: 0.5,
    };

    // G83 peck: init_z = 5.0, R = 2.0, z = -10.0, Q = 4.0, clearance = 0.5.
    // Peck 1: feed 2.0 -> -2.0 (4.0), rapid -2.0 -> 2.0 (4.0), rapid 2.0 -> -1.5 (3.5)
    // Peck 2: feed -1.5 -> -6.0 (4.5), rapid -6.0 -> 2.0 (8.0), rapid 2.0 -> -5.5 (7.5)
    // Peck 3: feed -5.5 -> -10.0 (4.5), rapid -10.0 -> 5.0 (15.0, G98) or 2.0 (12.0, G99)
    // Plus initial rapid (0,0,0)->(0,0,5) [5.0], hole rapid (0,0,5)->(10,0,5) [10.0],
    // descent to R (10,0,5)->(10,0,2) [3.0].
    for (mode, final_retract_z) in [
        (DrillRetractMode::InitialLevel, 5.0_f64),
        (DrillRetractMode::RPlane, 2.0_f64),
    ] {
        let tp = minimal_toolpath(vec![
            ToolMove::SpindleOn { rpm: 10000 },
            ToolMove::Rapid {
                x: 0.0,
                y: 0.0,
                z: 5.0,
            },
            ToolMove::DrillPeck {
                x: 10.0,
                y: 0.0,
                z: -10.0,
                retract_z: 2.0,
                peck_q: 4.0,
                retract_mode: mode,
                feed: 120.0,
            },
            ToolMove::CycleCancel,
            ToolMove::SpindleOff,
            ToolMove::ProgramEnd,
        ]);
        let rep = estimate_toolpath_cycle_time(&tp, &ct_opts).unwrap();
        let expected_drill_d = 4.0 + 4.5 + 4.5;
        let expected_rapid_d = 5.0 + 10.0 + 3.0 + 4.0 + 3.5 + 8.0 + 7.5 + (final_retract_z + 10.0);
        let expected_rapid_t =
            ((5.0 + 3.0 + 4.0 + 3.5 + 8.0 + 7.5 + (final_retract_z + 10.0)) / 1500.0
                + 10.0 / 3000.0)
                * 60.0;
        assert_approx(rep.drill_cut_distance_mm, expected_drill_d, 1e-9, "G83 cut");
        assert_approx(rep.rapid_distance_mm, expected_rapid_d, 1e-9, "G83 rapid");
        assert_approx(rep.rapid_time_s, expected_rapid_t, 1e-9, "G83 rapid time");
        assert_approx(
            rep.cut_time_s,
            (expected_drill_d / 120.0) * 60.0,
            1e-9,
            "G83 cut time",
        );
        assert_eq!(rep.drill_hole_count, 1);
        assert_eq!(rep.peck_count, 3);
        assert_eq!(rep.cut_move_count, 3);
        // 1 initial rapid + 1 lateral + 1 descend to R + 2*(retract+reenter) + 1 final retract = 8
        assert_eq!(rep.rapid_move_count, 8);
    }

    // G81 standard drill: single cut stroke, peck_count == 0.
    let tp_g81 = minimal_toolpath(vec![
        ToolMove::SpindleOn { rpm: 10000 },
        ToolMove::Rapid {
            x: 10.0,
            y: 0.0,
            z: 5.0,
        },
        ToolMove::DrillStandard {
            x: 10.0,
            y: 0.0,
            z: -8.0,
            retract_z: 2.0,
            retract_mode: DrillRetractMode::InitialLevel,
            feed: 200.0,
        },
        ToolMove::CycleCancel,
        ToolMove::SpindleOff,
        ToolMove::ProgramEnd,
    ]);
    let rep_g81 = estimate_toolpath_cycle_time(&tp_g81, &ct_opts).unwrap();
    assert_eq!(rep_g81.drill_hole_count, 1);
    assert_eq!(rep_g81.peck_count, 0);
    assert_approx(rep_g81.drill_cut_distance_mm, 10.0, 1e-9, "G81 cut dist");
    assert_approx(rep_g81.cut_time_s, 3.0, 1e-9, "G81 cut time");
    assert_eq!(rep_g81.cut_move_count, 1);

    // G83 clearance clamping when (next_depth + clearance) > retract_z.
    let clamp_opts = CycleTimeOptions {
        peck_retract_clearance_mm: 10.0,
        ..ct_opts
    };
    let tp_clamp = minimal_toolpath(vec![
        ToolMove::SpindleOn { rpm: 10000 },
        ToolMove::Rapid {
            x: 0.0,
            y: 0.0,
            z: 2.0,
        },
        ToolMove::DrillPeck {
            x: 0.0,
            y: 0.0,
            z: -6.0,
            retract_z: 2.0,
            peck_q: 3.0,
            retract_mode: DrillRetractMode::RPlane,
            feed: 120.0,
        },
        ToolMove::CycleCancel,
        ToolMove::ProgramEnd,
    ]);
    let rep_clamp = estimate_toolpath_cycle_time(&tp_clamp, &clamp_opts).unwrap();
    // Peck 1: 2 -> -1 (3.0), rapid to 2.0, reenter clamped to 2.0 (0 mm).
    // Peck 2: 2 -> -4 (6.0), rapid to 2.0, reenter clamped to 2.0 (0 mm).
    // Peck 3: 2 -> -6 (8.0), rapid to 2.0.
    assert_eq!(rep_clamp.peck_count, 3);
    assert_approx(rep_clamp.drill_cut_distance_mm, 17.0, 1e-9, "clamped cut");
}

#[test]
fn cycle_time_parity_between_toolpath_and_expanded_grbl_and_canned_gcode() {
    let stock = StockSpec::new(0.0, 120.0, 0.0, 90.0, 2.0, -20.0).unwrap();
    let tool = std_tool();
    let params = CuttingParams {
        safe_z_mm: 7.0,
        ..std_params()
    };
    let ops = vec![
        Operation::Pocket2D {
            boundary: Polygon2D::rect(40.0, 25.0, 80.0, 65.0).unwrap(),
            islands: vec![],
            strategy: PocketStrategy::OffsetContour,
            z_top: 2.0,
            z_bottom: -2.0,
        },
        Operation::Drill {
            holes: vec![
                DrillHole::with_diameter(20.0, 20.0, 6.0),
                DrillHole::with_diameter(100.0, 20.0, 6.0),
            ],
            cycle: DrillCycle::Standard,
            z_top: 2.0,
            z_bottom: -6.0,
            retract_z: 4.0,
        },
        Operation::Drill {
            holes: vec![DrillHole::with_diameter(100.0, 70.0, 6.0)],
            cycle: DrillCycle::Peck { peck_depth_mm: 3.0 },
            z_top: 2.0,
            z_bottom: -10.0,
            retract_z: 4.0,
        },
        Operation::Contour2D {
            profile: Polygon2D::rect(12.0, 12.0, 108.0, 78.0).unwrap(),
            side: ContourSide::Outer,
            z_top: 2.0,
            z_bottom: -2.0,
        },
    ];

    let mut tp = generate_toolpath(&stock, &tool, &params, &ops).unwrap();
    // Append a helical arc before ProgramEnd so arcs are also covered by parity.
    let tail_idx = tp
        .moves
        .iter()
        .position(|m| matches!(m, ToolMove::SpindleOff | ToolMove::ProgramEnd))
        .unwrap();
    tp.moves.splice(
        tail_idx..tail_idx,
        [
            ToolMove::Rapid {
                x: 60.0,
                y: 45.0,
                z: 7.0,
            },
            ToolMove::ArcCcw {
                x: 50.0,
                y: 45.0,
                z: 5.0,
                i: -5.0,
                j: 0.0,
                feed: 450.0,
            },
        ],
    );

    let ct_opts = CycleTimeOptions {
        rapid_rate_xy_mm_min: 3000.0,
        rapid_rate_z_mm_min: 1500.0,
        per_axis_rapid: true,
        tool_change_seconds: 8.0,
        spindle_spinup_seconds: 2.5,
        peck_retract_clearance_mm: 0.5,
    };
    let mut post_opts = PostOptions::for_dialect(PostDialect::Grbl);
    post_opts.peck_retract_clearance_mm = ct_opts.peck_retract_clearance_mm;

    let grbl_nc = post_process_toolpath(&tp, &post_opts).unwrap();
    let rep_tp = estimate_toolpath_cycle_time(&tp, &ct_opts).unwrap();
    let rep_gc = estimate_gcode_cycle_time(&grbl_nc, &ct_opts).unwrap();

    assert_approx(rep_tp.rapid_distance_mm, rep_gc.rapid_distance_mm, 1e-3, "rapid dist");
    assert_approx(rep_tp.linear_cut_distance_mm, rep_gc.linear_cut_distance_mm, 1e-3, "linear dist");
    assert_approx(rep_tp.arc_cut_distance_mm, rep_gc.arc_cut_distance_mm, 1e-3, "arc dist");
    assert_approx(rep_tp.total_distance_mm, rep_gc.total_distance_mm, 1e-3, "total dist");
    assert_approx(rep_tp.rapid_time_s, rep_gc.rapid_time_s, 1e-3, "rapid time");
    assert_approx(rep_tp.cut_time_s, rep_gc.cut_time_s, 1e-3, "cut time");
    assert_eq!(rep_tp.rapid_move_count, rep_gc.rapid_move_count);
    assert_eq!(rep_tp.cut_move_count, rep_gc.cut_move_count);
    assert_approx(rep_tp.min_feed_mm_min, rep_gc.min_feed_mm_min, 1e-3, "min feed");
    assert_approx(rep_tp.max_feed_mm_min, rep_gc.max_feed_mm_min, 1e-3, "max feed");

    // Expanded Grbl turns G81/G83 into vertical G01 plunges.
    assert!(rep_tp.drill_hole_count == 3 && rep_tp.peck_count > 0);
    assert_eq!(rep_gc.drill_hole_count, 0);
    assert_eq!(rep_gc.peck_count, 0);
    assert_approx(rep_gc.drill_cut_distance_mm, 0.0, 1e-9, "gc drill dist");
    assert_approx(
        rep_tp.drill_cut_distance_mm + rep_tp.plunge_distance_mm,
        rep_gc.plunge_distance_mm,
        1e-3,
        "drill->plunge parity",
    );

    // Documented M06 limitation: toolpath charges tool_change_seconds once, gcode charges 0.0.
    assert_approx(rep_tp.overhead_time_s, 8.0 + 2.5, 1e-9, "tp overhead");
    assert_approx(rep_gc.overhead_time_s, 2.5, 1e-9, "gc overhead");
    assert_approx(
        rep_tp.total_time_s - rep_gc.total_time_s,
        ct_opts.tool_change_seconds,
        1e-3,
        "total time diff equals tool_change_seconds",
    );

    // Unexpanded RS-274 (GenericRs274) keeps G81/G83 counts and distances intact in gcode estimator.
    let mut rs274_opts = PostOptions::for_dialect(PostDialect::GenericRs274);
    rs274_opts.peck_retract_clearance_mm = ct_opts.peck_retract_clearance_mm;
    let rs274_nc = post_process_toolpath(&tp, &rs274_opts).unwrap();
    let rep_rs274 = estimate_gcode_cycle_time(&rs274_nc, &ct_opts).unwrap();
    assert_eq!(rep_rs274.drill_hole_count, rep_tp.drill_hole_count);
    assert_eq!(rep_rs274.peck_count, rep_tp.peck_count);
    assert_approx(
        rep_rs274.drill_cut_distance_mm,
        rep_tp.drill_cut_distance_mm,
        1e-3,
        "rs274 drill dist",
    );
}

#[test]
fn fail_closed_validation_rejects_bad_comments_numbers_rates_tolerances_and_move_limits() {
    let tp = simple_linear_toolpath();

    // 1. Comments containing `(`, `)`, or control characters.
    for bad_comment in ["a(b", "a)b", "line1\nline2", "a\rb", "a\tb", "a\0b", "a\x7fb"] {
        let opts = PostOptions {
            comment: Some(bad_comment.to_string()),
            ..Default::default()
        };
        assert!(
            matches!(
                post_process_toolpath(&tp, &opts),
                Err(CamError::InvalidInput { .. })
            ),
            "expected InvalidInput for comment `{bad_comment:?}`"
        );
    }

    // 2. Program number range 1..=9999.
    for bad_num in [0u16, 10000u16, u16::MAX] {
        let mut opts = PostOptions::for_dialect(PostDialect::Fanuc);
        opts.program_number = Some(bad_num);
        assert!(matches!(
            post_process_toolpath(&tp, &opts),
            Err(CamError::InvalidInput { .. })
        ));
    }
    for ok_num in [1u16, 9999u16] {
        let mut opts = PostOptions::for_dialect(PostDialect::Fanuc);
        opts.program_number = Some(ok_num);
        assert!(post_process_toolpath(&tp, &opts).is_ok());
    }

    // 3. line_number_step == 0 rejected unconditionally (even with line_numbers == false).
    for line_numbers in [false, true] {
        let opts = PostOptions {
            line_numbers,
            line_number_step: 0,
            ..Default::default()
        };
        assert!(matches!(
            post_process_toolpath(&tp, &opts),
            Err(CamError::InvalidInput { .. })
        ));
    }

    // 4. Non-finite / non-positive PostOptions fields.
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let o1 = PostOptions {
            peck_retract_clearance_mm: bad,
            ..Default::default()
        };
        assert!(matches!(post_process_toolpath(&tp, &o1), Err(CamError::NonFinite { .. })));

        let o2 = PostOptions {
            linearize_arcs_tol_mm: Some(bad),
            ..Default::default()
        };
        assert!(matches!(post_process_toolpath(&tp, &o2), Err(CamError::NonFinite { .. })));

        let o3 = PostOptions {
            path_blend_tol_mm: Some(bad),
            ..Default::default()
        };
        assert!(matches!(post_process_toolpath(&tp, &o3), Err(CamError::NonFinite { .. })));

        let o4 = PostOptions {
            safe_retract_end_mm: Some(bad),
            ..Default::default()
        };
        assert!(matches!(post_process_toolpath(&tp, &o4), Err(CamError::NonFinite { .. })));
    }
    for bad in [0.0_f64, -0.5_f64] {
        let o1 = PostOptions {
            peck_retract_clearance_mm: bad,
            ..Default::default()
        };
        assert!(matches!(
            post_process_toolpath(&tp, &o1),
            Err(CamError::InvalidInput { .. })
        ));

        let o2 = PostOptions {
            linearize_arcs_tol_mm: Some(bad),
            ..Default::default()
        };
        assert!(matches!(
            post_process_toolpath(&tp, &o2),
            Err(CamError::InvalidInput { .. })
        ));

        let o3 = PostOptions {
            path_blend_tol_mm: Some(bad),
            ..Default::default()
        };
        assert!(matches!(
            post_process_toolpath(&tp, &o3),
            Err(CamError::InvalidInput { .. })
        ));
    }
    // Negative finite safe_retract_end_mm is allowed.
    let neg_retract = PostOptions {
        safe_retract_end_mm: Some(-5.0),
        ..Default::default()
    };
    assert!(post_process_toolpath(&tp, &neg_retract).is_ok());

    // 5. Non-finite / non-positive / negative CycleTimeOptions fields.
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        for make_bad in [
            |o: &mut CycleTimeOptions, v| o.rapid_rate_xy_mm_min = v,
            |o: &mut CycleTimeOptions, v| o.rapid_rate_z_mm_min = v,
            |o: &mut CycleTimeOptions, v| o.peck_retract_clearance_mm = v,
            |o: &mut CycleTimeOptions, v| o.tool_change_seconds = v,
            |o: &mut CycleTimeOptions, v| o.spindle_spinup_seconds = v,
        ] {
            let mut opts = CycleTimeOptions::default();
            make_bad(&mut opts, bad);
            assert!(matches!(
                estimate_toolpath_cycle_time(&tp, &opts),
                Err(CamError::NonFinite { .. })
            ));
        }
    }
    for bad in [0.0_f64, -1.0_f64] {
        let o1 = CycleTimeOptions {
            rapid_rate_xy_mm_min: bad,
            ..Default::default()
        };
        assert!(matches!(
            estimate_toolpath_cycle_time(&tp, &o1),
            Err(CamError::InvalidInput { .. })
        ));

        let o2 = CycleTimeOptions {
            rapid_rate_z_mm_min: bad,
            ..Default::default()
        };
        assert!(matches!(
            estimate_toolpath_cycle_time(&tp, &o2),
            Err(CamError::InvalidInput { .. })
        ));

        let o3 = CycleTimeOptions {
            peck_retract_clearance_mm: bad,
            ..Default::default()
        };
        assert!(matches!(
            estimate_toolpath_cycle_time(&tp, &o3),
            Err(CamError::InvalidInput { .. })
        ));
    }
    for neg in [-0.01_f64, -10.0_f64] {
        let o1 = CycleTimeOptions {
            tool_change_seconds: neg,
            ..Default::default()
        };
        assert!(matches!(
            estimate_toolpath_cycle_time(&tp, &o1),
            Err(CamError::InvalidInput { .. })
        ));

        let o2 = CycleTimeOptions {
            spindle_spinup_seconds: neg,
            ..Default::default()
        };
        assert!(matches!(
            estimate_toolpath_cycle_time(&tp, &o2),
            Err(CamError::InvalidInput { .. })
        ));
    }

    // Also verify estimate_gcode_cycle_time validates options even before parsing.
    let bad_gc_opts = CycleTimeOptions {
        rapid_rate_xy_mm_min: 0.0,
        ..Default::default()
    };
    assert!(matches!(
        estimate_gcode_cycle_time("not valid gcode", &bad_gc_opts),
        Err(CamError::InvalidInput { .. })
    ));

    // 6. Missing SpindleOn and empty moves fail closed.
    let no_spindle = minimal_toolpath(vec![ToolMove::Rapid {
        x: 0.0,
        y: 0.0,
        z: 5.0,
    }]);
    assert!(matches!(
        post_process_toolpath(&no_spindle, &PostOptions::default()),
        Err(CamError::InvalidInput { .. })
    ));
    let empty = minimal_toolpath(vec![]);
    assert!(matches!(
        post_process_toolpath(&empty, &PostOptions::default()),
        Err(CamError::InvalidInput { .. })
    ));
    assert!(matches!(
        estimate_toolpath_cycle_time(&empty, &CycleTimeOptions::default()),
        Err(CamError::InvalidInput { .. })
    ));

    // 7. Over-limit MAX_POST_MOVES rejected via arc linearization expansion (fast, tiny input).
    let r_big = 1_000_000.0_f64;
    let mut arc_moves = Vec::with_capacity(70);
    arc_moves.push(ToolMove::SpindleOn { rpm: 10000 });
    arc_moves.push(ToolMove::Rapid {
        x: r_big,
        y: 0.0,
        z: 5.0,
    });
    let num_arcs = (MAX_POST_MOVES / 4096) + 1;
    for _ in 0..num_arcs {
        arc_moves.push(ToolMove::ArcCcw {
            x: r_big,
            y: 0.0,
            z: 5.0,
            i: -r_big,
            j: 0.0,
            feed: 500.0,
        });
    }
    let tp_arc_bomb = minimal_toolpath(arc_moves);
    let mut arc_bomb_opts = PostOptions::for_dialect(PostDialect::Grbl);
    arc_bomb_opts.linearize_arcs_tol_mm = Some(1e-6);
    assert!(matches!(
        post_process_toolpath(&tp_arc_bomb, &arc_bomb_opts),
        Err(CamError::ResourceLimit { .. })
    ));

    // 8. Over-limit MAX_POST_MOVES rejected via G83 peck expansion (single move, fast).
    let tp_peck_bomb = minimal_toolpath(vec![
        ToolMove::SpindleOn { rpm: 10000 },
        ToolMove::Rapid {
            x: 0.0,
            y: 0.0,
            z: 5.0,
        },
        ToolMove::DrillPeck {
            x: 0.0,
            y: 0.0,
            z: -100.0,
            retract_z: 2.0,
            peck_q: 0.001,
            retract_mode: DrillRetractMode::InitialLevel,
            feed: 200.0,
        },
        ToolMove::CycleCancel,
        ToolMove::ProgramEnd,
    ]);
    assert!(matches!(
        post_process_toolpath(&tp_peck_bomb, &PostOptions::for_dialect(PostDialect::Grbl)),
        Err(CamError::ResourceLimit { .. })
    ));
    assert!(matches!(
        estimate_toolpath_cycle_time(&tp_peck_bomb, &CycleTimeOptions::default()),
        Err(CamError::ResourceLimit { .. })
    ));
}
