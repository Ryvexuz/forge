//! Verify a cut and its stereo mix together before refusal and after retry.

use desktop_studio::nle_delivery_bridge::{
    NleDeliveryError, NleDeliveryReport, NleDeliverySpec, run_nle_delivery_bridge,
};
use mediaio::png::decode_png_raw;
use nle::{EdlTrack, parse_edl};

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

fn scenario(cut: u64) -> NleDeliverySpec {
    let mut spec = NleDeliverySpec::demo("two_shots");
    spec.width = 160;
    spec.height = 96;
    spec.video_clips.truncate(2);
    spec.audio_clips.truncate(2);
    for i in 0..2 {
        let duration = if i == 0 { cut } else { 25 };
        let shot = &mut spec.video_clips[i];
        shot.duration_frames = duration;
        shot.dissolve_frames = 0;
        shot.split_at_frame = None;
        let clip = &mut spec.audio_clips[i];
        clip.source_frames = 40;
        clip.start_frame = if i == 0 { 0 } else { cut };
        clip.duration_frames = duration;
        clip.pan = if i == 0 { -1.0 } else { 1.0 };
    }
    spec
}

fn check(report: &NleDeliveryReport, spec: &NleDeliverySpec, db: &AssetDb) {
    assert_eq!(report.artifacts.len(), 4);
    for art in &report.artifacts {
        let bytes = fs::read(&art.path).unwrap();
        assert_eq!(sha256_hex(&bytes), art.sha256);
        assert_eq!(db.get_by_uri(&art.uri).unwrap().id, art.asset_id);
        assert!(db.get(art.asset_id).unwrap().payload.as_slice() == bytes.as_slice());
    }
    let read = |role| fs::read(&report.artifact(role).unwrap().path).unwrap();
    let poster = decode_png_raw(&read("poster"), &DecodeLimits::standard_4k()).unwrap();
    assert_eq!((poster.width, poster.height), report.poster_size);

    let text = String::from_utf8(read("edl")).unwrap();
    let edl = parse_edl(&text, report.timecode_rate).unwrap();
    assert_eq!(edl, report.edl);
    assert_eq!(edl.events.len(), 4);
    let cut = spec.video_clips[0].duration_frames;
    assert_eq!(report.program_frames, cut + 25);
    for (i, shot) in spec.video_clips.iter().enumerate() {
        let audio = &spec.audio_clips[i];
        let start = if i == 0 { 0 } else { cut };
        for (track, reel, source) in [
            (EdlTrack::Video, &shot.reel, shot.source_in_frame),
            (
                EdlTrack::AudioCh(audio.track),
                &audio.reel,
                audio.source_in_frame,
            ),
        ] {
            let event = edl
                .events
                .iter()
                .find(|e| e.track == track && &e.reel == reel)
                .unwrap();
            assert_eq!(event.rec_in.to_frame_index().unwrap(), start);
            assert_eq!(
                event.rec_out.to_frame_index().unwrap(),
                start + shot.duration_frames
            );
            assert_eq!(event.src_in.to_frame_index().unwrap(), source);
            assert_eq!(
                event.src_out.to_frame_index().unwrap(),
                source + shot.duration_frames
            );
        }
    }

    let spf = u64::from(spec.sample_rate / spec.fps);
    assert_eq!(report.wav_frames, (cut + 25) * spf);
    let pcm = decode(
        &report.artifact("mix").unwrap().path,
        spec.sample_rate,
        report.wav_frames,
    );
    let (left, right) = pcm.split_at((cut * spf) as usize);
    check_channel(left, 0);
    check_channel(right, 1);
    let meter = daw::measure_pcm16(&pcm, spec.sample_rate).unwrap();
    assert_eq!(meter.integrated_lufs, report.loudness.daw_integrated_lufs);
    assert_eq!(meter.true_peak_dbtp, report.loudness.daw_true_peak_dbtp);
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
        "movie-rollback",
    ));
    let mut db = AssetDb::new();
    let first_spec = scenario(25);
    let first = run_nle_delivery_bridge(&first_spec, &root.0, &mut db).unwrap();
    check(&first, &first_spec, &db);
    let note = first.out_dir.join("my notes");
    fs::write(&note, "independent").unwrap();
    let previous = db.clone();

    let spec = scenario(30);
    let mut failed = false;
    block(&first.artifact("manifest").unwrap().path, &mut || {
        let result = run_nle_delivery_bridge(&spec, &root.0, &mut db);
        assert!(matches!(result, Err(NleDeliveryError::Io { .. })));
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

    let retry = run_nle_delivery_bridge(&spec, &root.0, &mut db).unwrap();
    assert_ne!(retry.manifest_json, first.manifest_json);
    check(&retry, &spec, &db);
    assert_eq!(fs::read(&note).unwrap(), b"independent");
    assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
    let clean =
        run_nle_delivery_bridge(&scenario(30), &root.0.join("clean"), &mut AssetDb::new()).unwrap();
    assert_eq!(retry.manifest_json, clean.manifest_json);
    assert_eq!(retry.edl_text, clean.edl_text);

    assert_eq!(retry.events, clean.events);
    assert_eq!(retry.loudness, clean.loudness);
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
