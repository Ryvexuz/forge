#[path = "../src/audio_spectral_bridge.rs"]
mod audio_spectral_bridge;

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use asset_db::{AssetDb, AssetKind, sha256_hex};
use audio_spectral_bridge::{
    AudioSpectralError, AudioSpectralSpec, CompliancePolicy, CompressorSpec, DIAGNOSTICS_SCHEMA,
    EqBandKind, EqBandSpec, LimiterSpec, MAX_DURATION_SECS, MAX_FFT_SIZE, MAX_SAMPLE_RATE,
    MAX_STFT_WINDOWS, MIN_FFT_SIZE, PLOT_HEIGHT, PLOT_WIDTH, SpectralBandId, ToneComponent,
    URI_PREFIX, WAV_TRUE_PEAK_TOLERANCE_DB, run_audio_spectral_bridge,
};

fn unique_temp_dir(label: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let dir = std::env::temp_dir().join(format!("forge_iw7g_{label}_{pid}_{id}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> Self {
        Self(unique_temp_dir(label))
    }
    fn path(&self) -> &PathBuf {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn happy_path_emits_verified_artifacts_and_asset_db_graph() {
    let tmp = TempDirGuard::new("happy");
    let mut db = AssetDb::new();
    let spec = AudioSpectralSpec::demo("master_demo");

    let report = run_audio_spectral_bridge(&spec, tmp.path(), &mut db).expect("bridge should pass");

    assert_eq!(report.name, "master_demo");
    assert_eq!(report.sample_rate, 48_000);
    assert_eq!(report.frames, 24_000);
    assert!((report.duration_secs - spec.duration_secs).abs() < 1e-12);
    assert!(report.limiter_trim_db.is_finite() && report.limiter_trim_db <= 0.0);
    assert!(report.compliance.passed, "violations: {:?}", report.compliance.violations);
    assert_eq!(report.wav_metrics.clipped_samples, 0);
    assert!(report.wav_metrics.true_peak_dbtp <= spec.limiter.ceiling_dbtp + WAV_TRUE_PEAK_TOLERANCE_DB);

    // Verify all 4 files exist on disk and match their reported hashes, paths, URIs, and lengths.
    for (info, expected_rel) in [
        (&report.wav, "mastered.wav"),
        (&report.bands_csv, "spectral_bands.csv"),
        (&report.spectrogram_png, "spectrogram.png"),
        (&report.diagnostics_json, "diagnostics.json"),
    ] {
        assert_eq!(info.relative_path, expected_rel);
        assert_eq!(info.uri, format!("{URI_PREFIX}/{}/{expected_rel}", report.name));
        assert_eq!(db.get(info.asset_id).unwrap().uri, info.uri);
        let disk = fs::read(&info.path).expect("artifact readable");
        assert_eq!(disk.len(), info.byte_len);
        assert_eq!(sha256_hex(&disk), info.sha256);
    }

    // Verify WAV round-trip via daw::decode_pcm16_wav.
    let wav_bytes = fs::read(&report.wav.path).unwrap();
    let (sr, pcm) = daw::decode_pcm16_wav(&wav_bytes).expect("valid PCM16 WAV");
    assert_eq!(sr, 48_000);
    assert_eq!(pcm.len(), 24_000);

    // Verify spectral bands CSV structure and energy share normalization.
    let csv = fs::read_to_string(&report.bands_csv.path).unwrap();
    let lines: Vec<&str> = csv.lines().collect();
    assert_eq!(lines.len(), 6, "header + 5 bands expected");
    assert!(lines[0].starts_with("band,freq_low_hz,freq_high_hz,"));
    let expected_ids: Vec<&str> = SpectralBandId::ALL.iter().map(|b| b.id()).collect();
    let actual_ids: Vec<&str> = lines[1..].iter().map(|l| l.split(',').next().unwrap()).collect();
    assert_eq!(actual_ids, expected_ids);
    let share_sum: f64 = report.spectral.bands.iter().map(|b| b.energy_share).sum();
    assert!((share_sum - 1.0).abs() < 1e-5, "energy shares sum={share_sum}");

    // Verify PNG header and dimensions.
    let png_bytes = fs::read(&report.spectrogram_png.path).unwrap();
    let decoded = mediaio::png::decode_png(&png_bytes, &mediaio::limits::DecodeLimits::standard_4k())
        .expect("valid PNG");
    assert_eq!(decoded.width, PLOT_WIDTH);
    assert_eq!(decoded.height, PLOT_HEIGHT);

    // Verify JSON report markers.
    assert!(report.json.contains(DIAGNOSTICS_SCHEMA));
    assert!(report.json.contains("\"passed\": true"));
    assert!(report.json.contains(&report.wav.sha256));
    assert!(report.json.contains(&report.bands_csv.sha256));
    assert!(report.json.contains(&report.spectrogram_png.sha256));

    // Verify AssetDb records and dependency edges.
    assert_eq!(db.asset_count(), 4);
    assert_eq!(db.get(report.wav.asset_id).unwrap().kind, AssetKind::Audio);
    assert_eq!(db.get(report.bands_csv.asset_id).unwrap().kind, AssetKind::Generic);
    assert_eq!(db.get(report.spectrogram_png.asset_id).unwrap().kind, AssetKind::Texture);
    assert_eq!(db.get(report.diagnostics_json.asset_id).unwrap().kind, AssetKind::Generic);

    assert_eq!(db.dependencies(report.wav.asset_id), Vec::<asset_db::AssetId>::new());
    assert_eq!(db.dependencies(report.bands_csv.asset_id), vec![report.wav.asset_id]);
    assert_eq!(db.dependencies(report.spectrogram_png.asset_id), vec![report.wav.asset_id]);
    let json_deps = db.dependencies(report.diagnostics_json.asset_id);
    assert_eq!(json_deps.len(), 3);
    assert!(json_deps.contains(&report.wav.asset_id));
    assert!(json_deps.contains(&report.bands_csv.asset_id));
    assert!(json_deps.contains(&report.spectrogram_png.asset_id));
}

#[test]
fn tonal_frequency_peak_detection_is_sub_hz_accurate() {
    let tmp = TempDirGuard::new("peaks");
    let mut db = AssetDb::new();
    let expected = [
        (1_234.5_f64, 0.35_f64),
        (440.0_f64, 0.25_f64),
        (4_800.25_f64, 0.15_f64),
    ];
    let spec = AudioSpectralSpec {
        name: "tone_probe".to_string(),
        sample_rate: 48_000,
        duration_secs: 0.4,
        fft_size: 4096,
        hop_size: 1024,
        pre_gain_db: 0.0,
        tones: expected
            .iter()
            .map(|&(freq_hz, amplitude)| ToneComponent {
                freq_hz,
                amplitude,
                phase_rad: 0.0,
            })
            .collect(),
        noise_seed: 1,
        noise_amplitude: 0.0,
        eq_bands: Vec::new(),
        compressor: None,
        limiter: LimiterSpec {
            ceiling_dbtp: -0.5,
            release_ms: 50.0,
            lookahead_samples: 32,
            enforce_true_peak: true,
        },
        compliance: CompliancePolicy::default(),
        top_peaks: 3,
    };

    let report = run_audio_spectral_bridge(&spec, tmp.path(), &mut db).expect("tone probe passes");
    assert_eq!(report.spectral.peaks.len(), 3);
    for (peak, &(exp_hz, exp_amp)) in report.spectral.peaks.iter().zip(&expected) {
        assert!(
            (peak.freq_hz - exp_hz).abs() < 1.0,
            "peak {} Hz deviates from expected {exp_hz} Hz",
            peak.freq_hz
        );
        assert!(
            (peak.mag_linear - exp_amp).abs() < 0.03,
            "peak mag {} deviates from expected {exp_amp}",
            peak.mag_linear
        );
    }
}

#[test]
fn eq_chain_shapes_targeted_frequency_bands() {
    let tmp = TempDirGuard::new("eq");
    let mut db = AssetDb::new();
    let spec = AudioSpectralSpec {
        name: "eq_shape".to_string(),
        sample_rate: 48_000,
        duration_secs: 0.4,
        fft_size: 2048,
        hop_size: 512,
        pre_gain_db: 0.0,
        tones: vec![
            ToneComponent {
                freq_hz: 1_000.0,
                amplitude: 0.25,
                phase_rad: 0.0,
            },
            ToneComponent {
                freq_hz: 9_500.0,
                amplitude: 0.12,
                phase_rad: 0.0,
            },
        ],
        noise_seed: 42,
        noise_amplitude: 0.0,
        eq_bands: vec![
            EqBandSpec {
                kind: EqBandKind::Peaking { gain_db: -12.0 },
                freq_hz: 1_000.0,
                q: 2.0,
            },
            EqBandSpec {
                kind: EqBandKind::HighShelf { gain_db: 6.0 },
                freq_hz: 6_000.0,
                q: 0.707,
            },
        ],
        compressor: None,
        limiter: LimiterSpec {
            ceiling_dbtp: -0.5,
            release_ms: 50.0,
            lookahead_samples: 32,
            enforce_true_peak: true,
        },
        compliance: CompliancePolicy::default(),
        top_peaks: 2,
    };

    let report = run_audio_spectral_bridge(&spec, tmp.path(), &mut db).expect("eq shape passes");
    let mid = report
        .spectral
        .bands
        .iter()
        .find(|b| b.band == SpectralBandId::Mid)
        .unwrap();
    let air = report
        .spectral
        .bands
        .iter()
        .find(|b| b.band == SpectralBandId::Air)
        .unwrap();
    assert!(mid.delta_db < -8.0, "expected strong mid cut, got {}", mid.delta_db);
    assert!(air.delta_db > 3.0, "expected strong air boost, got {}", air.delta_db);
}

#[test]
fn all_eq_band_kinds_validate_and_process_cleanly() {
    let tmp = TempDirGuard::new("eq_all");
    let mut db = AssetDb::new();
    let mut spec = AudioSpectralSpec::demo("eq_all_kinds");
    spec.eq_bands = vec![
        EqBandSpec {
            kind: EqBandKind::LowPass,
            freq_hz: 16_000.0,
            q: 0.707,
        },
        EqBandSpec {
            kind: EqBandKind::HighPass,
            freq_hz: 25.0,
            q: 0.707,
        },
        EqBandSpec {
            kind: EqBandKind::BandPass,
            freq_hz: 1_000.0,
            q: 0.5,
        },
        EqBandSpec {
            kind: EqBandKind::Notch,
            freq_hz: 3_500.0,
            q: 4.0,
        },
        EqBandSpec {
            kind: EqBandKind::AllPass,
            freq_hz: 500.0,
            q: 1.0,
        },
        EqBandSpec {
            kind: EqBandKind::LowShelf { gain_db: 2.0 },
            freq_hz: 120.0,
            q: 0.707,
        },
        EqBandSpec {
            kind: EqBandKind::Peaking { gain_db: -1.5 },
            freq_hz: 800.0,
            q: 1.2,
        },
        EqBandSpec {
            kind: EqBandKind::HighShelf { gain_db: 1.0 },
            freq_hz: 8_000.0,
            q: 0.707,
        },
    ];
    let report = run_audio_spectral_bridge(&spec, tmp.path(), &mut db).expect("all EQ kinds run");
    for expected in [
        "\"kind\":\"low_pass\"",
        "\"kind\":\"high_pass\"",
        "\"kind\":\"band_pass\"",
        "\"kind\":\"notch\"",
        "\"kind\":\"all_pass\"",
        "\"kind\":\"low_shelf\"",
        "\"kind\":\"peaking\"",
        "\"kind\":\"high_shelf\"",
    ] {
        assert!(report.json.contains(expected), "missing {expected} in JSON");
    }
}

#[test]
fn limiter_enforces_sample_and_true_peak_ceiling_under_heavy_drive() {
    let tmp = TempDirGuard::new("limiter");
    let mut db = AssetDb::new();
    let ceiling = -3.0;
    let spec = AudioSpectralSpec {
        name: "hot_master".to_string(),
        sample_rate: 48_000,
        duration_secs: 0.5,
        fft_size: 2048,
        hop_size: 512,
        pre_gain_db: 12.0,
        tones: vec![
            ToneComponent {
                freq_hz: 110.0,
                amplitude: 0.6,
                phase_rad: 0.0,
            },
            ToneComponent {
                freq_hz: 2_200.0,
                amplitude: 0.55,
                phase_rad: 0.7,
            },
            ToneComponent {
                freq_hz: 11_300.0,
                amplitude: 0.45,
                phase_rad: 1.3,
            },
        ],
        noise_seed: 99,
        noise_amplitude: 0.15,
        eq_bands: Vec::new(),
        compressor: Some(CompressorSpec {
            use_rms_detector: true,
            rms_window_ms: 5.0,
            threshold_db: -12.0,
            ratio: 6.0,
            makeup_db: 4.0,
            ..CompressorSpec::default()
        }),
        limiter: LimiterSpec {
            ceiling_dbtp: ceiling,
            release_ms: 30.0,
            lookahead_samples: 128,
            enforce_true_peak: true,
        },
        compliance: CompliancePolicy {
            max_true_peak_dbtp: ceiling,
            max_rms_dbfs: -1.0,
            ..CompliancePolicy::default()
        },
        top_peaks: 4,
    };

    let report = run_audio_spectral_bridge(&spec, tmp.path(), &mut db).expect("limiter run passes");
    assert!(report.pre_metrics.sample_peak > 1.0, "input should exceed 0 dBFS");
    assert!(report.limiter_trim_db.is_finite() && report.limiter_trim_db <= 0.0);
    assert!(
        report.post_metrics.sample_peak_dbfs <= ceiling + 1e-3,
        "post sample peak {} > {ceiling}",
        report.post_metrics.sample_peak_dbfs
    );
    assert!(
        report.post_metrics.true_peak_dbtp <= ceiling + 1e-3,
        "post true peak {} > {ceiling}",
        report.post_metrics.true_peak_dbtp
    );
    assert!(
        report.wav_metrics.true_peak_dbtp <= ceiling + WAV_TRUE_PEAK_TOLERANCE_DB,
        "wav true peak {} > {ceiling}",
        report.wav_metrics.true_peak_dbtp
    );
    assert_eq!(report.wav_metrics.clipped_samples, 0);
    assert!(report.compliance.passed, "violations: {:?}", report.compliance.violations);
}

#[test]
fn compliance_failure_is_reported_in_struct_and_json() {
    let tmp = TempDirGuard::new("compliance_fail");
    let mut db = AssetDb::new();
    let mut spec = AudioSpectralSpec::demo("too_loud");
    spec.compliance.min_rms_dbfs = -60.0;
    spec.compliance.max_rms_dbfs = -40.0;

    let report = run_audio_spectral_bridge(&spec, tmp.path(), &mut db).expect("emits diagnostics");
    assert!(!report.compliance.passed);
    assert!(report.compliance.violations.iter().any(|v| v.contains("rms_dbfs")));
    assert!(report.json.contains("\"passed\": false"));
}

#[test]
fn pipeline_is_byte_for_byte_deterministic() {
    let tmp_a = TempDirGuard::new("det_a");
    let tmp_b = TempDirGuard::new("det_b");
    let mut db_a = AssetDb::new();
    let mut db_b = AssetDb::new();
    let spec = AudioSpectralSpec::demo("repeat_check");

    let rep_a = run_audio_spectral_bridge(&spec, tmp_a.path(), &mut db_a).unwrap();
    let rep_b = run_audio_spectral_bridge(&spec, tmp_b.path(), &mut db_b).unwrap();

    assert_eq!(rep_a.wav.sha256, rep_b.wav.sha256);
    assert_eq!(rep_a.bands_csv.sha256, rep_b.bands_csv.sha256);
    assert_eq!(rep_a.spectrogram_png.sha256, rep_b.spectrogram_png.sha256);
    assert_eq!(rep_a.diagnostics_json.sha256, rep_b.diagnostics_json.sha256);
    assert_eq!(rep_a.json, rep_b.json);

    assert_eq!(fs::read(&rep_a.wav.path).unwrap(), fs::read(&rep_b.wav.path).unwrap());
    assert_eq!(
        fs::read(&rep_a.bands_csv.path).unwrap(),
        fs::read(&rep_b.bands_csv.path).unwrap()
    );
    assert_eq!(
        fs::read(&rep_a.spectrogram_png.path).unwrap(),
        fs::read(&rep_b.spectrogram_png.path).unwrap()
    );
}

#[test]
fn invalid_specs_and_traversal_fail_closed_with_no_side_effects() {
    let tmp = TempDirGuard::new("invalid");
    let mut db = AssetDb::new();

    let mut bad_specs = Vec::new();
    // Path traversal & reserved names.
    for bad_name in ["../escape", "sub/dir", "a\\b", "CON", "nul.wav", ".secret", "bad\nname"] {
        let mut s = AudioSpectralSpec::demo("x");
        s.name = bad_name.to_string();
        bad_specs.push(s);
    }
    // Bad FFT size & hop size.
    {
        let mut s = AudioSpectralSpec::demo("bad_fft");
        s.fft_size = 1000;
        bad_specs.push(s);
    }
    {
        let mut s = AudioSpectralSpec::demo("bad_hop0");
        s.hop_size = 0;
        bad_specs.push(s);
    }
    {
        let mut s = AudioSpectralSpec::demo("bad_hop_big");
        s.hop_size = s.fft_size + 1;
        bad_specs.push(s);
    }
    // Bad sample rate / duration.
    {
        let mut s = AudioSpectralSpec::demo("bad_sr");
        s.sample_rate = 11_025;
        bad_specs.push(s);
    }
    {
        let mut s = AudioSpectralSpec::demo("short_dur");
        s.duration_secs = 0.01;
        bad_specs.push(s);
    }
    // NaN / Inf values.
    {
        let mut s = AudioSpectralSpec::demo("nan_dur");
        s.duration_secs = f64::NAN;
        bad_specs.push(s);
    }
    {
        let mut s = AudioSpectralSpec::demo("inf_gain");
        s.pre_gain_db = f64::INFINITY;
        bad_specs.push(s);
    }
    {
        let mut s = AudioSpectralSpec::demo("nan_tone");
        s.tones[0].freq_hz = f64::NAN;
        bad_specs.push(s);
    }
    {
        let mut s = AudioSpectralSpec::demo("nyquist_tone");
        s.tones[0].freq_hz = 24_000.0;
        bad_specs.push(s);
    }
    {
        let mut s = AudioSpectralSpec::demo("bad_eq_q");
        s.eq_bands[0].q = 0.0;
        bad_specs.push(s);
    }
    {
        let mut s = AudioSpectralSpec::demo("bad_comp");
        s.compressor.as_mut().unwrap().ratio = 0.5;
        bad_specs.push(s);
    }
    {
        let mut s = AudioSpectralSpec::demo("bad_ceiling");
        s.limiter.ceiling_dbtp = 2.0;
        bad_specs.push(s);
    }
    {
        let mut s = AudioSpectralSpec::demo("silent");
        s.tones.clear();
        s.noise_amplitude = 0.0;
        bad_specs.push(s);
    }
    {
        let mut s = AudioSpectralSpec::demo("bad_compliance");
        s.compliance.min_rms_dbfs = -5.0;
        s.compliance.max_rms_dbfs = -20.0;
        bad_specs.push(s);
    }

    for spec in &bad_specs {
        let err = run_audio_spectral_bridge(spec, tmp.path(), &mut db)
            .expect_err("invalid spec must fail");
        assert!(
            matches!(
                err,
                AudioSpectralError::InvalidSpec(_) | AudioSpectralError::PathUnsafe(_)
            ),
            "unexpected error for {}: {err}",
            spec.name
        );
    }

    // Traversal inside out_dir must also fail closed.
    let ok = AudioSpectralSpec::demo("valid_name");
    let bad_dir = tmp.path().join("..").join("escape");
    let err = run_audio_spectral_bridge(&ok, &bad_dir, &mut db).expect_err(".. in out_dir fails");
    assert!(matches!(err, AudioSpectralError::PathUnsafe(_)));

    assert_eq!(db.asset_count(), 0);
    assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 0);
}

#[test]
fn reverse_dependency_cycle_in_asset_db_fails_without_writing_files() {
    let tmp = TempDirGuard::new("cycle");
    let mut db = AssetDb::new();
    let spec = AudioSpectralSpec::demo("cycle_test");
    let wav_uri = format!("{URI_PREFIX}/cycle_test/mastered.wav");
    let json_uri = format!("{URI_PREFIX}/cycle_test/diagnostics.json");
    let wav_id = db.upsert(wav_uri, AssetKind::Audio, vec![1], BTreeMap::new());
    let json_id = db.upsert(json_uri, AssetKind::Generic, vec![2], BTreeMap::new());
    // Reverse edge: mastered.wav depends on diagnostics.json -> conflicts with planned edges.
    db.add_dependency(wav_id, json_id).unwrap();

    let err = run_audio_spectral_bridge(&spec, tmp.path(), &mut db).expect_err("cycle must fail");
    assert!(matches!(err, AudioSpectralError::AssetDb(_)));
    assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn symlinked_output_dir_or_file_is_rejected() {
    use std::os::unix::fs::symlink;

    let tmp = TempDirGuard::new("symlink");
    let real_dir = tmp.path().join("real");
    fs::create_dir(&real_dir).unwrap();
    let link_dir = tmp.path().join("link");
    symlink(&real_dir, &link_dir).unwrap();

    let mut db = AssetDb::new();
    let spec = AudioSpectralSpec::demo("sym_run");
    let err = run_audio_spectral_bridge(&spec, &link_dir, &mut db)
        .expect_err("symlinked out_dir must fail");
    assert!(matches!(err, AudioSpectralError::PathUnsafe(_)));
    assert_eq!(db.asset_count(), 0);

    // Trailing slash on symlinked dir must also be rejected.
    let link_slash = PathBuf::from(format!("{}/", link_dir.display()));
    let err = run_audio_spectral_bridge(&spec, &link_slash, &mut db)
        .expect_err("symlinked out_dir with trailing slash must fail");
    assert!(matches!(err, AudioSpectralError::PathUnsafe(_)));

    // Symlinked target artifact file inside a real run dir must also fail.
    let run_dir = real_dir.join("sym_run");
    fs::create_dir(&run_dir).unwrap();
    let decoy = tmp.path().join("decoy.wav");
    fs::write(&decoy, b"orig").unwrap();
    symlink(&decoy, run_dir.join("mastered.wav")).unwrap();

    let err = run_audio_spectral_bridge(&spec, &real_dir, &mut db)
        .expect_err("symlinked artifact must fail");
    assert!(matches!(err, AudioSpectralError::PathUnsafe(_)));
    assert_eq!(fs::read(&decoy).unwrap(), b"orig");
    assert_eq!(db.asset_count(), 0);
}

#[test]
fn hostile_hop_size_and_excessive_stft_windows_are_rejected() {
    let tmp = TempDirGuard::new("stft_limits");
    let mut db = AssetDb::new();

    // Exact hostile DoS case: 20s @ 96 kHz, fft_size=16384, hop_size=1 (~1.9M FFTs / ~62 GB).
    let mut hostile = AudioSpectralSpec::demo("hostile_dos");
    hostile.sample_rate = MAX_SAMPLE_RATE;
    hostile.duration_secs = MAX_DURATION_SECS;
    hostile.fft_size = MAX_FFT_SIZE;
    hostile.hop_size = 1;
    let err = hostile
        .validate()
        .expect_err("hostile hop_size=1 @ 20s/96kHz must be rejected");
    assert!(matches!(err, AudioSpectralError::InvalidSpec(_)), "got {err}");
    let err = run_audio_spectral_bridge(&hostile, tmp.path(), &mut db)
        .expect_err("bridge must reject hostile STFT spec");
    assert!(matches!(err, AudioSpectralError::InvalidSpec(_)), "got {err}");

    // hop_size below fft_size / 8 must be rejected even when total windows <= MAX_STFT_WINDOWS.
    let mut tiny_hop = AudioSpectralSpec::demo("tiny_hop");
    tiny_hop.sample_rate = MAX_SAMPLE_RATE;
    tiny_hop.duration_secs = 0.2;
    tiny_hop.fft_size = MAX_FFT_SIZE;
    tiny_hop.hop_size = MAX_FFT_SIZE / 8 - 1;
    let err = tiny_hop
        .validate()
        .expect_err("hop_size < fft_size / 8 must be rejected");
    assert!(matches!(err, AudioSpectralError::InvalidSpec(_)), "got {err}");

    // Excessive total STFT window count must be rejected even when hop_size == fft_size.
    let mut too_many_windows = AudioSpectralSpec::demo("too_many_windows");
    too_many_windows.sample_rate = MAX_SAMPLE_RATE;
    too_many_windows.duration_secs = MAX_DURATION_SECS;
    too_many_windows.fft_size = MIN_FFT_SIZE;
    too_many_windows.hop_size = MIN_FFT_SIZE;
    let frames = (too_many_windows.duration_secs * f64::from(too_many_windows.sample_rate)).round() as usize;
    let expected_windows = (frames - too_many_windows.fft_size) / too_many_windows.hop_size + 1;
    assert!(expected_windows > MAX_STFT_WINDOWS);
    let err = too_many_windows
        .validate()
        .expect_err("excessive STFT window count must be rejected");
    assert!(matches!(err, AudioSpectralError::InvalidSpec(_)), "got {err}");

    assert_eq!(db.asset_count(), 0);
    assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 0);

    // A valid spec whose window count exceeds the spectrogram plot width (576 cols)
    // but stays within MAX_STFT_WINDOWS must succeed and downsample cleanly.
    let mut downsampled = AudioSpectralSpec::demo("downsampled_cols");
    downsampled.sample_rate = 48_000;
    downsampled.duration_secs = 1.0;
    downsampled.fft_size = MIN_FFT_SIZE;
    downsampled.hop_size = MIN_FFT_SIZE / 4;
    let report = run_audio_spectral_bridge(&downsampled, tmp.path(), &mut db)
        .expect("bounded high-window-count spec should succeed");
    assert!(report.spectral.frame_count > PLOT_WIDTH as usize);
    assert!(report.spectral.frame_count <= MAX_STFT_WINDOWS);
    let png_bytes = fs::read(&report.spectrogram_png.path).expect("read spectrogram");
    let decoded = mediaio::png::decode_png(&png_bytes, &mediaio::limits::DecodeLimits::standard_4k())
        .expect("valid downsampled PNG");
    assert_eq!(decoded.width, PLOT_WIDTH);
    assert_eq!(decoded.height, PLOT_HEIGHT);
}
