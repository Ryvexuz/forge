//! IW6-A: Audio DAW <-> Game/Media bridge — multi-track DAW render, LUFS/true-peak
//! normalization, PCM16 WAV bounce with round-trip verification, game spatial cue
//! sheet and AssetDb registration.

#[path = "../src/audio_game_bridge.rs"]
mod audio_game_bridge;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use asset_db::{AssetDb, AssetKind, sha256_hex};
use audio_game_bridge::{
    AudioGameBridgeError, AudioGameBridgeReport, AudioGameBridgeSpec, CUE_SHEET_SCHEMA,
    GAME_TICK_HZ, LUFS_TOLERANCE_LU, MAX_STEMS, StemBus, StemCue, StemSource, StemSpec,
    TRUE_PEAK_TOLERANCE_DB, bridge_dir, bridge_uri_prefix, game_audio_kind_id,
    run_audio_game_bridge,
};
use daw::{MidiNote, decode_pcm16_wav, measure_pcm16};
use game_runtime::audio_fx::{GameAudioEngine, GameAudioKind};

static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);

/// A fresh, empty scratch directory under Cargo's per-target test tmpdir.
fn scratch_dir(tag: &str) -> PathBuf {
    let n = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("audio_game_bridge")
        .join(format!("{tag}-{}-{n}", std::process::id()));
    if dir.exists() {
        std::fs::remove_dir_all(&dir).expect("clear stale scratch dir");
    }
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

fn run(spec: &AudioGameBridgeSpec, tag: &str) -> (AudioGameBridgeReport, AssetDb, PathBuf) {
    let dir = scratch_dir(tag);
    let mut db = AssetDb::new();
    let report = run_audio_game_bridge(spec, &dir, &mut db).expect("bridge run");
    (report, db, dir)
}

fn tone_stem(name: &str, freq_hz: f64, pan: f64) -> StemSpec {
    StemSpec {
        name: name.to_string(),
        bus: StemBus::Music,
        source: StemSource::Tone {
            freq_hz,
            amplitude: 0.5,
        },
        gain_db: 0.0,
        pan,
        cue: StemCue {
            kind: GameAudioKind::DroneAlert,
            world_pos: [0.0, 0.0, 5.0],
            base_gain: 1.0,
            trigger_tick: 0,
            looped: false,
        },
    }
}

#[test]
fn happy_path_writes_verifies_and_registers_all_artifacts() {
    let spec = AudioGameBridgeSpec::demo("demo_session");
    let (report, db, dir) = run(&spec, "happy");
    let root = bridge_dir(&dir, "demo_session");
    let prefix = bridge_uri_prefix("demo_session");

    assert_eq!(report.name, "demo_session");
    assert_eq!(report.sample_rate, 48_000);
    assert_eq!(report.frames, 96_000);
    assert_eq!(report.frames, spec.frames());
    assert_eq!(report.stems.len(), 3);
    assert_eq!(report.mix_stats.frames, report.frames);
    assert!(report.mix_stats.peak > 0.0 && report.mix_stats.peak <= 1.0);
    assert!(report.pre_normalization.integrated_lufs.is_finite());

    // Master WAV on disk matches the report and decodes to the full bounce.
    assert_eq!(report.master.path, root.join("master.wav"));
    assert_eq!(report.master.uri, format!("{prefix}/master.wav"));
    let master_bytes = std::fs::read(&report.master.path).expect("master.wav");
    assert_eq!(master_bytes.len(), report.master.byte_len);
    assert_eq!(sha256_hex(&master_bytes), report.master.sha256);
    let (sr, pcm) = decode_pcm16_wav(&master_bytes).expect("decode master");
    assert_eq!(sr, 48_000);
    assert_eq!(pcm.len(), report.frames);
    assert_eq!(
        measure_pcm16(&pcm, sr).expect("measure"),
        report.master.loudness
    );
    assert_eq!(master_bytes.len(), 44 + report.frames * 4);

    // Every stem is a distinct, non-silent, verified WAV with a game cue.
    let mut shas = BTreeSet::new();
    let mut engine = GameAudioEngine::new();
    engine.set_listener(spec.listener_pos, spec.listener_right);
    for (stem, stem_spec) in report.stems.iter().zip(&spec.stems) {
        assert_eq!(stem.name, stem_spec.name);
        assert_eq!(stem.bus, stem_spec.bus);
        assert_eq!(stem.source, stem_spec.source.id());
        assert_eq!(stem.wav.relative_path, format!("stems/{}.wav", stem.name));
        assert_eq!(
            stem.wav.path,
            root.join("stems").join(format!("{}.wav", stem.name))
        );
        assert_eq!(stem.wav.uri, format!("{prefix}/stems/{}.wav", stem.name));
        let bytes = std::fs::read(&stem.wav.path).expect("stem wav");
        assert_eq!(sha256_hex(&bytes), stem.wav.sha256);
        assert_eq!(bytes.len(), stem.wav.byte_len);
        let (sr, pcm) = decode_pcm16_wav(&bytes).expect("decode stem");
        assert_eq!(sr, 48_000);
        assert_eq!(pcm.len(), report.frames);
        assert!(
            stem.wav.loudness.integrated_lufs.is_finite(),
            "{} silent",
            stem.name
        );
        assert!(shas.insert(stem.wav.sha256.clone()), "duplicate stem audio");

        let expected = engine.emit(
            stem_spec.cue.trigger_tick,
            stem_spec.cue.kind,
            stem_spec.cue.world_pos,
            stem_spec.cue.base_gain,
        );
        assert_eq!(stem.cue, expected);
        assert_eq!(stem.cue.freq_hz, stem_spec.cue.kind.base_freq_hz());
        assert_eq!(stem.looped, stem_spec.cue.looped);
        let (atten, pan) = GameAudioEngine::compute_spatial_gain_pan(
            spec.listener_pos,
            spec.listener_right,
            stem_spec.cue.world_pos,
        );
        assert_eq!(stem.cue.pan, pan);
        assert!((stem.cue.gain - stem_spec.cue.base_gain * atten).abs() < 1e-6);
    }
    assert!(!shas.contains(&report.master.sha256));

    // Cue sheet JSON on disk.
    let cue = &report.cue_sheet;
    assert_eq!(cue.path, root.join("cue_sheet.json"));
    assert_eq!(cue.uri, format!("{prefix}/cue_sheet.json"));
    let on_disk = std::fs::read_to_string(&cue.path).expect("cue sheet");
    assert_eq!(on_disk, cue.json);
    assert_eq!(cue.byte_len, on_disk.len());
    assert_eq!(sha256_hex(on_disk.as_bytes()), cue.sha256);
    assert!(on_disk.contains(&format!("\"schema\": \"{CUE_SHEET_SCHEMA}\"")));
    assert!(on_disk.contains(&format!("\"game_tick_hz\": {GAME_TICK_HZ}")));
    assert!(on_disk.contains(&format!("\"sha256\": \"{}\"", report.master.sha256)));
    assert!(on_disk.contains("\"file\": \"master.wav\""));
    for stem in &report.stems {
        assert!(on_disk.contains(&format!("\"stem\": \"{}\"", stem.name)));
        assert!(on_disk.contains(&format!("\"file\": \"stems/{}.wav\"", stem.name)));
        assert!(on_disk.contains(&format!("\"sha256\": \"{}\"", stem.wav.sha256)));
        assert!(on_disk.contains(&format!(
            "\"kind\": \"{}\"",
            game_audio_kind_id(stem.cue.kind)
        )));
        assert!(on_disk.contains(&format!("\"bus\": \"{}\"", stem.bus.id())));
    }
    assert!(!on_disk.contains("NaN") && !on_disk.contains("inf"));
    assert!(
        !on_disk.contains(dir.to_str().expect("utf8 dir")),
        "cue sheet leaks abs paths"
    );
    assert_eq!(on_disk.matches('{').count(), on_disk.matches('}').count());
    assert_eq!(on_disk.matches('[').count(), on_disk.matches(']').count());

    // AssetDb registration: kinds, payloads, metadata and dependency edges.
    assert_eq!(db.asset_count(), 2 + report.stems.len());
    let master_rec = db.get(report.master.asset_id).expect("master record");
    assert_eq!(master_rec.kind, AssetKind::Audio);
    assert_eq!(master_rec.uri, report.master.uri);
    assert_eq!(master_rec.payload.as_slice(), master_bytes.as_slice());
    assert_eq!(
        master_rec.metadata.get("sha256"),
        Some(&report.master.sha256)
    );
    assert_eq!(
        master_rec.metadata.get("role").map(String::as_str),
        Some("master")
    );
    assert_eq!(
        master_rec.metadata.get("sample_rate").map(String::as_str),
        Some("48000")
    );
    let cue_rec = db.get(cue.asset_id).expect("cue record");
    assert_eq!(cue_rec.kind, AssetKind::Generic);
    assert_eq!(cue_rec.payload.as_slice(), cue.json.as_bytes());
    assert_eq!(
        cue_rec.metadata.get("schema").map(String::as_str),
        Some(CUE_SHEET_SCHEMA)
    );

    let cue_deps: BTreeSet<_> = db.dependencies(cue.asset_id).into_iter().collect();
    let master_deps: BTreeSet<_> = db
        .dependencies(report.master.asset_id)
        .into_iter()
        .collect();
    assert!(cue_deps.contains(&report.master.asset_id));
    for stem in &report.stems {
        let rec = db.get(stem.wav.asset_id).expect("stem record");
        assert_eq!(rec.kind, AssetKind::Audio);
        assert_eq!(rec.metadata.get("stem"), Some(&stem.name));
        assert_eq!(rec.metadata.get("role").map(String::as_str), Some("stem"));
        assert!(cue_deps.contains(&stem.wav.asset_id));
        assert!(master_deps.contains(&stem.wav.asset_id));
    }
    assert_eq!(cue_deps.len(), 1 + report.stems.len());
    let dependents = db.transitive_dependents(report.stems[0].wav.asset_id);
    assert!(dependents.contains(&report.master.asset_id));
    assert!(dependents.contains(&cue.asset_id));
}

#[test]
fn repeated_runs_are_bit_identical_and_idempotent_in_db() {
    let spec = AudioGameBridgeSpec::demo("repeat");
    let (a, _, dir_a) = run(&spec, "repeat-a");
    let (b, _, dir_b) = run(&spec, "repeat-b");
    assert_ne!(dir_a, dir_b);
    assert_eq!(a.master.sha256, b.master.sha256);
    assert_eq!(a.cue_sheet.json, b.cue_sheet.json);
    assert_eq!(a.cue_sheet.sha256, b.cue_sheet.sha256);
    assert_eq!(a.applied_gain_db, b.applied_gain_db);
    assert_eq!(a.pre_normalization, b.pre_normalization);
    assert_eq!(a.master.loudness, b.master.loudness);
    for (x, y) in a.stems.iter().zip(&b.stems) {
        assert_eq!(x.wav.sha256, y.wav.sha256);
        assert_eq!(x.cue, y.cue);
    }

    // Re-running into the same database and directory keeps ids and versions stable.
    let dir = scratch_dir("repeat-same");
    let mut db = AssetDb::new();
    let first = run_audio_game_bridge(&spec, &dir, &mut db).expect("first");
    let count = db.asset_count();
    let second = run_audio_game_bridge(&spec, &dir, &mut db).expect("second");
    assert_eq!(first, second);
    assert_eq!(db.asset_count(), count);
    assert_eq!(db.get(second.master.asset_id).expect("master").version, 1);
    assert_eq!(db.get(second.cue_sheet.asset_id).expect("cue").version, 1);
}

#[test]
fn normalization_hits_target_or_is_capped_by_true_peak() {
    let mut last_rms = f64::NEG_INFINITY;
    for (i, target) in [-30.0, -23.0, -16.0, -12.0].into_iter().enumerate() {
        let mut spec = AudioGameBridgeSpec::demo(&format!("norm{i}"));
        spec.target_lufs = Some(target);
        spec.max_true_peak_dbtp = -1.0;
        let (r, _, _) = run(&spec, "norm");
        let l = &r.master.loudness;
        assert!(
            l.true_peak_dbtp <= -1.0 + TRUE_PEAK_TOLERANCE_DB,
            "target {target}: true peak {}",
            l.true_peak_dbtp
        );
        if r.limited_by_true_peak {
            assert!(l.integrated_lufs <= target + LUFS_TOLERANCE_LU);
            assert!(r.applied_gain_db < target - r.pre_normalization.integrated_lufs);
        } else {
            assert!(
                (l.integrated_lufs - target).abs() <= LUFS_TOLERANCE_LU,
                "target {target}: got {}",
                l.integrated_lufs
            );
            let expected_gain = target - r.pre_normalization.integrated_lufs;
            assert!((r.applied_gain_db - expected_gain).abs() < 1e-9);
        }
        assert!(l.rms_dbfs > last_rms, "louder target must not be quieter");
        last_rms = l.rms_dbfs;
    }
}

#[test]
fn loud_target_under_tight_ceiling_is_limited_by_true_peak() {
    let mut spec = AudioGameBridgeSpec::demo("tight");
    spec.target_lufs = Some(-6.0);
    spec.max_true_peak_dbtp = -9.0;
    let (r, _, _) = run(&spec, "tight");
    assert!(r.limited_by_true_peak);
    assert!(r.master.loudness.true_peak_dbtp <= -9.0 + TRUE_PEAK_TOLERANCE_DB);
    assert!(r.master.loudness.integrated_lufs < -6.0 - 1.0);
    assert!(r.cue_sheet.json.contains("\"limited_by_true_peak\": true"));
}

#[test]
fn no_target_keeps_mix_level_but_enforces_ceiling() {
    let mut spec = AudioGameBridgeSpec::demo("untargeted");
    spec.target_lufs = None;
    spec.max_true_peak_dbtp = -3.0;
    let (r, _, _) = run(&spec, "untargeted");
    assert!(r.applied_gain_db <= 0.0);
    assert!(r.master.loudness.true_peak_dbtp <= -3.0 + TRUE_PEAK_TOLERANCE_DB);
    assert!(r.cue_sheet.json.contains("\"target_lufs\": null"));
    if r.pre_normalization.true_peak_dbtp <= -3.0 {
        assert_eq!(r.applied_gain_db, 0.0);
        assert!(!r.limited_by_true_peak);
    } else {
        assert!(r.limited_by_true_peak);
    }

    // Normalization gain is applied identically to the stems.
    let mut quiet = spec.clone();
    quiet.name = "untargeted_quiet".to_string();
    quiet.max_true_peak_dbtp = -12.0;
    let (q, _, _) = run(&quiet, "untargeted-quiet");
    assert!(q.applied_gain_db < r.applied_gain_db);
    let delta = r.applied_gain_db - q.applied_gain_db;
    for (loud, soft) in r.stems.iter().zip(&q.stems) {
        let diff = loud.wav.loudness.rms_dbfs - soft.wav.loudness.rms_dbfs;
        assert!(
            (diff - delta).abs() < 0.05,
            "stem {} diff {diff} vs {delta}",
            loud.name
        );
    }
}

#[test]
fn hard_pan_routes_stem_to_one_channel() {
    let mut spec = AudioGameBridgeSpec::demo("pan");
    spec.stems = vec![tone_stem("right_only", 440.0, 1.0)];
    spec.sample_rate = 44_100;
    let (r, _, _) = run(&spec, "pan");
    let bytes = std::fs::read(&r.stems[0].wav.path).expect("stem");
    let (sr, pcm) = decode_pcm16_wav(&bytes).expect("decode");
    assert_eq!(sr, 44_100);
    assert!(pcm.iter().all(|f| f[0] == 0), "left channel must be silent");
    assert!(pcm.iter().any(|f| f[1].unsigned_abs() > 1000));
}

#[test]
fn midi_only_and_max_stem_sessions_render() {
    let mut spec = AudioGameBridgeSpec::demo("midi_only");
    spec.stems.truncate(1);
    let (r, db, _) = run(&spec, "midi");
    assert_eq!(r.stems.len(), 1);
    assert_eq!(r.stems[0].source, "midi");
    assert_eq!(db.asset_count(), 3);

    let mut big = AudioGameBridgeSpec::demo("many");
    big.duration_secs = 1.0;
    big.stems = (0..MAX_STEMS)
        .map(|i| {
            let mut s = tone_stem(
                &format!("t{i:02}"),
                220.0 + 55.0 * i as f64,
                -1.0 + i as f64 / 6.0,
            );
            s.bus = [StemBus::Music, StemBus::Sfx, StemBus::Ambience][i % 3];
            s.gain_db = -12.0;
            s
        })
        .collect();
    let (r, db, _) = run(&big, "many");
    assert_eq!(r.stems.len(), MAX_STEMS);
    assert_eq!(db.asset_count(), MAX_STEMS + 2);
}

#[test]
fn sfx_send_feeds_ambience_delay_tail() {
    // A short MIDI blip on the Sfx bus also feeds the Ambience delay, so its stem
    // keeps sounding after the dry note ends.
    let mut spec = AudioGameBridgeSpec::demo("send");
    spec.target_lufs = None;
    spec.stems = vec![StemSpec {
        name: "blip".to_string(),
        bus: StemBus::Sfx,
        source: StemSource::Midi {
            ticks_per_beat: 480,
            notes: vec![MidiNote {
                pitch: 72,
                velocity: 120,
                start_tick: 0,
                duration_ticks: 96, // 0.1 s at 120 BPM
            }],
        },
        gain_db: 0.0,
        pan: 0.0,
        cue: StemCue {
            kind: GameAudioKind::PlayerJump,
            world_pos: [1.0, 2.0, 3.0],
            base_gain: 1.0,
            trigger_tick: 0,
            looped: false,
        },
    }];
    let (r, _, _) = run(&spec, "send");
    let (sr, pcm) =
        decode_pcm16_wav(&std::fs::read(&r.stems[0].wav.path).expect("stem")).expect("decode");
    let echo = (0.15 * f64::from(sr)) as usize..(0.2 * f64::from(sr)) as usize;
    assert!(
        pcm[echo].iter().any(|f| f[0] != 0),
        "ambience echo missing after dry note"
    );
}

fn assert_rejected(spec: &AudioGameBridgeSpec, why: &str) {
    let dir = scratch_dir("reject");
    let mut db = AssetDb::new();
    let err = run_audio_game_bridge(spec, &dir, &mut db).expect_err(why);
    assert!(
        matches!(err, AudioGameBridgeError::InvalidSpec(_)),
        "{why}: unexpected error {err}"
    );
    assert!(!err.to_string().is_empty());
    assert_eq!(db.asset_count(), 0, "{why}: db touched");
    let entries = std::fs::read_dir(&dir).expect("read dir").count();
    assert_eq!(entries, 0, "{why}: files written");
}

#[test]
fn invalid_specs_fail_closed() {
    let base = AudioGameBridgeSpec::demo("reject_base");
    type Mutator = Box<dyn Fn(&mut AudioGameBridgeSpec)>;
    let cases: Vec<(&str, Mutator)> = vec![
        ("sample rate low", Box::new(|s| s.sample_rate = 8_000)),
        ("sample rate high", Box::new(|s| s.sample_rate = 192_000)),
        ("sample rate zero", Box::new(|s| s.sample_rate = 0)),
        ("duration short", Box::new(|s| s.duration_secs = 0.1)),
        ("duration long", Box::new(|s| s.duration_secs = 600.0)),
        ("duration nan", Box::new(|s| s.duration_secs = f64::NAN)),
        (
            "duration inf",
            Box::new(|s| s.duration_secs = f64::INFINITY),
        ),
        ("bpm nan", Box::new(|s| s.bpm = f64::NAN)),
        ("bpm zero", Box::new(|s| s.bpm = 0.0)),
        ("lufs too loud", Box::new(|s| s.target_lufs = Some(-1.0))),
        ("lufs too quiet", Box::new(|s| s.target_lufs = Some(-60.0))),
        ("lufs nan", Box::new(|s| s.target_lufs = Some(f64::NAN))),
        (
            "lufs -inf",
            Box::new(|s| s.target_lufs = Some(f64::NEG_INFINITY)),
        ),
        ("ceiling positive", Box::new(|s| s.max_true_peak_dbtp = 1.0)),
        ("ceiling nan", Box::new(|s| s.max_true_peak_dbtp = f64::NAN)),
        ("no stems", Box::new(|s| s.stems.clear())),
        (
            "too many stems",
            Box::new(|s| {
                s.stems = (0..=MAX_STEMS)
                    .map(|i| tone_stem(&format!("s{i}"), 440.0, 0.0))
                    .collect();
            }),
        ),
        (
            "name traversal",
            Box::new(|s| s.name = "../evil".to_string()),
        ),
        ("name dotdot", Box::new(|s| s.name = "..".to_string())),
        (
            "name absolute",
            Box::new(|s| s.name = "/etc/passwd".to_string()),
        ),
        (
            "name windows abs",
            Box::new(|s| s.name = "C:\\evil".to_string()),
        ),
        ("name separator", Box::new(|s| s.name = "a/b".to_string())),
        ("name empty", Box::new(|s| s.name.clear())),
        (
            "name control",
            Box::new(|s| s.name = "bad\u{0}name".to_string()),
        ),
        ("name unicode", Box::new(|s| s.name = "naïve".to_string())),
        ("name device", Box::new(|s| s.name = "NUL".to_string())),
        ("name too long", Box::new(|s| s.name = "x".repeat(65))),
        (
            "stem traversal",
            Box::new(|s| s.stems[0].name = "../../x".to_string()),
        ),
        (
            "stem hidden",
            Box::new(|s| s.stems[0].name = ".x".to_string()),
        ),
        (
            "stem device",
            Box::new(|s| s.stems[0].name = "com1.wav".to_string()),
        ),
        (
            "stem duplicate",
            Box::new(|s| s.stems[1].name = "THEME".to_string()),
        ),
        ("stem gain nan", Box::new(|s| s.stems[0].gain_db = f64::NAN)),
        ("stem gain huge", Box::new(|s| s.stems[0].gain_db = 40.0)),
        ("stem pan", Box::new(|s| s.stems[0].pan = 1.5)),
        (
            "tone above nyquist",
            Box::new(|s| {
                s.stems[1].source = StemSource::Tone {
                    freq_hz: 23_000.0,
                    amplitude: 0.5,
                };
            }),
        ),
        (
            "tone nan",
            Box::new(|s| {
                s.stems[1].source = StemSource::Tone {
                    freq_hz: f64::NAN,
                    amplitude: 0.5,
                };
            }),
        ),
        (
            "tone zero amplitude",
            Box::new(|s| {
                s.stems[1].source = StemSource::Tone {
                    freq_hz: 440.0,
                    amplitude: 0.0,
                };
            }),
        ),
        (
            "noise amplitude inf",
            Box::new(|s| {
                s.stems[2].source = StemSource::Noise {
                    seed: 1,
                    amplitude: f64::INFINITY,
                };
            }),
        ),
        (
            "midi tpb",
            Box::new(|s| {
                if let StemSource::Midi { ticks_per_beat, .. } = &mut s.stems[0].source {
                    *ticks_per_beat = 0;
                }
            }),
        ),
        (
            "midi no notes",
            Box::new(|s| {
                if let StemSource::Midi { notes, .. } = &mut s.stems[0].source {
                    notes.clear();
                }
            }),
        ),
        (
            "midi velocity",
            Box::new(|s| {
                if let StemSource::Midi { notes, .. } = &mut s.stems[0].source {
                    notes[0].velocity = 0;
                }
            }),
        ),
        (
            "midi pitch",
            Box::new(|s| {
                if let StemSource::Midi { notes, .. } = &mut s.stems[0].source {
                    notes[0].pitch = 200;
                }
            }),
        ),
        (
            "midi overflow",
            Box::new(|s| {
                if let StemSource::Midi { notes, .. } = &mut s.stems[0].source {
                    notes[0].start_tick = u64::MAX - 1;
                    notes[0].duration_ticks = u64::MAX - 1;
                }
            }),
        ),
        (
            "midi after end",
            Box::new(|s| {
                if let StemSource::Midi { notes, .. } = &mut s.stems[0].source {
                    notes[0].start_tick = 480 * 10;
                }
            }),
        ),
        (
            "cue pos nan",
            Box::new(|s| s.stems[0].cue.world_pos = [f32::NAN, 0.0, 0.0]),
        ),
        (
            "cue pos far",
            Box::new(|s| s.stems[0].cue.world_pos = [0.0, 1e9, 0.0]),
        ),
        (
            "cue gain inf",
            Box::new(|s| s.stems[0].cue.base_gain = f32::INFINITY),
        ),
        (
            "cue gain negative",
            Box::new(|s| s.stems[0].cue.base_gain = -0.5),
        ),
        (
            "cue tick late",
            Box::new(|s| s.stems[0].cue.trigger_tick = 10_000),
        ),
        (
            "listener nan",
            Box::new(|s| s.listener_pos = [0.0, f32::NAN, 0.0]),
        ),
        (
            "listener right zero",
            Box::new(|s| s.listener_right = [0.0; 3]),
        ),
    ];
    for (why, mutate) in &cases {
        let mut spec = base.clone();
        mutate(&mut spec);
        assert!(spec.validate().is_err(), "{why}: validate accepted");
        assert_rejected(&spec, why);
    }
    assert!(base.validate().is_ok());
}

#[test]
fn silent_stem_fails_closed_without_side_effects() {
    let mut spec = AudioGameBridgeSpec::demo("silent");
    spec.stems[1].source = StemSource::Tone {
        freq_hz: 440.0,
        amplitude: 1e-6,
    };
    spec.stems[1].gain_db = -40.0;
    let dir = scratch_dir("silent");
    let mut db = AssetDb::new();
    let err = run_audio_game_bridge(&spec, &dir, &mut db).expect_err("silent stem");
    assert_eq!(
        err,
        AudioGameBridgeError::Silent("stem 'pickup'".to_string())
    );
    assert_eq!(db.asset_count(), 0);
    assert_eq!(std::fs::read_dir(&dir).expect("dir").count(), 0);
}

#[test]
fn edge_of_range_specs_are_accepted() {
    let mut spec = AudioGameBridgeSpec::demo("edges");
    spec.sample_rate = 22_050;
    spec.duration_secs = 0.5;
    spec.bpm = 300.0;
    spec.target_lufs = Some(-36.0);
    spec.max_true_peak_dbtp = 0.0;
    spec.stems[0].cue.trigger_tick = 30; // exactly the bounce end at 60 Hz
    if let StemSource::Midi { notes, .. } = &mut spec.stems[0].source {
        // 0.5 s at 300 BPM and 480 PPQ is 1200 ticks.
        notes.retain(|n| n.start_tick < 1200);
    }
    let (r, _, _) = run(&spec, "edges");
    assert_eq!(r.frames, 11_025);
    assert!((r.master.loudness.integrated_lufs + 36.0).abs() <= LUFS_TOLERANCE_LU);
}

/// Every file under `dir` (recursive, not following symlinks).
fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).expect("read dir") {
            let p = e.expect("dir entry").path();
            let ft = std::fs::symlink_metadata(&p).expect("stat").file_type();
            if ft.is_dir() {
                stack.push(p);
            } else {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

#[cfg(unix)]
#[test]
fn symlinked_output_dirs_and_files_are_rejected_without_escaping() {
    use std::os::unix::fs::symlink;

    let spec = AudioGameBridgeSpec::demo("linked");
    let outside = scratch_dir("symlink-outside");
    let expect_io = |err: AudioGameBridgeError, why: &str| {
        assert!(
            matches!(err, AudioGameBridgeError::Io(ref m) if m.contains("symlink")),
            "{why}: unexpected error {err:?}"
        );
    };

    // 1. `out_dir` itself is a symlink.
    let base = scratch_dir("symlink-outdir");
    let link = base.join("out");
    symlink(&outside, &link).expect("symlink out_dir");
    let mut db = AssetDb::new();
    let err = run_audio_game_bridge(&spec, &link, &mut db).expect_err("symlinked out_dir");
    expect_io(err, "out_dir");
    assert_eq!(db.asset_count(), 0);

    // 2. `<out_dir>/<name>` is a symlink.
    let out = scratch_dir("symlink-root");
    symlink(&outside, bridge_dir(&out, "linked")).expect("symlink root");
    let err = run_audio_game_bridge(&spec, &out, &mut db).expect_err("symlinked root");
    expect_io(err, "root");
    assert_eq!(db.asset_count(), 0);

    // 3. `<out_dir>/<name>/stems` is a symlink.
    let out = scratch_dir("symlink-stems");
    std::fs::create_dir(bridge_dir(&out, "linked")).expect("root");
    symlink(&outside, bridge_dir(&out, "linked").join("stems")).expect("symlink stems");
    let err = run_audio_game_bridge(&spec, &out, &mut db).expect_err("symlinked stems");
    expect_io(err, "stems");
    assert_eq!(db.asset_count(), 0);

    // 4. A target file (a stem WAV, written after master.wav) is a symlink.
    let out = scratch_dir("symlink-file");
    let root = bridge_dir(&out, "linked");
    std::fs::create_dir_all(root.join("stems")).expect("stems dir");
    let victim = outside.join("victim.wav");
    std::fs::write(&victim, b"keep me").expect("victim");
    let stem_path = root
        .join("stems")
        .join(format!("{}.wav", spec.stems[0].name));
    symlink(&victim, &stem_path).expect("symlink stem file");
    let err = run_audio_game_bridge(&spec, &out, &mut db).expect_err("symlinked file");
    expect_io(err, "file");
    assert_eq!(db.asset_count(), 0);
    assert_eq!(std::fs::read(&victim).expect("victim"), b"keep me");
    // Rejected before any write: only the planted symlink is in the tree.
    assert_eq!(files_under(&out), vec![stem_path]);

    // Nothing ever escaped into the symlink target.
    assert_eq!(files_under(&outside), vec![victim]);
}

#[test]
fn directory_at_file_target_is_rejected_before_writing() {
    let spec = AudioGameBridgeSpec::demo("dirfile");
    let out = scratch_dir("dir-at-file");
    let root = bridge_dir(&out, "dirfile");
    std::fs::create_dir_all(root.join("cue_sheet.json")).expect("dir at file path");
    let mut db = AssetDb::new();
    let err = run_audio_game_bridge(&spec, &out, &mut db).expect_err("dir at file target");
    assert!(
        matches!(err, AudioGameBridgeError::Io(ref m) if m.contains("not a regular file")),
        "unexpected error {err:?}"
    );
    assert_eq!(db.asset_count(), 0);
    assert!(files_under(&out).is_empty(), "nothing written");
    assert!(!root.join("master.wav").exists());
}

#[test]
fn reverse_dependency_in_db_fails_closed_without_partial_upserts() {
    let spec = AudioGameBridgeSpec::demo("cyclic");
    let prefix = bridge_uri_prefix("cyclic");
    let mut db = AssetDb::new();
    let master_uri = format!("{prefix}/master.wav");
    let cue_uri = format!("{prefix}/cue_sheet.json");
    let master = db.upsert(
        master_uri.clone(),
        AssetKind::Audio,
        b"old master".to_vec(),
        Default::default(),
    );
    let cue = db.upsert(
        cue_uri.clone(),
        AssetKind::Generic,
        b"old cue".to_vec(),
        Default::default(),
    );
    // Existing master -> cue edge conflicts with the bridge's cue -> master edge.
    db.add_dependency(master, cue).expect("seed reverse edge");
    let snapshot = |db: &AssetDb| {
        let mut v: Vec<_> = db
            .records()
            .map(|r| {
                (
                    r.uri.clone(),
                    r.version,
                    r.payload.to_vec(),
                    r.metadata.clone(),
                )
            })
            .collect();
        v.sort();
        v
    };
    let before = snapshot(&db);

    let out = scratch_dir("cyclic");
    let err = run_audio_game_bridge(&spec, &out, &mut db).expect_err("cycle");
    assert!(
        matches!(err, AudioGameBridgeError::AssetDb(ref m) if m.contains("cycle")),
        "unexpected error {err:?}"
    );
    assert_eq!(snapshot(&db), before, "db mutated on failure");
    assert_eq!(db.asset_count(), 2);
    assert_eq!(db.dependencies(master), vec![cue]);
    assert!(db.dependencies(cue).is_empty());
    for s in &spec.stems {
        assert!(
            db.get_by_uri(&format!("{prefix}/stems/{}.wav", s.name))
                .is_none()
        );
    }
    assert!(files_under(&out).is_empty(), "nothing written");

    // A transitive reverse path (stem -> ... -> master) is caught too.
    let mut db = AssetDb::new();
    let stem_uri = format!("{prefix}/stems/{}.wav", spec.stems[0].name);
    let stem = db.upsert(
        stem_uri,
        AssetKind::Audio,
        b"s".to_vec(),
        Default::default(),
    );
    let mid = db.upsert(
        "other://mid",
        AssetKind::Generic,
        b"m".to_vec(),
        Default::default(),
    );
    let master = db.upsert(
        master_uri,
        AssetKind::Audio,
        b"m".to_vec(),
        Default::default(),
    );
    db.add_dependency(stem, mid).expect("stem -> mid");
    db.add_dependency(mid, master).expect("mid -> master");
    let before = snapshot(&db);
    let err = run_audio_game_bridge(&spec, &out, &mut db).expect_err("transitive cycle");
    assert!(matches!(err, AudioGameBridgeError::AssetDb(_)), "{err:?}");
    assert_eq!(snapshot(&db), before, "db mutated on transitive cycle");
    assert!(files_under(&out).is_empty(), "nothing written");
}
