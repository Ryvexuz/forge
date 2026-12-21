//! IW8-E: Integration tests for the Crash-Sim IO <-> Crash-Sim-Core / AssetDb bridge.

#[path = "../src/crash_io_bridge.rs"]
mod crash_io_bridge;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use asset_db::{AssetDb, AssetKind, sha256_hex};
use crash_io_bridge::{
    BRIDGE_TOOL_NAME, CrashBodySource, CrashIoBridgeError, CrashIoBridgeReport, CrashIoBridgeSpec,
    LatticeBodySpec, MANIFEST_SCHEMA, MAX_NAME_LEN, ROLES, URI_PREFIX, VERIFICATION_SCHEMA,
    artifact_file_names, bridge_uri_prefix, run_crash_io_bridge, validate_name,
};
use crash_sim_io::{format, gltf_export, replay, trajectory};
use foundation::json::{JsonValue, parse_json};

fn scratch_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "forge-iw8e-{tag}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

fn read_bytes(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap_or_else(|e| panic!("failed reading {}: {e}", path.display()))
}

fn collect_relative_files(root: &Path) -> BTreeSet<PathBuf> {
    let mut out = BTreeSet::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("read_dir") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                stack.push(path);
            } else {
                let rel = path.strip_prefix(root).expect("strip prefix").to_path_buf();
                out.insert(rel);
            }
        }
    }
    out
}

fn db_snapshot(db: &AssetDb, name: &str) -> Vec<(String, u64, String)> {
    let prefix = bridge_uri_prefix(name);
    artifact_file_names(name)
        .iter()
        .filter_map(|file| {
            db.get_by_uri(&format!("{prefix}/{file}"))
                .map(|r| (r.uri.clone(), r.version, sha256_hex(&r.payload)))
        })
        .collect()
}

fn run_demo(tag: &str, name: &str) -> (PathBuf, AssetDb, CrashIoBridgeReport) {
    let dir = scratch_dir(tag);
    let mut db = AssetDb::new();
    let report = run_crash_io_bridge(&CrashIoBridgeSpec::demo(name), &dir, &mut db)
        .expect("demo bridge run succeeds");
    (dir, db, report)
}

// ----------------------------------------------------------------- happy path

#[test]
fn demo_happy_path_writes_verifies_and_registers_all_artifacts() {
    let (dir, db, report) = run_demo("happy", "frontal_sled");

    assert_eq!(report.name, "frontal_sled");
    assert_eq!(report.source_kind, "procedural_lattice");
    assert_eq!(report.out_dir, dir.join("frontal_sled"));
    assert_eq!(report.node_count, 12); // (2+1)*(1+1)*(1+1)
    assert!(report.beam_count > 12);
    assert_eq!(report.weld_count, 1);
    assert_eq!(report.plane_count, 1);
    assert_eq!(report.sample_count, 26); // t=0 + 25 steps
    assert!(
        report.first_contact_s.is_some(),
        "lattice should hit the rigid barrier wall"
    );
    assert!(
        report.max_beam_strain > 0.0,
        "barrier impact should induce measurable beam strain"
    );
    assert!(report.lsdyna_source_sha256.is_none());

    // Roundtrip fidelity assertions.
    let f = &report.fidelity;
    assert_eq!(f.bsn_version, 4);
    assert!(f.bsn_structural_exact);
    assert!(f.bsn_canonical_byte_exact);
    assert_eq!(
        f.total_mass_before_kg.to_bits(),
        f.total_mass_after_kg.to_bits()
    );
    assert!((f.total_mass_after_kg - 144.0).abs() < 1e-12); // 12 nodes * 12 kg
    assert_eq!(f.sim_state_hash_original, f.sim_state_hash_reparsed);
    assert_eq!(f.sim_state_hash_original.len(), 16);
    assert!(f.sim_roundtrip_bit_exact);
    assert!(f.replay_structural_exact);
    assert!(f.replay_canonical_byte_exact);
    assert_eq!(f.replay_positions_hash.len(), 16);
    assert!(f.trajectory_byte_exact);
    assert_eq!(f.trajectory_frames_verified, 26);
    assert_eq!(f.trajectory_rows_verified, 26 * 12);
    assert!(f.gltf_byte_exact);
    assert_eq!(f.gltf_structure, "skin");
    assert_eq!(f.gltf_frame_count, 26);
    assert!(f.gltf_summary.contains("frames=26"));

    // All 6 artifacts exist on disk, match report digests, and are registered in AssetDb.
    assert_eq!(report.artifacts.len(), ROLES.len());
    let expected_files = artifact_file_names("frontal_sled");
    let expected_kinds = [
        AssetKind::Generic,
        AssetKind::Generic,
        AssetKind::Generic,
        AssetKind::Mesh,
        AssetKind::Generic,
        AssetKind::Generic,
    ];
    for (idx, role) in ROLES.iter().enumerate() {
        let art = report.artifact(role).expect("artifact for role");
        assert_eq!(art.file, expected_files[idx]);
        assert_eq!(art.kind, expected_kinds[idx]);
        assert_eq!(
            art.uri,
            format!("{URI_PREFIX}/frontal_sled/{}", expected_files[idx])
        );
        assert_eq!(
            art.path,
            dir.join("frontal_sled").join(&expected_files[idx])
        );

        let disk_bytes = read_bytes(&art.path);
        assert_eq!(disk_bytes.len(), art.byte_len);
        assert_eq!(sha256_hex(&disk_bytes), art.sha256);

        let rec = db.get_by_uri(&art.uri).expect("asset registered in db");
        assert_eq!(rec.id, art.asset_id);
        assert_eq!(rec.kind, art.kind);
        assert_eq!(rec.version, 1);
        assert_eq!(rec.payload.as_slice(), disk_bytes.as_slice());
        assert_eq!(rec.metadata.get("role").map(String::as_str), Some(*role));
        assert_eq!(rec.metadata.get("sha256"), Some(&art.sha256));
        assert_eq!(
            rec.metadata.get("tool").map(String::as_str),
            Some(BRIDGE_TOOL_NAME)
        );
        assert_eq!(
            rec.metadata.get("source").map(String::as_str),
            Some("procedural_lattice")
        );
    }

    // No staging leftovers remain on disk.
    let actual_files = collect_relative_files(&dir);
    let expected_tree: BTreeSet<PathBuf> = expected_files
        .iter()
        .map(|f| PathBuf::from("frontal_sled").join(f))
        .collect();
    assert_eq!(actual_files, expected_tree);

    // Dependency DAG edges.
    let id = |role: &str| report.artifact(role).unwrap().asset_id;
    assert!(db.dependencies(id("body_bsn")).is_empty());
    assert_eq!(db.dependencies(id("replay_rpl")), vec![id("body_bsn")]);
    assert_eq!(db.dependencies(id("trajectory_csv")), vec![id("body_bsn")]);
    let gltf_deps: BTreeSet<_> = db.dependencies(id("gltf_mesh")).into_iter().collect();
    assert_eq!(
        gltf_deps,
        [id("body_bsn"), id("replay_rpl")].into_iter().collect()
    );
    let ver_deps: BTreeSet<_> = db.dependencies(id("verification")).into_iter().collect();
    assert_eq!(
        ver_deps,
        [
            id("body_bsn"),
            id("replay_rpl"),
            id("trajectory_csv"),
            id("gltf_mesh")
        ]
        .into_iter()
        .collect()
    );
    let man_deps: BTreeSet<_> = db.dependencies(id("manifest")).into_iter().collect();
    assert_eq!(
        man_deps,
        [
            id("body_bsn"),
            id("replay_rpl"),
            id("trajectory_csv"),
            id("gltf_mesh"),
            id("verification")
        ]
        .into_iter()
        .collect()
    );

    // Independently re-parse every artifact from disk.
    let bsn_disk = String::from_utf8(read_bytes(&report.artifact("body_bsn").unwrap().path))
        .expect("utf8 bsn");
    let parsed_body = format::parse(&bsn_disk).expect("disk bsn parses");
    assert_eq!(format::write(&parsed_body), bsn_disk);
    assert_eq!(parsed_body.nodes.len(), 12);
    assert_eq!(parsed_body.welds.len(), 1);

    let rpl_disk = String::from_utf8(read_bytes(&report.artifact("replay_rpl").unwrap().path))
        .expect("utf8 rpl");
    let parsed_rpl = replay::parse_replay(&rpl_disk).expect("disk rpl parses");
    assert_eq!(replay::write_replay(&parsed_rpl), rpl_disk);
    assert_eq!(parsed_rpl.frames.len(), 26);

    let traj_disk = String::from_utf8(read_bytes(&report.artifact("trajectory_csv").unwrap().path))
        .expect("utf8 trajectory");
    assert!(traj_disk.starts_with(trajectory::HEADER_V2));
    assert!(traj_disk.contains(trajectory::COLUMNS));

    let gltf_disk = String::from_utf8(read_bytes(&report.artifact("gltf_mesh").unwrap().path))
        .expect("utf8 gltf");
    let gltf_val = parse_json(&gltf_disk).expect("valid gltf json");
    assert_eq!(
        gltf_val
            .get("asset")
            .and_then(|a| a.get("version"))
            .and_then(JsonValue::as_str),
        Some("2.0")
    );
    assert_eq!(
        gltf_val
            .get("asset")
            .and_then(|a| a.get("generator"))
            .and_then(JsonValue::as_str),
        Some(gltf_export::GENERATOR)
    );

    let ver_val = parse_json(&report.verification_json).expect("valid verification json");
    assert_eq!(
        ver_val.get("schema").and_then(JsonValue::as_str),
        Some(VERIFICATION_SCHEMA)
    );
    assert_eq!(
        ver_val
            .get("roundtrip")
            .and_then(|r| r.get("sim_roundtrip_bit_exact"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    let man_val = parse_json(&report.manifest_json).expect("valid manifest json");
    assert_eq!(
        man_val.get("schema").and_then(JsonValue::as_str),
        Some(MANIFEST_SCHEMA)
    );
    let man_entries = man_val
        .get("artifacts")
        .and_then(JsonValue::as_array)
        .expect("manifest artifacts array");
    assert_eq!(man_entries.len(), 5);
    for entry in man_entries {
        let role = entry.get("role").and_then(JsonValue::as_str).unwrap();
        let digest = entry.get("sha256").and_then(JsonValue::as_str).unwrap();
        let art = report.artifact(role).unwrap();
        assert_eq!(digest, art.sha256, "manifest sha256 matches {role}");
    }
}

// -------------------------------------------------- deterministic roundtrip

#[test]
fn repeated_runs_are_byte_for_byte_deterministic() {
    let (_dir_a, _db_a, rep_a) = run_demo("det_a", "repeat_check");
    let (_dir_b, _db_b, rep_b) = run_demo("det_b", "repeat_check");

    assert_eq!(rep_a.bsn_text, rep_b.bsn_text);
    assert_eq!(rep_a.replay_text, rep_b.replay_text);
    assert_eq!(rep_a.trajectory_text, rep_b.trajectory_text);
    assert_eq!(rep_a.deformed_gltf_json, rep_b.deformed_gltf_json);
    assert_eq!(rep_a.verification_json, rep_b.verification_json);
    assert_eq!(rep_a.manifest_json, rep_b.manifest_json);
    assert_eq!(rep_a.fidelity, rep_b.fidelity);

    for (a, b) in rep_a.artifacts.iter().zip(rep_b.artifacts.iter()) {
        assert_eq!(a.role, b.role);
        assert_eq!(a.sha256, b.sha256);
        assert_eq!(a.byte_len, b.byte_len);
    }
}

#[test]
fn bsn_text_roundtrip_matches_procedural_run_bit_for_bit() {
    let (_dir1, _db1, proc_rep) = run_demo("bsn_src_proc", "roundtrip_body");

    let dir2 = scratch_dir("bsn_src_text");
    let mut db2 = AssetDb::new();
    let spec2 = CrashIoBridgeSpec::from_bsn("roundtrip_body", proc_rep.bsn_text.clone());
    let bsn_rep = run_crash_io_bridge(&spec2, &dir2, &mut db2).expect("bsn_text run succeeds");

    assert_eq!(bsn_rep.source_kind, "bsn_text");
    assert_eq!(bsn_rep.bsn_text, proc_rep.bsn_text);
    assert_eq!(bsn_rep.replay_text, proc_rep.replay_text);
    assert_eq!(bsn_rep.trajectory_text, proc_rep.trajectory_text);
    assert_eq!(bsn_rep.deformed_gltf_json, proc_rep.deformed_gltf_json);
    assert_eq!(
        bsn_rep.fidelity.sim_state_hash_original,
        proc_rep.fidelity.sim_state_hash_original
    );
    assert_eq!(
        bsn_rep.fidelity.replay_positions_hash,
        proc_rep.fidelity.replay_positions_hash
    );
}

#[test]
fn force_beams_gltf_and_trajectory_stride_options_work() {
    let dir = scratch_dir("beams_stride");
    let mut db = AssetDb::new();
    let mut spec = CrashIoBridgeSpec::demo("beams_run");
    spec.force_beams_gltf = true;
    spec.beam_radius_m = 0.03;
    spec.trajectory_stride = 5;
    spec.steps = 25;

    let report = run_crash_io_bridge(&spec, &dir, &mut db).expect("beams run succeeds");
    assert_eq!(report.fidelity.gltf_structure, "beams");
    assert_eq!(report.fidelity.trajectory_frames_verified, 6); // 0, 5, 10, 15, 20, 25
    assert_eq!(report.fidelity.trajectory_rows_verified, 6 * 12);
    assert!(report.fidelity.gltf_byte_exact);
}

#[test]
fn minimal_bsn_v1_body_roundtrips_cleanly() {
    let bsn_v1 = "\
bsn 1
material steel stiffness 15000 damping 60
node 0 0 0.5 0 mass 10
node 1 1 0.5 0 mass 10
beam 0 1 steel
group body 0 1
velocity body 2 0 0
";
    let dir = scratch_dir("bsn_v1");
    let mut db = AssetDb::new();
    let mut spec = CrashIoBridgeSpec::from_bsn("bar_v1", bsn_v1);
    spec.steps = 10;
    spec.substeps = 8;

    let report = run_crash_io_bridge(&spec, &dir, &mut db).expect("bsn v1 succeeds");
    assert_eq!(report.fidelity.bsn_version, 1);
    assert_eq!(report.node_count, 2);
    assert_eq!(report.beam_count, 1);
    assert_eq!(report.weld_count, 0);
    assert_eq!(report.fidelity.gltf_structure, "beams");
    assert!(report.fidelity.bsn_structural_exact);
    assert!(report.fidelity.sim_roundtrip_bit_exact);
}

#[test]
fn lsdyna_deck_ingest_normalizes_simulates_and_roundtrips() {
    let k_deck = "\
*KEYWORD
*TITLE
Minimal SI Beam Box
*NODE
1, 0.0, 0.5, 0.0, 0, 0
2, 1.0, 0.5, 0.0, 0, 0
3, 0.0, 1.5, 0.0, 0, 0
4, 1.0, 1.5, 0.0, 0, 0
*PART
Frame Part
1, 1, 1
*SECTION_SHELL
1, 2, 0.833, 2
0.002, 0.002, 0.002, 0.002
*MAT_ELASTIC
1, 7850.0, 210000000000.0, 0.3
*ELEMENT_BEAM
1, 1, 1, 2
2, 1, 3, 4
3, 1, 1, 3
4, 1, 2, 4
5, 1, 1, 4
*ELEMENT_MASS
1, 1, 12.0
2, 2, 12.0
3, 3, 12.0
4, 4, 12.0
*INITIAL_VELOCITY
0, 5.0, 0.0, 0.0, 0.0, 0.0, 0.0
*END
";
    let dir = scratch_dir("lsdyna_ok");
    let mut db = AssetDb::new();
    let mut spec = CrashIoBridgeSpec::from_lsdyna("dyna_frame", k_deck);
    spec.steps = 12;
    spec.substeps = 16;

    let report = run_crash_io_bridge(&spec, &dir, &mut db).expect("lsdyna ingest succeeds");
    assert_eq!(report.source_kind, "lsdyna_deck");
    assert_eq!(report.node_count, 4);
    assert_eq!(report.beam_count, 5);
    assert!(
        report
            .lsdyna_source_sha256
            .as_ref()
            .is_some_and(|s| s.len() == 64)
    );
    assert!(report.fidelity.bsn_structural_exact);
    assert!(report.fidelity.sim_roundtrip_bit_exact);
    assert!(report.fidelity.replay_canonical_byte_exact);
    assert!(report.fidelity.trajectory_byte_exact);
    assert!(report.fidelity.gltf_byte_exact);
}

#[test]
fn rerun_overwrites_atomically_and_bumps_asset_versions() {
    let dir = scratch_dir("rerun");
    let mut db = AssetDb::new();

    let first = run_crash_io_bridge(&CrashIoBridgeSpec::demo("republish"), &dir, &mut db)
        .expect("first run succeeds");
    let mut spec2 = CrashIoBridgeSpec::demo("republish");
    spec2.steps = 15;
    let second = run_crash_io_bridge(&spec2, &dir, &mut db).expect("second run succeeds");

    assert_eq!(first.sample_count, 26);
    assert_eq!(second.sample_count, 16);
    assert_ne!(
        first.artifact("replay_rpl").unwrap().sha256,
        second.artifact("replay_rpl").unwrap().sha256
    );

    // `body_bsn` is unchanged across a step-only rerun, so AssetDb keeps its version at 1,
    // while every simulation-dependent artifact bumps to version 2.
    assert_eq!(
        db.get_by_uri(&second.artifact("body_bsn").unwrap().uri)
            .unwrap()
            .version,
        1
    );
    for role in [
        "replay_rpl",
        "trajectory_csv",
        "gltf_mesh",
        "verification",
        "manifest",
    ] {
        let art = second.artifact(role).unwrap();
        let rec = db.get_by_uri(&art.uri).unwrap();
        assert_eq!(rec.version, 2, "{role} version should be bumped to 2");
        assert_eq!(sha256_hex(&read_bytes(&art.path)), art.sha256);
    }

    // Changing body geometry/mass bumps `body_bsn` to version 2 and downstream artifacts to 3.
    let mut spec3 = CrashIoBridgeSpec::demo("republish");
    let mut lat3 = LatticeBodySpec::demo();
    lat3.node_mass_kg = 14.0;
    spec3.source = CrashBodySource::ProceduralLattice(lat3);
    let third = run_crash_io_bridge(&spec3, &dir, &mut db).expect("third run succeeds");
    assert_eq!(
        db.get_by_uri(&third.artifact("body_bsn").unwrap().uri)
            .unwrap()
            .version,
        2
    );
    for role in [
        "replay_rpl",
        "trajectory_csv",
        "gltf_mesh",
        "verification",
        "manifest",
    ] {
        let art = third.artifact(role).unwrap();
        let rec = db.get_by_uri(&art.uri).unwrap();
        assert_eq!(rec.version, 3, "{role} version should be bumped to 3");
        assert_eq!(sha256_hex(&read_bytes(&art.path)), art.sha256);
    }

    // No staging or backup folders left behind.
    let actual_files = collect_relative_files(&dir);
    let expected_files: BTreeSet<PathBuf> = artifact_file_names("republish")
        .iter()
        .map(|f| PathBuf::from("republish").join(f))
        .collect();
    assert_eq!(actual_files, expected_files);
}

// ------------------------------------------- fail-closed spec validation

#[test]
fn invalid_names_are_rejected_fail_closed() {
    let long_name = "a".repeat(MAX_NAME_LEN + 1);
    let bad_names = [
        "",
        long_name.as_str(),
        "-leading_dash",
        "bad/slash",
        "bad\\backslash",
        "..",
        "has space",
        "has.dot",
        "CON",
        "nul",
        "COM1",
        "lpt9",
    ];
    for name in bad_names {
        let err = validate_name(name).expect_err(&format!("expected {name:?} to fail"));
        assert!(
            matches!(err, CrashIoBridgeError::InvalidName(_)),
            "unexpected error for {name:?}: {err}"
        );
    }

    let dir = scratch_dir("bad_name");
    let mut db = AssetDb::new();
    let err = run_crash_io_bridge(&CrashIoBridgeSpec::demo("../escape"), &dir, &mut db)
        .expect_err("traversal name rejected");
    assert!(matches!(err, CrashIoBridgeError::InvalidName(_)));
    assert!(collect_relative_files(&dir).is_empty());
    assert!(db_snapshot(&db, "../escape").is_empty());
}

#[test]
fn non_finite_and_out_of_range_specs_are_rejected() {
    let dir = scratch_dir("bad_spec");
    let mut db = AssetDb::new();

    let mut cases: Vec<(&str, CrashIoBridgeSpec)> = Vec::new();

    let mut s = CrashIoBridgeSpec::demo("nan_dt");
    s.dt_s = f64::NAN;
    cases.push(("nan_dt", s));

    let mut s = CrashIoBridgeSpec::demo("inf_gravity");
    s.gravity_mps2 = f64::INFINITY;
    cases.push(("inf_gravity", s));

    let mut s = CrashIoBridgeSpec::demo("neg_inf_radius");
    s.beam_radius_m = f64::NEG_INFINITY;
    cases.push(("neg_inf_radius", s));

    let mut s = CrashIoBridgeSpec::demo("too_few_steps");
    s.steps = 1;
    cases.push(("too_few_steps", s));

    let mut s = CrashIoBridgeSpec::demo("too_many_steps");
    s.steps = 500;
    cases.push(("too_many_steps", s));

    let mut s = CrashIoBridgeSpec::demo("zero_substeps");
    s.substeps = 0;
    cases.push(("zero_substeps", s));

    let mut s = CrashIoBridgeSpec::demo("zero_stride");
    s.trajectory_stride = 0;
    cases.push(("zero_stride", s));

    let mut s = CrashIoBridgeSpec::demo("zero_bays");
    let mut lat = LatticeBodySpec::demo();
    lat.bays_x = 0;
    s.source = CrashBodySource::ProceduralLattice(lat);
    cases.push(("zero_bays", s));

    let mut s = CrashIoBridgeSpec::demo("too_many_nodes");
    let mut lat = LatticeBodySpec::demo();
    lat.bays_x = 6;
    lat.bays_y = 6;
    lat.bays_z = 6; // 7^3 = 343 > 256
    s.source = CrashBodySource::ProceduralLattice(lat);
    cases.push(("too_many_nodes", s));

    let mut s = CrashIoBridgeSpec::demo("nan_mass");
    let mut lat = LatticeBodySpec::demo();
    lat.node_mass_kg = f64::NAN;
    s.source = CrashBodySource::ProceduralLattice(lat);
    cases.push(("nan_mass", s));

    let mut s = CrashIoBridgeSpec::demo("break_le_yield");
    let mut lat = LatticeBodySpec::demo();
    lat.yield_strain = Some(0.2);
    lat.break_strain = Some(0.15);
    s.source = CrashBodySource::ProceduralLattice(lat);
    cases.push(("break_le_yield", s));

    let mut s = CrashIoBridgeSpec::demo("barrier_inside_lattice");
    let mut lat = LatticeBodySpec::demo();
    lat.barrier_x_m = Some(0.5); // lattice front is at 2 * 0.5 = 1.0
    s.source = CrashBodySource::ProceduralLattice(lat);
    cases.push(("barrier_inside_lattice", s));

    for (label, spec) in cases {
        let err = run_crash_io_bridge(&spec, &dir, &mut db)
            .expect_err(&format!("expected {label} to fail"));
        assert!(
            matches!(err, CrashIoBridgeError::InvalidSpec(_)),
            "{label}: unexpected error {err}"
        );
    }

    assert!(collect_relative_files(&dir).is_empty());
    assert_eq!(db.asset_count(), 0);
}

#[test]
fn unstable_physics_timestep_is_rejected_without_touching_db() {
    let dir = scratch_dir("unstable_sim");
    let mut db = AssetDb::new();
    let mut spec = CrashIoBridgeSpec::demo("unstable_run");
    let mut lat = LatticeBodySpec::demo();
    lat.stiffness_n_per_m = 4_000_000.0;
    lat.node_mass_kg = 1.0;
    spec.source = CrashBodySource::ProceduralLattice(lat);
    spec.dt_s = 0.05;
    spec.substeps = 1;

    let err = run_crash_io_bridge(&spec, &dir, &mut db).expect_err("unstable dt rejected");
    assert!(
        matches!(err, CrashIoBridgeError::Simulation(_)),
        "expected Simulation error, got {err}"
    );
    assert!(collect_relative_files(&dir).is_empty());
    assert_eq!(db.asset_count(), 0);
}

// ------------------------------------------- fail-closed malformed inputs

#[test]
fn malformed_bsn_and_lsdyna_inputs_are_rejected() {
    let dir = scratch_dir("malformed_inputs");
    let mut db = AssetDb::new();

    // Empty / NUL BSN.
    let err = run_crash_io_bridge(
        &CrashIoBridgeSpec::from_bsn("empty_bsn", "   \n"),
        &dir,
        &mut db,
    )
    .expect_err("empty bsn rejected");
    assert!(matches!(err, CrashIoBridgeError::InvalidSpec(_)));

    let err = run_crash_io_bridge(
        &CrashIoBridgeSpec::from_bsn("nul_bsn", "bsn 1\0"),
        &dir,
        &mut db,
    )
    .expect_err("nul bsn rejected");
    assert!(matches!(err, CrashIoBridgeError::InvalidSpec(_)));

    // Malformed BSN payloads.
    let bad_bsns = [
        "bsn 99\n",
        "not_a_header\n",
        "bsn 1\nmaterial steel stiffness 1000 damping 10\nnode 0 NaN 1 0 mass 5\n",
        "bsn 1\nmaterial steel stiffness 1000 damping 10\nnode 0 0 1 0 mass 5\nnode 1 1 1 0 mass 5\nbeam 0 1 missing_mat\n",
    ];
    for (idx, payload) in bad_bsns.iter().enumerate() {
        let spec = CrashIoBridgeSpec::from_bsn(format!("bad_bsn_{idx}"), *payload);
        let err = run_crash_io_bridge(&spec, &dir, &mut db).expect_err("malformed bsn rejected");
        assert!(
            matches!(err, CrashIoBridgeError::FormatParse(_)),
            "case {idx}: expected FormatParse, got {err}"
        );
    }

    // Malformed LS-DYNA decks: *INCLUDE rejected, missing node ref, empty geometry.
    let bad_decks = [
        "*KEYWORD\n*INCLUDE\n../secret.k\n*END\n",
        "*KEYWORD\n*NODE\n1, 0.0, 1.0, 0.0\n*ELEMENT_BEAM\n1, 1, 1, 999\n*END\n",
        "*KEYWORD\n*NODE\n1, 0.0, 1.0, 0.0\n2, 1.0, 1.0, 0.0\n*END\n",
    ];
    for (idx, payload) in bad_decks.iter().enumerate() {
        let spec = CrashIoBridgeSpec::from_lsdyna(format!("bad_dyna_{idx}"), *payload);
        let err = run_crash_io_bridge(&spec, &dir, &mut db).expect_err("malformed deck rejected");
        assert!(
            matches!(err, CrashIoBridgeError::LsDynaParse(_)),
            "case {idx}: expected LsDynaParse, got {err}"
        );
    }

    assert!(collect_relative_files(&dir).is_empty());
    assert_eq!(db.asset_count(), 0);
}

// ------------------------------- path traversal, rollback & symlink guards

#[test]
fn path_traversal_and_invalid_out_dir_are_rejected() {
    let dir = scratch_dir("bad_out_dir");
    let mut db = AssetDb::new();
    let spec = CrashIoBridgeSpec::demo("path_guard");

    for bad_path in [
        PathBuf::from(""),
        dir.join("sub").join("..").join("escape"),
        PathBuf::from("bad\nnewline"),
    ] {
        let err = run_crash_io_bridge(&spec, &bad_path, &mut db)
            .expect_err(&format!("expected {bad_path:?} to fail"));
        assert!(
            matches!(err, CrashIoBridgeError::InvalidPath(_)),
            "unexpected error for {bad_path:?}: {err}"
        );
    }

    // Existing regular file at out_dir is refused.
    let file_as_dir = dir.join("not_a_dir");
    std::fs::write(&file_as_dir, b"occupied").expect("write regular file");
    let err = run_crash_io_bridge(&spec, &file_as_dir, &mut db).expect_err("file out_dir refused");
    assert!(matches!(err, CrashIoBridgeError::Io { .. }));
    assert_eq!(read_bytes(&file_as_dir), b"occupied");
    assert_eq!(db.asset_count(), 0);
}

#[test]
fn io_failure_on_existing_job_dir_rolls_back_db_and_preserves_prior_files() {
    let dir = scratch_dir("rollback");
    let mut db = AssetDb::new();
    let initial = run_crash_io_bridge(&CrashIoBridgeSpec::demo("atomic_job"), &dir, &mut db)
        .expect("initial run succeeds");
    let before_db = db_snapshot(&db, "atomic_job");
    let before_bsn = read_bytes(&initial.artifact("body_bsn").unwrap().path);

    // Replace the manifest artifact path with a directory to force an atomic refusal.
    let manifest_path = initial.artifact("manifest").unwrap().path.clone();
    std::fs::remove_file(&manifest_path).expect("remove manifest file");
    std::fs::create_dir(&manifest_path).expect("create blocking dir");

    let mut next_spec = CrashIoBridgeSpec::demo("atomic_job");
    next_spec.steps = 12;
    let err = run_crash_io_bridge(&next_spec, &dir, &mut db)
        .expect_err("directory at target file must fail closed");
    assert!(matches!(err, CrashIoBridgeError::Io { .. }));

    // AssetDb must remain completely unchanged (rolled back).
    assert_eq!(db_snapshot(&db, "atomic_job"), before_db);
    // Prior sibling artifact on disk must remain untouched.
    assert_eq!(
        read_bytes(&initial.artifact("body_bsn").unwrap().path),
        before_bsn
    );
}

#[cfg(unix)]
#[test]
fn symlinks_in_out_dir_ancestors_job_dir_or_targets_are_refused() {
    use std::os::unix::fs::symlink;

    let root = scratch_dir("symlinks");
    let real_target = root.join("real_target");
    std::fs::create_dir_all(&real_target).expect("create real_target");

    let mut db = AssetDb::new();
    let spec = CrashIoBridgeSpec::demo("sym_case");

    // 1. out_dir itself is a symlink.
    let link_out = root.join("link_out");
    symlink(&real_target, &link_out).expect("symlink out_dir");
    let err = run_crash_io_bridge(&spec, &link_out, &mut db).expect_err("symlink out_dir refused");
    assert!(matches!(err, CrashIoBridgeError::Io { .. }));
    assert!(collect_relative_files(&real_target).is_empty());
    assert_eq!(db.asset_count(), 0);

    // 2. Non-existent nested child beneath a symlinked ancestor.
    let nested_under_link = link_out.join("child_a").join("child_b");
    let err = run_crash_io_bridge(&spec, &nested_under_link, &mut db)
        .expect_err("symlink ancestor refused");
    assert!(matches!(err, CrashIoBridgeError::Io { .. }));
    assert!(collect_relative_files(&real_target).is_empty());
    assert_eq!(db.asset_count(), 0);

    // 3. job_dir (`out_dir/<name>`) is a symlink.
    let real_out = root.join("real_out");
    std::fs::create_dir_all(&real_out).expect("create real_out");
    let link_job = real_out.join("sym_case");
    symlink(&real_target, &link_job).expect("symlink job_dir");
    let err = run_crash_io_bridge(&spec, &real_out, &mut db).expect_err("symlink job_dir refused");
    assert!(matches!(err, CrashIoBridgeError::Io { .. }));
    assert!(collect_relative_files(&real_target).is_empty());
    assert_eq!(db.asset_count(), 0);

    // 4. An individual target artifact file inside an existing job_dir is a symlink.
    let real_out2 = root.join("real_out2");
    let job_dir = real_out2.join("sym_case");
    std::fs::create_dir_all(&job_dir).expect("create job_dir");
    let victim = root.join("victim.bsn");
    std::fs::write(&victim, b"untouched").expect("write victim");
    let link_file = job_dir.join("sym_case.bsn");
    symlink(&victim, &link_file).expect("symlink target file");
    let err =
        run_crash_io_bridge(&spec, &real_out2, &mut db).expect_err("symlink target file refused");
    assert!(matches!(err, CrashIoBridgeError::Io { .. }));
    assert_eq!(read_bytes(&victim), b"untouched");
    assert_eq!(db.asset_count(), 0);
}
