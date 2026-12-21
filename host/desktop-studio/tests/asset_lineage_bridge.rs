//! Standalone integration tests for the Cross-Studio `AssetDb` Lineage, Integrity &
//! Portable Bundle Bridge (`IW6-H`).

#[path = "../src/asset_lineage_bridge.rs"]
mod asset_lineage_bridge;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use asset_db::{AssetDb, AssetId, AssetKind, ProvenanceRecord, sha256_hex};
use asset_lineage_bridge::{
    AssetLineageError, BUNDLE_ARTIFACTS_DIR, BUNDLE_MANIFEST_FILE, BUNDLE_PAYLOADS_DIR,
    BUNDLE_STORE_DIR, BundleExportSpec, DEFAULT_ARTIFACT_PATH_META_KEY, LINEAGE_REPORT_SCHEMA,
    PORTABLE_BUNDLE_SCHEMA, STUDIO_META_KEY, build_lineage_report, classify_studio,
    export_portable_bundle, validate_relative_path, verify_and_import_bundle,
};
use foundation::json::{JsonValue, parse_json, to_json_canonical};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let base = fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = base.join(format!(
            "forge-iw6h-{tag}-{}-{nanos}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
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

fn write_file(root: &Path, rel: &str, bytes: &[u8]) -> PathBuf {
    let full = root.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    fs::write(&full, bytes).expect("write fixture file");
    full
}

fn resign_manifest(manifest_path: &Path, mutate: impl FnOnce(&mut BTreeMap<String, JsonValue>)) {
    let text = fs::read_to_string(manifest_path).expect("read manifest");
    let mut obj = parse_json(&text)
        .expect("parse manifest json")
        .as_object()
        .expect("manifest root object")
        .clone();
    obj.remove("manifest_sha256");
    mutate(&mut obj);
    let canonical = to_json_canonical(&JsonValue::Object(obj.clone())).expect("canonical json");
    let digest = sha256_hex(canonical.as_bytes());
    obj.insert("manifest_sha256".to_owned(), JsonValue::String(digest));
    let out = to_json_canonical(&JsonValue::Object(obj)).expect("serialize resigned manifest");
    fs::write(manifest_path, out).expect("write resigned manifest");
}

fn meta_with(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|&(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}

struct MultiStudioFixture {
    db: AssetDb,
    cad_id: AssetId,
    eda_id: AssetId,
    gis_id: AssetId,
    tex_id: AssetId,
    audio_id: AssetId,
    sim_id: AssetId,
    dcc_id: AssetId,
    game_id: AssetId,
}

fn build_multi_studio_fixture(source_root: Option<&Path>) -> MultiStudioFixture {
    let mut db = AssetDb::new();

    if let Some(root) = source_root {
        write_file(root, "cad/chassis.brep", b"BREP-CHASSIS-V1");
        write_file(root, "eda/controller.pcb", b"PCB-CTRL-V1");
        write_file(root, "gis/track_dem.bin", b"DEM-ELEVATION-DATA-V1");
        write_file(root, "textures/albedo.raw", b"RGBA-ALBEDO-PIXELS-V1");
        write_file(root, "audio/engine.wav", b"RIFF-ENGINE-LOOP-V1");
    }

    let cad_id = db.upsert(
        "cad://assembly/chassis.brep",
        AssetKind::BrepPart,
        b"cad-chassis-payload".to_vec(),
        meta_with(&[
            (DEFAULT_ARTIFACT_PATH_META_KEY, "cad/chassis.brep"),
            ("format", "brep"),
        ]),
    );
    let eda_id = db.upsert(
        "eda://board/controller.pcb",
        AssetKind::Generic,
        b"eda-controller-payload".to_vec(),
        meta_with(&[
            (DEFAULT_ARTIFACT_PATH_META_KEY, "eda/controller.pcb"),
            ("format", "kicad-sexp"),
        ]),
    );
    let gis_id = db.upsert(
        "gis://terrain/track.dem",
        AssetKind::Generic,
        b"gis-terrain-payload".to_vec(),
        meta_with(&[(DEFAULT_ARTIFACT_PATH_META_KEY, "gis/track_dem.bin")]),
    );
    let tex_id = db.upsert(
        "textures://hero/painted_albedo.raw",
        AssetKind::Texture,
        b"tex-albedo-payload".to_vec(),
        meta_with(&[(DEFAULT_ARTIFACT_PATH_META_KEY, "textures/albedo.raw")]),
    );
    let audio_id = db.upsert(
        "daw://stems/engine_loop.wav",
        AssetKind::Audio,
        b"daw-engine-payload".to_vec(),
        meta_with(&[(DEFAULT_ARTIFACT_PATH_META_KEY, "audio/engine.wav")]),
    );
    let sim_id = db.upsert(
        "sim://fem/chassis_stress.field",
        AssetKind::Generic,
        b"sim-stress-payload".to_vec(),
        meta_with(&[("solver", "fem-v1")]),
    );
    let dcc_id = db.upsert(
        "dcc://lookdev/hero_vehicle.scene",
        AssetKind::Scene,
        b"dcc-vehicle-payload".to_vec(),
        meta_with(&[(STUDIO_META_KEY, "LookDev")]),
    );
    let game_id = db.upsert(
        "game://levels/circuit_01.lvl",
        AssetKind::Scene,
        b"game-level-payload".to_vec(),
        meta_with(&[("label", "Circuit \"Alpha\" \\ 1")]),
    );

    // Build cross-studio diamond DAG:
    //   cad -> sim -> dcc -> game
    //   eda -> sim
    //   tex -> dcc
    //   gis -> game
    //   audio -> game
    db.add_dependency(sim_id, cad_id).unwrap();
    db.add_dependency(sim_id, eda_id).unwrap();
    db.add_dependency(dcc_id, sim_id).unwrap();
    db.add_dependency(dcc_id, tex_id).unwrap();
    db.add_dependency(game_id, dcc_id).unwrap();
    db.add_dependency(game_id, gis_id).unwrap();
    db.add_dependency(game_id, audio_id).unwrap();

    let cad_sha = sha256_hex(b"cad-chassis-payload");
    let eda_sha = sha256_hex(b"eda-controller-payload");
    let prov = ProvenanceRecord::new(
        "sim-studio",
        "0.2.0",
        "fem/static-stress",
        vec![eda_sha, cad_sha],
        meta_with(&[("mesh_order", "2")]),
    );
    db.set_provenance(sim_id, prov).unwrap();

    MultiStudioFixture {
        db,
        cad_id,
        eda_id,
        gis_id,
        tex_id,
        audio_id,
        sim_id,
        dcc_id,
        game_id,
    }
}

#[test]
fn empty_db_lineage_report_and_exports() {
    let db = AssetDb::new();
    let report = build_lineage_report(&db, None).expect("empty lineage report");
    assert_eq!(report.schema, LINEAGE_REPORT_SCHEMA);
    assert_eq!(report.asset_count, 0);
    assert_eq!(report.edge_count, 0);
    assert!(report.topological_order.is_empty());
    assert!(report.roots.is_empty());
    assert!(report.leaves.is_empty());
    assert!(!report.has_cycle);
    assert!(report.cycle_nodes.is_empty());
    assert!(report.store_audit.is_none());
    assert_eq!(report.graph_sha256.len(), 64);

    let canonical = report.to_canonical_json().expect("canonical json");
    let pretty = report.to_pretty_json().expect("pretty json");
    assert_eq!(parse_json(&canonical).unwrap(), parse_json(&pretty).unwrap());

    let dot = report.to_dot();
    assert!(dot.starts_with("digraph broadsword_asset_lineage {"));
    assert!(dot.trim_end().ends_with('}'));

    // Also verify classify_studio fallback on non-URI assets.
    let mut fallback_db = AssetDb::new();
    let id = fallback_db.upsert("plain_mesh_name", AssetKind::Mesh, vec![1, 2, 3], BTreeMap::new());
    let rec = fallback_db.get(id).unwrap();
    assert_eq!(classify_studio(rec), "model");
}

#[test]
fn multi_studio_dag_lineage_dot_and_json_export() {
    let fixture = build_multi_studio_fixture(None);
    let report = build_lineage_report(&fixture.db, None).expect("lineage report");
    let report_again = build_lineage_report(&fixture.db, None).expect("repeat lineage report");

    assert_eq!(report, report_again, "lineage report must be deterministic");
    assert_eq!(report.asset_count, 8);
    assert_eq!(report.edge_count, 7);
    assert!(!report.has_cycle);
    assert!(report.cycle_nodes.is_empty());

    let expected_roots: BTreeSet<AssetId> = [
        fixture.cad_id,
        fixture.eda_id,
        fixture.gis_id,
        fixture.tex_id,
        fixture.audio_id,
    ]
    .into_iter()
    .collect();
    let actual_roots: BTreeSet<AssetId> = report.roots.iter().copied().collect();
    assert_eq!(actual_roots, expected_roots);
    assert_eq!(report.leaves, vec![fixture.game_id]);

    // Check topological order: every dependency appears strictly before its dependent.
    let pos: BTreeMap<AssetId, usize> = report
        .topological_order
        .iter()
        .enumerate()
        .map(|(i, &id)| (id, i))
        .collect();
    assert_eq!(pos.len(), 8);
    for edge in &report.edges {
        assert!(
            pos[&edge.to_id] < pos[&edge.from_id],
            "dependency {:?} must precede dependent {:?}",
            edge.to_id,
            edge.from_id
        );
    }

    // Check depths along longest path: cad/eda/tex/gis/audio = 0, sim = 1, dcc = 2, game = 3.
    let node_by_id: BTreeMap<AssetId, _> = report.nodes.iter().map(|n| (n.id, n)).collect();
    assert_eq!(node_by_id[&fixture.cad_id].topo_depth, Some(0));
    assert_eq!(node_by_id[&fixture.sim_id].topo_depth, Some(1));
    assert_eq!(node_by_id[&fixture.dcc_id].topo_depth, Some(2));
    assert_eq!(node_by_id[&fixture.game_id].topo_depth, Some(3));
    assert_eq!(node_by_id[&fixture.dcc_id].studio, "lookdev");
    assert!(node_by_id[&fixture.sim_id].provenance.is_some());

    // Studio counts reflect cross-studio ownership + explicit metadata override.
    assert_eq!(report.studio_counts.get("cad"), Some(&1));
    assert_eq!(report.studio_counts.get("eda"), Some(&1));
    assert_eq!(report.studio_counts.get("gis"), Some(&1));
    assert_eq!(report.studio_counts.get("image"), Some(&1));
    assert_eq!(report.studio_counts.get("audio"), Some(&1));
    assert_eq!(report.studio_counts.get("sim"), Some(&1));
    assert_eq!(report.studio_counts.get("lookdev"), Some(&1));
    assert_eq!(report.studio_counts.get("game"), Some(&1));

    // Canonical & pretty JSON match identically after parsing.
    let canonical = report.to_canonical_json().expect("canonical json");
    let canonical_again = report_again.to_canonical_json().expect("repeat canonical");
    assert_eq!(canonical, canonical_again);
    let pretty = report.to_pretty_json().expect("pretty json");
    let json = parse_json(&canonical).expect("valid canonical JSON");
    assert_eq!(json, parse_json(&pretty).expect("valid pretty JSON"));
    assert_eq!(json.get("asset_count").and_then(JsonValue::as_u64), Some(8));
    assert_eq!(json.get("edge_count").and_then(JsonValue::as_u64), Some(7));
    assert_eq!(json.get("has_cycle").and_then(JsonValue::as_bool), Some(false));

    // Graphviz DOT contains studio clusters and dataflow edges (`dep -> dependent`).
    let dot = report.to_dot();
    for cluster in [
        "cluster_cad",
        "cluster_eda",
        "cluster_gis",
        "cluster_image",
        "cluster_audio",
        "cluster_sim",
        "cluster_lookdev",
        "cluster_game",
    ] {
        assert!(dot.contains(cluster), "DOT missing {cluster}:\n{dot}");
    }
    assert!(dot.contains(&format!(
        "n{} -> n{} [label=\"feeds\"];",
        fixture.cad_id.0, fixture.sim_id.0
    )));
    assert!(dot.contains(&format!(
        "n{} -> n{} [label=\"feeds\"];",
        fixture.dcc_id.0, fixture.game_id.0
    )));
}

#[test]
fn lineage_report_integrates_store_audit_clean_and_corrupt() {
    let dir = TempDir::new("store-audit");
    let fixture = build_multi_studio_fixture(None);
    let store_dir = dir.path().join("store");
    fixture.db.save_to_dir(&store_dir).expect("save store");

    let clean_report =
        build_lineage_report(&fixture.db, Some(&store_dir)).expect("report with clean store");
    let audit = clean_report.store_audit.as_ref().expect("store audit present");
    assert!(audit.is_clean);
    assert!(audit.manifest_valid);
    assert_eq!(audit.asset_count, 8);
    assert!(audit.corrupt_blobs.is_empty());
    assert!(audit.missing_blobs.is_empty());
    let json = clean_report.to_canonical_json().unwrap();
    assert!(json.contains("\"is_clean\":true"));

    // Corrupt one blob in blobs/ and verify report detects it.
    let cad_sha = sha256_hex(b"cad-chassis-payload");
    let blob_path = store_dir.join("blobs").join(&cad_sha);
    let mut bytes = fs::read(&blob_path).expect("read blob");
    bytes[0] ^= 0xff;
    fs::write(&blob_path, &bytes).expect("corrupt blob");

    let corrupt_report =
        build_lineage_report(&fixture.db, Some(&store_dir)).expect("report with corrupt store");
    let corrupt_audit = corrupt_report.store_audit.as_ref().expect("audit present");
    assert!(!corrupt_audit.is_clean);
    assert_eq!(corrupt_audit.corrupt_blobs, vec![cad_sha.clone()]);

    // Delete the blob and verify missing_blobs catches it.
    fs::remove_file(&blob_path).expect("delete blob");
    let missing_report =
        build_lineage_report(&fixture.db, Some(&store_dir)).expect("report with missing store");
    let missing_audit = missing_report.store_audit.as_ref().expect("audit present");
    assert!(!missing_audit.is_clean);
    assert_eq!(missing_audit.missing_blobs, vec![cad_sha]);

    // Missing store directory fails loudly with AssetDb error.
    let err = build_lineage_report(&fixture.db, Some(&dir.path().join("does-not-exist")))
        .expect_err("missing store dir must fail");
    assert!(matches!(err, AssetLineageError::AssetDb(_)));
}

#[test]
fn portable_bundle_round_trip_with_dedup_and_artifacts() {
    let dir = TempDir::new("roundtrip");
    let src_root = dir.path().join("src_root");
    let bundle_dir = dir.path().join("bundle");
    let dst_root = dir.path().join("dst_root");
    fs::create_dir_all(&src_root).unwrap();

    let mut fixture = build_multi_studio_fixture(Some(&src_root));
    // Add a second asset sharing identical payload bytes to test payload deduplication.
    let dup_id = fixture.db.upsert(
        "cad://assembly/chassis_backup.brep",
        AssetKind::BrepPart,
        b"cad-chassis-payload".to_vec(),
        meta_with(&[(DEFAULT_ARTIFACT_PATH_META_KEY, "cad/chassis.brep")]),
    );
    fixture.db.add_dependency(dup_id, fixture.cad_id).unwrap();
    write_file(&src_root, "notes/release_readme.txt", b"IW6-H bundle readme\n");

    let spec = BundleExportSpec {
        bundle_id: "cross-studio-demo.v1".to_owned(),
        description: Some("Multi-studio portable export test".to_owned()),
        extra_artifacts: vec!["notes/release_readme.txt".to_owned()],
        ..BundleExportSpec::default()
    };

    let manifest = export_portable_bundle(&fixture.db, &src_root, &bundle_dir, &spec)
        .expect("export bundle");
    assert_eq!(manifest.schema, PORTABLE_BUNDLE_SCHEMA);
    assert_eq!(manifest.bundle_id, "cross-studio-demo.v1");
    assert!(manifest.has_store_snapshot);
    assert_eq!(manifest.assets.len(), 9);
    assert_eq!(manifest.dependencies.len(), 8);
    assert_eq!(manifest.artifacts.len(), 6);
    assert_eq!(manifest.manifest_sha256.len(), 64);

    // Payload deduplication: 9 assets, 8 unique payloads on disk.
    let payload_files: Vec<_> = fs::read_dir(bundle_dir.join(BUNDLE_PAYLOADS_DIR))
        .unwrap()
        .collect();
    assert_eq!(payload_files.len(), 8);

    // Import manifest canonical/pretty serialization round-trip check.
    assert_eq!(
        parse_json(&manifest.to_canonical_json().unwrap()).unwrap(),
        parse_json(&manifest.to_pretty_json().unwrap()).unwrap()
    );

    let mut dst_db = AssetDb::new();
    let import_report = verify_and_import_bundle(&bundle_dir, &dst_root, &mut dst_db)
        .expect("verify and import bundle");
    assert_eq!(import_report.bundle_id, manifest.bundle_id);
    assert_eq!(import_report.manifest_sha256, manifest.manifest_sha256);
    assert_eq!(import_report.imported_asset_count, 9);
    assert_eq!(import_report.imported_edge_count, 8);
    assert_eq!(import_report.imported_artifact_count, 6);
    assert!(import_report.bytes_copied > 0);
    assert!(import_report.store_audit.as_ref().unwrap().is_clean);
    assert_eq!(import_report.id_map.len(), 9);

    // Verify all assets, metadata, provenance, and dependencies exist in destination DB.
    assert_eq!(dst_db.asset_count(), 9);
    let sim_dst = dst_db.get_by_uri("sim://fem/chassis_stress.field").unwrap();
    assert_eq!(sim_dst.payload.as_slice(), b"sim-stress-payload");
    assert!(dst_db.provenance(sim_dst.id).is_some());
    assert_eq!(dst_db.dependencies(sim_dst.id).len(), 2);

    // Verify every artifact was copied bit-identically into dst_root.
    for rel in [
        "cad/chassis.brep",
        "eda/controller.pcb",
        "gis/track_dem.bin",
        "textures/albedo.raw",
        "audio/engine.wav",
        "notes/release_readme.txt",
    ] {
        assert_eq!(
            fs::read(dst_root.join(rel)).expect("imported artifact"),
            fs::read(src_root.join(rel)).expect("source artifact"),
            "artifact mismatch for {rel}"
        );
    }

    // Importing into a non-empty DB remaps IDs cleanly without disturbing unrelated assets.
    let mut existing_db = AssetDb::new();
    let existing_id = existing_db.upsert(
        "dev://preexisting/config.json",
        AssetKind::Script,
        b"{}".to_vec(),
        BTreeMap::new(),
    );
    let dst_root2 = dir.path().join("dst_root2");
    let report2 = verify_and_import_bundle(&bundle_dir, &dst_root2, &mut existing_db)
        .expect("import into non-empty db");
    assert_eq!(existing_db.asset_count(), 10);
    assert_eq!(
        existing_db.get(existing_id).unwrap().uri,
        "dev://preexisting/config.json"
    );
    assert!(report2.id_map.values().all(|&id| id != existing_id));
}

#[test]
fn subset_export_includes_transitive_dependencies() {
    let dir = TempDir::new("subset");
    let src_root = dir.path().join("src_root");
    let bundle_dir = dir.path().join("bundle");
    let dst_root = dir.path().join("dst_root");
    fs::create_dir_all(&src_root).unwrap();

    let fixture = build_multi_studio_fixture(Some(&src_root));
    // Export only `sim` + its transitive dependencies (`cad`, `eda`).
    let spec = BundleExportSpec {
        bundle_id: "sim-subgraph".to_owned(),
        root_asset_ids: Some(vec![fixture.sim_id]),
        include_transitive_dependencies: true,
        ..BundleExportSpec::default()
    };
    let manifest = export_portable_bundle(&fixture.db, &src_root, &bundle_dir, &spec)
        .expect("export subset");
    assert_eq!(manifest.assets.len(), 3);
    assert_eq!(manifest.dependencies.len(), 2);
    assert_eq!(manifest.artifacts.len(), 2);

    let mut dst_db = AssetDb::new();
    let report = verify_and_import_bundle(&bundle_dir, &dst_root, &mut dst_db)
        .expect("import subset");
    assert_eq!(report.imported_asset_count, 3);
    assert!(dst_db.get_by_uri("cad://assembly/chassis.brep").is_some());
    assert!(dst_db.get_by_uri("eda://board/controller.pcb").is_some());
    assert!(dst_db.get_by_uri("sim://fem/chassis_stress.field").is_some());
    assert!(dst_db.get_by_uri("game://levels/circuit_01.lvl").is_none());
    assert!(dst_root.join("cad/chassis.brep").is_file());
    assert!(!dst_root.join("audio/engine.wav").exists());
}

#[test]
fn tampered_payload_artifact_manifest_and_store_fail_closed() {
    let dir = TempDir::new("tamper");
    let src_root = dir.path().join("src_root");
    fs::create_dir_all(&src_root).unwrap();
    let fixture = build_multi_studio_fixture(Some(&src_root));

    let make_clean_bundle = |name: &str| {
        let bdir = dir.path().join(name);
        let spec = BundleExportSpec {
            bundle_id: name.to_owned(),
            ..BundleExportSpec::default()
        };
        export_portable_bundle(&fixture.db, &src_root, &bdir, &spec).expect("export clean bundle");
        bdir
    };

    let make_sentinel_db = || {
        let mut db = AssetDb::new();
        db.upsert("core://sentinel", AssetKind::Generic, b"keep-me".to_vec(), BTreeMap::new());
        db
    };

    // 1. Tampered payload blob (same length, flipped byte).
    {
        let bdir = make_clean_bundle("tamper-payload");
        let sha = sha256_hex(b"cad-chassis-payload");
        let p = bdir.join(BUNDLE_PAYLOADS_DIR).join(sha);
        let mut bytes = fs::read(&p).unwrap();
        bytes[0] ^= 0x01;
        fs::write(&p, bytes).unwrap();

        let mut db = make_sentinel_db();
        let before = db.asset_count();
        let dst = dir.path().join("dst-payload");
        let err = verify_and_import_bundle(&bdir, &dst, &mut db).unwrap_err();
        assert!(matches!(err, AssetLineageError::HashMismatch { .. }), "got {err:?}");
        assert_eq!(db.asset_count(), before);
        assert!(!dst.exists());
    }

    // 2. Truncated payload blob (length mismatch).
    {
        let bdir = make_clean_bundle("truncate-payload");
        let sha = sha256_hex(b"eda-controller-payload");
        let p = bdir.join(BUNDLE_PAYLOADS_DIR).join(sha);
        fs::write(&p, b"short").unwrap();

        let mut db = make_sentinel_db();
        let dst = dir.path().join("dst-trunc");
        let err = verify_and_import_bundle(&bdir, &dst, &mut db).unwrap_err();
        assert!(matches!(err, AssetLineageError::LengthMismatch { .. }), "got {err:?}");
        assert_eq!(db.asset_count(), 1);
        assert!(!dst.exists());
    }

    // 3. Missing payload blob.
    {
        let bdir = make_clean_bundle("missing-payload");
        let sha = sha256_hex(b"daw-engine-payload");
        fs::remove_file(bdir.join(BUNDLE_PAYLOADS_DIR).join(sha)).unwrap();

        let mut db = make_sentinel_db();
        let dst = dir.path().join("dst-missing");
        let err = verify_and_import_bundle(&bdir, &dst, &mut db).unwrap_err();
        assert!(matches!(err, AssetLineageError::MissingPayload { .. }), "got {err:?}");
        assert_eq!(db.asset_count(), 1);
        assert!(!dst.exists());
    }

    // 4. Tampered artifact file.
    {
        let bdir = make_clean_bundle("tamper-artifact");
        let art = bdir.join(BUNDLE_ARTIFACTS_DIR).join("textures/albedo.raw");
        let mut bytes = fs::read(&art).unwrap();
        bytes[0] ^= 0x55;
        fs::write(&art, bytes).unwrap();

        let mut db = make_sentinel_db();
        let dst = dir.path().join("dst-art");
        let err = verify_and_import_bundle(&bdir, &dst, &mut db).unwrap_err();
        assert!(matches!(err, AssetLineageError::HashMismatch { .. }), "got {err:?}");
        assert_eq!(db.asset_count(), 1);
        assert!(!dst.exists());
    }

    // 5. Tampered bundle_manifest.json without updating manifest_sha256.
    {
        let bdir = make_clean_bundle("tamper-manifest");
        let mpath = bdir.join(BUNDLE_MANIFEST_FILE);
        let text = fs::read_to_string(&mpath).unwrap().replace("tamper-manifest", "hijacked-bundle");
        fs::write(&mpath, text).unwrap();

        let mut db = make_sentinel_db();
        let dst = dir.path().join("dst-manifest");
        let err = verify_and_import_bundle(&bdir, &dst, &mut db).unwrap_err();
        assert!(matches!(err, AssetLineageError::HashMismatch { .. }), "got {err:?}");
        assert_eq!(db.asset_count(), 1);
        assert!(!dst.exists());
    }

    // 6. Re-signed manifest with cyclic dependency graph.
    {
        let bdir = make_clean_bundle("cyclic-manifest");
        resign_manifest(&bdir.join(BUNDLE_MANIFEST_FILE), |obj| {
            let mut cycle_edge = BTreeMap::new();
            cycle_edge.insert("from_id".to_owned(), JsonValue::Int(fixture.cad_id.0 as i64));
            cycle_edge.insert("to_id".to_owned(), JsonValue::Int(fixture.game_id.0 as i64));
            if let Some(JsonValue::Array(deps)) = obj.get_mut("dependencies") {
                deps.push(JsonValue::Object(cycle_edge));
            }
        });

        let mut db = make_sentinel_db();
        let dst = dir.path().join("dst-cycle");
        let err = verify_and_import_bundle(&bdir, &dst, &mut db).unwrap_err();
        assert!(matches!(err, AssetLineageError::CycleDetected { .. }), "got {err:?}");
        assert_eq!(db.asset_count(), 1);
        assert!(!dst.exists());
    }

    // 7. Tampered embedded store snapshot blob.
    {
        let bdir = make_clean_bundle("tamper-store");
        let sha = sha256_hex(b"gis-terrain-payload");
        let store_blob = bdir.join(BUNDLE_STORE_DIR).join("blobs").join(sha);
        let mut bytes = fs::read(&store_blob).unwrap();
        bytes[0] ^= 0xff;
        fs::write(&store_blob, bytes).unwrap();

        let mut db = make_sentinel_db();
        let dst = dir.path().join("dst-store");
        let err = verify_and_import_bundle(&bdir, &dst, &mut db).unwrap_err();
        assert!(matches!(err, AssetLineageError::StoreAuditFailed(_)), "got {err:?}");
        assert_eq!(db.asset_count(), 1);
        assert!(!dst.exists());
    }
}

#[test]
fn path_traversal_and_unsafe_paths_are_strictly_rejected() {
    let bad_paths = [
        "",
        ".",
        "..",
        "../secret.txt",
        "sub/../../secret.txt",
        "./local.txt",
        "/etc/passwd",
        "C:/Windows/System32/cmd.exe",
        "C:evil.txt",
        "sub\\..\\evil.txt",
        "a//b.txt",
        "trailing/",
        "bad\0name.txt",
        "bad\nname.txt",
        "bad\rname.txt",
    ];
    for bad in bad_paths {
        let err = validate_relative_path(bad).expect_err(&format!("must reject {bad:?}"));
        assert!(
            matches!(err, AssetLineageError::InvalidPath { .. }),
            "expected InvalidPath for {bad:?}, got {err:?}"
        );
    }

    // Reject path traversal during export via metadata artifact_path.
    let dir = TempDir::new("traversal");
    let src_root = dir.path().join("src_root");
    fs::create_dir_all(&src_root).unwrap();
    let mut bad_db = AssetDb::new();
    bad_db.upsert(
        "cad://evil/part",
        AssetKind::BrepPart,
        b"payload".to_vec(),
        meta_with(&[(DEFAULT_ARTIFACT_PATH_META_KEY, "../../etc/passwd")]),
    );
    let err = export_portable_bundle(
        &bad_db,
        &src_root,
        &dir.path().join("bad-bundle"),
        &BundleExportSpec::default(),
    )
    .unwrap_err();
    assert!(matches!(err, AssetLineageError::InvalidPath { .. }), "got {err:?}");

    // Reject path traversal inside a re-signed malicious bundle manifest on import.
    let good_fixture = build_multi_studio_fixture(Some(&src_root));
    let bundle_dir = dir.path().join("good-then-evil");
    export_portable_bundle(
        &good_fixture.db,
        &src_root,
        &bundle_dir,
        &BundleExportSpec::default(),
    )
    .expect("export baseline");
    resign_manifest(&bundle_dir.join(BUNDLE_MANIFEST_FILE), |obj| {
        if let Some(JsonValue::Array(arts)) = obj.get_mut("artifacts")
            && let Some(JsonValue::Object(first)) = arts.first_mut()
        {
            first.insert(
                "relative_path".to_owned(),
                JsonValue::String("../escape.bin".to_owned()),
            );
            first.insert(
                "bundle_rel_path".to_owned(),
                JsonValue::String("artifacts/../escape.bin".to_owned()),
            );
        }
    });

    let mut dst_db = AssetDb::new();
    let err = verify_and_import_bundle(&bundle_dir, &dir.path().join("dst"), &mut dst_db)
        .unwrap_err();
    assert!(
        matches!(
            err,
            AssetLineageError::InvalidPath { .. } | AssetLineageError::ManifestCorrupt(_)
        ),
        "got {err:?}"
    );
    assert_eq!(dst_db.asset_count(), 0);
}

#[cfg(unix)]
#[test]
fn symlink_escapes_are_rejected_on_export_and_import() {
    use std::os::unix::fs::symlink;

    let dir = TempDir::new("symlinks");
    let src_root = dir.path().join("src_root");
    let outside = dir.path().join("outside_secret.txt");
    fs::create_dir_all(&src_root).unwrap();
    fs::write(&outside, b"TOP-SECRET").unwrap();

    // 1. Export rejects a symlink artifact escaping source_root.
    symlink(&outside, src_root.join("escape.txt")).expect("create symlink");
    let mut db = AssetDb::new();
    db.upsert(
        "dev://leak/file",
        AssetKind::Generic,
        b"ok".to_vec(),
        meta_with(&[(DEFAULT_ARTIFACT_PATH_META_KEY, "escape.txt")]),
    );
    let err = export_portable_bundle(
        &db,
        &src_root,
        &dir.path().join("bundle-out"),
        &BundleExportSpec::default(),
    )
    .unwrap_err();
    assert!(matches!(err, AssetLineageError::SymlinkRejected { .. }), "got {err:?}");

    // 2. Import rejects a symlink inside bundle_dir/artifacts.
    let src_clean = dir.path().join("src_clean");
    fs::create_dir_all(&src_clean).unwrap();
    let fixture = build_multi_studio_fixture(Some(&src_clean));
    let bundle_dir = dir.path().join("bundle-clean");
    export_portable_bundle(
        &fixture.db,
        &src_clean,
        &bundle_dir,
        &BundleExportSpec::default(),
    )
    .unwrap();

    let bundle_art = bundle_dir.join(BUNDLE_ARTIFACTS_DIR).join("audio/engine.wav");
    fs::remove_file(&bundle_art).unwrap();
    symlink(&outside, &bundle_art).unwrap();

    let mut dst_db = AssetDb::new();
    let dst_root = dir.path().join("dst-sym");
    let err = verify_and_import_bundle(&bundle_dir, &dst_root, &mut dst_db).unwrap_err();
    assert!(matches!(err, AssetLineageError::SymlinkRejected { .. }), "got {err:?}");
    assert_eq!(dst_db.asset_count(), 0);
    assert!(!dst_root.exists());

    // 3. Import rejects a pre-placed symlink at dest_root escaping root.
    let bundle_dir2 = dir.path().join("bundle-clean-2");
    export_portable_bundle(
        &fixture.db,
        &src_clean,
        &bundle_dir2,
        &BundleExportSpec::default(),
    )
    .unwrap();
    let dst_root2 = dir.path().join("dst-preplaced-sym");
    fs::create_dir_all(dst_root2.join("audio")).unwrap();
    symlink(&outside, dst_root2.join("audio/engine.wav")).unwrap();

    let err = verify_and_import_bundle(&bundle_dir2, &dst_root2, &mut dst_db).unwrap_err();
    assert!(matches!(err, AssetLineageError::SymlinkRejected { .. }), "got {err:?}");
    assert_eq!(dst_db.asset_count(), 0);
    assert_eq!(fs::read(&outside).unwrap(), b"TOP-SECRET");

    // 4. Import rejects a symlinked bundle_dir itself.
    let sym_bundle_dir = dir.path().join("sym-bundle");
    symlink(&bundle_dir2, &sym_bundle_dir).unwrap();
    let err = verify_and_import_bundle(&sym_bundle_dir, &dir.path().join("dst-3"), &mut dst_db)
        .unwrap_err();
    assert!(matches!(err, AssetLineageError::SymlinkRejected { .. }), "got {err:?}");
    assert_eq!(dst_db.asset_count(), 0);
}

#[test]
fn export_rejects_invalid_specs_and_missing_artifacts() {
    let dir = TempDir::new("invalid-spec");
    let src_root = dir.path().join("src_root");
    fs::create_dir_all(&src_root).unwrap();
    let db = AssetDb::new();

    let bad_id = BundleExportSpec {
        bundle_id: "../bad/id".to_owned(),
        ..BundleExportSpec::default()
    };
    assert!(matches!(
        export_portable_bundle(&db, &src_root, &dir.path().join("b1"), &bad_id),
        Err(AssetLineageError::InvalidInput(_))
    ));

    let no_payloads = BundleExportSpec {
        include_payloads: false,
        ..BundleExportSpec::default()
    };
    assert!(matches!(
        export_portable_bundle(&db, &src_root, &dir.path().join("b2"), &no_payloads),
        Err(AssetLineageError::InvalidInput(_))
    ));

    let missing_root = BundleExportSpec {
        root_asset_ids: Some(vec![AssetId(999)]),
        ..BundleExportSpec::default()
    };
    assert!(matches!(
        export_portable_bundle(&db, &src_root, &dir.path().join("b3"), &missing_root),
        Err(AssetLineageError::MissingAsset(AssetId(999)))
    ));

    let missing_art = BundleExportSpec {
        extra_artifacts: vec!["missing/file.bin".to_owned()],
        ..BundleExportSpec::default()
    };
    assert!(matches!(
        export_portable_bundle(&db, &src_root, &dir.path().join("b4"), &missing_art),
        Err(AssetLineageError::MissingArtifact { .. })
    ));
}
