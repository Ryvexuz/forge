//! Retry exactly the same seeded incidents after a refused race publication.

use crate::scratch;

use asset_db::{AssetDb, sha256_hex};
use desktop_studio::crash_race_bridge::{
    CrashRaceBridgeError, CrashRaceBridgeReport, CrashRaceBridgeSpec, run_crash_race_bridge,
};
use foundation::{
    json::{JsonValue, parse_json},
    rng::Rng,
};
use mediaio::{limits::DecodeLimits, png::decode_png_raw};
use std::{
    fs,
    path::{Path, PathBuf},
};

fn scenario(seed: u64) -> CrashRaceBridgeSpec {
    let mut rng = Rng::from_seed(seed);
    let mut spec = CrashRaceBridgeSpec::sprint("stadium");
    spec.incidents[0].glance_deg = rng.range_f64(4.5, 5.5);
    spec.incidents[1].glance_deg = rng.range_f64(21.0, 23.0);
    spec
}

fn check(report: &CrashRaceBridgeReport, spec: &CrashRaceBridgeSpec, db: &AssetDb) {
    assert_eq!(report.artifacts.len(), 3);
    for art in &report.artifacts {
        let data = fs::read(&art.path).unwrap();
        assert_eq!(sha256_hex(&data), art.sha256);
        assert!(data.as_slice() == db.get(art.asset_id).unwrap().payload.as_slice());
    }
    let read = |role| fs::read(&report.artifact(role).unwrap().path).unwrap();
    let png = decode_png_raw(&read("summary"), &DecodeLimits::standard_4k()).unwrap();
    assert_eq!((png.width, png.height), (spec.plot_width, spec.plot_height));
    let telemetry = read("telemetry");
    let race = parse_json(std::str::from_utf8(&telemetry).unwrap()).unwrap();
    assert_eq!(sha256_hex(&telemetry), report.replay.run_a_sha256);
    assert_eq!(report.replay.run_a_sha256, report.replay.run_b_sha256);
    let impacts = race.get("incidents").and_then(JsonValue::as_array).unwrap();
    assert_eq!(impacts.len(), spec.incidents.len());
    assert_eq!(impacts.len(), report.incidents.len());
    for (raw, impact) in impacts.iter().zip(&report.incidents) {
        let scripted = spec
            .incidents
            .iter()
            .find(|entry| entry.car_id == impact.car_id)
            .unwrap();
        assert_eq!(
            raw.get("car").and_then(JsonValue::as_u32),
            Some(scripted.car_id)
        );
        assert_eq!(
            raw.get("lap").and_then(JsonValue::as_u32),
            Some(scripted.lap)
        );
        assert_eq!(
            raw.get("retired").and_then(JsonValue::as_bool),
            Some(impact.retired)
        );
        assert_eq!(
            raw.get("state_hash").and_then(JsonValue::as_str),
            Some(format!("{:016x}", impact.state_hash).as_str())
        );
        let speed = impact.impact_speed_mps * scripted.glance_deg.to_radians().sin();
        let recorded = raw
            .get("closing_speed_mps")
            .and_then(JsonValue::as_f64)
            .unwrap();
        assert!((recorded - speed).abs() <= 0.000_000_51);
    }
    let rows = race.get("standings").and_then(JsonValue::as_array).unwrap();
    assert_eq!(rows.len(), spec.cars.len());
    assert_eq!(rows.len(), report.standings.len());
    for (i, (row, result)) in rows.iter().zip(&report.standings).enumerate() {
        assert_eq!(
            row.get("position").and_then(JsonValue::as_usize),
            Some(i + 1)
        );
        assert_eq!(
            row.get("car").and_then(JsonValue::as_u32),
            Some(result.car_id)
        );
        assert_eq!(
            row.get("points").and_then(JsonValue::as_u32),
            Some(result.points)
        );
    }
    let manifest = parse_json(std::str::from_utf8(&read("manifest")).unwrap()).unwrap();
    let race = manifest.get("race").unwrap();
    assert_eq!(
        race.get("winner").and_then(JsonValue::as_u32),
        Some(report.standings[0].car_id)
    );
    assert_eq!(
        race.get("retired").and_then(JsonValue::as_usize),
        Some(report.cars.iter().filter(|car| car.status == "dnf").count())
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
        "race-rollback",
    ));
    let mut db = AssetDb::new();
    let first_spec = scenario(0x231a);
    let first = run_crash_race_bridge(&first_spec, &root.0, &mut db).unwrap();
    check(&first, &first_spec, &db);
    let note = first.job_dir.join("my notes");
    fs::write(&note, "independent").unwrap();
    let previous = db.clone();

    let spec = scenario(0x231b);
    let mut failed = false;
    block(&first.artifact("manifest").unwrap().path, &mut || {
        let result = run_crash_race_bridge(&spec, &root.0, &mut db);
        assert!(matches!(result, Err(CrashRaceBridgeError::Io { .. })));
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

    let retry = run_crash_race_bridge(&spec, &root.0, &mut db).unwrap();
    assert_ne!(retry.telemetry_json, first.telemetry_json);
    check(&retry, &spec, &db);
    assert_eq!(fs::read(&note).unwrap(), b"independent");
    assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
    let clean = run_crash_race_bridge(
        &scenario(0x231b),
        &root.0.join("clean"),
        &mut AssetDb::new(),
    )
    .unwrap();
    assert_eq!(retry.telemetry_json, clean.telemetry_json);
    assert_eq!(retry.manifest_json, clean.manifest_json);
    assert_eq!(retry.replay, clean.replay);
    assert_eq!(retry.incidents, clean.incidents);
    assert_eq!(retry.cars, clean.cars);
    assert_eq!(retry.standings, clean.standings);
    assert_eq!(retry.championship, clean.championship);
    assert_eq!(retry.ratings, clean.ratings);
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
