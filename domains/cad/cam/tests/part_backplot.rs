//! Offline checks on synthetic solids. These do not establish machine readiness.

use brep_kernel::occt_native::OcctShape;
use cam::{
    BackplotConfig, BrepCamOptions, BrepCamPlan, CamError, ClampBox, ClearanceOptions,
    CuttingParams, DrillCycle, DrillHole, FixtureMoveKind, FixtureSet, HolderSpec, Operation,
    StockSpec, ToolMove, ToolSpec, check_gcode_fixture_clearance, enforce_fixture_clearance,
    export_gcode_rs274, extract_cam_plan_from_occt, generate_toolpath, parse_gcode_rs274,
    simulate_and_verify_gcode, simulate_and_verify_gcode_against_occt,
};
use std::f64::consts::PI;

#[test]
fn occt_unreachable_stepover_is_an_input_error() {
    let part = OcctShape::box_mm(48.0, 32.0, 8.0).unwrap();
    for diameter in [0.125, f64::MIN_POSITIVE] {
        let options = BrepCamOptions {
            tool_diameter_mm: Some(diameter),
            ..Default::default()
        };
        assert!(matches!(
            extract_cam_plan_from_occt(&part, &options),
            Err(CamError::InvalidInput { context, .. }) if context == "CuttingParams::stepover_mm"
        ));
    }

    let at_floor = BrepCamOptions {
        tool_diameter_mm: Some(0.25),
        top_stock_allowance_mm: 0.0,
        ..Default::default()
    };
    let plan = extract_cam_plan_from_occt(&part, &at_floor).unwrap();
    assert_eq!(plan.params.stepover_mm, 0.25);
}

// Inspect only the metric absolute records emitted for these shapes. In particular,
// bare XY records inherit the active drill cycle until G80. Do this from the text
// independently of both Toolpath and parse_gcode_rs274.
#[derive(Default)]
struct Readback {
    holes: Vec<[f64; 3]>,
    feeds: Vec<[f64; 3]>,
}

fn readback(text: &str) -> Readback {
    assert!(text.contains("\nG21\nG90\nG17\n"));
    assert!(text.ends_with("\nM30\n%\n"));
    let mut data = Readback::default();
    let mut drill_z = None;
    for line in text.lines() {
        let coordinate = |key: char| {
            let value = line
                .split_whitespace()
                .find_map(|word| word.strip_prefix(key));
            value
                .unwrap_or_else(|| panic!("missing {key} in {line}"))
                .parse::<f64>()
                .unwrap()
        };
        match line.split_whitespace().next().unwrap() {
            "G98" | "G99" => {
                assert!(line.contains(" G81 ") || line.contains(" G83 "));
                let z = coordinate('Z');
                assert!(coordinate('R') > z);
                drill_z = Some(z);
                data.holes.push([coordinate('X'), coordinate('Y'), z]);
            }
            word if word.starts_with('X') => {
                data.holes.push([
                    coordinate('X'),
                    coordinate('Y'),
                    drill_z.expect("modal cycle"),
                ]);
            }
            "G80" => assert!(drill_z.take().is_some()),
            "G01" | "G02" | "G03" => {
                assert!(drill_z.is_none());
                data.feeds
                    .push([coordinate('X'), coordinate('Y'), coordinate('Z')]);
            }
            "%" | "(BROADSWORD" | "G21" | "G90" | "G17" | "T1" | "M03" | "M05" | "M30" | "G00" => {
                assert!(drill_z.is_none());
            }
            other => panic!("unexpected record {other}"),
        }
    }
    data
}

fn close(value: f64, expected: f64, tolerance: f64) {
    assert!(
        (value - expected).abs() <= tolerance,
        "{value} vs {expected} ± {tolerance}"
    );
}

fn stock_and_holes(cycle: DrillCycle) -> (StockSpec, ToolSpec, CuttingParams, [Operation; 1]) {
    let stock = StockSpec::new(0., 32., 0., 18., 0., -8.).unwrap();
    let tool = ToolSpec::new(1, 4., 12.).unwrap();
    let params = CuttingParams {
        stepover_mm: 1.5,
        stepdown_mm: 2.,
        safe_z_mm: 5.,
        feed_xy_mm_min: 600.,
        feed_z_mm_min: 200.,
        spindle_rpm: 12000,
        lead_in_radius_mm: 0.,
    };
    let operation = Operation::Drill {
        holes: vec![
            DrillHole::with_diameter(7.25, 5.25, 4.),
            DrillHole::with_diameter(24.75, 12.75, 4.),
        ],
        cycle,
        z_top: 0.,
        z_bottom: -8.,
        retract_z: 2.,
    };
    (stock, tool, params, [operation])
}

#[test]
fn offline_modal_holes_match_cell_extents_and_remaining_stock() {
    let analytical_residual = (32. * 18. - 2. * PI * 2_f64.powi(2)) * 8.;
    for cycle in [DrillCycle::Standard, DrillCycle::Peck { peck_depth_mm: 2. }] {
        let (stock, tool, params, ops) = stock_and_holes(cycle);
        let path = generate_toolpath(&stock, &tool, &params, &ops).unwrap();
        let text = export_gcode_rs274(&path).unwrap();
        let observed = readback(&text);
        assert_eq!(observed.holes, [[7.25, 5.25, -8.], [24.75, 12.75, -8.]]);
        assert!(observed.feeds.is_empty());
        assert_eq!(text.lines().filter(|l| l.starts_with('X')).count(), 1);
        assert!(text.contains(if cycle == DrillCycle::Standard {
            " G81 "
        } else {
            " G83 "
        }));

        let mut last_error = f64::INFINITY;
        for cell in [0.25, 0.125] {
            let cfg = BackplotConfig {
                cell_mm: cell,
                ..Default::default()
            };
            let report = simulate_and_verify_gcode(&text, &stock, &tool, &ops, &cfg).unwrap();
            // An independent disk mask over the entire blank. These two exact
            // subdivisions have no cell centers within 0.001 mm of a circle.
            let mut remaining = 0.;
            for row in 0..(18. / cell) as u32 {
                for col in 0..(32. / cell) as u32 {
                    let x = (f64::from(col) + 0.5) * cell;
                    let y = (f64::from(row) + 0.5) * cell;
                    if !observed
                        .holes
                        .iter()
                        .any(|[hx, hy, _]| (x - hx).hypot(y - hy) <= 2.)
                    {
                        remaining += cell * cell * 8.;
                    }
                }
            }
            close(32. * 18. * 8. - report.removed_volume_mm3, remaining, 1e-8);
            let error = (remaining - analytical_residual).abs();
            assert!(error < last_error && error < 7.);
            last_error = error;
            let half = 0.5 * cell;
            assert_eq!(report.cut_min, [5.25 + half, 3.25 + half, -8.]);
            assert_eq!(report.cut_max, [26.75 - half, 14.75 - half, -8.]);
            assert_eq!((report.gouge_count, report.rapid_crash_count), (0, 0));
        }
    }
}

#[test]
fn offline_wrong_stock_tool_units_and_crashing_rapids_are_rejected() {
    let (stock, tool, params, ops) = stock_and_holes(DrillCycle::Standard);
    let path = generate_toolpath(&stock, &tool, &params, &ops).unwrap();
    let text = export_gcode_rs274(&path).unwrap();
    let cfg = BackplotConfig::default();
    let thin = StockSpec::new(0., 32., 0., 18., 0., -7.5).unwrap();
    assert!(matches!(
        generate_toolpath(&thin, &tool, &params, &ops),
        Err(CamError::InvalidInput { .. })
    ));
    assert!(matches!(
        simulate_and_verify_gcode(&text, &thin, &tool, &ops, &cfg),
        Err(CamError::InvalidInput { .. })
    ));
    let short = ToolSpec::new(1, 4., 7.5).unwrap();
    assert!(
        matches!(generate_toolpath(&stock,&short,&params,&ops),Err(CamError::InvalidInput{detail,..}) if detail.contains("flute_length"))
    );
    let wide = ToolSpec::new(1, 5., 12.).unwrap();
    assert!(matches!(
        generate_toolpath(&stock, &wide, &params, &ops),
        Err(CamError::ImpossibleToolGeometry { .. })
    ));
    for (old, new) in [("G21", "G20"), ("G90", "G91"), ("G21", "")] {
        let broken = text.replacen(old, new, 1);
        assert!(matches!(
            parse_gcode_rs274(&broken),
            Err(CamError::GcodeFormat { .. })
        ));
    }

    // Inject a descent into intact stock and a diagonal traverse separately.
    let first_drill = path
        .moves
        .iter()
        .position(|m| matches!(m, ToolMove::DrillStandard { .. }))
        .unwrap();
    for x in [7.25, 15.] {
        let mut broken = path.clone();
        broken
            .moves
            .insert(first_drill, ToolMove::Rapid { x, y: 5.25, z: -1. });
        let unsafe_text = export_gcode_rs274(&broken).unwrap();
        assert!(matches!(
            simulate_and_verify_gcode(&unsafe_text, &stock, &tool, &ops, &cfg),
            Err(CamError::RapidCrashDetected { .. })
        ));
    }
}

#[test]
fn offline_clean_stock_report_does_not_cover_fixtures_between_modal_holes() {
    let (stock, tool, params, ops) = stock_and_holes(DrillCycle::Standard);
    let text =
        export_gcode_rs274(&generate_toolpath(&stock, &tool, &params, &ops).unwrap()).unwrap();
    let program = parse_gcode_rs274(&text).unwrap();
    let report =
        simulate_and_verify_gcode(&text, &stock, &tool, &ops, &BackplotConfig::default()).unwrap();
    assert_eq!(report.rapid_crash_count, 0);
    let holder = HolderSpec::new(4., 20., 12., 18.).unwrap();
    let check = |y| {
        let mut fixtures = FixtureSet::new();
        fixtures
            .clamps
            .push(ClampBox::new("bridge", [15., y, 0.], [17., y + 2., 8.]).unwrap());
        check_gcode_fixture_clearance(
            &program,
            &tool,
            &holder,
            &fixtures,
            &stock,
            &ClearanceOptions::default(),
        )
        .unwrap()
    };
    let clear = check(0.);
    assert!(clear.min_clearance_mm > 0.);
    enforce_fixture_clearance(&clear).unwrap();
    let collision = check(8.);
    assert!(collision.violations.iter().any(|v| v.fixture == "bridge"
        && v.kind == FixtureMoveKind::Rapid
        && v.penetration_mm > 0.));
    assert!(matches!(
        enforce_fixture_clearance(&collision),
        Err(CamError::VerificationFailed { .. })
    ));
}

fn backplot_plate(part: &OcctShape) -> (BrepCamPlan, f64) {
    let opts = BrepCamOptions {
        top_stock_allowance_mm: 0.,
        tool_diameter_mm: Some(4.),
        ..Default::default()
    };
    let plan = extract_cam_plan_from_occt(part, &opts).unwrap();
    let cfg = BackplotConfig::default();
    let report =
        simulate_and_verify_gcode_against_occt(&plan.gcode, part, &plan.stock, &plan.tool, &cfg)
            .unwrap();
    assert_eq!((report.gouge_count, report.rapid_crash_count), (0, 0));
    let observed = readback(&plan.gcode);
    // For this rectangle, the full-depth contour is offset by a tool radius
    // plus a small outward tessellation pad. The swept band adds a second radius.
    let mut lo = [f64::INFINITY; 2];
    let mut hi = [f64::NEG_INFINITY; 2];
    for [x, y, z] in observed.feeds {
        if z.abs() < 1e-5 {
            lo[0] = lo[0].min(x);
            lo[1] = lo[1].min(y);
            hi[0] = hi[0].max(x);
            hi[1] = hi[1].max(y);
        }
    }
    for (i, span) in [48., 32.].into_iter().enumerate() {
        close(lo[i], -2., 0.05);
        close(hi[i], span + 2., 0.05);
        close(report.cut_min[i], lo[i] - 2., cfg.cell_mm);
        close(report.cut_max[i], hi[i] + 2., cfg.cell_mm);
    }
    close(report.max_cut_depth_mm, 8., 1e-5);
    let stock = &plan.stock;
    let volume =
        (stock.max_x - stock.min_x) * (stock.max_y - stock.min_y) * (stock.top_z - stock.bottom_z);
    let remaining = volume - report.removed_volume_mm3;
    // The outer offcut remains part of the simulated stock.
    assert!(remaining > part.mass_properties().unwrap().volume_mm3);
    (plan, remaining)
}

#[test]
fn occt_hole_only_edits_follow_the_solid_and_reject_the_previous_program() {
    let blank = OcctShape::box_mm(48., 32., 8.).unwrap();
    let (plain, unperforated) = backplot_plate(&blank);
    assert!(readback(&plain.gcode).holes.is_empty());
    let mut previous = None;
    for [x, y] in [[17.5, 13.25], [31.25, 21.75]] {
        let cylinder = OcctShape::cylinder_mm([x, y, -1.], [0., 0., 1.], 2., 10.).unwrap();
        let cut = blank.cut(&cylinder, false).unwrap();
        assert!(cut.is_valid().unwrap());
        let (plan, remaining) = backplot_plate(&cut);
        let mass = cut.mass_properties().unwrap();
        let blank_mass = blank.mass_properties().unwrap();
        for axis in 0..3 {
            close(mass.bbox_min[axis], blank_mass.bbox_min[axis], 1e-5);
            close(mass.bbox_max[axis], blank_mass.bbox_max[axis], 1e-5);
        }
        let expected = PI * 2_f64.powi(2) * 8.;
        close(blank_mass.volume_mm3 - mass.volume_mm3, expected, 1e-5);
        // Subtract two identically contoured stocks to isolate the one changed
        // feature. At 0.25 mm sampling, a radius-2 disk covers about 208 cells.
        close(unperforated - remaining, expected, 0.05 * expected);
        let holes = readback(&plan.gcode).holes;
        assert_eq!(holes.len(), 1);
        assert_eq!(holes[0], [x, y, 0.]);
        assert!(plan.gcode.contains(" G83 "));
        assert!(
            matches!(plan.features.drill_holes.as_slice(), [hole] if hole.is_through && hole.center_xy==[x,y] && (hole.diameter_mm-4.).abs()<1e-6)
        );
        if let Some(stale) = previous.as_deref() {
            assert!(matches!(
                simulate_and_verify_gcode_against_occt(
                    stale,
                    &cut,
                    &plan.stock,
                    &plan.tool,
                    &BackplotConfig::default()
                ),
                Err(CamError::GougeDetected { .. })
            ));
        }
        previous = Some(plan.gcode);
    }
}

#[test]
fn occt_zero_gouges_can_hide_an_omitted_hole_or_excess_material() {
    let blank = OcctShape::box_mm(48., 32., 8.).unwrap();
    let (_, unperforated) = backplot_plate(&blank);
    for diameter in [3., 5.] {
        let cylinder =
            OcctShape::cylinder_mm([17.5, 13.25, -1.], [0., 0., 1.], diameter / 2., 10.).unwrap();
        let part = blank.cut(&cylinder, false).unwrap();
        let (plan, remaining) = backplot_plate(&part);
        let hole_volume = blank.mass_properties().unwrap().volume_mm3
            - part.mass_properties().unwrap().volume_mm3;
        let swept = unperforated - remaining;
        let drills = readback(&plan.gcode).holes;
        assert_eq!(plan.tool.diameter_mm, 4.);
        if diameter < plan.tool.diameter_mm {
            assert!(drills.is_empty());
            close(swept, 0., 1e-6);
        } else {
            assert_eq!(drills, [[17.5, 13.25, 0.]]);
            let tool_volume = PI * 2_f64.powi(2) * 8.;
            close(swept, tool_volume, 0.05 * tool_volume);
        }
        // Both fixtures leave a substantial deficit measured independently
        // of the backplot's collision checks and the planner's feature list.
        assert!(hole_volume - swept > 0.25 * hole_volume);
    }
}

#[test]
fn occt_heightmap_cannot_establish_stock_containment() {
    let part = OcctShape::box_mm(48., 32., 8.).unwrap();
    let (plan, _) = backplot_plate(&part);
    let bounds = part.mass_properties().unwrap();
    let mut clipped = plan.stock;
    assert!(clipped.min_x <= bounds.bbox_min[0]);
    clipped.min_x = 5.;
    let report = simulate_and_verify_gcode_against_occt(
        &plan.gcode,
        &part,
        &clipped,
        &plan.tool,
        &BackplotConfig::default(),
    )
    .unwrap();
    assert_eq!(report.gouge_count, 0);
    assert!(report.cut_min[0] >= clipped.min_x);
    close(clipped.min_x - bounds.bbox_min[0], 5., 1e-5);
}
