//! Exercise real publication failures, then compare the repaired files and
//! DB against a clean independent run using the same changed inputs.
use crate::scratch;

use asset_db::{AssetDb, AssetKind, sha256_hex};
use desktop_studio::destruction_fracture_bridge::{
    DestructionFractureError as Error, DestructionFractureReport as Report,
    DestructionFractureSpec as Spec, run_destruction_fracture_bridge as run,
};
use foundation::json::parse_json;
use mediaio::{limits::DecodeLimits, png::decode_png_raw};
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
    assert_eq!(report.artifacts.len(), 3);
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
    let index = parse_json(&manifest_text).unwrap();
    let deps = db.dependencies(manifest.asset_id);
    assert_eq!(deps.len(), 2);
    let entries = index.get("artifacts").unwrap().as_array().unwrap();
    assert_eq!(entries.len(), 2);
    for artifact in &report.artifacts[..2] {
        assert!(deps.contains(&artifact.asset_id));
        assert!(manifest_text.contains(&artifact.sha256));
        let row = entries
            .iter()
            .find(|row| row.get("role").unwrap().as_str() == Some(artifact.role))
            .unwrap();
        assert_eq!(
            row.get("file").unwrap().as_str(),
            Some(artifact.file.as_str())
        );
        assert_eq!(
            row.get("bytes").unwrap().as_u64(),
            Some(artifact.byte_len as u64)
        );
        assert_eq!(
            row.get("sha256").unwrap().as_str(),
            Some(artifact.sha256.as_str())
        );
    }
    let saved = report.artifact("report").unwrap();
    let preview = report.artifact("preview").unwrap();
    let sources = db.dependencies(preview.asset_id);
    assert_eq!(sources.len(), 1);
    assert!(sources.contains(&saved.asset_id));
    let text = fs::read_to_string(&saved.path).unwrap();
    assert_eq!(report.report_json, text);
    let json = parse_json(&text).unwrap();
    let fragments = json.get("fragments").unwrap();
    assert_eq!(fragments.get("seed").unwrap().as_u64(), Some(spec.seed));
    let seeds = fragments.get("seeds").unwrap().as_array().unwrap();
    assert_eq!(seeds.len(), spec.fragment_count);
    let chunks = json.get("chunks").unwrap().as_array().unwrap();
    assert_eq!(chunks.len(), spec.fragment_count);
    assert_eq!(report.chunks.len(), chunks.len());
    assert_eq!(
        index.get("chunks").unwrap().as_u64(),
        Some(chunks.len() as u64)
    );

    // Integrate the masses from the file and derive the expected mass
    // from the slab geometry and density alone. JSON rounds to six places.
    let volume = spec.half_extents.iter().map(|h| 2. * h).product::<f64>();
    let mass = spec.density * volume;
    let mut sum = 0.;
    for (chunk, expected) in chunks.iter().zip(&report.chunks) {
        let stored = chunk.get("mass").unwrap().as_f64().unwrap();
        assert!(stored > 0.);
        assert!((stored - expected.mass).abs() <= 5.01e-7);
        assert!((stored - expected.volume * spec.density).abs() <= 5.01e-7);
        sum += stored;
    }
    assert!((mass - sum).abs() <= chunks.len() as f64 * 5.01e-7);
    let slab = json.get("slab").unwrap();
    assert!((slab.get("mass").unwrap().as_f64().unwrap() - mass).abs() < 1e-9);
    assert!((mass - report.parent_mass).abs() < 1e-9);
    let png = decode_png_raw(
        &fs::read(&preview.path).unwrap(),
        &DecodeLimits::standard_4k(),
    )
    .unwrap();
    assert_eq!(
        (png.width, png.height),
        (spec.preview_width, spec.preview_height)
    );
    assert_eq!(png.data.len(), (4 * png.width * png.height) as usize);
    let (pixels, remainder) = png.data.as_chunks::<4>();
    assert!(remainder.is_empty());
    assert!(pixels.iter().any(|rgba| rgba != &pixels[0]));
}

fn exercise(block: impl FnOnce(&Path, &mut dyn FnMut())) {
    let folder = Folder(scratch::create_dir(
        env!("CARGO_TARGET_TMPDIR"),
        "fracture_rollback",
    ));
    let mut db = AssetDb::new();
    let notes = db.upsert(
        "other://notes",
        AssetKind::Generic,
        b"prior".to_vec(),
        Default::default(),
    );
    let mut spec = Spec::demo("wall");
    spec.steps = 12;
    spec.preview_width = 256;
    spec.preview_height = 128;
    spec.fragment_count = 6;
    spec.density = 2200.;
    let first = run(&spec, &folder.0, &mut db).unwrap();
    let saved = spec.clone();
    outputs(&saved, &first, &db);
    let extra = first.out_dir.join("notes");
    fs::write(&extra, b"unrelated").unwrap();
    let before = db.clone();
    let sid = db.subscribe("rollback", None);
    spec.fragment_count = 8;
    spec.seed ^= 0xDEAD_BEEF;
    spec.density = 2400.;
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
    assert_ne!(first.fragments.seeds, retry.fragments.seeds);
    assert_ne!(first.parent_mass, retry.parent_mass);
    assert_ne!(first.chunks.len(), retry.chunks.len());
    assert_eq!(retry.fragments, clean.fragments);
    assert_eq!(retry.chunks, clean.chunks);
    assert_eq!(retry.steps, clean.steps);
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
fn open_manifest_denies_last_backup_and_restores_two_earlier_files() {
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
