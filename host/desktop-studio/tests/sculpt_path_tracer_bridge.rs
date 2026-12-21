//! Integration tests for `sculpt_path_tracer_bridge` (`IW8-F`).

#[path = "../src/sculpt_path_tracer_bridge.rs"]
mod sculpt_path_tracer_bridge;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use asset_db::{AssetDb, AssetKind, sha256_hex};
use foundation::json::{JsonValue, parse_json};
use mediaio::limits::DecodeLimits;
use mediaio::png::decode_png;
use sculpt_path_tracer_bridge::{
    BridgeToneMap, COORD_ABS_MAX, MAX_BOUNCES, MAX_CONTRAST, MAX_DAB_RADIUS, MAX_DAB_STRENGTH,
    MAX_DISTANCE_SCALE, MAX_ELEVATION_DEG, MAX_EXPOSURE, MAX_FOV_DEG, MAX_FRAME_DIM, MAX_GUTTER_PX,
    MAX_HAIR_STRANDS, MAX_NAME_LEN, MAX_SCULPT_DABS, MAX_SMOOTH_ITERATIONS, MAX_SPP,
    MAX_SUBDIV_LEVELS, MAX_TRIANGLE_BUDGET, MAX_TURNTABLE_ANGLES, MIN_DAB_RADIUS,
    MIN_DISTANCE_SCALE, MIN_ELEVATION_DEG, MIN_FOV_DEG, MIN_FRAME_DIM, MIN_TRIANGLE_BUDGET,
    SCULPT_PT_SCHEMA, SculptDabSpec, SculptPathTracerError, SculptPathTracerSpec,
    TURNTABLE_METADATA_SCHEMA, bridge_uri_prefix, run_sculpt_path_tracer_bridge,
};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "forge_iw8f_{label}_{}_{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn json_obj<'a>(v: &'a JsonValue, ctx: &str) -> &'a BTreeMap<String, JsonValue> {
    match v {
        JsonValue::Object(m) => m,
        other => panic!("expected JSON object at {ctx}, got {other:?}"),
    }
}

fn json_str<'a>(m: &'a BTreeMap<String, JsonValue>, key: &str) -> &'a str {
    match m.get(key) {
        Some(JsonValue::String(s)) => s.as_str(),
        other => panic!("expected JSON string for '{key}', got {other:?}"),
    }
}

fn json_int(m: &BTreeMap<String, JsonValue>, key: &str) -> i64 {
    match m.get(key) {
        Some(JsonValue::Int(i)) => *i,
        other => panic!("expected JSON int for '{key}', got {other:?}"),
    }
}

fn seed_sentinel(db: &mut AssetDb) -> (String, String) {
    let uri = "test://sentinel/unchanged.bin".to_owned();
    let payload = b"sentinel-payload-iw8f".to_vec();
    let digest = sha256_hex(&payload);
    db.upsert(uri.clone(), AssetKind::Generic, payload, BTreeMap::new());
    (uri, digest)
}

fn assert_sentinel_intact(db: &AssetDb, uri: &str, expected_digest: &str) {
    let rec = db.get_by_uri(uri).expect("sentinel must still exist");
    assert_eq!(sha256_hex(&rec.payload), expected_digest);
}

#[test]
fn happy_path_produces_artifacts_manifest_and_asset_db_graph() {
    let tmp = TempDir::new("happy");
    let out_dir = tmp.path().join("out");
    let mut db = AssetDb::new();
    let spec = SculptPathTracerSpec::new("hero_turntable");

    let report = run_sculpt_path_tracer_bridge(&spec, &out_dir, &mut db)
        .expect("happy path bridge run must succeed");

    assert_eq!(report.schema, SCULPT_PT_SCHEMA);
    assert_eq!(report.name, "hero_turntable");
    assert_eq!(report.out_dir, out_dir.join("hero_turntable"));
    assert_eq!(report.columns, 2);
    assert_eq!(report.rows, 2);
    assert_eq!(report.sheet_width, 2 * 64 + 3 * 4);
    assert_eq!(report.sheet_height, 2 * 64 + 3 * 4);
    assert_eq!(report.frames.len(), 4);
    assert_eq!(report.artifacts.len(), 5);

    // Character & sculpt invariants.
    assert!(report.character.bone_count > 0);
    assert!(report.character.submesh_count > 0);
    assert!(report.character.vertex_count > 0);
    assert!(report.character.triangle_count > 0);
    assert_eq!(report.character.dabs_applied, 2);
    assert!(report.character.vertices_touched > 0);
    assert!(report.character.smoothing_max_shift > 0.0);
    assert_eq!(report.character.degenerate_triangles, 0);
    assert!(report.character.mean_radius_ratio > 0.0);

    // All files exist and match SHA-256 and AssetDb payloads.
    for art in &report.artifacts {
        let disk_bytes = std::fs::read(&art.path).expect("artifact file must exist");
        assert_eq!(disk_bytes.len(), art.byte_len);
        assert_eq!(sha256_hex(&disk_bytes), art.sha256);

        let rec = db.get_by_uri(&art.uri).expect("asset must be in AssetDb");
        assert_eq!(rec.id, art.asset_id);
        assert_eq!(rec.kind, art.kind);
        assert_eq!(rec.payload.as_slice(), disk_bytes.as_slice());
        assert_eq!(
            rec.metadata.get("sha256").map(String::as_str),
            Some(art.sha256.as_str())
        );
    }

    // Verify dependency edges.
    let id_of = |role: &str| {
        report
            .artifacts
            .iter()
            .find(|a| a.role == role)
            .expect("role present")
            .asset_id
    };
    let mesh_id = id_of("character_mesh");
    let beauty_id = id_of("beauty_png");
    let sheet_id = id_of("contact_sheet_png");
    let meta_id = id_of("turntable_metadata");
    let manifest_id = id_of("manifest");

    assert!(db.dependencies(beauty_id).contains(&mesh_id));
    assert!(db.dependencies(sheet_id).contains(&mesh_id));
    let meta_deps = db.dependencies(meta_id);
    assert!(meta_deps.contains(&mesh_id));
    assert!(meta_deps.contains(&beauty_id));
    assert!(meta_deps.contains(&sheet_id));
    let manifest_deps = db.dependencies(manifest_id);
    assert!(manifest_deps.contains(&mesh_id));
    assert!(manifest_deps.contains(&beauty_id));
    assert!(manifest_deps.contains(&sheet_id));
    assert!(manifest_deps.contains(&meta_id));

    // Verify manifest JSON matches every on-disk SHA-256.
    let manifest_raw = std::fs::read_to_string(report.out_dir.join("manifest.json"))
        .expect("read manifest.json");
    let manifest_json = parse_json(&manifest_raw).expect("parse manifest.json");
    let m_root = json_obj(&manifest_json, "manifest root");
    assert_eq!(json_str(m_root, "schema"), SCULPT_PT_SCHEMA);
    assert_eq!(json_str(m_root, "uri_prefix"), bridge_uri_prefix("hero_turntable"));
    let m_arts = json_obj(m_root.get("artifacts").expect("artifacts"), "artifacts");
    for art in &report.artifacts {
        if art.role == "manifest" {
            continue;
        }
        let entry = json_obj(m_arts.get(&art.role).expect("role in manifest"), &art.role);
        assert_eq!(json_str(entry, "sha256"), art.sha256);
        assert_eq!(json_int(entry, "bytes"), art.byte_len as i64);
    }

    // Verify turntable metadata JSON.
    let meta_raw = std::fs::read_to_string(report.out_dir.join("turntable_metadata.json"))
        .expect("read turntable_metadata.json");
    let meta_json = parse_json(&meta_raw).expect("parse turntable_metadata.json");
    let meta_root = json_obj(&meta_json, "metadata root");
    assert_eq!(json_str(meta_root, "schema"), TURNTABLE_METADATA_SCHEMA);
    let render_obj = json_obj(meta_root.get("render").expect("render"), "render");
    assert_eq!(json_int(render_obj, "sheet_width"), report.sheet_width as i64);
    assert_eq!(json_int(render_obj, "sheet_height"), report.sheet_height as i64);
    assert_eq!(json_int(render_obj, "turntable_angles"), 4);

    // Verify OBJ structure matches mesh counts.
    let obj_raw = std::fs::read_to_string(report.out_dir.join("sculpted_character.obj"))
        .expect("read sculpted_character.obj");
    let v_count = obj_raw.lines().filter(|l| l.starts_with("v ")).count();
    let vn_count = obj_raw.lines().filter(|l| l.starts_with("vn ")).count();
    let f_count = obj_raw.lines().filter(|l| l.starts_with("f ")).count();
    assert_eq!(v_count, report.character.vertex_count);
    assert_eq!(vn_count, report.character.vertex_count);
    assert_eq!(f_count, report.character.triangle_count);

    // Verify PNG decode, exact dimensions, non-blank rendering, and beauty-panel parity.
    let limits = DecodeLimits::standard_4k();
    let beauty_bytes = std::fs::read(report.out_dir.join("turntable_beauty.png")).expect("beauty");
    let sheet_bytes =
        std::fs::read(report.out_dir.join("turntable_contact_sheet.png")).expect("sheet");
    let beauty_img = decode_png(&beauty_bytes, &limits).expect("decode beauty PNG");
    let sheet_img = decode_png(&sheet_bytes, &limits).expect("decode sheet PNG");
    assert_eq!((beauty_img.width, beauty_img.height), (64, 64));
    assert_eq!(
        (sheet_img.width, sheet_img.height),
        (report.sheet_width, report.sheet_height)
    );
    assert!(report.beauty_luma.max > report.beauty_luma.min);
    assert!(report.sheet_luma.max > report.sheet_luma.min);
    assert_eq!(report.beauty_luma, report.frames[0].luma);
    assert_eq!(beauty_img.data, {
        let mut panel = Vec::with_capacity(64 * 64 * 4);
        let p0 = &report.frames[0];
        let stride = sheet_img.width as usize;
        for y in 0..64_usize {
            let start = ((p0.sheet_y as usize + y) * stride + p0.sheet_x as usize) * 4;
            panel.extend_from_slice(&sheet_img.data[start..start + 64 * 4]);
        }
        panel
    });
}

#[test]
fn deterministic_repeatability_is_bit_exact() {
    let tmp_a = TempDir::new("det_a");
    let tmp_b = TempDir::new("det_b");
    let mut db_a = AssetDb::new();
    let mut db_b = AssetDb::new();
    let spec = SculptPathTracerSpec::new("det_hero");

    let rep_a = run_sculpt_path_tracer_bridge(&spec, &tmp_a.path().join("out"), &mut db_a)
        .expect("run A");
    let rep_b = run_sculpt_path_tracer_bridge(&spec, &tmp_b.path().join("out"), &mut db_b)
        .expect("run B");

    assert_eq!(rep_a.character, rep_b.character);
    assert_eq!(rep_a.frames, rep_b.frames);
    assert_eq!(rep_a.beauty_luma, rep_b.beauty_luma);
    assert_eq!(rep_a.sheet_luma, rep_b.sheet_luma);
    assert_eq!(rep_a.artifacts.len(), rep_b.artifacts.len());
    for (a, b) in rep_a.artifacts.iter().zip(&rep_b.artifacts) {
        assert_eq!(a.role, b.role);
        assert_eq!(a.sha256, b.sha256);
        assert_eq!(a.byte_len, b.byte_len);
        let bytes_a = std::fs::read(&a.path).expect("read A");
        let bytes_b = std::fs::read(&b.path).expect("read B");
        assert_eq!(bytes_a, bytes_b, "mismatch on {}", a.file);
    }
}

#[test]
fn turntable_angles_orbit_geometry_and_resolution_invariants() {
    let tmp = TempDir::new("orbit");
    let mut db = AssetDb::new();
    let mut spec = SculptPathTracerSpec::new("orbit_check");
    spec.turntable_angles = 3;
    spec.turntable_columns = 3;
    spec.start_yaw_deg = 30.0;
    spec.camera_elevation_deg = 15.0;
    spec.frame_width = 48;
    spec.frame_height = 36;
    spec.gutter_px = 6;
    spec.tonemap = BridgeToneMap::AcesFitted;

    let report = run_sculpt_path_tracer_bridge(&spec, &tmp.path().join("out"), &mut db)
        .expect("orbit run");

    assert_eq!(report.columns, 3);
    assert_eq!(report.rows, 1);
    assert_eq!(report.sheet_width, 3 * 48 + 4 * 6);
    assert_eq!(report.sheet_height, 36 + 2 * 6);
    assert_eq!(report.frames.len(), 3);

    let expected_yaws = [30.0_f64, 150.0, 270.0];
    let mut ref_dist = None;
    for (f, &yaw) in report.frames.iter().zip(&expected_yaws) {
        assert!((f.yaw_deg - yaw).abs() < 1e-9);
        assert_eq!((f.width, f.height), (48, 36));
        let dx = f.eye[0] - f.look_at[0];
        let dy = f.eye[1] - f.look_at[1];
        let dz = f.eye[2] - f.look_at[2];
        let dist = (dx * dx + dy * dy + dz * dz).sqrt();
        match ref_dist {
            None => ref_dist = Some(dist),
            Some(d) => assert!((dist - d).abs() < 1e-9, "camera distance drifted"),
        }
        let elev = (dy / dist).asin().to_degrees();
        assert!((elev - 15.0).abs() < 1e-6);
    }

    let limits = DecodeLimits::standard_4k();
    let beauty = decode_png(
        &std::fs::read(report.out_dir.join("turntable_beauty.png")).expect("read beauty"),
        &limits,
    )
    .expect("decode beauty");
    let sheet = decode_png(
        &std::fs::read(report.out_dir.join("turntable_contact_sheet.png")).expect("read sheet"),
        &limits,
    )
    .expect("decode sheet");
    assert_eq!((beauty.width, beauty.height), (48, 36));
    assert_eq!((sheet.width, sheet.height), (168, 48));

    // Confirm distinct turntable angles produce different pixel content.
    let extract_panel = |idx: usize| -> Vec<u8> {
        let f = &report.frames[idx];
        let stride = sheet.width as usize;
        let mut out = Vec::with_capacity(48 * 36 * 4);
        for y in 0..36_usize {
            let start = ((f.sheet_y as usize + y) * stride + f.sheet_x as usize) * 4;
            out.extend_from_slice(&sheet.data[start..start + 48 * 4]);
        }
        out
    };
    assert_ne!(extract_panel(0), extract_panel(1));
    assert_ne!(extract_panel(1), extract_panel(2));
}

#[test]
fn rejects_non_finite_and_out_of_range_specs_without_side_effects() {
    let tmp = TempDir::new("invalid_specs");
    let out_dir = tmp.path().join("out");
    let mut db = AssetDb::new();
    let (sentinel_uri, sentinel_digest) = seed_sentinel(&mut db);

    type InvalidCase = (&'static str, Box<dyn FnOnce(&mut SculptPathTracerSpec)>);
    let mut cases: Vec<InvalidCase> = vec![
        ("subdiv_too_high", Box::new(|s| s.character_subdiv_levels = MAX_SUBDIV_LEVELS + 1)),
        ("hair_too_high", Box::new(|s| s.hair_strands = MAX_HAIR_STRANDS + 1)),
        ("empty_submesh", Box::new(|s| s.target_submesh.clear())),
        ("bad_submesh_chars", Box::new(|s| s.target_submesh = "../body".into())),
        ("too_many_dabs", Box::new(|s| {
            s.sculpt_dabs = vec![
                SculptDabSpec { position: [0.0, 1.0, 0.0], radius: 0.1, strength: 0.01, pressure: 1.0 };
                MAX_SCULPT_DABS + 1
            ];
        })),
        ("dab_nan_pos", Box::new(|s| s.sculpt_dabs[0].position[1] = f64::NAN)),
        ("dab_inf_pos", Box::new(|s| s.sculpt_dabs[0].position[0] = f64::INFINITY)),
        ("dab_coord_too_large", Box::new(|s| s.sculpt_dabs[0].position[2] = COORD_ABS_MAX + 1.0)),
        ("dab_radius_too_small", Box::new(|s| s.sculpt_dabs[0].radius = MIN_DAB_RADIUS * 0.5)),
        ("dab_radius_too_large", Box::new(|s| s.sculpt_dabs[0].radius = MAX_DAB_RADIUS + 0.1)),
        ("dab_radius_nan", Box::new(|s| s.sculpt_dabs[0].radius = f64::NAN)),
        ("dab_strength_too_high", Box::new(|s| s.sculpt_dabs[0].strength = MAX_DAB_STRENGTH + 0.01)),
        ("dab_pressure_oob", Box::new(|s| s.sculpt_dabs[0].pressure = 1.1)),
        ("dab_pressure_nan", Box::new(|s| s.sculpt_dabs[0].pressure = f64::NAN)),
        ("smooth_iters_too_high", Box::new(|s| s.smoothing.iterations = MAX_SMOOTH_ITERATIONS + 1)),
        ("smooth_lambda_nan", Box::new(|s| s.smoothing.lambda = f64::NAN)),
        ("smooth_lambda_one", Box::new(|s| s.smoothing.lambda = 1.0)),
        ("smooth_mu_too_small", Box::new(|s| { s.smoothing.lambda = 0.5; s.smoothing.mu = -0.4; })),
        ("max_tris_too_low", Box::new(|s| s.max_triangles = MIN_TRIANGLE_BUDGET - 1)),
        ("max_tris_too_high", Box::new(|s| s.max_triangles = MAX_TRIANGLE_BUDGET + 1)),
        ("base_color_nan", Box::new(|s| s.material.base_color[0] = f64::NAN)),
        ("base_color_gt1", Box::new(|s| s.material.base_color[2] = 1.5)),
        ("metallic_neg", Box::new(|s| s.material.metallic = -0.01)),
        ("roughness_inf", Box::new(|s| s.material.roughness = f64::INFINITY)),
        ("specular_oob", Box::new(|s| s.material.specular_weight = 1.01)),
        ("angles_zero", Box::new(|s| s.turntable_angles = 0)),
        ("angles_too_many", Box::new(|s| s.turntable_angles = MAX_TURNTABLE_ANGLES + 1)),
        ("cols_zero", Box::new(|s| s.turntable_columns = 0)),
        ("cols_gt_angles", Box::new(|s| s.turntable_columns = s.turntable_angles + 1)),
        ("yaw_nan", Box::new(|s| s.start_yaw_deg = f64::NAN)),
        ("yaw_oob", Box::new(|s| s.start_yaw_deg = 361.0)),
        ("elev_low", Box::new(|s| s.camera_elevation_deg = MIN_ELEVATION_DEG - 1.0)),
        ("elev_high", Box::new(|s| s.camera_elevation_deg = MAX_ELEVATION_DEG + 1.0)),
        ("fov_low", Box::new(|s| s.camera_fov_deg = MIN_FOV_DEG - 1.0)),
        ("fov_high", Box::new(|s| s.camera_fov_deg = MAX_FOV_DEG + 1.0)),
        ("dist_low", Box::new(|s| s.camera_distance_scale = MIN_DISTANCE_SCALE - 0.1)),
        ("dist_high", Box::new(|s| s.camera_distance_scale = MAX_DISTANCE_SCALE + 0.1)),
        ("frame_w_low", Box::new(|s| s.frame_width = MIN_FRAME_DIM - 1)),
        ("frame_h_high", Box::new(|s| s.frame_height = MAX_FRAME_DIM + 1)),
        ("gutter_high", Box::new(|s| s.gutter_px = MAX_GUTTER_PX + 1)),
        ("sheet_too_wide", Box::new(|s| {
            s.turntable_angles = 5;
            s.turntable_columns = 5;
            s.frame_width = 1024;
        })),
        ("spp_zero", Box::new(|s| s.samples_per_pixel = 0)),
        ("spp_high", Box::new(|s| s.samples_per_pixel = MAX_SPP + 1)),
        ("bounces_zero", Box::new(|s| s.max_bounces = 0)),
        ("bounces_high", Box::new(|s| s.max_bounces = MAX_BOUNCES + 1)),
        ("exposure_zero", Box::new(|s| s.exposure = 0.0)),
        ("exposure_nan", Box::new(|s| s.exposure = f64::NAN)),
        ("exposure_high", Box::new(|s| s.exposure = MAX_EXPOSURE + 1.0)),
        ("brightness_nan", Box::new(|s| s.brightness = f32::NAN)),
        ("contrast_neg", Box::new(|s| s.contrast = -0.1)),
        ("contrast_high", Box::new(|s| s.contrast = MAX_CONTRAST as f32 + 0.5)),
    ];

    for (label, mutate) in cases.drain(..) {
        let mut spec = SculptPathTracerSpec::new("valid_name");
        mutate(&mut spec);
        let err = run_sculpt_path_tracer_bridge(&spec, &out_dir, &mut db)
            .expect_err(&format!("expected failure for case '{label}'"));
        assert!(
            matches!(err, SculptPathTracerError::InvalidSpec(_)),
            "case '{label}' gave unexpected error: {err:?}"
        );
    }

    assert!(!out_dir.exists(), "invalid specs must not create out_dir");
    assert_sentinel_intact(&db, &sentinel_uri, &sentinel_digest);
}

#[test]
fn rejects_invalid_and_traversal_names_and_paths() {
    let tmp = TempDir::new("traversal");
    let out_dir = tmp.path().join("out");
    let mut db = AssetDb::new();
    let (sentinel_uri, sentinel_digest) = seed_sentinel(&mut db);

    let long_name = "a".repeat(MAX_NAME_LEN + 1);
    let bad_names = [
        "",
        "../evil",
        "a/b",
        "a\\b",
        ".hidden",
        "trailing.",
        "-leading",
        "trailing-",
        "CON",
        "nul",
        "COM1",
        "bad name",
        long_name.as_str(),
    ];
    for name in bad_names {
        let spec = SculptPathTracerSpec::new(name);
        let err = run_sculpt_path_tracer_bridge(&spec, &out_dir, &mut db)
            .expect_err(&format!("name '{name}' must be rejected"));
        assert!(
            matches!(err, SculptPathTracerError::InvalidName(_)),
            "unexpected error for name '{name}': {err:?}"
        );
    }

    let spec = SculptPathTracerSpec::new("ok_name");
    assert!(matches!(
        run_sculpt_path_tracer_bridge(&spec, Path::new(""), &mut db),
        Err(SculptPathTracerError::InvalidOutputDir(_))
    ));
    let traversal_dir = tmp.path().join("safe").join("..").join("escape");
    assert!(matches!(
        run_sculpt_path_tracer_bridge(&spec, &traversal_dir, &mut db),
        Err(SculptPathTracerError::InvalidOutputDir(_))
    ));
    assert!(!out_dir.exists());
    assert_sentinel_intact(&db, &sentinel_uri, &sentinel_digest);
}

#[test]
fn missing_target_submesh_fails_closed_and_rolls_back() {
    let tmp = TempDir::new("missing_submesh");
    let out_dir = tmp.path().join("out");
    let mut db = AssetDb::new();
    let (sentinel_uri, sentinel_digest) = seed_sentinel(&mut db);

    let mut spec = SculptPathTracerSpec::new("missing_mesh_run");
    spec.target_submesh = "does_not_exist".to_owned();
    let err = run_sculpt_path_tracer_bridge(&spec, &out_dir, &mut db)
        .expect_err("missing submesh must fail");
    assert!(matches!(err, SculptPathTracerError::Character(_)));
    assert!(!out_dir.exists());
    assert_sentinel_intact(&db, &sentinel_uri, &sentinel_digest);
    assert!(
        db.get_by_uri(&format!("{}/manifest.json", bridge_uri_prefix("missing_mesh_run")))
            .is_none()
    );
}

#[test]
fn re_run_updates_in_place_and_leaves_no_staging_dirs() {
    let tmp = TempDir::new("rerun");
    let out_dir = tmp.path().join("out");
    let mut db = AssetDb::new();

    let spec1 = SculptPathTracerSpec::new("rerun_hero");
    let rep1 = run_sculpt_path_tracer_bridge(&spec1, &out_dir, &mut db).expect("first run");

    let mut spec2 = SculptPathTracerSpec::new("rerun_hero");
    spec2.brightness = 0.12;
    spec2.contrast = 1.15;
    spec2.tonemap = BridgeToneMap::AgxPunchy;
    let rep2 = run_sculpt_path_tracer_bridge(&spec2, &out_dir, &mut db).expect("second run");

    assert!(rep2.beauty_luma.mean > rep1.beauty_luma.mean);

    // Exercise the Linear tonemap operator as well so all variants are covered.
    let mut spec3 = SculptPathTracerSpec::new("rerun_hero");
    spec3.tonemap = BridgeToneMap::Linear;
    spec3.turntable_angles = 1;
    spec3.turntable_columns = 1;
    let rep3 = run_sculpt_path_tracer_bridge(&spec3, &out_dir, &mut db).expect("linear run");
    assert_eq!(rep3.frames.len(), 1);
    assert!(rep3.beauty_luma.max > rep3.beauty_luma.min);
    for entry in std::fs::read_dir(&out_dir).expect("read out_dir") {
        let name = entry.expect("dir entry").file_name().to_string_lossy().to_string();
        assert!(
            !name.contains("spt-staging"),
            "leftover staging directory found: {name}"
        );
    }
}

#[cfg(unix)]
#[test]
fn symlink_out_dir_job_dir_and_target_file_are_refused_with_rollback() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new("symlinks");
    let real_dir = tmp.path().join("real");
    std::fs::create_dir_all(&real_dir).expect("create real dir");
    let mut db = AssetDb::new();
    let (sentinel_uri, sentinel_digest) = seed_sentinel(&mut db);

    // 1. Symlink out_dir.
    let link_out = tmp.path().join("link_out");
    symlink(&real_dir, &link_out).expect("create out_dir symlink");
    let spec = SculptPathTracerSpec::new("sym_test");
    let err = run_sculpt_path_tracer_bridge(&spec, &link_out, &mut db)
        .expect_err("symlink out_dir must fail");
    assert!(matches!(err, SculptPathTracerError::Io { .. }));
    assert_sentinel_intact(&db, &sentinel_uri, &sentinel_digest);

    // 2. Symlink job_dir inside real out_dir.
    let out_dir = tmp.path().join("out");
    std::fs::create_dir_all(&out_dir).expect("create out_dir");
    symlink(&real_dir, out_dir.join("sym_test")).expect("create job_dir symlink");
    let err = run_sculpt_path_tracer_bridge(&spec, &out_dir, &mut db)
        .expect_err("symlink job_dir must fail");
    assert!(matches!(err, SculptPathTracerError::Io { .. }));
    assert_sentinel_intact(&db, &sentinel_uri, &sentinel_digest);
    assert!(
        db.get_by_uri(&format!("{}/manifest.json", bridge_uri_prefix("sym_test")))
            .is_none()
    );

    // 3. Symlink target artifact inside real job_dir.
    let spec2 = SculptPathTracerSpec::new("sym_file");
    let job_dir = out_dir.join("sym_file");
    std::fs::create_dir_all(&job_dir).expect("create job_dir");
    let victim = tmp.path().join("victim.txt");
    std::fs::write(&victim, b"do-not-overwrite").expect("write victim");
    symlink(&victim, job_dir.join("manifest.json")).expect("create file symlink");
    let err = run_sculpt_path_tracer_bridge(&spec2, &out_dir, &mut db)
        .expect_err("symlink target file must fail");
    assert!(matches!(err, SculptPathTracerError::Io { .. }));
    assert_eq!(std::fs::read(&victim).expect("read victim"), b"do-not-overwrite");
    assert_sentinel_intact(&db, &sentinel_uri, &sentinel_digest);
    assert!(
        db.get_by_uri(&format!("{}/manifest.json", bridge_uri_prefix("sym_file")))
            .is_none()
    );
}
