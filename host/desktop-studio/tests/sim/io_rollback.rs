//! Real Crash IO outputs must agree with their AssetDb records after a failed
//! update, a retry, and a clean run of the same simulation elsewhere.

use crate::scratch;

use std::{
    fs,
    path::{Path, PathBuf},
};

use asset_db::{AssetDb, AssetKind, sha256_hex};
use crash_sim_core::statehash::Hasher;
use crash_sim_io::{format, replay};
use desktop_studio::crash_io_bridge::{
    CrashIoBridgeError, CrashIoBridgeReport, CrashIoBridgeSpec, run_crash_io_bridge,
};
use foundation::json::{JsonValue, parse_json};

struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn check_outputs(report: &CrashIoBridgeReport, db: &AssetDb) {
    assert_eq!(report.artifacts.len(), 6);
    for art in &report.artifacts {
        let data = fs::read(&art.path).unwrap();
        let record = db.get_by_uri(&art.uri).unwrap();
        assert_eq!(record.id, art.asset_id);
        assert_eq!(sha256_hex(&data), art.sha256);
        assert!(data == record.payload.as_slice(), "{}", art.file);
    }

    let read = |role| fs::read_to_string(&report.artifact(role).unwrap().path).unwrap();
    let body = read("body_bsn");
    assert_eq!(format::write(&format::parse(&body).unwrap()), body);
    let encoded = read("replay_rpl");
    let decoded = replay::parse_replay(&encoded).unwrap();
    assert_eq!(replay::write_replay(&decoded), encoded);
    assert_eq!(encoded, report.replay_text);
    assert_eq!(decoded.frames.len(), report.sample_count);

    let mut hash = Hasher::new();
    hash.write_u64(decoded.frames.len() as u64);
    hash.write_f64(decoded.dt).unwrap();
    for (i, frame) in decoded.frames.iter().enumerate() {
        hash.write_u64(i as u64);
        assert_eq!(frame.len(), report.node_count);
        for p in frame {
            hash.write_slice_f64(&[p.x, p.y, p.z]).unwrap();
        }
    }
    let diagnostics = parse_json(&read("verification")).unwrap();
    let fidelity = diagnostics.get("roundtrip").unwrap();
    for key in [
        "bsn_canonical_byte_exact",
        "sim_roundtrip_bit_exact",
        "replay_canonical_byte_exact",
        "replay_structural_exact",
    ] {
        assert_eq!(
            fidelity.get(key).and_then(JsonValue::as_bool),
            Some(true),
            "{key}"
        );
    }
    assert_eq!(
        fidelity
            .get("replay_positions_hash")
            .and_then(JsonValue::as_str),
        Some(hash.hex().as_str())
    );
    assert_eq!(
        fidelity
            .get("trajectory_frames_verified")
            .and_then(JsonValue::as_i64),
        Some(decoded.frames.len() as i64)
    );
}

fn exercise(block: impl FnOnce(&Path, &mut dyn FnMut())) {
    let root = Scratch(scratch::create_dir(
        env!("CARGO_TARGET_TMPDIR"),
        "crash-rollback",
    ));
    let mut spec = CrashIoBridgeSpec::demo("barrier");
    let mut db = AssetDb::new();
    let note = db.upsert(
        "notes://draft",
        AssetKind::Generic,
        b"mine".to_vec(),
        Default::default(),
    );
    let first = run_crash_io_bridge(&spec, &root.0, &mut db).unwrap();
    check_outputs(&first, &db);
    let notes = first.out_dir.join("personal");
    fs::write(&notes, "untouched").unwrap();
    let previous = db.clone();
    spec.steps += 2;
    let mut denied = false;
    block(&first.artifact("manifest").unwrap().path, &mut || {
        let result = run_crash_io_bridge(&spec, &root.0, &mut db);
        assert!(matches!(result, Err(CrashIoBridgeError::Io { .. })));
        denied = true;
    });
    assert!(denied);
    assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
    assert!(db.records().eq(previous.records()));
    for record in previous.records() {
        assert_eq!(db.dependencies(record.id), previous.dependencies(record.id));
    }
    assert_eq!(fs::read(&notes).unwrap(), b"untouched");
    check_outputs(&first, &db);

    let retry = run_crash_io_bridge(&spec, &root.0, &mut db).unwrap();
    assert_ne!(retry.replay_text, first.replay_text);
    assert_ne!(
        retry.fidelity.replay_positions_hash,
        first.fidelity.replay_positions_hash
    );
    check_outputs(&retry, &db);
    assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
    assert_eq!(fs::read(&notes).unwrap(), b"untouched");
    assert_eq!(db.get(note), previous.get(note));
    let clean = run_crash_io_bridge(&spec, &root.0.join("clean"), &mut AssetDb::new()).unwrap();
    assert_eq!(retry.replay_text, clean.replay_text);
    assert_eq!(retry.verification_json, clean.verification_json);
    assert_eq!(retry.manifest_json, clean.manifest_json);
    assert_eq!(retry.fidelity, clean.fidelity);
}

#[test]
fn occupied_last_member_does_not_disturb_the_previous_replay() {
    exercise(|manifest, update| {
        let held = manifest.with_extension("held");
        fs::rename(manifest, &held).unwrap();
        fs::create_dir(manifest).unwrap();
        let other = manifest.join("other");
        fs::write(&other, "keep").unwrap();
        update();
        assert_eq!(fs::read(&other).unwrap(), b"keep");
        fs::rename(manifest, manifest.with_extension("personal")).unwrap();
        fs::rename(held, manifest).unwrap();
    });
}

#[cfg(unix)]
#[test]
fn read_only_job_directory_refuses_backup_and_allows_retry() {
    use std::os::unix::fs::PermissionsExt;
    exercise(|manifest, update| {
        let job = manifest.parent().unwrap();
        let permissions = job.metadata().unwrap().permissions();
        fs::set_permissions(job, fs::Permissions::from_mode(0o555)).unwrap();
        update();
        fs::set_permissions(job, permissions).unwrap();
    });
}

#[cfg(windows)]
#[test]
fn manifest_in_use_rolls_back_five_installs_and_allows_retry() {
    use std::os::windows::fs::OpenOptionsExt;
    exercise(|manifest, update| {
        let open = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(manifest)
            .unwrap();
        update();
        drop(open);
    });
}
