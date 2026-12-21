//! IW8-H: DAW + Audio-DSP <-> NLE / MediaIO / AssetDb Multi-Stem Mixdown Bridge tests.

#[path = "../src/daw_mixdown_bridge.rs"]
mod daw_mixdown_bridge;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use asset_db::{AssetDb, AssetKind, sha256_hex};
use daw_mixdown_bridge::{
    CROSS_METER_TOLERANCE, CompressorSpec, DawMixdownError, DawMixdownReport, DawMixdownSpec,
    EqBandKind, EqBandSpec, LUFS_TOLERANCE_LU, MANIFEST_SCHEMA, MAX_NAME_LEN, MAX_STEMS,
    MasterLimiterSpec, MidiNoteSpec, REPORT_SCHEMA, StemSource, StemSpec, TRUE_PEAK_TOLERANCE_DB,
    URI_PREFIX, bridge_uri_prefix, master_artifact_files, run_daw_mixdown_bridge,
    validate_safe_name,
};
use foundation::json::parse_json;
use mediaio::audio::AudioSampleFormat;
use mediaio::limits::DecodeLimits;
use mediaio::wav::decode_wav;
use nle::TimecodeRate;

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "forge-iw8h-{tag}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

fn read(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

fn tree(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d).expect("read_dir") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                stack.push(path);
            } else {
                let rel = path
                    .strip_prefix(dir)
                    .unwrap()
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/");
                out.push((rel, read(&path)));
            }
        }
    }
    out.sort();
    out
}

fn db_snapshot(db: &AssetDb) -> Vec<(String, u64, String)> {
    let mut rows: Vec<(String, u64, String)> = db
        .records()
        .map(|r| (r.uri.clone(), r.version, sha256_hex(&r.payload)))
        .collect();
    rows.sort();
    rows
}

fn run_demo(tag: &str) -> (PathBuf, AssetDb, DawMixdownReport) {
    let dir = scratch(tag);
    let mut db = AssetDb::new();
    let report = run_daw_mixdown_bridge(&DawMixdownSpec::demo("studio_mix"), &dir, &mut db)
        .expect("demo mixdown succeeds");
    (dir, db, report)
}

// ----------------------------------------------------------------- happy path

#[test]
fn demo_mixdown_writes_and_registers_all_artifacts_with_dag() {
    let (dir, db, report) = run_demo("happy");
    assert_eq!(report.name, "studio_mix");
    assert_eq!(report.out_dir, dir.join("studio_mix"));
    assert_eq!(report.sample_rate, 48_000);
    assert_eq!(report.fps, 25);
    assert_eq!(report.timecode_rate, TimecodeRate::Fps25);
    assert_eq!(report.program_frames, 100);
    assert_eq!(report.program_duration_tc, "00:00:04:00");
    assert!((report.program_duration_secs - 4.0).abs() < 1e-9);
    assert_eq!(report.total_audio_frames, 4 * 48_000);
    assert_eq!(report.nle_audio_tracks, 3);
    assert_eq!(report.nle_clip_count, 3);
    assert_eq!(report.stems.len(), 3);

    // 3 stem WAVs + master WAV + delivery report JSON + manifest JSON = 6 artifacts.
    assert_eq!(report.artifacts.len(), 6);
    let [master_file, report_file, manifest_file] = master_artifact_files("studio_mix");

    for a in &report.artifacts {
        assert_eq!(a.uri, format!("{URI_PREFIX}/studio_mix/{}", a.file));
        assert_eq!(a.path, dir.join("studio_mix").join(&a.file));
        let disk_bytes = read(&a.path);
        assert_eq!(disk_bytes.len(), a.byte_len);
        assert_eq!(sha256_hex(&disk_bytes), a.sha256, "disk sha256 for {}", a.role);

        let rec = db.get_by_uri(&a.uri).expect("registered in AssetDb");
        assert_eq!(rec.id, a.asset_id);
        assert_eq!(rec.kind, a.kind);
        assert_eq!(rec.payload.as_slice(), disk_bytes.as_slice());
        assert_eq!(rec.metadata.get("role"), Some(&a.role));
        assert_eq!(rec.metadata.get("sha256"), Some(&a.sha256));
        assert_eq!(rec.metadata.get("source").map(String::as_str), Some("daw_mixdown"));
    }

    assert_eq!(report.artifact("stem:bass").unwrap().kind, AssetKind::Audio);
    assert_eq!(report.artifact("stem:lead").unwrap().kind, AssetKind::Audio);
    assert_eq!(report.artifact("stem:pad").unwrap().kind, AssetKind::Audio);
    assert_eq!(report.artifact("master_wav").unwrap().kind, AssetKind::Audio);
    assert_eq!(report.artifact("master_wav").unwrap().file, master_file);
    assert_eq!(report.artifact("delivery_report").unwrap().kind, AssetKind::Generic);
    assert_eq!(report.artifact("delivery_report").unwrap().file, report_file);
    assert_eq!(report.artifact("manifest").unwrap().kind, AssetKind::Generic);
    assert_eq!(report.artifact("manifest").unwrap().file, manifest_file);

    // No staging leftovers in scratch dir.
    let actual_files: BTreeSet<String> = tree(&dir).into_iter().map(|(p, _)| p).collect();
    let expected_files: BTreeSet<String> = [
        "studio_mix/stem_bass.wav",
        "studio_mix/stem_lead.wav",
        "studio_mix/stem_pad.wav",
        &format!("studio_mix/{master_file}"),
        &format!("studio_mix/{report_file}"),
        &format!("studio_mix/{manifest_file}"),
    ]
    .into_iter()
    .map(String::from)
    .collect();
    assert_eq!(actual_files, expected_files);

    // Dependency DAG in AssetDb.
    let id = |role: &str| report.artifact(role).unwrap().asset_id;
    let stem_ids: BTreeSet<_> = [id("stem:bass"), id("stem:lead"), id("stem:pad")]
        .into_iter()
        .collect();
    for &sid in &stem_ids {
        assert!(db.dependencies(sid).is_empty(), "stems are root artifacts");
    }
    let master_deps: BTreeSet<_> = db.dependencies(id("master_wav")).into_iter().collect();
    assert_eq!(master_deps, stem_ids);

    let mut expected_report_deps = stem_ids.clone();
    expected_report_deps.insert(id("master_wav"));
    let report_deps: BTreeSet<_> = db.dependencies(id("delivery_report")).into_iter().collect();
    assert_eq!(report_deps, expected_report_deps);

    let mut expected_manifest_deps = expected_report_deps;
    expected_manifest_deps.insert(id("delivery_report"));
    let manifest_deps: BTreeSet<_> = db.dependencies(id("manifest")).into_iter().collect();
    assert_eq!(manifest_deps, expected_manifest_deps);

    // Parse both emitted JSON files and check schemas + SHA-256 hashes.
    let parsed_report = parse_json(&report.report_json).expect("delivery report is valid JSON");
    assert_eq!(
        parsed_report.get("schema").and_then(|v| v.as_str()),
        Some(REPORT_SCHEMA)
    );
    assert_eq!(
        parsed_report.get("name").and_then(|v| v.as_str()),
        Some("studio_mix")
    );
    assert_eq!(
        parsed_report
            .get("stems")
            .and_then(|v| v.as_array())
            .map(|a| a.len()),
        Some(3)
    );
    assert_eq!(
        parsed_report
            .get("master")
            .and_then(|m| m.get("sha256"))
            .and_then(|v| v.as_str()),
        Some(report.artifact("master_wav").unwrap().sha256.as_str())
    );

    let parsed_manifest = parse_json(&report.manifest_json).expect("manifest is valid JSON");
    assert_eq!(
        parsed_manifest.get("schema").and_then(|v| v.as_str()),
        Some(MANIFEST_SCHEMA)
    );
    assert_eq!(
        parsed_manifest.get("uri_prefix").and_then(|v| v.as_str()),
        Some(bridge_uri_prefix("studio_mix").as_str())
    );
    let manifest_artifacts = parsed_manifest
        .get("artifacts")
        .and_then(|v| v.as_array())
        .expect("manifest artifacts array");
    // Manifest records the 5 preceding artifacts (3 stems + master + delivery_report).
    assert_eq!(manifest_artifacts.len(), 5);
    for item in manifest_artifacts {
        let role = item.get("role").and_then(|v| v.as_str()).unwrap();
        let sha = item.get("sha256").and_then(|v| v.as_str()).unwrap();
        assert_eq!(sha, report.artifact(role).unwrap().sha256);
    }

    let _ = std::fs::remove_dir_all(&dir);
}

// ------------------------------------------------------ deterministic repeat

#[test]
fn mixdown_is_bit_for_bit_deterministic_across_runs_and_idempotent_overwrite() {
    let dir_a = scratch("det-a");
    let dir_b = scratch("det-b");
    let spec = DawMixdownSpec::demo("det_mix");

    let mut db_a = AssetDb::new();
    let mut db_b = AssetDb::new();
    let rep_a = run_daw_mixdown_bridge(&spec, &dir_a, &mut db_a).expect("run A");
    let rep_b = run_daw_mixdown_bridge(&spec, &dir_b, &mut db_b).expect("run B");

    assert_eq!(rep_a.report_json, rep_b.report_json);
    assert_eq!(rep_a.manifest_json, rep_b.manifest_json);
    assert_eq!(rep_a.master_loudness, rep_b.master_loudness);
    assert_eq!(tree(&dir_a), tree(&dir_b));
    assert_eq!(db_snapshot(&db_a), db_snapshot(&db_b));

    // Re-running into the same directory and AssetDb replaces atomically with no drift.
    let rep_a2 = run_daw_mixdown_bridge(&spec, &dir_a, &mut db_a).expect("re-run A");
    assert_eq!(rep_a.manifest_json, rep_a2.manifest_json);
    assert_eq!(tree(&dir_a), tree(&dir_b));
    assert_eq!(db_snapshot(&db_a), db_snapshot(&db_b));

    let _ = std::fs::remove_dir_all(&dir_a);
    let _ = std::fs::remove_dir_all(&dir_b);
}

// ------------------------------------------------ loudness, peak & duration

#[test]
fn loudness_true_peak_and_cross_meter_invariants_hold() {
    let (dir, _db, report) = run_demo("loudness");
    let spec = DawMixdownSpec::demo("studio_mix");
    let l = report.master_loudness;

    assert!(l.integrated_lufs.is_finite());
    assert!(l.true_peak_dbtp.is_finite());
    assert!(l.sample_peak_dbfs.is_finite());
    assert!(l.rms_dbfs.is_finite());
    assert_eq!(l.clipped_samples, 0);
    assert!(
        l.true_peak_dbtp <= spec.max_true_peak_dbtp + TRUE_PEAK_TOLERANCE_DB,
        "true peak {} exceeded ceiling {}",
        l.true_peak_dbtp,
        spec.max_true_peak_dbtp
    );
    assert!(
        l.daw_true_peak_dbtp <= spec.max_true_peak_dbtp + TRUE_PEAK_TOLERANCE_DB,
        "daw true peak {} exceeded ceiling {}",
        l.daw_true_peak_dbtp,
        spec.max_true_peak_dbtp
    );
    if !l.peak_limited {
        assert!(
            (l.integrated_lufs - spec.target_lufs).abs() <= LUFS_TOLERANCE_LU,
            "integrated {} missed target {}",
            l.integrated_lufs,
            spec.target_lufs
        );
    }
    assert!(
        (l.integrated_lufs - l.daw_integrated_lufs).abs() <= CROSS_METER_TOLERANCE,
        "nle ({}) vs daw ({}) LUFS disagreed",
        l.integrated_lufs,
        l.daw_integrated_lufs
    );
    assert!(
        (l.true_peak_dbtp - l.daw_true_peak_dbtp).abs() <= CROSS_METER_TOLERANCE,
        "nle ({}) vs daw ({}) dBTP disagreed",
        l.true_peak_dbtp,
        l.daw_true_peak_dbtp
    );

    // Every emitted WAV decodes cleanly with exact frame counts.
    let master_bytes = read(&report.artifact("master_wav").unwrap().path);
    assert_eq!(&master_bytes[0..4], b"RIFF");
    assert_eq!(&master_bytes[8..12], b"WAVE");
    let decoded_master =
        decode_wav(&master_bytes, &DecodeLimits::standard_4k()).expect("decode master WAV");
    assert_eq!(decoded_master.sample_rate, 48_000);
    assert_eq!(decoded_master.channels, 2);
    assert_eq!(decoded_master.format, AudioSampleFormat::I16);
    assert_eq!(decoded_master.data.len(), 4 * 48_000 * 4);

    let pad = report.stems.iter().find(|s| s.name == "pad").unwrap();
    assert_eq!(pad.start_frame, 10);
    assert_eq!(pad.duration_frames, 80);
    assert_eq!(pad.start_tc, "00:00:00:10");
    assert_eq!(pad.end_tc, "00:00:03:15");
    let pad_bytes = read(&report.artifact("stem:pad").unwrap().path);
    let decoded_pad = decode_wav(&pad_bytes, &DecodeLimits::standard_4k()).expect("decode pad WAV");
    assert_eq!(decoded_pad.data.len() as u64, pad.sample_frames * 4);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn peak_limited_mix_respects_ceiling_with_and_without_master_limiter() {
    for with_limiter in [false, true] {
        let dir = scratch(if with_limiter { "plim-on" } else { "plim-off" });
        let mut db = AssetDb::new();
        let mut spec = DawMixdownSpec::demo("ceiling_test");
        spec.target_lufs = -8.0;
        spec.max_true_peak_dbtp = -6.0;
        spec.master_limiter = with_limiter.then_some(MasterLimiterSpec {
            ceiling_db: -6.0,
            release_ms: 40.0,
            lookahead_samples: 32,
        });

        let report = run_daw_mixdown_bridge(&spec, &dir, &mut db).expect("peak-limited run");
        let l = report.master_loudness;
        assert!(l.peak_limited, "expected peak_limited=true (limiter={with_limiter})");
        assert_eq!(l.clipped_samples, 0);
        assert!(
            l.true_peak_dbtp <= -6.0 + TRUE_PEAK_TOLERANCE_DB,
            "true_peak {} exceeded -6.0 ceiling",
            l.true_peak_dbtp
        );
        if with_limiter {
            assert!(
                l.limiter_max_gr_db > 0.0,
                "master limiter should engage on -8 LUFS / -6 dBTP target"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn nle_timeline_alignment_preserves_exact_silent_head_and_tail_with_lookahead_limiter() {
    let dir = scratch("align");
    let mut db = AssetDb::new();
    let spec = DawMixdownSpec {
        name: "offset_align".to_string(),
        sample_rate: 48_000,
        fps: 25,
        program_frames: 100, // 4 s
        bpm: 120.0,
        aux_delay_ms: 0.0,
        aux_feedback: 0.0,
        target_lufs: -18.0,
        max_true_peak_dbtp: -1.0,
        master_limiter: Some(MasterLimiterSpec {
            ceiling_db: -1.0,
            release_ms: 30.0,
            lookahead_samples: 128,
        }),
        stems: vec![StemSpec {
            name: "mid_burst".to_string(),
            source: StemSource::Tone {
                freq_hz: 440.0,
                harmonic_mix: 0.0,
                amplitude: 0.4,
            },
            start_frame: 25,    // 1.0 s
            duration_frames: 50, // 2.0 s (ends at 3.0 s)
            pan: 0.0,
            gain_db: 0.0,
            fade_in_frames: 2,
            fade_out_frames: 2,
            eq_bands: Vec::new(),
            compressor: None,
            aux_send_gain: 0.0,
            mute: false,
        }],
    };

    let report = run_daw_mixdown_bridge(&spec, &dir, &mut db).expect("offset stem run");
    let spf = 48_000 / 25;
    let master_bytes = read(&report.artifact("master_wav").unwrap().path);
    let decoded = decode_wav(&master_bytes, &DecodeLimits::standard_4k()).expect("decode WAV");
    let frames: Vec<[i16; 2]> = decoded
        .data
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&[a, b, c, d]| [i16::from_le_bytes([a, b]), i16::from_le_bytes([c, d])])
        .collect();
    assert_eq!(frames.len(), 100 * spf);

    // Exact silence before start_frame (25) and after end_frame (75).
    assert!(
        frames[..25 * spf].iter().all(|&f| f == [0, 0]),
        "head before stem start must be silent"
    );
    assert!(
        frames[75 * spf..].iter().all(|&f| f == [0, 0]),
        "tail after stem end must be silent"
    );
    // Audible signal inside the active window.
    let active_peak = frames[28 * spf..72 * spf]
        .iter()
        .flat_map(|f| f.iter())
        .map(|s| s.unsigned_abs())
        .max()
        .unwrap_or(0);
    assert!(active_peak > 1_000, "active window must contain audible signal");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn supports_96khz_24fps_and_muted_stems_alongside_active_stem() {
    let dir = scratch("96k-mute");
    let mut db = AssetDb::new();
    let mut spec = DawMixdownSpec::demo("hi_res");
    spec.sample_rate = 96_000;
    spec.fps = 24;
    spec.program_frames = 48; // 2.0 s @ 24 fps
    spec.stems.truncate(2);
    spec.stems[0].start_frame = 0;
    spec.stems[0].duration_frames = 48;
    spec.stems[1].start_frame = 0;
    spec.stems[1].duration_frames = 48;
    spec.stems[1].mute = true;

    let report = run_daw_mixdown_bridge(&spec, &dir, &mut db).expect("96kHz 24fps run");
    assert_eq!(report.sample_rate, 96_000);
    assert_eq!(report.fps, 24);
    assert_eq!(report.timecode_rate, TimecodeRate::Fps24);
    assert_eq!(report.program_duration_tc, "00:00:02:00");
    assert_eq!(report.total_audio_frames, 2 * 96_000);
    assert!(report.stems[0].integrated_lufs.is_some());
    assert!(report.stems[1].mute);
    assert!(report.stems[1].integrated_lufs.is_none());
    assert!(report.stems[1].true_peak_dbtp.is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn eq_notch_filter_attenuates_target_frequency_on_stem() {
    let dir_flat = scratch("eq-flat");
    let dir_notch = scratch("eq-notch");
    let mut db_flat = AssetDb::new();
    let mut db_notch = AssetDb::new();

    let mut flat_spec = DawMixdownSpec {
        name: "eq_probe".to_string(),
        sample_rate: 48_000,
        fps: 25,
        program_frames: 50,
        bpm: 120.0,
        aux_delay_ms: 0.0,
        aux_feedback: 0.0,
        target_lufs: -18.0,
        max_true_peak_dbtp: -1.0,
        master_limiter: None,
        stems: vec![
            StemSpec {
                name: "probe".to_string(),
                source: StemSource::Tone {
                    freq_hz: 1_000.0,
                    harmonic_mix: 0.0,
                    amplitude: 0.4,
                },
                start_frame: 0,
                duration_frames: 50,
                pan: 0.0,
                gain_db: 0.0,
                fade_in_frames: 1,
                fade_out_frames: 1,
                eq_bands: Vec::new(),
                compressor: None,
                aux_send_gain: 0.0,
                mute: false,
            },
            StemSpec {
                name: "bed".to_string(),
                source: StemSource::Tone {
                    freq_hz: 220.0,
                    harmonic_mix: 0.0,
                    amplitude: 0.25,
                },
                start_frame: 0,
                duration_frames: 50,
                pan: 0.0,
                gain_db: 0.0,
                fade_in_frames: 1,
                fade_out_frames: 1,
                eq_bands: Vec::new(),
                compressor: None,
                aux_send_gain: 0.0,
                mute: false,
            },
        ],
    };
    let rep_flat = run_daw_mixdown_bridge(&flat_spec, &dir_flat, &mut db_flat).expect("flat run");

    flat_spec.stems[0].eq_bands.push(EqBandSpec {
        kind: EqBandKind::Notch,
        freq_hz: 1_000.0,
        q: 2.0,
    });
    let rep_notch =
        run_daw_mixdown_bridge(&flat_spec, &dir_notch, &mut db_notch).expect("notch run");

    let flat_lufs = rep_flat.stems[0]
        .integrated_lufs
        .expect("flat probe stem has measurable loudness");
    let notch_peak = rep_notch.stems[0].true_peak_dbtp;
    let flat_peak = rep_flat.stems[0]
        .true_peak_dbtp
        .expect("flat probe stem has peak");
    assert!(
        rep_notch.stems[0].integrated_lufs.is_none_or(|l| l < flat_lufs - 15.0),
        "1 kHz notch should attenuate 1 kHz sine by >15 LU (flat={flat_lufs}, notch={:?})",
        rep_notch.stems[0].integrated_lufs
    );
    assert!(
        notch_peak.is_none_or(|p| p < flat_peak - 10.0),
        "1 kHz notch should lower stem peak (flat={flat_peak}, notch={notch_peak:?})"
    );

    let _ = std::fs::remove_dir_all(&dir_flat);
    let _ = std::fs::remove_dir_all(&dir_notch);
}

// --------------------------------------------------- fail-closed validation

#[test]
fn rejects_invalid_names_and_path_traversal() {
    let bad_names = [
        "",
        "-leading_dash",
        "../escape",
        "dir/sub",
        "dir\\sub",
        "has space",
        "bad.dot",
        "CON",
        "nul",
        "com1",
        "LPT9",
    ];
    for name in bad_names {
        assert!(
            matches!(
                validate_safe_name("name", name),
                Err(DawMixdownError::InvalidSpec(_))
            ),
            "expected invalid name rejection for {name:?}"
        );
    }
    let too_long = "a".repeat(MAX_NAME_LEN + 1);
    assert!(matches!(
        validate_safe_name("name", &too_long),
        Err(DawMixdownError::InvalidSpec(_))
    ));

    // Traversal in out_dir leaves db untouched.
    let dir = scratch("traversal");
    let mut db = AssetDb::new();
    let sentinel = db.upsert("audio://sentinel".to_string(), AssetKind::Generic, b"ok".to_vec(), Default::default());
    let before = db_snapshot(&db);
    let bad_out = dir.join("nested").join("..").join("escape");
    let err = run_daw_mixdown_bridge(&DawMixdownSpec::demo("ok_name"), &bad_out, &mut db)
        .expect_err("path traversal out_dir must fail");
    assert!(matches!(err, DawMixdownError::InvalidSpec(_)));
    assert_eq!(db_snapshot(&db), before);
    assert!(db.get(sentinel).is_some());

    // Control characters in out_dir.
    let ctrl_out = dir.join("bad\ndir");
    let err = run_daw_mixdown_bridge(&DawMixdownSpec::demo("ok_name"), &ctrl_out, &mut db)
        .expect_err("control char out_dir must fail");
    assert!(matches!(err, DawMixdownError::InvalidSpec(_)));
    assert_eq!(db_snapshot(&db), before);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rejects_nan_inf_out_of_range_and_silent_specs_without_mutating_db_or_disk() {
    let dir = scratch("invalid-specs");
    let mut db = AssetDb::new();
    db.upsert("audio://preexisting".to_string(), AssetKind::Audio, b"keep".to_vec(), Default::default());
    let before = db_snapshot(&db);

    let mut cases: Vec<(&str, DawMixdownSpec)> = Vec::new();

    // NaN / Inf in top-level numeric fields.
    for (label, f) in [("nan", f64::NAN), ("pos_inf", f64::INFINITY), ("neg_inf", f64::NEG_INFINITY)] {
        let mut s = DawMixdownSpec::demo("bad_bpm");
        s.bpm = f;
        cases.push((label, s));

        let mut s = DawMixdownSpec::demo("bad_lufs");
        s.target_lufs = f;
        cases.push((label, s));

        let mut s = DawMixdownSpec::demo("bad_tp");
        s.max_true_peak_dbtp = f;
        cases.push((label, s));

        let mut s = DawMixdownSpec::demo("bad_pan");
        s.stems[0].pan = f;
        cases.push((label, s));

        let mut s = DawMixdownSpec::demo("bad_gain");
        s.stems[0].gain_db = f;
        cases.push((label, s));

        let mut s = DawMixdownSpec::demo("bad_eq_freq");
        s.stems[0].eq_bands[0].freq_hz = f;
        cases.push((label, s));

        let mut s = DawMixdownSpec::demo("bad_comp_ratio");
        s.stems[0].compressor.as_mut().unwrap().ratio = f;
        cases.push((label, s));

        let mut s = DawMixdownSpec::demo("bad_lim_ceil");
        s.master_limiter.as_mut().unwrap().ceiling_db = f;
        cases.push((label, s));
    }

    // Unsupported sample rate, fps, empty stems, too many stems, duplicate stem names, bounds.
    {
        let mut s = DawMixdownSpec::demo("bad_sr");
        s.sample_rate = 44_100;
        cases.push(("unsupported_sr", s));
    }
    {
        let mut s = DawMixdownSpec::demo("bad_fps");
        s.fps = 29;
        cases.push(("unsupported_fps", s));
    }
    {
        let mut s = DawMixdownSpec::demo("empty_stems");
        s.stems.clear();
        cases.push(("empty_stems", s));
    }
    {
        let mut s = DawMixdownSpec::demo("too_many_stems");
        let base = s.stems[0].clone();
        s.stems = (0..=MAX_STEMS)
            .map(|i| {
                let mut st = base.clone();
                st.name = format!("stem_{i}");
                st
            })
            .collect();
        cases.push(("too_many_stems", s));
    }
    {
        let mut s = DawMixdownSpec::demo("dup_stem");
        s.stems[1].name = s.stems[0].name.clone();
        cases.push(("dup_stem", s));
    }
    {
        let mut s = DawMixdownSpec::demo("past_end");
        s.stems[2].start_frame = 50;
        s.stems[2].duration_frames = 60;
        cases.push(("past_program_end", s));
    }
    {
        let mut s = DawMixdownSpec::demo("bad_fades");
        s.stems[0].fade_in_frames = 60;
        s.stems[0].fade_out_frames = 50;
        cases.push(("fades_exceed_duration", s));
    }
    {
        let mut s = DawMixdownSpec::demo("bad_nyquist");
        s.stems[0].source = StemSource::Tone {
            freq_hz: 23_900.0,
            harmonic_mix: 0.0,
            amplitude: 0.3,
        };
        cases.push(("tone_above_nyquist_cap", s));
    }
    {
        let mut s = DawMixdownSpec::demo("bad_midi");
        s.stems[1].source = StemSource::MidiPattern {
            ticks_per_beat: 480,
            notes: vec![MidiNoteSpec {
                pitch: 128,
                velocity: 100,
                start_tick: 0,
                duration_ticks: 100,
            }],
        };
        cases.push(("midi_pitch_128", s));
    }
    {
        let mut s = DawMixdownSpec::demo("bad_eq_gain");
        s.stems[0].eq_bands.push(EqBandSpec {
            kind: EqBandKind::Peaking { gain_db: 30.0 },
            freq_hz: 1_000.0,
            q: 1.0,
        });
        cases.push(("eq_gain_out_of_range", s));
    }
    {
        let mut s = DawMixdownSpec::demo("bad_comp");
        s.stems[0].compressor = Some(CompressorSpec {
            threshold_db: -18.0,
            ratio: 0.5,
            knee_db: 4.0,
            attack_ms: 5.0,
            release_ms: 50.0,
            makeup_db: 0.0,
        });
        cases.push(("compressor_ratio_lt_1", s));
    }

    for (label, spec) in cases {
        let err = run_daw_mixdown_bridge(&spec, &dir, &mut db)
            .expect_err(&format!("case {label} ({}) should fail", spec.name));
        assert!(
            matches!(err, DawMixdownError::InvalidSpec(_)),
            "case {label} returned unexpected error: {err:?}"
        );
    }

    // All stems muted -> Loudness error, zero writes, db unchanged.
    let mut all_muted = DawMixdownSpec::demo("all_muted");
    for stem in &mut all_muted.stems {
        stem.mute = true;
    }
    let err = run_daw_mixdown_bridge(&all_muted, &dir, &mut db)
        .expect_err("all-muted mix must fail closed");
    assert!(matches!(err, DawMixdownError::Loudness(_)));

    assert_eq!(db_snapshot(&db), before);
    assert!(tree(&dir).is_empty(), "failed runs must not leave files on disk");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn refuses_regular_file_as_job_dir_and_rolls_back_db() {
    let dir = scratch("file-collision");
    let mut db = AssetDb::new();
    db.upsert("audio://keep".to_string(), AssetKind::Audio, b"stay".to_vec(), Default::default());
    let before = db_snapshot(&db);

    let blocker = dir.join("blocked_mix");
    std::fs::write(&blocker, b"not a directory").expect("write blocker file");

    let err = run_daw_mixdown_bridge(&DawMixdownSpec::demo("blocked_mix"), &dir, &mut db)
        .expect_err("file in place of job dir must fail");
    assert!(matches!(err, DawMixdownError::Io { .. }));
    assert_eq!(db_snapshot(&db), before);
    assert_eq!(read(&blocker), b"not a directory");

    let _ = std::fs::remove_dir_all(&dir);
}

// --------------------------------------------------- Unix symlink rejection

#[cfg(unix)]
#[test]
fn rejects_symlinks_on_out_dir_job_dir_and_artifact_target_with_db_rollback() {
    use std::os::unix::fs::symlink;

    let dir = scratch("symlinks");
    let real_target = dir.join("real_target");
    std::fs::create_dir_all(&real_target).expect("real target dir");

    let mut db = AssetDb::new();
    db.upsert("audio://guard".to_string(), AssetKind::Generic, b"guard".to_vec(), Default::default());
    let before = db_snapshot(&db);

    // 1. out_dir itself is a symlink (including trailing "/." normalization check).
    let link_out = dir.join("link_out");
    symlink(&real_target, &link_out).expect("symlink out_dir");
    let err = run_daw_mixdown_bridge(&DawMixdownSpec::demo("sym_run"), &link_out, &mut db)
        .expect_err("symlinked out_dir must fail");
    assert!(matches!(err, DawMixdownError::Io { .. }));
    let err_dot =
        run_daw_mixdown_bridge(&DawMixdownSpec::demo("sym_run"), &link_out.join("."), &mut db)
            .expect_err("symlinked out_dir/. must fail");
    assert!(matches!(err_dot, DawMixdownError::Io { .. }));
    assert_eq!(db_snapshot(&db), before);
    assert!(tree(&real_target).is_empty());

    // 2. job_dir (<out_dir>/<name>) is a symlink.
    let safe_out = dir.join("safe_out");
    std::fs::create_dir_all(&safe_out).expect("safe_out");
    let link_job = safe_out.join("sym_job");
    symlink(&real_target, &link_job).expect("symlink job_dir");
    let err = run_daw_mixdown_bridge(&DawMixdownSpec::demo("sym_job"), &safe_out, &mut db)
        .expect_err("symlinked job_dir must fail");
    assert!(matches!(err, DawMixdownError::Io { .. }));
    assert_eq!(db_snapshot(&db), before);
    assert!(tree(&real_target).is_empty());

    // 3. An existing artifact path inside job_dir is a symlink to an external file.
    let existing_job = safe_out.join("sym_file_job");
    std::fs::create_dir_all(&existing_job).expect("existing_job");
    let victim = dir.join("victim.wav");
    std::fs::write(&victim, b"untouched").expect("write victim");
    let [master_file, _, _] = master_artifact_files("sym_file_job");
    symlink(&victim, existing_job.join(&master_file)).expect("symlink master wav");

    let err = run_daw_mixdown_bridge(&DawMixdownSpec::demo("sym_file_job"), &safe_out, &mut db)
        .expect_err("symlinked target artifact must fail");
    assert!(matches!(err, DawMixdownError::Io { .. }));
    assert_eq!(db_snapshot(&db), before);
    assert_eq!(read(&victim), b"untouched");

    let _ = std::fs::remove_dir_all(&dir);
}
