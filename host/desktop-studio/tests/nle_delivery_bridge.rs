//! IW7-A: Media NLE <-> Audio/Delivery bridge.
//!
//! Builds a real multi-track `nle` timeline, exports and re-parses its CMX
//! 3600 EDL, mixes and loudness-normalizes the audio, bounces a PCM16 WAV and
//! a contact-sheet PNG, writes a checksummed delivery manifest and publishes
//! everything into `AssetDb`. The module is loaded standalone until IW7-wire
//! registers it in `lib.rs`.

// Loaded standalone: items only the future library callers use are unused here.
#[allow(dead_code)]
#[path = "../src/nle_delivery_bridge.rs"]
mod nle_delivery_bridge;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use asset_db::{AssetDb, AssetKind, sha256_hex};
use mediaio::limits::DecodeLimits;
use mediaio::png::decode_png;
use nle::{EdlEditType, EdlTrack, TimecodeRate, import_edl_into_timeline, parse_edl};
use nle_delivery_bridge::{
    AudioClipSpec, LUFS_TOLERANCE_LU, MANIFEST_SCHEMA, MAX_AUDIO_CLIPS, MAX_NAME_LEN,
    MAX_VIDEO_CLIPS, NleDeliveryError, NleDeliveryReport, NleDeliverySpec, ROLES, THUMB_MAX_HEIGHT,
    THUMB_MAX_WIDTH, TRUE_PEAK_TOLERANCE_DB, URI_PREFIX, VideoClipSpec, artifact_file_names,
    bridge_uri_prefix, poster_layout, run_nle_delivery_bridge, source_pixel,
    validate_delivery_name,
};

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "forge-iw7a-{tag}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

fn run_demo(tag: &str) -> (PathBuf, AssetDb, NleDeliveryReport) {
    let dir = scratch(tag);
    let mut db = AssetDb::new();
    let report = run_nle_delivery_bridge(&NleDeliverySpec::demo("promo_cut"), &dir, &mut db)
        .expect("demo delivery succeeds");
    (dir, db, report)
}

fn read(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// Every file under `dir` (relative path -> bytes), sorted.
fn tree(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d).expect("read_dir") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                stack.push(path);
            } else {
                let rel = path.strip_prefix(dir).unwrap().display().to_string();
                out.push((rel, read(&path)));
            }
        }
    }
    out.sort();
    out
}

fn db_snapshot(db: &AssetDb, name: &str) -> Vec<(String, u64, String)> {
    artifact_file_names(name)
        .iter()
        .filter_map(|f| {
            db.get_by_uri(&format!("{}/{f}", bridge_uri_prefix(name)))
                .map(|r| (r.uri.clone(), r.version, sha256_hex(&r.payload)))
        })
        .collect()
}

// ----------------------------------------------------------------- happy path

#[test]
fn demo_delivery_writes_and_registers_all_artifacts() {
    let (dir, db, report) = run_demo("happy");
    assert_eq!(report.name, "promo_cut");
    assert_eq!(report.out_dir, dir.join("promo_cut"));
    assert_eq!(report.timecode_rate, TimecodeRate::Fps25);
    assert_eq!(report.program_frames, 150);
    assert_eq!(report.program_duration_tc, "00:00:06:00");
    assert_eq!(report.video_tracks, 1);
    assert_eq!(report.audio_tracks, 2);
    assert_eq!(report.wav_frames, 6 * 48_000);

    assert_eq!(report.artifacts.len(), ROLES.len());
    let names = artifact_file_names("promo_cut");
    let expected_kinds = [
        AssetKind::Generic,
        AssetKind::Audio,
        AssetKind::Texture,
        AssetKind::Generic,
    ];
    for (i, role) in ROLES.iter().enumerate() {
        let a = report.artifact(role).expect("artifact for role");
        assert_eq!(a.file, names[i]);
        assert_eq!(a.kind, expected_kinds[i]);
        assert_eq!(a.uri, format!("{URI_PREFIX}/promo_cut/{}", names[i]));
        assert_eq!(a.path, dir.join("promo_cut").join(&names[i]));
        let bytes = read(&a.path);
        assert_eq!(bytes.len(), a.byte_len);
        assert_eq!(sha256_hex(&bytes), a.sha256, "{role} digest on disk");
        let rec = db.get_by_uri(&a.uri).expect("registered");
        assert_eq!(rec.id, a.asset_id);
        assert_eq!(rec.kind, a.kind);
        assert_eq!(rec.payload.as_slice(), bytes.as_slice());
        assert_eq!(rec.metadata.get("role").map(String::as_str), Some(*role));
        assert_eq!(rec.metadata.get("sha256"), Some(&a.sha256));
        assert_eq!(rec.metadata.get("source").map(String::as_str), Some("nle"));
    }

    // Only the four artifacts land in the job dir: no staging leftovers.
    let files: BTreeSet<String> = tree(&dir).into_iter().map(|(p, _)| p).collect();
    let expected: BTreeSet<String> = names
        .iter()
        .map(|n| Path::new("promo_cut").join(n).display().to_string())
        .collect();
    assert_eq!(files, expected);

    // Dependency edges.
    let id = |r: &str| report.artifact(r).unwrap().asset_id;
    assert_eq!(db.dependencies(id("mix")), vec![id("edl")]);
    assert_eq!(db.dependencies(id("poster")), vec![id("edl")]);
    let manifest_deps: BTreeSet<_> = db.dependencies(id("manifest")).into_iter().collect();
    assert_eq!(
        manifest_deps,
        [id("edl"), id("mix"), id("poster")].into_iter().collect()
    );
    assert!(db.dependencies(id("edl")).is_empty());
    let dependents: BTreeSet<_> = db.dependents(id("edl")).into_iter().collect();
    assert_eq!(
        dependents,
        [id("mix"), id("poster"), id("manifest")]
            .into_iter()
            .collect()
    );
}

// ------------------------------------------------------------------ EDL / NLE

#[test]
fn edl_matches_timeline_cuts_trims_and_timecodes() {
    let (_dir, _db, report) = run_demo("edl");
    let edl_bytes = read(&report.artifact("edl").unwrap().path);
    let text = String::from_utf8(edl_bytes).expect("EDL is UTF-8");
    assert_eq!(text, report.edl_text);
    assert!(text.starts_with("TITLE: promo_cut\nFCM: NON-DROP FRAME\n"));

    let parsed = parse_edl(&text, TimecodeRate::Fps25).expect("EDL parses");
    assert_eq!(parsed, report.edl);
    // 3 shots + 1 razor split + 3 audio clips.
    assert_eq!(parsed.events.len(), 7);
    assert_eq!(report.events.len(), 7);

    let video: Vec<_> = parsed
        .events
        .iter()
        .filter(|e| e.track == EdlTrack::Video)
        .collect();
    assert_eq!(video.len(), 4);
    let reels: Vec<&str> = video.iter().map(|e| e.reel.as_str()).collect();
    assert_eq!(reels, ["TAPE01", "TAPE02", "TAPE02", "TAPE03"]);
    let rec: Vec<(String, String)> = video
        .iter()
        .map(|e| (e.rec_in.to_string(), e.rec_out.to_string()))
        .collect();
    assert_eq!(
        rec,
        [
            ("00:00:00:00", "00:00:02:00"),
            ("00:00:02:00", "00:00:03:05"),
            ("00:00:03:05", "00:00:04:10"),
            ("00:00:04:10", "00:00:06:00"),
        ]
        .map(|(a, b)| (a.to_string(), b.to_string()))
    );
    // Trimmed source windows: opening 10..60, interview 20..50 | 50..80.
    assert_eq!(video[0].src_in.to_string(), "00:00:00:10");
    assert_eq!(video[0].src_out.to_string(), "00:00:02:10");
    assert_eq!(video[1].src_in.to_string(), "00:00:00:20");
    assert_eq!(video[2].src_in.to_string(), "00:00:02:00");
    assert_eq!(video[2].src_out.to_string(), "00:00:03:05");
    assert_eq!(video[0].edit_type, EdlEditType::Cut);
    assert_eq!(video[1].edit_type, EdlEditType::Dissolve { frames: 10 });
    assert_eq!(video[2].edit_type, EdlEditType::Cut);
    assert_eq!(video[3].edit_type, EdlEditType::Cut);

    let audio: Vec<_> = parsed
        .events
        .iter()
        .filter(|e| matches!(e.track, EdlTrack::AudioCh(_)))
        .collect();
    assert_eq!(audio.len(), 3);
    assert!(
        audio
            .iter()
            .any(|e| e.track == EdlTrack::AudioCh(1) && e.reel == "SND01")
    );
    assert_eq!(
        audio
            .iter()
            .filter(|e| e.track == EdlTrack::AudioCh(2))
            .count(),
        2
    );

    // Event names track the spec, including the razor-split half.
    let names: Vec<&str> = report.events.iter().map(|e| e.name.as_str()).collect();
    for n in [
        "opening",
        "interview",
        "interview.b",
        "closing",
        "dialog",
        "music",
        "sting",
    ] {
        assert!(names.contains(&n), "missing event {n}: {names:?}");
    }
    let interview = report
        .events
        .iter()
        .find(|e| e.name == "interview")
        .unwrap();
    assert_eq!(interview.dissolve_frames, 10);
    assert_eq!(interview.track, "V1");

    // The EDL re-imports into an equivalent timeline.
    let reels: Vec<String> = parsed.events.iter().map(|e| e.reel.clone()).collect();
    let tl = import_edl_into_timeline(&parsed, 48_000, 8, 32, |reel| {
        reels.iter().position(|r| r == reel).map(|i| i as u32 + 1)
    })
    .expect("EDL imports");
    assert_eq!(tl.state().clips.len(), 7);
    assert_eq!(tl.total_duration_ticks(), 150 * (48_000 / 25));
    assert!(tl.check_integrity().is_clean());
}

// ---------------------------------------------------------------- loudness

#[test]
fn mix_hits_loudness_target_under_true_peak_ceiling() {
    let (_dir, _db, report) = run_demo("loudness");
    let spec = NleDeliverySpec::demo("promo_cut");
    let l = report.loudness;
    assert!(
        !l.peak_limited,
        "demo mix should be loudness limited: {l:?}"
    );
    assert!(
        (l.integrated_lufs - spec.target_lufs).abs() <= LUFS_TOLERANCE_LU,
        "{l:?}"
    );
    assert!(l.true_peak_dbtp <= spec.max_true_peak_dbtp + TRUE_PEAK_TOLERANCE_DB);
    assert!(l.sample_peak_dbfs <= l.true_peak_dbtp + 1e-9);
    assert!(
        (l.applied_gain_db - (spec.target_lufs - l.source_integrated_lufs)).abs() < 1e-9,
        "{l:?}"
    );
    assert!(l.loudness_range_lu.is_some_and(f64::is_finite));

    // Independent check: decode the WAV from disk and re-measure with the DAW meter.
    let wav = read(&report.artifact("mix").unwrap().path);
    let (rate, pcm) = daw::decode_pcm16_wav(&wav).expect("valid PCM16 WAV");
    assert_eq!(rate, 48_000);
    assert_eq!(pcm.len() as u64, report.wav_frames);
    let daw = daw::measure_pcm16(&pcm, rate).expect("measurable");
    assert_eq!(daw.integrated_lufs, l.daw_integrated_lufs);
    assert_eq!(daw.true_peak_dbtp, l.daw_true_peak_dbtp);
    assert!(
        (daw.integrated_lufs - spec.target_lufs).abs() < 0.5,
        "{daw:?}"
    );
    assert_eq!(daw.clipped_samples, 0);

    // And with the NLE meter.
    let mut meter = nle::loudness_meter::LoudnessMeter::new(
        rate,
        &[
            nle::loudness_meter::ChannelRole::Left,
            nle::loudness_meter::ChannelRole::Right,
        ],
    )
    .unwrap();
    let interleaved: Vec<f32> = nle::pcm16_to_f32(&pcm).into_iter().flatten().collect();
    meter.push_interleaved(&interleaved).unwrap();
    assert_eq!(meter.report().integrated_lufs, Some(l.integrated_lufs));

    // Fades: the first sample is silent (dialog fades in from zero) and
    // the music starts at frame 25 on A2.
    assert_eq!(pcm[0], [0, 0]);
    // The last sample lands inside the sting's fade-out tail: near silent.
    let last = pcm[pcm.len() - 1];
    assert!(
        last[0].unsigned_abs() < 200 && last[1].unsigned_abs() < 200,
        "{last:?}"
    );
}

#[test]
fn true_peak_ceiling_limits_gain_when_target_is_too_loud() {
    let dir = scratch("peaklimit");
    let mut spec = NleDeliverySpec::demo("loud_cut");
    spec.target_lufs = -10.0;
    spec.max_true_peak_dbtp = -9.0;
    let mut db = AssetDb::new();
    let report = run_nle_delivery_bridge(&spec, &dir, &mut db).expect("peak-limited delivery");
    let l = report.loudness;
    assert!(l.peak_limited, "{l:?}");
    assert!(
        l.true_peak_dbtp <= spec.max_true_peak_dbtp + TRUE_PEAK_TOLERANCE_DB,
        "{l:?}"
    );
    assert!(l.integrated_lufs < spec.target_lufs - 1.0, "{l:?}");
    let manifest = String::from_utf8(read(&report.artifact("manifest").unwrap().path)).unwrap();
    assert!(manifest.contains("\"peak_limited\": true"));
}

#[test]
fn inaudible_or_unreachable_mix_fails_closed() {
    // Below the -70 LUFS absolute gate: nothing measurable.
    let dir = scratch("silent");
    let mut spec = NleDeliverySpec::demo("quiet_cut");
    for c in &mut spec.audio_clips {
        c.amplitude = 1e-6;
        c.gain_db = -40.0;
    }
    let mut db = AssetDb::new();
    let err = run_nle_delivery_bridge(&spec, &dir, &mut db).unwrap_err();
    assert!(matches!(err, NleDeliveryError::Loudness(_)), "{err}");
    assert!(db_snapshot(&db, "quiet_cut").is_empty());
    assert!(!dir.join("quiet_cut").exists());

    // Audible, but the required +50 dB gain exceeds the mixer range.
    let mut spec = NleDeliverySpec::demo("faint_cut");
    for c in &mut spec.audio_clips {
        c.amplitude = 1e-3;
    }
    spec.target_lufs = -10.0;
    spec.max_true_peak_dbtp = -0.1;
    let err = run_nle_delivery_bridge(&spec, &dir, &mut db).unwrap_err();
    assert!(matches!(err, NleDeliveryError::Loudness(_)), "{err}");
    assert!(!dir.join("faint_cut").exists());
}

// ------------------------------------------------------------------ poster

#[test]
fn poster_contact_sheet_is_valid_png_with_one_thumbnail_per_shot() {
    let (_dir, _db, report) = run_demo("poster");
    let png = read(&report.artifact("poster").unwrap().path);
    let img = decode_png(&png, &DecodeLimits::standard_4k()).expect("valid PNG");
    let (sw, sh, tw, th) = poster_layout(1920, 1080, 4);
    assert_eq!((img.width, img.height), (sw, sh));
    assert_eq!(report.poster_size, (sw, sh));
    assert_eq!((tw, th), (160, 90));
    assert_eq!(img.channels, 4);

    let px = |x: u32, y: u32| {
        let i = (y as usize * sw as usize + x as usize) * 4;
        [
            img.data[i],
            img.data[i + 1],
            img.data[i + 2],
            img.data[i + 3],
        ]
    };
    // Background gutter.
    assert_eq!(px(0, 0), [24, 24, 28, 255]);
    // Thumbnail centres take their hue from the shot's base colour.
    let centre = |k: u32| px(4 + k * (tw + 4) + tw / 4, 4 + th / 2);
    let opening = centre(0);
    let interview = centre(1);
    let closing = centre(3);
    assert!(
        opening[0] > opening[2],
        "opening is red-dominant: {opening:?}"
    );
    assert!(
        interview[2] > interview[0],
        "interview is blue-dominant: {interview:?}"
    );
    assert!(
        closing[1] > closing[0],
        "closing is green-dominant: {closing:?}"
    );
    // The program strip shows audio coverage in its lower half.
    let strip_audio = px(sw / 2, sh - 4 - 1);
    assert_eq!(strip_audio, [40, 200, 90, 255]);

    // The synthetic source encodes the frame number in its bar position.
    assert_ne!(
        source_pixel([200, 60, 40], 0, 0, 0, 1920, 1080),
        source_pixel([200, 60, 40], 1, 0, 0, 1920, 1080)
    );
}

#[test]
fn tall_portrait_poster_with_max_clips_stays_bounded() {
    // 64 split clips -> 128 thumbnails at the tallest valid aspect ratio.
    let dir = scratch("poster-tall");
    let mut spec = NleDeliverySpec::demo("tall_cut");
    spec.width = 160;
    spec.height = 4320;
    spec.video_clips = (0..MAX_VIDEO_CLIPS)
        .map(|i| VideoClipSpec {
            split_at_frame: Some(2),
            ..video(&format!("v{i}"), 10, 0, 4)
        })
        .collect();
    let mut db = AssetDb::new();
    let report = run_nle_delivery_bridge(&spec, &dir, &mut db).expect("tall delivery succeeds");
    let events = MAX_VIDEO_CLIPS * 2;
    let (sw, sh, tw, th) = poster_layout(160, 4320, events);
    assert!(tw <= THUMB_MAX_WIDTH && th <= THUMB_MAX_HEIGHT, "{tw}x{th}");
    assert_eq!((tw, th), (3, THUMB_MAX_HEIGHT));
    assert_eq!(report.poster_size, (sw, sh));
    let rows = u32::try_from(events.div_ceil(4)).unwrap();
    assert_eq!(sh, rows * th + (rows + 1) * 4 + 8 + 4);
    // Largest possible sheet: 4 full-size columns, 32 rows of full-height thumbs.
    let max_w = 4 * THUMB_MAX_WIDTH + 5 * 4;
    let max_h = rows * THUMB_MAX_HEIGHT + (rows + 1) * 4 + 8 + 4;
    assert!(sw <= max_w && sh <= max_h, "{sw}x{sh}");

    let png = read(&report.artifact("poster").unwrap().path);
    let img = decode_png(&png, &DecodeLimits::standard_4k()).expect("valid PNG");
    assert_eq!((img.width, img.height), (sw, sh));
    assert_eq!(img.channels, 4);

    // Every valid spec fits the thumbnail box; extreme inputs saturate.
    for (w, h) in [(64, 4320), (7680, 64), (1080, 1920), (7680, 4320), (64, 64)] {
        let (sw, sh, tw, th) = poster_layout(w, h, events);
        assert!((1..=THUMB_MAX_WIDTH).contains(&tw), "{w}x{h}: tw {tw}");
        assert!((1..=THUMB_MAX_HEIGHT).contains(&th), "{w}x{h}: th {th}");
        assert!(sw <= max_w && sh <= max_h, "{w}x{h}: {sw}x{sh}");
        assert!(
            DecodeLimits::standard_4k()
                .check_dimensions(sw, sh, 4)
                .is_ok()
        );
    }
    let (sw, sh, _, _) = poster_layout(u32::MAX, 1, usize::MAX);
    assert!(sw > 0 && sh == u32::MAX);
}

// ---------------------------------------------------------------- manifest

#[test]
fn manifest_checksums_match_artifacts_on_disk() {
    let (_dir, _db, report) = run_demo("manifest");
    let manifest_path = &report.artifact("manifest").unwrap().path;
    let manifest = String::from_utf8(read(manifest_path)).unwrap();
    assert_eq!(manifest, report.manifest_json);
    assert!(manifest.contains(&format!("\"schema\": \"{MANIFEST_SCHEMA}\"")));
    assert!(manifest.contains("\"name\": \"promo_cut\""));
    assert!(manifest.contains("\"fps\": 25, \"width\": 1920, \"height\": 1080"));
    assert!(manifest.contains("\"duration\": \"00:00:06:00\""));
    assert!(manifest.contains("\"sample_rate\": 48000, \"channels\": 2, \"bits\": 16"));
    assert!(manifest.contains("\"target_lufs\": -23.000"));
    assert!(manifest.contains("\"clip\": \"interview.b\""));
    assert!(manifest.contains("\"dissolve_frames\": 10"));
    for role in ["edl", "mix", "poster"] {
        let a = report.artifact(role).unwrap();
        let disk = read(&a.path);
        let row = format!(
            "{{\"role\": \"{role}\", \"file\": \"{}\", \"kind\": \"{}\", \"bytes\": {}, \"sha256\": \"{}\"}}",
            a.file,
            a.kind.as_str(),
            disk.len(),
            sha256_hex(&disk)
        );
        assert!(manifest.contains(&row), "manifest lacks {row}");
    }
    assert!(!manifest.contains("NaN") && !manifest.contains("inf"));
    // Balanced braces / brackets as a cheap structural check.
    let opens = manifest.matches('{').count();
    assert_eq!(opens, manifest.matches('}').count());
    assert_eq!(manifest.matches('[').count(), manifest.matches(']').count());
}

// ------------------------------------------------------------- determinism

#[test]
fn repeated_runs_are_byte_identical() {
    let (dir_a, _db_a, a) = run_demo("det-a");
    let (dir_b, _db_b, b) = run_demo("det-b");
    assert_eq!(tree(&dir_a), tree(&dir_b));
    assert_eq!(a.edl, b.edl);
    assert_eq!(a.events, b.events);
    assert_eq!(a.loudness, b.loudness);
    assert_eq!(a.manifest_json, b.manifest_json);
    for (x, y) in a.artifacts.iter().zip(&b.artifacts) {
        assert_eq!(
            (x.role, &x.sha256, x.byte_len),
            (y.role, &y.sha256, y.byte_len)
        );
    }
}

#[test]
fn rerun_into_same_dir_and_db_is_idempotent() {
    let (dir, mut db, first) = run_demo("rerun");
    let before = db_snapshot(&db, "promo_cut");
    let disk_before = tree(&dir);
    let second = run_nle_delivery_bridge(&NleDeliverySpec::demo("promo_cut"), &dir, &mut db)
        .expect("second run");
    assert_eq!(db_snapshot(&db, "promo_cut"), before, "versions unchanged");
    assert_eq!(tree(&dir), disk_before);
    for (x, y) in first.artifacts.iter().zip(&second.artifacts) {
        assert_eq!(x.asset_id, y.asset_id);
    }

    // A changed spec overwrites in place and bumps versions.
    let mut spec = NleDeliverySpec::demo("promo_cut");
    spec.target_lufs = -16.0;
    let third = run_nle_delivery_bridge(&spec, &dir, &mut db).expect("third run");
    let wav = db.get_by_uri(&third.artifact("mix").unwrap().uri).unwrap();
    assert_eq!(wav.version, 2);
    assert!((third.loudness.integrated_lufs + 16.0).abs() <= LUFS_TOLERANCE_LU);
    assert_eq!(tree(&dir).len(), 4);
}

// ------------------------------------------------------- fail-closed specs

fn expect_invalid(tag: &str, mutate: impl FnOnce(&mut NleDeliverySpec)) {
    let dir = scratch(&format!("inv-{tag}"));
    let mut spec = NleDeliverySpec::demo("bad_cut");
    mutate(&mut spec);
    let mut db = AssetDb::new();
    let err = match run_nle_delivery_bridge(&spec, &dir.join("out"), &mut db) {
        Ok(_) => panic!("{tag} must be rejected"),
        Err(e) => e,
    };
    assert!(
        matches!(err, NleDeliveryError::InvalidSpec(_)),
        "{tag}: expected InvalidSpec, got {err}"
    );
    assert!(!err.to_string().is_empty());
    assert!(!dir.join("out").exists(), "{tag}: nothing may be written");
    assert!(db_snapshot(&db, &spec.name).is_empty());
}

fn video(name: &str, src: u64, inp: u64, dur: u64) -> VideoClipSpec {
    VideoClipSpec {
        name: name.to_string(),
        reel: "R1".to_string(),
        color: [10, 20, 30],
        source_frames: src,
        source_in_frame: inp,
        duration_frames: dur,
        dissolve_frames: 0,
        split_at_frame: None,
    }
}

#[test]
fn invalid_video_format_is_rejected() {
    expect_invalid("fps23", |s| s.fps = 23);
    expect_invalid("fps0", |s| s.fps = 0);
    expect_invalid("sr44k", |s| s.sample_rate = 44_100);
    expect_invalid("sr0", |s| s.sample_rate = 0);
    expect_invalid("w0", |s| s.width = 0);
    expect_invalid("odd", |s| s.width = 1919);
    expect_invalid("huge", |s| s.height = 10_000);
    expect_invalid("tiny", |s| s.height = 32);
}

#[test]
fn invalid_loudness_targets_are_rejected() {
    expect_invalid("lufs-nan", |s| s.target_lufs = f64::NAN);
    expect_invalid("lufs-inf", |s| s.target_lufs = f64::NEG_INFINITY);
    expect_invalid("lufs-loud", |s| s.target_lufs = -3.0);
    expect_invalid("lufs-quiet", |s| s.target_lufs = -60.0);
    expect_invalid("tp-nan", |s| s.max_true_peak_dbtp = f64::NAN);
    expect_invalid("tp-inf", |s| s.max_true_peak_dbtp = f64::INFINITY);
    expect_invalid("tp-over", |s| s.max_true_peak_dbtp = 0.5);
}

#[test]
fn invalid_clip_counts_and_bounds_are_rejected() {
    expect_invalid("no-video", |s| s.video_clips.clear());
    expect_invalid("no-audio", |s| s.audio_clips.clear());
    expect_invalid("too-many-video", |s| {
        s.video_clips = (0..=MAX_VIDEO_CLIPS)
            .map(|i| video(&format!("v{i}"), 10, 0, 2))
            .collect();
    });
    expect_invalid("too-many-audio", |s| {
        let a = s.audio_clips[0].clone();
        s.audio_clips = (0..=MAX_AUDIO_CLIPS)
            .map(|i| AudioClipSpec {
                name: format!("a{i}"),
                start_frame: 0,
                duration_frames: 1,
                fade_in_frames: 0,
                fade_out_frames: 0,
                ..a.clone()
            })
            .collect();
    });
    expect_invalid("trim-past-source", |s| {
        s.video_clips[0].source_in_frame = 60
    });
    expect_invalid("zero-duration", |s| s.video_clips[0].duration_frames = 0);
    expect_invalid("zero-source", |s| s.video_clips[0].source_frames = 0);
    expect_invalid("overflow", |s| {
        s.video_clips[0].source_in_frame = u64::MAX;
    });
    expect_invalid("first-dissolve", |s| s.video_clips[0].dissolve_frames = 2);
    expect_invalid("no-handles", |s| s.video_clips[1].dissolve_frames = 41);
    expect_invalid("split-zero", |s| s.video_clips[0].split_at_frame = Some(0));
    expect_invalid("split-end", |s| s.video_clips[0].split_at_frame = Some(50));
    expect_invalid("split-in-dissolve", |s| {
        s.video_clips[1].split_at_frame = Some(5);
    });
    expect_invalid("too-short", |s| {
        s.video_clips = vec![video("v", 100, 0, 10)];
        s.audio_clips.truncate(1);
        s.audio_clips[0].duration_frames = 10;
        s.audio_clips[0].fade_in_frames = 0;
        s.audio_clips[0].fade_out_frames = 0;
    });
    expect_invalid("too-long", |s| {
        s.video_clips = vec![video("v", 4_000, 0, 3_001)];
    });
    expect_invalid("audio-past-end", |s| s.audio_clips[2].start_frame = 135);
    expect_invalid("audio-overlap", |s| s.audio_clips[2].start_frame = 120);
    expect_invalid("audio-track0", |s| s.audio_clips[0].track = 0);
    expect_invalid("audio-track5", |s| s.audio_clips[0].track = 5);
    expect_invalid("audio-start-overflow", |s| {
        s.audio_clips[0].start_frame = u64::MAX;
    });
    expect_invalid("fades", |s| s.audio_clips[2].fade_in_frames = 19);
}

#[test]
fn non_finite_and_out_of_range_audio_is_rejected() {
    expect_invalid("tone-nan", |s| s.audio_clips[0].tone_hz = f64::NAN);
    expect_invalid("tone-inf", |s| s.audio_clips[0].tone_hz = f64::INFINITY);
    expect_invalid("tone-low", |s| s.audio_clips[0].tone_hz = 5.0);
    expect_invalid("tone-nyquist", |s| s.audio_clips[0].tone_hz = 22_000.0);
    expect_invalid("amp-zero", |s| s.audio_clips[0].amplitude = 0.0);
    expect_invalid("amp-nan", |s| s.audio_clips[0].amplitude = f64::NAN);
    expect_invalid("amp-over", |s| s.audio_clips[0].amplitude = 1.5);
    expect_invalid("pan", |s| s.audio_clips[0].pan = 2.0);
    expect_invalid("pan-nan", |s| s.audio_clips[0].pan = f64::NAN);
    expect_invalid("gain", |s| s.audio_clips[0].gain_db = 30.0);
    expect_invalid("gain-inf", |s| s.audio_clips[0].gain_db = f64::NEG_INFINITY);
}

#[test]
fn unsafe_names_are_rejected() {
    for bad in [
        "",
        "..",
        "../escape",
        "a/b",
        "a\\b",
        "/abs",
        "C:evil",
        "con",
        "LPT1",
        "-flag",
        "tab\tname",
        "new\nline",
        "nul\0",
        "caf\u{e9}",
        "space name",
    ] {
        assert!(validate_delivery_name(bad).is_err(), "{bad:?} accepted");
        expect_invalid(&format!("name-{}", bad.len()), |s| s.name = bad.to_string());
    }
    let long = "x".repeat(MAX_NAME_LEN + 1);
    assert!(validate_delivery_name(&long).is_err());
    assert!(validate_delivery_name(&"x".repeat(MAX_NAME_LEN)).is_ok());

    expect_invalid("clip-traversal", |s| s.video_clips[0].name = "../x".into());
    expect_invalid("clip-dup", |s| s.audio_clips[0].name = "opening".into());
    expect_invalid("audio-name-slash", |s| s.audio_clips[1].name = "a/b".into());
    expect_invalid("reel-long", |s| {
        s.video_clips[0].reel = "TOOLONGREEL".into()
    });
    expect_invalid("reel-empty", |s| s.audio_clips[0].reel = String::new());
    expect_invalid("reel-space", |s| s.video_clips[0].reel = "A B".into());
    expect_invalid("reel-ctrl", |s| s.video_clips[0].reel = "A\u{7}".into());
}

// ------------------------------------------------------------- path safety

#[test]
fn out_dir_with_parent_components_is_rejected() {
    let dir = scratch("dotdot");
    let mut db = AssetDb::new();
    let sneaky = dir.join("inner").join("..").join("..").join("escaped");
    let err = run_nle_delivery_bridge(&NleDeliverySpec::demo("cut"), &sneaky, &mut db).unwrap_err();
    assert!(matches!(err, NleDeliveryError::InvalidSpec(_)), "{err}");
    assert!(!dir.join("inner").exists());
    assert!(db_snapshot(&db, "cut").is_empty());

    let ctrl = dir.join("bad\u{1b}dir");
    let err = run_nle_delivery_bridge(&NleDeliverySpec::demo("cut"), &ctrl, &mut db).unwrap_err();
    assert!(matches!(err, NleDeliveryError::InvalidSpec(_)), "{err}");
    assert!(!ctrl.exists());
}

#[test]
fn trailing_separators_on_out_dir_are_accepted() {
    let dir = scratch("trailing");
    let mut db = AssetDb::new();
    let with_slash = PathBuf::from(format!("{}/./", dir.join("deliver").display()));
    let report =
        run_nle_delivery_bridge(&NleDeliverySpec::demo("cut"), &with_slash, &mut db).unwrap();
    assert_eq!(report.out_dir, dir.join("deliver").join("cut"));
    assert!(report.artifact("mix").unwrap().path.is_file());
}

#[test]
fn colliding_non_file_target_rolls_back_without_touching_db() {
    let (dir, mut db, _first) = run_demo("collide");
    let before_db = db_snapshot(&db, "promo_cut");
    // Replace the WAV with a directory: the overwrite must refuse and keep
    // the other previous artifacts intact.
    let job = dir.join("promo_cut");
    let wav = job.join(&artifact_file_names("promo_cut")[1]);
    std::fs::remove_file(&wav).unwrap();
    std::fs::create_dir(&wav).unwrap();
    let disk_before = tree(&dir);
    let mut spec = NleDeliverySpec::demo("promo_cut");
    spec.target_lufs = -18.0;
    let err = run_nle_delivery_bridge(&spec, &dir, &mut db).unwrap_err();
    assert!(matches!(err, NleDeliveryError::Io { .. }), "{err}");
    assert_eq!(db_snapshot(&db, "promo_cut"), before_db);
    assert_eq!(tree(&dir), disk_before);
    // No staging directories left behind.
    let leftovers: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains("staging"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[cfg(unix)]
mod symlinks {
    use super::*;
    use std::os::unix::fs::symlink;

    fn assert_refused(err: &NleDeliveryError) {
        assert!(matches!(err, NleDeliveryError::Io { .. }), "{err}");
        assert!(err.to_string().contains("symbolic link"), "{err}");
    }

    #[test]
    fn symlinked_out_dir_is_refused() {
        let dir = scratch("sym-out");
        let target = dir.join("real");
        std::fs::create_dir(&target).unwrap();
        let link = dir.join("link");
        symlink(&target, &link).unwrap();
        let mut db = AssetDb::new();
        for path in [link.clone(), link.join(""), link.join(".")] {
            let err =
                run_nle_delivery_bridge(&NleDeliverySpec::demo("cut"), &path, &mut db).unwrap_err();
            assert_refused(&err);
        }
        assert_eq!(std::fs::read_dir(&target).unwrap().count(), 0);
        assert!(db_snapshot(&db, "cut").is_empty());
    }

    #[test]
    fn symlinked_ancestor_with_missing_child_is_refused() {
        let dir = scratch("sym-anc-missing");
        let target = dir.join("real");
        std::fs::create_dir(&target).unwrap();
        let link = dir.join("link");
        symlink(&target, &link).unwrap();
        let mut db = AssetDb::new();
        let out = link.join("new_sub").join("deeper");
        let err =
            run_nle_delivery_bridge(&NleDeliverySpec::demo("cut"), &out, &mut db).unwrap_err();
        assert_refused(&err);
        assert_eq!(std::fs::read_dir(&target).unwrap().count(), 0);
        assert!(db_snapshot(&db, "cut").is_empty());
    }

    #[test]
    fn symlinked_ancestor_with_existing_child_is_refused() {
        let dir = scratch("sym-anc-existing");
        let target = dir.join("real");
        std::fs::create_dir_all(target.join("existing_sub")).unwrap();
        let link = dir.join("link");
        symlink(&target, &link).unwrap();
        let mut db = AssetDb::new();
        let out = link.join("existing_sub");
        for path in [out.clone(), out.join(""), out.join(".")] {
            let err =
                run_nle_delivery_bridge(&NleDeliverySpec::demo("cut"), &path, &mut db).unwrap_err();
            assert_refused(&err);
        }
        assert_eq!(
            std::fs::read_dir(target.join("existing_sub"))
                .unwrap()
                .count(),
            0
        );
        assert!(db_snapshot(&db, "cut").is_empty());
    }

    #[test]
    fn symlinked_job_dir_is_refused() {
        let dir = scratch("sym-job");
        let target = dir.join("elsewhere");
        std::fs::create_dir(&target).unwrap();
        let out = dir.join("out");
        std::fs::create_dir(&out).unwrap();
        symlink(&target, out.join("cut")).unwrap();
        let mut db = AssetDb::new();
        let err =
            run_nle_delivery_bridge(&NleDeliverySpec::demo("cut"), &out, &mut db).unwrap_err();
        assert_refused(&err);
        assert_eq!(std::fs::read_dir(&target).unwrap().count(), 0);
        assert!(db_snapshot(&db, "cut").is_empty());
    }

    #[test]
    fn symlinked_artifact_target_is_refused() {
        let (dir, mut db, _) = run_demo("sym-file");
        let before_db = db_snapshot(&db, "promo_cut");
        let victim = dir.join("victim.txt");
        std::fs::write(&victim, b"keep me").unwrap();
        let manifest = dir
            .join("promo_cut")
            .join(&artifact_file_names("promo_cut")[3]);
        std::fs::remove_file(&manifest).unwrap();
        symlink(&victim, &manifest).unwrap();
        let mut spec = NleDeliverySpec::demo("promo_cut");
        spec.target_lufs = -20.0;
        let err = run_nle_delivery_bridge(&spec, &dir, &mut db).unwrap_err();
        assert_refused(&err);
        assert_eq!(std::fs::read(&victim).unwrap(), b"keep me");
        assert_eq!(db_snapshot(&db, "promo_cut"), before_db);
    }
}
