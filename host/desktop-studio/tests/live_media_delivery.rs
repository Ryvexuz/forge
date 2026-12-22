//! W10-F: delivery of a live `MediaWorkspace` edit through the NLE bridge.

#[path = "../src/live_adapters/media_delivery.rs"]
mod media_delivery;

// The adapter resolves these through `crate::`, as it does inside the library.
use desktop_studio::{media_workspace, nle_delivery_bridge};

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use asset_db::{AssetDb, sha256_hex};
use compositor::ColorWheelsGrade;
use desktop_studio::studio_shell::MediaStudioState;
use media_delivery::{MediaDeliveryOptions, deliver_media_workspace, reel_name};
use media_workspace::{
    GeneratedReel, GeneratedSource, MediaWorkspace, MediaWorkspaceConfig, workspace_from_studio,
};
use mediaio::limits::DecodeLimits;
use mediaio::png::decode_png;
use nle::{
    AudioMixer, EdlEditType, EdlTrack, FrameSource, NleTimeline, StereoF32, TimecodeRate, parse_edl,
};
use nle_delivery_bridge::{
    LiveDeliveryInput, NleDeliveryError, NleDeliveryReport, NleDeliverySpec, ROLES, RenderedFrame,
    artifact_file_names, bridge_uri_prefix, poster_layout, run_live_nle_delivery,
    run_nle_delivery_bridge,
};

const CONFIG: MediaWorkspaceConfig = MediaWorkspaceConfig {
    width: 320,
    height: 180,
    fps: 24,
    sample_rate: 48_000,
    cache_bytes: 8 << 20,
};
/// Ticks (= samples) per frame.
const STEP: u64 = 2_000;
const FIRST: u32 = 1;
const SECOND: u32 = 0xAB_CDEF;
const MUSIC: u32 = 10;
/// Every video asset is this many frames long.
const REEL_FRAMES: u64 = 72;

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "forge-w10f-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        Self(dir)
    }

    fn is_empty(&self) -> bool {
        std::fs::read_dir(&self.0).unwrap().next().is_none()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn tone(frames: u64) -> Arc<[StereoF32]> {
    (0..frames * STEP)
        .map(|i| {
            let v = (std::f64::consts::TAU * 330.0 * i as f64 / 48_000.0).sin() * 0.3;
            [v as f32, v as f32]
        })
        .collect()
}

/// `V1`: 24 frames of `FIRST` from source frame 12, then 36 frames of `SECOND`
/// from source frame 5 behind a 6-frame dissolve. `A1`: 50 frames of `MUSIC`
/// from source frame 8, starting at program frame 10.
fn edit() -> NleTimeline {
    let mut edit = NleTimeline::new(48_000, 24, 8, 16);
    let v1 = edit.add_track("V1").unwrap();
    let a1 = edit.add_track("A1").unwrap();
    let total = REEL_FRAMES * STEP;
    edit.add_clip(v1, FIRST, 0, 24 * STEP, 12 * STEP, total)
        .unwrap();
    let second = edit
        .add_clip(v1, SECOND, 24 * STEP, 36 * STEP, 5 * STEP, total)
        .unwrap();
    edit.set_dissolve(second, 6).unwrap();
    edit.add_clip(a1, MUSIC, 10 * STEP, 50 * STEP, 8 * STEP, total)
        .unwrap();
    edit
}

fn source() -> GeneratedSource {
    let mut source = GeneratedSource::default();
    for (asset, top, bottom) in [
        (FIRST, [200, 80, 40], [20, 30, 90]),
        (SECOND, [30, 160, 120], [240, 220, 60]),
    ] {
        source.insert(
            asset,
            GeneratedReel {
                frames: REEL_FRAMES,
                top,
                bottom,
            },
        );
    }
    source
}

fn workspace(edit: NleTimeline) -> MediaWorkspace {
    let mut ws = MediaWorkspace::new(CONFIG, edit, source()).unwrap();
    ws.set_audio(
        BTreeMap::from([(MUSIC, tone(REEL_FRAMES))]),
        BTreeMap::new(),
        BTreeMap::new(),
    )
    .unwrap();
    ws
}

fn options() -> MediaDeliveryOptions {
    MediaDeliveryOptions::ebu_r128("live_cut")
}

fn deliver(ws: &mut MediaWorkspace) -> (Scratch, AssetDb, NleDeliveryReport) {
    let dir = Scratch::new();
    let mut db = AssetDb::new();
    let report = deliver_media_workspace(ws, &options(), &dir.0, &mut db).expect("live delivery");
    (dir, db, report)
}

fn artifact(report: &NleDeliveryReport, role: &str) -> Vec<u8> {
    std::fs::read(&report.artifact(role).expect(role).path).expect(role)
}

fn poster(report: &NleDeliveryReport) -> (u32, Vec<u8>) {
    let png = decode_png(&artifact(report, "poster"), &DecodeLimits::standard_4k()).expect("PNG");
    assert_eq!((png.width, png.height), report.poster_size);
    (png.width, png.data)
}

fn pixel(rgba: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let i = (y as usize * width as usize + x as usize) * 4;
    rgba[i..i + 4].try_into().unwrap()
}

// ------------------------------------------------------------------ delivery

#[test]
fn edl_timecodes_match_the_edit() {
    let (_dir, _db, report) = deliver(&mut workspace(edit()));
    let text = String::from_utf8(artifact(&report, "edl")).unwrap();
    assert_eq!(text, report.edl_text);
    let doc = parse_edl(&text, TimecodeRate::Fps24).unwrap();
    assert_eq!(doc.title, "live_cut");
    let rows: Vec<_> = doc
        .events
        .iter()
        .map(|e| {
            (
                e.track,
                e.reel.as_str(),
                e.edit_type,
                [e.src_in, e.src_out, e.rec_in, e.rec_out].map(|t| t.to_string()),
            )
        })
        .collect();
    let tc = |t: [&str; 4]| t.map(str::to_string);
    assert_eq!(
        rows,
        [
            (
                EdlTrack::Video,
                "00000001",
                EdlEditType::Cut,
                tc(["00:00:00:12", "00:00:01:12", "00:00:00:00", "00:00:01:00"]),
            ),
            (
                EdlTrack::AudioCh(1),
                "0000000A",
                EdlEditType::Cut,
                tc(["00:00:00:08", "00:00:02:10", "00:00:00:10", "00:00:02:12"]),
            ),
            (
                EdlTrack::Video,
                "00ABCDEF",
                EdlEditType::Dissolve { frames: 6 },
                tc(["00:00:00:05", "00:00:01:17", "00:00:01:00", "00:00:02:12"]),
            ),
        ]
    );
    assert_eq!(report.program_frames, 60);
    assert_eq!(report.program_duration_tc, "00:00:02:12");
}

#[test]
fn edl_follows_a_changed_edit() {
    let mut changed = edit();
    let second = changed
        .state()
        .clips
        .values()
        .find(|c| c.asset_id == SECOND)
        .unwrap()
        .id;
    changed
        .razor_split(second, 40 * STEP)
        .expect("split the second shot");
    let (_dir, _db, report) = deliver(&mut workspace(changed));
    let shots: Vec<_> = report
        .events
        .iter()
        .filter(|e| e.reel == reel_name(SECOND))
        .map(|e| (e.src_in.as_str(), e.rec_in.as_str(), e.rec_out.as_str()))
        .collect();
    assert_eq!(
        shots,
        [
            ("00:00:00:05", "00:00:01:00", "00:00:01:16"),
            ("00:00:00:21", "00:00:01:16", "00:00:02:12"),
        ]
    );
}

#[test]
fn poster_shows_source_pixels_of_the_rendered_frames() {
    let mut ws = workspace(edit());
    let (_dir, _db, report) = deliver(&mut ws);
    let (sheet_w, rgba) = poster(&report);
    let (_, _, tw, th) = poster_layout(CONFIG.width, CONFIG.height, 2);
    assert_eq!((tw, th), (160, 90));

    // (mid-shot program frame, asset, source frame shown there)
    let shots = [(12, FIRST, 24), (42, SECOND, 23)];
    for (k, (index, asset, source_frame)) in shots.into_iter().enumerate() {
        let rendered = ws.render_frame(index).unwrap();
        let decoded = source().decode(asset, source_frame, 320, 180).unwrap();
        let left = 4 + k as u32 * (tw + 4);
        let mut colors = BTreeSet::new();
        for ty in 0..th {
            for tx in 0..tw {
                let shown = pixel(&rgba, sheet_w, left + tx, 4 + ty);
                let at = ((ty * 2) * 320 + tx * 2) as usize;
                assert_eq!(shown, rendered.rgba[at], "shot {k} at {tx},{ty}");
                // Neutral grade and sRGB view: the reel's own pixels come through.
                let original = pixel(&decoded, 320, tx * 2, ty * 2);
                assert_eq!(shown, original, "shot {k} source at {tx},{ty}");
                colors.insert(shown);
            }
        }
        assert!(colors.len() > 50, "shot {k} has {} colours", colors.len());
    }
}

#[test]
fn poster_program_strip_samples_rendered_frames() {
    let mut ws = workspace(edit());
    let (_dir, _db, report) = deliver(&mut ws);
    let (sheet_w, rgba) = poster(&report);
    let strip_w = u64::from(sheet_w - 8);
    let y = report.poster_size.1 - 4 - 8;
    let mut last = None;
    for sx in 0..strip_w {
        let index = sx * report.program_frames / strip_w;
        if last.as_ref().is_none_or(|(i, _)| *i != index) {
            last = Some((index, ws.render_frame(index).unwrap()));
        }
        let frame = &last.as_ref().unwrap().1;
        assert_eq!(
            pixel(&rgba, sheet_w, 4 + sx as u32, y),
            frame.rgba[90 * 320 + 160],
            "strip column {sx}"
        );
    }
}

#[test]
fn poster_carries_the_workspace_grade() {
    let mut ws = workspace(edit());
    let (_a, _, plain) = deliver(&mut ws);
    ws.set_grade(ColorWheelsGrade {
        exposure_stops: -1.0,
        ..ColorWheelsGrade::default()
    })
    .unwrap();
    let (_b, _, graded) = deliver(&mut ws);
    let sha = |r: &NleDeliveryReport, role: &str| r.artifact(role).unwrap().sha256.clone();
    assert_ne!(sha(&plain, "poster"), sha(&graded, "poster"));
    assert_eq!(sha(&plain, "edl"), sha(&graded, "edl"));
    assert_eq!(sha(&plain, "mix"), sha(&graded, "mix"));
}

#[test]
fn wav_is_the_workspace_mix_normalized_to_the_target() {
    let ws = &mut workspace(edit());
    let (_dir, _db, report) = deliver(ws);
    let (rate, pcm) = daw::decode_pcm16_wav(&artifact(&report, "mix")).unwrap();
    assert_eq!((rate, pcm.len()), (48_000, 60 * STEP as usize));
    assert!((report.loudness.integrated_lufs + 23.0).abs() < 0.1);
    assert!(report.loudness.true_peak_dbtp <= -1.0);

    let mut raw = vec![[0.0_f32; 2]; pcm.len()];
    ws.mixer().unwrap().mix_into(0, &mut raw);
    let gain = 10_f64.powf(report.loudness.applied_gain_db / 20.0);
    for (i, (shipped, mixed)) in pcm.iter().zip(&raw).enumerate() {
        for (s, m) in shipped.iter().zip(mixed) {
            let expected = f64::from(*m) * gain * 32_767.0;
            assert!(
                (f64::from(*s) - expected).abs() <= 1.5,
                "sample {i}: {s} vs {expected}"
            );
        }
    }
    // The clip starts at frame 10: silence before, signal after.
    let start = 10 * STEP as usize;
    assert!(pcm[..start].iter().all(|s| *s == [0, 0]));
    assert!(pcm[start..].iter().any(|s| s[0].abs() > 500));
}

#[test]
fn artifacts_are_published_and_repeatable() {
    let (dir, db, first) = deliver(&mut workspace(edit()));
    let (_dir2, _db2, second) = deliver(&mut workspace(edit()));
    let names = artifact_file_names("live_cut");
    for (role, file) in ROLES.iter().zip(&names) {
        let a = first.artifact(role).unwrap();
        assert_eq!(a.path, dir.0.join("live_cut").join(file));
        let bytes = artifact(&first, role);
        assert_eq!(sha256_hex(&bytes), a.sha256);
        assert_eq!(
            bytes,
            artifact(&second, role),
            "{role} differs between runs"
        );
        let uri = format!("{}/{file}", bridge_uri_prefix("live_cut"));
        assert_eq!(db.get_by_uri(&uri).unwrap().payload.as_slice(), bytes);
    }
    let on_disk = std::fs::read_dir(dir.0.join("live_cut")).unwrap().count();
    assert_eq!(on_disk, ROLES.len());
}

#[test]
fn legacy_studio_clip_list_is_deliverable() {
    let mut ws = workspace_from_studio(&MediaStudioState::default(), CONFIG).unwrap();
    let (_dir, _db, report) = deliver(&mut ws);
    // Two shots (0-4.5 s, 4.5-11 s) and two sounds (0-11 s, 11-14 s).
    let rec: BTreeSet<_> = report
        .events
        .iter()
        .map(|e| (e.track.as_str(), e.rec_in.as_str(), e.rec_out.as_str()))
        .collect();
    assert_eq!(
        rec,
        BTreeSet::from([
            ("V1", "00:00:00:00", "00:00:04:12"),
            ("V1", "00:00:04:12", "00:00:11:00"),
            ("A1", "00:00:00:00", "00:00:11:00"),
            ("A1", "00:00:11:00", "00:00:14:00"),
        ])
    );
    // Sound runs past the last shot: the strip ends in black.
    let (w, rgba) = poster(&report);
    let y = report.poster_size.1 - 4 - 8;
    assert_eq!(pixel(&rgba, w, w - 5, y), [0, 0, 0, 255]);
}

// --------------------------------------------------------------- fail closed

/// Runs `result` against a fresh directory and database and requires an error
/// that left both untouched.
fn refused(
    run: impl FnOnce(&Path, &mut AssetDb) -> Result<NleDeliveryReport, NleDeliveryError>,
) -> NleDeliveryError {
    let dir = Scratch::new();
    let mut db = AssetDb::new();
    let error = run(&dir.0, &mut db).expect_err("delivery must be refused");
    assert!(dir.is_empty(), "files left behind after: {error}");
    for name in ["live_cut", "direct"] {
        for file in artifact_file_names(name) {
            let uri = format!("{}/{file}", bridge_uri_prefix(name));
            assert!(db.get_by_uri(&uri).is_none(), "{uri} registered");
        }
    }
    error
}

fn assert_says(error: &NleDeliveryError, needle: &str) {
    assert!(error.to_string().contains(needle), "{error}");
}

#[test]
fn undeliverable_edits_are_refused() {
    let total = REEL_FRAMES * STEP;

    // Layered video has no CMX 3600 representation.
    let mut layered = edit();
    let v2 = layered.add_track("V2").unwrap();
    layered
        .add_clip(v2, FIRST, 30 * STEP, 10 * STEP, 0, total)
        .unwrap();
    let e = refused(|d, db| deliver_media_workspace(&mut workspace(layered), &options(), d, db));
    assert!(matches!(e, NleDeliveryError::Edl(_)), "{e}");
    assert_says(&e, "overlap on EDL channel Video");

    // Sample-accurate audio edits that miss a frame boundary have no timecode.
    let mut off_grid = edit();
    let a2 = off_grid.add_track("A2").unwrap();
    off_grid
        .add_clip(a2, MUSIC, 7, 10 * STEP, 0, total)
        .unwrap();
    let e = refused(|d, db| deliver_media_workspace(&mut workspace(off_grid), &options(), d, db));
    assert_says(&e, "record start at tick 7 is not on a frame boundary");

    let mut silent = NleTimeline::new(48_000, 24, 2, 2);
    let v1 = silent.add_track("V1").unwrap();
    silent.add_clip(v1, FIRST, 0, 48 * STEP, 0, total).unwrap();
    let e = refused(|d, db| deliver_media_workspace(&mut workspace(silent), &options(), d, db));
    assert_says(&e, "audio clip count 0");

    let empty = NleTimeline::new(48_000, 24, 2, 2);
    let e = refused(|d, db| deliver_media_workspace(&mut workspace(empty), &options(), d, db));
    assert_says(&e, "video clip count 0");
}

#[test]
fn bad_options_are_refused() {
    for name in ["", "../escape", "a/b", "nul"] {
        let bad = MediaDeliveryOptions::ebu_r128(name);
        let e = refused(|d, db| deliver_media_workspace(&mut workspace(edit()), &bad, d, db));
        assert!(matches!(e, NleDeliveryError::InvalidSpec(_)), "{e}");
    }
    for (lufs, peak) in [(f64::NAN, -1.0), (0.0, -1.0), (-23.0, 3.0)] {
        let bad = MediaDeliveryOptions {
            target_lufs: lufs,
            max_true_peak_dbtp: peak,
            ..options()
        };
        let e = refused(|d, db| deliver_media_workspace(&mut workspace(edit()), &bad, d, db));
        assert!(matches!(e, NleDeliveryError::InvalidSpec(_)), "{e}");
    }
    let e = refused(|d, db| {
        deliver_media_workspace(&mut workspace(edit()), &options(), &d.join(".."), db)
    });
    assert_says(&e, "must not contain '..'");
}

fn direct_input() -> LiveDeliveryInput {
    let timeline = edit();
    let clips = &timeline.state().clips;
    LiveDeliveryInput {
        name: "direct".into(),
        width: 320,
        height: 180,
        target_lufs: -23.0,
        max_true_peak_dbtp: -1.0,
        mixer: workspace(edit()).mixer().unwrap(),
        clip_names: clips.keys().map(|&id| (id, format!("shot{id}"))).collect(),
        reels: clips
            .values()
            .map(|c| (c.asset_id, reel_name(c.asset_id)))
            .collect(),
        timeline,
    }
}

fn flat_frame(index: u64) -> Result<RenderedFrame, String> {
    Ok(RenderedFrame {
        index,
        width: 320,
        height: 180,
        rgba: vec![[9, 8, 7, 255]; 320 * 180],
    })
}

#[test]
fn entry_point_validates_its_input() {
    type Mutate = fn(&mut LiveDeliveryInput);
    let cases: [(&str, Mutate); 7] = [
        ("has no name", |i| i.clip_names.clear()),
        ("duplicate clip name", |i| {
            i.clip_names.values_mut().for_each(|n| *n = "same".into());
        }),
        ("has no reel", |i| i.reels.clear()),
        ("names more than one asset", |i| {
            i.reels.values_mut().for_each(|r| *r = "TAPE".into());
        }),
        ("resolution 321x180", |i| i.width = 321),
        ("mixer clips do not match", |i| {
            i.mixer = AudioMixer::new(48_000).unwrap();
        }),
        ("one per sample at 96000 Hz", |i| {
            i.mixer = AudioMixer::new(96_000).unwrap();
        }),
    ];
    for (needle, mutate) in cases {
        let mut input = direct_input();
        mutate(&mut input);
        let e = refused(|d, db| run_live_nle_delivery(input, flat_frame, d, db));
        assert_says(&e, needle);
    }
    let dir = Scratch::new();
    run_live_nle_delivery(direct_input(), flat_frame, &dir.0, &mut AssetDb::new())
        .expect("the unmodified input delivers");
}

#[test]
fn bad_rendered_frames_are_refused() {
    let e = refused(|d, db| {
        run_live_nle_delivery(direct_input(), |_| Err("decoder lost".into()), d, db)
    });
    assert!(matches!(e, NleDeliveryError::Render(_)), "{e}");
    assert_says(&e, "frame 12: decoder lost");

    let mutations: [fn(&mut RenderedFrame); 3] = [
        |f| f.index += 1,
        |f| f.width = 160,
        |f| f.rgba.truncate(100),
    ];
    for mutate in mutations {
        let e = refused(|d, db| {
            let render = |index| {
                let mut frame = flat_frame(index)?;
                mutate(&mut frame);
                Ok(frame)
            };
            run_live_nle_delivery(direct_input(), render, d, db)
        });
        assert_says(&e, "asked for frame 12 at 320x180");
    }
}

#[test]
fn master_gain_on_the_supplied_mixer_does_not_change_the_result() {
    let run = |gain| {
        let dir = Scratch::new();
        let mut input = direct_input();
        input.mixer.set_master_gain_db(gain).unwrap();
        run_live_nle_delivery(input, flat_frame, &dir.0, &mut AssetDb::new())
            .unwrap()
            .manifest_json
    };
    assert_eq!(run(0.0), run(-12.0));
}

// ----------------------------------------------------------- demo unchanged

/// Digests recorded from the bridge before live delivery was added. The WAV
/// and the manifest that hashes it go through the platform's `sin`, so only
/// the integer-derived artifacts are pinned.
#[test]
fn synthetic_demo_artifacts_are_unchanged() {
    let dir = Scratch::new();
    let report = run_nle_delivery_bridge(
        &NleDeliverySpec::demo("promo_cut"),
        &dir.0,
        &mut AssetDb::new(),
    )
    .unwrap();
    let sha = |role| report.artifact(role).unwrap().sha256.as_str();
    assert_eq!(
        sha("edl"),
        "a6a5c488c4327f82d504ec0b30629f836dc289cc07858f4e8c75b3fdc532a70e"
    );
    assert_eq!(
        sha("poster"),
        "9479addb7c25f0ed6f5a64f471ab154d1a2b13447a285e39d152bf2b17bc8f2a"
    );
}
