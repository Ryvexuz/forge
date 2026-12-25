//! Stereo stems, master gain and loudness must survive a refused mixdown.

use desktop_studio::daw_mixdown_bridge::{
    DawMixdownError, DawMixdownReport, DawMixdownSpec, StemSource, run_daw_mixdown_bridge,
};
use foundation::json::{JsonValue, parse_json};

use crate::scratch;

use asset_db::{AssetDb, sha256_hex};
use mediaio::{audio::AudioSampleFormat, limits::DecodeLimits, wav::decode_wav};
use std::{
    fs,
    path::{Path, PathBuf},
};

fn decode(path: &Path, sample_rate: u32, frames: u64) -> Vec<[i16; 2]> {
    let audio = decode_wav(&fs::read(path).unwrap(), &DecodeLimits::standard_4k()).unwrap();
    assert_eq!(audio.format, AudioSampleFormat::I16);
    assert_eq!(audio.channels, 2);
    assert_eq!(audio.sample_rate, sample_rate);
    assert_eq!(audio.data.len() as u64, frames * 4);
    audio
        .data
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&[a, b, c, d]| [i16::from_le_bytes([a, b]), i16::from_le_bytes([c, d])])
        .collect()
}

fn check_channel(samples: &[[i16; 2]], channel: usize) {
    assert!(samples.iter().any(|s| s[channel] != 0));
    assert!(samples.iter().all(|s| s[1 - channel] == 0));
}

fn scenario(hz: f64) -> DawMixdownSpec {
    let mut spec = DawMixdownSpec::demo("album");
    spec.program_frames = 25;
    let mut left = spec.stems[0].clone();
    left.name = "bass".into();
    left.pan = -1.0;
    left.aux_send_gain = 0.0;
    left.duration_frames = 25;
    let mut right = left.clone();
    right.name = "answer".into();
    right.pan = 1.0;
    right.source = StemSource::Tone {
        freq_hz: hz,
        harmonic_mix: 0.15,
        amplitude: 0.25,
    };
    spec.stems = vec![left, right];
    spec
}

fn check(report: &DawMixdownReport, spec: &DawMixdownSpec, db: &AssetDb) {
    assert_eq!(report.artifacts.len(), 5);
    for art in &report.artifacts {
        let bytes = fs::read(&art.path).unwrap();
        assert_eq!(sha256_hex(&bytes), art.sha256);
        assert_eq!(db.get_by_uri(&art.uri).unwrap().id, art.asset_id);
        assert!(db.get(art.asset_id).unwrap().payload.as_slice() == bytes.as_slice());
    }
    let json = fs::read_to_string(&report.artifact("delivery_report").unwrap().path).unwrap();
    assert_eq!(json, report.report_json);
    let delivery = parse_json(&json).unwrap();
    let rows = delivery.get("stems").and_then(JsonValue::as_array).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(report.stems.len(), 2);
    let frames = spec.program_frames * u64::from(spec.sample_rate / spec.fps);
    assert_eq!(frames, report.total_audio_frames);
    for (channel, expected) in ["bass", "answer"].iter().copied().enumerate() {
        let stem = &report.stems[channel];
        assert_eq!(stem.name, expected);
        assert_eq!(
            rows[channel].get("name").and_then(JsonValue::as_str),
            Some(expected)
        );
        let art = report.artifact(&format!("stem:{expected}")).unwrap();
        assert_eq!(art.file, format!("stem_{expected}.wav"));
        assert_eq!(stem.wav_file, art.file);
        let pcm = decode(&art.path, spec.sample_rate, frames);
        check_channel(&pcm, channel);
        let meter = daw::measure_pcm16(&pcm, spec.sample_rate).unwrap();
        assert_eq!(stem.integrated_lufs, Some(meter.integrated_lufs));
        assert_eq!(stem.true_peak_dbtp, Some(meter.true_peak_dbtp));
    }
    let master = report.artifact("master_wav").unwrap();
    let pcm = decode(&master.path, spec.sample_rate, frames);
    assert!(pcm.iter().any(|s| s[0] != 0 && s[1] != 0 && s[0] != s[1]));
    let meter = daw::measure_pcm16(&pcm, spec.sample_rate).unwrap();
    assert_eq!(meter.clipped_samples, 0);
    assert_eq!(
        meter.integrated_lufs,
        report.master_loudness.daw_integrated_lufs
    );
    assert_eq!(
        meter.true_peak_dbtp,
        report.master_loudness.daw_true_peak_dbtp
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
        "audio-rollback",
    ));
    let mut db = AssetDb::new();
    let first_spec = scenario(330.0);
    let first = run_daw_mixdown_bridge(&first_spec, &root.0, &mut db).unwrap();
    check(&first, &first_spec, &db);
    let note = first.out_dir.join("my notes");
    fs::write(&note, "independent").unwrap();
    let previous = db.clone();

    let spec = scenario(440.0);
    let mut failed = false;
    block(&first.artifact("manifest").unwrap().path, &mut || {
        let result = run_daw_mixdown_bridge(&spec, &root.0, &mut db);
        assert!(matches!(result, Err(DawMixdownError::Io { .. })));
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

    let retry = run_daw_mixdown_bridge(&spec, &root.0, &mut db).unwrap();
    assert_ne!(retry.manifest_json, first.manifest_json);
    check(&retry, &spec, &db);
    assert_eq!(fs::read(&note).unwrap(), b"independent");
    assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
    let clean =
        run_daw_mixdown_bridge(&scenario(440.0), &root.0.join("clean"), &mut AssetDb::new())
            .unwrap();
    assert_eq!(retry.manifest_json, clean.manifest_json);
    assert_eq!(retry.report_json, clean.report_json);

    assert_eq!(retry.stems, clean.stems);
    assert_eq!(retry.master_loudness, clean.master_loudness);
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
