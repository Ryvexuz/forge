//! Comprehensive integration tests for the CAD Assembly <-> BOM, Interference & Tolerance Bridge
//! (`IW6-F`).

#[path = "../src/cad_assembly_bom_bridge.rs"]
mod cad_assembly_bom_bridge;

use std::f64::consts::PI;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use assemblies_drawings::{
    BillOfMaterials, BomGrouping, InterferenceOptions, PartId, parse_dxf_r12,
};
use asset_db::{AssetDb, AssetKind, sha256_hex};
use cad_assembly_bom_bridge::{
    BilateralTolerance, CAD_ASSEMBLY_BRIDGE_SCHEMA, CAD_ASSEMBLY_URI_PREFIX,
    CadAssemblyBridgeError, CadAssemblyBridgeSpec, DEFAULT_DXF_ROUND_TRIP_TOL_MM,
    MAX_ASSEMBLY_NAME_LEN, MAX_DIMENSION_MM, MAX_TOLERANCE_MM, analyze_tolerance_stack,
    run_cad_assembly_bom_bridge,
};
use foundation::json::parse_json;

static TEST_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(tag: &str) -> Self {
        let id = TEST_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("forge_iw6_f_{tag}_{pid}_{id}"));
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
        "{label}: expected {expected:.12}, got {actual:.12} (diff = {:.3e} > tol {tol:.3e})",
        (actual - expected).abs()
    );
}

#[test]
fn clearance_assembly_solves_generates_bom_dxf_json_and_registers_assets() {
    let dir = TempDirGuard::new("clearance_e2e");
    let spec = CadAssemblyBridgeSpec::default();
    assert_close(
        spec.nominal_closing_gap_mm(),
        5.0,
        1e-12,
        "default nominal closing gap",
    );
    let mut db = AssetDb::new();

    let report =
        run_cad_assembly_bom_bridge(&spec, dir.path(), &mut db).expect("clearance bridge run");

    // 1. Assembly solver verification
    assert_eq!(report.assembly_name, "bearing_housing_assy");
    assert_eq!(report.part_count, 5);
    assert_eq!(report.mate_count, 4);
    assert!(
        report.solver_iterations > 0,
        "perturbed moving parts must trigger real LM solver iterations"
    );
    assert!(
        report.solver_residual_inf <= 1e-6,
        "residual_inf={} exceeded 1e-6",
        report.solver_residual_inf
    );
    assert_eq!(report.solver_equation_count, 24);
    assert_eq!(report.solver_moving_dof_count, 24);
    assert_eq!(report.solved_poses.len(), 5);

    // Check solved translations of all 5 mated parts
    let p1 = report.solved_poses[&PartId(1)].translation;
    let p2 = report.solved_poses[&PartId(2)].translation;
    let p3 = report.solved_poses[&PartId(3)].translation;
    let p4 = report.solved_poses[&PartId(4)].translation;
    let p5 = report.solved_poses[&PartId(5)].translation;
    assert_close(p1[0], 0.0, 1e-7, "HousingBase.x");
    assert_close(p2[0], 0.0, 1e-7, "EndWall_Left.x");
    assert_close(p2[2], 15.0, 1e-7, "EndWall_Left.z");
    assert_close(p3[0], 105.0, 1e-7, "EndWall_Right.x");
    assert_close(p3[2], 15.0, 1e-7, "EndWall_Right.z");
    assert_close(p4[0], 15.0, 1e-7, "SpacerBlock.x");
    assert_close(p4[1], 12.0, 1e-7, "SpacerBlock.y");
    assert_close(p4[2], 15.0, 1e-7, "SpacerBlock.z");
    assert_close(p5[0], 60.0, 1e-7, "GuideShaft.x");
    assert_close(p5[1], 30.0, 1e-7, "GuideShaft.y");
    assert_close(p5[2], 30.0, 1e-7, "GuideShaft.z");

    // 2. Interference verification: 0 clashes across all 10 part pairs
    assert!(report.interference.is_interference_free);
    assert_eq!(report.interference.total_part_pairs, 10);
    assert_eq!(report.interference.clear_pairs.len(), 10);
    assert!(report.interference.clashes.is_empty());
    assert_close(
        report.interference.total_overlap_volume_mm3,
        0.0,
        1e-12,
        "total overlap volume",
    );

    // 3. BOM verification (ByPartKey groups EndWall_Left & EndWall_Right into qty=2)
    assert_eq!(report.bom.total_instances, 5);
    assert_eq!(report.bom.unique_items, 4);
    let wall_row = report
        .bom
        .rows
        .iter()
        .find(|r| r.part_number == "ASM-WAL-200")
        .expect("grouped end wall BOM row");
    assert_eq!(wall_row.quantity, 2);
    assert_eq!(wall_row.part_ids, vec![PartId(2), PartId(3)]);

    let expected_vol = 120.0 * 60.0 * 15.0
        + 2.0 * (15.0 * 60.0 * 45.0)
        + 45.0 * 36.0 * 30.0
        + PI * 8.0 * 8.0 * 40.0;
    assert_close(
        report.bom.total_volume_mm3,
        expected_vol,
        1e-6,
        "BOM total volume",
    );
    let expected_mass = (120.0 * 60.0 * 15.0) * 1e-3 * 2.70
        + 2.0 * (15.0 * 60.0 * 45.0) * 1e-3 * 7.87
        + (45.0 * 36.0 * 30.0) * 1e-3 * 8.49
        + (PI * 8.0 * 8.0 * 40.0) * 1e-3 * 8.00;
    assert_close(
        report.bom.total_mass_g.expect("total mass"),
        expected_mass,
        1e-6,
        "BOM total mass",
    );

    let parsed_bom = BillOfMaterials::parse_csv(&report.bom_csv).expect("parse BOM CSV");
    assert_eq!(parsed_bom.len(), 4);
    assert_eq!(parsed_bom[0].part_number, report.bom.rows[0].part_number);

    // 4. DXF R12 drawing verification
    assert!(report.dxf_text.contains("AC1009"));
    assert!(report.dxf_text.contains("$INSUNITS"));
    assert!(report.dxf_text.contains("BORDER"));
    assert!(report.dxf_text.contains("TITLEBLOCK"));
    assert!(report.dxf_text.contains("BOM"));
    assert!(report.dxf_round_trip.max_coord_error_mm <= DEFAULT_DXF_ROUND_TRIP_TOL_MM);
    assert!(report.dxf_round_trip.line_count > 20);
    assert!(report.dxf_round_trip.circle_count > 0);
    assert!(report.dxf_round_trip.text_count > 5);
    assert!(report.dxf_round_trip.dimension_count > 0);
    let parsed_dxf = parse_dxf_r12(&report.dxf_text).expect("parse emitted DXF R12");
    assert_eq!(parsed_dxf.acad_version, "AC1009");
    assert_eq!(
        parsed_dxf.entities.len(),
        report.dxf_round_trip.entity_count
    );

    // 5. Disk files match in-memory payloads byte-for-byte
    assert_eq!(
        fs::read(&report.bom_artifact.path).expect("read bom.csv"),
        report.bom_csv.as_bytes()
    );
    assert_eq!(
        fs::read(&report.dxf_artifact.path).expect("read drawing.dxf"),
        report.dxf_text.as_bytes()
    );
    assert_eq!(
        fs::read(&report.report_artifact.path).expect("read report.json"),
        report.report_json.as_bytes()
    );

    // 6. Report JSON structure and cryptographic bindings
    let parsed_json = parse_json(&report.report_json).expect("valid report JSON");
    assert_eq!(
        parsed_json.get("schema").and_then(|v| v.as_str()),
        Some(CAD_ASSEMBLY_BRIDGE_SCHEMA)
    );
    assert_eq!(
        parsed_json
            .get("interference")
            .and_then(|i| i.get("is_interference_free"))
            .and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(
        parsed_json
            .get("bom")
            .and_then(|b| b.get("unique_items"))
            .and_then(|v| v.as_usize()),
        Some(4)
    );
    assert!(report.report_json.contains(&report.bom_artifact.sha256));
    assert!(report.report_json.contains(&report.dxf_artifact.sha256));

    // 7. AssetDb registration and acyclic dependency graph
    assert_eq!(db.asset_count(), 3);
    let base_uri = format!("{CAD_ASSEMBLY_URI_PREFIX}/bearing_housing_assy");
    assert_eq!(report.bom_artifact.uri, format!("{base_uri}/bom.csv"));
    assert_eq!(report.dxf_artifact.uri, format!("{base_uri}/drawing.dxf"));
    assert_eq!(
        report.report_artifact.uri,
        format!("{base_uri}/report.json")
    );
    assert_eq!(report.bom_artifact.kind, AssetKind::Generic);
    assert_eq!(report.dxf_artifact.kind, AssetKind::Generic);
    assert_eq!(report.report_artifact.kind, AssetKind::Generic);

    for (art, bytes) in [
        (&report.bom_artifact, report.bom_csv.as_bytes()),
        (&report.dxf_artifact, report.dxf_text.as_bytes()),
        (&report.report_artifact, report.report_json.as_bytes()),
    ] {
        let rec = db.get_by_uri(&art.uri).expect("registered in AssetDb");
        assert_eq!(rec.id, art.asset_id);
        assert_eq!(rec.payload.as_slice(), bytes);
        assert_eq!(art.byte_len, bytes.len());
        assert_eq!(art.sha256, sha256_hex(bytes));
        assert_eq!(art.sha256.len(), 64);
        assert_eq!(rec.metadata.get("sha256"), Some(&art.sha256));
        assert_eq!(rec.version, 1);
    }

    assert_eq!(
        db.dependencies(report.dxf_artifact.asset_id),
        vec![report.bom_artifact.asset_id]
    );
    let mut report_deps = db.dependencies(report.report_artifact.asset_id);
    report_deps.sort();
    let mut expected_deps = vec![report.bom_artifact.asset_id, report.dxf_artifact.asset_id];
    expected_deps.sort();
    assert_eq!(report_deps, expected_deps);
}

#[test]
fn intentional_shaft_interference_reports_exact_cylinder_box_clash() {
    let dir = TempDirGuard::new("shaft_clash");
    let mut spec = CadAssemblyBridgeSpec {
        assembly_name: "overlong_shaft_assy".to_string(),
        // Inner span = 120 - 30 = 90 mm. Spacer = 45 mm, Shaft = 48 mm -> 3.0 mm penetration
        // into EndWall_Right (X in [105, 120]).
        shaft_length_mm: 48.0,
        ..CadAssemblyBridgeSpec::default()
    };
    spec.gap_lower_limit_mm = Some(0.0);
    spec.gap_upper_limit_mm = Some(5.0);
    assert_close(
        spec.nominal_closing_gap_mm(),
        -3.0,
        1e-12,
        "overlong shaft nominal closing gap",
    );

    let mut db = AssetDb::new();
    let report =
        run_cad_assembly_bom_bridge(&spec, dir.path(), &mut db).expect("interfering bridge run");

    assert!(!report.interference.is_interference_free);
    assert_eq!(report.interference.total_part_pairs, 10);
    assert_eq!(report.interference.clashes.len(), 1);
    assert_eq!(report.interference.clear_pairs.len(), 9);

    let clash = &report.interference.clashes[0];
    assert_eq!(clash.part_a, PartId(3));
    assert_eq!(clash.part_b, PartId(5));
    assert_eq!(clash.part_a_name, "EndWall_Right");
    assert_eq!(clash.part_b_name, "GuideShaft");

    let expected_vol = PI * 8.0 * 8.0 * 3.0;
    assert_close(
        clash.overlap_volume_mm3,
        expected_vol,
        1e-6,
        "shaft-wall clash vol",
    );
    assert_close(
        report.interference.total_overlap_volume_mm3,
        expected_vol,
        1e-6,
        "total overlap vol",
    );
    assert_close(clash.bbox_min[0], 105.0, 1e-6, "clash bbox_min.x");
    assert_close(clash.bbox_max[0], 108.0, 1e-6, "clash bbox_max.x");
    assert_close(clash.bbox_min[1], 22.0, 1e-6, "clash bbox_min.y");
    assert_close(clash.bbox_max[1], 38.0, 1e-6, "clash bbox_max.y");
    assert_close(clash.bbox_min[2], 22.0, 1e-6, "clash bbox_min.z");
    assert_close(clash.bbox_max[2], 38.0, 1e-6, "clash bbox_max.z");

    // Nominal gap is -3.0 mm, so tolerance stack verdict must fail the >= 0.0 lower limit!
    assert_close(
        report.tolerance_stack.worst_case.nominal,
        -3.0,
        1e-9,
        "nominal gap",
    );
    assert!(!report.tolerance_stack.worst_case_verdict.passes);
    assert!(!report.tolerance_stack.rss_verdict.passes);

    // Setting min_overlap_volume_mm3 above the clash volume filters it out deterministically.
    let dir_filtered = TempDirGuard::new("shaft_clash_filtered");
    let mut filtered_spec = spec.clone();
    filtered_spec.interference_options = InterferenceOptions {
        min_overlap_volume_mm3: expected_vol + 1.0,
        ..InterferenceOptions::default()
    };
    let mut db2 = AssetDb::new();
    let filtered = run_cad_assembly_bom_bridge(&filtered_spec, dir_filtered.path(), &mut db2)
        .expect("filtered run");
    assert!(filtered.interference.is_interference_free);
    assert!(filtered.interference.clashes.is_empty());
}

#[test]
fn multi_clash_box_box_and_partial_cylinder_clip_report_exact_volumes() {
    let dir = TempDirGuard::new("multi_clash");
    // Inner span = 90 mm. Spacer = 96 mm -> penetrates EndWall_Right by 6 mm (Box-Box).
    // Shaft starts at X = 15 + 96 = 111 mm, length 10 mm -> overlaps EndWall_Right on [111, 120]
    // (9 mm axial overlap), AND radius = 18 mm > spacer_height/2 = 15 mm -> clips into
    // HousingBase (Z <= 15 mm) along its full 10 mm length!
    let spec = CadAssemblyBridgeSpec {
        assembly_name: "multi_clash_assy".to_string(),
        spacer_length_mm: 96.0,
        shaft_length_mm: 10.0,
        shaft_radius_mm: 18.0,
        ..CadAssemblyBridgeSpec::default()
    };
    let mut db = AssetDb::new();
    let report = run_cad_assembly_bom_bridge(&spec, dir.path(), &mut db).expect("multi clash run");

    assert!(!report.interference.is_interference_free);
    // Clashes sorted by (part_a, part_b):
    // 1. (1 HousingBase, 5 GuideShaft) — circular segment below Z=15 along X in [111, 120] (base ends at 120!)
    // 2. (3 EndWall_Right, 4 SpacerBlock) — 6 x 36 x 30 = 6480 mm³
    // 3. (3 EndWall_Right, 5 GuideShaft) — cylinder clipped by Z >= 15 along X in [111, 120] (9 mm)
    let pairs: Vec<(PartId, PartId)> = report
        .interference
        .clashes
        .iter()
        .map(|c| (c.part_a, c.part_b))
        .collect();
    assert_eq!(
        pairs,
        vec![
            (PartId(1), PartId(5)),
            (PartId(3), PartId(4)),
            (PartId(3), PartId(5)),
        ]
    );
    assert_eq!(report.interference.clear_pairs.len(), 7);

    // Exact circular segment area for radius r = 18, distance to chord d = 15:
    // A_seg = r^2 * acos(d/r) - d * sqrt(r^2 - d^2)
    let r = 18.0_f64;
    let d = 15.0_f64;
    let seg_area = r * r * (d / r).acos() - d * (r * r - d * d).sqrt();
    let full_circle = PI * r * r;
    // Axial overlap with HousingBase (X in [0, 120]) and EndWall_Right (X in [105, 120]) is [111, 120] = 9 mm.
    let expected_base_shaft = seg_area * 9.0;
    let expected_wall_spacer = 6.0 * 36.0 * 30.0;
    let expected_wall_shaft = (full_circle - seg_area) * 9.0;

    assert_close(
        report.interference.clashes[0].overlap_volume_mm3,
        expected_base_shaft,
        1e-6,
        "HousingBase-GuideShaft segment clash",
    );
    assert_close(
        report.interference.clashes[1].overlap_volume_mm3,
        expected_wall_spacer,
        1e-6,
        "EndWall_Right-SpacerBlock box clash",
    );
    assert_close(
        report.interference.clashes[2].overlap_volume_mm3,
        expected_wall_shaft,
        1e-6,
        "EndWall_Right-GuideShaft clipped cylinder clash",
    );
    assert_close(
        report.interference.total_overlap_volume_mm3,
        expected_base_shaft + expected_wall_spacer + expected_wall_shaft,
        1e-6,
        "total multi-clash overlap volume",
    );
}

#[test]
fn tolerance_stack_math_matches_analytical_worst_case_rss_modified_rss_and_cpk() {
    // Symmetric default tolerances:
    // housing: +120 ± 0.20
    // wall_l:  -15  ± 0.10
    // wall_r:  -15  ± 0.10
    // spacer:  -45  ± 0.10
    // shaft:   -40  ± 0.10
    // Nominal = 5.0 mm
    // Worst-case half band = 0.20 + 4 * 0.10 = 0.60 -> [4.40, 5.60]
    // RSS half band (3*sigma) = sqrt(0.20^2 + 4 * 0.10^2) = sqrt(0.08)
    // RSS sigma = sqrt(0.08) / 3.0
    // Modified RSS (1.5x) half band = 1.5 * sqrt(0.08)
    let spec = CadAssemblyBridgeSpec::default();
    let ts = analyze_tolerance_stack(&spec).expect("tolerance stack");

    assert_eq!(ts.contributor_count, 5);
    assert_close(ts.worst_case.nominal, 5.0, 1e-12, "wc nominal");
    assert_close(ts.worst_case.min, 4.4, 1e-12, "wc min");
    assert_close(ts.worst_case.max, 5.6, 1e-12, "wc max");
    assert_eq!(ts.worst_case.sigma, None);

    let rss_band = 0.08_f64.sqrt();
    let rss_sigma = rss_band / 3.0;
    assert_close(ts.rss.nominal, 5.0, 1e-12, "rss nominal");
    assert_close(ts.rss.mean, 5.0, 1e-12, "rss mean");
    assert_close(ts.rss.min, 5.0 - rss_band, 1e-12, "rss min");
    assert_close(ts.rss.max, 5.0 + rss_band, 1e-12, "rss max");
    assert_close(
        ts.rss.sigma.expect("rss sigma"),
        rss_sigma,
        1e-12,
        "rss sigma",
    );

    let mod_band = 1.5 * rss_band;
    assert_close(ts.modified_rss.min, 5.0 - mod_band, 1e-12, "mod rss min");
    assert_close(ts.modified_rss.max, 5.0 + mod_band, 1e-12, "mod rss max");
    assert_close(
        ts.modified_rss.sigma.expect("mod rss sigma"),
        1.5 * rss_sigma,
        1e-12,
        "mod rss sigma",
    );

    // RSS <= Modified RSS <= Worst-case bands
    assert!(ts.rss.max - ts.rss.min <= ts.modified_rss.max - ts.modified_rss.min + 1e-12);
    assert!(
        ts.modified_rss.max - ts.modified_rss.min <= ts.worst_case.max - ts.worst_case.min + 1e-12
    );

    // Variance shares: housing = 0.04 / 0.08 = 50%, each of the other 4 = 0.01 / 0.08 = 12.5%
    assert_eq!(ts.variance_contributions_pct.len(), 5);
    assert_eq!(
        ts.variance_contributions_pct[0].contributor_name,
        "housing_length"
    );
    assert_close(
        ts.variance_contributions_pct[0].percent,
        50.0,
        1e-9,
        "housing variance %",
    );
    let total_pct: f64 = ts
        .variance_contributions_pct
        .iter()
        .map(|v| v.percent)
        .sum();
    assert_close(total_pct, 100.0, 1e-9, "variance shares sum to 100%");

    // Verdicts against [3.5, 6.5]: all pass, exact margins & Cpk = (5.0 - 3.5) / (3 * rss_sigma)
    assert!(ts.worst_case_verdict.passes);
    assert!(ts.rss_verdict.passes);
    assert!(ts.modified_rss_verdict.passes);
    assert_close(
        ts.worst_case_verdict.margin_low.unwrap(),
        0.9,
        1e-12,
        "wc low margin",
    );
    assert_close(
        ts.worst_case_verdict.margin_high.unwrap(),
        0.9,
        1e-12,
        "wc high margin",
    );
    let expected_cpk = 1.5 / rss_band;
    assert_close(ts.rss_verdict.cpk.unwrap(), expected_cpk, 1e-12, "rss cpk");

    // Asymmetric tolerances shift the statistical mean!
    let asym_spec = CadAssemblyBridgeSpec {
        housing_length_tol_mm: BilateralTolerance::new(0.40, 0.00), // mean shift +0.20
        wall_thickness_tol_mm: BilateralTolerance::symmetric(0.0),
        spacer_length_tol_mm: BilateralTolerance::symmetric(0.0),
        shaft_length_tol_mm: BilateralTolerance::new(0.00, 0.20), // negative dir -> mean shift +0.10
        ..CadAssemblyBridgeSpec::default()
    };
    let asym = analyze_tolerance_stack(&asym_spec).expect("asymmetric stack");
    assert_close(asym.rss.nominal, 5.0, 1e-12, "asym nominal");
    assert_close(asym.rss.mean, 5.3, 1e-12, "asym shifted mean");
    assert_close(asym.worst_case.min, 5.0, 1e-12, "asym wc min");
    assert_close(asym.worst_case.max, 5.6, 1e-12, "asym wc max");

    // Zero-variance exact nominal stack succeeds cleanly without erroring on contributions.
    let zero_tol = CadAssemblyBridgeSpec {
        housing_length_tol_mm: BilateralTolerance::symmetric(0.0),
        wall_thickness_tol_mm: BilateralTolerance::symmetric(0.0),
        spacer_length_tol_mm: BilateralTolerance::symmetric(0.0),
        shaft_length_tol_mm: BilateralTolerance::symmetric(0.0),
        ..CadAssemblyBridgeSpec::default()
    };
    let z = analyze_tolerance_stack(&zero_tol).expect("zero-tol stack");
    assert_close(z.rss.sigma.unwrap(), 0.0, 1e-12, "zero sigma");
    assert!(z.variance_contributions_pct.is_empty());
    assert_eq!(z.rss_verdict.cpk, None);
    assert!(z.rss_verdict.passes);
}

#[test]
fn outputs_are_byte_deterministic_republish_is_idempotent_and_by_instance_bom_works() {
    let dir_a = TempDirGuard::new("det_a");
    let dir_b = TempDirGuard::new("det_b");
    let spec = CadAssemblyBridgeSpec {
        bom_grouping: BomGrouping::ByInstance,
        ..CadAssemblyBridgeSpec::default()
    };

    let mut db_a = AssetDb::new();
    let mut db_b = AssetDb::new();
    let rep_a = run_cad_assembly_bom_bridge(&spec, dir_a.path(), &mut db_a).expect("run A");
    let rep_b = run_cad_assembly_bom_bridge(&spec, dir_b.path(), &mut db_b).expect("run B");

    // ByInstance lists all 5 part instances individually.
    assert_eq!(rep_a.bom.unique_items, 5);
    assert_eq!(rep_a.bom.total_instances, 5);

    // Byte-for-byte determinism across independent runs
    assert_eq!(rep_a.bom_csv, rep_b.bom_csv);
    assert_eq!(rep_a.dxf_text, rep_b.dxf_text);
    assert_eq!(rep_a.report_json, rep_b.report_json);
    assert_eq!(rep_a.bom_artifact.sha256, rep_b.bom_artifact.sha256);
    assert_eq!(rep_a.dxf_artifact.sha256, rep_b.dxf_artifact.sha256);
    assert_eq!(rep_a.report_artifact.sha256, rep_b.report_artifact.sha256);
    assert_eq!(rep_a.interference, rep_b.interference);
    assert_eq!(rep_a.tolerance_stack, rep_b.tolerance_stack);

    // Idempotent re-publish into same AssetDb keeps count = 3 and version = 1
    let rep_a2 = run_cad_assembly_bom_bridge(&spec, dir_a.path(), &mut db_a).expect("re-run A");
    assert_eq!(rep_a2.bom_artifact.asset_id, rep_a.bom_artifact.asset_id);
    assert_eq!(db_a.asset_count(), 3);
    assert_eq!(
        db_a.get_by_uri(&rep_a.report_artifact.uri)
            .expect("report rec")
            .version,
        1
    );

    // Parametric edit bumps asset version to 2 and changes digests
    let edited = CadAssemblyBridgeSpec {
        housing_length_mm: 130.0,
        ..spec
    };
    let rep_edit =
        run_cad_assembly_bom_bridge(&edited, dir_a.path(), &mut db_a).expect("edited run");
    assert_eq!(db_a.asset_count(), 3);
    assert_eq!(rep_edit.bom_artifact.asset_id, rep_a.bom_artifact.asset_id);
    assert_ne!(rep_edit.bom_artifact.sha256, rep_a.bom_artifact.sha256);
    assert_ne!(rep_edit.dxf_artifact.sha256, rep_a.dxf_artifact.sha256);
    assert_ne!(
        rep_edit.report_artifact.sha256,
        rep_a.report_artifact.sha256
    );
    assert_eq!(
        db_a.get_by_uri(&rep_edit.report_artifact.uri)
            .expect("edited rec")
            .version,
        2
    );
}

fn assert_fails_closed(spec: &CadAssemblyBridgeSpec, out_dir: &Path, needle: &str) {
    let mut db = AssetDb::new();
    let err = run_cad_assembly_bom_bridge(spec, out_dir, &mut db)
        .expect_err("invalid input must fail closed");
    assert!(
        matches!(err, CadAssemblyBridgeError::Validation(_)),
        "expected Validation error, got {err:?}"
    );
    let msg = err.to_string();
    assert!(
        msg.contains(needle),
        "error `{msg}` did not contain expected substring `{needle}`"
    );
    assert_eq!(db.asset_count(), 0, "AssetDb must stay untouched on error");
    assert!(
        !out_dir.exists(),
        "out_dir `{}` must not be created on validation failure",
        out_dir.display()
    );
}

#[test]
fn fail_closed_validation_rejects_bad_names_paths_dimensions_and_tolerances() {
    let dir = TempDirGuard::new("fail_closed");

    // Unsafe assembly names (empty, traversal, separators, spaces, control chars, too long)
    for bad_name in [
        "",
        "../escape",
        "a/b",
        "a\\b",
        "C:evil",
        "has space",
        "line\nbreak",
        "nul\0byte",
        &"a".repeat(MAX_ASSEMBLY_NAME_LEN + 1),
    ] {
        let s = CadAssemblyBridgeSpec {
            assembly_name: bad_name.to_string(),
            ..CadAssemblyBridgeSpec::default()
        };
        assert_fails_closed(&s, dir.path(), "assembly_name");
    }

    // Unsafe out_dir paths
    let valid_spec = CadAssemblyBridgeSpec::default();
    let mut db = AssetDb::new();
    for bad_dir in [
        Path::new(""),
        Path::new("nested/../escape"),
        Path::new("dir\nctrl"),
    ] {
        let err = run_cad_assembly_bom_bridge(&valid_spec, bad_dir, &mut db)
            .expect_err("unsafe out_dir must fail closed");
        assert!(matches!(err, CadAssemblyBridgeError::Validation(_)));
        assert_eq!(db.asset_count(), 0);
    }

    // Non-positive, non-finite, and out-of-range dimensions
    for bad_val in [
        0.0,
        -1.0,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        MAX_DIMENSION_MM + 1.0,
    ] {
        let s = CadAssemblyBridgeSpec {
            housing_length_mm: bad_val,
            ..CadAssemblyBridgeSpec::default()
        };
        assert_fails_closed(&s, dir.path(), "housing_length_mm");

        let s = CadAssemblyBridgeSpec {
            shaft_radius_mm: bad_val,
            ..CadAssemblyBridgeSpec::default()
        };
        assert_fails_closed(&s, dir.path(), "shaft_radius_mm");
    }

    // Geometric envelope violations
    let s = CadAssemblyBridgeSpec {
        wall_thickness_mm: 60.0, // 2 * 60 >= 120
        ..CadAssemblyBridgeSpec::default()
    };
    assert_fails_closed(&s, dir.path(), "wall_thickness_mm");

    let s = CadAssemblyBridgeSpec {
        spacer_width_mm: 65.0, // > housing_width_mm (60)
        ..CadAssemblyBridgeSpec::default()
    };
    assert_fails_closed(&s, dir.path(), "spacer_width_mm");

    // Non-finite, negative, and excessive tolerances
    for bad_tol in [-0.01, f64::NAN, f64::INFINITY, MAX_TOLERANCE_MM + 1.0] {
        let s = CadAssemblyBridgeSpec {
            housing_length_tol_mm: BilateralTolerance::new(bad_tol, 0.1),
            ..CadAssemblyBridgeSpec::default()
        };
        assert_fails_closed(&s, dir.path(), "housing_length_tol_mm");

        let s = CadAssemblyBridgeSpec {
            shaft_length_tol_mm: BilateralTolerance::new(0.1, bad_tol),
            ..CadAssemblyBridgeSpec::default()
        };
        assert_fails_closed(&s, dir.path(), "shaft_length_tol_mm");
    }

    // Invalid tolerance stack limits & modified RSS factor
    let s = CadAssemblyBridgeSpec {
        gap_lower_limit_mm: None,
        gap_upper_limit_mm: None,
        ..CadAssemblyBridgeSpec::default()
    };
    assert_fails_closed(&s, dir.path(), "gap_lower_limit_mm");

    let s = CadAssemblyBridgeSpec {
        gap_lower_limit_mm: Some(5.0),
        gap_upper_limit_mm: Some(5.0),
        ..CadAssemblyBridgeSpec::default()
    };
    assert_fails_closed(&s, dir.path(), "gap_lower_limit_mm");

    let s = CadAssemblyBridgeSpec {
        gap_lower_limit_mm: Some(f64::NAN),
        ..CadAssemblyBridgeSpec::default()
    };
    assert_fails_closed(&s, dir.path(), "gap_lower_limit_mm");

    let s = CadAssemblyBridgeSpec {
        modified_rss_factor: 0.9,
        ..CadAssemblyBridgeSpec::default()
    };
    assert_fails_closed(&s, dir.path(), "modified_rss_factor");

    // Invalid interference options
    let mut s = CadAssemblyBridgeSpec::default();
    s.interference_options.min_overlap_volume_mm3 = -0.1;
    assert_fails_closed(&s, dir.path(), "min_overlap_volume_mm3");

    let mut s = CadAssemblyBridgeSpec::default();
    s.interference_options.aabb_pad_mm = f64::NAN;
    assert_fails_closed(&s, dir.path(), "aabb_pad_mm");

    // Invalid title block fields
    let s = CadAssemblyBridgeSpec {
        drawing_number: "DWG\nINJECT".to_string(),
        ..CadAssemblyBridgeSpec::default()
    };
    assert_fails_closed(&s, dir.path(), "drawing_number");
}
