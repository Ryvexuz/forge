//! Exercise real publication failures, then compare the repaired files and
//! DB against a clean independent run using the same changed inputs.
use crate::scratch;

use asset_db::{AssetDb, AssetKind, sha256_hex};
use desktop_studio::fluid_sim_bridge::{
    FluidSimBridgeError as Error, FluidSimBridgeReport as Report, FluidSimBridgeSpec as Spec,
    ModeSummary, run_fluid_sim_bridge as run,
};
use fluids::{config::FluidsConfig, smoke::SmokeSim, volume::decode_ppm_p6};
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
    let read = |role| fs::read(&report.artifact(role).unwrap().path).unwrap();
    let frame = decode_ppm_p6(&read("volume_ppm")).unwrap();
    let png = decode_png_raw(&read("preview_png"), &DecodeLimits::standard_4k()).unwrap();
    assert_eq!(
        (png.width as usize, png.height as usize),
        (2 * frame.width, frame.height)
    );
    assert_eq!(frame.pixels.len(), 3 * frame.width * frame.height);
    assert_eq!(png.data.len(), 8 * frame.width * frame.height);
    for (y, (rgb, rgba)) in frame
        .pixels
        .chunks_exact(3 * frame.width)
        .zip(png.data.chunks_exact(8 * frame.width))
        .enumerate()
    {
        let (components, extra_rgb) = rgb.as_chunks::<3>();
        let (pixels, extra_rgba) = rgba.as_chunks::<4>();
        assert!(extra_rgb.is_empty() && extra_rgba.is_empty());
        // Only the left panel is the volume render. The equally wide right
        // panel is a pair of CFD heatmaps with a one-pixel divider.
        let (volume, cfd) = pixels.split_at(frame.width);
        assert_eq!(components.len(), volume.len());
        assert_eq!(cfd.len(), frame.width);
        assert!(cfd.iter().all(|p| p[3] == 255));
        let divider = [72, 78, 90, 255];
        assert_eq!(cfd[0], divider);
        if y == frame.height / 2 {
            assert!(cfd.iter().all(|p| *p == divider));
        }
        for (expected, actual) in components.iter().zip(volume) {
            assert_eq!(&actual[..3], expected);
            assert_eq!(actual[3], 255);
        }
    }

    // A direct smoke trajectory supplies an independent scalar measurement
    // at each published frame. Integrate the cells instead of consulting
    // the bridge's aggregate or its stored JSON for the reference.
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("domains/physics/fluids");
    let config = FluidsConfig::load_from_crate_dir(&crate_dir).unwrap();
    let mut reference =
        SmokeSim::new([10, 14, 10], 0.1, true, 293.15, 0.05, 0.015, true, &config).unwrap();
    let mut series = Vec::new();
    for _ in 0..spec.steps {
        reference
            .inject_sphere_source([0.5, 0.35, 0.5], 0.18, 1.5, 450.0, &config)
            .unwrap();
        reference.step(spec.dt, &config).unwrap();
        series.push(reference.density.iter().sum::<f64>() * 0.001);
    }
    let expected = series.last().copied().unwrap();
    let ModeSummary::Smoke {
        final_total_density,
        ..
    } = &report.mode_summary
    else {
        panic!("expected smoke")
    };
    assert!((final_total_density - expected).abs() < 1e-12);
    assert_eq!(report.steps_executed, series.len());
    assert!((report.sim_time_s - spec.steps as f64 * spec.dt).abs() < 1e-12);
    let metrics = parse_json(std::str::from_utf8(&read("metrics_json")).unwrap()).unwrap();
    let stored = metrics
        .get("mode_metrics")
        .unwrap()
        .get("final_total_density")
        .unwrap()
        .as_f64()
        .unwrap();
    assert!((stored - expected).abs() < 1e-12);
    let props = &spec.props;
    let expected_pr = props.specific_heat_cp * props.dynamic_viscosity / props.thermal_conductivity;
    assert!((report.cfd_cross_check.dimensionless.prandtl - expected_pr).abs() < 1e-12);
}

fn exercise(block: impl FnOnce(&Path, &mut dyn FnMut())) {
    let folder = Folder(scratch::create_dir(
        env!("CARGO_TARGET_TMPDIR"),
        "fluid_rollback",
    ));
    let mut db = AssetDb::new();
    let notes = db.upsert(
        "other://notes",
        AssetKind::Generic,
        b"prior".to_vec(),
        Default::default(),
    );
    let mut spec = Spec::smoke_plume("plume");
    spec.steps = 3;
    spec.cfd_steps = 3;
    spec.preview.width = 96;
    spec.preview.height = 48;
    let first = run(&spec, &folder.0, &mut db).unwrap();
    let saved = spec.clone();
    outputs(&saved, &first, &db);
    let extra = first.out_dir.join("notes");
    fs::write(&extra, b"unrelated").unwrap();
    let before = db.clone();
    let sid = db.subscribe("rollback", None);
    spec.steps += 2;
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
    assert_eq!(retry.mode_summary, clean.mode_summary);
    assert_eq!(retry.cfd_cross_check, clean.cfd_cross_check);
    assert_eq!(retry.field_stats, clean.field_stats);
    assert_ne!(first.mode_summary, retry.mode_summary);
    assert_ne!(
        first.artifact("volume_ppm").unwrap().sha256,
        retry.artifact("volume_ppm").unwrap().sha256
    );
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
