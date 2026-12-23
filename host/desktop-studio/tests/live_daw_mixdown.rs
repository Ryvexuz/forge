//! W10-D: the open DAW workspace song driven through the mixdown bridge.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use asset_db::AssetDb;
use daw::decode_pcm16_wav;
use daw::project::{Bus, Note, Point, Project, Strip, TrackSend};
use timeline::time::Time;

// The adapter names these through `crate::`, so it shares the library's types.
use desktop_studio::{daw_mixdown_bridge, daw_workspace};

#[path = "../src/live_adapters/daw_mixdown.rs"]
mod daw_mixdown;

use daw_mixdown::{LiveMixdownOptions, live_mixdown_spec, run_live_daw_mixdown};
use daw_mixdown_bridge::{
    DawMixdownError, DawMixdownReport, DawMixdownSpec, MAX_NAME_LEN, MAX_STEMS, PcmAudio,
    StemSource, StemSpec, run_daw_mixdown_bridge,
};
use daw_workspace::{DAW_SAMPLE_RATE, DawWorkspace, samples_to_time};

const RATE: usize = DAW_SAMPLE_RATE as usize;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("forge-w10d-{tag}-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn at(samples: usize) -> Time {
    samples_to_time(samples as i64).expect("whole sample time")
}

fn point(sample: usize, value: f64) -> Point {
    Point {
        tick: at(sample).0,
        value,
    }
}

/// A stereo sine take whose channels differ in level.
fn sine(freq: f64, peak: f64, frames: usize) -> Vec<[i16; 2]> {
    (0..frames)
        .map(|n| {
            let s = (std::f64::consts::TAU * freq * n as f64 / RATE as f64).sin() * peak * 32_767.0;
            [s.round() as i16, (s * 0.5).round() as i16]
        })
        .collect()
}

fn gain_strip(gain: f64) -> Strip {
    Strip {
        gain: vec![point(0, gain)],
        ..Strip::default()
    }
}

/// Two seconds: a full-length take and one placed and trimmed off-grid.
fn song() -> DawWorkspace {
    let mut ws = DawWorkspace::new(2.0).unwrap();
    ws.record_audio_take("bass", Time(0), &sine(110.0, 0.4, 2 * RATE))
        .unwrap();
    ws.record_audio_take("lead", Time(0), &sine(660.0, 0.3, RATE))
        .unwrap();
    ws.place_take("lead", at(12_345), at(1_000), at(40_001))
        .unwrap();
    ws
}

fn run(ws: &DawWorkspace, tag: &str) -> (DawMixdownReport, TempDir) {
    let dir = TempDir::new(tag);
    let report = run_live_daw_mixdown(
        ws,
        &LiveMixdownOptions::new("song"),
        dir.path(),
        &mut AssetDb::new(),
    )
    .expect("live mixdown");
    (report, dir)
}

fn artifact_bytes(report: &DawMixdownReport, role: &str) -> Vec<u8> {
    std::fs::read(&report.artifact(role).expect(role).path).expect("read artifact")
}

fn pcm(wav: &[u8]) -> Vec<[i16; 2]> {
    let (rate, frames) = decode_pcm16_wav(wav).expect("decode WAV");
    assert_eq!(rate, DAW_SAMPLE_RATE);
    frames
}

/// Every bridge stem must match the workspace's own bounce of the same song.
/// The two encoders scale by 32767 and 32768, hence the two-code slack.
fn assert_matches_bounce(ws: &mut DawWorkspace, tag: &str) {
    let live = live_mixdown_spec(ws, &LiveMixdownOptions::new("song")).unwrap();
    let (report, _dir) = run(ws, tag);
    let bounce = ws.bounce().expect("workspace bounce");
    assert_eq!(report.stems.len(), bounce.stems.len());
    for ((stem, source), (name, wav)) in report.stems.iter().zip(&live.sources).zip(&bounce.stems) {
        assert_eq!(source, name);
        let got = pcm(&artifact_bytes(&report, &format!("stem:{}", stem.name)));
        let want = pcm(wav);
        assert_eq!(got.len(), want.len(), "{name} length");
        assert!(want.iter().any(|f| *f != [0, 0]), "{name} is audible");
        for (i, (g, w)) in got.iter().zip(&want).enumerate() {
            for ch in 0..2 {
                assert!(
                    (i32::from(g[ch]) - i32::from(w[ch])).abs() <= 2,
                    "{name} frame {i} channel {ch}: bridge {} vs bounce {}",
                    g[ch],
                    w[ch]
                );
            }
        }
    }
}

fn pcm_spec(audio: PcmAudio) -> DawMixdownSpec {
    let mut spec = DawMixdownSpec::demo("pcm");
    spec.stems = vec![StemSpec {
        name: "take".into(),
        source: StemSource::Pcm(audio),
        start_frame: 0,
        duration_frames: spec.program_frames,
        pan: 0.0,
        gain_db: 0.0,
        fade_in_frames: 0,
        fade_out_frames: 0,
        eq_bands: vec![],
        compressor: None,
        aux_send_gain: 0.0,
        mute: false,
    }];
    spec
}

// ------------------------------------------------------------------ bridge

/// Hashes recorded from the bridge before the PCM source was added. They
/// depend on the platform's `sin`/`pow`, so they are pinned where recorded.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn demo_output_is_byte_identical_to_before_pcm_stems() {
    use asset_db::sha256_hex;
    const GOLDEN: [(&str, &str); 6] = [
        (
            "stem_bass.wav",
            "e0775b265f7e7aacd3b9e38acb441d78293cd9c5535825ba82a10e0e5d85d203",
        ),
        (
            "stem_lead.wav",
            "7e4012aaee9e566a4cbc163809670cb4b113be1b23a142c5eb6c4e9e0bf5b704",
        ),
        (
            "stem_pad.wav",
            "04c04351c1e559b3649931524b05c4f067e6cbfc62a52e1950da4fe90b720dc8",
        ),
        (
            "studio_mix_master.wav",
            "7ca6b858b0d052fa0bacc53ee2ed4cb1c18788303c5334a0d2132fb8c069cdf4",
        ),
        (
            "studio_mix_delivery_report.json",
            "8b2842d9a49044c4632720da74f1b6e11810b7f749be1e21b0da77dd4c532ba2",
        ),
        (
            "studio_mix_manifest.json",
            "37e1422a745a5f9475a6d7291a28bd6e5c6c6a29f40550dfb2ca69e2dab324af",
        ),
    ];
    let dir = TempDir::new("golden");
    let spec = DawMixdownSpec::demo("studio_mix");
    let report = run_daw_mixdown_bridge(&spec, dir.path(), &mut AssetDb::new()).unwrap();
    assert_eq!(report.artifacts.len(), GOLDEN.len());
    for (artifact, (file, sha256)) in report.artifacts.iter().zip(GOLDEN) {
        assert_eq!(artifact.file, file);
        let disk = std::fs::read(&artifact.path).unwrap();
        assert_eq!(sha256_hex(&disk), sha256, "{file}");
    }
}

#[test]
fn pcm_stem_ships_the_given_audio_and_pads_with_silence() {
    let take = sine(440.0, 0.5, 3 * RATE);
    let spec = pcm_spec(PcmAudio::from_pcm16(DAW_SAMPLE_RATE, &take));
    let dir = TempDir::new("pcm");
    let report = run_daw_mixdown_bridge(&spec, dir.path(), &mut AssetDb::new()).unwrap();
    let got = pcm(&artifact_bytes(&report, "stem:take"));
    assert_eq!(got.len(), 4 * RATE);
    for (g, w) in got.iter().zip(&take) {
        assert!((0..2).all(|c| (i32::from(g[c]) - i32::from(w[c])).abs() <= 1));
    }
    assert!(got[take.len()..].iter().all(|f| *f == [0, 0]));
}

#[test]
fn pcm_stem_validation_fails_closed() {
    let frames = |v: Vec<[f32; 2]>| -> Arc<[[f32; 2]]> { v.into() };
    let cases = [
        (44_100, frames(vec![[0.1; 2]; 10]), "sample rate"),
        (DAW_SAMPLE_RATE, frames(vec![]), "empty"),
        (
            DAW_SAMPLE_RATE,
            frames(vec![[0.1; 2]; 4 * RATE + 1]),
            "do not fit",
        ),
        (
            DAW_SAMPLE_RATE,
            frames(vec![[0.1, 0.1], [0.1, f32::NAN]]),
            "PCM frame 1 holds a non-finite",
        ),
    ];
    for (sample_rate, frames, needle) in cases {
        let spec = pcm_spec(PcmAudio {
            sample_rate,
            frames,
        });
        let err = spec.validate().expect_err(needle);
        assert!(matches!(err, DawMixdownError::InvalidSpec(_)));
        assert!(err.to_string().contains(needle), "{err}");
    }

    // Too loud after its gain: refused before anything is written.
    let mut spec = pcm_spec(PcmAudio::from_pcm16(
        DAW_SAMPLE_RATE,
        &sine(440.0, 0.9, 4 * RATE),
    ));
    spec.stems[0].gain_db = 6.0;
    let dir = TempDir::new("loud");
    let mut db = AssetDb::new();
    let err = run_daw_mixdown_bridge(&spec, dir.path(), &mut db).expect_err("overload");
    assert!(err.to_string().contains("\"take\" peaks at"), "{err}");
    assert_eq!(db.records().count(), 0);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

// ----------------------------------------------------------------- adapter

#[test]
fn muted_track_is_silent_in_its_stem_and_in_the_master() {
    let mut ws = song();
    let (open, _open_dir) = run(&ws, "open");
    ws.set_strip(
        "lead",
        Strip {
            mute: true,
            ..Strip::default()
        },
    )
    .unwrap();
    let (muted, _muted_dir) = run(&ws, "muted");

    let mut solo = DawWorkspace::new(2.0).unwrap();
    solo.record_audio_take("bass", Time(0), &sine(110.0, 0.4, 2 * RATE))
        .unwrap();
    let (without, _without_dir) = run(&solo, "without");

    assert_eq!(
        muted.stems.iter().map(|s| s.mute).collect::<Vec<_>>(),
        [false, true]
    );
    let stem = pcm(&artifact_bytes(&muted, "stem:lead"));
    assert_eq!(stem.len(), 2 * RATE);
    assert!(stem.iter().all(|f| *f == [0, 0]));

    // The master holds nothing of the muted track: it equals a song without it.
    let master = artifact_bytes(&muted, "master_wav");
    assert_eq!(master, artifact_bytes(&without, "master_wav"));
    assert_ne!(master, artifact_bytes(&open, "master_wav"));
    assert_eq!(
        artifact_bytes(&muted, "stem:bass"),
        artifact_bytes(&open, "stem:bass")
    );
}

#[test]
fn gain_pan_and_mute_map_onto_stem_settings() {
    let mut ws = song();
    ws.set_strip(
        "bass",
        Strip {
            pan: -0.5,
            ..gain_strip(0.5)
        },
    )
    .unwrap();
    ws.set_strip("lead", gain_strip(1.5)).unwrap();
    let live = live_mixdown_spec(&ws, &LiveMixdownOptions::new("song")).unwrap();
    assert_eq!(live.sources, ["bass", "lead"]);
    assert_eq!(live.spec.program_frames, 50);
    let [bass, lead] = live.spec.stems.as_slice() else {
        panic!("two stems expected");
    };
    assert!((bass.gain_db - 20.0 * 0.5_f64.log10()).abs() < 1e-12);
    assert!((lead.gain_db - 20.0 * 1.5_f64.log10()).abs() < 1e-12);
    assert_eq!((bass.pan, lead.pan), (-0.5, 0.0));
    assert!(!bass.mute && !lead.mute);
    assert_matches_bounce(&mut ws, "gain");
}

#[test]
fn gains_the_bridge_cannot_hold_are_rendered_into_the_audio() {
    let mut ws = song();
    ws.set_strip(
        "bass",
        Strip {
            gain: vec![point(0, 0.2), point(RATE, 1.2)],
            ..Strip::default()
        },
    )
    .unwrap();
    // A pre-fader echo with feedback next to a turned-down direct signal.
    ws.set_strip(
        "lead",
        Strip {
            pan: 0.4,
            send: vec![point(0, 0.5)],
            delay_samples: 4_800,
            feedback: 0.3,
            ..gain_strip(0.25)
        },
    )
    .unwrap();
    let live = live_mixdown_spec(&ws, &LiveMixdownOptions::new("song")).unwrap();
    assert!(live.spec.stems.iter().all(|s| s.gain_db == 0.0));
    assert_eq!(live.spec.stems[1].pan, 0.4);
    assert_matches_bounce(&mut ws, "baked");

    // Zero gain is below any dB value: silent, though not muted.
    ws.set_strip("lead", gain_strip(0.0)).unwrap();
    let (report, _dir) = run(&ws, "zero");
    assert!(!report.stems[1].mute);
    let lead = pcm(&artifact_bytes(&report, "stem:lead"));
    assert!(lead.iter().all(|f| *f == [0, 0]));
}

#[test]
fn midi_tracks_and_aux_buses_become_stems() {
    let mut project = Project::new_v2(at(2 * RATE)).unwrap();
    project
        .record("vox", Time(0), &sine(300.0, 0.3, 2 * RATE))
        .unwrap();
    project
        .add_midi(
            "keys",
            vec![Note {
                tick: at(4_801).0,
                length: at(48_000).0,
                pitch: 64,
                velocity: 90,
            }],
        )
        .unwrap();
    project.set_strip("vox", gain_strip(0.8)).unwrap();
    project
        .add_aux_bus(Bus {
            gain: 0.5,
            delay_samples: 2_400,
            feedback: 0.25,
            ..Bus::new("Hall")
        })
        .unwrap();
    project
        .add_track_send(TrackSend::new("vox", "Hall", 0.6))
        .unwrap();
    let mut ws = DawWorkspace::new(2.0).unwrap();
    ws.load_daw_bytes(&project.save().unwrap()).unwrap();

    let live = live_mixdown_spec(&ws, &LiveMixdownOptions::new("song")).unwrap();
    assert_eq!(live.sources, ["vox", "keys", "Hall"]);
    assert!((live.spec.stems[2].gain_db - 20.0 * 0.5_f64.log10()).abs() < 1e-12);
    assert_matches_bounce(&mut ws, "bus");

    // Muting the only sending track also empties the bus return.
    ws.set_strip(
        "vox",
        Strip {
            mute: true,
            ..Strip::default()
        },
    )
    .unwrap();
    let (report, _dir) = run(&ws, "bus-mute");
    for role in ["stem:vox", "stem:Hall"] {
        let stem = pcm(&artifact_bytes(&report, role));
        assert!(stem.iter().all(|f| *f == [0, 0]), "{role}");
    }
}

#[test]
fn mapping_is_deterministic_and_leaves_the_song_untouched() {
    let mut ws = song();
    ws.set_strip("lead", gain_strip(0.7)).unwrap();
    let before = ws.save_daw_bytes().unwrap();
    let options = LiveMixdownOptions::new("song");
    let first = live_mixdown_spec(&ws, &options).unwrap();
    let mut reloaded = DawWorkspace::new(1.0).unwrap();
    reloaded.load_daw_bytes(&before).unwrap();
    assert_eq!(first, live_mixdown_spec(&ws, &options).unwrap());
    assert_eq!(first, live_mixdown_spec(&reloaded, &options).unwrap());

    let (a, _dir_a) = run(&ws, "det-a");
    let (b, _dir_b) = run(&reloaded, "det-b");
    assert_eq!(a.artifacts.len(), 5);
    for (x, y) in a.artifacts.iter().zip(&b.artifacts) {
        assert_eq!((&x.role, &x.sha256), (&y.role, &y.sha256));
    }
    assert_eq!(ws.save_daw_bytes().unwrap(), before);
}

#[test]
fn track_names_become_unique_path_safe_stem_names() {
    let long = "x".repeat(60);
    let names = [
        "Lead Vox",
        "lead/vox",
        "LEAD_VOX",
        "CON",
        "-dash",
        "\u{e9}t\u{e9}",
        &long,
    ];
    let mut ws = DawWorkspace::new(1.0).unwrap();
    for name in names {
        ws.record_audio_take(name, Time(0), &sine(200.0, 0.05, RATE))
            .unwrap();
    }
    let live = live_mixdown_spec(&ws, &LiveMixdownOptions::new("song")).unwrap();
    assert_eq!(live.sources, names);
    let stems: Vec<&str> = live.spec.stems.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        stems,
        [
            "Lead_Vox",
            "lead_vox_2",
            "LEAD_VOX_3",
            "track_CON",
            "track_-dash",
            "_t_",
            &long[..MAX_NAME_LEN],
        ]
    );
}

#[test]
fn durations_round_up_to_whole_video_frames() {
    let mut ws = song();
    ws.set_duration(at(2 * RATE + 1)).unwrap();
    let live = live_mixdown_spec(&ws, &LiveMixdownOptions::new("song")).unwrap();
    assert_eq!(live.spec.program_frames, 51);
    let (report, _dir) = run(&ws, "round");
    assert_eq!(report.total_audio_frames, 51 * 1_920);
}

#[test]
fn unusable_songs_fail_closed_with_a_reason() {
    let refuse = |ws: &DawWorkspace, options: &LiveMixdownOptions, needle: &str| {
        let dir = TempDir::new("refuse");
        let mut db = AssetDb::new();
        let err = run_live_daw_mixdown(ws, options, dir.path(), &mut db).expect_err(needle);
        assert!(err.to_string().contains(needle), "{needle:?} not in {err}");
        assert_eq!(db.records().count(), 0);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    };
    let ok = LiveMixdownOptions::new("song");
    let mute = Strip {
        mute: true,
        ..Strip::default()
    };

    refuse(&DawWorkspace::new(2.0).unwrap(), &ok, "no tracks");
    refuse(&song(), &LiveMixdownOptions::new("../up"), "mixdown name");
    let mut options = ok.clone();
    options.fps = 23;
    refuse(&song(), &options, "fps 23 unsupported");
    options = ok.clone();
    options.target_lufs = f64::NAN;
    refuse(&song(), &options, "target_lufs must be finite");

    let mut ws = song();
    ws.set_master(1.0, true).unwrap();
    refuse(&ws, &ok, "master is muted or at zero gain");
    ws.set_master(0.0, false).unwrap();
    refuse(&ws, &ok, "master is muted or at zero gain");

    let mut ws = song();
    ws.set_strip("bass", mute.clone()).unwrap();
    ws.set_strip("lead", mute).unwrap();
    refuse(&ws, &ok, "every track in the open DAW song is muted");

    let mut ws = song();
    ws.set_strip("bass", gain_strip(4.0)).unwrap();
    refuse(&ws, &ok, "\"bass\" peaks at");

    let mut ws = song();
    ws.set_duration(at(61 * RATE)).unwrap();
    refuse(&ws, &ok, "lasts 61.000 s");

    let mut ws = DawWorkspace::new(0.5).unwrap();
    ws.record_audio_take("hit", Time(0), &sine(200.0, 0.2, 100))
        .unwrap();
    refuse(&ws, &ok, "lasts 0.500 s");

    let mut ws = DawWorkspace::new(1.0).unwrap();
    for i in 0..=MAX_STEMS {
        ws.record_audio_take(&format!("t{i}"), Time(0), &sine(200.0, 0.02, 100))
            .unwrap();
    }
    refuse(&ws, &ok, "17 tracks and buses");
}
