//! Integration tests for Step 7: data-driven sound events (`EventBank`, strict parser/writer
//! round-trip, containers, parameter curves, deterministic seeding, hot-swap while playing).

use std::f32::consts::TAU;
use std::sync::Arc;

use game_audio::{
    AssetRequirement, AudioEngine, AudioLimits, EngineConfig, EventBank, EventParseLimits,
    EventPlayOptions, EventSystem, LimiterConfig, MixerConfig, ReverbParams, SoundData,
    SpeakerLayout,
};

const SR: u32 = 48_000;

fn make_sine_mono(freq_hz: f32, frames: usize, amp: f32) -> Arc<SoundData> {
    let samples: Vec<f32> = (0..frames)
        .map(|i| amp * (TAU * freq_hz * (i as f32) / (SR as f32)).sin())
        .collect();
    SoundData::from_interleaved_f32(samples, SR, 1, &AudioLimits::for_memory())
        .expect("valid sine")
        .into_shared()
}

fn goertzel_amp(samples: &[f32], freq_hz: f64) -> f64 {
    let n = samples.len();
    let k = (0.5 + (n as f64 * freq_hz) / f64::from(SR)).floor();
    let omega = 2.0 * std::f64::consts::PI * k / (n as f64);
    let coeff = 2.0 * omega.cos();
    let (mut q1, mut q2) = (0.0_f64, 0.0_f64);
    for &x in samples {
        let q0 = coeff * q1 - q2 + f64::from(x);
        q2 = q1;
        q1 = q0;
    }
    let mag = (q1 * q1 + q2 * q2 - q1 * q2 * coeff).max(0.0).sqrt();
    2.0 * mag / (n as f64)
}

fn offline_engine() -> AudioEngine {
    let mut mixer = MixerConfig {
        sample_rate: SR,
        layout: SpeakerLayout::Stereo,
        reverb: ReverbParams {
            wet_level: 0.0,
            ..ReverbParams::default()
        },
        limiter: LimiterConfig {
            enabled: false,
            ..LimiterConfig::default()
        },
        ..MixerConfig::default()
    };
    mixer.ducking.enabled = false;
    AudioEngine::new_offline(EngineConfig {
        mixer,
        ..EngineConfig::default()
    })
}

const SAMPLE_BANK: &str = r#"
# Example data-driven game sound bank
version 1

param intensity default 0.5 min 0.0 max 1.0
param wet default 0.0 min 0.0 max 1.0

concurrency footsteps max 2 rule stop_oldest

event footstep {
  bus effects
  priority 140
  concurrency footsteps
  virtual play_when_silent
  volume_db -1.0..1.0
  pitch_st -1.0..1.0
  delay_ms 0.0..10.0
  attenuation curve (1.0:1.0, 10.0:0.25, 30.0:0.0)
  cone inner 60 outer 180 outer_gain 0.5 outer_lpf 1800
  mod intensity -> volume_db (0.0:-12.0, 1.0:0.0)
  mod intensity -> lpf_hz (0.0:600.0, 1.0:18000.0)
  switch surface {
    case grass {
      random no_repeat {
        clip "sfx/grass_a.wav" weight 1.0 gain_db 0.0 pitch_st 0.0
        clip "sfx/grass_b.wav" weight 1.0 gain_db 0.0 pitch_st 0.0
      }
    }
    case stone {
      sequence {
        clip "sfx/stone_1.wav"
        clip "sfx/stone_2.wav"
        clip "sfx/stone_3.wav"
      }
    }
    default {
      layered {
        layer "dry" gain_db 0.0 {
          clip "sfx/default_dry.wav"
        }
        layer "splash" gain_db 0.0 {
          clip "sfx/default_wet.wav"
        }
      }
    }
  }
}

event music_stream {
  bus music
  priority 250
  clip "music/theme.ogg" stream
}
"#;

#[test]
fn event_bank_strict_parser_line_errors_limits_and_exact_round_trip() {
    let bank = EventBank::from_text(SAMPLE_BANK).expect("valid sample bank");
    let canonical = bank.to_text();
    let reparsed = EventBank::from_text(&canonical).expect("reparsed canonical bank");
    assert_eq!(bank, reparsed, "parsed AST must round-trip identically");
    assert_eq!(
        canonical,
        reparsed.to_text(),
        "canonical text writer must be idempotent"
    );

    // Check required asset paths & stream flags.
    let paths = bank.required_paths();
    assert_eq!(
        paths,
        vec![
            "music/theme.ogg",
            "sfx/default_dry.wav",
            "sfx/default_wet.wav",
            "sfx/grass_a.wav",
            "sfx/grass_b.wav",
            "sfx/stone_1.wav",
            "sfx/stone_2.wav",
            "sfx/stone_3.wav",
        ]
    );
    let reqs = bank.required_assets();
    assert!(reqs.contains(&AssetRequirement {
        path: "music/theme.ogg".into(),
        stream: true
    }));

    // Strict parser error checks with exact 1-based line numbers:
    let bad_ver = EventBank::from_text("\nversion 99\n").unwrap_err();
    assert_eq!(bad_ver.line, 2);

    let bad_range =
        EventBank::from_text("version 1\nevent a {\n  volume_db 3.0..-1.0\n  clip \"x.wav\"\n}\n")
            .unwrap_err();
    assert_eq!(bad_range.line, 3);

    let bad_curve = EventBank::from_text(
        "version 1\nevent a {\n  mod p -> volume_db (1.0:0.0, 0.5:1.0)\n  clip \"x.wav\"\n}\n",
    )
    .unwrap_err();
    assert_eq!(bad_curve.line, 3);

    let bad_depth = EventBank::from_text_with_limits(
        "version 1\nevent a {\n  sequence {\n    sequence {\n      sequence {\n        clip \"x.wav\"\n      }\n    }\n  }\n}\n",
        EventParseLimits {
            max_depth: 2,
            ..EventParseLimits::default()
        },
    )
    .unwrap_err();
    assert_eq!(bad_depth.line, 5);

    let too_big = EventBank::from_text_with_limits(
        SAMPLE_BANK,
        EventParseLimits {
            max_bytes: 64,
            ..EventParseLimits::default()
        },
    )
    .unwrap_err();
    assert_eq!(too_big.line, 1);
}

#[test]
fn containers_random_no_repeat_sequence_layered_switch_and_seeded_determinism() {
    let bank_txt = r#"
version 1
param wet default 0.0 min 0.0 max 1.0

event step {
  bus effects
  mod wet -> layer_blend "splash" (0.0:0.0, 1.0:1.0)
  switch surface {
    case grass {
      random no_repeat {
        clip "g1"
        clip "g2"
      }
    }
    case stone {
      sequence {
        clip "s1"
        clip "s2"
        clip "s3"
      }
    }
    default {
      layered {
        layer "dry" gain_db 0.0 {
          clip "d1"
        }
        layer "splash" gain_db 0.0 {
          clip "w1"
        }
      }
    }
  }
}

event delayed {
  bus effects
  delay_ms 10.0..20.0
  pitch_st -2.0..2.0
  volume_db -3.0..0.0
  clip "d1"
}
"#;
    let bank = EventBank::from_text(bank_txt).unwrap();

    // Distinct tones identify which clip actually played in rendered PCM!
    let c_g1 = make_sine_mono(300.0, 2_400, 0.4);
    let c_g2 = make_sine_mono(700.0, 2_400, 0.4);
    let c_s1 = make_sine_mono(400.0, 2_400, 0.4);
    let c_s2 = make_sine_mono(800.0, 2_400, 0.4);
    let c_s3 = make_sine_mono(1_200.0, 2_400, 0.4);
    let c_d1 = make_sine_mono(500.0, 4_800, 0.4);
    let c_w1 = make_sine_mono(1_500.0, 4_800, 0.4);

    let register_all = |sys: &mut EventSystem| {
        sys.register_memory("g1", Arc::clone(&c_g1));
        sys.register_memory("g2", Arc::clone(&c_g2));
        sys.register_memory("s1", Arc::clone(&c_s1));
        sys.register_memory("s2", Arc::clone(&c_s2));
        sys.register_memory("s3", Arc::clone(&c_s3));
        sys.register_memory("d1", Arc::clone(&c_d1));
        sys.register_memory("w1", Arc::clone(&c_w1));
    };

    // 1. Sequence container plays strictly s1 -> s2 -> s3 -> s1.
    {
        let mut engine = offline_engine();
        let mut sys = EventSystem::new(bank.clone(), 42, &mut engine).unwrap();
        register_all(&mut sys);
        sys.set_state("surface", "stone");

        let expected_freqs = [400.0, 800.0, 1_200.0, 400.0];
        for &exp_f in &expected_freqs {
            let now = engine.offline_frame().unwrap();
            let _ = sys.play("step", now, None, &mut engine).unwrap();
            let out = engine.render_frames(2_400).unwrap();
            let l: Vec<f32> = out.iter().step_by(2).copied().collect();
            let amp = goertzel_amp(&l[200..2_200], exp_f);
            assert!(amp > 0.2, "sequence expected {exp_f} Hz, got amp={amp:.4}");
        }
    }

    // 2. Random no_repeat with 2 items strictly alternates (never repeats twice in a row).
    {
        let mut engine = offline_engine();
        let mut sys = EventSystem::new(bank.clone(), 99, &mut engine).unwrap();
        register_all(&mut sys);
        sys.set_state("surface", "grass");

        let mut last = None;
        for _ in 0..8 {
            let now = engine.offline_frame().unwrap();
            let _ = sys.play("step", now, None, &mut engine).unwrap();
            let out = engine.render_frames(2_400).unwrap();
            let l: Vec<f32> = out.iter().step_by(2).copied().collect();
            let pick = if goertzel_amp(&l[200..2_200], 300.0) > goertzel_amp(&l[200..2_200], 700.0)
            {
                0
            } else {
                1
            };
            assert_ne!(
                Some(pick),
                last,
                "random no_repeat picked the same clip twice"
            );
            last = Some(pick);
        }
    }

    // 3. Layered container + `layer_blend` parameter curve.
    {
        let mut engine = offline_engine();
        let mut sys = EventSystem::new(bank.clone(), 7, &mut engine).unwrap();
        register_all(&mut sys);
        // Unknown surface falls through to `default` (layered dry 500 Hz + splash 1500 Hz).
        sys.set_state("surface", "mud");
        sys.set_global_param("wet", 0.0, &mut engine).unwrap();

        let inst = sys.play("step", 0, None, &mut engine).unwrap();
        let dry_out = engine.render_frames(2_000).unwrap();
        let dry_l: Vec<f32> = dry_out.iter().step_by(2).copied().collect();
        // 1440 samples @ 48 kHz = exact 15 cycles of 500 Hz and 45 cycles of 1500 Hz (zero leakage).
        assert!(goertzel_amp(&dry_l[200..1_640], 500.0) > 0.2);
        assert!(goertzel_amp(&dry_l[200..1_640], 1_500.0) < 1e-4);

        // Drive `wet` to 1.0 on the running instance -> splash 1500 Hz fades in!
        sys.set_instance_param(inst, "wet", 1.0, &mut engine)
            .unwrap();
        let wet_out = engine.render_frames(2_400).unwrap();
        let wet_l: Vec<f32> = wet_out.iter().step_by(2).copied().collect();
        assert!(goertzel_amp(&wet_l[600..2_040], 500.0) > 0.2);
        assert!(goertzel_amp(&wet_l[600..2_040], 1_500.0) > 0.2);
    }

    // 4. Deterministic seeded playback with random delay, pitch, and volume ranges.
    let render_seeded = |seed: u64| -> Vec<f32> {
        let mut engine = offline_engine();
        let mut sys = EventSystem::new(bank.clone(), seed, &mut engine).unwrap();
        register_all(&mut sys);
        for k in 0..4u64 {
            let _ = sys.play("delayed", k * 1_500, None, &mut engine).unwrap();
        }
        engine.render_frames(8_000).unwrap()
    };
    let run_a = render_seeded(12345);
    let run_b = render_seeded(12345);
    let run_c = render_seeded(54321);
    assert_eq!(
        run_a, run_b,
        "identical seeds must render bit-identical PCM"
    );
    assert_ne!(
        run_a, run_c,
        "different seeds must randomize delay/pitch/gain"
    );
    // First 10 ms = 480 samples must be silent due to `delay_ms 10.0..20.0`.
    let pre_delay_peak = run_a[..470 * 2]
        .iter()
        .fold(0.0_f32, |a, &s| a.max(s.abs()));
    assert!(
        pre_delay_peak < 1e-6,
        "random start delay did not delay onset"
    );
}

#[test]
fn event_bank_hot_swap_preserves_running_instances_and_updates_new_ones() {
    let bank_v1 = EventBank::from_text(
        r#"
version 1
param heat default 0.0 min 0.0 max 1.0

event alarm {
  bus effects
  loop 0..4800
  mod heat -> volume_db (0.0:-12.0, 1.0:0.0)
  mod heat -> lpf_hz (0.0:18000.0, 1.0:18000.0)
  clip "tone_v1"
}
"#,
    )
    .unwrap();

    let bank_v2 = EventBank::from_text(
        r#"
version 1
param heat default 0.0 min 0.0 max 1.0

event alarm {
  bus effects
  loop 0..4800
  mod heat -> volume_db (0.0:0.0, 1.0:-18.0)
  mod heat -> lpf_hz (0.0:18000.0, 1.0:500.0)
  clip "tone_v2"
}
"#,
    )
    .unwrap();

    let clip_v1 = make_sine_mono(300.0, 4_800, 0.4);
    let clip_v2 = make_sine_mono(2_000.0, 4_800, 0.4);

    let mut engine = offline_engine();
    let mut sys = EventSystem::new(bank_v1, 1, &mut engine).unwrap();
    sys.register_memory("tone_v1", clip_v1);
    sys.register_memory("tone_v2", clip_v2);

    // Start instance A under bank v1 (300 Hz, heat=0 => -12 dB).
    let inst_a = sys.play("alarm", 0, None, &mut engine).unwrap();
    let before = engine.render_frames(2_400).unwrap();
    let before_l: Vec<f32> = before.iter().step_by(2).copied().collect();
    // 1600 samples @ 48 kHz = exact 10 cycles of 300 Hz.
    let amp_a_before = goertzel_amp(&before_l[400..2_000], 300.0);

    // Hot-swap to bank v2 WHILE instance A is still playing!
    sys.swap_bank(bank_v2, &mut engine).unwrap();

    // Update `heat = 1.0` on running instance A: MUST still evaluate v1's curve (+12 dB louder,
    // NOT v2's -18 dB!), and keep playing 300 Hz!
    sys.set_instance_param(inst_a, "heat", 1.0, &mut engine)
        .unwrap();
    let after_a = engine.render_frames(2_400).unwrap();
    let after_a_l: Vec<f32> = after_a.iter().step_by(2).copied().collect();
    let amp_a_after = goertzel_amp(&after_a_l[600..2_200], 300.0);
    let ratio_db = 20.0 * (amp_a_after / amp_a_before).log10();
    assert!(
        (ratio_db - 12.0).abs() < 0.25,
        "running instance A must keep v1 curve (+12 dB on heat=1), got {ratio_db:.2} dB"
    );

    // Now start new instance B after the hot-swap: MUST use v2 (2000 Hz clip + v2's LPF curve!).
    let now = engine.offline_frame().unwrap();
    let inst_b = sys.play("alarm", now, None, &mut engine).unwrap();
    let with_b = engine.render_frames(2_400).unwrap();
    let with_b_l: Vec<f32> = with_b.iter().step_by(2).copied().collect();
    let amp_b_open = goertzel_amp(&with_b_l[600..2_200], 2_000.0);
    assert!(
        amp_b_open > 0.2,
        "new instance B must play v2's 2000 Hz clip, got amp={amp_b_open:.4}"
    );

    // Drive `heat = 1.0` on instance B -> v2 applies -18 dB + 500 Hz LPF to 2000 Hz!
    sys.set_instance_param(inst_b, "heat", 1.0, &mut engine)
        .unwrap();
    let b_muffled = engine.render_frames(2_400).unwrap();
    let b_muffled_l: Vec<f32> = b_muffled.iter().step_by(2).copied().collect();
    let amp_b_closed = goertzel_amp(&b_muffled_l[800..2_200], 2_000.0);
    assert!(
        amp_b_closed < amp_b_open * 0.05,
        "v2 curve (-18 dB + 500 Hz LPF) must strongly attenuate 2000 Hz: open={amp_b_open:.4}, closed={amp_b_closed:.4}"
    );
}

#[test]
fn event_bank_applies_concurrency_attenuation_curve_and_virtualization() {
    let bank = EventBank::from_text(
        r#"
version 1
concurrency ambient_grp max 2 rule reject_new

event drone {
  bus effects
  priority 90
  concurrency ambient_grp
  virtual play_when_silent
  loop 0..4800
  attenuation curve (1.0:1.0, 5.0:0.5, 20.0:0.0)
  cone inner 60 outer 180 outer_gain 0.5
  clip "drone_clip"
}
"#,
    )
    .unwrap();
    let clip = make_sine_mono(480.0, 4_800, 0.4);
    let mut engine = offline_engine();
    let mut sys = EventSystem::new(bank, 77, &mut engine).unwrap();
    sys.register_memory("drone_clip", clip);

    // 1. Out-of-range drone (dist = 30 m > 20 m where curve = 0.0) starts virtual!
    let _i1 = sys
        .play("drone", 0, Some([0.0, 0.0, -30.0]), &mut engine)
        .unwrap();
    // 2. Audible drone at dist = 5 m (curve = 0.5; default direction -Z faces away from listener
    //    at origin so outer cone gain = 0.5 applies too!).
    let _i2 = sys
        .play("drone", 0, Some([0.0, 0.0, -5.0]), &mut engine)
        .unwrap();
    // 3. Third drone exceeds concurrency `max 2 rule reject_new` -> rejected!
    let _i3 = sys
        .play("drone", 0, Some([0.0, 0.0, -2.0]), &mut engine)
        .unwrap();

    let out = engine.render_frames(1_200).unwrap();
    let mixer = engine.offline_mixer_mut().unwrap();
    assert_eq!(
        mixer.active_voice_count(),
        1,
        "expected 1 real audible drone"
    );
    assert_eq!(
        mixer.virtual_voice_count(),
        1,
        "expected 1 out-of-range virtual drone"
    );

    let evs = engine.poll_events();
    assert!(
        evs.iter()
            .any(|e| matches!(e, game_audio::AudioEvent::VoiceRejected { .. })),
        "third drone must be rejected by concurrency group: events={evs:?}"
    );
    let l: Vec<f32> = out.iter().step_by(2).copied().collect();
    // 1000 samples @ 48 kHz = exact 10 cycles of 480 Hz.
    let amp = goertzel_amp(&l[100..1_100], 480.0);
    // Mono 0.4 * curve(5m)=0.5 * cone(back)=0.5 * center stereo cos(pi/4)=0.7071 => 0.07071!
    assert!(
        (amp - 0.07071).abs() < 0.004,
        "custom attenuation curve + cone at 5m expected amp ~0.07071, got {amp:.5}"
    );
}

#[test]
fn what_plays_follows_a_bank_that_an_editor_changes() {
    let bank = |volume: &str, curve: &str, clip: &str| {
        let text = format!(
            "version 1\nparam near default 1 min 0 max 1\nevent hum {{\n  volume_db {volume}\n  \
             mod near -> volume_db {curve}\n  clip \"{clip}\"\n}}\n"
        );
        EventBank::from_text(&text).unwrap_or_else(|e| panic!("{e}\n{text}"))
    };
    let mut engine = offline_engine();
    let first = bank("0", "(0:-20, 1:0)", "hum.wav");
    let mut events = EventSystem::new(first, 1, &mut engine).unwrap();
    let whole = make_sine_mono(480.0, SR as usize * 4, 0.4);
    events.register_memory("hum.wav", whole.clone());
    events.register_memory("other.wav", whole);
    events.play("hum", 0, None, &mut engine).unwrap();
    let full = {
        engine.render_frames(4_800).unwrap();
        let block = engine.render_frames(4_800).unwrap();
        let left: Vec<f32> = block.iter().step_by(2).copied().collect();
        goertzel_amp(&left, 480.0)
    };

    let mut step = |events: &mut EventSystem, next: EventBank| {
        events.swap_bank(next, &mut engine).unwrap();
        events.follow_bank(&mut engine).unwrap();
        engine.render_frames(4_800).unwrap();
        let block = engine.render_frames(4_800).unwrap();
        let left: Vec<f32> = block.iter().step_by(2).copied().collect();
        goertzel_amp(&left, 480.0) / full
    };
    let quiet = step(&mut events, bank("-6.0206", "(0:-20, 1:0)", "hum.wav"));
    assert!((quiet - 0.5).abs() < 0.01, "volume: {quiet}");
    let curve = step(&mut events, bank("0", "(0:-20, 1:-12.0412)", "hum.wav"));
    assert!((curve - 0.25).abs() < 0.01, "curve: {curve}");
    // Another sound is for the next time.
    let other = step(&mut events, bank("0", "(0:-20, 1:0)", "other.wav"));
    assert!((other - 0.25).abs() < 0.01, "other sound: {other}");
}

#[test]
fn an_event_that_plays_gets_faster_and_higher() {
    let text = "version 1\nparam near default 0 min 0 max 1\nevent hum {\n  \
                mod near -> pitch_st (0:0, 1:12)\n  clip \"hum.wav\"\n}\n";
    let bank = EventBank::from_text(text).unwrap();
    let mut engine = offline_engine();
    let mut events = EventSystem::new(bank, 1, &mut engine).unwrap();
    events.register_memory("hum.wav", make_sine_mono(480.0, SR as usize * 4, 0.4));
    let options = EventPlayOptions {
        pitch_scale: 0.5,
        ..EventPlayOptions::default()
    };
    let id = events.play_with_options("hum", 0, None, &options, &mut engine);
    let id = id.unwrap();
    let loudest = |engine: &mut AudioEngine| {
        engine.render_frames(4_800).unwrap();
        let block = engine.render_frames(9_600).unwrap();
        let left: Vec<f32> = block.iter().step_by(2).copied().collect();
        let all = [240.0, 480.0, 720.0, 960.0, 1_440.0];
        let louder = |a: &f64, b: &f64| goertzel_amp(&left, *a).total_cmp(&goertzel_amp(&left, *b));
        all.into_iter().max_by(louder).unwrap()
    };
    assert_eq!(loudest(&mut engine), 240.0);
    events.set_instance_pitch(id, 1.5, &mut engine).unwrap();
    assert_eq!(loudest(&mut engine), 720.0);
    // What its parameters say comes on top.
    let done = events.set_instance_param(id, "near", 1.0, &mut engine);
    done.unwrap();
    assert_eq!(loudest(&mut engine), 1_440.0);
}

#[test]
fn one_file_of_an_event_that_plays_follows_the_editor_alone() {
    let bank = |low: &str, high: &str| {
        let text = format!(
            "version 1\nevent engine {{\n  layered {{\n    \
             layer \"low\" {{\n      clip \"low.wav\" gain_db {low}\n    }}\n    \
             layer \"high\" {{\n      clip \"high.wav\" gain_db {high}\n    }}\n  }}\n}}\n"
        );
        EventBank::from_text(&text).unwrap_or_else(|e| panic!("{e}\n{text}"))
    };
    let mut engine = offline_engine();
    let mut events = EventSystem::new(bank("0", "0"), 1, &mut engine).unwrap();
    let tone = |hz| make_sine_mono(hz, SR as usize * 4, 0.2);
    events.register_memory("low.wav", tone(480.0));
    events.register_memory("high.wav", tone(1_920.0));
    let instance = events.play("engine", 0, None, &mut engine).unwrap();
    let sounds: Vec<_> = events.instance_sounds(instance).collect();
    assert_eq!(sounds, [("low.wav", 0), ("high.wav", 0)]);
    let mut levels = |events: &mut EventSystem, next: EventBank| {
        events.swap_bank(next, &mut engine).unwrap();
        events.follow_bank(&mut engine).unwrap();
        engine.render_frames(4_800).unwrap();
        let block = engine.render_frames(4_800).unwrap();
        let left: Vec<f32> = block.iter().step_by(2).copied().collect();
        [480.0, 1_920.0].map(|hz| goertzel_amp(&left, hz))
    };
    let [low, high] = levels(&mut events, bank("0", "0"));
    let after = levels(&mut events, bank("0", "-6.0206"));
    assert!((after[0] / low - 1.0).abs() < 0.01, "{after:?}");
    assert!((after[1] / high - 0.5).abs() < 0.01, "{after:?}");
}
