use crate::scratch;

use std::collections::{BTreeSet, HashMap};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use asset_db::{AssetDb, AssetKind, sha256_hex};
use desktop_studio::msh_study::{
    BoxSide, IMPORTER_PRESERVES_NAMED_GROUPS, LengthUnit, Load, MSH_STUDY_SCHEMA,
    MSH_STUDY_URI_PREFIX, MshStudyError, MshStudySpec, Region, State, Support, load_msh_file,
    run_msh_file_study, run_msh_str_study, solve_msh_file, solve_msh_str,
};
use fem::{
    ElasticMaterial, FemConfig, MshError, TetElasticProblem, TetElasticSolution, TetMesh,
    TractionFace, Vec3, solve_tet3d_elasticity_general, tet_det6,
};
use foundation::json::{JsonValue, parse_json};

const STEEL_E_PA: f64 = 200e9;
const STEEL_NU: f64 = 0.30;

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        Self(scratch::create_dir(
            std::env::temp_dir(),
            &format!("w17g-{label}"),
        ))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn l_bracket_fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../domains/sim/fem/tests/fixtures/l_bracket.msh")
}

fn cantilever_spec(name: &str, unit: LengthUnit, force_n: [f64; 3]) -> MshStudySpec {
    MshStudySpec {
        name: name.to_owned(),
        length_unit: unit,
        reorient_inverted: false,
        material_name: "steel_1018".to_owned(),
        youngs_pa: STEEL_E_PA,
        poisson: STEEL_NU,
        supports: vec![Support::clamp("clamp_xmin", Region::Side(BoxSide::XMin))],
        loads: vec![Load {
            name: "tip_load".to_owned(),
            region: Region::Side(BoxSide::XMax),
            force_n,
        }],
    }
}

/// Writes a `TetMesh` as Gmsh ASCII 4.1 with sparse shuffled node tags, shuffled element order,
/// and an optional `$PhysicalNames` section (which `fem::msh_import` currently skips).
fn write_gmsh_v41(
    mesh: &TetMesh,
    scale: f64,
    shuffle: bool,
    include_physical_names: bool,
) -> String {
    let n_nodes = mesh.nodes.len();
    let n_tets = mesh.tets.len();

    let mut node_order: Vec<usize> = (0..n_nodes).collect();
    let mut tet_order: Vec<usize> = (0..n_tets).collect();
    if shuffle {
        node_order.reverse();
        tet_order.rotate_left(n_tets / 2);
    }
    let tag_of = |idx: usize| -> u64 { 101 + 3 * (idx as u64) };

    let mut out = String::new();
    let _ = writeln!(out, "$MeshFormat\n4.1 0 8\n$EndMeshFormat");
    if include_physical_names {
        let _ = writeln!(
            out,
            "$PhysicalNames\n2\n2 1 \"fixed_face\"\n2 2 \"loaded_face\"\n$EndPhysicalNames"
        );
    }
    let min_tag = (0..n_nodes).map(tag_of).min().unwrap_or(0);
    let max_tag = (0..n_nodes).map(tag_of).max().unwrap_or(0);
    let _ = writeln!(out, "$Nodes\n1 {n_nodes} {min_tag} {max_tag}");
    let _ = writeln!(out, "3 1 0 {n_nodes}");
    for &idx in &node_order {
        let _ = writeln!(out, "{}", tag_of(idx));
    }
    for &idx in &node_order {
        let p = mesh.nodes[idx] * scale;
        let _ = writeln!(out, "{:.17e} {:.17e} {:.17e}", p.x, p.y, p.z);
    }
    let _ = writeln!(out, "$EndNodes");

    // Include one point element (type 15) and one extra unused node would be dropped; keep valid.
    let first_node_tag = tag_of(0);
    let _ = writeln!(
        out,
        "$Elements\n2 {} 1 {}\n0 1 15 1\n1 {first_node_tag}\n3 1 4 {n_tets}",
        1 + n_tets,
        1 + n_tets
    );
    for (seq, &ti) in tet_order.iter().enumerate() {
        let [a, b, c, d] = mesh.tets[ti];
        let _ = writeln!(
            out,
            "{} {} {} {} {}",
            2 + seq,
            tag_of(a),
            tag_of(b),
            tag_of(c),
            tag_of(d)
        );
    }
    let _ = writeln!(out, "$EndElements");
    out
}

/// Writes a `TetMesh` as Gmsh ASCII 2.2 with sparse node tags.
fn write_gmsh_v22(mesh: &TetMesh, scale: f64) -> String {
    let tag_of = |idx: usize| -> u64 { 10 + 5 * (idx as u64) };
    let mut out = String::new();
    let _ = writeln!(out, "$MeshFormat\n2.2 0 8\n$EndMeshFormat");
    let _ = writeln!(out, "$Nodes\n{}", mesh.nodes.len());
    for (idx, &p) in mesh.nodes.iter().enumerate() {
        let q = p * scale;
        let _ = writeln!(
            out,
            "{} {:.17e} {:.17e} {:.17e}",
            tag_of(idx),
            q.x,
            q.y,
            q.z
        );
    }
    let _ = writeln!(out, "$EndNodes");
    let _ = writeln!(out, "$Elements\n{}", mesh.tets.len());
    for (seq, &[a, b, c, d]) in mesh.tets.iter().enumerate() {
        let _ = writeln!(
            out,
            "{} 4 2 1 1 {} {} {} {}",
            1 + seq,
            tag_of(a),
            tag_of(b),
            tag_of(c),
            tag_of(d)
        );
    }
    let _ = writeln!(out, "$EndElements");
    out
}

/// Solves the same box directly using `fem::TetMesh::structured_box` and
/// `fem::solve_tet3d_elasticity_general` as ground truth.
fn solve_reference_box(
    lx: f64,
    ly: f64,
    lz: f64,
    nx: usize,
    ny: usize,
    nz: usize,
    force_n: [f64; 3],
) -> (TetMesh, TetElasticSolution) {
    let mesh = TetMesh::structured_box(lx, ly, lz, nx, ny, nz);
    let tol = 1e-9 * (lx * lx + ly * ly + lz * lz).sqrt();

    let mut uses: HashMap<[usize; 3], u32> = HashMap::new();
    for &[a, b, c, d] in &mesh.tets {
        for mut f in [[a, b, c], [a, b, d], [a, c, d], [b, c, d]] {
            f.sort_unstable();
            *uses.entry(f).or_insert(0) += 1;
        }
    }
    let boundary_faces: Vec<[usize; 3]> = uses
        .into_iter()
        .filter(|&(_, c)| c == 1)
        .map(|(f, _)| f)
        .collect();

    let clamped: BTreeSet<usize> = boundary_faces
        .iter()
        .flatten()
        .copied()
        .filter(|&n| (mesh.nodes[n].x).abs() <= tol)
        .collect();
    let dirichlet: Vec<(usize, f64)> = clamped
        .into_iter()
        .flat_map(|n| [(3 * n, 0.0), (3 * n + 1, 0.0), (3 * n + 2, 0.0)])
        .collect();

    let loaded_faces: Vec<[usize; 3]> = boundary_faces
        .into_iter()
        .filter(|f| f.iter().all(|&n| (mesh.nodes[n].x - lx).abs() <= tol))
        .collect();
    let area: f64 = loaded_faces
        .iter()
        .map(|f| {
            let [a, b, c] = f.map(|n| mesh.nodes[n]);
            0.5 * (b - a).cross(c - a).length()
        })
        .sum();
    let traction_pa = Vec3::new(force_n[0], force_n[1], force_n[2]) * (1.0 / area);
    let tractions: Vec<TractionFace> = loaded_faces
        .into_iter()
        .map(|nodes| TractionFace { nodes, traction_pa })
        .collect();

    let sol = solve_tet3d_elasticity_general(
        &TetElasticProblem {
            mesh: &mesh,
            materials: &[ElasticMaterial {
                youngs_pa: STEEL_E_PA,
                poisson: STEEL_NU,
                alpha_per_k: 0.0,
            }],
            element_material: &vec![0; mesh.tets.len()],
            dirichlet: &dirichlet,
            nodal_forces: &[],
            tractions: &tractions,
            thermal: None,
        },
        &FemConfig {
            max_config_bytes: 65_536,
            max_dofs: 65_536,
            cg_max_iters: 5_000,
            cg_tol: 1e-10,
            deflection_tol_rel: 0.01,
            modal_tol_rel: 0.02,
            run_id: "ref-box".to_owned(),
            artifact_subdir: "ref-box".to_owned(),
        },
    )
    .expect("reference structured_box solve");
    (mesh, sol)
}

fn assert_rel_close(actual: f64, expected: f64, rel_tol: f64, label: &str) {
    let scale = expected.abs().max(1e-12);
    let rel = (actual - expected).abs() / scale;
    assert!(
        rel <= rel_tol,
        "{label}: actual={actual:.12e}, expected={expected:.12e}, rel={rel:.3e} > {rel_tol:.3e}"
    );
}

fn max_disp(mesh: &TetMesh, sol: &TetElasticSolution) -> f64 {
    (0..mesh.nodes.len())
        .map(|n| sol.displacement(n).length())
        .fold(0.0_f64, f64::max)
}

fn peak_and_mean_vm(mesh: &TetMesh, sol: &TetElasticSolution) -> (f64, f64) {
    let peak = sol
        .element_von_mises_pa
        .iter()
        .copied()
        .fold(0.0_f64, f64::max);
    let vol: f64 = mesh
        .tets
        .iter()
        .map(|&t| tet_det6(&mesh.nodes, t) / 6.0)
        .sum();
    let vm_vol: f64 = mesh
        .tets
        .iter()
        .zip(&sol.element_von_mises_pa)
        .map(|(&t, &vm)| vm * (tet_det6(&mesh.nodes, t) / 6.0))
        .sum();
    (peak, vm_vol / vol)
}

fn json_get<'a>(val: &'a JsonValue, key: &str) -> &'a JsonValue {
    match val {
        JsonValue::Object(map) => map
            .get(key)
            .unwrap_or_else(|| panic!("missing JSON key {key:?}")),
        other => panic!("expected JSON object while reading {key:?}, got {other:?}"),
    }
}

fn json_f64(val: &JsonValue) -> f64 {
    match val {
        JsonValue::Float(v) => *v,
        JsonValue::Int(v) => *v as f64,
        other => panic!("expected JSON number, got {other:?}"),
    }
}

fn json_str(val: &JsonValue) -> &str {
    match val {
        JsonValue::String(s) => s.as_str(),
        other => panic!("expected JSON string, got {other:?}"),
    }
}

fn json_bool(val: &JsonValue) -> bool {
    match val {
        JsonValue::Bool(b) => *b,
        other => panic!("expected JSON bool, got {other:?}"),
    }
}

#[test]
fn gmsh_v41_and_v22_match_structured_box_bending_and_tension() {
    let (lx, ly, lz) = (1.0, 0.1, 0.2);
    let (nx, ny, nz) = (6, 2, 2);
    let box_mesh = TetMesh::structured_box(lx, ly, lz, nx, ny, nz);
    let tmp = TempDir::new("parity");

    let v41_path = tmp.path().join("box_v41.msh");
    let v22_path = tmp.path().join("box_v22.msh");
    fs::write(&v41_path, write_gmsh_v41(&box_mesh, 1.0, true, true)).unwrap();
    fs::write(&v22_path, write_gmsh_v22(&box_mesh, 1.0)).unwrap();

    for (label, force) in [
        ("bending", [0.0, -1_000.0, 0.0]),
        ("tension", [5_000.0, 0.0, 0.0]),
    ] {
        let (ref_mesh, ref_sol) = solve_reference_box(lx, ly, lz, nx, ny, nz, force);
        let ref_max_disp = max_disp(&ref_mesh, &ref_sol);
        let (ref_peak_vm, ref_mean_vm) = peak_and_mean_vm(&ref_mesh, &ref_sol);
        let spec = cantilever_spec(&format!("box_{label}"), LengthUnit::Meters, force);

        for (fmt_label, path) in [("v41", &v41_path), ("v22", &v22_path)] {
            let sol = solve_msh_file(path, &spec).expect("msh study should succeed");
            assert_eq!(sol.mesh.nodes.len(), ref_mesh.nodes.len());
            assert_eq!(sol.mesh.tets.len(), ref_mesh.tets.len());
            assert_rel_close(sol.volume_m3, ref_mesh.volume(), 1e-12, "volume");
            assert_rel_close(sol.max_displacement_m, ref_max_disp, 1e-10, "max_disp");
            assert_rel_close(sol.peak_von_mises_pa, ref_peak_vm, 1e-9, "peak_vm");
            assert_rel_close(
                sol.volume_weighted_mean_von_mises_pa,
                ref_mean_vm,
                1e-9,
                "mean_vm",
            );
            let force_mag =
                (force[0] * force[0] + force[1] * force[1] + force[2] * force[2]).sqrt();
            let rx_rel = (sol.elastic.reaction_force.x + force[0]).abs() / force_mag;
            let ry_rel = (sol.elastic.reaction_force.y + force[1]).abs() / force_mag;
            let rz_rel = (sol.elastic.reaction_force.z + force[2]).abs() / force_mag;
            assert!(
                rx_rel <= 1e-9 && ry_rel <= 1e-9 && rz_rel <= 1e-9,
                "{label}/{fmt_label} reaction imbalance vs force: ({rx_rel:.3e}, {ry_rel:.3e}, {rz_rel:.3e})"
            );
            assert!(sol.elastic.relative_force_residual <= 1e-6);
            assert!(sol.elastic.relative_moment_residual <= 1e-6);
            assert_eq!(sol.supports.len(), 1);
            let srx_rel = (sol.supports[0].reaction_n[0] + force[0]).abs() / force_mag;
            let sry_rel = (sol.supports[0].reaction_n[1] + force[1]).abs() / force_mag;
            let srz_rel = (sol.supports[0].reaction_n[2] + force[2]).abs() / force_mag;
            assert!(
                srx_rel <= 1e-9 && sry_rel <= 1e-9 && srz_rel <= 1e-9,
                "{label}/{fmt_label} support reaction imbalance vs force: ({srx_rel:.3e}, {sry_rel:.3e}, {srz_rel:.3e})"
            );
            assert_rel_close(sol.loads[0].area_m2, ly * lz, 1e-12, "load_area");

            // Check per-node displacement parity matched by spatial coordinate (tags were shuffled).
            let key = |p: Vec3| -> [i64; 3] {
                [
                    (p.x * 1e9).round() as i64,
                    (p.y * 1e9).round() as i64,
                    (p.z * 1e9).round() as i64,
                ]
            };
            let ref_by_pos: HashMap<[i64; 3], Vec3> = (0..ref_mesh.nodes.len())
                .map(|n| (key(ref_mesh.nodes[n]), ref_sol.displacement(n)))
                .collect();
            for n in 0..sol.mesh.nodes.len() {
                let expected = ref_by_pos[&key(sol.mesh.nodes[n])];
                let actual = sol.elastic.displacement(n);
                let err = (actual - expected).length();
                assert!(
                    err <= 1e-10 * ref_max_disp.max(1e-12),
                    "{label}/{fmt_label} node {n}: disp err {err:e}"
                );
            }
        }
    }
}

#[test]
fn millimeters_input_matches_meters_in_si_output() {
    let box_mesh = TetMesh::structured_box(0.8, 0.08, 0.12, 4, 2, 2);
    let msh_m = write_gmsh_v41(&box_mesh, 1.0, false, false);
    let msh_mm = write_gmsh_v41(&box_mesh, 1_000.0, false, false);
    let force = [0.0, -500.0, 0.0];

    let sol_m = solve_msh_str(
        "box_m.msh",
        &msh_m,
        &cantilever_spec("box_m", LengthUnit::Meters, force),
    )
    .unwrap();
    let sol_mm = solve_msh_str(
        "box_mm.msh",
        &msh_mm,
        &cantilever_spec("box_mm", LengthUnit::Millimeters, force),
    )
    .unwrap();

    assert_eq!(sol_mm.input_length_unit, LengthUnit::Millimeters);
    assert_rel_close(sol_mm.volume_m3, sol_m.volume_m3, 1e-12, "volume_m3");
    assert_rel_close(
        sol_mm.max_displacement_m,
        sol_m.max_displacement_m,
        1e-10,
        "max_disp_m",
    );
    assert_rel_close(
        sol_mm.peak_von_mises_pa,
        sol_m.peak_von_mises_pa,
        1e-9,
        "peak_vm_pa",
    );
    assert!(sol_mm.units_statement().contains("mm"));
    assert!(sol_mm.units_statement().contains("SI (m, N, Pa)"));
    assert!(sol_mm.status_line("box_mm").contains("input=mm"));
    assert!(sol_mm.status_line("box_mm").contains("SI(m,N,Pa)"));
}

#[test]
fn l_bracket_fixture_solves_with_exact_volume_and_equilibrium() {
    let fixture = l_bracket_fixture();
    assert!(fixture.exists(), "missing fixture {}", fixture.display());
    let spec = MshStudySpec {
        name: "l_bracket".to_owned(),
        length_unit: LengthUnit::Meters,
        reorient_inverted: false,
        material_name: "steel_1018".to_owned(),
        youngs_pa: STEEL_E_PA,
        poisson: STEEL_NU,
        supports: vec![Support::clamp("clamp_wall", Region::Side(BoxSide::XMin))],
        loads: vec![Load {
            name: "tip_down".to_owned(),
            region: Region::Side(BoxSide::XMax),
            force_n: [0.0, -250.0, 0.0],
        }],
    };
    let sol = solve_msh_file(&fixture, &spec).unwrap();
    // Analytic volume from domains/sim/fem/tests/fixtures/README.md.
    assert_rel_close(sol.volume_m3, 1.28e-4, 1e-12, "l_bracket_volume");
    assert!(sol.elastic.relative_force_residual <= 1e-6);
    assert!(sol.elastic.relative_moment_residual <= 1e-6);
    assert_rel_close(sol.supports[0].reaction_n[1], 250.0, 1e-9, "reaction_y");
    assert!(sol.max_displacement_m > 0.0);
    assert!(sol.peak_von_mises_pa > 0.0);
    // Loaded end is at x = 0.10, y in [0, 0.02], z in [0, 0.04].
    assert_rel_close(sol.loads[0].area_m2, 0.02 * 0.04, 1e-12, "tip_area");
}

#[test]
fn run_publishes_deterministic_json_vtk_asset_db_and_updates_state() {
    let tmp = TempDir::new("publish");
    let msh_path = tmp.path().join("beam.msh");
    let out_dir = tmp.path().join("out");
    let box_mesh = TetMesh::structured_box(0.5, 0.05, 0.05, 4, 1, 1);
    fs::write(&msh_path, write_gmsh_v41(&box_mesh, 1.0, false, true)).unwrap();

    let spec = cantilever_spec("beam_study", LengthUnit::Meters, [0.0, -100.0, 0.0]);
    let mut db1 = AssetDb::new();
    let r1 = run_msh_file_study(&msh_path, &spec, &out_dir, &mut db1).unwrap();
    let vtk1 = fs::read(&r1.result_mesh.path).unwrap();
    let json1 = fs::read(&r1.report.path).unwrap();

    let mut db2 = AssetDb::new();
    let r2 = run_msh_file_study(&msh_path, &spec, &out_dir, &mut db2).unwrap();
    assert_eq!(vtk1, fs::read(&r2.result_mesh.path).unwrap());
    assert_eq!(json1, fs::read(&r2.report.path).unwrap());
    assert_eq!(r1.report.sha256, sha256_hex(&json1));
    assert_eq!(r1.result_mesh.sha256, sha256_hex(&vtk1));

    // Check report JSON explicitly documents units, boundary selection & mesh caveat.
    let parsed = parse_json(&r1.report_json).expect("valid JSON");
    assert_eq!(json_str(json_get(&parsed, "schema")), MSH_STUDY_SCHEMA);
    let units = json_get(&parsed, "units");
    assert_eq!(json_str(json_get(units, "input_length_unit")), "m");
    assert_eq!(json_str(json_get(units, "solve_length_unit")), "m");
    assert_eq!(json_str(json_get(units, "force_unit")), "N");
    assert_eq!(json_str(json_get(units, "stress_unit")), "Pa");
    assert!(json_str(json_get(units, "statement")).contains("no unit metadata"));

    let bsel = json_get(&parsed, "boundary_selection");
    assert_eq!(
        json_bool(json_get(bsel, "named_groups_preserved")),
        IMPORTER_PRESERVES_NAMED_GROUPS
    );
    const { assert!(!IMPORTER_PRESERVES_NAMED_GROUPS) };

    let approx = json_get(&parsed, "mesh_approximation");
    assert!(!json_bool(json_get(approx, "voxelized")));
    assert!(json_bool(json_get(approx, "surface_stress_approximate")));
    assert!(json_str(json_get(approx, "note")).contains("tet"));

    let res = json_get(&parsed, "results");
    assert_rel_close(
        json_f64(json_get(res, "max_displacement_mm")),
        json_f64(json_get(res, "max_displacement_m")) * 1e3,
        1e-12,
        "disp_mm_vs_m",
    );
    assert!(
        json_str(json_get(json_get(&parsed, "result_mesh"), "uri"))
            .starts_with(MSH_STUDY_URI_PREFIX)
    );

    // Check VTK header and fields.
    let vtk_text = String::from_utf8(vtk1).unwrap();
    let title = vtk_text.lines().nth(1).unwrap();
    assert!(title.len() <= 256);
    assert!(title.contains("SI m/N/Pa"));
    assert!(title.contains("not voxelized"));
    assert!(vtk_text.contains("VECTORS displacement_m double"));
    assert!(vtk_text.contains("SCALARS von_mises_pa double 1"));

    // Check AssetDb registration & dependency edge.
    let mesh_rec = db1.get(r1.result_mesh.asset_id).unwrap();
    let rep_rec = db1.get(r1.report.asset_id).unwrap();
    assert_eq!(mesh_rec.kind, AssetKind::Mesh);
    assert_eq!(rep_rec.kind, AssetKind::Generic);
    assert_eq!(rep_rec.metadata["output_units"], "SI (m, N, Pa)");
    assert!(
        db1.dependencies(r1.report.asset_id)
            .contains(&r1.result_mesh.asset_id)
    );

    // Check State bookkeeping.
    let mut state = State::default();
    state.record_report(r1.clone());
    assert!(state.last_error.is_none());
    assert!(state.status.contains("SI(m,N,Pa)"));
    assert!(state.last_report.is_some());

    let err = MshStudyError::MissingFile {
        path: PathBuf::from("nope.msh"),
    };
    state.record_error(&err);
    assert!(state.last_error.is_some());
    assert!(state.status.contains("nope.msh"));
    // Previous successful report is preserved on failure.
    assert!(state.last_report.is_some());
    state.clear();
    assert!(state.last_report.is_none());
    assert!(state.last_error.is_none());
    assert!(state.status.is_empty());
}

#[test]
fn clear_errors_for_missing_invalid_and_unsupported_inputs() {
    let tmp = TempDir::new("errors");
    let spec = cantilever_spec("err_case", LengthUnit::Meters, [0.0, -100.0, 0.0]);

    // Missing file.
    let missing = tmp.path().join("does_not_exist.msh");
    let err = load_msh_file(&missing, false).unwrap_err();
    assert!(matches!(err, MshStudyError::MissingFile { .. }));
    assert!(err.to_string().contains("does_not_exist.msh"));

    // Empty path.
    assert!(matches!(
        load_msh_file(Path::new(""), false).unwrap_err(),
        MshStudyError::InvalidPath { .. }
    ));

    // Directory instead of file.
    assert!(matches!(
        load_msh_file(tmp.path(), false).unwrap_err(),
        MshStudyError::InvalidPath { .. }
    ));

    // Unsupported extension.
    let obj = tmp.path().join("part.obj");
    fs::write(&obj, "v 0 0 0\n").unwrap();
    let err = load_msh_file(&obj, false).unwrap_err();
    assert!(matches!(err, MshStudyError::UnsupportedExtension { .. }));
    assert!(err.to_string().contains(".obj"));

    // Non-UTF-8 file.
    let raw_bin = tmp.path().join("garbage.msh");
    fs::write(&raw_bin, [0xff, 0xfe, 0x00, 0x80]).unwrap();
    let err = load_msh_file(&raw_bin, false).unwrap_err();
    assert!(matches!(err, MshStudyError::NonUtf8 { .. }));
    assert!(err.to_string().contains("UTF-8"));

    // Binary Gmsh header with non-UTF-8 payload.
    let bin_gmsh = tmp.path().join("binary_payload.msh");
    let mut bytes = b"$MeshFormat\n4.1 1 8\n".to_vec();
    bytes.extend_from_slice(&[0xff, 0xfe, 0x01, 0x00]);
    fs::write(&bin_gmsh, bytes).unwrap();
    let err = load_msh_file(&bin_gmsh, false).unwrap_err();
    assert!(matches!(err, MshStudyError::Import(MshError::Binary)));
    assert!(err.to_string().contains("ASCII"));

    // Unsupported Gmsh version.
    let err = solve_msh_str(
        "v3.msh",
        "$MeshFormat\n3.0 0 8\n$EndMeshFormat\n$Nodes\n0\n$EndNodes\n$Elements\n0\n$EndElements\n",
        &spec,
    )
    .unwrap_err();
    assert!(matches!(
        err,
        MshStudyError::Import(MshError::UnsupportedVersion(_))
    ));

    // Unsupported volume element (hexahedron type 5).
    let hex_msh = "\
$MeshFormat
2.2 0 8
$EndMeshFormat
$Nodes
8
1 0 0 0
2 1 0 0
3 1 1 0
4 0 1 0
5 0 0 1
6 1 0 1
7 1 1 1
8 0 1 1
$EndNodes
$Elements
1
1 5 0 1 2 3 4 5 6 7 8
$EndElements
";
    let err = solve_msh_str("hex.msh", hex_msh, &spec).unwrap_err();
    assert!(matches!(
        err,
        MshStudyError::Import(MshError::UnsupportedVolumeElement { element_type: 5 })
    ));
    assert!(err.to_string().contains("4-node linear tetrahedra"));

    // No tetrahedra (point only).
    let no_tet = "\
$MeshFormat
2.2 0 8
$EndMeshFormat
$Nodes
1
1 0 0 0
$EndNodes
$Elements
1
1 15 0 1
$EndElements
";
    let err = solve_msh_str("empty.msh", no_tet, &spec).unwrap_err();
    assert!(matches!(err, MshStudyError::Import(MshError::NoTetrahedra)));

    // Inverted tet: rejected by default with hint, accepted with reorient_inverted = true.
    let mut inverted = TetMesh::structured_box(1.0, 0.2, 0.2, 2, 1, 1);
    inverted.tets[0].swap(2, 3);
    let inv_src = write_gmsh_v41(&inverted, 1.0, false, false);
    let err = solve_msh_str("inv.msh", &inv_src, &spec).unwrap_err();
    assert!(matches!(
        err,
        MshStudyError::Import(MshError::Mesh(fem::MeshError::InvertedTet { .. }))
    ));
    assert!(err.to_string().contains("reorient_inverted"));
    let mut reorient_spec = spec.clone();
    reorient_spec.reorient_inverted = true;
    let sol = solve_msh_str("inv.msh", &inv_src, &reorient_spec).unwrap();
    assert!(sol.volume_m3 > 0.0);

    // Disconnected two-box mesh.
    let box_a = TetMesh::structured_box(0.5, 0.2, 0.2, 1, 1, 1);
    let mut combined = box_a.clone();
    let offset = combined.nodes.len();
    for p in &box_a.nodes {
        combined.nodes.push(*p + Vec3::new(2.0, 0.0, 0.0));
    }
    for t in &box_a.tets {
        combined.tets.push(t.map(|n| n + offset));
    }
    let disc_src = write_gmsh_v41(&combined, 1.0, false, false);
    let err = solve_msh_str("disc.msh", &disc_src, &spec).unwrap_err();
    assert!(matches!(err, MshStudyError::DisconnectedMesh { bodies: 2 }));

    // Empty support / load region and load-on-supported-nodes-only.
    let valid_src = write_gmsh_v41(&box_a, 1.0, false, false);
    let mut bad_region = spec.clone();
    bad_region.supports = vec![Support::clamp(
        "nowhere",
        Region::Box {
            min: [10.0, 10.0, 10.0],
            max: [11.0, 11.0, 11.0],
        },
    )];
    assert!(matches!(
        solve_msh_str("box.msh", &valid_src, &bad_region).unwrap_err(),
        MshStudyError::EmptyRegion {
            kind: "support",
            ..
        }
    ));

    let mut supported_load = spec.clone();
    supported_load.loads = vec![Load {
        name: "on_clamp".to_owned(),
        region: Region::Side(BoxSide::XMin),
        force_n: [0.0, -10.0, 0.0],
    }];
    assert!(matches!(
        solve_msh_str("box.msh", &valid_src, &supported_load).unwrap_err(),
        MshStudyError::InvalidSpec(_)
    ));

    // Under-constrained (only X held on XMin leaves rigid-body motion free).
    let mut singular = spec.clone();
    singular.supports = vec![Support {
        name: "roller_x".to_owned(),
        region: Region::Side(BoxSide::XMin),
        fixed_axes: [true, false, false],
    }];
    assert!(matches!(
        solve_msh_str("box.msh", &valid_src, &singular).unwrap_err(),
        MshStudyError::Solve(_)
    ));

    // Ensure failed run leaves out_dir uncreated and AssetDb untouched.
    let out_dir = tmp.path().join("must_not_exist");
    let mut db = AssetDb::new();
    assert!(run_msh_str_study("hex.msh", hex_msh, &spec, &out_dir, &mut db).is_err());
    assert!(!out_dir.exists());
    assert_eq!(db.asset_count(), 0);

    // Output directory containing `..` is rejected.
    let parent_dir = tmp.path().join("sub").join("..").join("out");
    assert!(matches!(
        run_msh_str_study("box.msh", &valid_src, &spec, &parent_dir, &mut db).unwrap_err(),
        MshStudyError::InvalidSpec(_)
    ));
}

#[test]
fn spec_validation_and_parsers_reject_bad_values() {
    assert_eq!(LengthUnit::parse("m").unwrap(), LengthUnit::Meters);
    assert_eq!(LengthUnit::parse("MM").unwrap(), LengthUnit::Millimeters);
    assert_eq!(
        LengthUnit::parse("millimeters").unwrap(),
        LengthUnit::Millimeters
    );
    assert!(LengthUnit::parse("km").is_err());

    for (raw, expected) in [
        ("x_min", BoxSide::XMin),
        ("x_max", BoxSide::XMax),
        ("y_min", BoxSide::YMin),
        ("y_max", BoxSide::YMax),
        ("z_min", BoxSide::ZMin),
        ("z_max", BoxSide::ZMax),
    ] {
        assert_eq!(BoxSide::parse(raw).unwrap(), expected);
        assert_eq!(expected.as_str(), raw);
    }
    assert!(BoxSide::parse("top").is_err());

    let base = cantilever_spec("valid_name-1", LengthUnit::Meters, [1.0, 0.0, 0.0]);
    base.validate().unwrap();

    let mut s = base.clone();
    s.name = "CON".to_owned();
    assert!(s.validate().is_err());

    let mut s = base.clone();
    s.name = "bad/name".to_owned();
    assert!(s.validate().is_err());

    let mut s = base.clone();
    s.youngs_pa = 0.0;
    assert!(s.validate().is_err());

    let mut s = base.clone();
    s.poisson = 0.5;
    assert!(s.validate().is_err());

    let mut s = base.clone();
    s.supports.clear();
    assert!(s.validate().is_err());

    let mut s = base.clone();
    s.loads[0].force_n = [0.0, 0.0, 0.0];
    assert!(s.validate().is_err());

    let mut s = base.clone();
    s.loads[0].force_n = [f64::NAN, 0.0, 0.0];
    assert!(s.validate().is_err());

    let mut s = base.clone();
    s.loads[0].name = s.supports[0].name.clone();
    assert!(s.validate().is_err());

    let mut s = base;
    s.loads[0].region = Region::Box {
        min: [1.0, 0.0, 0.0],
        max: [0.0, 1.0, 1.0],
    };
    assert!(s.validate().is_err());
}
