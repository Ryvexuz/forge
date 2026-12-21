//! End-to-end tests for the constraint-sketch -> STEP AP214 -> CAM G-code bridge.

#[path = "../src/cad_sketch_cam.rs"]
mod cad_sketch_cam;

use asset_db::{AssetDb, AssetKind, sha256_hex};
use cad_sketch_cam::{
    HoleSpec, MAX_HOLES, PocketSpec, SKETCH_RESIDUAL_TOL, SketchCamOutput, SketchPlateSpec,
    URI_PREFIX, build_and_solve_sketch, run_sketch_to_cam_pipeline,
};

fn plate() -> SketchPlateSpec {
    SketchPlateSpec {
        part_name: "bracket_plate-01".to_string(),
        width_mm: 80.0,
        height_mm: 50.0,
        thickness_mm: 6.0,
        pocket: PocketSpec {
            center_x_mm: 36.0,
            center_y_mm: 25.0,
            width_mm: 30.0,
            height_mm: 20.0,
            depth_mm: 3.0,
        },
        holes: vec![
            HoleSpec {
                x_mm: 70.0,
                y_mm: 10.0,
            },
            HoleSpec {
                x_mm: 70.0,
                y_mm: 40.0,
            },
        ],
        min_wall_mm: 4.0,
        tool_diameter_mm: 6.0,
        stepdown_mm: 2.0,
        feed_rate_mm_min: 900.0,
    }
}

fn run(spec: &SketchPlateSpec) -> (SketchCamOutput, AssetDb) {
    let mut db = AssetDb::new();
    let out = run_sketch_to_cam_pipeline(spec, &mut db).expect("pipeline");
    (out, db)
}

fn assert_close(a: f64, b: f64, tol: f64, what: &str) {
    assert!((a - b).abs() <= tol, "{what}: {a} != {b} (tol {tol})");
}

fn count_prefix(gcode: &str, prefix: &str) -> usize {
    gcode.lines().filter(|l| l.starts_with(prefix)).count()
}

#[test]
fn solved_sketch_is_fully_constrained_with_region_properties() {
    let spec = plate();
    let s = build_and_solve_sketch(&spec).expect("solve");
    assert_eq!(s.status, "fully_constrained");
    assert_eq!(s.dof, 0);
    assert_eq!(s.unknowns, 16);
    assert_eq!(s.rank, 16);
    assert_eq!(s.equations, 16);
    assert_eq!(s.constraint_count, 16);
    assert_eq!(s.points.len(), 8);
    assert!(s.max_residual <= SKETCH_RESIDUAL_TOL);
    assert_close(s.width_mm, 80.0, 1e-9, "width");
    assert_close(s.height_mm, 50.0, 1e-9, "height");
    assert_close(s.pocket_width_mm, 30.0, 1e-9, "pocket width");
    assert_close(s.pocket_height_mm, 20.0, 1e-9, "pocket height");
    assert_close(s.pocket_min_mm[0], 21.0, 1e-9, "pocket min x");
    assert_close(s.pocket_min_mm[1], 15.0, 1e-9, "pocket min y");
    assert_close(s.points[2][0], 80.0, 1e-9, "outer corner x");
    assert_close(s.points[2][1], 50.0, 1e-9, "outer corner y");
    assert_close(s.outer_area_mm2, 4000.0, 1e-6, "outer area");
    assert_close(s.outer_perimeter_mm, 260.0, 1e-6, "outer perimeter");
    assert_close(s.pocket_area_mm2, 600.0, 1e-6, "pocket area");
    assert_close(s.pocket_perimeter_mm, 100.0, 1e-6, "pocket perimeter");
    assert_close(s.top_face_area_mm2, 3400.0, 1e-6, "top face area");
}

#[test]
fn valid_plate_emits_step_gcode_and_publishes_three_artifacts() {
    let spec = plate();
    let (out, db) = run(&spec);

    assert_eq!(
        out.solved_dims_mm,
        [out.sketch.width_mm, out.sketch.height_mm, 6.0]
    );
    assert_close(out.solved_dims_mm[0], 80.0, 1e-9, "solved width");
    assert!(out.residual <= SKETCH_RESIDUAL_TOL);

    // STEP AP214.
    let step = std::str::from_utf8(&out.step_bytes).expect("utf8 STEP");
    assert!(step.starts_with("ISO-10303-21;"));
    assert!(step.contains("FILE_SCHEMA(('AUTOMOTIVE_DESIGN"));
    assert!(step.contains("MANIFOLD_SOLID_BREP"));
    assert!(step.contains("PARAMETRIC_DIMS_M=(0.080000,0.050000,0.006000)"));
    assert!(step.contains("FILE_NAME('bracket_plate-01.stp'"));
    assert_eq!(out.step_face_count, 6);
    assert!(step.trim_end().ends_with("END-ISO-10303-21;"));

    // RS-274 G-code.
    let g = &out.gcode;
    assert!(g.contains("G21") && g.contains("G90"));
    assert!(g.contains("M03 S12000"));
    assert!(g.contains("G83"), "peck drill cycle for holes");
    assert!(g.trim_end().ends_with('%') || g.contains("M30"));
    let g0 = count_prefix(g, "G00 ");
    let g1 = count_prefix(g, "G01 ");
    assert!(g0 > 0 && g1 > 0, "expected G0 and G1 moves");
    assert_eq!(out.rapid_count, g0);
    assert!(out.feed_count >= g1);
    assert_eq!(out.motion_count, out.rapid_count + out.feed_count + 2);
    assert!(g.contains("F900.000"));
    // Outer contour offset by the 3 mm tool radius.
    let [x0, y0, x1, y1] = out.gcode_extents_mm;
    assert_close(x0, -3.0, 1e-6, "min x");
    assert_close(y0, -3.0, 1e-6, "min y");
    assert_close(x1, 83.0, 1e-6, "max x");
    assert_close(y1, 53.0, 1e-6, "max y");

    // Backplot.
    let bp = &out.backplot;
    assert_eq!(bp.gouge_count, 0);
    assert_eq!(bp.rapid_crash_count, 0);
    assert_close(bp.max_cut_depth_mm, 6.0, 0.05, "cut depth");
    assert!(bp.removed_volume_mm3 > 600.0 * 3.0 * 0.8);
    assert!(bp.cut_move_count > 0 && bp.rapid_move_count > 0);
    assert!(bp.cut_min[0] < 0.0 && bp.cut_max[0] > 80.0);
    assert!(bp.cut_min[1] < 0.0 && bp.cut_max[1] > 50.0);
    assert!(bp.cut_max[2] <= 0.0);

    // AssetDb artifacts.
    assert_eq!(db.asset_count(), 3);
    let base = format!("{URI_PREFIX}/bracket_plate-01");
    assert_eq!(out.step.uri, format!("{base}/step"));
    assert_eq!(out.gcode_artifact.uri, format!("{base}/gcode"));
    assert_eq!(out.manifest.uri, format!("{base}/manifest.json"));
    assert_eq!(out.step.kind, AssetKind::BrepPart);
    assert_eq!(out.gcode_artifact.kind, AssetKind::Generic);
    assert_eq!(out.manifest.kind, AssetKind::Generic);
    for (art, bytes) in [
        (&out.step, out.step_bytes.as_slice()),
        (&out.gcode_artifact, out.gcode.as_bytes()),
        (&out.manifest, out.manifest_json.as_bytes()),
    ] {
        let rec = db.get_by_uri(&art.uri).expect("published");
        assert_eq!(rec.id, art.asset_id);
        assert_eq!(rec.payload.as_slice(), bytes);
        assert_eq!(art.byte_len, bytes.len());
        assert_eq!(art.sha256, sha256_hex(bytes));
        assert_eq!(art.sha256.len(), 64);
        assert_eq!(rec.metadata.get("sha256"), Some(&art.sha256));
        assert_eq!(rec.version, 1);
    }
    assert_eq!(
        db.dependencies(out.gcode_artifact.asset_id),
        vec![out.step.asset_id]
    );
    let mut manifest_deps = db.dependencies(out.manifest.asset_id);
    manifest_deps.sort();
    let mut expected = vec![out.step.asset_id, out.gcode_artifact.asset_id];
    expected.sort();
    assert_eq!(manifest_deps, expected);

    let m = &out.manifest_json;
    assert!(m.contains("\"schema\": \"forge.cad.sketch_cam.v1\""));
    assert!(m.contains("\"solved_dims_mm\": [80.000000, 50.000000, 6.000000]"));
    assert!(m.contains(&out.step.sha256));
    assert!(m.contains(&out.gcode_artifact.sha256));
    assert!(m.contains("\"status\": \"fully_constrained\""));
}

#[test]
fn pipeline_is_deterministic_and_republish_is_idempotent() {
    let spec = plate();
    let (a, _) = run(&spec);
    let (b, _) = run(&spec);
    assert_eq!(a.step_bytes, b.step_bytes);
    assert_eq!(a.gcode, b.gcode);
    assert_eq!(a.manifest_json, b.manifest_json);
    assert_eq!(a.step.sha256, b.step.sha256);
    assert_eq!(a.gcode_artifact.sha256, b.gcode_artifact.sha256);
    assert_eq!(a.manifest.sha256, b.manifest.sha256);
    assert_eq!(a, b);

    let mut db = AssetDb::new();
    let first = run_sketch_to_cam_pipeline(&spec, &mut db).expect("first");
    let second = run_sketch_to_cam_pipeline(&spec, &mut db).expect("second");
    assert_eq!(first, second);
    assert_eq!(db.asset_count(), 3);
    assert_eq!(db.get_by_uri(&first.gcode_artifact.uri).unwrap().version, 1);
}

#[test]
fn parametric_edit_updates_area_step_and_gcode_extents() {
    let mut db = AssetDb::new();
    let base = run_sketch_to_cam_pipeline(&plate(), &mut db).expect("base");

    let mut edited = plate();
    edited.width_mm = 120.0;
    edited.height_mm = 70.0;
    edited.pocket.center_x_mm = 50.0;
    edited.pocket.center_y_mm = 35.0;
    edited.holes = vec![HoleSpec {
        x_mm: 105.0,
        y_mm: 35.0,
    }];
    let out = run_sketch_to_cam_pipeline(&edited, &mut db).expect("edited");

    assert_close(out.sketch.width_mm, 120.0, 1e-9, "edited width");
    assert_close(out.sketch.height_mm, 70.0, 1e-9, "edited height");
    assert_close(out.sketch.outer_area_mm2, 8400.0, 1e-6, "edited area");
    assert_close(out.sketch.top_face_area_mm2, 7800.0, 1e-6, "edited face");
    assert!(out.sketch.outer_area_mm2 > base.sketch.outer_area_mm2);

    let step = std::str::from_utf8(&out.step_bytes).unwrap();
    assert!(step.contains("PARAMETRIC_DIMS_M=(0.120000,0.070000,0.006000)"));
    assert!(!step.contains("PARAMETRIC_DIMS_M=(0.080000"));
    assert_ne!(out.step.sha256, base.step.sha256);

    assert_close(out.gcode_extents_mm[0], -3.0, 1e-6, "edited min x");
    assert_close(out.gcode_extents_mm[1], -3.0, 1e-6, "edited min y");
    assert_close(out.gcode_extents_mm[2], 123.0, 1e-6, "edited max x");
    assert_close(out.gcode_extents_mm[3], 73.0, 1e-6, "edited max y");
    assert!(out.gcode.contains("X123.00000"));
    assert!(!base.gcode.contains("X123.00000"));
    assert_ne!(out.gcode_artifact.sha256, base.gcode_artifact.sha256);
    assert!(out.backplot.removed_volume_mm3 > base.backplot.removed_volume_mm3);

    // Same URIs are re-published as a new version.
    assert_eq!(db.asset_count(), 3);
    assert_eq!(out.step.asset_id, base.step.asset_id);
    let rec = db.get_by_uri(&out.step.uri).unwrap();
    assert_eq!(rec.version, 2);
    assert_eq!(rec.payload.as_slice(), out.step_bytes.as_slice());
    assert_eq!(db.get_by_uri(&out.manifest.uri).unwrap().version, 2);
}

fn rejects(spec: &SketchPlateSpec, needle: &str) {
    let mut db = AssetDb::new();
    let err = run_sketch_to_cam_pipeline(spec, &mut db).expect_err("must reject");
    assert!(err.contains(needle), "error {err:?} missing {needle:?}");
    assert_eq!(db.asset_count(), 0, "nothing published on failure");
    let err = build_and_solve_sketch(spec).expect_err("sketch must reject");
    assert!(
        err.contains(needle),
        "sketch error {err:?} missing {needle:?}"
    );
}

#[test]
fn invalid_specs_fail_closed() {
    let mut s = plate();
    s.width_mm = 0.0;
    rejects(&s, "width_mm must be > 0");

    let mut s = plate();
    s.height_mm = f64::NAN;
    rejects(&s, "height_mm must be finite");

    let mut s = plate();
    s.thickness_mm = f64::INFINITY;
    rejects(&s, "thickness_mm must be finite");

    let mut s = plate();
    s.pocket.depth_mm = -1.0;
    rejects(&s, "pocket.depth_mm must be > 0");

    let mut s = plate();
    s.pocket.width_mm = 75.0;
    rejects(&s, "does not fit inside");

    let mut s = plate();
    s.pocket.center_y_mm = 45.0;
    rejects(&s, "does not fit inside");

    let mut s = plate();
    s.pocket.depth_mm = 6.0;
    rejects(&s, "blind pocket");

    let mut s = plate();
    s.tool_diameter_mm = 20.0;
    rejects(&s, "tool diameter 20 must be < pocket width 20");

    let mut s = plate();
    s.tool_diameter_mm = 25.0;
    rejects(&s, "must be < pocket width");

    let mut s = plate();
    s.part_name = "bad/name".into();
    rejects(&s, "part_name");

    let mut s = plate();
    s.part_name.clear();
    rejects(&s, "part_name");

    let mut s = plate();
    s.feed_rate_mm_min = 0.0;
    rejects(&s, "feed_rate_mm_min must be > 0");

    let mut s = plate();
    s.stepdown_mm = 10.0;
    rejects(&s, "stepdown_mm");

    let mut s = plate();
    s.holes.push(HoleSpec {
        x_mm: 79.0,
        y_mm: 25.0,
    });
    rejects(&s, "edge wall");

    let mut s = plate();
    s.holes.push(HoleSpec {
        x_mm: 54.0,
        y_mm: 25.0,
    });
    rejects(&s, "of the pocket");

    let mut s = plate();
    s.holes = vec![
        HoleSpec {
            x_mm: 70.0,
            y_mm: 10.0
        };
        MAX_HOLES + 1
    ];
    rejects(&s, "at most");
}
