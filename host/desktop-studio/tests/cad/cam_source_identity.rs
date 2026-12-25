//! Independent geometry and provenance checks on virtual CAM fixtures.
//! These exercise existing Studio routes without a machine interface.

use crate::scratch;

use assemblies_drawings::{BillOfMaterials, PartId};
use asset_db::{AssetDb, sha256_hex};
use brep_kernel::occt_native::OcctSurfaceKind;
use cam::{BrepCamOptions, ToolMove, parse_gcode_rs274};
use desktop_studio::{
    DesktopStudioApp,
    cad_assembly_bom_bridge::{CadAssemblyBridgeSpec, run_cad_assembly_bom_bridge},
    cad_sketch_cam::{
        HoleSpec, PocketSpec, SKETCH_RESIDUAL_TOL, SketchPlateSpec, run_sketch_to_cam_pipeline,
    },
    cad_workspace::{CadWorkspace, CamPlanMode, OcctBrepPreset, parse_binary_stl_metrics},
    studio_shell::CadStudioState,
};
use std::{f64::consts::PI, fs, path::PathBuf};

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        Self(scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "cam-source",
        ))
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn close(value: f64, expected: f64, tol: f64) {
    assert!(
        (value - expected).abs() <= tol,
        "{value} vs {expected} ± {tol}"
    );
}

#[derive(Debug, Default, PartialEq)]
struct Record {
    feed: Vec<[f64; 3]>,
    holes: Vec<[f64; 3]>,
}

// Start at the published bytes, never the plan's operation list or cached extents.
fn readback(text: &str) -> Record {
    let parsed = parse_gcode_rs274(text).unwrap();
    assert!(parsed.metric_mm && parsed.absolute_mode && parsed.has_program_end);
    let mut out = Record::default();
    for m in parsed.moves {
        match m {
            ToolMove::Linear { x, y, z, .. }
            | ToolMove::ArcCw { x, y, z, .. }
            | ToolMove::ArcCcw { x, y, z, .. } => out.feed.push([x, y, z]),
            ToolMove::DrillStandard { x, y, z, .. } | ToolMove::DrillPeck { x, y, z, .. } => {
                out.holes.push([x, y, z])
            }
            _ => {}
        }
    }
    assert!(!out.feed.is_empty());
    out
}

// A contour offset by one tool radius, at the selected datum and depth.
// The writer rounds coordinates to 5 decimals. Keep source precision until here.
fn check_rectangle(record: &Record, lo: [f64; 2], hi: [f64; 2], bottom: f64) {
    let mut corners = [false; 4];
    let tol = 0.0000051;
    let mut min_z = f64::INFINITY;
    for &[x, y, z] in &record.feed {
        assert!(x >= lo[0] - tol && x <= hi[0] + tol && y >= lo[1] - tol && y <= hi[1] + tol);
        min_z = min_z.min(z);
        if (z - bottom).abs() <= tol {
            for (i, xx) in [lo[0], hi[0]].into_iter().enumerate() {
                for (j, yy) in [lo[1], hi[1]].into_iter().enumerate() {
                    corners[i * 2 + j] |= (x - xx).abs() <= tol && (y - yy).abs() <= tol;
                }
            }
        }
    }
    assert_eq!(corners, [true; 4]);
    close(min_z, bottom, tol);
}

#[test]
fn offline_preset_uses_dimensions_and_a_conditional_pocket_while_study_has_its_own_source() {
    let dir = Scratch::new();
    let path = dir.0.join("preset.nc.txt");
    let mesh = dir.0.join("preset.stl");
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.run_script_text("switch_mode cad").unwrap();
    let dims = [0.24_f32, 0.01375, 0.0435];
    app.workspace.interactive.cad = CadStudioState {
        solid_kind_idx: 0,
        dims_m: dims,
        fillet_r_m: 0.001,
        ..Default::default()
    };
    let [w, h, d] = dims.map(|v| f64::from(v) * 1000.);
    let preset = |app: &mut DesktopStudioApp| {
        let (_, text) = app.export_cad_gcode_to_path(&path).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
        let ctx = &app.workspace.context;
        let uri = format!(
            "cad://cam/{}.nc",
            app.workspace.interactive.cad.solid_name()
        );
        let rec = ctx.doc.db.get_by_uri(&uri).unwrap();
        assert_eq!(ctx.selected_uri.as_deref(), Some(uri.as_str()));
        assert_eq!(rec.payload.as_slice(), text.as_bytes());
        assert_eq!(rec.metadata["unit"], "mm");
        readback(&text)
    };
    let solid = |app: &mut DesktopStudioApp| {
        app.export_cad_stl_to_path(&mesh).unwrap();
        let data = fs::read(&mesh).unwrap();
        let (_, volume, lo, hi) = parse_binary_stl_metrics(&data).unwrap();
        for i in 0..3 {
            close(hi[i] - lo[i], f64::from(dims[i]), 1e-7);
        }
        volume.abs()
    };
    let v0 = solid(&mut app);
    let first = preset(&mut app);
    // The preset starts in metres, Y up. The dimensional CAM route uses the
    // XZ footprint, a 12 mm datum and only part of the vertical dimension.
    check_rectangle(&first, [9., 9.], [w + 15., d + 15.], -0.2 * h);
    assert!(first.holes.is_empty());
    assert!(first.feed.iter().any(|[x, y, z]| *x > 12.
        && *x < w + 12.
        && *y > 12.
        && *y < d + 12.
        && *z < 0.));
    app.workspace.interactive.cad.fillet_r_m = 0.002;
    let v1 = solid(&mut app);
    assert!((v0 - v1).abs() > 1e-10);
    assert_eq!(
        first,
        preset(&mut app),
        "fillet is absent from the dimensional plan"
    );
    app.workspace.interactive.cad.dims_m[2] = 0.0315;
    let narrow = preset(&mut app);
    let depth = f64::from(0.0315_f32) * 1000.;
    check_rectangle(&narrow, [9., 9.], [w + 15., depth + 15.], -0.2 * h);
    assert!(!narrow.feed.iter().any(|[x, y, z]| *x > 12.
        && *x < w + 12.
        && *y > 12.
        && *y < depth + 12.
        && *z < 0.));

    let prior = fs::read(&path).unwrap();
    let bundle = dir.0.join("study");
    app.run_script_text(&format!(
        "study_new\nstudy_edit 150.25 45.5 26 1.125 cantilever aluminum\n\
         study_cam 9.25 15.5\nstudy_cam_export {}",
        bundle.display()
    ))
    .unwrap();
    let err = app.export_cad_gcode_to_path(&path).unwrap_err();
    assert!(err.contains("Study CAM"));
    assert_eq!(fs::read(path).unwrap(), prior);
    let text = fs::read_to_string(bundle.join("simulation.nc.txt")).unwrap();
    assert!(text.contains("SIMULATION ONLY - NOT FOR MACHINERY"));
    let study = app.study_project().unwrap();
    assert!(text.contains(&sha256_hex(&study.encode().unwrap())));
    assert!(text.contains(&sha256_hex(study.step_bytes())));
    let observed = readback(&text);
    check_rectangle(&observed, [6.25, 12.5], [162.5, 64.], -26.);
    assert!(observed.holes.is_empty());
}

fn plate() -> SketchPlateSpec {
    SketchPlateSpec {
        part_name: "fixture_plate".into(),
        width_mm: 80.5,
        height_mm: 50.25,
        thickness_mm: 6.5,
        pocket: PocketSpec {
            center_x_mm: 33.75,
            center_y_mm: 21.75,
            width_mm: 28.5,
            height_mm: 19.,
            depth_mm: 2.5,
        },
        holes: vec![
            HoleSpec {
                x_mm: 67.75,
                y_mm: 10.5,
            },
            HoleSpec {
                x_mm: 68.25,
                y_mm: 40.5,
            },
        ],
        min_wall_mm: 3.,
        tool_diameter_mm: 4.,
        stepdown_mm: 2.,
        feed_rate_mm_min: 600.,
    }
}

// The sketch bridge publishes a six-face envelope in metres. Read the point
// entities themselves, independently of the PARAMETRIC_DIMS_M comment.
fn check_step_envelope(bytes: &[u8]) {
    let text = std::str::from_utf8(bytes).unwrap();
    assert!(text.contains("SI_UNIT($,.METRE.)"));
    assert_eq!(text.matches("=ADVANCED_FACE(").count(), 6);
    assert_eq!(text.matches("=VERTEX_POINT(").count(), 8);
    assert!(!text.contains("CYLINDRICAL_SURFACE"));
    let mut corners = [false; 8];
    for line in text.lines() {
        if let Some((_, args)) = line.split_once("=CARTESIAN_POINT('',(") {
            let values: Vec<f64> = args
                .strip_suffix("));")
                .unwrap()
                .split(',')
                .map(|s| s.parse::<f64>().unwrap() * 1000.)
                .collect();
            assert_eq!(values.len(), 3);
            if values == [0.; 3] {
                continue;
            }
            let mut index = 0;
            for (i, span) in [80.5, 50.25, 6.5].into_iter().enumerate() {
                close(values[i].abs(), span / 2., 1e-9);
                index |= usize::from(values[i] > 0.) << i;
            }
            corners[index] = true;
        }
    }
    assert_eq!(corners, [true; 8]);
}

#[test]
fn offline_solved_sketch_holes_change_the_published_path_but_leave_the_step_blank_alone() {
    let mut spec = plate();
    let mut db = AssetDb::new();
    let before = run_sketch_to_cam_pipeline(&spec, &mut db).unwrap();
    let sketch = &before.sketch;
    assert_eq!(sketch.status, "fully_constrained");
    assert_eq!(
        (sketch.rank, sketch.unknowns, sketch.equations, sketch.dof),
        (16, 16, 16, 0)
    );
    assert!(sketch.max_residual <= SKETCH_RESIDUAL_TOL);
    let expected = [
        [0., 0.],
        [80.5, 0.],
        [80.5, 50.25],
        [0., 50.25],
        [19.5, 12.25],
        [48., 12.25],
        [48., 31.25],
        [19.5, 31.25],
    ];
    assert_eq!(sketch.points.len(), expected.len());
    for (point, want) in sketch.points.iter().zip(expected) {
        close(point[0], want[0], 1e-7);
        close(point[1], want[1], 1e-7);
    }
    check_step_envelope(&before.step_bytes);
    let initial = readback(&before.gcode);
    check_rectangle(&initial, [-2., -2.], [82.5, 52.25], -6.5);
    assert_eq!(initial.holes, [[67.75, 10.5, -6.5], [68.25, 40.5, -6.5]]);
    let pocket = Record {
        feed: initial
            .feed
            .iter()
            .copied()
            .filter(|[x, y, _]| (0.0..80.5).contains(x) && (0.0..50.25).contains(y))
            .collect(),
        ..Default::default()
    };
    check_rectangle(&pocket, [21.5, 14.25], [46., 29.25], -2.5);

    spec.holes[0].x_mm = 61.75;
    let moved = run_sketch_to_cam_pipeline(&spec, &mut db).unwrap();
    assert_eq!(before.step_bytes, moved.step_bytes);
    assert_ne!(before.gcode, moved.gcode);
    let path = db.get_by_uri(&before.gcode_artifact.uri).unwrap().clone();
    assert_eq!(path.id, before.gcode_artifact.asset_id);
    assert_eq!(path.payload.as_slice(), moved.gcode.as_bytes());
    assert!(
        moved
            .manifest_json
            .contains(&sha256_hex(path.payload.as_slice()))
    );
    assert!(
        !moved
            .manifest_json
            .contains(&sha256_hex(before.gcode.as_bytes()))
    );
    assert_eq!(db.dependencies(path.id), vec![moved.step.asset_id]);
    let updated = readback(std::str::from_utf8(path.payload.as_slice()).unwrap());
    assert_eq!(initial.feed, updated.feed);
    assert_eq!(updated.holes, [[61.75, 10.5, -6.5], [68.25, 40.5, -6.5]]);
    close(
        moved.backplot.removed_volume_mm3,
        before.backplot.removed_volume_mm3,
        1e-6,
    );

    let prior = [&moved.step, &moved.gcode_artifact, &moved.manifest]
        .map(|art| db.get_by_uri(&art.uri).unwrap().clone());
    for (x, y, reason) in [
        (4.5, 10.5, "edge wall"),
        (30., 20., "pocket"),
        (68.25, 40.5, "closer"),
    ] {
        spec.holes[0] = HoleSpec { x_mm: x, y_mm: y };
        let err = run_sketch_to_cam_pipeline(&spec, &mut db).unwrap_err();
        assert!(err.contains(reason), "{err}");
        for asset in &prior {
            assert_eq!(db.get_by_uri(&asset.uri), Some(asset));
        }
    }
}

#[test]
fn offline_assembly_instances_keep_their_own_dimensions_and_asset_references() {
    let mut db = AssetDb::new();
    let plate = plate();
    let sketch = run_sketch_to_cam_pipeline(&plate, &mut db).unwrap();
    let original = db.get_by_uri(&sketch.gcode_artifact.uri).unwrap().clone();
    let mut spec = CadAssemblyBridgeSpec {
        assembly_name: plate.part_name,
        housing_length_mm: 132.5,
        housing_width_mm: 54.25,
        base_thickness_mm: 14.5,
        ..Default::default()
    };
    // A matching name does not connect sketch STEP to this independent example.
    let mut previous: Option<String> = None;
    for thickness in [12.25, 14.25] {
        spec.wall_thickness_mm = thickness;
        let dir = Scratch::new();
        let report = run_cad_assembly_bom_bridge(&spec, &dir.0, &mut db).unwrap();
        let csv = fs::read_to_string(&report.bom_artifact.path).unwrap();
        let rows = BillOfMaterials::parse_csv(&csv).unwrap();
        let base = rows.iter().find(|row| row.part_ids == [PartId(1)]).unwrap();
        assert_eq!(base.envelope_mm, [132.5, 54.25, 14.5]);
        let walls = rows
            .iter()
            .find(|row| row.part_ids == [PartId(2), PartId(3)])
            .unwrap();
        assert_eq!(walls.quantity, 2);
        assert_eq!(walls.envelope_mm, [thickness, 54.25, 45.]);
        close(walls.total_volume_mm3, 2. * thickness * 54.25 * 45., 1e-6);
        close(
            report.solved_poses[&PartId(3)].translation[0],
            132.5 - thickness,
            1e-6,
        );
        close(
            report.solved_poses[&PartId(4)].translation[0],
            thickness,
            1e-6,
        );
        let digest = sha256_hex(csv.as_bytes());
        let json = fs::read_to_string(&report.report_artifact.path).unwrap();
        assert!(json.contains(&digest));
        if let Some(old) = previous {
            assert!(!json.contains(&old));
        }
        previous = Some(digest);
        let bom = report.bom_artifact.asset_id;
        let drawing = report.dxf_artifact.asset_id;
        assert!(db.dependencies(bom).is_empty());
        assert_eq!(db.dependencies(drawing), vec![bom]);
        let deps = db.dependencies(report.report_artifact.asset_id);
        assert!(deps.len() == 2 && deps.contains(&bom) && deps.contains(&drawing));
        assert_eq!(db.get_by_uri(&original.uri), Some(&original));
    }
}

fn plate_paths(ws: &CadWorkspace, [w, d, h]: [f64; 3], fillet: f64, hole: f64) -> (Record, Record) {
    let mass = ws.mass_properties().unwrap();
    for (i, extent) in [w, d, h].into_iter().enumerate() {
        close(mass.bbox_min[i], 0., 1e-5);
        close(mass.bbox_max[i], extent, 1e-5);
    }
    let inset = 0.16 * d;
    let expected_area =
        w * d - (4. - PI) * fillet.powi(2) - PI * (inset.powi(2) + 4. * hole.powi(2));
    close(mass.volume_mm3, expected_area * h, 1e-4);

    let options = BrepCamOptions {
        top_stock_allowance_mm: 0.,
        ..Default::default()
    };
    let fixed = ws
        .export_cam_gcode_with_mode(&options, CamPlanMode::FixedContourPocket)
        .unwrap();
    let derived = ws.export_cam_gcode(&options).unwrap();
    assert_eq!(fixed.mode, CamPlanMode::FixedContourPocket);
    assert_eq!(derived.mode, CamPlanMode::BrepDerived);
    assert_eq!(fixed.part_id, ws.part_id());
    assert_eq!(derived.part_id, ws.part_id());
    let simple = readback(&fixed.plan.gcode);
    check_rectangle(&simple, [9., 9.], [w + 15., d + 15.], -0.2 * h);
    assert!(simple.holes.is_empty());
    let detailed = readback(&derived.plan.gcode);
    close(derived.plan.tool.diameter_mm, hole * 2., 1e-6);
    assert_eq!(detailed.holes.len(), 4);
    let faces = ws.shape().unwrap().inspect_faces().unwrap();
    for x in [inset, w - inset] {
        for y in [inset, d - inset] {
            assert!(faces.iter().any(|f| {
                matches!(f.surface, OcctSurfaceKind::Cylinder {
                    origin, radius, is_internal: true, ..
                } if (radius - hole).abs() < 1e-6 && (origin[0] - x).hypot(origin[1] - y) < 1e-6)
            }));
            assert!(
                detailed.holes.iter().any(|[a, b, z]| (a - x).abs() < 1e-5
                    && (b - y).abs() < 1e-5
                    && z.abs() < 1e-5)
            );
        }
    }
    // Check the central bore independently of the four drill records. Evaluate
    // its full-depth feed endpoints after applying the virtual cutter radius.
    let bore = detailed
        .feed
        .iter()
        .filter(|[x, y, z]| z.abs() < 1e-5 && (x - w / 2.).hypot(y - d / 2.) < inset)
        .map(|[x, y, _]| (x - w / 2.).hypot(y - d / 2.) + hole)
        .reduce(f64::max)
        .expect("bore feeds");
    close(bore, inset, 0.1);
    (simple, detailed)
}

#[test]
fn occt_fixed_bounds_omit_fillet_and_hole_edits_while_the_derived_plate_follows_them() {
    let studio = CadStudioState {
        dims_m: [0.08, 0.012, 0.05],
        fillet_r_m: 0.001,
        ..Default::default()
    };
    let [w, h, d] = studio.dims_m.map(|v| f64::from(v) * 1000.);
    let mut ws =
        CadWorkspace::from_occt_brep_preset(OcctBrepPreset::BossFlangedPlate, &studio).unwrap();
    let r0 = f64::from(studio.fillet_r_m) * 1000.;
    let hole = 0.055 * d;
    let (fixed, first) = plate_paths(&ws, [w, d, h], r0, hole);
    let corner = |path: &Record| {
        path.feed
            .iter()
            .filter(|p| p[2].abs() < 1e-5)
            .map(|[x, y, _]| x.hypot(*y))
            .reduce(f64::min)
            .unwrap()
    };
    ws.edit_named_dimension("fillet_r", 2.5).unwrap();
    let (fixed_round, round) = plate_paths(&ws, [w, d, h], 2.5, hole);
    assert_eq!(fixed, fixed_round);
    assert_eq!(first.holes, round.holes);
    assert!(corner(&round) + 0.2 < corner(&first));
    ws.edit_named_dimension("hole_r", 2.).unwrap();
    let (fixed_small, small) = plate_paths(&ws, [w, d, h], 2.5, 2.);
    assert_eq!(fixed, fixed_small);
    assert_eq!(small.holes, round.holes);
    assert_ne!(small.feed, round.feed);
    ws.undo().unwrap();
    assert_eq!(plate_paths(&ws, [w, d, h], 2.5, hole), (fixed, round));
}
