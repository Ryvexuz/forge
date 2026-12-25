//! W10-I: open CAD solid -> voxel tetrahedral mesh -> linear static FEM adapter tests.

#[path = "../../src/live_adapters/cad_solid.rs"]
mod cad_solid;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command as Process;
use std::sync::atomic::{AtomicU64, Ordering};

use assemblies_drawings::BrepMeshData;
use asset_db::AssetDb;
use cad_solid::{
    BoxSide, CAD_SOLID_FEM_SCHEMA, CadSolidFemError, CadSolidFemSpec, CadSurface, Load,
    OpenCadPart, Region, Support, run_cad_surface_fem, run_open_cad_part_fem, solve_cad_surface,
    tessellate_open_part,
};
use desktop_studio::cad_workspace::{
    ActiveCadPart, CadWorkspace, DeferredCadPart, is_occt_available,
};
use fem::Vec3;
use fem::voxel_mesh::{SURFACE_STRESS_NOTE, VoxelMeshError, VoxelResolution};
use foundation::json::{JsonValue, parse_json};
use foundation::sha256::sha256_hex;
use parametric_cad::history::Command;
use parametric_cad::model::{
    DimensionAxis, ExtrudeSpec, FeatureId, FeatureKind, FeatureNode, SketchConstraint, SketchPlane,
    SketchPoint, SketchSegment, SketchSpec,
};
use parametric_cad::occt::{FLANGE_EXTRUDE_ID, FlangedBracketParams};
use parametric_cad::settings::ParametricConfig;
use parametric_cad::transaction::PartSession;

const SKETCH: FeatureId = FeatureId(1);
const EXTRUDE: FeatureId = FeatureId(2);
const YOUNGS_PA: f64 = 70.0e9;

static DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let id = DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("forge_live_cad_solid_{}_{id}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp test dir");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .expect("read directory")
        .map(|e| e.expect("dir entry").file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// A `length` x `width` x `height` mm bar with editable dimensions, built without OCCT.
fn bar_session(length: f64, width: f64, height: f64) -> PartSession {
    let corners = [(0.0, 0.0), (length, 0.0), (length, width), (0.0, width)];
    let dimension = |name: &str, p1, p2, axis, value_mm| SketchConstraint::NamedDimension {
        name: name.to_owned(),
        p1,
        p2,
        axis,
        value_mm,
    };
    let sketch = SketchSpec {
        plane: SketchPlane::XY,
        points: (0..)
            .zip(corners)
            .map(|(id, (x, y))| SketchPoint { id, x, y })
            .collect(),
        segments: (0..4)
            .map(|id| SketchSegment {
                id,
                start: id,
                end: (id + 1) % 4,
            })
            .collect(),
        constraints: vec![
            SketchConstraint::FixedPoint {
                point: 0,
                x: 0.0,
                y: 0.0,
            },
            SketchConstraint::Horizontal { p1: 0, p2: 1 },
            dimension("length", 0, 1, DimensionAxis::X, length),
            SketchConstraint::Vertical { p1: 1, p2: 2 },
            dimension("width", 1, 2, DimensionAxis::Y, width),
            SketchConstraint::Horizontal { p1: 3, p2: 2 },
            SketchConstraint::Vertical { p1: 0, p2: 3 },
        ],
    };
    let extrude = ExtrudeSpec {
        sketch: SKETCH,
        base_solid: None,
        attach_face: None,
        height_mm: height,
        height_dim_name: Some("height".to_owned()),
        direction_sign: 1,
    };
    let mut session = PartSession::new(ParametricConfig::default_config().unwrap()).unwrap();
    for (id, kind) in [
        (SKETCH, FeatureKind::Sketch(sketch)),
        (EXTRUDE, FeatureKind::Extrude(extrude)),
    ] {
        session
            .apply_command(Command::AddFeature(FeatureNode { id, kind }))
            .expect("add feature");
    }
    session
}

/// Triangulates the session's pure-Rust B-rep solid.
fn bar_surface(session: &PartSession) -> CadSurface {
    let solid = session.final_solid().expect("solid");
    let mesh = BrepMeshData::from_brep_solid(solid).expect("triangulate solid");
    CadSurface {
        part_id: "bar".to_owned(),
        vertices_mm: mesh
            .vertices
            .iter()
            .map(|p| Vec3::new(p[0], p[1], p[2]))
            .collect(),
        triangles: mesh
            .triangles
            .iter()
            .map(|t| t.map(|i| i as usize))
            .collect(),
        cad_volume_mm3: Some(solid.mass_properties().unwrap().volume_mm3),
        part_revision: Some(session.revision()),
    }
}

/// Clamped at x min, pulled or bent at x max.
fn cantilever_spec(force_n: [f64; 3]) -> CadSolidFemSpec {
    CadSolidFemSpec {
        name: "bar_run".to_owned(),
        resolution: VoxelResolution::CellSize(5.0),
        material_name: "Aluminium".to_owned(),
        youngs_pa: YOUNGS_PA,
        poisson: 0.33,
        supports: vec![Support::clamp("wall", Region::Side(BoxSide::XMin))],
        loads: vec![Load {
            name: "tip".to_owned(),
            region: Region::Side(BoxSide::XMax),
            force_n,
        }],
    }
}

fn assert_close(actual: f64, expected: f64, rel: f64, what: &str) {
    assert!(
        (actual - expected).abs() <= rel * expected.abs(),
        "{what}: expected {expected:e}, got {actual:e}"
    );
}

fn field<'a>(root: &'a JsonValue, path: &[&str]) -> &'a JsonValue {
    path.iter().fold(root, |v, key| {
        v.as_object()
            .and_then(|o| o.get(*key))
            .unwrap_or_else(|| panic!("report is missing {path:?}"))
    })
}

fn float(root: &JsonValue, path: &[&str]) -> f64 {
    match field(root, path) {
        JsonValue::Float(v) => *v,
        JsonValue::Int(v) => *v as f64,
        other => panic!("{path:?} is not a number: {other:?}"),
    }
}

fn string<'a>(root: &'a JsonValue, path: &[&str]) -> &'a str {
    match field(root, path) {
        JsonValue::String(s) => s,
        other => panic!("{path:?} is not a string: {other:?}"),
    }
}

/// How the host will hand the open part to the adapter.
fn open_part(active: &ActiveCadPart) -> OpenCadPart<'_> {
    OpenCadPart {
        part_id: active.part_id(),
        session: active.as_live().map(CadWorkspace::occt_session),
        lin_deflection_mm: active.tess_lin_deflection_mm(),
        ang_deflection_rad: active.tess_ang_deflection_rad(),
    }
}

fn deferred_part() -> ActiveCadPart {
    let pcad = bar_session(100.0, 20.0, 10.0).save_to_string().unwrap();
    ActiveCadPart::deferred(DeferredCadPart::from_pcad_str("bar", None, &pcad, 0.1, 0.3).unwrap())
}

/// Runs and checks that the refusal wrote and registered nothing.
fn refused(surface: &CadSurface, spec: &CadSolidFemSpec) -> CadSolidFemError {
    let dir = TempDir::new();
    let mut db = AssetDb::new();
    let error = run_cad_surface_fem(surface, spec, &dir.0, &mut db).expect_err("must be refused");
    assert!(entries(&dir.0).is_empty(), "{error}");
    assert_eq!(db.asset_count(), 0, "{error}");
    error
}

#[test]
fn axial_bar_matches_hand_calculation() {
    let surface = bar_surface(&bar_session(100.0, 20.0, 10.0));
    let mut spec = cantilever_spec([1000.0, 0.0, 0.0]);
    // Without lateral contraction the clamp does not disturb the uniform stress state.
    spec.poisson = 0.0;
    let solution = solve_cad_surface(&surface, &spec).unwrap();

    let area_m2 = 0.02 * 0.01;
    assert_close(
        solution.max_displacement_m,
        1000.0 * 0.1 / (YOUNGS_PA * area_m2),
        1e-9,
        "elongation",
    );
    assert_close(solution.peak_von_mises_pa, 1000.0 / area_m2, 1e-9, "stress");
    assert_close(solution.loads[0].area_mm2, 200.0, 1e-12, "loaded area");
    assert!(solution.voxel.relative_volume_error < 1e-12);
    assert_close(solution.mesh.volume(), 0.1 * area_m2, 1e-12, "mesh volume");
}

#[test]
fn reactions_balance_loads_per_support() {
    let surface = bar_surface(&bar_session(100.0, 20.0, 10.0));
    let mut spec = cantilever_spec([30.0, -40.0, -500.0]);
    spec.supports
        .push(Support::clamp("far_wall", Region::Side(BoxSide::XMax)));
    spec.loads = vec![
        Load {
            name: "middle".to_owned(),
            region: Region::Box {
                min_mm: [40.0, 0.0, 10.0],
                max_mm: [60.0, 20.0, 10.0],
            },
            force_n: [30.0, -40.0, -500.0],
        },
        Load {
            name: "side".to_owned(),
            region: Region::Side(BoxSide::YMin),
            force_n: [0.0, 75.0, 0.0],
        },
    ];
    let solution = solve_cad_surface(&surface, &spec).unwrap();

    let total = [30.0, 35.0, -500.0];
    let applied = solution.elastic.applied_force;
    for (axis, applied) in [applied.x, applied.y, applied.z].into_iter().enumerate() {
        assert!((applied - total[axis]).abs() < 1e-6, "applied axis {axis}");
        let reaction: f64 = solution.supports.iter().map(|s| s.reaction_n[axis]).sum();
        assert!(
            (reaction + total[axis]).abs() < 1e-6,
            "axis {axis}: reaction {reaction} N against load {} N",
            total[axis]
        );
    }
    assert!(solution.elastic.relative_moment_residual < 1e-9);
    // The load sits at mid-span, so the walls share it about evenly.
    for support in &solution.supports {
        assert!((200.0..300.0).contains(&support.reaction_n[2]));
    }
    assert_close(solution.loads[0].area_mm2, 400.0, 1e-12, "box region area");
}

#[test]
fn editing_a_cad_dimension_changes_the_result() {
    let mut session = bar_session(100.0, 20.0, 10.0);
    let spec = cantilever_spec([0.0, 0.0, -100.0]);
    let before = solve_cad_surface(&bar_surface(&session), &spec).unwrap();
    session.edit_dimension(EXTRUDE, "height", 20.0).unwrap();
    let after = solve_cad_surface(&bar_surface(&session), &spec).unwrap();

    assert_close(before.mesh.volume(), 2.0e-5, 1e-12, "volume before");
    assert_close(after.mesh.volume(), 4.0e-5, 1e-12, "volume after");
    // Bending stiffness grows with the cube of the height; linear tets blur the exact factor.
    let ratio = before.max_displacement_m / after.max_displacement_m;
    assert!(ratio > 3.0, "displacement ratio {ratio}");
    assert!(after.peak_von_mises_pa < before.peak_von_mises_pa);
    // The z max side followed the edit.
    assert_eq!(after.max_displacement_at_mm[0], 100.0);
}

#[test]
fn artifacts_state_the_voxel_approximation_and_are_registered() {
    // An octahedron: every face is sloped, so the voxel boundary cannot follow it.
    let surface = CadSurface {
        part_id: "octahedron \"A\"".to_owned(),
        vertices_mm: [
            [10.0, 0.0, 0.0],
            [-10.0, 0.0, 0.0],
            [0.0, 10.0, 0.0],
            [0.0, -10.0, 0.0],
            [0.0, 0.0, 10.0],
            [0.0, 0.0, -10.0],
        ]
        .map(|[x, y, z]| Vec3::new(x, y, z))
        .to_vec(),
        triangles: vec![
            [0, 2, 4],
            [2, 1, 4],
            [1, 3, 4],
            [3, 0, 4],
            [2, 0, 5],
            [1, 2, 5],
            [3, 1, 5],
            [0, 3, 5],
        ],
        cad_volume_mm3: None,
        part_revision: None,
    };
    let mut spec = cantilever_spec([0.0, 0.0, -10.0]);
    spec.resolution = VoxelResolution::CellSize(1.9);
    spec.supports[0].region = Region::Box {
        min_mm: [-10.0, -10.0, -10.0],
        max_mm: [10.0, 10.0, -5.0],
    };
    spec.loads[0].region = Region::Box {
        min_mm: [-10.0, -10.0, 5.0],
        max_mm: [10.0, 10.0, 10.0],
    };
    let dir = TempDir::new();
    let out_dir = dir.0.join("new").join("out");
    let mut db = AssetDb::new();
    let run = run_cad_surface_fem(&surface, &spec, &out_dir, &mut db).unwrap();

    let voxel = &run.solution.voxel;
    assert!(voxel.relative_volume_error > 1e-4);
    assert_close(voxel.surface_volume, 4000.0 / 3.0, 1e-12, "input volume");

    let on_disk = fs::read(&run.report.path).unwrap();
    assert_eq!(on_disk, run.report_json.as_bytes());
    let json = parse_json(&run.report_json).unwrap();
    assert_eq!(string(&json, &["schema"]), CAD_SOLID_FEM_SCHEMA);
    let approximation = field(&json, &["mesh_approximation"]);
    assert_eq!(string(approximation, &["boundary"]), "stair_stepped");
    assert_eq!(
        string(approximation, &["surface_stress_note"]),
        SURFACE_STRESS_NOTE
    );
    assert_eq!(
        field(approximation, &["surface_stress_approximate"]),
        &JsonValue::Bool(true)
    );
    let statement = string(approximation, &["statement"]);
    for phrase in ["Voxel mesh approximation", "stair-stepped", "volume error"] {
        assert!(statement.contains(phrase), "{statement}");
    }
    assert!(statement.contains(&format!("{:.4}%", 100.0 * voxel.relative_volume_error)));
    assert_eq!(
        float(approximation, &["relative_volume_error"]),
        voxel.relative_volume_error
    );
    assert_eq!(
        float(approximation, &["voxel_volume_mm3"]),
        voxel.voxel_volume
    );
    assert_eq!(
        field(approximation, &["relative_volume_error_vs_exact_cad"]),
        &JsonValue::Null
    );

    let vtk = fs::read_to_string(&run.result_mesh.path).unwrap();
    let title = vtk.lines().nth(1).unwrap();
    assert!(title.contains("Voxel mesh approximation") && title.len() < 256);
    let nodes = run.solution.mesh.nodes.len();
    let tets = run.solution.mesh.tets.len();
    for section in [
        format!("\nPOINTS {nodes} double\n"),
        format!("\nCELLS {tets} {}\n", 5 * tets),
        format!("\nPOINT_DATA {nodes}\n"),
        format!("\nCELL_DATA {tets}\n"),
    ] {
        assert!(vtk.contains(&section), "missing {section:?}");
    }
    assert_eq!(vtk.lines().count(), 5 + 2 * nodes + 3 * tets + 7);

    assert_eq!(
        string(&json, &["result_mesh", "sha256"]),
        sha256_hex(vtk.as_bytes())
    );
    assert_eq!(db.asset_count(), 2);
    let record = db.get_by_uri(&run.report.uri).unwrap();
    assert_eq!(record.payload.as_slice(), on_disk);
    assert_eq!(
        db.dependencies(run.report.asset_id),
        [run.result_mesh.asset_id]
    );
    assert_eq!(
        entries(&out_dir),
        ["bar_run.cad_solid_fem.json", "bar_run.cad_solid_fem.vtk"]
    );
}

#[test]
fn output_is_deterministic() {
    let surface = bar_surface(&bar_session(100.0, 20.0, 10.0));
    let spec = cantilever_spec([5.0, 0.0, -100.0]);
    let run = || {
        let dir = TempDir::new();
        let run = run_cad_surface_fem(&surface, &spec, &dir.0, &mut AssetDb::new()).unwrap();
        (
            fs::read(&run.report.path).unwrap(),
            fs::read(&run.result_mesh.path).unwrap(),
        )
    };
    assert_eq!(run(), run());
}

#[test]
fn live_occt_part_is_meshed_and_follows_dimension_edits() {
    let params = FlangedBracketParams::default();
    if !is_occt_available() {
        // Without OCCT there is no live part to analyse; that refusal is the behaviour to check.
        let error = CadWorkspace::flanged_bracket("bracket", params)
            .err()
            .expect("a live part needs OCCT");
        assert!(error.contains("OCCT"), "{error}");
        assert_deferred_part_is_refused();
        return;
    }
    let mut spec = cantilever_spec([0.0, 0.0, -200.0]);
    spec.name = "bracket_run".to_owned();
    spec.resolution = VoxelResolution::CellSize(4.0);
    // The boss top, 30 mm above the base.
    spec.loads[0].region = Region::Side(BoxSide::ZMax);

    let mut active =
        ActiveCadPart::live(CadWorkspace::flanged_bracket("bracket", params).expect("bracket"));
    let dir = TempDir::new();
    let mut db = AssetDb::new();
    let before = run_open_cad_part_fem(&open_part(&active), &spec, &dir.0, &mut db).unwrap();

    let json = parse_json(&before.report_json).unwrap();
    assert_eq!(string(&json, &["cad", "part_id"]), "bracket");
    let exact = float(&json, &["cad", "exact_volume_mm3"]);
    assert_close(exact, params.analytic_volume_mm3(), 1e-6, "CAD volume");
    // Holes and boss are round, so the voxel volume must be off, and the report must say so.
    let error = float(&json, &["mesh_approximation", "relative_volume_error"]);
    assert!(error > 1e-6 && error < 0.1, "volume error {error}");
    assert!(
        string(&json, &["mesh_approximation", "statement"])
            .contains("against the exact CAD volume")
    );
    let reaction = before.solution.supports[0].reaction_n;
    for (r, expected) in reaction.into_iter().zip([0.0, 0.0, 200.0]) {
        assert!((r - expected).abs() < 1e-5, "reaction {reaction:?}");
    }

    active
        .as_live_mut()
        .unwrap()
        .edit_dimension(FLANGE_EXTRUDE_ID, "flange_t", 20.0)
        .unwrap();
    let after = run_open_cad_part_fem(&open_part(&active), &spec, &dir.0, &mut db).unwrap();
    assert!(after.solution.voxel.voxel_volume > 1.3 * before.solution.voxel.voxel_volume);
    assert!(after.solution.max_displacement_m < 0.6 * before.solution.max_displacement_m);
    // The rerun replaced both files and both records.
    assert_ne!(after.report.sha256, before.report.sha256);
    assert_eq!(
        fs::read(&after.report.path).unwrap(),
        after.report_json.as_bytes()
    );
    assert_eq!(entries(&dir.0).len(), 2);
    assert_eq!(db.asset_count(), 2);
}

fn assert_deferred_part_is_refused() -> String {
    let dir = TempDir::new();
    let mut db = AssetDb::new();
    let error = run_open_cad_part_fem(
        &open_part(&deferred_part()),
        &cantilever_spec([0.0, 0.0, -1.0]),
        &dir.0,
        &mut db,
    )
    .expect_err("a part without a live OCCT solid must be refused");
    assert!(
        matches!(&error, CadSolidFemError::OcctUnavailable { part_id, .. } if part_id == "bar"),
        "{error:?}"
    );
    assert!(entries(&dir.0).is_empty());
    assert_eq!(db.asset_count(), 0);
    let message = error.to_string();
    assert!(message.contains("no substitute geometry"), "{message}");
    message
}

#[test]
fn part_without_live_occt_solid_is_refused() {
    const CHILD: &str = "FORGE_TEST_LIVE_CAD_SOLID_OCCT_ABSENT";
    let message = assert_deferred_part_is_refused();
    if std::env::var_os(CHILD).is_some() {
        assert!(!is_occt_available(), "OCCT must be disabled in the child");
        assert!(message.contains("library is unavailable"), "{message}");
        println!("OCCT_ABSENT_REFUSED");
        return;
    }
    // The library is loaded once per process, so its absence needs a process of its own.
    let output = Process::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            &crate::child_test::exact(module_path!(), "part_without_live_occt_solid_is_refused"),
            "--nocapture",
        ])
        .env(CHILD, "1")
        .env("FORGE_OCCT_DIR", "__disabled_occt__")
        .env("FORGE_OCCT_BRIDGE_DIR", "__disabled_occt_bridge__")
        .output()
        .expect("spawn OCCT-absent child");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("OCCT_ABSENT_REFUSED"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn bad_tessellation_settings_are_refused() {
    if !is_occt_available() {
        assert_deferred_part_is_refused();
        return;
    }
    let active = ActiveCadPart::live(
        CadWorkspace::flanged_bracket("bracket", FlangedBracketParams::default()).unwrap(),
    );
    let mut part = open_part(&active);
    part.lin_deflection_mm = f64::NAN;
    let error = tessellate_open_part(&part).unwrap_err();
    assert!(
        matches!(&error, CadSolidFemError::Tessellation(m) if m.contains("bracket")),
        "{error:?}"
    );
}

#[test]
fn open_or_flipped_surfaces_are_refused() {
    let spec = cantilever_spec([0.0, 0.0, -100.0]);
    let closed = bar_surface(&bar_session(100.0, 20.0, 10.0));

    let mut open = closed.clone();
    open.triangles.pop();
    let error = refused(&open, &spec);
    assert!(
        matches!(
            error,
            CadSolidFemError::Mesh(VoxelMeshError::OpenSurface { .. })
        ),
        "{error:?}"
    );
    assert!(error.to_string().contains("surface is not closed"));

    let mut flipped = closed.clone();
    flipped.triangles[0].swap(0, 1);
    assert!(matches!(
        refused(&flipped, &spec),
        CadSolidFemError::Mesh(VoxelMeshError::InconsistentOrientation { .. })
    ));

    let mut empty = closed;
    empty.triangles.clear();
    assert_eq!(
        refused(&empty, &spec),
        CadSolidFemError::Mesh(VoxelMeshError::EmptySurface)
    );
}

#[test]
fn separate_bodies_are_refused() {
    let mut surface = bar_surface(&bar_session(20.0, 20.0, 10.0));
    let count = surface.vertices_mm.len();
    let copy: Vec<Vec3> = surface
        .vertices_mm
        .iter()
        .map(|&p| p + Vec3::new(40.0, 0.0, 0.0))
        .collect();
    surface.vertices_mm.extend(copy);
    let copy: Vec<[usize; 3]> = surface
        .triangles
        .iter()
        .map(|t| t.map(|i| i + count))
        .collect();
    surface.triangles.extend(copy);
    assert_eq!(
        refused(&surface, &cantilever_spec([1.0, 0.0, 0.0])),
        CadSolidFemError::DisconnectedMesh { bodies: 2 }
    );
}

#[test]
fn regions_that_select_nothing_are_refused() {
    let surface = bar_surface(&bar_session(100.0, 20.0, 10.0));
    let away = Region::Box {
        min_mm: [200.0, 0.0, 0.0],
        max_mm: [210.0, 20.0, 10.0],
    };
    // Interior nodes exist here, but a support has to act on the boundary.
    let interior = Region::Box {
        min_mm: [40.0, 9.0, 4.0],
        max_mm: [60.0, 11.0, 6.0],
    };
    for region in [away, interior] {
        let mut spec = cantilever_spec([0.0, 0.0, -100.0]);
        spec.supports[0].region = region;
        let error = refused(&surface, &spec);
        assert!(
            matches!(&error, CadSolidFemError::EmptyRegion { kind: "support", name, .. } if name == "wall"),
            "{error:?}"
        );
    }
    // Touches one row of nodes but contains no whole face.
    let edge = Region::Box {
        min_mm: [100.0, 0.0, 10.0],
        max_mm: [100.0, 20.0, 10.0],
    };
    for region in [away, edge] {
        let mut spec = cantilever_spec([0.0, 0.0, -100.0]);
        spec.loads[0].region = region;
        let error = refused(&surface, &spec);
        assert!(
            matches!(&error, CadSolidFemError::EmptyRegion { kind: "load", name, .. } if name == "tip"),
            "{error:?}"
        );
        assert!(error.to_string().contains("selects nothing"), "{error}");
    }
}

#[test]
fn invalid_specs_are_refused() {
    let surface = bar_surface(&bar_session(100.0, 20.0, 10.0));
    type Edit = fn(&mut CadSolidFemSpec);
    let cases: [(&str, Edit); 17] = [
        ("run name", |s| s.name.clear()),
        ("run name", |s| s.name = "../up".to_owned()),
        ("run name", |s| s.name = "x".repeat(65)),
        ("reserved", |s| s.name = "com1".to_owned()),
        ("material name", |s| s.material_name = "a\nb".to_owned()),
        ("Young's modulus", |s| s.youngs_pa = 0.0),
        ("Young's modulus", |s| s.youngs_pa = f64::NAN),
        ("Poisson's ratio", |s| s.poisson = 0.5),
        ("Poisson's ratio", |s| s.poisson = f64::NAN),
        ("one support", |s| s.supports.clear()),
        ("one load", |s| s.loads.clear()),
        ("holds no axis", |s| s.supports[0].fixed_axes = [false; 3]),
        ("non-zero force", |s| s.loads[0].force_n = [0.0; 3]),
        ("finite", |s| s.loads[0].force_n[1] = f64::INFINITY),
        ("duplicate name", |s| s.loads[0].name = "wall".to_owned()),
        ("min <= max", |s| {
            s.loads[0].region = Region::Box {
                min_mm: [1.0, 0.0, 0.0],
                max_mm: [0.0, 1.0, 1.0],
            };
        }),
        ("only on supported nodes", |s| {
            s.loads[0].region = Region::Side(BoxSide::XMin);
        }),
    ];
    for (expected, edit) in cases {
        let mut spec = cantilever_spec([0.0, 0.0, -100.0]);
        edit(&mut spec);
        let error = refused(&surface, &spec);
        assert!(
            matches!(&error, CadSolidFemError::InvalidSpec(m) if m.contains(expected)),
            "expected {expected:?}, got {error:?}"
        );
    }

    let mut spec = cantilever_spec([0.0, 0.0, -100.0]);
    spec.resolution = VoxelResolution::CellSize(0.0);
    assert_eq!(
        refused(&surface, &spec),
        CadSolidFemError::Mesh(VoxelMeshError::InvalidResolution)
    );
    // 100 x 20 x 10 cells: meshable, but too large for the direct solver.
    spec.resolution = VoxelResolution::CellSize(1.0);
    let error = refused(&surface, &spec);
    assert!(
        error.to_string().contains("coarser resolution"),
        "{error:?}"
    );
}

#[test]
fn supports_that_leave_the_part_loose_are_refused() {
    let surface = bar_surface(&bar_session(100.0, 20.0, 10.0));
    let mut spec = cantilever_spec([100.0, 0.0, 0.0]);
    // Holding x alone still lets the bar slide along the wall.
    spec.supports[0].fixed_axes = [true, false, false];
    let error = refused(&surface, &spec);
    assert!(
        matches!(&error, CadSolidFemError::Solve(m) if m.contains("supports must stop")),
        "{error:?}"
    );
}

#[test]
fn unusable_output_paths_leave_existing_files_and_records_alone() {
    let surface = bar_surface(&bar_session(100.0, 20.0, 10.0));
    let spec = cantilever_spec([0.0, 0.0, -100.0]);
    let dir = TempDir::new();
    let mut db = AssetDb::new();
    let mesh_path = dir.0.join("bar_run.cad_solid_fem.vtk");
    fs::write(&mesh_path, "previous").unwrap();
    // A directory in the way of the second file must not cost the first one.
    fs::create_dir(dir.0.join("bar_run.cad_solid_fem.json")).unwrap();
    let error = run_cad_surface_fem(&surface, &spec, &dir.0, &mut db).unwrap_err();
    assert!(
        matches!(&error, CadSolidFemError::Io { path, .. } if path.ends_with("bar_run.cad_solid_fem.json")),
        "{error:?}"
    );
    assert_eq!(fs::read(&mesh_path).unwrap(), b"previous");
    assert_eq!(entries(&dir.0).len(), 2);

    let error = run_cad_surface_fem(&surface, &spec, &mesh_path, &mut db).unwrap_err();
    assert!(error.to_string().contains("not a directory"), "{error}");
    for bad in [PathBuf::new(), dir.0.join("..").join("elsewhere")] {
        let error = run_cad_surface_fem(&surface, &spec, &bad, &mut db).unwrap_err();
        assert!(
            matches!(error, CadSolidFemError::InvalidSpec(_)),
            "{error:?}"
        );
    }
    assert_eq!(db.asset_count(), 0);
}

#[cfg(unix)]
#[test]
fn symbolic_links_are_not_written_through() {
    use std::os::unix::fs::symlink;

    let surface = bar_surface(&bar_session(100.0, 20.0, 10.0));
    let spec = cantilever_spec([0.0, 0.0, -100.0]);
    let dir = TempDir::new();
    let real = dir.0.join("real");
    fs::create_dir(&real).unwrap();
    let victim = dir.0.join("victim");
    fs::write(&victim, "keep").unwrap();

    let link = dir.0.join("link");
    symlink(&real, &link).unwrap();
    let error = run_cad_surface_fem(&surface, &spec, &link, &mut AssetDb::new()).unwrap_err();
    assert!(error.to_string().contains("symbolic link"), "{error}");

    symlink(&victim, real.join("bar_run.cad_solid_fem.json")).unwrap();
    let error = run_cad_surface_fem(&surface, &spec, &real, &mut AssetDb::new()).unwrap_err();
    assert!(error.to_string().contains("symbolic link"), "{error}");
    assert_eq!(fs::read(&victim).unwrap(), b"keep");
    assert_eq!(entries(&real), ["bar_run.cad_solid_fem.json"]);
}
