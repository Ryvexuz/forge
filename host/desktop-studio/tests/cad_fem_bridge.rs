//! Integration tests for IW7-B: CAD Parametric <-> Sim Structural FEM Bridge.
//!
//! Loaded standalone via `#[path = "../src/cad_fem_bridge.rs"]` to preserve
//! strict file-disjointness with `host/desktop-studio/src/lib.rs`.

#[path = "../src/cad_fem_bridge.rs"]
mod cad_fem_bridge;

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use asset_db::{AssetDb, AssetKind, sha256_hex};
use cad_fem_bridge::{
    CAD_FEM_BRIDGE_SCHEMA, CAD_FEM_URI_PREFIX, CadFemBridgeError, CadFemBridgeSpec, HEATMAP_MAX_PX,
    HEATMAP_MIN_PX, MAX_ASPECT_RATIO, MAX_DENSITY_KG_M3, MAX_DIM_MM, MAX_EXTRA_PARAMETERS,
    MAX_LOAD_MAGNITUDE_N, MAX_MATERIAL_NAME_LEN, MAX_PART_NAME_LEN, MAX_POISSON, MAX_PRESSURE_PA,
    MAX_SAFETY_FACTOR_TARGET, MAX_SUBDIV_AXIS, MAX_TOTAL_CELLS, MAX_YIELD_PA, MAX_YOUNGS_PA,
    MIN_DENSITY_KG_M3, MIN_DIM_MM, MIN_POISSON, MIN_SAFETY_FACTOR_TARGET, MIN_SUBDIV, MIN_YIELD_PA,
    MIN_YOUNGS_PA, StructuralLoadSpec, StructuralMaterialSpec, SupportCondition,
    heatmap_dimensions, inferno_colormap, run_cad_fem_bridge, validate_part_name,
};
use foundation::json::parse_json;
use mediaio::limits::DecodeLimits;
use mediaio::png::{PngColorType, decode_png_raw};

static SCRATCH_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(tag: &str) -> Self {
        let id = SCRATCH_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("forge_iw7b_{tag}_{pid}_{id}"));
        let _ = fs::remove_dir_all(&path);
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn assert_close(actual: f64, expected: f64, tol: f64, label: &str) {
    assert!(
        (actual - expected).abs() <= tol,
        "{label}: expected {expected:.12e}, got {actual:.12e} (diff = {:.3e} > tol {tol:.3e})",
        (actual - expected).abs()
    );
}

fn assert_rel_close(actual: f64, expected: f64, rel_tol: f64, label: &str) {
    let denom = expected.abs().max(1e-30);
    let rel = (actual - expected).abs() / denom;
    assert!(
        rel <= rel_tol,
        "{label}: expected {expected:.12e}, got {actual:.12e} (rel diff = {rel:.3e} > rel_tol {rel_tol:.3e})"
    );
}

#[test]
fn cantilever_happy_path_solves_emits_verified_artifacts_and_registers_dag() {
    let dir = TempDirGuard::new("happy_path");
    let spec = CadFemBridgeSpec::default();
    let mut db = AssetDb::new();

    let report = run_cad_fem_bridge(&spec, dir.path(), &mut db).expect("bridge happy path");

    // 1. CAD parametric summary verification
    assert_eq!(report.part_name, "cantilever_bracket");
    assert_eq!(report.support, SupportCondition::CantileverFixedXMin);
    assert!(report.cad.part_revision >= 3);
    assert_close(report.cad.length_mm, 200.0, 1e-9, "cad length_mm");
    assert_close(report.cad.width_mm, 25.0, 1e-9, "cad width_mm");
    assert_close(report.cad.height_mm, 20.0, 1e-9, "cad height_mm");
    let expected_vol_mm3 = 200.0 * 25.0 * 20.0;
    let expected_area_mm2 = 2.0 * (200.0 * 25.0 + 200.0 * 20.0 + 25.0 * 20.0);
    assert_close(report.cad.volume_mm3, expected_vol_mm3, 1e-6, "cad volume");
    assert_close(
        report.cad.surface_area_mm2,
        expected_area_mm2,
        1e-6,
        "cad surface area",
    );
    assert_close(report.cad.centroid_mm[0], 100.0, 1e-6, "centroid x");
    assert_close(report.cad.centroid_mm[1], 12.5, 1e-6, "centroid y");
    assert_close(report.cad.centroid_mm[2], 10.0, 1e-6, "centroid z");
    assert_close(
        report.cad.mass_kg,
        expected_vol_mm3 * 1e-9 * spec.material.density_kg_m3,
        1e-9,
        "part mass_kg",
    );
    assert_close(
        report.cad.evaluated_parameters["cross_section_area_mm2"],
        500.0,
        1e-9,
        "param area",
    );
    assert_close(
        report.cad.evaluated_parameters["moment_of_inertia_mm4"],
        25.0 * 20.0_f64.powi(3) / 12.0,
        1e-9,
        "param inertia",
    );
    assert_close(
        report.cad.evaluated_parameters["section_modulus_mm3"],
        25.0 * 20.0_f64.powi(2) / 6.0,
        1e-9,
        "param section modulus",
    );

    // 2. Mesh & mesh_kernel surface verification
    let expected_nodes = (spec.nx + 1) * (spec.ny + 1) * (spec.nz + 1);
    let expected_tets = spec.nx * spec.ny * spec.nz * 5;
    assert_eq!(report.mesh.node_count, expected_nodes);
    assert_eq!(report.mesh.tet_count, expected_tets);
    assert_eq!(report.mesh.dof_count, expected_nodes * 3);
    assert_eq!(
        report.mesh.fixed_dof_count,
        (spec.ny + 1) * (spec.nz + 1) * 3
    );
    assert_eq!(report.mesh.loaded_face_count, spec.ny * spec.nz * 2);
    assert!(report.mesh.boundary_triangle_count > 0);
    assert!(report.mesh.surface_watertight);
    assert_eq!(report.mesh.surface_euler_characteristic, 2);
    assert_close(
        report.mesh.mesh_volume_m3,
        expected_vol_mm3 * 1e-9,
        1e-12,
        "mesh vol",
    );
    assert!(report.mesh.cad_volume_rel_diff < 1e-9);
    assert!(report.mesh.quality.min_radius_ratio > 0.0);

    // 3. Static equilibrium & structural physics checks
    assert_close(report.applied_force_n[0], 0.0, 1e-10, "applied Fx");
    assert_close(report.applied_force_n[1], 0.0, 1e-10, "applied Fy");
    assert_close(report.applied_force_n[2], -500.0, 1e-10, "applied Fz");
    assert_close(report.reaction_force_n[2], 500.0, 1e-8, "reaction Fz");
    assert!(report.force_residual_n.iter().all(|v| v.abs() < 1e-8));
    assert!(report.relative_force_residual < 1e-10);
    assert!(report.relative_moment_residual < 1e-10);

    assert!(report.max_displacement_m > 0.0);
    assert!(report.max_displacement_node < report.mesh.node_count);
    assert!(
        report.max_displacement_vec_m[2] < 0.0,
        "downward tip load must deflect cantilever in -Z"
    );
    // Clamped root nodes at x == 0 must have zero displacement.
    for row in report
        .nodal_results
        .iter()
        .filter(|r| r.position_m[0] == 0.0)
    {
        assert_close(
            row.displacement_mag_m,
            0.0,
            1e-15,
            "clamped root displacement",
        );
    }

    // Stress & safety factor self-consistency
    assert!(report.peak_von_mises_pa > 0.0);
    assert!(report.peak_von_mises_element < report.mesh.tet_count);
    assert!(report.nodal_peak_von_mises_pa > 0.0);
    assert!(
        report.peak_von_mises_pa + 1e-6 >= report.nodal_peak_von_mises_pa,
        "element peak von Mises should bound volume-averaged nodal peak"
    );
    let ps = report.peak_element_principals;
    assert!(ps.s1 >= ps.s2 && ps.s2 >= ps.s3);
    assert_rel_close(
        report.peak_element_max_shear_pa,
        0.5 * (ps.s1 - ps.s3),
        1e-12,
        "max shear == (s1 - s3)/2",
    );
    assert_rel_close(
        report.peak_von_mises_pa,
        (3.0 * report.peak_element_invariants.j2).sqrt(),
        1e-12,
        "von Mises == sqrt(3 J2)",
    );
    assert_rel_close(
        report.safety_factor,
        spec.material.yield_strength_pa / report.peak_von_mises_pa,
        1e-12,
        "safety factor definition",
    );
    assert_eq!(report.safety_factor_target, 2.0);
    assert!(
        report.passed,
        "500 N load on 25x20 mm Al-6061 cantilever should pass SF >= 2.0 (got SF={})",
        report.safety_factor
    );
    assert_eq!(report.von_mises_safety.yielding_count, 0);
    assert!(
        report.tresca_safety.min_safety_factor <= report.von_mises_safety.min_safety_factor + 1e-12,
        "Tresca criterion must be at least as conservative as von Mises"
    );
    assert!(report.zz_global_relative_error >= 0.0 && report.zz_global_relative_error <= 1.0);
    assert!(report.euler_bernoulli_tip_deflection_m.is_some());
    assert!(report.euler_bernoulli_root_stress_pa.is_some());

    // 4. Artifact verification on disk & in AssetDb
    let artifacts = [
        (&report.cad_artifact, "cad_part", AssetKind::BrepPart),
        (&report.csv_artifact, "nodal_csv", AssetKind::Generic),
        (
            &report.heatmap_artifact,
            "von_mises_heatmap",
            AssetKind::Texture,
        ),
        (
            &report.report_artifact,
            "structural_report",
            AssetKind::Generic,
        ),
    ];
    for (art, expected_role, expected_kind) in artifacts {
        assert_eq!(art.role, expected_role);
        assert_eq!(art.kind, expected_kind);
        assert!(art.uri.starts_with(CAD_FEM_URI_PREFIX));
        let disk_bytes = fs::read(&art.path).expect("artifact file exists on disk");
        assert_eq!(disk_bytes.len(), art.byte_len);
        assert_eq!(sha256_hex(&disk_bytes), art.sha256);

        let rec = db
            .get_by_uri(&art.uri)
            .expect("artifact registered in AssetDb");
        assert_eq!(rec.id, art.asset_id);
        assert_eq!(rec.kind, expected_kind);
        assert_eq!(rec.payload.as_slice(), disk_bytes.as_slice());
    }

    // Verify dependency DAG edges in AssetDb
    let deps_of = |id| -> BTreeSet<_> { db.dependencies(id).into_iter().collect() };
    assert!(deps_of(report.cad_artifact.asset_id).is_empty());
    assert_eq!(
        deps_of(report.csv_artifact.asset_id),
        BTreeSet::from([report.cad_artifact.asset_id])
    );
    assert_eq!(
        deps_of(report.heatmap_artifact.asset_id),
        BTreeSet::from([report.cad_artifact.asset_id, report.csv_artifact.asset_id])
    );
    assert_eq!(
        deps_of(report.report_artifact.asset_id),
        BTreeSet::from([
            report.cad_artifact.asset_id,
            report.csv_artifact.asset_id,
            report.heatmap_artifact.asset_id,
        ])
    );

    // 5. Verify CSV structure & row count
    let csv_lines: Vec<&str> = report.nodal_csv.lines().collect();
    assert_eq!(csv_lines.len(), report.mesh.node_count + 1);
    assert_eq!(
        csv_lines[0],
        "node_id,x_m,y_m,z_m,ux_m,uy_m,uz_m,u_mag_m,sxx_pa,syy_pa,szz_pa,sxy_pa,syz_pa,szx_pa,von_mises_pa,s1_pa,s2_pa,s3_pa,safety_factor"
    );
    for (idx, line) in csv_lines.iter().skip(1).enumerate() {
        let cols: Vec<&str> = line.split(',').collect();
        assert_eq!(cols.len(), 19, "CSV row {idx} must have 19 columns");
        assert_eq!(cols[0].parse::<usize>().expect("node_id"), idx);
        for (c, field) in cols[1..18].iter().enumerate() {
            let v: f64 = field.parse().expect("finite numeric column");
            assert!(v.is_finite(), "CSV row {idx} col {c} non-finite");
        }
    }

    // 6. Verify JSON report structure & digest bindings
    let parsed = parse_json(&report.report_json).expect("valid canonical JSON");
    let root = parsed.as_object().expect("JSON root object");
    assert_eq!(root["schema"].as_str(), Some(CAD_FEM_BRIDGE_SCHEMA));
    assert_eq!(root["part_name"].as_str(), Some("cantilever_bracket"));
    assert_eq!(root["passed"].as_bool(), Some(true));
    assert_eq!(root["safety_factor_unbounded"].as_bool(), Some(false));
    let hm_obj = root["heatmap"].as_object().expect("heatmap object");
    assert_eq!(
        hm_obj["png_sha256"].as_str(),
        Some(report.heatmap_artifact.sha256.as_str())
    );
    assert_eq!(
        root["artifacts"].as_array().map(|a| a.len()),
        Some(3),
        "report binds all 3 upstream artifacts"
    );

    // 7. Decode PNG heatmap and verify dimensions & pixels
    let png_bytes = fs::read(&report.heatmap_artifact.path).expect("read PNG");
    let decoded =
        decode_png_raw(&png_bytes, &DecodeLimits::standard_4k()).expect("valid PNG decode");
    assert_eq!(decoded.width, report.heatmap_size.0);
    assert_eq!(decoded.height, report.heatmap_size.1);
    assert_eq!(decoded.bit_depth, 8);
    assert_eq!(decoded.color_type, PngColorType::Rgba);
    assert_eq!(decoded.data, report.heatmap_rgba);
    assert_eq!(
        (decoded.width, decoded.height),
        heatmap_dimensions(200.0, 20.0)
    );
    // Ensure no leftover staging directories exist in out_dir.
    let entries: Vec<_> = fs::read_dir(dir.path())
        .expect("read out_dir")
        .map(|e| e.expect("dir entry").file_name())
        .collect();
    assert_eq!(entries.len(), 4, "only the 4 final artifacts should remain");
}

#[test]
fn stress_and_displacement_scale_monotonically_and_linearly_with_load() {
    let dir1 = TempDirGuard::new("scale_1x");
    let dir2 = TempDirGuard::new("scale_2x");
    let dir4 = TempDirGuard::new("scale_4x");
    let dir_fail = TempDirGuard::new("scale_fail");

    let run_load = |fz: f64, dir: &Path| {
        let mut spec = CadFemBridgeSpec::default();
        spec.load.tip_force_n = [0.0, 0.0, fz];
        let mut db = AssetDb::new();
        run_cad_fem_bridge(&spec, dir, &mut db).expect("linear elasticity solve")
    };

    let r1 = run_load(-250.0, dir1.path());
    let r2 = run_load(-500.0, dir2.path());
    let r4 = run_load(-1000.0, dir4.path());

    // Strict monotonicity
    assert!(r1.max_displacement_m < r2.max_displacement_m);
    assert!(r2.max_displacement_m < r4.max_displacement_m);
    assert!(r1.peak_von_mises_pa < r2.peak_von_mises_pa);
    assert!(r2.peak_von_mises_pa < r4.peak_von_mises_pa);
    assert!(r1.safety_factor > r2.safety_factor);
    assert!(r2.safety_factor > r4.safety_factor);

    // Exact linear-elastic proportionality
    assert_rel_close(
        r2.max_displacement_m / r1.max_displacement_m,
        2.0,
        1e-9,
        "2x disp",
    );
    assert_rel_close(
        r4.max_displacement_m / r1.max_displacement_m,
        4.0,
        1e-9,
        "4x disp",
    );
    assert_rel_close(
        r2.peak_von_mises_pa / r1.peak_von_mises_pa,
        2.0,
        1e-9,
        "2x stress",
    );
    assert_rel_close(
        r4.peak_von_mises_pa / r1.peak_von_mises_pa,
        4.0,
        1e-9,
        "4x stress",
    );
    assert_rel_close(
        r2.nodal_peak_von_mises_pa / r1.nodal_peak_von_mises_pa,
        2.0,
        1e-9,
        "2x nodal stress",
    );
    assert_rel_close(r2.safety_factor / r1.safety_factor, 0.5, 1e-9, "0.5x SF");
    assert_rel_close(r4.safety_factor / r1.safety_factor, 0.25, 1e-9, "0.25x SF");

    // Heavy load exceeding yield/target fails the safety check cleanly (returns Ok with passed=false)
    let r_fail = run_load(-12_000.0, dir_fail.path());
    assert!(!r_fail.passed, "12 kN tip load must fail SF >= 2.0");
    assert!(r_fail.safety_factor < r_fail.safety_factor_target);
    let parsed = parse_json(&r_fail.report_json).expect("valid fail JSON");
    assert_eq!(parsed.as_object().unwrap()["passed"].as_bool(), Some(false));
}

#[test]
fn deterministic_repeatability_produces_byte_identical_artifacts() {
    let dir_a = TempDirGuard::new("det_a");
    let dir_b = TempDirGuard::new("det_b");
    let spec = CadFemBridgeSpec::default();
    let mut db_a = AssetDb::new();
    let mut db_b = AssetDb::new();

    let rep_a = run_cad_fem_bridge(&spec, dir_a.path(), &mut db_a).expect("run A");
    let rep_b = run_cad_fem_bridge(&spec, dir_b.path(), &mut db_b).expect("run B");

    assert_eq!(rep_a.cad_artifact.sha256, rep_b.cad_artifact.sha256);
    assert_eq!(rep_a.csv_artifact.sha256, rep_b.csv_artifact.sha256);
    assert_eq!(rep_a.heatmap_artifact.sha256, rep_b.heatmap_artifact.sha256);
    assert_eq!(rep_a.report_artifact.sha256, rep_b.report_artifact.sha256);

    assert_eq!(
        fs::read(&rep_a.cad_artifact.path).unwrap(),
        fs::read(&rep_b.cad_artifact.path).unwrap()
    );
    assert_eq!(
        fs::read(&rep_a.csv_artifact.path).unwrap(),
        fs::read(&rep_b.csv_artifact.path).unwrap()
    );
    assert_eq!(
        fs::read(&rep_a.heatmap_artifact.path).unwrap(),
        fs::read(&rep_b.heatmap_artifact.path).unwrap()
    );
    assert_eq!(
        fs::read(&rep_a.report_artifact.path).unwrap(),
        fs::read(&rep_b.report_artifact.path).unwrap()
    );
    assert_eq!(rep_a.nodal_csv, rep_b.nodal_csv);
    assert_eq!(rep_a.report_json, rep_b.report_json);
    assert_eq!(rep_a.heatmap_rgba, rep_b.heatmap_rgba);
}

#[test]
fn fixed_both_ends_with_pressure_and_parametric_expression_works() {
    let dir = TempDirGuard::new("fixed_both_ends");
    let mut spec = CadFemBridgeSpec {
        part_name: "bridge_span_01".to_string(),
        length_mm: 240.0,
        width_mm: 30.0,
        height_mm: 20.0,
        nx: 8,
        ny: 2,
        nz: 2,
        material: StructuralMaterialSpec::steel_1018(),
        support: SupportCondition::FixedBothEnds,
        load: StructuralLoadSpec {
            tip_force_n: [0.0, 0.0, -400.0],
            top_pressure_pa: 250_000.0, // 0.25 MPa downward on top face
        },
        safety_factor_target: 1.5,
        extra_parameters: Default::default(),
    };
    spec.extra_parameters.insert(
        "slenderness_ratio".to_string(),
        "beam_length_mm / beam_height_mm".to_string(),
    );
    // Also override beam_height_mm via a derived CAD expression
    spec.extra_parameters.insert(
        "beam_height_mm".to_string(),
        "beam_width_mm * 0.8".to_string(),
    );

    let mut db = AssetDb::new();
    let report = run_cad_fem_bridge(&spec, dir.path(), &mut db).expect("fixed-both-ends run");

    assert_eq!(report.support.id(), "fixed_both_ends");
    assert_close(report.cad.height_mm, 24.0, 1e-9, "overridden height_mm");
    assert_close(
        report.cad.evaluated_parameters["slenderness_ratio"],
        10.0,
        1e-9,
        "derived slenderness_ratio",
    );
    // Both x = 0 and x = L faces must be fixed
    assert_eq!(
        report.mesh.fixed_dof_count,
        2 * (spec.ny + 1) * (spec.nz + 1) * 3
    );
    let expected_fz = -400.0 - 250_000.0 * (0.240 * 0.030);
    assert_close(report.applied_force_n[2], expected_fz, 1e-8, "combined Fz");
    assert_close(
        report.reaction_force_n[2],
        -expected_fz,
        1e-7,
        "reaction Fz",
    );
    assert!(report.euler_bernoulli_tip_deflection_m.is_none());
    assert!(report.passed);
}

#[test]
fn zero_load_yields_unbounded_safety_factor_and_valid_json_csv_png() {
    let dir = TempDirGuard::new("zero_load");
    let spec = CadFemBridgeSpec {
        part_name: "unloaded_bar".to_string(),
        material: StructuralMaterialSpec::titanium_ti6al4v(),
        load: StructuralLoadSpec {
            tip_force_n: [0.0, 0.0, 0.0],
            top_pressure_pa: 0.0,
        },
        ..Default::default()
    };
    let mut db = AssetDb::new();

    let report = run_cad_fem_bridge(&spec, dir.path(), &mut db).expect("zero load run");
    assert_eq!(report.max_displacement_m, 0.0);
    assert_eq!(report.peak_von_mises_pa, 0.0);
    assert!(report.safety_factor.is_infinite());
    assert!(report.passed);
    assert!(report.nodal_csv.contains(",INF\n"));

    let parsed = parse_json(&report.report_json).expect("valid JSON on zero load");
    let root = parsed.as_object().unwrap();
    assert_eq!(root["safety_factor"], foundation::json::JsonValue::Null);
    assert_eq!(root["safety_factor_unbounded"].as_bool(), Some(true));
    assert_eq!(root["passed"].as_bool(), Some(true));

    // Heatmap should be uniform low inferno color and valid PNG
    let expected_low = inferno_colormap(0.0);
    assert!(
        report
            .heatmap_rgba
            .as_chunks::<4>()
            .0
            .iter()
            .all(|px| *px == expected_low)
    );
    let png_bytes = fs::read(&report.heatmap_artifact.path).expect("read zero-load PNG");
    let decoded = decode_png_raw(&png_bytes, &DecodeLimits::standard_4k()).expect("decode PNG");
    assert_eq!(decoded.data, report.heatmap_rgba);
}

#[test]
fn stiffer_material_and_deeper_section_reduce_deflection() {
    let dir_al = TempDirGuard::new("stiff_al");
    let dir_st = TempDirGuard::new("stiff_steel");
    let dir_deep = TempDirGuard::new("stiff_deep");

    let spec_al = CadFemBridgeSpec::default();
    let mut spec_st = spec_al.clone();
    spec_st.material = StructuralMaterialSpec::steel_1018();
    let mut spec_deep = spec_al.clone();
    spec_deep.height_mm = 30.0;

    let mut db = AssetDb::new();
    let r_al = run_cad_fem_bridge(&spec_al, dir_al.path(), &mut db).unwrap();
    let r_st = run_cad_fem_bridge(&spec_st, dir_st.path(), &mut db).unwrap();
    let r_deep = run_cad_fem_bridge(&spec_deep, dir_deep.path(), &mut db).unwrap();

    assert!(
        r_st.max_displacement_m < r_al.max_displacement_m * 0.4,
        "steel (~3x E) should deflect much less than aluminum"
    );
    assert!(
        r_deep.max_displacement_m < r_al.max_displacement_m * 0.4,
        "1.5x deeper beam should deflect ~3.4x less"
    );
    assert!(
        r_deep.peak_von_mises_pa < r_al.peak_von_mises_pa,
        "deeper beam must reduce peak bending stress"
    );
}

#[test]
fn fail_closed_validation_rejects_invalid_specs_without_side_effects() {
    // Exercise public validation constants so bounds are verified directly.
    const {
        assert!(MIN_DIM_MM < MAX_DIM_MM);
        assert!(MIN_SUBDIV < MAX_SUBDIV_AXIS);
        assert!(MIN_YOUNGS_PA < MAX_YOUNGS_PA);
        assert!(MIN_POISSON < MAX_POISSON);
        assert!(MIN_YIELD_PA < MAX_YIELD_PA);
        assert!(MIN_DENSITY_KG_M3 < MAX_DENSITY_KG_M3);
        assert!(MIN_SAFETY_FACTOR_TARGET < MAX_SAFETY_FACTOR_TARGET);
        assert!(HEATMAP_MIN_PX < HEATMAP_MAX_PX);
        assert!(16 * 16 * 9 > MAX_TOTAL_CELLS);
    }
    assert!(validate_part_name("ok_part-1").is_ok());

    let mut bad_specs: Vec<(&str, CadFemBridgeSpec)> = Vec::new();

    // Path-unsafe / invalid part names
    for bad_name in [
        "",
        "../escape",
        "dir/part",
        "dir\\part",
        "bad:name",
        "bad\0name",
        "CON",
        "LPT1",
        &"x".repeat(MAX_PART_NAME_LEN + 1),
    ] {
        let s = CadFemBridgeSpec {
            part_name: bad_name.to_string(),
            ..Default::default()
        };
        bad_specs.push(("bad_part_name", s));
    }

    // Degenerate / non-finite / out-of-range dimensions & aspect ratio
    for (tag, l, w, h) in [
        ("zero_len", 0.0, 20.0, 20.0),
        ("neg_width", 100.0, -5.0, 20.0),
        ("nan_height", 100.0, 20.0, f64::NAN),
        ("inf_len", f64::INFINITY, 20.0, 20.0),
        ("below_min_dim", MIN_DIM_MM * 0.5, 20.0, 20.0),
        ("above_max_dim", MAX_DIM_MM + 1.0, 20.0, 20.0),
        ("extreme_aspect", (MAX_ASPECT_RATIO + 10.0) * 2.0, 2.0, 2.0),
    ] {
        let s = CadFemBridgeSpec {
            length_mm: l,
            width_mm: w,
            height_mm: h,
            ..Default::default()
        };
        bad_specs.push((tag, s));
    }

    // Invalid subdivisions
    for (tag, nx, ny, nz) in [
        ("nx_zero", 0, 2, 2),
        ("ny_too_high", 2, MAX_SUBDIV_AXIS + 1, 2),
        ("too_many_cells", 16, 16, 9), // 2304 > MAX_TOTAL_CELLS (2048)
    ] {
        let s = CadFemBridgeSpec {
            nx,
            ny,
            nz,
            ..Default::default()
        };
        bad_specs.push((tag, s));
    }

    // Invalid material parameters
    {
        let mut s = CadFemBridgeSpec::default();
        s.material.name = "a".repeat(MAX_MATERIAL_NAME_LEN + 1);
        bad_specs.push(("material_name_too_long", s));
    }
    {
        let mut s = CadFemBridgeSpec::default();
        s.material.youngs_pa = 0.0;
        bad_specs.push(("youngs_zero", s));
    }
    {
        let mut s = CadFemBridgeSpec::default();
        s.material.youngs_pa = f64::NAN;
        bad_specs.push(("youngs_nan", s));
    }
    {
        let mut s = CadFemBridgeSpec::default();
        s.material.poisson = 0.5;
        bad_specs.push(("poisson_incompressible", s));
    }
    {
        let mut s = CadFemBridgeSpec::default();
        s.material.poisson = -0.6;
        bad_specs.push(("poisson_too_low", s));
    }
    {
        let mut s = CadFemBridgeSpec::default();
        s.material.yield_strength_pa = -10.0;
        bad_specs.push(("yield_neg", s));
    }
    {
        let mut s = CadFemBridgeSpec::default();
        s.material.density_kg_m3 = 0.0;
        bad_specs.push(("density_zero", s));
    }

    // Invalid loads & safety factor target
    {
        let mut s = CadFemBridgeSpec::default();
        s.load.tip_force_n = [f64::NAN, 0.0, 0.0];
        bad_specs.push(("load_nan", s));
    }
    {
        let mut s = CadFemBridgeSpec::default();
        s.load.tip_force_n = [0.0, 0.0, MAX_LOAD_MAGNITUDE_N * 2.0];
        bad_specs.push(("load_over_max", s));
    }
    {
        let mut s = CadFemBridgeSpec::default();
        s.load.top_pressure_pa = MAX_PRESSURE_PA * 2.0;
        bad_specs.push(("pressure_over_max", s));
    }
    bad_specs.push((
        "sf_target_zero",
        CadFemBridgeSpec {
            safety_factor_target: 0.0,
            ..Default::default()
        },
    ));
    bad_specs.push((
        "sf_target_inf",
        CadFemBridgeSpec {
            safety_factor_target: f64::INFINITY,
            ..Default::default()
        },
    ));
    {
        let mut s = CadFemBridgeSpec::default();
        for i in 0..=MAX_EXTRA_PARAMETERS {
            s.extra_parameters
                .insert(format!("p_{i}"), format!("{}", i + 1));
        }
        bad_specs.push(("too_many_extra_params", s));
    }

    for (tag, spec) in bad_specs {
        let dir = TempDirGuard::new(&format!("reject_{tag}"));
        let mut db = AssetDb::new();
        let err = run_cad_fem_bridge(&spec, dir.path(), &mut db)
            .expect_err(&format!("expected Validation error for {tag}"));
        assert!(
            matches!(err, CadFemBridgeError::Validation(_)),
            "{tag}: expected Validation error, got {err:?} ({err})"
        );
        assert!(
            !dir.path().exists(),
            "{tag}: out_dir must not be created on validation failure"
        );
        assert_eq!(
            db.asset_count(),
            0,
            "{tag}: AssetDb must not be mutated on failure"
        );
    }

    // Cyclic & malformed parametric CAD expressions fail closed in CAD stage
    {
        let dir = TempDirGuard::new("reject_param_cycle");
        let mut spec = CadFemBridgeSpec::default();
        spec.extra_parameters
            .insert("a".to_string(), "b + 1".to_string());
        spec.extra_parameters
            .insert("b".to_string(), "a + 1".to_string());
        let mut db = AssetDb::new();
        let err = run_cad_fem_bridge(&spec, dir.path(), &mut db).expect_err("cyclic params");
        assert!(matches!(err, CadFemBridgeError::Cad(_)), "got {err:?}");
        assert!(!dir.path().exists());
        assert_eq!(db.asset_count(), 0);
    }
    {
        let dir = TempDirGuard::new("reject_param_override_oob");
        let mut spec = CadFemBridgeSpec::default();
        spec.extra_parameters
            .insert("beam_height_mm".to_string(), "-5".to_string());
        let mut db = AssetDb::new();
        let err = run_cad_fem_bridge(&spec, dir.path(), &mut db).expect_err("negative override");
        assert!(
            matches!(err, CadFemBridgeError::Validation(_)),
            "got {err:?}"
        );
        assert!(!dir.path().exists());
        assert_eq!(db.asset_count(), 0);
    }

    // Path traversal & empty out_dir rejected
    for bad_dir in [
        PathBuf::from(""),
        PathBuf::from("safe/../escape"),
        PathBuf::from("bad\npath"),
    ] {
        let spec = CadFemBridgeSpec::default();
        let mut db = AssetDb::new();
        let err = run_cad_fem_bridge(&spec, &bad_dir, &mut db).expect_err("unsafe out_dir");
        assert!(
            matches!(err, CadFemBridgeError::Validation(_)),
            "got {err:?}"
        );
        assert_eq!(db.asset_count(), 0);
    }
}

#[test]
fn atomic_overwrite_and_rollback_preserve_prior_files_and_db_on_io_error() {
    let dir = TempDirGuard::new("atomic_rollback");
    let mut spec = CadFemBridgeSpec::default();
    let mut db = AssetDb::new();

    // First clean run succeeds and populates disk + AssetDb.
    let first = run_cad_fem_bridge(&spec, dir.path(), &mut db).expect("first run");
    let first_csv = fs::read(&first.csv_artifact.path).unwrap();
    let first_png = fs::read(&first.heatmap_artifact.path).unwrap();
    let first_cad = fs::read(&first.cad_artifact.path).unwrap();
    let first_report_sha = first.report_artifact.sha256.clone();

    // Re-running with modified load atomically updates all 4 files without staging leftovers.
    spec.load.tip_force_n = [0.0, 0.0, -750.0];
    let second = run_cad_fem_bridge(&spec, dir.path(), &mut db).expect("second overwrite run");
    assert_ne!(second.report_artifact.sha256, first_report_sha);
    let second_csv = fs::read(&second.csv_artifact.path).unwrap();
    let second_png = fs::read(&second.heatmap_artifact.path).unwrap();
    let second_cad = fs::read(&second.cad_artifact.path).unwrap();
    assert_ne!(second_csv, first_csv);
    assert_eq!(second_cad, first_cad); // geometry unchanged

    // Sabotage destination: replace report file with a directory so atomic write must fail closed.
    fs::remove_file(&second.report_artifact.path).unwrap();
    fs::create_dir(&second.report_artifact.path).unwrap();

    spec.load.tip_force_n = [0.0, 0.0, -900.0];
    let db_len_before = db.asset_count();
    let db_csv_sha_before = sha256_hex(&db.get_by_uri(&second.csv_artifact.uri).unwrap().payload);

    let err = run_cad_fem_bridge(&spec, dir.path(), &mut db)
        .expect_err("target directory collision must fail");
    assert!(matches!(err, CadFemBridgeError::Io { .. }), "got {err:?}");

    // Existing sibling files and AssetDb must remain completely untouched!
    assert_eq!(fs::read(&second.csv_artifact.path).unwrap(), second_csv);
    assert_eq!(fs::read(&second.heatmap_artifact.path).unwrap(), second_png);
    assert_eq!(fs::read(&second.cad_artifact.path).unwrap(), second_cad);
    assert_eq!(db.asset_count(), db_len_before);
    assert_eq!(
        sha256_hex(&db.get_by_uri(&second.csv_artifact.uri).unwrap().payload),
        db_csv_sha_before
    );
    // Zero leftover hidden staging directories
    for entry in fs::read_dir(dir.path()).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().to_string();
        assert!(
            !name.contains("cad_fem_staging"),
            "unexpected leftover staging dir `{name}`"
        );
    }
    // Note: keep first_png used cleanly
    assert!(!first_png.is_empty());
}

#[cfg(unix)]
#[test]
fn symlink_out_dir_parent_and_target_file_are_rejected_fail_closed() {
    use std::os::unix::fs::symlink;

    let root = TempDirGuard::new("symlink_guard");
    fs::create_dir_all(root.path()).unwrap();
    let real_target = root.path().join("real_target");
    fs::create_dir_all(&real_target).unwrap();

    // 1. Direct symlink as out_dir (with and without trailing slash)
    let link_dir = root.path().join("link_dir");
    symlink(&real_target, &link_dir).unwrap();
    let spec = CadFemBridgeSpec::default();
    let mut db = AssetDb::new();

    let err = run_cad_fem_bridge(&spec, &link_dir, &mut db).expect_err("symlink out_dir");
    assert!(matches!(err, CadFemBridgeError::Io { .. }), "got {err:?}");
    assert_eq!(db.asset_count(), 0);

    let link_with_slash = PathBuf::from(format!("{}/", link_dir.display()));
    let err = run_cad_fem_bridge(&spec, &link_with_slash, &mut db)
        .expect_err("symlink out_dir with trailing slash");
    assert!(matches!(err, CadFemBridgeError::Io { .. }), "got {err:?}");
    assert_eq!(db.asset_count(), 0);

    // 2. Non-existent child under a symlinked parent directory
    let nested_under_link = link_dir.join("child_out");
    let err = run_cad_fem_bridge(&spec, &nested_under_link, &mut db)
        .expect_err("nested under symlink parent");
    assert!(matches!(err, CadFemBridgeError::Io { .. }), "got {err:?}");
    assert!(!real_target.join("child_out").exists());
    assert_eq!(db.asset_count(), 0);

    // 3. Symlink as an existing artifact file target inside a real out_dir
    let real_out = root.path().join("real_out");
    let baseline = run_cad_fem_bridge(&spec, &real_out, &mut db).expect("baseline run");
    let baseline_csv = fs::read(&baseline.csv_artifact.path).unwrap();

    let victim = root.path().join("victim.json");
    fs::write(&victim, b"DO_NOT_OVERWRITE").unwrap();
    fs::remove_file(&baseline.report_artifact.path).unwrap();
    symlink(&victim, &baseline.report_artifact.path).unwrap();

    let mut spec2 = spec.clone();
    spec2.load.tip_force_n = [0.0, 0.0, -800.0];
    let err = run_cad_fem_bridge(&spec2, &real_out, &mut db)
        .expect_err("symlink target file must be rejected");
    assert!(matches!(err, CadFemBridgeError::Io { .. }), "got {err:?}");
    assert_eq!(fs::read(&victim).unwrap(), b"DO_NOT_OVERWRITE");
    assert_eq!(fs::read(&baseline.csv_artifact.path).unwrap(), baseline_csv);
    assert_eq!(
        db.get_by_uri(&baseline.csv_artifact.uri)
            .unwrap()
            .payload
            .as_slice(),
        baseline_csv.as_slice()
    );
}
