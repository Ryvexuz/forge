//! Reconstruct derived crash traces from the CSV before failure and after retry.

use crate::scratch;

use asset_db::{AssetDb, sha256_hex};
use crash_sim_core::pulse;
use desktop_studio::crash_telemetry_bridge::{
    CFC_SHAPE, CrashTelemetryError, CrashTelemetryReport, CrashTelemetrySpec, PLOT_HEIGHT,
    PLOT_WIDTH, STANDARD_G, TELEMETRY_CSV_HEADER, run_crash_telemetry_bridge,
};
use foundation::json::{JsonValue, parse_json};
use mediaio::{limits::DecodeLimits, png::decode_png_raw};
use std::{
    fs,
    path::{Path, PathBuf},
};

fn scenario(speed: f64) -> CrashTelemetrySpec {
    let mut spec = CrashTelemetrySpec::frontal("pulse");
    spec.initial_speed_mps = speed;
    spec
}

fn check(report: &CrashTelemetryReport, spec: &CrashTelemetrySpec, db: &AssetDb) {
    assert_eq!(report.artifacts.len(), 3);
    for art in &report.artifacts {
        let data = fs::read(&art.path).unwrap();
        assert_eq!(sha256_hex(&data), art.sha256);
        assert!(data.as_slice() == db.get(art.asset_id).unwrap().payload.as_slice());
    }
    let read = |role| fs::read(&report.artifact(role).unwrap().path).unwrap();
    let png = decode_png_raw(&read("pulse_plot"), &DecodeLimits::standard_4k()).unwrap();
    assert_eq!((png.width, png.height), (PLOT_WIDTH, PLOT_HEIGHT));
    let csv = String::from_utf8(read("telemetry")).unwrap();
    assert_eq!(csv, report.telemetry_csv);
    let mut lines = csv.lines();
    assert_eq!(lines.next(), Some(TELEMETRY_CSV_HEADER));
    let mut raw = Vec::new();
    let mut filtered = Vec::new();
    let mut vx = spec.initial_speed_mps;
    let mut hash = 0;
    for (step, line) in lines.enumerate() {
        let row: Vec<_> = line.split(',').collect();
        assert_eq!(row.len(), 15);
        assert_eq!(row[0].parse::<usize>().unwrap(), step);
        let value = |i: usize| row[i].parse::<f64>().unwrap();
        assert!((value(1) - step as f64 * spec.dt).abs() <= 0.000_000_51);
        let derived = (value(2) - vx) / spec.dt;
        vx = value(2);
        // Each velocity and each acceleration in g is rounded to 6 places.
        assert!(
            (derived - value(5) * STANDARD_G).abs() <= 1.01e-6 / spec.dt + 0.51e-6 * STANDARD_G
        );
        raw.push(value(5) * STANDARD_G);
        filtered.push(value(6));
        assert!(
            (value(10) + value(11) + value(12) - report.energy.initial_kinetic_j).abs() <= 0.001_51
        );
        hash = u64::from_str_radix(row[14], 16).unwrap();
    }
    assert_eq!(raw.len(), spec.steps + 1);
    assert_eq!(hash, report.replay.run_a_hash);
    assert_eq!(hash, report.replay.run_b_hash);
    let reconstructed = pulse::cfc_filter(&raw, spec.dt, CFC_SHAPE).unwrap();
    assert_eq!(reconstructed.len(), filtered.len());
    for (ax, stored) in reconstructed.iter().zip(&filtered) {
        assert!((ax / STANDARD_G - stored).abs() < 0.000_003);
    }
    let peak = filtered.iter().copied().fold(0.0_f64, f64::min);
    let report_json = parse_json(std::str::from_utf8(&read("crash_report")).unwrap()).unwrap();
    let pulse = report_json.get("pulse").unwrap();
    let peak_g = pulse.get("peak_g").and_then(JsonValue::as_f64).unwrap();
    assert!((peak_g + peak).abs() <= 0.000_000_51);
    assert!(
        (report.pulse.measured_delta_v_mps - (spec.initial_speed_mps - vx)).abs() <= 0.000_000_51
    );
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
        "telemetry-rollback",
    ));
    let mut db = AssetDb::new();
    let first_spec = scenario(15.0);
    let first = run_crash_telemetry_bridge(&first_spec, &root.0, &mut db).unwrap();
    check(&first, &first_spec, &db);
    let note = first.job_dir.join("my notes");
    fs::write(&note, "independent").unwrap();
    let previous = db.clone();

    let spec = scenario(14.0);
    let mut failed = false;
    block(&first.artifact("crash_report").unwrap().path, &mut || {
        let result = run_crash_telemetry_bridge(&spec, &root.0, &mut db);
        assert!(matches!(result, Err(CrashTelemetryError::Io { .. })));
        failed = true;
    });
    assert!(failed);
    assert!(db.records().eq(previous.records()));
    for record in previous.records() {
        assert_eq!(db.dependencies(record.id), previous.dependencies(record.id));
    }
    assert_eq!(fs::read(&note).unwrap(), b"independent");
    assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
    check(&first, &first_spec, &db);

    let retry = run_crash_telemetry_bridge(&spec, &root.0, &mut db).unwrap();
    assert_ne!(retry.telemetry_csv, first.telemetry_csv);
    check(&retry, &spec, &db);
    assert_eq!(fs::read(&note).unwrap(), b"independent");
    assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
    let clean =
        run_crash_telemetry_bridge(&scenario(14.0), &root.0.join("clean"), &mut AssetDb::new())
            .unwrap();
    assert_eq!(retry.telemetry_csv, clean.telemetry_csv);
    assert_eq!(retry.report_json, clean.report_json);
    assert_eq!(retry.replay, clean.replay);
    assert_eq!(retry.pulse, clean.pulse);
    assert_eq!(retry.injury, clean.injury);
    assert_eq!(retry.energy, clean.energy);
}

#[test]
fn occupied_final_member_leaves_previous_outputs_intact() {
    exercise(|target, update| {
        let held = target.with_extension("held");
        fs::rename(target, &held).unwrap();
        fs::create_dir(target).unwrap();
        fs::write(target.join("notes"), "keep").unwrap();
        update();
        assert_eq!(fs::read(target.join("notes")).unwrap(), b"keep");
        fs::rename(target, target.with_extension("moved")).unwrap();
        fs::rename(held, target).unwrap();
    });
}

#[cfg(unix)]
#[test]
fn backup_denial_leaves_outputs_and_dependencies_retriable() {
    use std::os::unix::fs::PermissionsExt;
    exercise(|target, update| {
        let job = target.parent().unwrap();
        let permissions = job.metadata().unwrap().permissions();
        fs::set_permissions(job, fs::Permissions::from_mode(0o555)).unwrap();
        update();
        fs::set_permissions(job, permissions).unwrap();
    });
}

#[cfg(windows)]
#[test]
fn final_member_in_use_restores_prior_installs_then_allows_retry() {
    use std::os::windows::fs::OpenOptionsExt;
    exercise(|target, update| {
        let open = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(target)
            .unwrap();
        update();
        drop(open);
    });
}
