//! Collision and retry checks against both public bridge entry points.
use crate::scratch;

use asset_db::{AssetDb, AssetKind, sha256_hex};
use desktop_studio::{
    dev_diagnostics_bridge::{
        DevDiagnosticsError, DevDiagnosticsSpec, DevSourceFile, HOTSPOT_CSV_FILENAME,
        SARIF_FILENAME, SUMMARY_JSON_FILENAME, run_dev_diagnostics_bridge,
    },
    image_color_sheet_bridge::{
        ImageColorSheetError, ImageColorSheetSpec, OVERLAY_SVG_FILE_NAME, REPORT_JSON_FILE_NAME,
        run_image_color_sheet_bridge,
    },
};
use std::fs;
use std::path::PathBuf;

struct Output(PathBuf);
impl Output {
    fn new(label: &str) -> Self {
        Self(scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            label,
        ))
    }
}
impl Drop for Output {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn diagnostics_preserve_the_last_stage_occupant_then_restore_a_rejected_registration() {
    let root = Output::new("diagnostics-stage");
    let spec = DevDiagnosticsSpec::new(
        "restore",
        vec![DevSourceFile::new("src/lib.rs", "pub fn ok() {}\n")],
    );
    let dir = &root.0.join("outputs");
    fs::create_dir(dir).unwrap();
    let target = dir.join(SARIF_FILENAME);
    fs::write(&target, b"old sarif").unwrap();
    // This integration process makes the first three staging attempts here.
    let occupied = dir.join(format!(
        ".tmp.{SUMMARY_JSON_FILENAME}.{}.3",
        std::process::id()
    ));
    fs::write(&occupied, b"unrelated").unwrap();
    let mut db = AssetDb::new();
    let events = db.subscribe("dev", None);
    let error = run_dev_diagnostics_bridge(&spec, dir, &mut db).unwrap_err();
    assert!(matches!(error, DevDiagnosticsError::IoError { .. }));
    assert_eq!(fs::read(&occupied).unwrap(), b"unrelated");
    assert_eq!(fs::read(&target).unwrap(), b"old sarif");
    assert!(!dir.join(HOTSPOT_CSV_FILENAME).exists());
    assert!(!dir.join(SUMMARY_JSON_FILENAME).exists());
    assert_eq!(fs::read_dir(dir).unwrap().count(), 2);
    assert_eq!(db.asset_count(), 0);
    assert!(db.drain_events(events).is_empty());

    // Three more stages are now followed by the first backup attempt.
    let reserved = dir.join(format!(".bak.{SARIF_FILENAME}.{}.7", std::process::id()));
    fs::write(&reserved, b"older recovery").unwrap();
    let error = run_dev_diagnostics_bridge(&spec, dir, &mut db).unwrap_err();
    assert!(matches!(error, DevDiagnosticsError::IoError { .. }));
    assert!(error.to_string().contains(&reserved.display().to_string()));
    assert_eq!(fs::read(&reserved).unwrap(), b"older recovery");
    assert_eq!(fs::read(&target).unwrap(), b"old sarif");
    assert_eq!(fs::read_dir(dir).unwrap().count(), 3);
    assert_eq!(db.asset_count(), 0);
    assert!(db.drain_events(events).is_empty());
    fs::rename(&reserved, root.0.join("held")).unwrap();

    let source = db.upsert(
        "dev://diagnostics/restore/sources/src/lib.rs",
        AssetKind::Script,
        b"prior".to_vec(),
        Default::default(),
    );
    let sarif = db.upsert(
        format!("dev://diagnostics/restore/{SARIF_FILENAME}"),
        AssetKind::Generic,
        b"old sarif".to_vec(),
        Default::default(),
    );
    db.add_dependency(source, sarif).unwrap();
    db.drain_events(events);
    let error = run_dev_diagnostics_bridge(&spec, dir, &mut db).unwrap_err();
    assert!(matches!(error, DevDiagnosticsError::AssetDbError(_)));
    assert_eq!(fs::read(&target).unwrap(), b"old sarif");
    assert_eq!(fs::read_dir(dir).unwrap().count(), 2);
    assert_eq!(db.dependencies(source), vec![sarif]);
    assert_eq!(db.get(source).unwrap().payload.as_slice(), b"prior");
    assert!(db.drain_events(events).is_empty());
    assert!(db.remove_dependency(source, sarif));
    let report = run_dev_diagnostics_bridge(&spec, dir, &mut db).unwrap();
    assert_eq!(fs::read(&target).unwrap(), report.sarif_json.as_bytes());
    assert_eq!(
        db.get(sarif).unwrap().payload.as_slice(),
        report.sarif_json.as_bytes()
    );
    assert_eq!(fs::read(&occupied).unwrap(), b"unrelated");
    assert_eq!(fs::read_dir(dir).unwrap().count(), 4);
}

#[test]
fn proof_sheet_rejects_a_last_stage_collision_and_retries_with_verified_artifacts() {
    let root = Output::new("proof-stage");
    let spec = ImageColorSheetSpec::default();
    let sheet = root.0.join(&spec.sheet_name);
    fs::create_dir(&sheet).unwrap();
    let target = sheet.join(OVERLAY_SVG_FILE_NAME);
    fs::write(&target, b"old overlay").unwrap();
    let occupied = sheet.join(format!(
        ".{REPORT_JSON_FILE_NAME}.{}.3.staging",
        std::process::id()
    ));
    fs::write(&occupied, b"unrelated").unwrap();
    let mut db = AssetDb::new();
    let events = db.subscribe("proof", None);
    let err = run_image_color_sheet_bridge(&spec, &root.0, &mut db).unwrap_err();
    assert!(matches!(err, ImageColorSheetError::Io(_)));
    assert!(err.to_string().contains(REPORT_JSON_FILE_NAME));
    assert_eq!(fs::read(&target).unwrap(), b"old overlay");
    assert_eq!(fs::read(&occupied).unwrap(), b"unrelated");
    assert_eq!(fs::read_dir(&sheet).unwrap().count(), 2);
    assert_eq!(db.asset_count(), 0);
    assert!(db.drain_events(events).is_empty());
    let reserved = sheet.join(format!(
        ".{OVERLAY_SVG_FILE_NAME}.{}.8.backup",
        std::process::id()
    ));
    fs::write(&reserved, b"older recovery").unwrap();
    let error = run_image_color_sheet_bridge(&spec, &root.0, &mut db).unwrap_err();
    assert!(matches!(error, ImageColorSheetError::Io(_)));
    assert!(error.to_string().contains(&reserved.display().to_string()));
    assert_eq!(fs::read(&reserved).unwrap(), b"older recovery");
    assert_eq!(fs::read(&target).unwrap(), b"old overlay");
    assert_eq!(fs::read_dir(&sheet).unwrap().count(), 3);
    assert_eq!(db.asset_count(), 0);
    assert!(db.drain_events(events).is_empty());
    fs::rename(&reserved, root.0.join("held")).unwrap();

    let report = run_image_color_sheet_bridge(&spec, &root.0, &mut db).unwrap();
    assert_eq!(report.artifacts.len(), 4);
    for item in report.artifacts {
        let bytes = fs::read(&item.path).unwrap();
        assert_eq!(sha256_hex(&bytes), item.sha256);
        assert_eq!(
            db.get(item.asset_id).unwrap().payload.as_slice(),
            bytes.as_slice()
        );
    }
    assert_eq!(fs::read(&occupied).unwrap(), b"unrelated");
    assert_eq!(fs::read_dir(&sheet).unwrap().count(), 5);
}
