//! Check failure, retry and independently regenerated outputs with real artifacts.
use crate::scratch;
use asset_db::{AssetDb, AssetKind, sha256_hex};
use desktop_studio::sculpt_path_tracer_bridge::{
    SculptPathTracerError, SculptPathTracerReport, SculptPathTracerSpec,
    run_sculpt_path_tracer_bridge,
};
use foundation::json::parse_json;
use mediaio::{limits::DecodeLimits, png::decode_png};
use std::{
    fs,
    path::{Path, PathBuf},
};

fn check_outputs(spec: &SculptPathTracerSpec, report: &SculptPathTracerReport, db: &AssetDb) {
    assert_eq!(report.artifacts.len(), 5);
    for art in &report.artifacts {
        let bytes = fs::read(&art.path).unwrap();
        let record = db.get_by_uri(&art.uri).unwrap();
        assert_eq!(record.id, art.asset_id);
        assert_eq!(record.metadata["role"], art.role);
        assert_eq!(record.metadata["sha256"], art.sha256);
        assert_eq!(sha256_hex(&bytes), art.sha256);
        assert!(bytes == record.payload.as_slice());
    }
    let read = |name: &str| fs::read(report.out_dir.join(name)).unwrap();
    let obj = String::from_utf8(read("sculpted_character.obj")).unwrap();
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    let mut vertices = 0;
    for line in obj.lines().filter_map(|s| s.strip_prefix("v ")) {
        let mut coords = line.split_whitespace().map(|v| v.parse::<f64>().unwrap());
        for i in 0..3 {
            let value = coords.next().unwrap();
            assert!(value.is_finite());
            lo[i] = lo[i].min(value);
            hi[i] = hi[i].max(value);
        }
        assert!(coords.next().is_none());
        vertices += 1;
    }
    assert_eq!(vertices, report.character.vertex_count);
    let document = String::from_utf8(read("turntable_metadata.json")).unwrap();
    let metadata = parse_json(&document).unwrap();
    let surface = metadata.get("character").unwrap();
    for (key, exact, rounded) in [
        ("bbox_min", report.character.bbox_min, lo),
        ("bbox_max", report.character.bbox_max, hi),
    ] {
        let encoded = surface.get(key).unwrap().as_array().unwrap();
        for i in 0..3 {
            assert!((encoded[i].as_f64().unwrap() - exact[i]).abs() < 1e-10);
            assert!((rounded[i] - exact[i]).abs() < 1e-7);
        }
    }
    let decode = |name| decode_png(&read(name), &DecodeLimits::standard_4k()).unwrap();
    let beauty = decode("turntable_beauty.png");
    let sheet = decode("turntable_contact_sheet.png");
    assert_eq!(
        (beauty.width, beauty.height),
        (spec.frame_width, spec.frame_height)
    );
    assert_eq!(
        (sheet.width, sheet.height),
        (report.sheet_width, report.sheet_height)
    );
    let frame = &report.frames[0];
    for row in 0..beauty.height {
        let at = (((frame.sheet_y + row) * sheet.width + frame.sheet_x) * 4) as usize;
        let width = beauty.width as usize * 4;
        let start = row as usize * width;
        assert_eq!(
            &sheet.data[at..at + width],
            &beauty.data[start..start + width]
        );
    }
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
        "tracer-rollback",
    ));
    let out = root.0.join("published");
    let mut spec = SculptPathTracerSpec {
        frame_width: 32,
        frame_height: 32,
        turntable_angles: 1,
        turntable_columns: 1,
        samples_per_pixel: 1,
        hair_strands: 0,
        ..SculptPathTracerSpec::new("portrait")
    };
    let mut db = AssetDb::new();
    let note = db.upsert(
        "notes://draft",
        AssetKind::Generic,
        b"user".to_vec(),
        Default::default(),
    );
    let first = run_sculpt_path_tracer_bridge(&spec, &out, &mut db).unwrap();
    check_outputs(&spec, &first, &db);
    let original = spec.clone();
    let last = &first.artifacts.last().unwrap().path;
    let path = last.with_file_name("notes");
    fs::write(&path, b"keep").unwrap();
    let events = db.subscribe("rollback", None);
    let before = db.clone();
    spec.start_yaw_deg = 40.0;
    spec.sculpt_dabs[0].strength *= 1.5;
    spec.exposure *= 1.5;
    let mut denied = false;
    block(last, &mut || {
        let result = run_sculpt_path_tracer_bridge(&spec, &out, &mut db);
        assert!(matches!(result, Err(SculptPathTracerError::Io { .. })));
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
    let retry = run_sculpt_path_tracer_bridge(&spec, &out, &mut db).unwrap();
    check_outputs(&spec, &retry, &db);
    assert_ne!(first.artifacts[1].sha256, retry.artifacts[1].sha256);
    assert_ne!(first.frames[0].yaw_deg, retry.frames[0].yaw_deg);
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
        run_sculpt_path_tracer_bridge(&spec, &root.0.join("independent"), &mut clean_db).unwrap();
    check_outputs(&spec, &clean, &clean_db);
    assert_eq!(retry.character, clean.character);
    assert_eq!(retry.frames, clean.frames);
    assert_eq!(retry.beauty_luma, clean.beauty_luma);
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
