//! IW7-C: DCC Procedural/Sculpt <-> Mesh LOD & Quality Pipeline Bridge.
//!
//! Builds procedural base meshes, sculpts, smooths and welds them, decimates
//! a LOD chain, and checks the published OBJ/CSV/JSON/PNG artifacts, the
//! AssetDb records and dependency edges, determinism and fail-closed
//! rejection of invalid specs and unsafe paths.

#[path = "../src/dcc_lod_bridge.rs"]
mod dcc_lod_bridge;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use asset_db::{AssetDb, AssetKind, sha256_hex};
use dcc_lod_bridge::{
    DCC_LOD_SCHEMA, DccBaseShape, DccLodArtifact, DccLodBridgeError, DccLodBridgeReport,
    DccLodBridgeSpec, DccLodLevel, MAX_DIMENSION, MAX_LOD_LEVELS, MAX_NAME_LEN, MAX_PREVIEW_DIM,
    MAX_SCULPT_AMPLITUDE, MAX_SCULPT_FREQUENCY, MAX_SMOOTH_ITERATIONS, MAX_SUBDIVISION_LEVEL,
    MAX_TRIANGLE_BUDGET, MAX_WELD_EPSILON, METRICS_CSV_HEADER, MIN_DIMENSION, MIN_PANEL_WIDTH,
    MIN_PREVIEW_DIM, MIN_TRIANGLE_FLOOR, MeshQualityMetrics, SculptSpec, SculptStats,
    SmoothingSpec, URI_PREFIX, bridge_uri_prefix, run_dcc_lod_bridge, validate_bridge_name,
};
use foundation::json::{JsonValue, parse_json};
use mediaio::limits::DecodeLimits;
use mediaio::png::decode_png_raw;

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "forge-iw7c-dcc-lod-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

fn icosphere_spec(name: &str) -> DccLodBridgeSpec {
    DccLodBridgeSpec {
        base: DccBaseShape::Icosphere { radius: 1.25 },
        subdivision_level: 3,
        sculpt: SculptSpec {
            amplitude: 0.1,
            frequency: 5.0,
            seed: 42,
        },
        lod_ratios: vec![0.6, 0.3, 0.15, 0.08],
        ..DccLodBridgeSpec::new(name)
    }
}

fn run_ok(spec: &DccLodBridgeSpec, dir: &Path, db: &mut AssetDb) -> DccLodBridgeReport {
    match run_dcc_lod_bridge(spec, dir, db) {
        Ok(r) => r,
        Err(e) => panic!("bridge run failed: {e}"),
    }
}

fn expect_err(spec: &DccLodBridgeSpec) -> DccLodBridgeError {
    let dir = scratch("reject");
    let mut db = AssetDb::new();
    let err = run_dcc_lod_bridge(spec, &dir, &mut db).expect_err("spec must be rejected");
    assert_eq!(db.asset_count(), 0, "rejected run must not publish");
    assert_eq!(
        std::fs::read_dir(&dir).expect("scratch dir").count(),
        0,
        "rejected run must not write anything"
    );
    let _ = std::fs::remove_dir_all(&dir);
    err
}

fn expect_invalid_spec(spec: &DccLodBridgeSpec, needle: &str) {
    match expect_err(spec) {
        DccLodBridgeError::InvalidSpec(m) => {
            assert!(m.contains(needle), "message {m:?} lacks {needle:?}")
        }
        other => panic!("expected InvalidSpec containing {needle:?}, got {other:?}"),
    }
}

fn parse_obj(text: &str) -> (Vec<[f64; 3]>, Vec<[usize; 3]>) {
    let mut v = Vec::new();
    let mut f = Vec::new();
    for line in text.lines() {
        let mut it = line.split_whitespace();
        match it.next() {
            Some("v") => {
                let c: Vec<f64> = it.map(|s| s.parse().expect("float")).collect();
                assert_eq!(c.len(), 3);
                v.push([c[0], c[1], c[2]]);
            }
            Some("f") => {
                let c: Vec<usize> = it.map(|s| s.parse().expect("index")).collect();
                assert_eq!(c.len(), 3);
                f.push([c[0], c[1], c[2]]);
            }
            _ => {}
        }
    }
    (v, f)
}

fn level_role(l: &DccLodLevel) -> String {
    format!("lod{}", l.lod)
}

fn check_closed(m: &MeshQualityMetrics, what: &str) {
    assert!(m.watertight, "{what} not watertight");
    assert!(m.manifold, "{what} not manifold");
    assert_eq!(m.boundary_edges, 0, "{what} boundary edges");
    assert_eq!(m.non_manifold_edges, 0, "{what} non-manifold edges");
    assert_eq!(m.degenerate_triangles, 0, "{what} degenerate triangles");
    assert_eq!(
        m.euler_characteristic, 2,
        "{what} must be a topological sphere"
    );
    assert_eq!(
        m.triangle_count,
        2 * m.vertex_count - 4,
        "{what} V/F relation"
    );
    assert_eq!(
        2 * m.edge_count,
        3 * m.triangle_count,
        "{what} E/F relation"
    );
    assert!(m.volume > 0.0, "{what} outward winding");
    assert!(m.surface_area > 0.0);
    assert!(m.min_radius_ratio > 0.0 && m.min_radius_ratio <= 1.0);
    assert!(m.mean_radius_ratio >= m.min_radius_ratio && m.mean_radius_ratio <= 1.0);
    assert!(m.min_angle_deg > 0.0 && m.min_angle_deg <= 60.0);
    for k in 0..3 {
        assert!(m.bbox_min[k] < m.bbox_max[k], "{what} bbox axis {k}");
    }
}

// ------------------------------------------------------------- happy path

#[test]
fn box_happy_path_publishes_every_artifact() {
    let dir = scratch("box-happy");
    let mut db = AssetDb::new();
    let spec = DccLodBridgeSpec::new("crate_hero");
    let report = run_ok(&spec, &dir, &mut db);

    assert_eq!(report.schema, DCC_LOD_SCHEMA);
    assert_eq!(report.name, "crate_hero");
    assert_eq!(report.out_dir, dir.join("crate_hero"));
    assert_eq!(report.lods.len(), spec.lod_ratios.len() + 1);
    assert_eq!(report.preview_width, spec.preview_width);
    assert_eq!(report.preview_height, spec.preview_height);
    // 6 quads * 4^3 = 384 quads = 768 triangles.
    assert_eq!(report.base.triangle_count, 768);
    assert_eq!(report.lods[0].metrics.triangle_count, 768);
    check_closed(&report.base, "base");

    let roles: Vec<&str> = report.artifacts.iter().map(|a| a.role.as_str()).collect();
    assert_eq!(
        roles,
        [
            "base_mesh",
            "lod0",
            "lod1",
            "lod2",
            "lod3",
            "metrics_csv",
            "preview_png",
            "manifest"
        ]
    );
    assert_eq!(db.asset_count(), report.artifacts.len());
    let prefix = bridge_uri_prefix("crate_hero");
    for a in &report.artifacts {
        assert_eq!(a.uri, format!("{prefix}/{}", a.file));
        assert_eq!(a.path, report.out_dir.join(&a.file));
        let bytes = std::fs::read(&a.path).expect("artifact on disk");
        assert_eq!(bytes.len(), a.byte_len);
        assert_eq!(sha256_hex(&bytes), a.sha256);
        let rec = db.get_by_uri(&a.uri).expect("artifact published");
        assert_eq!(rec.id, a.asset_id);
        assert_eq!(rec.kind, a.kind);
        assert_eq!(rec.payload.as_slice(), bytes.as_slice());
        assert_eq!(rec.metadata.get("sha256"), Some(&a.sha256));
        assert_eq!(rec.metadata.get("role"), Some(&a.role));
        assert_eq!(
            rec.metadata.get("schema").map(String::as_str),
            Some(DCC_LOD_SCHEMA)
        );
        assert_eq!(
            rec.metadata.get("source").map(String::as_str),
            Some("subdivided_box")
        );
        let expected_kind = match a.file.rsplit('.').next() {
            Some("obj") => AssetKind::Mesh,
            Some("png") => AssetKind::Texture,
            _ => AssetKind::Generic,
        };
        assert_eq!(a.kind, expected_kind, "{}", a.file);
    }
    // Only the declared artifacts land in the job dir (no staging leftovers).
    let on_disk: BTreeSet<String> = std::fs::read_dir(&report.out_dir)
        .expect("job dir")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    let declared: BTreeSet<String> = report.artifacts.iter().map(|a| a.file.clone()).collect();
    assert_eq!(on_disk, declared);
    let siblings: Vec<_> = std::fs::read_dir(&dir)
        .expect("out dir")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(siblings, ["crate_hero"], "staging dir must be cleaned up");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn icosphere_happy_path_and_sculpt_stats() {
    let dir = scratch("ico-happy");
    let mut db = AssetDb::new();
    let spec = icosphere_spec("rock_sculpt");
    let report = run_ok(&spec, &dir, &mut db);
    assert_eq!(report.base.triangle_count, 20 * 64);
    assert_eq!(report.lods.len(), 5);
    let SculptStats {
        displaced_vertices,
        max_displacement,
        smoothing_iterations,
        smoothing_max_shift,
        welded_vertices,
        weld_removed_triangles,
    } = report.sculpt;
    assert!(displaced_vertices > report.base.vertex_count / 2);
    assert!(max_displacement > 0.0 && max_displacement <= 0.1 * 1.25 + 1e-12);
    assert_eq!(smoothing_iterations, spec.smoothing.iterations);
    assert!(smoothing_max_shift > 0.0);
    assert_eq!(welded_vertices, 0, "icosphere vertices are already shared");
    assert_eq!(weld_removed_triangles, 0);
    for l in &report.lods {
        check_closed(&l.metrics, &level_role(l));
    }
    let rec = db
        .get_by_uri(&report.artifact("lod0").expect("lod0").uri)
        .expect("lod0 record");
    assert_eq!(
        rec.metadata.get("source").map(String::as_str),
        Some("icosphere")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ------------------------------------------------------------- LOD chain

#[test]
fn lod_chain_is_monotonic_and_meets_target_ratios() {
    for spec in [
        DccLodBridgeSpec::new("mono_box"),
        icosphere_spec("mono_ico"),
    ] {
        let dir = scratch("mono");
        let mut db = AssetDb::new();
        let report = run_ok(&spec, &dir, &mut db);
        let n0 = report.lods[0].metrics.triangle_count;
        assert_eq!(report.lods[0].target_ratio, 1.0);
        assert_eq!(report.lods[0].achieved_ratio, 1.0);
        assert_eq!(report.lods[0].collapses, 0);
        for (i, pair) in report.lods.windows(2).enumerate() {
            let (prev, cur) = (&pair[0], &pair[1]);
            assert_eq!(cur.lod, i + 1);
            assert!(
                cur.metrics.triangle_count < prev.metrics.triangle_count,
                "LOD{} not reduced",
                cur.lod
            );
            assert!(cur.metrics.vertex_count < prev.metrics.vertex_count);
            assert_eq!(cur.target_ratio, spec.lod_ratios[i]);
            let expected_target = (spec.lod_ratios[i] * n0 as f64).floor() as usize;
            assert_eq!(cur.target_triangles, expected_target);
            assert!(cur.metrics.triangle_count <= cur.target_triangles);
            // A collapse removes exactly two triangles, so the target is hit tightly.
            assert!(cur.metrics.triangle_count + 2 > cur.target_triangles);
            assert!(cur.achieved_ratio <= cur.target_ratio + 1e-12);
            assert!(
                (cur.achieved_ratio - cur.metrics.triangle_count as f64 / n0 as f64).abs() < 1e-15
            );
            assert_eq!(
                cur.collapses * 2,
                prev.metrics.triangle_count - cur.metrics.triangle_count
            );
            assert!(cur.metrics.triangle_count >= spec.min_triangles);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn every_lod_stays_a_clean_closed_manifold_with_shape_preserved() {
    let dir = scratch("quality");
    let mut db = AssetDb::new();
    let spec = DccLodBridgeSpec {
        subdivision_level: 4,
        lod_ratios: vec![0.5, 0.2, 0.05],
        ..DccLodBridgeSpec::new("quality_box")
    };
    let report = run_ok(&spec, &dir, &mut db);
    assert_eq!(report.lods[0].metrics.triangle_count, 3072);
    let m0 = &report.lods[0].metrics;
    let diag = ((0..3)
        .map(|k| (m0.bbox_max[k] - m0.bbox_min[k]).powi(2))
        .sum::<f64>())
    .sqrt();
    for l in &report.lods {
        check_closed(&l.metrics, &level_role(l));
        assert!(
            (0.85..=1.1).contains(&l.volume_ratio),
            "LOD{} volume ratio {}",
            l.lod,
            l.volume_ratio
        );
        assert!((l.volume_ratio - l.metrics.volume / m0.volume).abs() < 1e-12);
        assert!(l.metrics.min_radius_ratio >= 0.02 - 1e-12 || l.lod == 0);
        assert!(
            l.metrics.mean_radius_ratio > 0.5,
            "LOD{} mean quality",
            l.lod
        );
        for k in 0..3 {
            assert!((l.metrics.bbox_min[k] - m0.bbox_min[k]).abs() < 0.1 * diag);
            assert!((l.metrics.bbox_max[k] - m0.bbox_max[k]).abs() < 0.1 * diag);
        }
        assert_eq!(l.positions.len(), l.metrics.vertex_count);
        assert_eq!(l.triangles.len(), l.metrics.triangle_count);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn aggressive_ratio_reaches_the_triangle_floor() {
    let dir = scratch("floor");
    let mut db = AssetDb::new();
    let spec = DccLodBridgeSpec {
        subdivision_level: 2,
        lod_ratios: vec![0.5, 0.1],
        min_triangles: MIN_TRIANGLE_FLOOR,
        preview_width: 3 * MIN_PANEL_WIDTH,
        preview_height: MIN_PREVIEW_DIM,
        ..DccLodBridgeSpec::new("floor_box")
    };
    let report = run_ok(&spec, &dir, &mut db);
    // 192 * 0.1 = 19.2 -> 19 -> 18 after paired collapses.
    assert_eq!(report.lods[2].target_triangles, 19);
    assert_eq!(report.lods[2].metrics.triangle_count, 18);
    check_closed(&report.lods[2].metrics, "floor LOD");
    let _ = std::fs::remove_dir_all(&dir);
}

// ------------------------------------------------------------- artifacts

#[test]
fn obj_files_round_trip_to_the_reported_meshes() {
    let dir = scratch("obj");
    let mut db = AssetDb::new();
    let report = run_ok(&DccLodBridgeSpec::new("obj_box"), &dir, &mut db);
    let base_text = std::fs::read_to_string(&report.artifact("base_mesh").expect("base").path)
        .expect("base obj");
    let (bv, bf) = parse_obj(&base_text);
    assert_eq!(bv.len(), report.base.vertex_count);
    assert_eq!(bf.len(), report.base.triangle_count);
    for l in &report.lods {
        let a = report.artifact(&level_role(l)).expect("lod artifact");
        assert_eq!(a.file, format!("lod{}.obj", l.lod));
        let text = std::fs::read_to_string(&a.path).expect("lod obj");
        assert!(text.starts_with(&format!("# {DCC_LOD_SCHEMA}\n")));
        assert!(
            !text.contains("-0.000000000 "),
            "negative zero must be normalized"
        );
        let (v, f) = parse_obj(&text);
        assert_eq!(v.len(), l.positions.len());
        assert_eq!(f.len(), l.triangles.len());
        for (p, q) in v.iter().zip(&l.positions) {
            for k in 0..3 {
                assert!((p[k] - q[k]).abs() <= 1e-9);
            }
        }
        for (t, u) in f.iter().zip(&l.triangles) {
            for k in 0..3 {
                assert!(t[k] >= 1 && t[k] <= v.len());
                assert_eq!(t[k] - 1, u[k] as usize);
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn metrics_csv_has_one_row_per_lod() {
    let dir = scratch("csv");
    let mut db = AssetDb::new();
    let report = run_ok(&icosphere_spec("csv_ico"), &dir, &mut db);
    let text =
        std::fs::read_to_string(&report.artifact("metrics_csv").expect("csv").path).expect("csv");
    let mut lines = text.lines();
    assert_eq!(lines.next(), Some(METRICS_CSV_HEADER));
    let columns = METRICS_CSV_HEADER.split(',').count();
    let rows: Vec<Vec<&str>> = lines.map(|l| l.split(',').collect()).collect();
    assert_eq!(rows.len(), report.lods.len());
    for (row, l) in rows.iter().zip(&report.lods) {
        assert_eq!(row.len(), columns);
        assert_eq!(row[0], l.lod.to_string());
        assert_eq!(row[2], l.target_triangles.to_string());
        assert_eq!(row[3], l.metrics.triangle_count.to_string());
        assert_eq!(row[4], l.metrics.vertex_count.to_string());
        assert_eq!(row[14], "true");
        assert_eq!(row[15], "true");
        assert_eq!(row[16], "2");
        let ratio: f64 = row[6].parse().expect("ratio");
        assert!((ratio - l.achieved_ratio).abs() < 1e-6);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn manifest_json_describes_the_chain_and_hashes() {
    let dir = scratch("manifest");
    let mut db = AssetDb::new();
    let spec = DccLodBridgeSpec::new("manifest_box");
    let report = run_ok(&spec, &dir, &mut db);
    let text = std::fs::read_to_string(&report.artifact("manifest").expect("manifest").path)
        .expect("manifest");
    let root = parse_json(&text).expect("manifest parses");
    let obj = root.as_object().expect("object");
    assert_eq!(
        obj.get("schema"),
        Some(&JsonValue::String(DCC_LOD_SCHEMA.into()))
    );
    assert_eq!(
        obj.get("uri_prefix"),
        Some(&JsonValue::String(format!("{URI_PREFIX}/manifest_box")))
    );
    let Some(JsonValue::Array(lods)) = obj.get("lods") else {
        panic!("lods array");
    };
    assert_eq!(lods.len(), report.lods.len());
    for (entry, l) in lods.iter().zip(&report.lods) {
        let e = entry.as_object().expect("lod object");
        let a = report.artifact(&level_role(l)).expect("artifact");
        assert_eq!(e.get("sha256"), Some(&JsonValue::String(a.sha256.clone())));
        assert_eq!(e.get("file"), Some(&JsonValue::String(a.file.clone())));
        assert_eq!(e.get("lod"), Some(&JsonValue::Int(l.lod as i64)));
        let metrics = e
            .get("metrics")
            .and_then(JsonValue::as_object)
            .expect("metrics");
        assert_eq!(
            metrics.get("triangles"),
            Some(&JsonValue::Int(l.metrics.triangle_count as i64))
        );
        assert_eq!(metrics.get("watertight"), Some(&JsonValue::Bool(true)));
    }
    let arts = obj
        .get("artifacts")
        .and_then(JsonValue::as_object)
        .expect("artifacts");
    let expected: BTreeSet<&str> = report
        .artifacts
        .iter()
        .filter(|a| a.role != "manifest")
        .map(|a| a.role.as_str())
        .collect();
    assert_eq!(
        arts.keys().map(String::as_str).collect::<BTreeSet<_>>(),
        expected
    );
    for a in report.artifacts.iter().filter(|a| a.role != "manifest") {
        let e = arts
            .get(&a.role)
            .and_then(JsonValue::as_object)
            .expect("entry");
        assert_eq!(e.get("sha256"), Some(&JsonValue::String(a.sha256.clone())));
        assert_eq!(e.get("uri"), Some(&JsonValue::String(a.uri.clone())));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn preview_png_shows_shaded_and_wireframe_panels() {
    let dir = scratch("png");
    let mut db = AssetDb::new();
    let spec = DccLodBridgeSpec::new("png_box");
    let report = run_ok(&spec, &dir, &mut db);
    let bytes = std::fs::read(&report.artifact("preview_png").expect("png").path).expect("png");
    let png = decode_png_raw(&bytes, &DecodeLimits::standard_4k()).expect("PNG decodes");
    assert_eq!(
        (png.width, png.height),
        (spec.preview_width, spec.preview_height)
    );
    let (w, h) = (png.width as usize, png.height as usize);
    let channels = png.data.len() / (w * h);
    assert!(channels == 3 || channels == 4);
    let px = |x: usize, y: usize| {
        let i = (y * w + x) * channels;
        [png.data[i], png.data[i + 1], png.data[i + 2]]
    };
    let background = px(0, 0);
    let panels = report.lods.len();
    let pw = w / panels;
    for p in 0..panels {
        let mut shaded = 0;
        let mut wire = 0;
        for y in 0..h {
            for x in p * pw + 1..(p + 1) * pw {
                let c = px(x, y);
                if c == background || c == [70, 74, 84] {
                    continue;
                }
                if y < h / 2 {
                    shaded += 1;
                } else if c == [110, 220, 160] {
                    wire += 1;
                }
            }
        }
        assert!(shaded > pw * h / 20, "panel {p} shaded coverage {shaded}");
        assert!(wire > pw, "panel {p} wireframe coverage {wire}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

// --------------------------------------------------- AssetDb dependencies

#[test]
fn asset_db_dependency_edges_link_the_chain() {
    let dir = scratch("deps");
    let mut db = AssetDb::new();
    let report = run_ok(&DccLodBridgeSpec::new("deps_box"), &dir, &mut db);
    let id = |role: &str| report.artifact(role).expect(role).asset_id;
    assert_eq!(db.dependencies(id("lod0")), vec![id("base_mesh")]);
    for l in report.lods.iter().skip(1) {
        assert_eq!(
            db.dependencies(id(&level_role(l))),
            vec![id(&format!("lod{}", l.lod - 1))]
        );
    }
    let lod_ids: BTreeSet<_> = report.lods.iter().map(|l| id(&level_role(l))).collect();
    for role in ["metrics_csv", "preview_png"] {
        let deps: BTreeSet<_> = db.dependencies(id(role)).into_iter().collect();
        assert_eq!(deps, lod_ids, "{role}");
    }
    let manifest_deps: BTreeSet<_> = db.dependencies(id("manifest")).into_iter().collect();
    let others: BTreeSet<_> = report
        .artifacts
        .iter()
        .filter(|a| a.role != "manifest")
        .map(|a| a.asset_id)
        .collect();
    assert_eq!(manifest_deps, others);
    // Changing the base invalidates everything downstream.
    let downstream: BTreeSet<_> = db
        .transitive_dependents(id("base_mesh"))
        .into_iter()
        .collect();
    for a in report.artifacts.iter().filter(|a| a.role != "base_mesh") {
        assert!(
            downstream.contains(&a.asset_id),
            "{} not downstream",
            a.role
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

// ----------------------------------------------------------- determinism

#[test]
fn runs_are_deterministic_across_output_dirs() {
    for spec in [DccLodBridgeSpec::new("det_box"), icosphere_spec("det_ico")] {
        let (d1, d2) = (scratch("det-a"), scratch("det-b"));
        let (mut db1, mut db2) = (AssetDb::new(), AssetDb::new());
        let r1 = run_ok(&spec, &d1, &mut db1);
        let r2 = run_ok(&spec, &d2, &mut db2);
        assert_eq!(r1.lods, r2.lods);
        assert_eq!(r1.base, r2.base);
        assert_eq!(r1.sculpt, r2.sculpt);
        assert_eq!(r1.artifacts.len(), r2.artifacts.len());
        for (a, b) in r1.artifacts.iter().zip(&r2.artifacts) {
            let DccLodArtifact {
                role,
                file,
                uri,
                asset_id,
                kind,
                sha256,
                byte_len,
                ..
            } = a;
            assert_eq!(
                (role, file, uri, asset_id, kind, sha256, byte_len),
                (
                    &b.role,
                    &b.file,
                    &b.uri,
                    &b.asset_id,
                    &b.kind,
                    &b.sha256,
                    &b.byte_len
                )
            );
            assert_eq!(
                std::fs::read(&a.path).expect("a"),
                std::fs::read(&b.path).expect("b")
            );
        }
        let _ = std::fs::remove_dir_all(&d1);
        let _ = std::fs::remove_dir_all(&d2);
    }
}

#[test]
fn rerun_in_place_is_idempotent_and_seed_changes_output() {
    let dir = scratch("rerun");
    let mut db = AssetDb::new();
    let spec = DccLodBridgeSpec::new("rerun_box");
    let r1 = run_ok(&spec, &dir, &mut db);
    let count = db.asset_count();
    let r2 = run_ok(&spec, &dir, &mut db);
    assert_eq!(db.asset_count(), count);
    for (a, b) in r1.artifacts.iter().zip(&r2.artifacts) {
        assert_eq!(a.asset_id, b.asset_id);
        assert_eq!(a.sha256, b.sha256);
        assert_eq!(db.get(a.asset_id).expect("record").version, 1);
    }

    let reseeded = DccLodBridgeSpec {
        sculpt: SculptSpec {
            seed: spec.sculpt.seed + 1,
            ..spec.sculpt
        },
        ..spec.clone()
    };
    let r3 = run_ok(&reseeded, &dir, &mut db);
    assert_eq!(db.asset_count(), count);
    assert_eq!(
        r3.artifact("base_mesh").expect("base").sha256,
        r1.artifact("base_mesh").expect("base").sha256,
        "the procedural base does not depend on the sculpt seed"
    );
    assert_ne!(
        r3.artifact("lod0").expect("lod0").sha256,
        r1.artifact("lod0").expect("lod0").sha256
    );
    let rec = db
        .get(r3.artifact("lod0").expect("lod0").asset_id)
        .expect("rec");
    assert_eq!(rec.version, 2, "lod0 was updated in place");
    let on_disk = std::fs::read(&r3.artifact("lod0").expect("lod0").path).expect("lod0");
    assert_eq!(
        sha256_hex(&on_disk),
        r3.artifact("lod0").expect("lod0").sha256
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn unsculpted_unsmoothed_lod0_equals_the_base_mesh() {
    let dir = scratch("plain");
    let mut db = AssetDb::new();
    let spec = DccLodBridgeSpec {
        sculpt: SculptSpec {
            amplitude: 0.0,
            frequency: 1.0,
            seed: 0,
        },
        smoothing: SmoothingSpec {
            iterations: 0,
            lambda: 0.5,
            mu: -0.53,
        },
        weld_epsilon: 0.0,
        ..DccLodBridgeSpec::new("plain_box")
    };
    let report = run_ok(&spec, &dir, &mut db);
    assert_eq!(report.sculpt.displaced_vertices, 0);
    assert_eq!(report.sculpt.max_displacement, 0.0);
    assert_eq!(report.sculpt.smoothing_max_shift, 0.0);
    assert_eq!(report.lods[0].metrics, report.base);
    let _ = std::fs::remove_dir_all(&dir);
}

// --------------------------------------------------------- spec rejection

#[test]
fn rejects_out_of_range_subdivision_and_budgets() {
    expect_invalid_spec(
        &DccLodBridgeSpec {
            subdivision_level: MAX_SUBDIVISION_LEVEL + 1,
            ..DccLodBridgeSpec::new("x")
        },
        "subdivision_level",
    );
    match expect_err(&DccLodBridgeSpec {
        subdivision_level: 5,
        max_triangles: 10_000,
        ..DccLodBridgeSpec::new("x")
    }) {
        DccLodBridgeError::TriangleBudget { requested, budget } => {
            assert_eq!((requested, budget), (12 * 1024, 10_000));
        }
        other => panic!("expected TriangleBudget, got {other:?}"),
    }
    expect_invalid_spec(
        &DccLodBridgeSpec {
            max_triangles: MAX_TRIANGLE_BUDGET + 1,
            ..DccLodBridgeSpec::new("x")
        },
        "max_triangles",
    );
    expect_invalid_spec(
        &DccLodBridgeSpec {
            max_triangles: MIN_TRIANGLE_FLOOR - 1,
            ..DccLodBridgeSpec::new("x")
        },
        "max_triangles",
    );
    expect_invalid_spec(
        &DccLodBridgeSpec {
            min_triangles: MIN_TRIANGLE_FLOOR - 1,
            ..DccLodBridgeSpec::new("x")
        },
        "min_triangles",
    );
    expect_invalid_spec(
        &DccLodBridgeSpec {
            min_triangles: 30_000,
            ..DccLodBridgeSpec::new("x")
        },
        "min_triangles",
    );
    // 768 * 0.125 = 96 < 100.
    expect_invalid_spec(
        &DccLodBridgeSpec {
            min_triangles: 100,
            ..DccLodBridgeSpec::new("x")
        },
        "below min_triangles",
    );
}

#[test]
fn rejects_bad_lod_ratios() {
    let cases: [(Vec<f64>, &str); 8] = [
        (vec![], "lod_ratios"),
        (vec![0.5; MAX_LOD_LEVELS + 1], "lod_ratios"),
        (vec![0.5, 0.5], "strictly below"),
        (vec![0.3, 0.6], "strictly below"),
        (vec![1.0], "outside (0, 1)"),
        (vec![0.0], "outside (0, 1)"),
        (vec![f64::NAN], "outside (0, 1)"),
        (vec![0.5, f64::INFINITY], "outside (0, 1)"),
    ];
    for (ratios, needle) in cases {
        expect_invalid_spec(
            &DccLodBridgeSpec {
                lod_ratios: ratios,
                ..DccLodBridgeSpec::new("x")
            },
            needle,
        );
    }
    // Distinct ratios that floor to the same target are refused too.
    expect_invalid_spec(
        &DccLodBridgeSpec {
            subdivision_level: 0,
            min_triangles: MIN_TRIANGLE_FLOOR,
            lod_ratios: vec![0.9, 0.88],
            ..DccLodBridgeSpec::new("x")
        },
        "does not reduce",
    );
}

#[test]
fn rejects_bad_smoothing_sculpt_and_weld_parameters() {
    let base = DccLodBridgeSpec::new("x");
    let smoothing = |iterations, lambda, mu| DccLodBridgeSpec {
        smoothing: SmoothingSpec {
            iterations,
            lambda,
            mu,
        },
        ..base.clone()
    };
    expect_invalid_spec(
        &smoothing(MAX_SMOOTH_ITERATIONS + 1, 0.5, -0.53),
        "iterations",
    );
    expect_invalid_spec(&smoothing(4, 0.0, -0.53), "lambda");
    expect_invalid_spec(&smoothing(4, 1.0, -0.53), "lambda");
    expect_invalid_spec(&smoothing(4, f64::NAN, -0.53), "lambda");
    expect_invalid_spec(&smoothing(4, 0.5, -0.4), "mu");
    expect_invalid_spec(&smoothing(4, 0.5, 0.1), "mu");
    expect_invalid_spec(&smoothing(4, 0.5, -1.5), "mu");
    expect_invalid_spec(&smoothing(4, 0.5, f64::NEG_INFINITY), "mu");

    let sculpt = |amplitude, frequency| DccLodBridgeSpec {
        sculpt: SculptSpec {
            amplitude,
            frequency,
            seed: 1,
        },
        ..base.clone()
    };
    expect_invalid_spec(&sculpt(-0.01, 4.0), "amplitude");
    expect_invalid_spec(&sculpt(MAX_SCULPT_AMPLITUDE * 2.0, 4.0), "amplitude");
    expect_invalid_spec(&sculpt(f64::NAN, 4.0), "amplitude");
    expect_invalid_spec(&sculpt(0.1, 0.0), "frequency");
    expect_invalid_spec(&sculpt(0.1, MAX_SCULPT_FREQUENCY + 1.0), "frequency");
    expect_invalid_spec(&sculpt(0.1, f64::INFINITY), "frequency");

    for eps in [-1e-9, MAX_WELD_EPSILON * 2.0, f64::NAN, f64::INFINITY] {
        expect_invalid_spec(
            &DccLodBridgeSpec {
                weld_epsilon: eps,
                ..base.clone()
            },
            "weld_epsilon",
        );
    }
}

#[test]
fn rejects_bad_shape_dimensions_and_preview_sizes() {
    for (w, h, d) in [
        (f64::NAN, 1.0, 1.0),
        (1.0, f64::INFINITY, 1.0),
        (1.0, 1.0, -1.0),
        (1.0, 0.0, 1.0),
        (MIN_DIMENSION / 2.0, 1.0, 1.0),
        (MAX_DIMENSION * 2.0, 1.0, 1.0),
    ] {
        expect_invalid_spec(
            &DccLodBridgeSpec {
                base: DccBaseShape::SubdividedBox {
                    width: w,
                    height: h,
                    depth: d,
                },
                ..DccLodBridgeSpec::new("x")
            },
            "outside",
        );
    }
    for radius in [f64::NAN, -1.0, f64::INFINITY] {
        expect_invalid_spec(
            &DccLodBridgeSpec {
                base: DccBaseShape::Icosphere { radius },
                ..DccLodBridgeSpec::new("x")
            },
            "radius",
        );
    }
    for (w, h) in [
        (MIN_PREVIEW_DIM - 1, 256),
        (512, MIN_PREVIEW_DIM - 1),
        (MAX_PREVIEW_DIM + 1, 256),
        (512, MAX_PREVIEW_DIM + 1),
    ] {
        expect_invalid_spec(
            &DccLodBridgeSpec {
                preview_width: w,
                preview_height: h,
                ..DccLodBridgeSpec::new("x")
            },
            "preview_",
        );
    }
    // Four panels need at least 4 * MIN_PANEL_WIDTH pixels.
    expect_invalid_spec(
        &DccLodBridgeSpec {
            preview_width: 4 * MIN_PANEL_WIDTH - 1,
            ..DccLodBridgeSpec::new("x")
        },
        "LOD panels",
    );
}

// ------------------------------------------------------------ path safety

#[test]
fn rejects_unsafe_names() {
    let long = "a".repeat(MAX_NAME_LEN + 1);
    for name in [
        "",
        "../escape",
        "..",
        ".hidden",
        "a/b",
        "a\\b",
        "/etc/passwd",
        "C:evil",
        "tab\tname",
        "nul\0byte",
        "new\nline",
        "-flag",
        "CON",
        "lpt1",
        "space name",
        "ünïcode",
        long.as_str(),
    ] {
        assert!(
            matches!(
                validate_bridge_name(name),
                Err(DccLodBridgeError::InvalidName(_))
            ),
            "{name:?} accepted"
        );
        assert!(
            matches!(
                expect_err(&DccLodBridgeSpec::new(name)),
                DccLodBridgeError::InvalidName(_)
            ),
            "{name:?} accepted by the bridge"
        );
    }
    let max = "z".repeat(MAX_NAME_LEN);
    for ok in ["a", "LOD_chain-01", max.as_str(), "console"] {
        validate_bridge_name(ok).expect("valid name");
    }
    assert_eq!(bridge_uri_prefix("abc"), format!("{URI_PREFIX}/abc"));
}

#[test]
fn rejects_unsafe_output_dirs() {
    let base = scratch("outdir");
    let spec = DccLodBridgeSpec::new("outdir_box");
    for bad in [
        PathBuf::new(),
        base.join("..").join("escape"),
        base.join("a").join("..").join("b"),
        base.join("ctl\u{1}dir"),
        base.join("new\nline"),
    ] {
        let mut db = AssetDb::new();
        let err = run_dcc_lod_bridge(&spec, &bad, &mut db).expect_err("unsafe out_dir");
        assert!(
            matches!(err, DccLodBridgeError::InvalidOutputDir(_)),
            "{bad:?}: {err:?}"
        );
        assert_eq!(db.asset_count(), 0);
    }
    assert_eq!(
        std::fs::read_dir(&base).expect("base").count(),
        0,
        "nothing written"
    );
    // A trailing separator is fine and resolves to the same job dir.
    let mut db = AssetDb::new();
    let mut trailing = base.clone().into_os_string();
    trailing.push("/nested/");
    let report = run_ok(&spec, Path::new(&trailing), &mut db);
    assert_eq!(report.out_dir, base.join("nested").join("outdir_box"));
    assert!(report.out_dir.join("lod0.obj").is_file());
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn out_dir_that_is_a_file_is_refused_without_side_effects() {
    let base = scratch("filedir");
    let file = base.join("not_a_dir");
    std::fs::write(&file, b"keep").expect("write");
    let mut db = AssetDb::new();
    let err = run_dcc_lod_bridge(&DccLodBridgeSpec::new("f"), &file, &mut db)
        .expect_err("file as out_dir");
    assert!(matches!(err, DccLodBridgeError::Io { .. }), "{err:?}");
    assert_eq!(db.asset_count(), 0);
    assert_eq!(std::fs::read(&file).expect("read"), b"keep");
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn non_regular_artifact_target_aborts_before_touching_previous_run() {
    let dir = scratch("squat");
    let mut db = AssetDb::new();
    let spec = DccLodBridgeSpec::new("squat_box");
    let first = run_ok(&spec, &dir, &mut db);
    let snapshot: Vec<(PathBuf, Vec<u8>)> = first
        .artifacts
        .iter()
        .map(|a| (a.path.clone(), std::fs::read(&a.path).expect("read")))
        .collect();
    let png = first.artifact("preview_png").expect("png").path.clone();
    std::fs::remove_file(&png).expect("rm png");
    std::fs::create_dir(&png).expect("squat png path with a dir");

    let reseeded = DccLodBridgeSpec {
        sculpt: SculptSpec {
            seed: 99,
            ..spec.sculpt
        },
        ..spec.clone()
    };
    let before = db.asset_count();
    let versions: Vec<u64> = first
        .artifacts
        .iter()
        .map(|a| db.get(a.asset_id).expect("rec").version)
        .collect();
    let err = run_dcc_lod_bridge(&reseeded, &dir, &mut db).expect_err("squatted target");
    assert!(matches!(err, DccLodBridgeError::Io { .. }), "{err:?}");
    assert_eq!(db.asset_count(), before);
    for (a, v) in first.artifacts.iter().zip(versions) {
        assert_eq!(
            db.get(a.asset_id).expect("rec").version,
            v,
            "db rolled back"
        );
    }
    for (path, bytes) in &snapshot {
        if *path == png {
            continue;
        }
        assert_eq!(
            &std::fs::read(path).expect("read"),
            bytes,
            "{path:?} untouched"
        );
    }
    let leftovers: Vec<_> = std::fs::read_dir(&dir)
        .expect("dir")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(leftovers, ["squat_box"], "no staging leftovers");
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
mod symlinks {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn symlinked_out_dir_is_refused() {
        let base = scratch("sym-out");
        let real = base.join("real");
        std::fs::create_dir(&real).expect("real");
        let link = base.join("link");
        symlink(&real, &link).expect("symlink");
        for path in [link.clone(), link.join(""), link.join(".")] {
            let mut db = AssetDb::new();
            let err = run_dcc_lod_bridge(&DccLodBridgeSpec::new("sym"), &path, &mut db)
                .expect_err("symlinked out_dir");
            assert!(
                matches!(err, DccLodBridgeError::Io { .. }),
                "{path:?}: {err:?}"
            );
            assert_eq!(db.asset_count(), 0);
        }
        assert_eq!(std::fs::read_dir(&real).expect("real").count(), 0);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn symlinked_job_dir_is_refused() {
        let base = scratch("sym-job");
        let elsewhere = base.join("elsewhere");
        std::fs::create_dir(&elsewhere).expect("elsewhere");
        let out = base.join("out");
        std::fs::create_dir(&out).expect("out");
        symlink(&elsewhere, out.join("job")).expect("symlink");
        let mut db = AssetDb::new();
        let err = run_dcc_lod_bridge(&DccLodBridgeSpec::new("job"), &out, &mut db)
            .expect_err("symlinked job dir");
        assert!(matches!(err, DccLodBridgeError::Io { .. }), "{err:?}");
        assert_eq!(db.asset_count(), 0);
        assert_eq!(std::fs::read_dir(&elsewhere).expect("elsewhere").count(), 0);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn symlinked_artifact_target_is_refused_and_target_untouched() {
        let dir = scratch("sym-file");
        let mut db = AssetDb::new();
        let spec = DccLodBridgeSpec::new("symfile");
        let first = run_ok(&spec, &dir, &mut db);
        let victim = dir.join("victim.txt");
        std::fs::write(&victim, b"precious").expect("victim");
        let lod1 = first.artifact("lod1").expect("lod1").path.clone();
        std::fs::remove_file(&lod1).expect("rm lod1");
        symlink(&victim, &lod1).expect("symlink");
        let before = db.asset_count();
        let err = run_dcc_lod_bridge(&spec, &dir, &mut db).expect_err("symlinked artifact");
        assert!(matches!(err, DccLodBridgeError::Io { .. }), "{err:?}");
        assert_eq!(db.asset_count(), before);
        assert_eq!(std::fs::read(&victim).expect("victim"), b"precious");
        assert!(
            std::fs::symlink_metadata(&lod1)
                .expect("lod1")
                .file_type()
                .is_symlink()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn error_messages_are_descriptive() {
    let errs = [
        DccLodBridgeError::InvalidName("n".into()),
        DccLodBridgeError::InvalidSpec("s".into()),
        DccLodBridgeError::InvalidOutputDir("o".into()),
        DccLodBridgeError::TriangleBudget {
            requested: 10,
            budget: 5,
        },
        DccLodBridgeError::Geometry("g".into()),
        DccLodBridgeError::LodTarget {
            lod: 2,
            target: 10,
            reached: 12,
        },
        DccLodBridgeError::Quality("q".into()),
        DccLodBridgeError::Render("r".into()),
        DccLodBridgeError::Io {
            path: "p".into(),
            message: "m".into(),
        },
        DccLodBridgeError::AssetDb("a".into()),
    ];
    let texts: BTreeSet<String> = errs.iter().map(ToString::to_string).collect();
    assert_eq!(texts.len(), errs.len());
    assert!(texts.iter().all(|t| !t.is_empty()));
    let e: &dyn std::error::Error = &errs[0];
    assert!(e.to_string().contains("invalid bridge name"));
}

#[test]
fn spec_helpers_predict_lod_targets() {
    let spec = DccLodBridgeSpec::new("helpers");
    spec.validate().expect("default spec valid");
    assert_eq!(spec.lod0_triangle_estimate().expect("estimate"), 768);
    assert_eq!(
        spec.lod_targets(768).expect("targets"),
        vec![768, 384, 192, 96]
    );
    assert_eq!(spec.base.kind_id(), "subdivided_box");
    assert_eq!(icosphere_spec("i").base.kind_id(), "icosphere");
    assert_eq!(
        icosphere_spec("i")
            .lod0_triangle_estimate()
            .expect("estimate"),
        1280
    );
}
