//! Exercise real publication failures, then compare the repaired files and
//! DB against a clean independent run using the same changed inputs.
use crate::scratch;

use asset_db::{AssetDb, AssetKind, sha256_hex};
use cam::{ToolMove, parse_gcode_rs274};
use desktop_studio::gis_cam_bridge::{
    GisCamBridgeError as Error, GisCamBridgeReport as Report, GisCamBridgeSpec as Spec,
    TerrainSource, run_gis_cam_bridge as run,
};
use foundation::json::parse_json;
use std::{
    fs,
    path::{Path, PathBuf},
};

struct Folder(PathBuf);
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn outputs(spec: &Spec, report: &Report, db: &AssetDb) {
    assert_eq!(report.artifacts.len(), 4);
    for artifact in &report.artifacts {
        let bytes = fs::read(&artifact.path).unwrap();
        let entry = db.get_by_uri(&artifact.uri).unwrap();
        assert_eq!(entry.id, artifact.asset_id);
        assert_eq!(entry.payload.as_slice(), bytes.as_slice());
        assert_eq!(artifact.byte_len, bytes.len());
        assert_eq!(artifact.sha256, sha256_hex(&bytes));
    }
    let manifest = report.artifact("manifest").unwrap();
    let manifest_text = fs::read_to_string(&manifest.path).unwrap();
    assert_eq!(manifest_text, report.manifest_json);
    parse_json(&manifest_text).unwrap();
    let deps = db.dependencies(manifest.asset_id);
    assert_eq!(deps.len(), 3);
    for artifact in &report.artifacts[..3] {
        assert!(deps.contains(&artifact.asset_id));
        assert!(manifest_text.contains(&artifact.sha256));
    }
    // The explicit north-up ramp spans 40 m over five rows.
    let elevations =
        parse_json(&fs::read_to_string(&report.artifact("elevation").unwrap().path).unwrap())
            .unwrap();
    let range = elevations.get("elevation_m").unwrap();
    for (key, expected) in [("min", 100.0), ("max", 140.0), ("mean", 120.0)] {
        assert_eq!(range.get(key).unwrap().as_f64(), Some(expected));
    }
    let scale = 64.0 / (5.0 * 25.0);
    let relief = 40.0 * scale * spec.vertical_exaggeration;
    assert!((report.model.scale_mm_per_m - scale).abs() < 1e-12);
    assert!((report.model.relief_mm - relief).abs() < 1e-9);
    let encoded = elevations
        .get("model")
        .unwrap()
        .get("relief_mm")
        .unwrap()
        .as_f64()
        .unwrap();
    assert!((encoded - relief).abs() < 1e-6);

    let text = fs::read_to_string(&report.artifact("gcode").unwrap().path).unwrap();
    let program = parse_gcode_rs274(&text).unwrap();
    assert!(program.metric_mm && program.absolute_mode && program.has_program_end);
    assert_eq!(program.spindle_rpm, Some(spec.spindle_rpm));
    let mut feeds = 0;
    let mut low = f64::INFINITY;
    let mut high = f64::NEG_INFINITY;
    for movement in &program.moves {
        if let ToolMove::Linear { y, z, .. } = *movement {
            feeds += 1;
            if y < 0.1 * report.model.size_y_mm {
                low = low.min(z);
            }
            if y > 0.9 * report.model.size_y_mm && z < report.model.stock_top_mm {
                high = high.max(z);
            }
        }
    }
    assert!(high > low + 0.5 * relief);
    assert_eq!(feeds, report.toolpath.feed_moves);
    assert_eq!(report.toolpath.backplot_gouges, 0);
    assert_eq!(report.toolpath.backplot_rapid_crashes, 0);
    let toolpath =
        parse_json(&fs::read_to_string(&report.artifact("toolpath").unwrap().path).unwrap())
            .unwrap();
    assert_eq!(
        toolpath
            .get("backplot")
            .unwrap()
            .get("gouges")
            .unwrap()
            .as_i64(),
        Some(0)
    );
}

fn exercise(block: impl FnOnce(&Path, &mut dyn FnMut())) {
    let folder = Folder(scratch::create_dir(
        env!("CARGO_TARGET_TMPDIR"),
        "relief_rollback",
    ));
    let mut db = AssetDb::new();
    let notes = db.upsert(
        "other://notes",
        AssetKind::Generic,
        b"prior".to_vec(),
        Default::default(),
    );
    let mut spec = Spec::demo("relief");
    spec.ncols = 6;
    spec.nrows = 5;
    spec.source = TerrainSource::Explicit {
        elevations_m: [140.0, 130.0, 120.0, 110.0, 100.0]
            .into_iter()
            .flat_map(|z| std::iter::repeat_n(z, 6))
            .collect(),
    };
    let first = run(&spec, &folder.0, &mut db).unwrap();
    let saved = spec.clone();
    outputs(&saved, &first, &db);
    let extra = first.out_dir.join("notes");
    fs::write(&extra, b"unrelated").unwrap();
    let before = db.clone();
    let sid = db.subscribe("rollback", None);
    spec.vertical_exaggeration = 1.0;
    let mut attempted = false;
    block(&first.artifact("manifest").unwrap().path, &mut || {
        attempted = true;
        let error = run(&spec, &folder.0, &mut db).unwrap_err();
        assert!(matches!(error, Error::Io { .. }), "{error}");
    });
    assert!(attempted);
    assert!(db.records().eq(before.records()));
    for prior in before.records() {
        assert_eq!(db.dependencies(prior.id), before.dependencies(prior.id));
        assert_eq!(db.dependents(prior.id), before.dependents(prior.id));
        assert_eq!(db.provenance(prior.id), before.provenance(prior.id));
    }
    assert!(db.drain_events(sid).is_empty());
    assert_eq!(fs::read(&extra).unwrap(), b"unrelated");
    assert_eq!(fs::read_dir(&folder.0).unwrap().count(), 1);
    outputs(&saved, &first, &db);

    let retry = run(&spec, &folder.0, &mut db).unwrap();
    outputs(&spec, &retry, &db);
    assert_ne!(first.manifest_json, retry.manifest_json);
    assert!(!db.drain_events(sid).is_empty());
    assert_eq!(db.get(notes), before.get(notes));
    assert_eq!(fs::read(extra).unwrap(), b"unrelated");
    assert_eq!(fs::read_dir(&folder.0).unwrap().count(), 1);
    let mut clean_db = AssetDb::new();
    let clean = run(&spec, &folder.0.join("clean"), &mut clean_db).unwrap();
    outputs(&spec, &clean, &clean_db);
    for artifact in &retry.artifacts {
        let fresh = clean.artifact(artifact.role).unwrap();
        assert_eq!(
            fs::read(&artifact.path).unwrap(),
            fs::read(&fresh.path).unwrap()
        );
    }
    assert_eq!(first.elevation, retry.elevation);
    assert!(retry.model.relief_mm < first.model.relief_mm);
    assert_ne!(retry.gcode, first.gcode);
    assert_eq!(retry.elevation, clean.elevation);
    assert_eq!(retry.model, clean.model);
    assert_eq!(retry.toolpath, clean.toolpath);
}

#[test]
fn occupied_manifest_preserves_the_prior_job_and_allows_retry() {
    exercise(|manifest, update| {
        let held = manifest.with_extension("held");
        fs::rename(manifest, &held).unwrap();
        fs::create_dir(manifest).unwrap();
        let other = manifest.join("other");
        fs::write(&other, b"foreign").unwrap();
        update();
        assert_eq!(fs::read(other).unwrap(), b"foreign");
        fs::rename(manifest, manifest.with_extension("occupied")).unwrap();
        fs::rename(held, manifest).unwrap();
    });
}

#[cfg(unix)]
#[test]
fn read_only_job_denies_backup_and_can_be_retried() {
    use std::os::unix::fs::PermissionsExt;
    exercise(|manifest, update| {
        let job = manifest.parent().unwrap();
        let prior = job.metadata().unwrap().permissions();
        fs::set_permissions(job, fs::Permissions::from_mode(0o555)).unwrap();
        update();
        fs::set_permissions(job, prior).unwrap();
    });
}

#[cfg(windows)]
#[test]
fn open_manifest_denies_last_backup_and_restores_three_earlier_files() {
    use std::os::windows::fs::OpenOptionsExt;
    exercise(|manifest, update| {
        let locked = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(manifest)
            .unwrap();
        update();
        drop(locked);
    });
}
