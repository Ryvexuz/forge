//! Check failure, retry and independently regenerated outputs with real artifacts.
use crate::scratch;
use asset_db::{AssetDb, AssetKind, sha256_hex};
use desktop_studio::adaptive_render_bridge::{
    AdaptiveRenderBridgeError, AdaptiveRenderBridgeReport, AdaptiveRenderBridgeSpec,
    run_adaptive_render_bridge,
};
use foundation::json::parse_json;
use mediaio::{limits::DecodeLimits, png::decode_png};
use raster::histogram::Histogram;
use std::{
    fs,
    path::{Path, PathBuf},
};

fn check_outputs(
    spec: &AdaptiveRenderBridgeSpec,
    report: &AdaptiveRenderBridgeReport,
    db: &AssetDb,
) {
    assert_eq!(report.artifacts.len(), 3);
    for art in &report.artifacts {
        let bytes = fs::read(&art.path).unwrap();
        let record = db.get_by_uri(&art.uri).unwrap();
        assert_eq!(record.id, art.asset_id);
        assert_eq!(record.metadata["role"], art.role);
        assert_eq!(record.metadata["sha256"], art.sha256);
        assert_eq!(sha256_hex(&bytes), art.sha256);
        assert!(bytes == record.payload.as_slice());
    }
    let read = |role| fs::read(&report.artifact(role).unwrap().path).unwrap();
    let preview = decode_png(&read("preview"), &DecodeLimits::standard_4k()).unwrap();
    assert_eq!((preview.width, preview.height), (spec.width, spec.height));
    let hist = Histogram::from_rgba8_luma(&preview.data).unwrap();
    assert_eq!(
        hist.min_max(),
        (report.histogram.min_luma, report.histogram.max_luma)
    );
    assert_eq!(hist.mean(), report.histogram.mean_luma);
    let telemetry = String::from_utf8(read("telemetry")).unwrap();
    assert_eq!(telemetry, report.telemetry_json);
    let json = parse_json(&telemetry).unwrap();
    let cut = json.get("clusters").unwrap().as_array().unwrap();
    assert_eq!(cut.len(), spec.clusters.len());
    let mut seen = std::collections::BTreeSet::new();
    let mut total = 0;
    for (node, reported) in cut.iter().zip(&report.clusters) {
        let index = node.get("original_index").unwrap().as_usize().unwrap();
        assert!(seen.insert(index));
        let lod = node.get("budgeted_lod").unwrap().as_usize().unwrap();
        let triangles = spec.clusters[index].lod_levels[lod].triangle_count;
        assert_eq!(
            node.get("budgeted_triangles").unwrap().as_u64(),
            Some(triangles)
        );
        assert_eq!(
            (
                reported.original_index,
                reported.budgeted_lod,
                reported.budgeted_triangles
            ),
            (index, lod, triangles)
        );
        total += triangles;
    }
    assert_eq!(seen.len(), spec.clusters.len());
    assert_eq!(total, report.total_budgeted_triangles);
    assert!(total <= spec.triangle_budget);
    assert_eq!(
        json.get("triangle_budget").unwrap().as_u64(),
        Some(spec.triangle_budget)
    );
    assert_eq!(read("manifest"), report.manifest_json.as_bytes());
}
struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn exercise(block: impl FnOnce(&Path, &mut dyn FnMut())) {
    let root = Scratch(scratch::create_dir(
        env!("CARGO_TARGET_TMPDIR"),
        "raster-rollback",
    ));
    let out = root.0.join("published");
    let mut spec = AdaptiveRenderBridgeSpec {
        width: 48,
        height: 32,
        tile_size: 16,
        spp: 1,
        triangle_budget: 50_000,
        max_pixel_error: 0.05,
        ..AdaptiveRenderBridgeSpec::demo("cut")
    };
    let mut db = AssetDb::new();
    let note = db.upsert(
        "notes://draft",
        AssetKind::Generic,
        b"user".to_vec(),
        Default::default(),
    );
    let first = run_adaptive_render_bridge(&spec, &out, &mut db).unwrap();
    check_outputs(&spec, &first, &db);
    let original = spec.clone();
    let last = &first.artifacts.last().unwrap().path;
    let path = last.with_file_name("notes");
    fs::write(&path, b"keep").unwrap();
    let events = db.subscribe("rollback", None);
    let before = db.clone();
    spec.triangle_budget = 400;
    spec.exposure = 1.25;
    let mut denied = false;
    block(last, &mut || {
        let result = run_adaptive_render_bridge(&spec, &out, &mut db);
        assert!(matches!(result, Err(AdaptiveRenderBridgeError::Io { .. })));
        denied = true;
    });
    assert!(denied);
    assert!(db.records().eq(before.records()));
    for record in before.records() {
        assert_eq!(db.dependencies(record.id), before.dependencies(record.id));
    }
    assert!(db.drain_events(events).is_empty());
    assert_eq!(fs::read(&path).unwrap(), b"keep");
    check_outputs(&original, &first, &db);
    let retry = run_adaptive_render_bridge(&spec, &out, &mut db).unwrap();
    check_outputs(&spec, &retry, &db);
    assert_ne!(
        retry.total_budgeted_triangles,
        first.total_budgeted_triangles
    );
    assert_ne!(first.artifacts[0].sha256, retry.artifacts[0].sha256);
    assert_eq!(db.get(note), before.get(note));
    assert!(!db.drain_events(events).is_empty());
    assert_eq!(fs::read(&path).unwrap(), b"keep");
    assert!(
        !fs::read_dir(&out).unwrap().any(|e| e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("."))
    );
    let mut clean_db = AssetDb::new();
    let clean =
        run_adaptive_render_bridge(&spec, &root.0.join("independent"), &mut clean_db).unwrap();
    check_outputs(&spec, &clean, &clean_db);
    assert_eq!(retry.clusters, clean.clusters);
    assert_eq!(retry.histogram, clean.histogram);
    assert_eq!(retry.tile_dispatch_order, clean.tile_dispatch_order);
    for (actual, reference) in retry.artifacts.iter().zip(&clean.artifacts) {
        assert_eq!(actual.role, reference.role);
        assert_eq!(actual.sha256, reference.sha256);
        assert!(fs::read(&actual.path).unwrap() == fs::read(&reference.path).unwrap());
    }
}
#[test]
fn occupied_last_member_keeps_the_prior_set_and_retries() {
    exercise(|last, update| {
        let held = last.with_extension("held");
        fs::rename(last, &held).unwrap();
        fs::create_dir(last).unwrap();
        let other = last.join("unrelated");
        fs::write(&other, b"keep").unwrap();
        update();
        assert_eq!(fs::read(&other).unwrap(), b"keep");
        fs::rename(last, last.with_extension("foreign")).unwrap();
        fs::rename(held, last).unwrap();
    });
}
#[cfg(unix)]
#[test]
fn read_only_output_refuses_update_and_retries() {
    use std::os::unix::fs::PermissionsExt;
    exercise(|last, update| {
        let output = last.parent().unwrap();
        let permissions = output.metadata().unwrap().permissions();
        fs::set_permissions(output, fs::Permissions::from_mode(0o555)).unwrap();
        update();
        fs::set_permissions(output, permissions).unwrap();
    });
}
#[cfg(windows)]
#[test]
fn in_use_final_member_rolls_back_the_earlier_installs_and_retries() {
    use std::os::windows::fs::OpenOptionsExt;
    exercise(|last, update| {
        let open = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(last)
            .unwrap();
        update();
        drop(open);
    });
}
