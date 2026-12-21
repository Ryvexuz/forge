//! IW8-C: Adaptive Render <-> Studio-Render / Path-Tracer / Raster / AssetDb bridge.
//!
//! Loads `src/adaptive_render_bridge.rs` directly without modifying `lib.rs`.

#[allow(dead_code)]
#[path = "../src/adaptive_render_bridge.rs"]
mod adaptive_render_bridge;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use adaptive_render::bounding_sphere::V3;
use adaptive_render::hilbert_curve::{hilbert2_encode, hilbert3_decode, hilbert3_encode};
use adaptive_render_bridge::{
    AdaptiveRenderBridgeError, AdaptiveRenderBridgeReport, AdaptiveRenderBridgeSpec,
    LodLevelSpec, MANIFEST_SCHEMA, MAX_HILBERT_ORDER_3D, MAX_NAME_LEN, ROLES, TELEMETRY_SCHEMA,
    URI_PREFIX, artifact_file_names, bridge_uri_prefix, run_adaptive_render_bridge,
    validate_bridge_name,
};
use asset_db::{AssetDb, AssetKind, sha256_hex};
use foundation::json::parse_json;
use mediaio::limits::DecodeLimits;
use mediaio::png::decode_png;

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "forge-iw8c-{tag}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

fn read(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

fn tree(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d).expect("read_dir") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                stack.push(path);
            } else {
                let rel = path.strip_prefix(dir).unwrap().display().to_string();
                out.push((rel, read(&path)));
            }
        }
    }
    out.sort();
    out
}

fn run_demo(tag: &str) -> (PathBuf, AssetDb, AdaptiveRenderBridgeReport) {
    let dir = scratch(tag);
    let mut db = AssetDb::new();
    let spec = AdaptiveRenderBridgeSpec::demo("ci_demo");
    let report = run_adaptive_render_bridge(&spec, &dir, &mut db).expect("demo bridge succeeds");
    (dir, db, report)
}

fn db_snapshot(db: &AssetDb) -> Vec<(String, u64, String)> {
    let mut snap: Vec<(String, u64, String)> = db
        .records()
        .map(|r| (r.uri.clone(), r.version, sha256_hex(&r.payload)))
        .collect();
    snap.sort();
    snap
}

#[test]
fn demo_happy_path_writes_registers_and_links_all_artifacts() {
    let (dir, db, report) = run_demo("happy");

    assert_eq!(report.schema, MANIFEST_SCHEMA);
    assert_eq!(report.name, "ci_demo");
    assert_eq!(report.out_dir, dir.join("ci_demo"));
    assert_eq!(report.preview_size, (96, 64));
    assert_eq!(report.clusters.len(), 4);
    assert_eq!(report.artifacts.len(), ROLES.len());
    assert!(report.aov.roundtrip_verified);
    assert!(report.aov.pixel_stride_bytes > 0);
    assert_eq!(
        report.aov.buffer_bytes,
        96 * 64 * report.aov.pixel_stride_bytes
    );

    let names = artifact_file_names("ci_demo");
    let expected_kinds = [AssetKind::Texture, AssetKind::Generic, AssetKind::Generic];
    for (i, role) in ROLES.iter().enumerate() {
        let a = report.artifact(role).expect("artifact present");
        assert_eq!(a.file, names[i]);
        assert_eq!(a.kind, expected_kinds[i]);
        assert_eq!(a.uri, format!("{URI_PREFIX}/ci_demo/{}", names[i]));
        assert_eq!(a.path, dir.join("ci_demo").join(&names[i]));
        let disk = read(&a.path);
        assert_eq!(disk.len(), a.byte_len);
        assert_eq!(sha256_hex(&disk), a.sha256, "{role} digest on disk");
        let rec = db.get_by_uri(&a.uri).expect("registered in AssetDb");
        assert_eq!(rec.id, a.asset_id);
        assert_eq!(rec.kind, a.kind);
        assert_eq!(rec.payload.as_slice(), disk.as_slice());
        assert_eq!(rec.metadata.get("role").map(String::as_str), Some(*role));
        assert_eq!(rec.metadata.get("sha256"), Some(&a.sha256));
        assert_eq!(
            rec.metadata.get("source").map(String::as_str),
            Some("adaptive_render")
        );
    }

    // Dependency edges: preview -> telemetry, manifest -> {preview, telemetry}.
    let preview_id = report.artifact("preview").unwrap().asset_id;
    let telemetry_id = report.artifact("telemetry").unwrap().asset_id;
    let manifest_id = report.artifact("manifest").unwrap().asset_id;
    let preview_deps: BTreeSet<_> = db.dependencies(preview_id).into_iter().collect();
    assert_eq!(preview_deps, BTreeSet::from([telemetry_id]));
    let manifest_deps: BTreeSet<_> = db.dependencies(manifest_id).into_iter().collect();
    assert_eq!(manifest_deps, BTreeSet::from([preview_id, telemetry_id]));

    // Only the three artifacts land on disk (no leftover staging directories).
    let files: BTreeSet<String> = tree(&dir).into_iter().map(|(p, _)| p).collect();
    let expected_files: BTreeSet<String> = names
        .iter()
        .map(|f| dir.join("ci_demo").join(f).strip_prefix(&dir).unwrap().display().to_string())
        .collect();
    assert_eq!(files, expected_files);

    // Decode preview PNG and verify dimensions & real image variance.
    let png_bytes = read(&report.artifact("preview").unwrap().path);
    let img = decode_png(&png_bytes, &DecodeLimits::standard_4k()).expect("decode preview PNG");
    assert_eq!((img.width, img.height), (96, 64));
    let h = &report.histogram;
    assert_eq!(h.total_pixels, 96 * 64);
    assert!(h.min_luma <= h.p05_luma && h.p05_luma <= h.p50_luma);
    assert!(h.p50_luma <= h.p95_luma && h.p95_luma <= h.max_luma);
    assert!(h.max_luma > h.min_luma, "preview should not be a flat solid");
    assert_eq!(h.composited_tiles, 1);

    // Parse telemetry and manifest JSON strictly.
    let tel = parse_json(&report.telemetry_json).expect("valid telemetry JSON");
    assert_eq!(
        tel.get("schema").and_then(|v| v.as_str()),
        Some(TELEMETRY_SCHEMA)
    );
    assert_eq!(
        tel.get("clusters").and_then(|v| v.as_array()).map(<[_]>::len),
        Some(4)
    );
    assert_eq!(
        tel.get("aov")
            .and_then(|v| v.get("roundtrip_verified"))
            .and_then(|v| v.as_bool()),
        Some(true)
    );

    let man = parse_json(&report.manifest_json).expect("valid manifest JSON");
    assert_eq!(
        man.get("schema").and_then(|v| v.as_str()),
        Some(MANIFEST_SCHEMA)
    );
    assert_eq!(
        man.get("uri_prefix").and_then(|v| v.as_str()),
        Some(bridge_uri_prefix("ci_demo").as_str())
    );
    let man_artifacts = man
        .get("artifacts")
        .and_then(|v| v.as_array())
        .expect("manifest artifacts array");
    assert_eq!(man_artifacts.len(), 2);
    for entry in man_artifacts {
        let role = entry.get("role").and_then(|v| v.as_str()).unwrap();
        let sha = entry.get("sha256").and_then(|v| v.as_str()).unwrap();
        assert_eq!(sha, report.artifact(role).unwrap().sha256);
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn deterministic_repeatability_produces_byte_identical_outputs() {
    let dir_a = scratch("det-a");
    let dir_b = scratch("det-b");
    let mut db_a = AssetDb::new();
    let mut db_b = AssetDb::new();
    let spec = AdaptiveRenderBridgeSpec::demo("repeat_run");

    let rep_a = run_adaptive_render_bridge(&spec, &dir_a, &mut db_a).expect("run A");
    let rep_b = run_adaptive_render_bridge(&spec, &dir_b, &mut db_b).expect("run B");

    assert_eq!(tree(&dir_a), tree(&dir_b));
    assert_eq!(rep_a.telemetry_json, rep_b.telemetry_json);
    assert_eq!(rep_a.manifest_json, rep_b.manifest_json);
    assert_eq!(rep_a.tile_dispatch_order, rep_b.tile_dispatch_order);
    assert_eq!(rep_a.clusters, rep_b.clusters);
    for role in ROLES {
        assert_eq!(
            rep_a.artifact(role).unwrap().sha256,
            rep_b.artifact(role).unwrap().sha256
        );
    }

    let _ = std::fs::remove_dir_all(&dir_a);
    let _ = std::fs::remove_dir_all(&dir_b);
}

#[test]
fn bounding_sphere_and_hilbert_ordering_invariants() {
    let (dir, _db, report) = run_demo("spatial");
    let spec = AdaptiveRenderBridgeSpec::demo("ci_demo");

    // Scene Ritter radius >= minimal radius.
    assert!(
        report.scene_ritter_sphere.radius + 1e-9 >= report.scene_minimal_sphere.radius,
        "scene ritter ({}) should be >= minimal ({})",
        report.scene_ritter_sphere.radius,
        report.scene_minimal_sphere.radius
    );

    // Every cluster satisfies sphere containment, minimal <= ritter, Hilbert round-trip,
    // sorted Hilbert ordering, and low octahedral snorm16 angular error.
    let mut prev_key = None;
    for c in &report.clusters {
        assert!(
            c.ritter_sphere.radius + 1e-9 >= c.minimal_sphere.radius,
            "cluster {}: ritter {} < minimal {}",
            c.name,
            c.ritter_sphere.radius,
            c.minimal_sphere.radius
        );
        assert!(c.sphere_tightness_ratio >= 1.0 - 1e-9);
        let src = &spec.clusters[c.original_index];
        let min_c = V3::new(
            c.minimal_sphere.center[0],
            c.minimal_sphere.center[1],
            c.minimal_sphere.center[2],
        );
        let rit_c = V3::new(
            c.ritter_sphere.center[0],
            c.ritter_sphere.center[1],
            c.ritter_sphere.center[2],
        );
        for &[x, y, z] in &src.positions {
            let p = V3::new(x, y, z);
            assert!(min_c.distance(p) <= c.minimal_sphere.radius + 1e-9);
            assert!(rit_c.distance(p) <= c.ritter_sphere.radius + 1e-9);
        }

        let reencoded = hilbert3_encode(
            report.hilbert_order_3d,
            c.hilbert_grid[0],
            c.hilbert_grid[1],
            c.hilbert_grid[2],
        )
        .expect("hilbert3 re-encode");
        assert_eq!(reencoded, c.hilbert3_key);
        let decoded = hilbert3_decode(report.hilbert_order_3d, c.hilbert3_key)
            .expect("hilbert3 decode");
        assert_eq!(decoded, (c.hilbert_grid[0], c.hilbert_grid[1], c.hilbert_grid[2]));

        if let Some((pk, pi)) = prev_key {
            assert!(
                (pk, pi) <= (c.hilbert3_key, c.original_index),
                "clusters not sorted by Hilbert key"
            );
        }
        prev_key = Some((c.hilbert3_key, c.original_index));
        assert!(c.oct_snorm16_error_deg < 0.05);
    }

    // 2D tile dispatch order is a complete permutation sorted by Hilbert-2D index.
    let tiles_x = spec.width.div_ceil(spec.tile_size);
    let tiles_y = spec.height.div_ceil(spec.tile_size);
    assert_eq!(report.tile_dispatch_order.len(), (tiles_x * tiles_y) as usize);
    let unique_tiles: BTreeSet<_> = report.tile_dispatch_order.iter().copied().collect();
    assert_eq!(unique_tiles.len(), (tiles_x * tiles_y) as usize);
    let keys: Vec<u64> = report
        .tile_dispatch_order
        .iter()
        .map(|&[tx, ty]| hilbert2_encode(report.tile_hilbert_order_2d, tx, ty).unwrap())
        .collect();
    for pair in keys.windows(2) {
        assert!(pair[0] < pair[1], "tile dispatch keys must strictly increase");
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn lod_budget_respects_ceiling_and_monotonicity() {
    let dir = scratch("lod");
    let mut db = AssetDb::new();

    let mut tight = AdaptiveRenderBridgeSpec::demo("lod_tight");
    tight.triangle_budget = 400;
    let tight_rep = run_adaptive_render_bridge(&tight, &dir, &mut db).expect("tight budget");
    assert!(tight_rep.total_budgeted_triangles <= tight.triangle_budget);

    let mut generous = AdaptiveRenderBridgeSpec::demo("lod_generous");
    generous.triangle_budget = 50_000;
    let gen_rep = run_adaptive_render_bridge(&generous, &dir, &mut db).expect("generous budget");
    assert!(gen_rep.total_budgeted_triangles >= tight_rep.total_budgeted_triangles);
    for (ct, cg) in tight_rep.clusters.iter().zip(gen_rep.clusters.iter()) {
        assert_eq!(ct.original_index, cg.original_index);
        assert!(
            cg.budgeted_lod <= ct.budgeted_lod,
            "larger budget must never coarsen cluster {}",
            ct.name
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn overwrite_existing_job_dir_updates_atomically() {
    let dir = scratch("overwrite");
    let mut db = AssetDb::new();
    let mut spec = AdaptiveRenderBridgeSpec::demo("same_job");
    let first = run_adaptive_render_bridge(&spec, &dir, &mut db).expect("first run");

    spec.exposure = 1.25;
    spec.triangle_budget = 450;
    let second = run_adaptive_render_bridge(&spec, &dir, &mut db).expect("second run");

    assert_ne!(
        first.artifact("preview").unwrap().sha256,
        second.artifact("preview").unwrap().sha256
    );
    assert_ne!(
        first.artifact("telemetry").unwrap().sha256,
        second.artifact("telemetry").unwrap().sha256
    );
    assert_eq!(db.asset_count(), ROLES.len());
    for role in ROLES {
        let a = second.artifact(role).unwrap();
        assert_eq!(sha256_hex(&read(&a.path)), a.sha256);
        let rec = db.get_by_uri(&a.uri).unwrap();
        assert_eq!(sha256_hex(&rec.payload), a.sha256);
    }
    // No staging directory leftovers.
    let job_entries: BTreeSet<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(job_entries, BTreeSet::from(["same_job".to_string()]));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn multi_tile_preview_crosses_raster_tile_boundary() {
    let dir = scratch("multitile");
    let mut db = AssetDb::new();
    let mut spec = AdaptiveRenderBridgeSpec::demo("multitile");
    spec.width = 264;
    spec.height = 264;
    spec.tile_size = 132;
    spec.spp = 1;
    spec.max_depth = 1;
    spec.clusters.truncate(2);

    let report = run_adaptive_render_bridge(&spec, &dir, &mut db).expect("multitile succeeds");
    assert_eq!(report.preview_size, (264, 264));
    assert_eq!(report.histogram.total_pixels, 264 * 264);
    assert_eq!(report.histogram.composited_tiles, 4);
    assert_eq!(report.tile_dispatch_order.len(), 4);

    let png_bytes = read(&report.artifact("preview").unwrap().path);
    let img = decode_png(&png_bytes, &DecodeLimits::standard_4k()).expect("decode 264x264 PNG");
    assert_eq!((img.width, img.height), (264, 264));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rejects_invalid_names_and_path_traversal() {
    let dir = scratch("names");
    let long_name = "a".repeat(MAX_NAME_LEN + 1);
    for bad in [
        "",
        long_name.as_str(),
        "../escape",
        "a/b",
        "a\\b",
        "-leading",
        "bad name",
        "bad.dot",
        "CON",
        "nul",
        "LPT1",
        "aux",
        "bad\nname",
    ] {
        assert!(
            matches!(
                validate_bridge_name(bad),
                Err(AdaptiveRenderBridgeError::InvalidName(_))
            ),
            "expected InvalidName for {bad:?}"
        );
    }

    let mut db = AssetDb::new();
    let mut spec = AdaptiveRenderBridgeSpec::demo("good");
    spec.name = "../escape".into();
    assert!(matches!(
        run_adaptive_render_bridge(&spec, &dir, &mut db),
        Err(AdaptiveRenderBridgeError::InvalidName(_))
    ));
    assert_eq!(db.asset_count(), 0);

    let spec = AdaptiveRenderBridgeSpec::demo("good");
    let traversal = dir.join("sub").join("..").join("escape");
    assert!(matches!(
        run_adaptive_render_bridge(&spec, &traversal, &mut db),
        Err(AdaptiveRenderBridgeError::InvalidOutputDir(_))
    ));
    assert_eq!(db.asset_count(), 0);
    assert!(tree(&dir).is_empty());

    let ctrl = PathBuf::from("bad\0dir");
    assert!(matches!(
        run_adaptive_render_bridge(&spec, &ctrl, &mut db),
        Err(AdaptiveRenderBridgeError::InvalidOutputDir(_))
    ));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rejects_nan_inf_and_out_of_range_specs() {
    let dir = scratch("invalid");
    let mut db = AssetDb::new();
    db.upsert(
        "sentinel://keep",
        AssetKind::Generic,
        b"ok".to_vec(),
        Default::default(),
    );
    let before = db_snapshot(&db);

    let cases: Vec<(&str, AdaptiveRenderBridgeSpec)> = vec![
        ("zero_width", {
            let mut s = AdaptiveRenderBridgeSpec::demo("c");
            s.width = 0;
            s
        }),
        ("huge_height", {
            let mut s = AdaptiveRenderBridgeSpec::demo("c");
            s.height = 4096;
            s
        }),
        ("bad_tile_size", {
            let mut s = AdaptiveRenderBridgeSpec::demo("c");
            s.tile_size = 4;
            s
        }),
        ("zero_spp", {
            let mut s = AdaptiveRenderBridgeSpec::demo("c");
            s.spp = 0;
            s
        }),
        ("zero_depth", {
            let mut s = AdaptiveRenderBridgeSpec::demo("c");
            s.max_depth = 0;
            s
        }),
        ("nan_exposure", {
            let mut s = AdaptiveRenderBridgeSpec::demo("c");
            s.exposure = f64::NAN;
            s
        }),
        ("inf_exposure", {
            let mut s = AdaptiveRenderBridgeSpec::demo("c");
            s.exposure = f64::INFINITY;
            s
        }),
        ("hilbert_zero", {
            let mut s = AdaptiveRenderBridgeSpec::demo("c");
            s.hilbert_order_3d = 0;
            s
        }),
        ("hilbert_too_high", {
            let mut s = AdaptiveRenderBridgeSpec::demo("c");
            s.hilbert_order_3d = MAX_HILBERT_ORDER_3D + 1;
            s
        }),
        ("nan_pixel_error", {
            let mut s = AdaptiveRenderBridgeSpec::demo("c");
            s.max_pixel_error = f64::NAN;
            s
        }),
        ("bad_hysteresis", {
            let mut s = AdaptiveRenderBridgeSpec::demo("c");
            s.hysteresis = 1.0;
            s
        }),
        ("zero_budget", {
            let mut s = AdaptiveRenderBridgeSpec::demo("c");
            s.triangle_budget = 0;
            s
        }),
        ("nan_camera_eye", {
            let mut s = AdaptiveRenderBridgeSpec::demo("c");
            s.camera.eye[0] = f64::NAN;
            s
        }),
        ("collinear_up", {
            let mut s = AdaptiveRenderBridgeSpec::demo("c");
            s.camera.eye = [0.0, 5.0, 0.0];
            s.camera.look_at = [0.0, 0.0, 0.0];
            s.camera.up = [0.0, 1.0, 0.0];
            s
        }),
        ("coincident_eye_target", {
            let mut s = AdaptiveRenderBridgeSpec::demo("c");
            s.camera.eye = [1.0, 1.0, 1.0];
            s.camera.look_at = [1.0, 1.0, 1.0];
            s
        }),
        ("empty_clusters", {
            let mut s = AdaptiveRenderBridgeSpec::demo("c");
            s.clusters.clear();
            s
        }),
        ("dup_cluster_name", {
            let mut s = AdaptiveRenderBridgeSpec::demo("c");
            s.clusters[1].name = s.clusters[0].name.clone();
            s
        }),
        ("nan_vertex", {
            let mut s = AdaptiveRenderBridgeSpec::demo("c");
            s.clusters[0].positions[0][1] = f64::NAN;
            s
        }),
        ("degenerate_tri", {
            let mut s = AdaptiveRenderBridgeSpec::demo("c");
            s.clusters[0].triangles[0] = [0, 0, 1];
            s
        }),
        ("tri_oob", {
            let mut s = AdaptiveRenderBridgeSpec::demo("c");
            s.clusters[0].triangles[0] = [0, 1, 999];
            s
        }),
        ("nan_color", {
            let mut s = AdaptiveRenderBridgeSpec::demo("c");
            s.clusters[0].base_color[2] = f64::NEG_INFINITY;
            s
        }),
        ("bad_roughness", {
            let mut s = AdaptiveRenderBridgeSpec::demo("c");
            s.clusters[0].roughness = 0.0;
            s
        }),
        ("bad_metallic", {
            let mut s = AdaptiveRenderBridgeSpec::demo("c");
            s.clusters[0].metallic = 1.5;
            s
        }),
        ("non_monotonic_lod", {
            let mut s = AdaptiveRenderBridgeSpec::demo("c");
            s.clusters[0].lod_levels = vec![
                LodLevelSpec {
                    geometric_error: 0.05,
                    triangle_count: 100,
                },
                LodLevelSpec {
                    geometric_error: 0.01,
                    triangle_count: 50,
                },
            ];
            s
        }),
    ];

    for (label, spec) in cases {
        let res = run_adaptive_render_bridge(&spec, &dir, &mut db);
        assert!(res.is_err(), "case {label} should have failed");
        assert_eq!(db_snapshot(&db), before, "db mutated on failed case {label}");
        assert!(tree(&dir).is_empty(), "disk mutated on failed case {label}");
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn rejects_symlink_out_dir_job_dir_ancestor_and_target_file_with_rollback() {
    use std::os::unix::fs::symlink;

    let root = scratch("symlink");
    let real_target = root.join("real_target");
    std::fs::create_dir_all(&real_target).unwrap();

    let mut db = AssetDb::new();
    db.upsert(
        "sentinel://keep",
        AssetKind::Generic,
        b"sentinel".to_vec(),
        Default::default(),
    );
    let before = db_snapshot(&db);
    let spec = AdaptiveRenderBridgeSpec::demo("sym_job");

    // 1. out_dir itself is a symlink.
    let sym_out = root.join("sym_out");
    symlink(&real_target, &sym_out).unwrap();
    let err = run_adaptive_render_bridge(&spec, &sym_out, &mut db).expect_err("symlink out_dir");
    assert!(matches!(err, AdaptiveRenderBridgeError::Io { .. }));
    assert_eq!(db_snapshot(&db), before);
    assert!(tree(&real_target).is_empty());

    // 2. Ancestor of out_dir is a symlink.
    let nested_under_sym = sym_out.join("nested").join("child");
    let err = run_adaptive_render_bridge(&spec, &nested_under_sym, &mut db)
        .expect_err("symlink ancestor");
    assert!(matches!(err, AdaptiveRenderBridgeError::Io { .. }));
    assert_eq!(db_snapshot(&db), before);
    assert!(tree(&real_target).is_empty());

    // 3. job_dir (out_dir/<name>) is a symlink.
    let real_out = root.join("real_out");
    std::fs::create_dir_all(&real_out).unwrap();
    let sym_job = real_out.join("sym_job");
    symlink(&real_target, &sym_job).unwrap();
    let err = run_adaptive_render_bridge(&spec, &real_out, &mut db).expect_err("symlink job_dir");
    assert!(matches!(err, AdaptiveRenderBridgeError::Io { .. }));
    assert_eq!(db_snapshot(&db), before);
    assert!(tree(&real_target).is_empty());
    std::fs::remove_file(&sym_job).unwrap();

    // 4. Artifact target file inside real job_dir is a symlink.
    std::fs::create_dir_all(&sym_job).unwrap();
    let victim = root.join("victim.png");
    std::fs::write(&victim, b"do-not-overwrite").unwrap();
    let [preview_file, _, _] = artifact_file_names("sym_job");
    symlink(&victim, sym_job.join(&preview_file)).unwrap();
    let err =
        run_adaptive_render_bridge(&spec, &real_out, &mut db).expect_err("symlink target file");
    assert!(matches!(err, AdaptiveRenderBridgeError::Io { .. }));
    assert_eq!(db_snapshot(&db), before);
    assert_eq!(read(&victim), b"do-not-overwrite");

    let _ = std::fs::remove_dir_all(&root);
}
