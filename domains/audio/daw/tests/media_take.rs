//! GAP6-01: Import a stereo 48 kHz FLAC sample range from a real movie file into a `daw::Project`
//! take, verify the software backend and exact signed PCM16 samples, trim/punch/save/reload in
//! isolation, and verify strict transactional rollback on every error path.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use daw::decode_pcm16_wav;
use daw::project::{
    Bounce, Bus, FlacTakeRequest, MediaTakeError, Point, Project, SampleRange, Strip,
};
use mediaio::audio::{AudioBuffer, AudioSampleFormat};
use mediaio::codec::{
    AudioCodec, AudioStreamConfig, BackendStatus, CodecBackendId, CodecDirection, CodecError,
    CodecId, CodecRegistry, VideoCodec, VideoStreamConfig,
};
use mediaio::limits::DecodeLimits;
use mediaio::pattern::generate_yuv420_frame;
use mediaio::pipeline::MediaStreamWriter;
use timeline::time::Time;

const W: u32 = 256;
const H: u32 = 256;
const FPS: u32 = 30;
const FRAMES: u32 = 6;
const SAMPLE_RATE: u32 = 48_000;
const AUDIO_FRAMES: usize = 9_600;
const AUDIO_PER_VIDEO: usize = AUDIO_FRAMES / FRAMES as usize;

const RANGE_START: u64 = 4_579;
const RANGE_END: u64 = 9_261;
const RANGE_LEN: usize = (RANGE_END - RANGE_START) as usize; // 4_682
const DEST_SAMPLE: i64 = 137;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "broadsword_daw_media_take_{tag}_{}_{seq}_{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn t(samples: i64) -> Time {
    Time::from_samples(samples, i64::from(SAMPLE_RATE)).expect("valid sample time")
}

fn point(samples: i64, value: f64) -> Point {
    Point {
        tick: t(samples).0,
        value,
    }
}

fn pcm_wav(frames: &[[i16; 2]]) -> Vec<u8> {
    let flat: Vec<i16> = frames.iter().flatten().copied().collect();
    mediaio::encode_pcm16_stereo_wav_bytes(SAMPLE_RATE, &flat)
}

/// Asserts the isolated royalty-free registry has staged LGPL FFmpeg ready for FFV1 and FLAC
/// without probing any excluded GPU or legacy backend.
fn royalty_free_registry() -> CodecRegistry {
    let registry = CodecRegistry::royalty_free_only();
    assert_eq!(
        registry.restricted_to(),
        Some(CodecBackendId::FfmpegRoyaltyFree)
    );
    for cap in registry.capabilities() {
        for attempt in &cap.attempts {
            if attempt.backend != CodecBackendId::FfmpegRoyaltyFree {
                assert_eq!(
                    attempt.status,
                    BackendStatus::DisabledByPolicy,
                    "{cap:?}: excluded backend must stay disabled by policy"
                );
                assert_eq!(
                    attempt.version, None,
                    "{cap:?}: excluded backend must never be probed"
                );
            }
        }
    }
    for (codec, direction) in [
        (CodecId::Video(VideoCodec::Ffv1), CodecDirection::Encode),
        (CodecId::Video(VideoCodec::Ffv1), CodecDirection::Decode),
        (CodecId::Audio(AudioCodec::Flac), CodecDirection::Encode),
        (CodecId::Audio(AudioCodec::Flac), CodecDirection::Decode),
    ] {
        assert_eq!(
            registry.selected_backend(codec, direction),
            Some(CodecBackendId::FfmpegRoyaltyFree),
            "{codec:?} {direction:?}: staged LGPL FFmpeg software backend must be selected"
        );
    }
    registry
}

/// 9,600 distinct stereo i16 frames: sine on left, signed ramp on right, plus pinned boundary
/// codes around `[4579, 9261)` (including `i16::MIN` / `i16::MAX`) to catch off-by-one or sign
/// scaling bugs immediately.
fn source_audio_frames() -> Vec<[i16; 2]> {
    let mut frames = Vec::with_capacity(AUDIO_FRAMES);
    for i in 0..AUDIO_FRAMES {
        let sec = i as f64 / f64::from(SAMPLE_RATE);
        let l = (12_000.0 * (std::f64::consts::TAU * 440.0 * sec).sin()).round() as i16;
        let r = (i as i32 - 4_800) as i16;
        frames.push([l, r]);
    }
    frames[RANGE_START as usize - 1] = [11_111, -22_222];
    frames[RANGE_START as usize] = [i16::MIN, i16::MAX];
    frames[RANGE_START as usize + 1] = [-12_345, 23_456];
    frames[RANGE_END as usize - 1] = [i16::MAX, i16::MIN];
    frames[RANGE_END as usize] = [-11_111, 22_222];
    frames
}

fn frames_to_i16_buffer(frames: &[[i16; 2]], sample_rate: u32) -> AudioBuffer {
    let mut data = Vec::with_capacity(frames.len() * 4);
    for &[l, r] in frames {
        data.extend_from_slice(&l.to_le_bytes());
        data.extend_from_slice(&r.to_le_bytes());
    }
    AudioBuffer {
        sample_rate,
        channels: 2,
        format: AudioSampleFormat::I16,
        data,
    }
}

/// Muxes six FFV1 frames (stream 0) and 9,600 stereo 48 kHz FLAC sample frames (stream 1) using
/// the real [`MediaStreamWriter`] through the isolated royalty-free registry.
fn write_ffv1_flac_movie(registry: &CodecRegistry, path: &Path) -> Vec<[i16; 2]> {
    let vcfg = VideoStreamConfig::encode(VideoCodec::Ffv1, W, H, FPS);
    let acfg = AudioStreamConfig::encode(AudioCodec::Flac, SAMPLE_RATE, 2, AudioSampleFormat::I16);
    let mut writer = MediaStreamWriter::create_with_registry(
        registry,
        path,
        Some("matroska"),
        Some(&vcfg),
        Some(&acfg),
    )
    .expect("create FFV1+FLAC Matroska movie through royalty-free registry");
    assert_eq!(
        writer.video_backend(),
        Some(CodecBackendId::FfmpegRoyaltyFree)
    );
    assert_eq!(
        writer.audio_backend(),
        Some(CodecBackendId::FfmpegRoyaltyFree)
    );
    let frames = source_audio_frames();
    let audio = frames_to_i16_buffer(&frames, SAMPLE_RATE);
    for i in 0..FRAMES {
        let mut vf = generate_yuv420_frame(W, H, i);
        vf.pts = i64::from(i);
        writer.write_video_frame(&vf).expect("write FFV1 frame");
        let byte_start = i as usize * AUDIO_PER_VIDEO * 4;
        writer
            .write_audio(&AudioBuffer {
                data: audio.data[byte_start..byte_start + AUDIO_PER_VIDEO * 4].to_vec(),
                ..audio.clone()
            })
            .expect("write FLAC audio chunk");
    }
    assert_eq!(writer.video_frames_written(), u64::from(FRAMES));
    writer.finish().expect("finish FFV1+FLAC writer");
    frames
}

fn write_audio_only_mkv(
    registry: &CodecRegistry,
    path: &Path,
    codec: AudioCodec,
    audio: &AudioBuffer,
) {
    let acfg = AudioStreamConfig::encode(codec, audio.sample_rate, audio.channels, audio.format);
    let mut writer = MediaStreamWriter::create_with_registry(
        registry,
        path,
        Some("matroska"),
        None,
        Some(&acfg),
    )
    .expect("create audio-only Matroska file");
    assert_eq!(
        writer.audio_backend(),
        Some(CodecBackendId::FfmpegRoyaltyFree)
    );
    writer.write_audio(audio).expect("write audio samples");
    writer.finish().expect("finish audio-only writer");
}

fn assert_unchanged(project: &Project, before_doc: &[u8], before_bounce: &Bounce, what: &str) {
    let after_doc = project.save().expect("save after rejected import");
    assert_eq!(
        after_doc, before_doc,
        "{what}: saved archive bytes changed after failed import"
    );
    let after_bounce = project.bounce(None).expect("bounce after rejected import");
    assert_eq!(
        after_bounce.master, before_bounce.master,
        "{what}: bounced master WAV changed after failed import"
    );
    assert_eq!(
        after_bounce.stems, before_bounce.stems,
        "{what}: bounced stem WAVs changed after failed import"
    );
}

#[test]
fn import_flac_range_from_ffv1_movie_verifies_backend_exact_samples_and_silence() {
    let registry = royalty_free_registry();
    let tmp = TempDir::new("exact_range");
    let movie_path = tmp.path.join("six_frame_av.mkv");
    let source = write_ffv1_flac_movie(&registry, &movie_path);

    let project_len = 5_000_usize;
    let mut project = Project::new(t(project_len as i64)).expect("new v1 project");
    let range = SampleRange::new(RANGE_START, RANGE_END);
    assert_eq!(range.frame_count(), Some(RANGE_LEN as u64));

    let report = project
        .import_flac_take(FlacTakeRequest {
            path: &movie_path,
            stream_index: 1,
            source_range: range,
            destination: t(DEST_SAMPLE),
            track_name: "MovieAudio",
            limits: DecodeLimits::standard_4k(),
        })
        .expect("import [4579, 9261) FLAC range at sample 137");

    assert_eq!(report.backend, CodecBackendId::FfmpegRoyaltyFree);
    assert!(
        report
            .backend_version
            .as_deref()
            .is_some_and(|v| !v.is_empty()),
        "expected non-empty software backend version, got {:?}",
        report.backend_version
    );
    assert_eq!(report.stream_index, 1);
    assert_eq!(report.sample_rate, SAMPLE_RATE);
    assert_eq!(report.channels, 2);
    assert_eq!(report.source_range, range);
    assert_eq!(report.copied_frames, RANGE_LEN);
    assert!(
        report.scanned_frames >= RANGE_END && report.scanned_frames <= AUDIO_FRAMES as u64,
        "unexpected scanned_frames {}",
        report.scanned_frames
    );

    let bounced = project.bounce(None).expect("bounce imported take");
    assert_eq!(bounced.stems.len(), 1);
    assert_eq!(bounced.stems[0].0, "MovieAudio");

    let (rate, stem) = decode_pcm16_wav(&bounced.stems[0].1).expect("decode stem WAV");
    assert_eq!(rate, SAMPLE_RATE);
    assert_eq!(stem.len(), project_len);

    let dest = DEST_SAMPLE as usize;
    let dest_end = dest + RANGE_LEN; // 4_819
    assert_eq!(dest_end, 4_819);

    assert!(
        stem[..dest].iter().all(|&f| f == [0, 0]),
        "leading region [0, 137) must be exact silence"
    );
    assert_eq!(
        &stem[dest..dest_end],
        &source[RANGE_START as usize..RANGE_END as usize],
        "bounced stem samples in [137, 4819) must match source [4579, 9261) bit-for-bit"
    );
    assert!(
        stem[dest_end..].iter().all(|&f| f == [0, 0]),
        "trailing region [4819, 5000) must be exact silence"
    );
}

#[test]
fn trim_punch_save_and_reload_in_isolation_matches_independent_pcm_reference() {
    let registry = royalty_free_registry();
    let project_len = 5_200_usize;

    let (source_slice, doc) = {
        let tmp = TempDir::new("edit_reload");
        let movie_path = tmp.path.join("edit_source.mkv");
        let source = write_ffv1_flac_movie(&registry, &movie_path);
        let expected_slice = source[RANGE_START as usize..RANGE_END as usize].to_vec();

        let mut p = Project::new(t(project_len as i64)).expect("new project");
        // Companion track so the master mixdown exercises genuine multi-track summing.
        let bed: Vec<[i16; 2]> = (0..1_200_i32)
            .map(|i| {
                let v = ((i * 7) % 1_600 - 800) as i16;
                [v, -v / 2]
            })
            .collect();
        p.record("Bed", t(100), &bed).expect("record companion bed");

        let report = p
            .import_flac_take(FlacTakeRequest {
                path: &movie_path,
                stream_index: 1,
                source_range: SampleRange::new(RANGE_START, RANGE_END),
                destination: t(DEST_SAMPLE),
                track_name: "Dialogue",
                limits: DecodeLimits::standard_4k(),
            })
            .expect("import FLAC take");
        assert_eq!(report.backend, CodecBackendId::FfmpegRoyaltyFree);
        assert_eq!(report.copied_frames, RANGE_LEN);

        // Trim both head (400 frames) and tail (2,282 frames), and move clip start to 250.
        p.place("Dialogue", t(250), t(400), t(2_000))
            .expect("trim and reposition take");

        // Punch 128 distinct signed frames into the visible region at timeline sample 600.
        let punch: Vec<[i16; 2]> = (0..128)
            .map(|i| [-(i as i16 * 67 + 15), i as i16 * 53 - 900])
            .collect();
        p.punch("Dialogue", t(600), &punch)
            .expect("punch into trimmed take");

        // Apply non-trivial strip automation and master level.
        p.set_strip(
            "Dialogue",
            Strip {
                pan: -0.25,
                gain: vec![point(250, 0.4), point(1_250, 0.8), point(2_249, 0.5)],
                ..Strip::default()
            },
        )
        .expect("set Dialogue strip");
        p.set_master(0.85, false).expect("set master gain");

        let doc = p.save().expect("save edited project");
        // Explicitly remove the movie before leaving the block so reload cannot read it.
        std::fs::remove_file(&movie_path).expect("remove source movie before reload");
        assert!(!movie_path.exists());
        (expected_slice, doc)
    };

    // Reload archive in complete isolation (source movie and temp dir are gone).
    let mut reloaded = Project::load(&doc).expect("reload archive in isolation");
    assert_eq!(
        reloaded.save().expect("resave reloaded archive"),
        doc,
        "reloaded archive must round-trip byte-identically"
    );

    // Build an independent reference project from plain PCM WAV with identical edits.
    let mut reference = Project::new(t(project_len as i64)).expect("new reference project");
    let bed: Vec<[i16; 2]> = (0..1_200_i32)
        .map(|i| {
            let v = ((i * 7) % 1_600 - 800) as i16;
            [v, -v / 2]
        })
        .collect();
    reference
        .record("Bed", t(100), &bed)
        .expect("record reference bed");
    reference
        .import("Dialogue", t(DEST_SAMPLE), &pcm_wav(&source_slice))
        .expect("import reference PCM WAV");
    reference
        .place("Dialogue", t(250), t(400), t(2_000))
        .expect("trim reference take");
    let punch: Vec<[i16; 2]> = (0..128)
        .map(|i| [-(i as i16 * 67 + 15), i as i16 * 53 - 900])
        .collect();
    reference
        .punch("Dialogue", t(600), &punch)
        .expect("punch reference take");
    reference
        .set_strip(
            "Dialogue",
            Strip {
                pan: -0.25,
                gain: vec![point(250, 0.4), point(1_250, 0.8), point(2_249, 0.5)],
                ..Strip::default()
            },
        )
        .expect("set reference strip");
    reference
        .set_master(0.85, false)
        .expect("set reference master");

    let got = reloaded.bounce(None).expect("bounce reloaded project");
    let want = reference.bounce(None).expect("bounce reference project");
    assert_eq!(
        got.stems.len(),
        want.stems.len(),
        "stem count must match reference"
    );
    for ((g_name, g_wav), (w_name, w_wav)) in got.stems.iter().zip(&want.stems) {
        assert_eq!(g_name, w_name);
        assert_eq!(
            decode_pcm16_wav(g_wav).expect("decode reloaded stem"),
            decode_pcm16_wav(w_wav).expect("decode reference stem"),
            "edited stem `{g_name}` must match independent PCM reference"
        );
        assert_eq!(g_wav, w_wav, "edited stem `{g_name}` WAV bytes must match");
    }
    assert_eq!(
        decode_pcm16_wav(&got.master).expect("decode reloaded master"),
        decode_pcm16_wav(&want.master).expect("decode reference master"),
        "edited master must match independent PCM reference"
    );
    assert_eq!(
        got.master, want.master,
        "edited master WAV bytes must match"
    );

    // Re-expose both trimmed handles after isolated reload and confirm full handle retention
    // plus exact punch offset.
    reloaded
        .place("Dialogue", t(100), t(0), t(RANGE_LEN as i64))
        .expect("re-expose reloaded handles");
    reference
        .place("Dialogue", t(100), t(0), t(RANGE_LEN as i64))
        .expect("re-expose reference handles");
    let got_full = reloaded.bounce(None).expect("bounce full handles");
    let want_full = reference
        .bounce(None)
        .expect("bounce reference full handles");
    assert_eq!(
        got_full.stems, want_full.stems,
        "re-exposed handles stem must match reference"
    );
    assert_eq!(
        got_full.master, want_full.master,
        "re-exposed handles master must match reference"
    );
}

#[test]
fn import_errors_are_transactional_preserving_saved_archive_and_bounce() {
    let registry = royalty_free_registry();
    let tmp = TempDir::new("errors");

    // 1. Primary 6-frame FFV1 (stream 0) + 9,600-frame 48 kHz stereo FLAC (stream 1) movie.
    let movie_path = tmp.path.join("valid_av.mkv");
    write_ffv1_flac_movie(&registry, &movie_path);

    // 2. 44.1 kHz stereo FLAC file (stream 0).
    let rate_44100_path = tmp.path.join("rate_44100.mkv");
    let frames_44100: Vec<[i16; 2]> = (0..1_024)
        .map(|i| [i as i16 * 3, -(i as i16 * 5)])
        .collect();
    write_audio_only_mkv(
        &registry,
        &rate_44100_path,
        AudioCodec::Flac,
        &frames_to_i16_buffer(&frames_44100, 44_100),
    );

    // 3. Mono 48 kHz FLAC file (stream 0).
    let mono_path = tmp.path.join("mono_48k.mkv");
    let mut mono_bytes = Vec::with_capacity(1_024 * 2);
    for i in 0..1_024_i16 {
        mono_bytes.extend_from_slice(&(i * 7).to_le_bytes());
    }
    write_audio_only_mkv(
        &registry,
        &mono_path,
        AudioCodec::Flac,
        &AudioBuffer {
            sample_rate: SAMPLE_RATE,
            channels: 1,
            format: AudioSampleFormat::I16,
            data: mono_bytes,
        },
    );

    // 4. 24-bit (in I32 container) 48 kHz stereo FLAC with non-zero low precision bits inside the
    //    requested range so narrowing to PCM16 is lossy and must be rejected.
    let lossy_24bit_path = tmp.path.join("lossy_24bit.mkv");
    let mut i32_bytes = Vec::with_capacity(512 * 8);
    for i in 0..512_i32 {
        let l = (i << 16) | if i == 100 { 1 << 8 } else { 0 };
        let r = (-i) << 16;
        i32_bytes.extend_from_slice(&l.to_le_bytes());
        i32_bytes.extend_from_slice(&r.to_le_bytes());
    }
    write_audio_only_mkv(
        &registry,
        &lossy_24bit_path,
        AudioCodec::Flac,
        &AudioBuffer {
            sample_rate: SAMPLE_RATE,
            channels: 2,
            format: AudioSampleFormat::I32,
            data: i32_bytes,
        },
    );

    // 5. Non-FLAC royalty-free audio codec (PCM S16LE in Matroska) on stream 0.
    let pcm_mkv_path = tmp.path.join("pcm_not_flac.mkv");
    let pcm_frames: Vec<[i16; 2]> = (0..512).map(|i| [i as i16, -(i as i16)]).collect();
    write_audio_only_mkv(
        &registry,
        &pcm_mkv_path,
        AudioCodec::PcmS16Le,
        &frames_to_i16_buffer(&pcm_frames, SAMPLE_RATE),
    );

    // Baseline project with an existing take so save() and bounce() both produce real data.
    let mut project = Project::new(t(5_000)).expect("new project");
    project
        .record("Base", t(20), &[[100, -200], [300, -400], [500, -600]])
        .expect("record baseline take");
    let before_doc = project.save().expect("save baseline");
    let before_bounce = project.bounce(None).expect("bounce baseline");
    let limits = DecodeLimits::standard_4k();

    // (a) Video stream index (stream 0 is FFV1 video, audio is stream 1).
    let err = project
        .import_flac_take(FlacTakeRequest {
            path: &movie_path,
            stream_index: 0,
            source_range: SampleRange::new(0, 64),
            destination: t(0),
            track_name: "VideoStream",
            limits,
        })
        .expect_err("video stream index must fail");
    assert!(
        matches!(err, MediaTakeError::Media(CodecError::Container(_))),
        "expected container error for video stream index, got {err:?}"
    );
    assert_unchanged(&project, &before_doc, &before_bounce, "video stream index");

    // (b) Out-of-bounds stream index.
    let err = project
        .import_flac_take(FlacTakeRequest {
            path: &movie_path,
            stream_index: 9,
            source_range: SampleRange::new(0, 64),
            destination: t(0),
            track_name: "MissingStream",
            limits,
        })
        .expect_err("missing stream index must fail");
    assert!(
        matches!(err, MediaTakeError::Media(_)),
        "expected Media error for out-of-bounds stream index, got {err:?}"
    );
    assert_unchanged(
        &project,
        &before_doc,
        &before_bounce,
        "missing stream index",
    );

    // (c) 44.1 kHz audio stream.
    let err = project
        .import_flac_take(FlacTakeRequest {
            path: &rate_44100_path,
            stream_index: 0,
            source_range: SampleRange::new(0, 256),
            destination: t(0),
            track_name: "Rate44100",
            limits,
        })
        .expect_err("44.1 kHz FLAC must fail");
    assert_eq!(
        err,
        MediaTakeError::UnsupportedSampleRate {
            expected: SAMPLE_RATE,
            actual: 44_100,
        }
    );
    assert_unchanged(&project, &before_doc, &before_bounce, "44.1 kHz stream");

    // (d) Mono 48 kHz FLAC stream.
    let err = project
        .import_flac_take(FlacTakeRequest {
            path: &mono_path,
            stream_index: 0,
            source_range: SampleRange::new(0, 256),
            destination: t(0),
            track_name: "Mono",
            limits,
        })
        .expect_err("mono FLAC must fail");
    assert_eq!(
        err,
        MediaTakeError::UnsupportedChannels {
            expected: 2,
            actual: 1,
        }
    );
    assert_unchanged(&project, &before_doc, &before_bounce, "mono stream");

    // (e) Past-EOF range (partially past end and wholly past end of 9,600 frames).
    let err = project
        .import_flac_take(FlacTakeRequest {
            path: &movie_path,
            stream_index: 1,
            source_range: SampleRange::new(9_000, 9_601),
            destination: t(0),
            track_name: "PastEofPartial",
            limits,
        })
        .expect_err("partially past-EOF range must fail");
    assert_eq!(
        err,
        MediaTakeError::EarlyEof {
            requested_end: 9_601,
            decoded_frames: AUDIO_FRAMES as u64,
        }
    );
    assert_unchanged(&project, &before_doc, &before_bounce, "past-EOF partial");

    let err = project
        .import_flac_take(FlacTakeRequest {
            path: &movie_path,
            stream_index: 1,
            source_range: SampleRange::new(9_600, 9_700),
            destination: t(0),
            track_name: "PastEofFull",
            limits,
        })
        .expect_err("wholly past-EOF range must fail");
    assert_eq!(
        err,
        MediaTakeError::EarlyEof {
            requested_end: 9_700,
            decoded_frames: AUDIO_FRAMES as u64,
        }
    );
    assert_unchanged(&project, &before_doc, &before_bounce, "past-EOF full");

    // (f) Empty and inverted ranges.
    for bad_range in [SampleRange::new(100, 100), SampleRange::new(200, 100)] {
        let err = project
            .import_flac_take(FlacTakeRequest {
                path: &movie_path,
                stream_index: 1,
                source_range: bad_range,
                destination: t(0),
                track_name: "BadRange",
                limits,
            })
            .expect_err("empty/inverted range must fail");
        assert_eq!(err, MediaTakeError::InvalidRange(bad_range));
        assert_unchanged(&project, &before_doc, &before_bounce, "invalid range");
    }

    // (g) Duplicate take name (also validates pre-decode via `added` even on a nonexistent file).
    let nonexistent = tmp.path.join("does_not_exist.mkv");
    let err = project
        .import_flac_take(FlacTakeRequest {
            path: &nonexistent,
            stream_index: 1,
            source_range: SampleRange::new(0, 64),
            destination: t(0),
            track_name: "Base",
            limits,
        })
        .expect_err("duplicate take name must fail before opening media");
    assert!(
        matches!(err, MediaTakeError::Project(_)),
        "expected Project error for duplicate name before file open, got {err:?}"
    );
    assert_unchanged(&project, &before_doc, &before_bounce, "duplicate take name");

    // (h) Project overrun (range length + destination exceeds project duration 5,000), checked
    //     pre-decode via `added`.
    let err = project
        .import_flac_take(FlacTakeRequest {
            path: &nonexistent,
            stream_index: 1,
            source_range: SampleRange::new(RANGE_START, RANGE_END),
            destination: t(400), // 400 + 4,682 = 5,082 > 5,000
            track_name: "Overrun",
            limits,
        })
        .expect_err("project overrun must fail before opening media");
    assert!(
        matches!(err, MediaTakeError::Project(_)),
        "expected Project error for project overrun, got {err:?}"
    );
    assert_unchanged(&project, &before_doc, &before_bounce, "project overrun");

    // Sub-sample destination time must also fail pre-decode.
    let err = project
        .import_flac_take(FlacTakeRequest {
            path: &nonexistent,
            stream_index: 1,
            source_range: SampleRange::new(0, 64),
            destination: Time(1),
            track_name: "SubSample",
            limits,
        })
        .expect_err("non-sample-aligned destination Time must fail");
    assert!(
        matches!(err, MediaTakeError::Project(_)),
        "expected Project error for sub-sample time, got {err:?}"
    );
    assert_unchanged(&project, &before_doc, &before_bounce, "sub-sample time");

    // (i) Lossy narrowing from 24-bit FLAC to PCM16.
    let err = project
        .import_flac_take(FlacTakeRequest {
            path: &lossy_24bit_path,
            stream_index: 0,
            source_range: SampleRange::new(50, 200),
            destination: t(0),
            track_name: "Lossy24",
            limits,
        })
        .expect_err("24-bit sample with non-zero lower bits must fail with LossyNarrowing");
    assert_eq!(
        err,
        MediaTakeError::LossyNarrowing {
            frame: 100,
            channel: 0,
            format: AudioSampleFormat::I32,
        }
    );
    assert_unchanged(&project, &before_doc, &before_bounce, "lossy narrowing");

    // (j) Non-FLAC audio stream (PCM S16LE in Matroska).
    let err = project
        .import_flac_take(FlacTakeRequest {
            path: &pcm_mkv_path,
            stream_index: 0,
            source_range: SampleRange::new(0, 64),
            destination: t(0),
            track_name: "NotFlac",
            limits,
        })
        .expect_err("non-FLAC audio stream must fail");
    assert_eq!(err, MediaTakeError::UnsupportedCodec(AudioCodec::PcmS16Le));
    assert_unchanged(&project, &before_doc, &before_bounce, "non-FLAC codec");

    // (k) DecodeLimits exceeded:
    //     - preflight: max_frames < source_range.end, max_channels < 2, max_bytes small.
    //     - post-preflight decode: source_range.end fits max_frames, but the final decoded FLAC
    //       block exceeds max_frames.
    let err = project
        .import_flac_take(FlacTakeRequest {
            path: &movie_path,
            stream_index: 1,
            source_range: SampleRange::new(RANGE_START, RANGE_END),
            destination: t(0),
            track_name: "LimitFrames",
            limits: DecodeLimits {
                max_frames: 5_000,
                ..limits
            },
        })
        .expect_err("max_frames below source_range.end must fail");
    assert!(
        matches!(err, MediaTakeError::LimitsExceeded(_)),
        "expected LimitsExceeded for max_frames, got {err:?}"
    );
    assert_unchanged(
        &project,
        &before_doc,
        &before_bounce,
        "DecodeLimits max_frames",
    );

    let mut block_probe = Project::new(t(5_000)).expect("new project for FLAC block probe");
    let probe_report = block_probe
        .import_flac_take(FlacTakeRequest {
            path: &movie_path,
            stream_index: 1,
            source_range: SampleRange::new(RANGE_START, RANGE_END),
            destination: t(0),
            track_name: "BlockProbe",
            limits,
        })
        .expect("control import for FLAC block size");
    assert!(
        probe_report.scanned_frames > RANGE_END,
        "final decoded FLAC block must extend past RANGE_END ({RANGE_END}), scanned {}",
        probe_report.scanned_frames
    );
    let err = project
        .import_flac_take(FlacTakeRequest {
            path: &movie_path,
            stream_index: 1,
            source_range: SampleRange::new(RANGE_START, RANGE_END),
            destination: t(0),
            track_name: "LimitFinalFlacBlock",
            limits: DecodeLimits {
                max_frames: RANGE_END,
                ..limits
            },
        })
        .expect_err("final decoded FLAC block exceeding max_frames must fail");
    let expected_block_msg = format!(
        "frame count {} exceeds max_frames {RANGE_END}",
        probe_report.scanned_frames
    );
    assert!(
        matches!(&err, MediaTakeError::LimitsExceeded(msg) if msg.contains(&expected_block_msg)),
        "expected LimitsExceeded containing {expected_block_msg:?}, got {err:?}"
    );
    assert_unchanged(
        &project,
        &before_doc,
        &before_bounce,
        "DecodeLimits final FLAC block max_frames",
    );
    let mut exact_limit_proj = Project::new(t(5_000)).expect("new project for exact block limit");
    exact_limit_proj
        .import_flac_take(FlacTakeRequest {
            path: &movie_path,
            stream_index: 1,
            source_range: SampleRange::new(RANGE_START, RANGE_END),
            destination: t(0),
            track_name: "ExactBlockLimit",
            limits: DecodeLimits {
                max_frames: probe_report.scanned_frames,
                ..limits
            },
        })
        .expect("max_frames equal to final decoded FLAC block end must succeed");

    let err = project
        .import_flac_take(FlacTakeRequest {
            path: &movie_path,
            stream_index: 1,
            source_range: SampleRange::new(0, 128),
            destination: t(0),
            track_name: "LimitChannels",
            limits: DecodeLimits {
                max_channels: 1,
                ..limits
            },
        })
        .expect_err("max_channels=1 must fail for stereo FLAC");
    assert!(
        matches!(err, MediaTakeError::LimitsExceeded(_)),
        "expected LimitsExceeded for max_channels, got {err:?}"
    );
    assert_unchanged(
        &project,
        &before_doc,
        &before_bounce,
        "DecodeLimits max_channels",
    );

    let err = project
        .import_flac_take(FlacTakeRequest {
            path: &movie_path,
            stream_index: 1,
            source_range: SampleRange::new(0, 128),
            destination: t(0),
            track_name: "LimitBytes",
            limits: DecodeLimits {
                max_bytes: 256,
                ..limits
            },
        })
        .expect_err("undersized max_bytes must fail");
    assert!(
        matches!(err, MediaTakeError::LimitsExceeded(_)),
        "expected LimitsExceeded for max_bytes, got {err:?}"
    );
    assert_unchanged(
        &project,
        &before_doc,
        &before_bounce,
        "DecodeLimits max_bytes",
    );

    // (l) Track-count capacity overrun in a v1 project (16 tracks max): 17th take must fail
    //     pre-decode and preserve saved archive and bounce.
    let mut full_v1 = Project::new(t(512)).expect("new full v1 project");
    for idx in 0..16 {
        full_v1
            .record(
                &format!("T{idx}"),
                t(0),
                &[[10 + idx as i16, -(10 + idx as i16)]],
            )
            .expect("record v1 track");
    }
    let full_doc = full_v1.save().expect("save full v1");
    let full_bounce = full_v1.bounce(None).expect("bounce full v1");
    let err = full_v1
        .import_flac_take(FlacTakeRequest {
            path: &nonexistent,
            stream_index: 1,
            source_range: SampleRange::new(0, 16),
            destination: t(0),
            track_name: "T16",
            limits,
        })
        .expect_err("17th track in v1 project must fail");
    assert!(
        matches!(err, MediaTakeError::Project(_)),
        "expected Project error for v1 track-count overrun, got {err:?}"
    );
    assert_unchanged(&full_v1, &full_doc, &full_bounce, "v1 track-count overrun");

    // (m) V2 project: duplicate track name colliding with an aux bus is also rejected transactionally.
    let mut v2 = Project::new_v2(t(5_000)).expect("new v2 project");
    v2.record("Bed", t(0), &[[40, -40], [80, -80]])
        .expect("record v2 bed");
    v2.add_aux_bus(Bus::new("Echo")).expect("add aux bus");
    let v2_doc = v2.save().expect("save v2");
    let v2_bounce = v2.bounce(None).expect("bounce v2");
    let err = v2
        .import_flac_take(FlacTakeRequest {
            path: &nonexistent,
            stream_index: 1,
            source_range: SampleRange::new(0, 64),
            destination: t(0),
            track_name: "Echo",
            limits,
        })
        .expect_err("take name colliding with aux bus must fail");
    assert!(
        matches!(err, MediaTakeError::Project(_)),
        "expected Project error for aux bus name collision, got {err:?}"
    );
    assert_unchanged(&v2, &v2_doc, &v2_bounce, "v2 aux bus name collision");

    // (n) Positive control on the same 24-bit FLAC file: a range whose samples are exact PCM16
    //     ([200, 300), avoiding the lossy sample at frame 100) imports losslessly.
    let mut exact_24 = Project::new(t(200)).expect("new project for exact 24-bit control");
    let report = exact_24
        .import_flac_take(FlacTakeRequest {
            path: &lossy_24bit_path,
            stream_index: 0,
            source_range: SampleRange::new(200, 300),
            destination: t(10),
            track_name: "Exact24",
            limits,
        })
        .expect("exact PCM16-representable 24-bit FLAC range must succeed");
    assert_eq!(report.backend, CodecBackendId::FfmpegRoyaltyFree);
    assert_eq!(report.copied_frames, 100);
    let exact_stem =
        decode_pcm16_wav(&exact_24.bounce(None).expect("bounce exact 24-bit").stems[0].1)
            .expect("decode exact 24-bit stem")
            .1;
    let expected_exact: Vec<[i16; 2]> = (200..300_i16).map(|i| [i, -i]).collect();
    assert!(exact_stem[..10].iter().all(|&f| f == [0, 0]));
    assert_eq!(&exact_stem[10..110], expected_exact.as_slice());
    assert!(exact_stem[110..].iter().all(|&f| f == [0, 0]));

    // (o) Untrusted paths (`..` on original components, empty path, directory, nonexistent file,
    //     and on Unix: file symlink, dangling symlink, symlinked ancestor directory) must all be
    //     rejected transactionally without mutating the project.
    let sub_dir = tmp.path.join("sub");
    std::fs::create_dir_all(&sub_dir).expect("create sub dir");

    let dotdot_path = sub_dir.join("..").join("movie.mkv");
    let err = project
        .import_flac_take(FlacTakeRequest {
            path: &dotdot_path,
            stream_index: 1,
            source_range: SampleRange::new(0, 64),
            destination: t(0),
            track_name: "DotDot",
            limits,
        })
        .expect_err("`..` path component must be rejected before normalization");
    assert!(
        matches!(&err, MediaTakeError::UntrustedPath(why) if why.contains("..")),
        "expected UntrustedPath for `..`, got {err:?}"
    );
    assert_unchanged(&project, &before_doc, &before_bounce, "`..` component");

    let err = project
        .import_flac_take(FlacTakeRequest {
            path: Path::new(""),
            stream_index: 1,
            source_range: SampleRange::new(0, 64),
            destination: t(0),
            track_name: "EmptyPath",
            limits,
        })
        .expect_err("empty path must be rejected");
    assert!(
        matches!(err, MediaTakeError::UntrustedPath(_)),
        "expected UntrustedPath for empty path, got {err:?}"
    );
    assert_unchanged(&project, &before_doc, &before_bounce, "empty path");

    let err = project
        .import_flac_take(FlacTakeRequest {
            path: &sub_dir,
            stream_index: 1,
            source_range: SampleRange::new(0, 64),
            destination: t(0),
            track_name: "DirectoryPath",
            limits,
        })
        .expect_err("directory path must be rejected");
    assert!(
        matches!(err, MediaTakeError::UntrustedPath(_)),
        "expected UntrustedPath for directory, got {err:?}"
    );
    assert_unchanged(&project, &before_doc, &before_bounce, "directory path");

    let err = project
        .import_flac_take(FlacTakeRequest {
            path: &nonexistent,
            stream_index: 1,
            source_range: SampleRange::new(0, 64),
            destination: t(0),
            track_name: "MissingFile",
            limits,
        })
        .expect_err("nonexistent regular path must fail");
    assert!(
        matches!(err, MediaTakeError::Media(CodecError::Container(_))),
        "expected container error for missing file, got {err:?}"
    );
    assert_unchanged(&project, &before_doc, &before_bounce, "nonexistent file");

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        // Direct file symlink to a valid movie.
        let file_link = tmp.path.join("movie_link.mkv");
        symlink(&movie_path, &file_link).expect("create file symlink");
        let err = project
            .import_flac_take(FlacTakeRequest {
                path: &file_link,
                stream_index: 1,
                source_range: SampleRange::new(0, 64),
                destination: t(0),
                track_name: "FileSymlink",
                limits,
            })
            .expect_err("file symlink must be rejected");
        assert!(
            matches!(err, MediaTakeError::UntrustedPath(_)),
            "expected UntrustedPath for file symlink, got {err:?}"
        );
        assert_unchanged(&project, &before_doc, &before_bounce, "file symlink");

        // Dangling symlink.
        let dangling_link = tmp.path.join("dangling.mkv");
        symlink(&nonexistent, &dangling_link).expect("create dangling symlink");
        let err = project
            .import_flac_take(FlacTakeRequest {
                path: &dangling_link,
                stream_index: 1,
                source_range: SampleRange::new(0, 64),
                destination: t(0),
                track_name: "DanglingSymlink",
                limits,
            })
            .expect_err("dangling symlink must be rejected");
        assert!(
            matches!(err, MediaTakeError::UntrustedPath(_)),
            "expected UntrustedPath for dangling symlink, got {err:?}"
        );
        assert_unchanged(&project, &before_doc, &before_bounce, "dangling symlink");

        // Valid movie reached through a symlinked ancestor directory.
        let real_dir = tmp.path.join("real_dir");
        std::fs::create_dir_all(&real_dir).expect("create real dir");
        let real_movie = real_dir.join("clip.mkv");
        std::fs::copy(&movie_path, &real_movie).expect("copy movie into real dir");

        let alias_dir = tmp.path.join("alias_dir");
        symlink(&real_dir, &alias_dir).expect("create ancestor symlink");
        let via_alias = alias_dir.join("clip.mkv");
        let err = project
            .import_flac_take(FlacTakeRequest {
                path: &via_alias,
                stream_index: 1,
                source_range: SampleRange::new(0, 64),
                destination: t(0),
                track_name: "LinkedAncestor",
                limits,
            })
            .expect_err("symlinked ancestor directory must be rejected");
        assert!(
            matches!(&err, MediaTakeError::UntrustedPath(why) if why.contains("alias_dir")),
            "expected UntrustedPath naming alias_dir, got {err:?}"
        );
        assert_unchanged(&project, &before_doc, &before_bounce, "linked ancestor");

        // Nonexistent leaf under a symlinked ancestor is still rejected as UntrustedPath.
        let missing_via_alias = alias_dir.join("missing.mkv");
        let err = project
            .import_flac_take(FlacTakeRequest {
                path: &missing_via_alias,
                stream_index: 1,
                source_range: SampleRange::new(0, 64),
                destination: t(0),
                track_name: "MissingUnderLinkedAncestor",
                limits,
            })
            .expect_err("missing leaf under symlinked ancestor must be rejected as untrusted");
        assert!(
            matches!(&err, MediaTakeError::UntrustedPath(why) if why.contains("alias_dir")),
            "expected UntrustedPath naming alias_dir, got {err:?}"
        );
        assert_unchanged(
            &project,
            &before_doc,
            &before_bounce,
            "missing leaf under linked ancestor",
        );

        // Positive control: the exact same file through the real directory imports cleanly.
        let mut real_dir_proj = Project::new(t(512)).expect("new project for real dir control");
        let report = real_dir_proj
            .import_flac_take(FlacTakeRequest {
                path: &real_movie,
                stream_index: 1,
                source_range: SampleRange::new(0, 64),
                destination: t(0),
                track_name: "RealDirTake",
                limits,
            })
            .expect("valid file through non-linked real directory must succeed");
        assert_eq!(report.copied_frames, 64);
    }
}
