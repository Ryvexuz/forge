//! Check failure, retry and independently regenerated outputs with real artifacts.
use crate::scratch;
use asset_db::{AssetDb, AssetKind, sha256_hex};
use desktop_studio::cad_fem_bridge::{
    CadFemBridgeError, CadFemBridgeReport, CadFemBridgeSpec, run_cad_fem_bridge,
};
use foundation::json::parse_json;
use std::{
    fs,
    path::{Path, PathBuf},
};

fn check_outputs(spec: &CadFemBridgeSpec, report: &CadFemBridgeReport, db: &AssetDb) {
    for art in [
        &report.cad_artifact,
        &report.csv_artifact,
        &report.heatmap_artifact,
        &report.report_artifact,
    ] {
        let bytes = fs::read(&art.path).unwrap();
        let record = db.get_by_uri(&art.uri).unwrap();
        assert_eq!(record.id, art.asset_id);
        assert_eq!(record.metadata["role"], art.role);
        assert_eq!(record.metadata["sha256"], art.sha256);
        assert_eq!(sha256_hex(&bytes), art.sha256);
        assert!(bytes == record.payload.as_slice());
    }
    let json = fs::read_to_string(&report.report_artifact.path).unwrap();
    assert_eq!(json, report.report_json);
    let data = parse_json(&json).unwrap();
    let cad = data.get("cad").unwrap();
    for (key, value) in [
        ("length_mm", spec.length_mm),
        ("width_mm", spec.width_mm),
        ("height_mm", spec.height_mm),
    ] {
        assert_eq!(cad.get(key).unwrap().as_f64(), Some(value));
    }
    let volume = spec.length_mm * spec.width_mm * spec.height_mm;
    let mass_kg = volume * 1e-9 * spec.material.density_kg_m3;
    assert!((cad.get("volume_mm3").unwrap().as_f64().unwrap() - volume).abs() < 1e-6);
    assert!((report.cad.mass_kg - mass_kg).abs() < 1e-9);
    let loads = data.get("loading_and_equilibrium").unwrap();
    let applied = loads.get("applied_force_n").unwrap().as_array().unwrap();
    for (i, expected) in spec.load.tip_force_n.iter().enumerate() {
        assert!((applied[i].as_f64().unwrap() - expected).abs() < 1e-7);
        assert!((report.reaction_force_n[i] + expected).abs() < 1e-6);
    }
    for (key, actual) in [
        ("relative_force_residual", report.relative_force_residual),
        ("relative_moment_residual", report.relative_moment_residual),
    ] {
        let measured = loads.get(key).unwrap().as_f64().unwrap();
        assert!(measured.is_finite() && measured <= 1e-6);
        assert!((measured - actual).abs() < 1e-12);
    }
    assert_eq!(
        data.get("passed").unwrap().as_bool(),
        Some(report.safety_factor >= spec.safety_factor_target)
    );
    let csv = fs::read_to_string(&report.csv_artifact.path).unwrap();
    assert_eq!(csv, report.nodal_csv);
    assert_eq!(csv.lines().count(), report.mesh.node_count + 1);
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
        "study-rollback",
    ));
    let out = root.0.join("published");
    let mut spec = CadFemBridgeSpec {
        nx: 5,
        ..CadFemBridgeSpec::default()
    };
    let mut db = AssetDb::new();
    let note = db.upsert(
        "notes://draft",
        AssetKind::Generic,
        b"user".to_vec(),
        Default::default(),
    );
    let first = run_cad_fem_bridge(&spec, &out, &mut db).unwrap();
    check_outputs(&spec, &first, &db);
    let original = spec.clone();
    let last = &first.report_artifact.path;
    let path = last.with_file_name("notes");
    fs::write(&path, b"keep").unwrap();
    let events = db.subscribe("rollback", None);
    let before = db.clone();
    spec.length_mm = 175.0;
    spec.load.tip_force_n[2] = -750.0;
    spec.safety_factor_target = 100.0;
    let mut denied = false;
    block(last, &mut || {
        let result = run_cad_fem_bridge(&spec, &out, &mut db);
        assert!(matches!(result, Err(CadFemBridgeError::Io { .. })));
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
    let retry = run_cad_fem_bridge(&spec, &out, &mut db).unwrap();
    check_outputs(&spec, &retry, &db);
    assert_ne!(retry.cad.length_mm, first.cad.length_mm);
    assert_ne!(retry.max_displacement_m, first.max_displacement_m);
    assert!(!retry.passed);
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
    let clean = run_cad_fem_bridge(&spec, &root.0.join("independent"), &mut clean_db).unwrap();
    check_outputs(&spec, &clean, &clean_db);
    assert_eq!(retry.cad, clean.cad);
    assert_eq!(retry.mesh, clean.mesh);
    assert_eq!(retry.report_json, clean.report_json);
    assert_eq!(retry.nodal_csv, clean.nodal_csv);
    assert_eq!(retry.heatmap_rgba, clean.heatmap_rgba);
    assert_eq!(retry.passed, clean.passed);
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
