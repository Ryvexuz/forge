//! Asset decoding (WAV, FLAC, Ogg Vorbis, Ogg Opus), background disk streaming,
//! safety limits, and damaged-file refusal tests.

use std::f32::consts::TAU;
use std::fs;
use std::path::{Path, PathBuf};

use game_audio::{
    AudioEngine, AudioError, AudioLimits, BusId, EngineConfig, LimiterConfig, LoopRegion,
    MixerConfig, PlayParams, ReverbParams, SpeakerLayout, load_file, load_wav_bytes,
};
use mediaio::audio::{AudioBuffer, AudioSampleFormat};
use mediaio::wav::encode_wav;

fn fixture_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(name)
}

fn temp_test_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("game_audio_test_{tag}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn goertzel_mag(samples: &[f32], sr: f64, freq_hz: f64) -> f64 {
    let n = samples.len();
    let omega = 2.0 * std::f64::consts::PI * freq_hz / sr;
    let mut re = 0.0_f64;
    let mut im = 0.0_f64;
    for (i, &s) in samples.iter().enumerate() {
        let ph = omega * (i as f64);
        re += f64::from(s) * ph.cos();
        im -= f64::from(s) * ph.sin();
    }
    2.0 * re.hypot(im) / (n as f64)
}

fn make_wav_bytes(sr: u32, channels: u16, frames: usize, fmt: AudioSampleFormat) -> Vec<u8> {
    let mut data = Vec::new();
    for i in 0..frames {
        let s = 0.5_f32 * (TAU * 440.0 * (i as f32) / (sr as f32)).sin();
        for _ in 0..channels {
            match fmt {
                AudioSampleFormat::U8 => data.push(((s * 127.0) + 128.0).round() as u8),
                AudioSampleFormat::I16 => {
                    data.extend_from_slice(&((s * 32_767.0).round() as i16).to_le_bytes())
                }
                AudioSampleFormat::I24 => {
                    let v = (f64::from(s) * 8_388_607.0).round() as i32;
                    let b = v.to_le_bytes();
                    data.extend_from_slice(&b[0..3]);
                }
                AudioSampleFormat::I32 => {
                    let v = (f64::from(s) * 2_147_483_647.0).round() as i32;
                    data.extend_from_slice(&v.to_le_bytes());
                }
                AudioSampleFormat::F32 => data.extend_from_slice(&s.to_le_bytes()),
            }
        }
    }
    encode_wav(&AudioBuffer {
        sample_rate: sr,
        channels,
        format: fmt,
        data,
    })
    .expect("encode valid WAV")
}

#[test]
fn decodes_wav_all_pcm_formats_and_flac_vorbis_opus() {
    let limits = AudioLimits::for_memory();

    // 1. WAV across U8, I16, I24, I32, F32.
    for fmt in [
        AudioSampleFormat::U8,
        AudioSampleFormat::I16,
        AudioSampleFormat::I24,
        AudioSampleFormat::I32,
        AudioSampleFormat::F32,
    ] {
        let bytes = make_wav_bytes(48_000, 2, 4_800, fmt);
        let clip = load_wav_bytes(&bytes, &limits).unwrap_or_else(|e| panic!("WAV {fmt:?}: {e}"));
        assert_eq!(clip.sample_rate(), 48_000);
        assert_eq!(clip.channels(), 2);
        assert_eq!(clip.frames(), 4_800);
        let left: Vec<f32> = clip.samples().iter().step_by(2).copied().collect();
        let mag_440 = goertzel_mag(&left, 48_000.0, 440.0);
        assert!(
            (mag_440 - 0.5).abs() < 0.02,
            "WAV {fmt:?}: 440 Hz amplitude {mag_440:.4} != 0.5"
        );
    }

    // 2. FLAC, Ogg Vorbis, and Ogg Opus fixtures.
    for file in [
        "sine_440_stereo.flac",
        "sine_440_stereo_vorbis.ogg",
        "sine_440_stereo_opus.ogg",
    ] {
        let path = fixture_path(file);
        let clip = load_file(&path, &limits).unwrap_or_else(|e| panic!("load {file}: {e}"));
        assert_eq!(clip.sample_rate(), 48_000, "{file} sample rate");
        assert_eq!(clip.channels(), 2, "{file} channels");
        assert!(
            clip.frames() >= 10_000,
            "{file} expected ~12000 frames, got {}",
            clip.frames()
        );
        let left: Vec<f32> = clip.samples().iter().step_by(2).copied().collect();
        // Skip encoder priming/padding on lossy codecs (first/last 1000 samples).
        let interior = &left[1_000..left.len() - 1_000];
        let mag_440 = goertzel_mag(interior, 48_000.0, 440.0);
        let mag_1000 = goertzel_mag(interior, 48_000.0, 1_000.0);
        assert!(
            mag_440 > 0.08 && mag_440 > mag_1000 * 10.0,
            "{file}: expected strong 440 Hz tone, got 440Hz={mag_440:.4}, 1000Hz={mag_1000:.4}"
        );
    }
}

#[test]
fn disk_streaming_worker_plays_and_loops_wav_flac_vorbis_opus() {
    let dir = temp_test_dir("stream");
    let wav_path = dir.join("stream_440.wav");
    fs::write(
        &wav_path,
        make_wav_bytes(48_000, 2, 12_000, AudioSampleFormat::I16),
    )
    .unwrap();

    let sources: Vec<(&str, PathBuf)> = vec![
        ("wav", wav_path),
        ("flac", fixture_path("sine_440_stereo.flac")),
        ("ogg-vorbis", fixture_path("sine_440_stereo_vorbis.ogg")),
        ("ogg-opus", fixture_path("sine_440_stereo_opus.ogg")),
    ];

    for (label, path) in sources {
        let cfg = EngineConfig {
            mixer: MixerConfig {
                sample_rate: 48_000,
                layout: SpeakerLayout::Stereo,
                reverb: ReverbParams {
                    wet_level: 0.0,
                    ..ReverbParams::default()
                },
                limiter: LimiterConfig {
                    enabled: false,
                    lookahead_ms: 0.0,
                    ..LimiterConfig::default()
                },
                ..MixerConfig::default()
            },
            ..EngineConfig::default()
        };
        let mut engine = AudioEngine::new_offline(cfg);
        let vid = engine.alloc_voice_id();
        let mut params = PlayParams::new(vid);
        params.bus = BusId::Music;

        // Loop over [0, 7200) (exact 66 periods of 440 Hz at 48 kHz) and render 20,000 frames
        // (~2.78 loops) proving background worker refill and seamless looping.
        engine
            .play_stream(
                &path,
                &AudioLimits::for_stream(),
                LoopRegion::new(0, 7_200),
                params,
            )
            .unwrap_or_else(|e| panic!("play_stream {label}: {e}"));

        let mut rendered = Vec::with_capacity(20_000 * 2);
        for _ in 0..20 {
            engine.sync_streams();
            rendered.extend(engine.render_frames(1_000).unwrap());
        }
        let left: Vec<f32> = rendered.iter().step_by(2).copied().collect();
        // Measure strictly inside the second loop pass [7200, 14400) with 4800 frames = 44 exact periods.
        let second_loop = &left[8_400..13_200];
        let mag_440 = goertzel_mag(second_loop, 48_000.0, 440.0);
        let mag_1000 = goertzel_mag(second_loop, 48_000.0, 1_000.0);
        assert!(
            mag_440 > 0.08 && mag_440 > mag_1000 * 10.0,
            "streamed {label} second loop lost 440 Hz tone (440Hz={mag_440:.4}, 1000Hz={mag_1000:.4})"
        );
        engine.stop_voice(vid, Some(64)).unwrap();
        let _ = engine.render_frames(256).unwrap();
        assert!(engine.reclaim_retired() >= 1);
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn streams_begin_where_they_are_told() {
    let dir = temp_test_dir("stream-start");
    let path = dir.join("stream_440.wav");
    let bytes = make_wav_bytes(48_000, 2, 12_000, AudioSampleFormat::I16);
    fs::write(&path, bytes).unwrap();
    let heard = |path: &Path, start: u64, region: Option<LoopRegion>| {
        let mut cfg = EngineConfig::default();
        cfg.mixer.sample_rate = 48_000;
        cfg.mixer.reverb.wet_level = 0.0;
        cfg.mixer.limiter.enabled = false;
        let mut engine = AudioEngine::new_offline(cfg);
        let mut params = PlayParams::new(engine.alloc_voice_id());
        params.start_offset_frames = start;
        let limits = AudioLimits::for_stream();
        let done = engine.play_stream(path, &limits, region, params);
        done.unwrap_or_else(|e| panic!("{} from {start}: {e}", path.display()));
        let mut left = Vec::new();
        for _ in 0..20 {
            engine.sync_streams();
            let part = engine.render_frames(1_000).unwrap();
            left.extend(part.iter().step_by(2).copied());
        }
        left
    };
    let all = |samples: &[f32]| samples.iter().fold(0.0_f32, |most, v| most.max(v.abs()));
    for path in [
        path,
        fixture_path("sine_440_stereo.flac"),
        fixture_path("sine_440_stereo_vorbis.ogg"),
        fixture_path("sine_440_stereo_opus.ogg"),
    ] {
        let name = path.display();
        let (whole, rest) = (heard(&path, 0, None), heard(&path, 5_000, None));
        // The same sound, just earlier. Decoders of lossy files need a moment to find it.
        let far = |(a, b): (&f32, &f32)| (a - b).abs();
        let (later, now) = (&whole[6_000..11_000], &rest[1_000..6_000]);
        let most = later.iter().zip(now).map(far).fold(0.0, f32::max);
        assert!(all(later) > 0.05 && most < 0.02, "{name}: {most}");
        assert!(all(&rest[8_000..]) < 1e-3, "{name} ends that much earlier");
        // After the end there is nothing, and that is no mistake.
        assert!(all(&heard(&path, 1_000_000, None)) < 1e-3, "{name}");
        // A loop goes on in the round that it would be in.
        let round = LoopRegion::new(0, 7_200);
        let (first, late) = (
            heard(&path, 2_000, round),
            heard(&path, 2_000 + 7_200 * 3, round),
        );
        assert_eq!(first, late, "{name}");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn damaged_files_and_limit_violations_are_refused_cleanly() {
    let dir = temp_test_dir("damaged");
    let limits = AudioLimits::for_memory();

    // 1. Empty file.
    let empty = dir.join("empty.wav");
    fs::write(&empty, b"").unwrap();
    assert!(matches!(
        load_file(&empty, &limits),
        Err(AudioError::DamagedFile(_))
    ));

    // 2. Random garbage bytes.
    let garbage = dir.join("garbage.ogg");
    fs::write(&garbage, b"NOT_AN_AUDIO_FILE_1234567890").unwrap();
    assert!(matches!(
        load_file(&garbage, &limits),
        Err(AudioError::UnsupportedFormat(_))
    ));

    // 3. Truncated WAV header.
    let trunc_wav = dir.join("trunc.wav");
    fs::write(&trunc_wav, b"RIFF\x24\x00\x00\x00WAVEfmt ").unwrap();
    assert!(matches!(
        load_file(&trunc_wav, &limits),
        Err(AudioError::DamagedFile(_))
    ));

    // 4. WAV with NaN IEEE float sample.
    let mut nan_wav = make_wav_bytes(48_000, 1, 64, AudioSampleFormat::F32);
    let nan_bytes = f32::NAN.to_le_bytes();
    nan_wav[44..48].copy_from_slice(&nan_bytes);
    assert!(matches!(
        load_wav_bytes(&nan_wav, &limits),
        Err(AudioError::DamagedFile(_))
    ));

    // 5. Corrupted FLAC header + garbage payload.
    let bad_flac = dir.join("corrupt.flac");
    fs::write(&bad_flac, b"fLaC\xFF\xFF\xFF\xFFcorrupt_payload_bytes").unwrap();
    assert!(matches!(
        load_file(&bad_flac, &limits),
        Err(AudioError::DamagedFile(_) | AudioError::UnsupportedFormat(_))
    ));

    // 6. Corrupted Ogg header + garbage payload.
    let bad_ogg = dir.join("corrupt.ogg");
    fs::write(&bad_ogg, b"OggS\x00\x02\xFF\xFF\xFF\xFFgarbage_ogg_data").unwrap();
    assert!(matches!(
        load_file(&bad_ogg, &limits),
        Err(AudioError::DamagedFile(_) | AudioError::UnsupportedFormat(_))
    ));

    // 7. Non-existent path & directory path.
    assert!(matches!(
        load_file(Path::new("/nonexistent/path/sound.wav"), &limits),
        Err(AudioError::Io(_))
    ));
    assert!(matches!(load_file(&dir, &limits), Err(AudioError::Io(_))));

    // 8. Safety limits: file bytes, decoded bytes, max_frames, sample_rate, channels.
    let valid_wav = make_wav_bytes(48_000, 2, 1_000, AudioSampleFormat::I16);

    let tiny_file = AudioLimits {
        max_file_bytes: 128,
        ..limits
    };
    assert!(matches!(
        load_wav_bytes(&valid_wav, &tiny_file),
        Err(AudioError::LimitsExceeded(_))
    ));

    let tiny_frames = AudioLimits {
        max_frames: 500,
        ..limits
    };
    assert!(matches!(
        load_wav_bytes(&valid_wav, &tiny_frames),
        Err(AudioError::LimitsExceeded(_))
    ));

    let tiny_dur = AudioLimits {
        max_duration_secs: 0.005,
        ..limits
    };
    assert!(matches!(
        load_wav_bytes(&valid_wav, &tiny_dur),
        Err(AudioError::LimitsExceeded(_))
    ));

    let low_sr_cap = AudioLimits {
        max_sample_rate: 44_100,
        ..limits
    };
    assert!(matches!(
        load_wav_bytes(&valid_wav, &low_sr_cap),
        Err(AudioError::LimitsExceeded(_))
    ));

    let high_sr_floor = AudioLimits {
        min_sample_rate: 96_000,
        ..limits
    };
    assert!(matches!(
        load_wav_bytes(&valid_wav, &high_sr_floor),
        Err(AudioError::LimitsExceeded(_))
    ));

    let mono_only = AudioLimits {
        max_channels: 1,
        ..limits
    };
    assert!(matches!(
        load_wav_bytes(&valid_wav, &mono_only),
        Err(AudioError::LimitsExceeded(_))
    ));

    let _ = fs::remove_dir_all(&dir);
}
