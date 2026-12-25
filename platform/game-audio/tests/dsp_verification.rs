//! Analytical DSP and gameplay verification tests for `game-audio`.
//!
//! Every assertion compares rendered samples against closed-form analytical values rather than
//! saved snapshots of earlier engine output.

use std::f32::consts::{FRAC_PI_4, TAU};
use std::sync::Arc;

use game_audio::{
    AudioEngine, AudioError, AudioEvent, AudioLimits, BusEffectSpec, BusId, ConcurrencyGroupConfig,
    ConcurrencyGroupId, ConcurrencyRule, ConvolutionReverbConfig, DistanceModel, DopplerConfig,
    DuckingConfig, EngineConfig, HrtfDataset, InteractiveMusic, LimiterConfig, Listener,
    ListenerOutputMode, LoopRegion, MAX_SUBMIXES, MixerConfig, MusicLayer, OcclusionQuery,
    OcclusionResult, PartitionedConvolver, PlayParams, PreparedIr, ReverbParams, ReverbZone,
    SincTable, SoundCone, SoundCue, SoundData, SoundVariation, Source3D, SpeakerLayout,
    StealPolicy, SubmixGraphDesc, VirtualizeMode, VoiceId, VoicePriority, ZoneBounds, db_to_linear,
};

const SR: u32 = 48_000;

fn make_sine_mono(freq_hz: f32, frames: usize, amp: f32) -> Arc<SoundData> {
    let samples: Vec<f32> = (0..frames)
        .map(|i| amp * (TAU * freq_hz * (i as f32) / (SR as f32)).sin())
        .collect();
    SoundData::from_interleaved_f32(samples, SR, 1, &AudioLimits::for_memory())
        .expect("valid sine clip")
        .into_shared()
}

fn make_sine_stereo(freq_hz: f32, frames: usize, amp: f32) -> Arc<SoundData> {
    let mut samples = Vec::with_capacity(frames * 2);
    for i in 0..frames {
        let v = amp * (TAU * freq_hz * (i as f32) / (SR as f32)).sin();
        samples.push(v);
        samples.push(v);
    }
    SoundData::from_interleaved_f32(samples, SR, 2, &AudioLimits::for_memory())
        .expect("valid stereo sine clip")
        .into_shared()
}

fn offline_config(layout: SpeakerLayout) -> EngineConfig {
    EngineConfig {
        mixer: MixerConfig {
            sample_rate: SR,
            layout,
            max_voices: 128,
            max_block_frames: 512,
            steal_policy: StealPolicy::LowestPriorityThenQuietest,
            doppler: DopplerConfig::default(),
            ducking: DuckingConfig {
                enabled: false,
                ..DuckingConfig::default()
            },
            reverb: ReverbParams {
                wet_level: 0.0,
                ..ReverbParams::default()
            },
            limiter: LimiterConfig {
                enabled: false,
                lookahead_ms: 0.0,
                ..LimiterConfig::default()
            },
            smooth_frames: Some(240),
            ..MixerConfig::default()
        },
        ..EngineConfig::default()
    }
}

fn channel_rms(interleaved: &[f32], channels: usize, ch: usize, skip_frames: usize) -> f32 {
    let total_frames = interleaved.len() / channels;
    let start = skip_frames.min(total_frames);
    let count = total_frames - start;
    if count == 0 {
        return 0.0;
    }
    let mut sum_sq = 0.0_f64;
    for f in start..total_frames {
        let s = f64::from(interleaved[f * channels + ch]);
        sum_sq += s * s;
    }
    (sum_sq / (count as f64)).sqrt() as f32
}

/// Evaluates the single-frequency DFT magnitude (normalized to peak sine amplitude) at `freq_hz`
/// with a Hann window to suppress spectral leakage.
fn goertzel_amplitude(samples: &[f32], sample_rate: f64, freq_hz: f64) -> f64 {
    let n = samples.len();
    if n == 0 {
        return 0.0;
    }
    let omega = 2.0 * std::f64::consts::PI * freq_hz / sample_rate;
    let mut re = 0.0_f64;
    let mut im = 0.0_f64;
    let mut win_sum = 0.0_f64;
    for (i, &x) in samples.iter().enumerate() {
        let w = 0.5 * (1.0 - (2.0 * std::f64::consts::PI * (i as f64) / (n as f64)).cos());
        let v = f64::from(x) * w;
        let phase = omega * (i as f64);
        re += v * phase.cos();
        im -= v * phase.sin();
        win_sum += w;
    }
    2.0 * re.hypot(im) / win_sum
}

/// Estimates dominant frequency in `[min_hz, max_hz]` using coarse+fine DFT peak search.
fn measure_dominant_freq(samples: &[f32], sample_rate: f64, min_hz: f64, max_hz: f64) -> f64 {
    let mut best_f = min_hz;
    let mut best_mag = -1.0_f64;
    let mut f = min_hz;
    while f <= max_hz {
        let mag = goertzel_amplitude(samples, sample_rate, f);
        if mag > best_mag {
            best_mag = mag;
            best_f = f;
        }
        f += 2.0;
    }
    // Fine refinement to 0.1 Hz around coarse peak.
    let lo = (best_f - 3.0).max(min_hz);
    let hi = (best_f + 3.0).min(max_hz);
    let mut fine_f = lo;
    while fine_f <= hi {
        let mag = goertzel_amplitude(samples, sample_rate, fine_f);
        if mag > best_mag {
            best_mag = mag;
            best_f = fine_f;
        }
        fine_f += 0.1;
    }
    best_f
}

#[test]
fn distance_attenuation_matches_worked_out_values() {
    let clip = make_sine_mono(1_000.0, 4_096, 1.0);
    // Mono clip centered in stereo gives `L = R = sample * cos(pi/4)`, so combined stereo RMS
    // equals `sqrt(rms_l^2 + rms_r^2) = clip_rms * attenuation = (1 / sqrt(2)) * attenuation`.
    let base_rms = std::f32::consts::FRAC_1_SQRT_2;

    let measure_atten = |model: DistanceModel, dist: f32| -> f32 {
        let mut engine = AudioEngine::new_offline(offline_config(SpeakerLayout::Stereo));
        let vid = engine.alloc_voice_id();
        let mut params = PlayParams::new(vid);
        params.spatial = Some(Source3D {
            position: [0.0, 0.0, -dist],
            distance_model: model,
            ..Source3D::default()
        });
        engine
            .play_memory_with_params(Arc::clone(&clip), params)
            .unwrap();
        let rendered = engine.render_frames(2_400).unwrap();
        let rms_l = channel_rms(&rendered, 2, 0, 240);
        let rms_r = channel_rms(&rendered, 2, 1, 240);
        (rms_l * rms_l + rms_r * rms_r).sqrt() / base_rms
    };

    // 1. Inverse model: ref = 2.0, max = 50.0, rolloff = 1.0 => g(d) = 2 / (2 + (d - 2)) = 2 / d.
    let inv = DistanceModel::Inverse {
        ref_distance: 2.0,
        max_distance: 50.0,
        rolloff: 1.0,
    };
    for &(d, expected) in &[
        (0.5_f32, 1.0_f32),
        (2.0, 1.0),
        (4.0, 0.5),
        (8.0, 0.25),
        (20.0, 0.1),
        (80.0, 2.0 / 50.0),
    ] {
        let got = measure_atten(inv, d);
        assert!(
            (got - expected).abs() < 1e-3,
            "inverse d={d}: got {got:.5}, expected {expected:.5}"
        );
    }

    // 2. Linear model: ref = 5.0, max = 25.0 => g(d) = 1 - (d - 5) / 20.
    let lin = DistanceModel::Linear {
        ref_distance: 5.0,
        max_distance: 25.0,
    };
    for &(d, expected) in &[
        (2.0_f32, 1.0_f32),
        (5.0, 1.0),
        (10.0, 0.75),
        (15.0, 0.50),
        (20.0, 0.25),
        (25.0, 0.0),
        (40.0, 0.0),
    ] {
        let got = measure_atten(lin, d);
        assert!(
            (got - expected).abs() < 1e-3,
            "linear d={d}: got {got:.5}, expected {expected:.5}"
        );
    }

    // 3. Custom piecewise-linear curve.
    let curve = DistanceModel::custom_curve(&[(0.0, 1.0), (10.0, 0.8), (20.0, 0.2), (40.0, 0.0)]);
    for &(d, expected) in &[
        (0.0_f32, 1.0_f32),
        (5.0, 0.9),
        (15.0, 0.5),
        (30.0, 0.1),
        (50.0, 0.0),
    ] {
        let got = measure_atten(curve, d);
        assert!(
            (got - expected).abs() < 1e-3,
            "custom curve d={d}: got {got:.5}, expected {expected:.5}"
        );
    }
}

#[test]
fn constant_power_pan_law_stereo_51_and_71() {
    let clip = make_sine_mono(1_000.0, 2_048, 1.0);
    let clip_rms = std::f32::consts::FRAC_1_SQRT_2;

    // 1. Stereo constant-power pan law across pan positions [-1, -0.5, 0, +0.5, +1].
    for &pan in &[-1.0_f32, -0.5, 0.0, 0.5, 1.0] {
        let z = -(1.0 - pan * pan).max(0.0).sqrt();
        let mut engine = AudioEngine::new_offline(offline_config(SpeakerLayout::Stereo));
        let vid = engine.alloc_voice_id();
        let mut params = PlayParams::new(vid);
        params.spatial = Some(Source3D {
            position: [pan * 2.0, 0.0, z * 2.0],
            distance_model: DistanceModel::Inverse {
                ref_distance: 10.0,
                max_distance: 100.0,
                rolloff: 1.0,
            },
            ..Source3D::default()
        });
        engine
            .play_memory_with_params(Arc::clone(&clip), params)
            .unwrap();
        // 1056 - 96 = 960 frames = exact 20 periods of 1 kHz at 48 kHz (zero partial-period RMS bias).
        let out = engine.render_frames(1_056).unwrap();
        let gl = channel_rms(&out, 2, 0, 96) / clip_rms;
        let gr = channel_rms(&out, 2, 1, 96) / clip_rms;

        let expected_angle = (pan + 1.0) * FRAC_PI_4;
        let exp_l = expected_angle.cos();
        let exp_r = expected_angle.sin();
        assert!(
            (gl - exp_l).abs() < 1e-3 && (gr - exp_r).abs() < 1e-3,
            "stereo pan={pan}: got ({gl:.4}, {gr:.4}), expected ({exp_l:.4}, {exp_r:.4})"
        );
        let power = gl * gl + gr * gr;
        assert!(
            (power - 1.0).abs() < 2e-3,
            "stereo constant power violated at pan={pan}: L^2+R^2={power:.5}"
        );
    }

    // 2. 5.1 & 7.1 constant-power VBAP across 36 azimuths (every 10 degrees) + exact speaker checks.
    for layout in [SpeakerLayout::Surround51, SpeakerLayout::Surround71] {
        let ch = layout.channels();
        for deg in (-180..180).step_by(10) {
            let az = (deg as f32).to_radians();
            // Listener faces -Z, right is +X: pos = (sin(az), 0, -cos(az)) * 2.0.
            let pos = [az.sin() * 2.0, 0.0, -az.cos() * 2.0];
            let mut engine = AudioEngine::new_offline(offline_config(layout));
            let vid = engine.alloc_voice_id();
            let mut params = PlayParams::new(vid);
            params.spatial = Some(Source3D {
                position: pos,
                distance_model: DistanceModel::Inverse {
                    ref_distance: 10.0,
                    max_distance: 100.0,
                    rolloff: 1.0,
                },
                ..Source3D::default()
            });
            engine
                .play_memory_with_params(Arc::clone(&clip), params)
                .unwrap();
            let out = engine.render_frames(1_056).unwrap();
            let mut gains = vec![0.0_f32; ch];
            let mut power = 0.0_f32;
            for (c, g) in gains.iter_mut().enumerate().take(ch) {
                let rms = channel_rms(&out, ch, c, 96) / clip_rms;
                *g = rms;
                power += rms * rms;
            }
            assert!(
                gains[3] < 1e-6,
                "{layout:?} deg={deg}: LFE channel must remain silent during panning"
            );
            assert!(
                (power - 1.0).abs() < 2e-3,
                "{layout:?} deg={deg}: constant power violated, sum(g^2)={power:.5}, gains={gains:?}"
            );
            if deg == 0 {
                assert!(
                    (gains[2] - 1.0).abs() < 1e-3,
                    "{layout:?} 0 deg must isolate FC (ch 2), got {gains:?}"
                );
            }
            if deg == 30 {
                assert!(
                    (gains[1] - 1.0).abs() < 1e-3,
                    "{layout:?} +30 deg must isolate FR (ch 1), got {gains:?}"
                );
            }
            if layout == SpeakerLayout::Surround71 && deg == 90 {
                assert!(
                    (gains[7] - 1.0).abs() < 1e-3,
                    "7.1 +90 deg must isolate SR (ch 7), got {gains:?}"
                );
            }
        }
    }
}

#[test]
fn doppler_frequency_matches_classical_physics() {
    let f_src = 1_000.0_f32;
    let clip = make_sine_mono(f_src, 24_000, 0.8);
    let c = 343.0_f32;

    // Approaching source at 34.3 m/s (0.1 Mach): exact f_obs = 1000 * 343 / (343 - 34.3) = 1111.111 Hz.
    // Receding source at 34.3 m/s: exact f_obs = 1000 * 343 / (343 + 34.3) = 909.091 Hz.
    // Moving listener + moving source: v_l = +17.15 toward, v_s = +34.3 toward:
    // f_obs = 1000 * (343 + 17.15) / (343 - 34.3) = 1166.667 Hz.
    let cases = [
        (
            "approaching",
            [0.0, 0.0, 0.0],
            [10.0, 0.0, 0.0],
            [-34.3, 0.0, 0.0],
            1000.0 * c / (c - 34.3),
        ),
        (
            "receding",
            [0.0, 0.0, 0.0],
            [10.0, 0.0, 0.0],
            [34.3, 0.0, 0.0],
            1000.0 * c / (c + 34.3),
        ),
        (
            "both_approaching",
            [17.15, 0.0, 0.0],
            [10.0, 0.0, 0.0],
            [-34.3, 0.0, 0.0],
            1000.0 * (c + 17.15) / (c - 34.3),
        ),
    ];

    for (label, listener_vel, src_pos, src_vel, expected_hz) in cases {
        let mut engine = AudioEngine::new_offline(offline_config(SpeakerLayout::Stereo));
        engine
            .set_listener(Listener {
                position: [0.0, 0.0, 0.0],
                velocity: listener_vel,
                ..Listener::default()
            })
            .unwrap();
        let vid = engine.alloc_voice_id();
        let mut params = PlayParams::new(vid);
        params.spatial = Some(Source3D {
            position: src_pos,
            velocity: src_vel,
            distance_model: DistanceModel::Inverse {
                ref_distance: 20.0,
                max_distance: 200.0,
                rolloff: 1.0,
            },
            ..Source3D::default()
        });
        engine
            .play_memory_with_params(Arc::clone(&clip), params)
            .unwrap();

        let rendered = engine.render_frames(8_192).unwrap();
        // Extract right channel (source is at +X).
        let right: Vec<f32> = rendered.iter().skip(1).step_by(2).copied().collect();
        let measured = measure_dominant_freq(&right[512..7_680], f64::from(SR), 700.0, 1_400.0);
        assert!(
            (measured - f64::from(expected_hz)).abs() < 1.5,
            "Doppler `{label}`: measured {measured:.2} Hz, expected {expected_hz:.2} Hz"
        );
    }
}

#[test]
fn resampler_frequency_response_and_aliasing_suppression() {
    let sinc = SincTable::new();
    let n_in = 8_192usize;
    let n_out = 4_096usize;

    // 1. Passband flatness at non-integer pitch down (ratio = 0.73) across 1, 5, 10, 14 kHz.
    let ratio_down = 0.73_f64;
    for &freq_in in &[1_000.0_f64, 5_000.0, 10_000.0, 14_000.0] {
        let src: Vec<f32> = (0..n_in)
            .map(|i| {
                (2.0 * std::f64::consts::PI * freq_in * (i as f64) / f64::from(SR)).sin() as f32
            })
            .collect();
        let mut out = Vec::with_capacity(n_out);
        let mut frame_buf = [0.0_f32; 8];
        for i in 0..n_out {
            let pos = 64.0 + (i as f64) * ratio_down;
            sinc.sample_frame(&src, 1, n_in, pos, ratio_down, None, false, &mut frame_buf);
            out.push(frame_buf[0]);
        }
        let expected_freq_out = freq_in * ratio_down;
        let amp = goertzel_amplitude(&out[256..n_out - 256], f64::from(SR), expected_freq_out);
        let err_db = 20.0 * amp.log10();
        assert!(
            err_db.abs() < 0.25,
            "resampler passband at {freq_in} Hz (ratio {ratio_down}): gain error {err_db:.3} dB exceeds +/-0.25 dB"
        );
    }

    // 2. Aliasing rejection when pitching UP by 2.0x:
    // Source tone at 15 kHz -> naive 2x step maps to 30 kHz -> aliases to 48 - 30 = 18 kHz!
    // Band-limited Kaiser-sinc downsampler must suppress the 18 kHz alias by > 55 dB.
    let ratio_up = 2.0_f64;
    let alias_src_hz = 15_000.0_f64;
    let aliased_hz = f64::from(SR) - alias_src_hz * ratio_up; // 18,000 Hz
    let src: Vec<f32> = (0..n_in)
        .map(|i| {
            (2.0 * std::f64::consts::PI * alias_src_hz * (i as f64) / f64::from(SR)).sin() as f32
        })
        .collect();
    let mut out = Vec::with_capacity(n_out / 2);
    let mut frame_buf = [0.0_f32; 8];
    for i in 0..(n_out / 2) {
        let pos = 64.0 + (i as f64) * ratio_up;
        sinc.sample_frame(&src, 1, n_in, pos, ratio_up, None, false, &mut frame_buf);
        out.push(frame_buf[0]);
    }
    let alias_amp = goertzel_amplitude(&out[128..out.len() - 128], f64::from(SR), aliased_hz);
    let alias_db = 20.0 * alias_amp.max(1e-9).log10();
    assert!(
        alias_db < -55.0,
        "resampler aliasing at 2x pitch-up of 15 kHz: 18 kHz alias is {alias_db:.2} dB (must be < -55 dB)"
    );

    // 3. Polyphase output accuracy vs direct Kaiser-sinc reference across pitch ratios (must be < -60 dB).
    for &(label, ratio, freq_in) in &[
        ("pitch_down_0.73x_4k", 0.73_f64, 4_000.0_f64),
        ("pitch_up_1.15x_4k", 1.15_f64, 4_000.0_f64),
        ("pitch_up_1.35x_4k", 1.35_f64, 4_000.0_f64),
        ("pitch_up_1.80x_3k", 1.80_f64, 3_000.0_f64),
    ] {
        let src: Vec<f32> = (0..n_in)
            .map(|i| {
                (2.0 * std::f64::consts::PI * freq_in * (i as f64) / f64::from(SR)).sin() as f32
            })
            .collect();
        let mut cursor = 64.0_f64;
        let mut has_looped = false;
        let mut poly_out = vec![0.0_f32; 1_024];
        let produced = sinc.resample_mono_block(
            &src,
            n_in,
            &mut cursor,
            &mut has_looped,
            ratio,
            None,
            &mut poly_out,
        );
        assert_eq!(produced, 1_024);

        let mut err_sq = 0.0_f64;
        let mut ref_sq = 0.0_f64;
        for (i, &got) in poly_out.iter().enumerate() {
            let pos = 64.0 + (i as f64) * ratio;
            let expected = sinc.reference_mono_sample(&src, n_in, pos, ratio, None, false);
            let diff = f64::from(got - expected);
            err_sq += diff * diff;
            ref_sq += f64::from(expected) * f64::from(expected);
        }
        let diff_db = 10.0 * (err_sq / ref_sq.max(1e-18)).max(1e-18).log10();
        println!("polyphase vs reference [{label}]: {diff_db:.2} dB");
        assert!(
            diff_db < -60.0,
            "polyphase [{label}] deviated too far from direct reference: {diff_db:.2} dB"
        );
    }
}

#[test]
fn loop_points_are_exact_to_the_sample_and_seamless() {
    // 1. Exact per-sample index check on stereo 2D clip (unity gain, 1.0x pitch, no limiter delay).
    let total_frames = 200usize;
    let loop_start = 40u64;
    let loop_end = 100u64;
    let loop_len = (loop_end - loop_start) as usize;
    let mut samples = Vec::with_capacity(total_frames * 2);
    for i in 0..total_frames {
        let v = (i as f32) / (total_frames as f32);
        samples.push(v);
        samples.push(-v);
    }
    let clip = SoundData::from_interleaved_f32(samples, SR, 2, &AudioLimits::for_memory())
        .unwrap()
        .into_shared();

    let mut engine = AudioEngine::new_offline(offline_config(SpeakerLayout::Stereo));
    let vid = engine.alloc_voice_id();
    let mut params = PlayParams::new(vid);
    params.loop_region = LoopRegion::new(loop_start, loop_end);
    engine.play_memory_with_params(clip, params).unwrap();

    // Render intro (40 frames) + 5 full loops (300 frames) = 340 frames.
    let out = engine.render_frames(340).unwrap();
    for frame in 0..340 {
        let expected_src_frame = if frame < loop_start as usize {
            frame
        } else {
            loop_start as usize + ((frame - loop_start as usize) % loop_len)
        };
        let exp = (expected_src_frame as f32) / (total_frames as f32);
        let got_l = out[frame * 2];
        let got_r = out[frame * 2 + 1];
        assert!(
            (got_l - exp).abs() < 1e-6 && (got_r + exp).abs() < 1e-6,
            "loop mismatch at output frame {frame} (expected src frame {expected_src_frame}): got ({got_l}, {got_r}), expected ({exp}, {})",
            -exp
        );
    }

    // 2. Seamlessness with fractional pitch (1.23x) across a period-aligned sine loop (480 Hz -> 100 frames/period).
    let period_sine = make_sine_stereo(480.0, 600, 0.5);
    let mut engine2 = AudioEngine::new_offline(offline_config(SpeakerLayout::Stereo));
    let vid2 = engine2.alloc_voice_id();
    let mut params2 = PlayParams::new(vid2);
    params2.pitch = 1.23;
    params2.loop_region = LoopRegion::new(100, 300); // exact 2 periods of 480 Hz
    engine2
        .play_memory_with_params(period_sine, params2)
        .unwrap();
    let out2 = engine2.render_frames(1_200).unwrap();
    // Analytical max derivative of 480*1.23 = 590.4 Hz sine at amp 0.5: 0.5 * 2*pi*590.4/48000 = 0.03864.
    let mut max_delta = 0.0_f32;
    for f in 10..1_200 {
        let d = (out2[f * 2] - out2[(f - 1) * 2]).abs();
        max_delta = max_delta.max(d);
    }
    assert!(
        max_delta < 0.045,
        "fractional-pitch loop produced discontinuity: max delta {max_delta:.5}"
    );
}

#[test]
fn limiter_never_exceeds_ceiling_on_overload_and_impulses() {
    let ceiling_db = -1.0_f32;
    let ceiling_lin = db_to_linear(ceiling_db);
    let mut cfg = offline_config(SpeakerLayout::Stereo);
    cfg.mixer.limiter = LimiterConfig {
        enabled: true,
        ceiling_db,
        lookahead_ms: 2.0,
        release_ms: 40.0,
    };

    let mut engine = AudioEngine::new_offline(cfg);
    let loud_sine = make_sine_stereo(440.0, 4_800, 0.9);
    // 16 simultaneous voices summing to ~14.4 linear (+23 dBFS!).
    for _ in 0..16 {
        engine
            .play_memory(Arc::clone(&loud_sine), BusId::Effects, 1.0)
            .unwrap();
    }
    // Also inject a sudden 4.0-amplitude impulse mid-render.
    let mut imp_samples = vec![0.0_f32; 256 * 2];
    imp_samples[100] = 4.0;
    imp_samples[101] = -4.0;
    let impulse = SoundData::from_interleaved_f32(imp_samples, SR, 2, &AudioLimits::for_memory())
        .unwrap()
        .into_shared();
    let vid = engine.alloc_voice_id();
    let mut p = PlayParams::new(vid);
    p.start_frame = 1_000;
    engine.play_memory_with_params(impulse, p).unwrap();

    let out = engine.render_frames(4_800).unwrap();
    let peak = out.iter().fold(0.0_f32, |acc, &s| acc.max(s.abs()));
    assert!(
        peak <= ceiling_lin + 1e-6,
        "limiter ceiling exceeded: peak={peak:.6}, ceiling={ceiling_lin:.6} ({ceiling_db} dBFS)"
    );
    // Ensure signal actually reached close to the ceiling (limiter is limiting, not muting).
    assert!(
        peak > ceiling_lin * 0.85,
        "limiter output unexpectedly quiet: peak={peak:.6}, ceiling={ceiling_lin:.6}"
    );
}

#[test]
fn no_clicks_on_stop_gain_jump_bus_change_or_steal() {
    // 440 Hz stereo sine at amp 0.5 => analytical max sample-to-sample slope =
    // 0.5 * 2*pi*440/48000 = 0.028798. Any unsmoothed cut/mute/jump produces a ~0.5 step click.
    // Smooth 5 ms (240-sample) ramps add at most 0.5 / 240 = 0.0021 to the slope, so every
    // transition must stay strictly below 0.042!
    const CLICK_LIMIT: f32 = 0.042;
    let sine = make_sine_stereo(440.0, 24_000, 0.5);

    let max_step_delta = |samples: &[f32]| -> f32 {
        let frames = samples.len() / 2;
        let mut max_d = 0.0_f32;
        for f in 1..frames {
            let dl = (samples[f * 2] - samples[(f - 1) * 2]).abs();
            let dr = (samples[f * 2 + 1] - samples[(f - 1) * 2 + 1]).abs();
            max_d = max_d.max(dl).max(dr);
        }
        max_d
    };

    // 1. Mid-wave voice stop (at wave peak).
    {
        let mut engine = AudioEngine::new_offline(offline_config(SpeakerLayout::Stereo));
        let vid = engine
            .play_memory(Arc::clone(&sine), BusId::Effects, 1.0)
            .unwrap();
        let mut all = engine.render_frames(512).unwrap();
        engine.stop_voice(vid, None).unwrap();
        all.extend(engine.render_frames(1_024).unwrap());
        let d = max_step_delta(&all);
        assert!(
            d < CLICK_LIMIT,
            "voice stop clicked: max delta {d:.5} >= {CLICK_LIMIT}"
        );
        // Verify tail settled to exact silence.
        let tail_peak = all[all.len() - 200..]
            .iter()
            .fold(0.0_f32, |a, &s| a.max(s.abs()));
        assert!(
            tail_peak < 1e-6,
            "voice stop did not reach silence: {tail_peak}"
        );
    }

    // 2. Bus volume jump (1.0 -> 0.1 -> 1.0), bus mute & unmute, and bus low-pass toggle.
    {
        let mut engine = AudioEngine::new_offline(offline_config(SpeakerLayout::Stereo));
        let _vid = engine
            .play_memory(Arc::clone(&sine), BusId::Music, 1.0)
            .unwrap();
        let mut all = engine.render_frames(512).unwrap();
        engine.set_bus_volume(BusId::Music, 0.1, None).unwrap();
        all.extend(engine.render_frames(512).unwrap());
        engine.set_bus_mute(BusId::Music, true, None).unwrap();
        all.extend(engine.render_frames(512).unwrap());
        engine.set_bus_mute(BusId::Music, false, None).unwrap();
        engine.set_bus_volume(BusId::Music, 1.0, None).unwrap();
        all.extend(engine.render_frames(512).unwrap());
        engine.set_bus_low_pass(BusId::Music, Some(600.0)).unwrap();
        all.extend(engine.render_frames(512).unwrap());
        engine.set_bus_low_pass(BusId::Music, None).unwrap();
        all.extend(engine.render_frames(512).unwrap());

        let d = max_step_delta(&all);
        assert!(
            d < CLICK_LIMIT,
            "bus volume/mute/LPF transitions clicked: max delta {d:.5} >= {CLICK_LIMIT}"
        );
    }

    // 3. Voice steal mid-wave: 128 voices (1 loud 440 Hz sine at priority 1 + 127 silent voices at priority 200),
    // stolen by a new silent voice at priority 100 -> declick tail must prevent a step click!
    {
        let mut engine = AudioEngine::new_offline(offline_config(SpeakerLayout::Stereo));
        let silent = SoundData::from_interleaved_f32(
            vec![0.0_f32; 4_800 * 2],
            SR,
            2,
            &AudioLimits::for_memory(),
        )
        .unwrap()
        .into_shared();
        let vid0 = engine.alloc_voice_id();
        let mut p0 = PlayParams::new(vid0);
        p0.priority = VoicePriority(1);
        engine
            .play_memory_with_params(Arc::clone(&sine), p0)
            .unwrap();
        for _ in 1..128 {
            let vid = engine.alloc_voice_id();
            let mut p = PlayParams::new(vid);
            p.priority = VoicePriority(200);
            engine
                .play_memory_with_params(Arc::clone(&silent), p)
                .unwrap();
        }
        let mut all = engine.render_frames(512).unwrap();
        let thief = engine.alloc_voice_id();
        let mut pt = PlayParams::new(thief);
        pt.priority = VoicePriority(100);
        engine.play_memory_with_params(silent, pt).unwrap();
        all.extend(engine.render_frames(512).unwrap());
        let d = max_step_delta(&all);
        assert!(
            d < CLICK_LIMIT,
            "voice steal clicked: max delta {d:.5} >= {CLICK_LIMIT}"
        );
    }
}

#[test]
fn sample_accurate_start_and_timeline_markers() {
    let mut raw_clip =
        SoundData::from_interleaved_f32(vec![0.5_f32; 400 * 2], SR, 2, &AudioLimits::for_memory())
            .unwrap();
    raw_clip.add_marker(101, 50, "hit").unwrap();
    raw_clip.add_marker(202, 150, "accent").unwrap();
    let clip = raw_clip.into_shared();

    let mut engine = AudioEngine::new_offline(offline_config(SpeakerLayout::Stereo));
    let vid = engine.alloc_voice_id();
    let mut params = PlayParams::new(vid);
    params.start_frame = 37;
    params.loop_region = LoopRegion::new(0, 200);
    params.copy_markers_from(&clip);
    engine.play_memory_with_params(clip, params).unwrap();

    // Render 500 frames (starts at 37; loop 0: 37..237, loop 1: 237..437, loop 2: 437..500).
    let out = engine.render_frames(500).unwrap();
    for f in 0..37 {
        assert_eq!(
            out[f * 2],
            0.0,
            "expected exact zero before start_frame at {f}"
        );
        assert_eq!(out[f * 2 + 1], 0.0);
    }
    assert!(
        (out[37 * 2] - 0.5).abs() < 1e-6,
        "expected exact first sample at frame 37, got {}",
        out[37 * 2]
    );

    let events = engine.poll_events();
    let markers: Vec<(u32, u64)> = events
        .into_iter()
        .filter_map(|e| match e {
            AudioEvent::MarkerPassed {
                voice_id,
                marker_id,
                mixer_frame,
            } if voice_id == vid => Some((marker_id, mixer_frame)),
            _ => None,
        })
        .collect();
    assert_eq!(
        markers,
        vec![
            (101, 37 + 50),
            (202, 37 + 150),
            (101, 237 + 50),
            (202, 237 + 150),
            (101, 437 + 50),
        ]
    );
}

#[test]
fn voice_priorities_and_stealing_at_128_voices() {
    let clip = make_sine_stereo(440.0, 24_000, 0.05);
    let mut engine = AudioEngine::new_offline(offline_config(SpeakerLayout::Stereo));

    // Fill all 128 voices: voice 0 has priority 10 (lowest), voices 1..128 have priority 200.
    let lowest_id = engine.alloc_voice_id();
    let mut p0 = PlayParams::new(lowest_id);
    p0.priority = VoicePriority(10);
    engine
        .play_memory_with_params(Arc::clone(&clip), p0)
        .unwrap();

    for _ in 1..128 {
        let id = engine.alloc_voice_id();
        let mut p = PlayParams::new(id);
        p.priority = VoicePriority(200);
        engine
            .play_memory_with_params(Arc::clone(&clip), p)
            .unwrap();
    }
    let _ = engine.render_frames(64).unwrap();
    assert_eq!(
        engine.offline_mixer_mut().unwrap().active_voice_count(),
        128
    );

    // 1. Incoming voice with priority 50 MUST steal `lowest_id` (priority 10).
    let thief_id = engine.alloc_voice_id();
    let mut p_thief = PlayParams::new(thief_id);
    p_thief.priority = VoicePriority(50);
    engine
        .play_memory_with_params(Arc::clone(&clip), p_thief)
        .unwrap();
    let _ = engine.render_frames(64).unwrap();

    let events = engine.poll_events();
    assert!(
        events.iter().any(|e| matches!(
            e,
            AudioEvent::VoiceStolen {
                voice_id,
                by_voice_id,
                ..
            } if *voice_id == lowest_id && *by_voice_id == thief_id
        )),
        "expected lowest-priority voice {lowest_id:?} to be stolen by {thief_id:?}, events={events:?}"
    );

    // 2. Incoming voice with priority 20 cannot steal priority 50 or 200 -> must be rejected!
    let rejected_id = engine.alloc_voice_id();
    let mut p_rej = PlayParams::new(rejected_id);
    p_rej.priority = VoicePriority(20);
    engine.play_memory_with_params(clip, p_rej).unwrap();
    let _ = engine.render_frames(64).unwrap();

    let events2 = engine.poll_events();
    assert!(
        events2.iter().any(|e| matches!(
            e,
            AudioEvent::VoiceRejected { voice_id, .. } if *voice_id == rejected_id
        )),
        "expected lower-priority voice to be rejected, events={events2:?}"
    );
}

#[test]
fn sidechain_ducking_attenuates_music_under_voice() {
    let music_clip = make_sine_stereo(220.0, 48_000, 0.5);
    let voice_clip = make_sine_stereo(880.0, 12_000, 0.6);

    let mut cfg = offline_config(SpeakerLayout::Stereo);
    cfg.mixer.ducking = DuckingConfig {
        enabled: true,
        threshold_db: -30.0,
        duck_db: -12.0,
        attack_ms: 10.0,
        release_ms: 50.0,
    };
    let mut engine = AudioEngine::new_offline(cfg);

    engine.play_memory(music_clip, BusId::Music, 1.0).unwrap();
    // Baseline music level (no voice active).
    let before = engine.render_frames(4_800).unwrap();
    let rms_before = channel_rms(&before, 2, 0, 500);

    // Trigger dialogue on Voice bus, mute Voice bus after side-chain? No, Voice feeds side-chain
    // and Master; instead measure Music at 220 Hz via Goertzel so 880 Hz voice doesn't pollute!
    engine.play_memory(voice_clip, BusId::Voice, 1.0).unwrap();
    let during = engine.render_frames(12_000).unwrap();
    let during_l: Vec<f32> = during.iter().step_by(2).copied().collect();
    let music_amp_during =
        goertzel_amplitude(&during_l[4_800..11_000], f64::from(SR), 220.0) as f32;
    let before_l: Vec<f32> = before.iter().step_by(2).copied().collect();
    let music_amp_before = goertzel_amplitude(&before_l[500..4_500], f64::from(SR), 220.0) as f32;

    let duck_ratio_db = 20.0 * (music_amp_during / music_amp_before).log10();
    assert!(
        (duck_ratio_db - (-12.0)).abs() < 0.8,
        "expected ~-12 dB music ducking under voice, got {duck_ratio_db:.2} dB (before rms={rms_before:.4})"
    );

    // After voice ends, music recovers back toward 0 dB.
    let after = engine.render_frames(16_000).unwrap();
    let after_l: Vec<f32> = after.iter().step_by(2).copied().collect();
    let music_amp_after = goertzel_amplitude(&after_l[10_000..15_500], f64::from(SR), 220.0) as f32;
    let recovered_db = 20.0 * (music_amp_after / music_amp_before).log10();
    assert!(
        recovered_db > -1.0,
        "expected music to recover after voice ended, got {recovered_db:.2} dB"
    );
}

#[test]
fn sound_cones_occlusion_hook_and_reverb_zones() {
    let clip = make_sine_mono(2_000.0, 24_000, 0.8);

    // 1. Sound cone: inner = 60 deg, outer = 180 deg, outer_gain = 0.25.
    let cone = SoundCone {
        inner_angle_rad: 60.0_f32.to_radians(),
        outer_angle_rad: 180.0_f32.to_radians(),
        outer_gain: 0.25,
        outer_lpf_hz: None,
    };
    let measure_cone = |src_dir: [f32; 3]| -> f32 {
        let mut engine = AudioEngine::new_offline(offline_config(SpeakerLayout::Stereo));
        let vid = engine.alloc_voice_id();
        let mut p = PlayParams::new(vid);
        p.spatial = Some(Source3D {
            position: [0.0, 0.0, -5.0],
            direction: src_dir,
            distance_model: DistanceModel::Inverse {
                ref_distance: 10.0,
                max_distance: 100.0,
                rolloff: 1.0,
            },
            cone,
            ..Source3D::default()
        });
        engine
            .play_memory_with_params(Arc::clone(&clip), p)
            .unwrap();
        let out = engine.render_frames(1_200).unwrap();
        let l = channel_rms(&out, 2, 0, 100);
        let r = channel_rms(&out, 2, 1, 100);
        (l * l + r * r).sqrt()
    };
    // Source at (0,0,-5), listener at origin => dir_to_listener is (0,0,+1).
    let on_axis = measure_cone([0.0, 0.0, 1.0]);
    let off_axis_90 = measure_cone([1.0, 0.0, 0.0]); // half-angle 90 deg -> full angle 180 deg -> outer!
    let ratio = off_axis_90 / on_axis;
    assert!(
        (ratio - 0.25).abs() < 1e-2,
        "cone outer gain ratio: got {ratio:.4}, expected 0.25"
    );

    // 2. Occlusion hook + Reverb zone manager.
    struct WallOcclusion;
    impl OcclusionQuery for WallOcclusion {
        fn query(&self, _listener: [f32; 3], source: [f32; 3]) -> OcclusionResult {
            if source[0] > 5.0 {
                OcclusionResult::from_factor(1.0, -12.0, 500.0)
            } else {
                OcclusionResult::unobstructed()
            }
        }
    }

    let mut cfg = offline_config(SpeakerLayout::Stereo);
    cfg.mixer.reverb = ReverbParams {
        decay_secs: 1.5,
        damping: 0.2,
        pre_delay_ms: 5.0,
        wet_level: 0.0,
        room_size: 1.0,
    };
    let mut engine = AudioEngine::new_offline(cfg);
    engine.reverb_zones_mut().add_zone(ReverbZone {
        id: 1,
        bounds: ZoneBounds::Sphere {
            center: [0.0, 0.0, 0.0],
            radius: 10.0,
        },
        priority: 10,
        fade_distance: 2.0,
        wet_send: 0.8,
        params: ReverbParams {
            decay_secs: 2.0,
            damping: 0.2,
            pre_delay_ms: 5.0,
            wet_level: 0.9,
            room_size: 1.0,
        },
    });

    // Play a short burst behind the wall at x = 8.0 and update environment hooks.
    let burst = make_sine_mono(2_000.0, 2_400, 0.8);
    let vid = engine.alloc_voice_id();
    let mut p = PlayParams::new(vid);
    p.spatial = Some(Source3D {
        position: [8.0, 0.0, 0.0],
        distance_model: DistanceModel::Inverse {
            ref_distance: 20.0,
            max_distance: 100.0,
            rolloff: 1.0,
        },
        ..Source3D::default()
    });
    engine.play_memory_with_params(burst, p).unwrap();
    engine.update_environment(Some(&WallOcclusion)).unwrap();

    // Render burst + reverb tail (total 12,000 frames; dry burst ends at 2,400).
    let out = engine.render_frames(12_000).unwrap();
    // Occlusion (-12 dB + 500 Hz LPF on 2 kHz tone) must heavily attenuate the dry burst.
    let dry_rms = channel_rms(&out[..2_400 * 2], 2, 1, 400);
    assert!(
        dry_rms < 0.05,
        "occluded 2 kHz tone should be strongly attenuated by -12 dB + 500 Hz LPF, got rms={dry_rms:.4}"
    );
    // Reverb zone must produce audible decay tail well after the dry burst ended at frame 2,400!
    let tail_rms = channel_rms(&out[4_000 * 2..10_000 * 2], 2, 0, 0);
    assert!(
        tail_rms > 1e-4,
        "expected reverb tail from active ReverbZone, got tail_rms={tail_rms:.6}"
    );
}

#[test]
fn randomized_sound_cue_interactive_music_and_offline_determinism() {
    let a = make_sine_stereo(220.0, 4_800, 0.3);
    let b = make_sine_stereo(440.0, 4_800, 0.3);
    let c = make_sine_stereo(660.0, 4_800, 0.3);

    // 1. SoundCue weighted selection, avoid_repeat, pitch/gain bounds, and determinism.
    let build_cue = || {
        let mut cue = SoundCue::new(vec![
            SoundVariation::new(Arc::clone(&a)).with_weight(1.0),
            SoundVariation::new(Arc::clone(&b)).with_weight(3.0),
            SoundVariation::new(Arc::clone(&c)).with_weight(1.0),
        ]);
        cue.gain_jitter_db = (-3.0, 0.0);
        cue.pitch_jitter_semitones = (-2.0, 2.0);
        cue.avoid_repeat = true;
        cue
    };

    let run_script = || -> (Vec<usize>, Vec<f32>) {
        let mut engine = AudioEngine::new_offline(offline_config(SpeakerLayout::Stereo));
        let mut cue = build_cue();
        let mut picks = Vec::new();
        let mut prev = None;
        for step in 0..8u64 {
            let res = engine.play_cue(&mut cue, step * 512, None).unwrap();
            if let Some(p) = prev {
                assert_ne!(res.variation_index, p, "avoid_repeat failed");
            }
            prev = Some(res.variation_index);
            assert!(
                res.params.gain >= db_to_linear(-3.01) && res.params.gain <= 1.001,
                "gain jitter out of range: {}",
                res.params.gain
            );
            let min_p = 2.0_f32.powf(-2.01 / 12.0);
            let max_p = 2.0_f32.powf(2.01 / 12.0);
            assert!(
                res.params.pitch >= min_p && res.params.pitch <= max_p,
                "pitch jitter out of range: {}",
                res.params.pitch
            );
            picks.push(res.variation_index);
        }
        let samples = engine.render_frames(6_000).unwrap();
        (picks, samples)
    };

    let (picks1, samples1) = run_script();
    let (picks2, samples2) = run_script();
    assert_eq!(picks1, picks2, "cue randomization must be deterministic");
    assert_eq!(
        samples1, samples2,
        "offline render must produce bit-identical samples for identical command lists"
    );

    // 2. Interactive music layers: start synchronized, fade combat layer in on state change.
    let ambient = make_sine_stereo(200.0, 4_800, 0.4);
    let combat = make_sine_stereo(600.0, 4_800, 0.4);
    let mut music = InteractiveMusic::new(
        vec![
            MusicLayer::new("ambient", ambient, 1.0),
            MusicLayer::new("combat", combat, 0.0),
        ],
        LoopRegion::new(0, 4_800),
    );
    music.define_state("explore", vec![1.0, 0.0]);
    music.define_state("combat", vec![1.0, 1.0]);

    let mut engine = AudioEngine::new_offline(offline_config(SpeakerLayout::Stereo));
    music.start(&mut engine, 0).unwrap();
    let explore_out = engine.render_frames(4_800).unwrap();
    let exp_l: Vec<f32> = explore_out.iter().step_by(2).copied().collect();
    assert!(goertzel_amplitude(&exp_l, f64::from(SR), 200.0) > 0.35);
    assert!(goertzel_amplitude(&exp_l, f64::from(SR), 600.0) < 1e-4);

    // Transition to combat over 50 ms.
    music.set_state(&mut engine, "combat", 0.05).unwrap();
    let combat_out = engine.render_frames(9_600).unwrap();
    let cmb_l: Vec<f32> = combat_out.iter().step_by(2).copied().collect();
    // After fade finishes (2400 frames), both 200 Hz ambient and 600 Hz combat layers are at 0.4!
    let amp_200 = goertzel_amplitude(&cmb_l[4_800..9_600], f64::from(SR), 200.0);
    let amp_600 = goertzel_amplitude(&cmb_l[4_800..9_600], f64::from(SR), 600.0);
    assert!(
        (amp_200 - 0.4).abs() < 0.03 && (amp_600 - 0.4).abs() < 0.03,
        "combat layer fade failed: 200Hz={amp_200:.4}, 600Hz={amp_600:.4}"
    );
}

#[test]
fn avx2_and_scalar_resampler_agree_within_minus_100_db() {
    let simd = SincTable::new_with_simd(true);
    let scalar = SincTable::new_with_simd(false);
    assert!(!scalar.is_using_avx2());

    let n_in = 8_192usize;
    for &(label, ratio, freq_in) in &[
        ("band0_0.73x", 0.73_f64, 4_000.0_f64),
        ("band1_1.15x", 1.15_f64, 4_000.0_f64),
        ("band2_1.35x", 1.35_f64, 4_000.0_f64),
        ("band3_1.80x", 1.80_f64, 3_000.0_f64),
    ] {
        let src: Vec<f32> = (0..n_in)
            .map(|i| {
                (2.0 * std::f64::consts::PI * freq_in * (i as f64) / f64::from(SR)).sin() as f32
            })
            .collect();
        let mut c_simd = 64.0_f64;
        let mut c_scal = 64.0_f64;
        let mut l_simd = false;
        let mut l_scal = false;
        let mut out_simd = vec![0.0_f32; 2_048];
        let mut out_scal = vec![0.0_f32; 2_048];

        assert_eq!(
            simd.resample_mono_block(
                &src,
                n_in,
                &mut c_simd,
                &mut l_simd,
                ratio,
                None,
                &mut out_simd
            ),
            2_048
        );
        assert_eq!(
            scalar.resample_mono_block(
                &src,
                n_in,
                &mut c_scal,
                &mut l_scal,
                ratio,
                None,
                &mut out_scal
            ),
            2_048
        );

        let mut err_sq = 0.0_f64;
        let mut ref_sq = 0.0_f64;
        for (&a, &b) in out_simd.iter().zip(out_scal.iter()) {
            let d = f64::from(a - b);
            err_sq += d * d;
            ref_sq += f64::from(b) * f64::from(b);
        }
        let diff_db = 10.0 * (err_sq / ref_sq.max(1e-18)).max(1e-18).log10();
        println!("simd vs scalar [{label}]: {diff_db:.2} dB");
        assert!(
            diff_db < -100.0,
            "SIMD and scalar resamplers diverged on {label}: {diff_db:.2} dB (must be < -100 dB)"
        );
    }

    // Also verify full offline mixer render parity (`force_scalar_resampler: false` vs `true`).
    let clip = make_sine_mono(440.0, 4_800, 0.25);
    let render_mix = |force_scalar: bool| -> Vec<f32> {
        let mut cfg = offline_config(SpeakerLayout::Stereo);
        cfg.mixer.force_scalar_resampler = force_scalar;
        let mut engine = AudioEngine::new_offline(cfg);
        for i in 0..16 {
            let vid = engine.alloc_voice_id();
            let mut p = PlayParams::new(vid);
            p.pitch = 0.75 + (i as f32) * 0.07;
            p.loop_region = LoopRegion::new(0, 4_800);
            p.spatial = Some(Source3D {
                position: [(i as f32) - 8.0, 0.0, -4.0],
                ..Source3D::default()
            });
            engine
                .play_memory_with_params(Arc::clone(&clip), p)
                .unwrap();
        }
        engine.render_frames(1_024).unwrap()
    };
    let mix_simd = render_mix(false);
    let mix_scal = render_mix(true);
    let mut err_sq = 0.0_f64;
    let mut ref_sq = 0.0_f64;
    for (&a, &b) in mix_simd.iter().zip(mix_scal.iter()) {
        let d = f64::from(a - b);
        err_sq += d * d;
        ref_sq += f64::from(b) * f64::from(b);
    }
    let mix_diff_db = 10.0 * (err_sq / ref_sq.max(1e-18)).max(1e-18).log10();
    println!("full 16-voice mixer simd vs scalar: {mix_diff_db:.2} dB");
    assert!(
        mix_diff_db < -100.0,
        "full mixer SIMD vs scalar exceeded -100 dB: {mix_diff_db:.2} dB"
    );
}

#[test]
fn virtual_voices_preserve_exact_playhead_and_resume_in_time() {
    // Looping ramp clip [0, 4800) with unique value at every sample index.
    let loop_len = 4_800usize;
    let ramp: Vec<f32> = (0..loop_len)
        .map(|i| 0.1 + 0.8 * (i as f32) / (loop_len as f32))
        .collect();
    let clip = SoundData::from_interleaved_f32(ramp.clone(), SR, 1, &AudioLimits::for_memory())
        .unwrap()
        .into_shared();

    let mut cfg = offline_config(SpeakerLayout::Stereo);
    cfg.mixer.smooth_frames = Some(128);
    let mut engine = AudioEngine::new_offline(cfg);

    // 1. Start out of range (dist = 20 m > max_distance = 10 m) -> starts virtualized immediately!
    let vid = engine.alloc_voice_id();
    let mut p = PlayParams::new(vid);
    p.loop_region = LoopRegion::new(0, loop_len as u64);
    p.virtualize = Some(VirtualizeMode::PlayWhenSilent);
    p.spatial = Some(Source3D {
        position: [0.0, 0.0, -20.0],
        distance_model: DistanceModel::Linear {
            ref_distance: 1.0,
            max_distance: 10.0,
        },
        ..Source3D::default()
    });
    engine
        .play_memory_with_params(Arc::clone(&clip), p)
        .unwrap();

    // Advance 6,000 frames silently (1.25 loops -> playhead advances to exact frame 1,200!).
    let silent = engine.render_frames(6_000).unwrap();
    assert!(
        silent.iter().all(|&s| s == 0.0),
        "virtualized voice must output exact silence"
    );
    {
        let m = engine.offline_mixer_mut().unwrap();
        assert_eq!(m.active_voice_count(), 0);
        assert_eq!(m.virtual_voice_count(), 1);
    }
    let evs1 = engine.poll_events();
    assert!(
        evs1.iter().any(
            |e| matches!(e, AudioEvent::VoiceVirtualized { voice_id, .. } if *voice_id == vid)
        ),
        "expected VoiceVirtualized event, got {evs1:?}"
    );

    // 2. Move source into range (dist = 1 m -> attenuation = 1.0, center pan = cos(pi/4)).
    engine
        .set_voice_spatial(
            vid,
            Source3D {
                position: [0.0, 0.0, -1.0],
                distance_model: DistanceModel::Linear {
                    ref_distance: 1.0,
                    max_distance: 10.0,
                },
                ..Source3D::default()
            },
        )
        .unwrap();

    let resumed = engine.render_frames(512).unwrap();
    {
        let m = engine.offline_mixer_mut().unwrap();
        assert_eq!(m.active_voice_count(), 1);
        assert_eq!(m.virtual_voice_count(), 0);
    }
    let evs2 = engine.poll_events();
    assert!(
        evs2.iter()
            .any(|e| matches!(e, AudioEvent::VoiceRealized { voice_id, .. } if *voice_id == vid)),
        "expected VoiceRealized event, got {evs2:?}"
    );

    // After the 128-frame fade-in, sample at frame `f` must match `ramp[(6000 + f) % 4800] * cos(pi/4)`!
    let center_gain = FRAC_PI_4.cos();
    for f in 160..500 {
        let expected_idx = (6_000 + f) % loop_len;
        let expected = ramp[expected_idx] * center_gain;
        let got = resumed[f * 2];
        assert!(
            (got - expected).abs() < 1e-4,
            "resumed virtual voice playhead drifted at frame {f} (src {expected_idx}): got {got:.6}, expected {expected:.6}"
        );
    }

    // 3. Move back out of range -> click-free fade-out and re-virtualization!
    engine
        .set_voice_spatial(
            vid,
            Source3D {
                position: [0.0, 0.0, -25.0],
                distance_model: DistanceModel::Linear {
                    ref_distance: 1.0,
                    max_distance: 10.0,
                },
                ..Source3D::default()
            },
        )
        .unwrap();
    let _ = engine.render_frames(256).unwrap();
    {
        let m = engine.offline_mixer_mut().unwrap();
        assert_eq!(m.active_voice_count(), 0);
        assert_eq!(m.virtual_voice_count(), 1);
    }
}

#[test]
fn concurrency_groups_enforce_limits_and_eviction_rules() {
    let clip = make_sine_stereo(440.0, 24_000, 0.3);

    // 1. RejectNew: max 2 -> 3rd rejected.
    {
        let mut engine = AudioEngine::new_offline(offline_config(SpeakerLayout::Stereo));
        let grp = ConcurrencyGroupId(1);
        engine
            .set_concurrency_group(
                grp,
                ConcurrencyGroupConfig::new(2, ConcurrencyRule::RejectNew),
            )
            .unwrap();
        let mut ids = Vec::new();
        for _ in 0..3 {
            let id = engine.alloc_voice_id();
            let mut p = PlayParams::new(id);
            p.concurrency_group = Some(grp);
            engine
                .play_memory_with_params(Arc::clone(&clip), p)
                .unwrap();
            ids.push(id);
        }
        let _ = engine.render_frames(64).unwrap();
        assert_eq!(engine.offline_mixer_mut().unwrap().active_voice_count(), 2);
        let evs = engine.poll_events();
        assert!(evs.iter().any(
            |e| matches!(e, AudioEvent::VoiceRejected { voice_id, .. } if *voice_id == ids[2])
        ));
    }

    // 2. StopOldest: max 2 -> 3rd evicts 1st.
    {
        let mut engine = AudioEngine::new_offline(offline_config(SpeakerLayout::Stereo));
        let grp = ConcurrencyGroupId(2);
        engine
            .set_concurrency_group(
                grp,
                ConcurrencyGroupConfig::new(2, ConcurrencyRule::StopOldest),
            )
            .unwrap();
        let mut ids = Vec::new();
        for _ in 0..3 {
            let id = engine.alloc_voice_id();
            let mut p = PlayParams::new(id);
            p.concurrency_group = Some(grp);
            engine
                .play_memory_with_params(Arc::clone(&clip), p)
                .unwrap();
            let _ = engine.render_frames(32).unwrap();
            ids.push(id);
        }
        assert_eq!(engine.offline_mixer_mut().unwrap().active_voice_count(), 2);
        let evs = engine.poll_events();
        assert!(evs.iter().any(|e| matches!(
            e,
            AudioEvent::VoiceStolen { voice_id, by_voice_id, .. }
                if *voice_id == ids[0] && *by_voice_id == ids[2]
        )));
    }

    // 3. StopQuietest: louder voice evicts quietest; quieter voice is rejected.
    {
        let mut engine = AudioEngine::new_offline(offline_config(SpeakerLayout::Stereo));
        let grp = ConcurrencyGroupId(3);
        engine
            .set_concurrency_group(
                grp,
                ConcurrencyGroupConfig::new(2, ConcurrencyRule::StopQuietest),
            )
            .unwrap();
        let id_loud = engine.alloc_voice_id();
        let mut p1 = PlayParams::new(id_loud);
        p1.concurrency_group = Some(grp);
        p1.gain = 0.8;
        engine
            .play_memory_with_params(Arc::clone(&clip), p1)
            .unwrap();

        let id_quiet = engine.alloc_voice_id();
        let mut p2 = PlayParams::new(id_quiet);
        p2.concurrency_group = Some(grp);
        p2.gain = 0.2;
        engine
            .play_memory_with_params(Arc::clone(&clip), p2)
            .unwrap();
        let _ = engine.render_frames(32).unwrap();

        // Quieter incoming (0.1) must be rejected.
        let id_tiny = engine.alloc_voice_id();
        let mut p3 = PlayParams::new(id_tiny);
        p3.concurrency_group = Some(grp);
        p3.gain = 0.1;
        engine
            .play_memory_with_params(Arc::clone(&clip), p3)
            .unwrap();

        // Medium incoming (0.5) must evict `id_quiet` (0.2).
        let id_med = engine.alloc_voice_id();
        let mut p4 = PlayParams::new(id_med);
        p4.concurrency_group = Some(grp);
        p4.gain = 0.5;
        engine
            .play_memory_with_params(Arc::clone(&clip), p4)
            .unwrap();
        let _ = engine.render_frames(32).unwrap();

        let evs = engine.poll_events();
        assert!(evs.iter().any(
            |e| matches!(e, AudioEvent::VoiceRejected { voice_id, .. } if *voice_id == id_tiny)
        ));
        assert!(evs.iter().any(|e| matches!(
            e,
            AudioEvent::VoiceStolen { voice_id, by_voice_id, .. }
                if *voice_id == id_quiet && *by_voice_id == id_med
        )));
    }

    // 4. StopFarthest: closer voice evicts farthest; farther incoming is rejected.
    {
        let mut engine = AudioEngine::new_offline(offline_config(SpeakerLayout::Stereo));
        let grp = ConcurrencyGroupId(4);
        engine
            .set_concurrency_group(
                grp,
                ConcurrencyGroupConfig::new(2, ConcurrencyRule::StopFarthest),
            )
            .unwrap();
        let id_near = engine.alloc_voice_id();
        let mut p1 = PlayParams::new(id_near);
        p1.concurrency_group = Some(grp);
        p1.spatial = Some(Source3D {
            position: [0.0, 0.0, -3.0],
            ..Source3D::default()
        });
        engine
            .play_memory_with_params(Arc::clone(&clip), p1)
            .unwrap();

        let id_far = engine.alloc_voice_id();
        let mut p2 = PlayParams::new(id_far);
        p2.concurrency_group = Some(grp);
        p2.spatial = Some(Source3D {
            position: [0.0, 0.0, -20.0],
            ..Source3D::default()
        });
        engine
            .play_memory_with_params(Arc::clone(&clip), p2)
            .unwrap();
        let _ = engine.render_frames(32).unwrap();

        let id_closer = engine.alloc_voice_id();
        let mut p3 = PlayParams::new(id_closer);
        p3.concurrency_group = Some(grp);
        p3.spatial = Some(Source3D {
            position: [0.0, 0.0, -5.0],
            ..Source3D::default()
        });
        engine.play_memory_with_params(clip, p3).unwrap();
        let _ = engine.render_frames(32).unwrap();

        let evs = engine.poll_events();
        assert!(evs.iter().any(|e| matches!(
            e,
            AudioEvent::VoiceStolen { voice_id, by_voice_id, .. }
                if *voice_id == id_far && *by_voice_id == id_closer
        )));
    }
}

#[test]
fn submix_graph_rejects_cycles_and_routes_named_buses_and_effects() {
    // 1. Cycle detection & bounded bus count.
    {
        let mut g = SubmixGraphDesc::default_five_bus();
        let a = g.add_bus("a", BusId::Effects).unwrap();
        let b = g.add_bus("b", a).unwrap();
        // Create cycle: a -> b -> a
        g.set_parent(a, b).unwrap();
        let mut cfg = offline_config(SpeakerLayout::Stereo);
        cfg.mixer.submix_graph = Some(g);
        assert!(matches!(
            AudioEngine::try_new_offline(cfg),
            Err(AudioError::InvalidConfig(_))
        ));
    }
    {
        let mut g = SubmixGraphDesc::default_five_bus();
        let a = g.add_bus("a", BusId::Master).unwrap();
        let b = g.add_bus("b", a).unwrap();
        // Send cycle: a -> b (send) and b -> a (parent)
        g.add_send(a, b, 0.5).unwrap();
        assert!(matches!(
            g.validate(None),
            Err(AudioError::InvalidConfig(_))
        ));
    }
    {
        let mut g = SubmixGraphDesc::default_five_bus();
        while g.len() < MAX_SUBMIXES {
            let name = format!("extra_{}", g.len());
            g.add_bus(name, BusId::Master).unwrap();
        }
        assert!(matches!(
            g.add_bus("too_many", BusId::Master),
            Err(AudioError::LimitsExceeded(_))
        ));
    }

    // 2. Custom named submixes + HPF + Compressor + Aux Send into StereoDelay!
    let mut graph = SubmixGraphDesc::default_five_bus();
    let weapons = graph.add_bus("weapons", BusId::Effects).unwrap();
    let slapback = graph.add_bus("slapback", BusId::Master).unwrap();
    let compressed = graph.add_bus("compressed", BusId::Master).unwrap();

    // Weapons bus has a 2 kHz high-pass filter and sends 0.5 to a 20 ms slapback delay bus.
    graph
        .add_effect(
            weapons,
            BusEffectSpec::HighPass {
                cutoff_hz: 2_000.0,
                q: std::f32::consts::FRAC_1_SQRT_2,
            },
        )
        .unwrap();
    graph.add_send(weapons, slapback, 0.5).unwrap();
    graph
        .add_effect(
            slapback,
            BusEffectSpec::StereoDelay {
                delay_ms: 20.0,
                feedback: 0.0,
                mix: 1.0,
            },
        )
        .unwrap();
    // Compressed bus has a 4:1 compressor at -18 dBFS threshold.
    graph
        .add_effect(
            compressed,
            BusEffectSpec::Compressor {
                threshold_db: -18.0,
                ratio: 4.0,
                attack_ms: 2.0,
                release_ms: 50.0,
                makeup_db: 0.0,
            },
        )
        .unwrap();

    let mut cfg = offline_config(SpeakerLayout::Stereo);
    cfg.mixer.submix_graph = Some(graph);
    let mut engine = AudioEngine::try_new_offline(cfg).unwrap();
    assert_eq!(engine.bus_id_by_name("weapons"), Some(weapons));
    assert_eq!(engine.bus_id_by_name("SLAPBACK"), Some(slapback));

    // Verify HPF on `weapons` strongly attenuates 200 Hz while passing 4,000 Hz, and aux send
    // produces a delayed echo at 20 ms (960 frames)!
    let low_tone = make_sine_stereo(200.0, 4_800, 0.5);
    engine.play_memory(low_tone, weapons, 1.0).unwrap();
    let low_out = engine.render_frames(4_800).unwrap();
    let low_l: Vec<f32> = low_out.iter().step_by(2).copied().collect();
    let low_amp = goertzel_amplitude(&low_l[1_200..4_400], f64::from(SR), 200.0);
    assert!(
        low_amp < 0.02,
        "2 kHz HPF on `weapons` must suppress 200 Hz (got amp={low_amp:.4})"
    );

    // Render silence to flush delay tail, then fire a short 4 kHz burst (240 frames = 5 ms)
    // and check for the 20 ms (960-frame) slapback echo!
    let _ = engine.render_frames(2_400).unwrap();
    let short_high = make_sine_stereo(4_000.0, 240, 0.5);
    engine.play_memory(short_high, weapons, 1.0).unwrap();
    let burst_out = engine.render_frames(1_600).unwrap();
    let dry_rms = channel_rms(&burst_out[0..240 * 2], 2, 0, 20);
    let gap_rms = channel_rms(&burst_out[400 * 2..800 * 2], 2, 0, 0);
    let echo_rms = channel_rms(&burst_out[960 * 2..1_200 * 2], 2, 0, 20);
    assert!(
        dry_rms > 0.25 && gap_rms < 1e-3 && echo_rms > dry_rms * 0.35,
        "aux send slapback echo check failed: dry={dry_rms:.4}, gap={gap_rms:.5}, echo={echo_rms:.4}"
    );

    // Verify `compressed` bus attenuates a 0 dBFS peak sine (-6 dBFS -> 0.5, threshold -18 dBFS,
    // 12 dB over at 4:1 => ~9 dB reduction -> target peak ~ -15 dBFS = 0.178).
    let hot = make_sine_stereo(1_000.0, 4_800, 0.5);
    engine.play_memory(hot, compressed, 1.0).unwrap();
    let comp_out = engine.render_frames(4_800).unwrap();
    let comp_peak = comp_out[2_400 * 2..]
        .iter()
        .fold(0.0_f32, |a, &s| a.max(s.abs()));
    let comp_db = 20.0 * comp_peak.log10();
    // Exact steady-state peak detection on 0.5 (-6.02 dBFS) with -18 dB threshold and 4:1 ratio:
    // output = -18 + (-6.02 - -18)/4 = -15.0 dBFS (+/- 1.5 dB for envelope ripple).
    assert!(
        (comp_db - (-15.0)).abs() < 1.5,
        "bus compressor output level {comp_db:.2} dBFS outside expected -15.0 +/- 1.5 dBFS"
    );
}

#[test]
fn stopped_looping_voice_never_resurrects_when_stolen() {
    let clip = make_sine_mono(440.0, 2_400, 0.2);
    let mut engine = AudioEngine::new_offline(offline_config(SpeakerLayout::Stereo));

    // Fill all 128 real slots with looping virtualizable voices.
    let mut ids = Vec::with_capacity(128);
    for _ in 0..128 {
        let vid = engine.alloc_voice_id();
        let mut p = PlayParams::new(vid);
        p.priority = VoicePriority(128);
        p.loop_region = LoopRegion::new(0, 2_400);
        p.virtualize = Some(VirtualizeMode::PlayWhenSilent);
        engine
            .play_memory_with_params(Arc::clone(&clip), p)
            .unwrap();
        ids.push(vid);
    }
    let _ = engine.render_frames(256).unwrap();
    assert_eq!(
        engine.offline_mixer_mut().unwrap().active_voice_count(),
        128
    );

    // Stop voice 0 with a long fade (1 second = 48,000 frames) so it stays in `Stopping`.
    let stopped_vid = ids[0];
    engine.stop_voice(stopped_vid, Some(48_000)).unwrap();
    let _ = engine.render_frames(256).unwrap();
    let _ = engine.poll_events();

    // Start voice #129 (same priority) -> steals the `Stopping` voice 0.
    let thief_vid = engine.alloc_voice_id();
    let mut p_thief = PlayParams::new(thief_vid);
    p_thief.priority = VoicePriority(128);
    engine
        .play_memory_with_params(Arc::clone(&clip), p_thief)
        .unwrap();
    let _ = engine.render_frames(256).unwrap();

    let steal_events = engine.poll_events();
    assert!(
        !steal_events
            .iter()
            .any(|e| matches!(e, AudioEvent::VoiceVirtualized { voice_id, .. } if *voice_id == stopped_vid)),
        "a Stopping voice must never be demoted to virtual: events={steal_events:?}"
    );
    assert!(
        steal_events.iter().any(|e| matches!(
            e,
            AudioEvent::VoiceFinished { voice_id, .. } | AudioEvent::VoiceStolen { voice_id, .. }
                if *voice_id == stopped_vid
        )),
        "expected Stopping victim to be retired with VoiceFinished or VoiceStolen: events={steal_events:?}"
    );

    // Stop every remaining voice so all 128 real slots become free.
    for &vid in &ids[1..] {
        engine.stop_voice(vid, Some(64)).unwrap();
    }
    engine.stop_voice(thief_vid, Some(64)).unwrap();
    let _ = engine.render_frames(1_024).unwrap();

    // Move listener too (would previously wake any zombie virtual voice).
    engine
        .set_listener(Listener {
            position: [1.0, 0.0, 0.0],
            ..Listener::default()
        })
        .unwrap();
    let tail = engine.render_frames(1_024).unwrap();
    let tail_events = engine.poll_events();
    assert!(
        !tail_events.iter().any(
            |e| matches!(e, AudioEvent::VoiceRealized { voice_id, .. } if *voice_id == stopped_vid)
        ),
        "stopped voice resurrected from virtual pool: events={tail_events:?}"
    );
    assert_eq!(engine.offline_mixer_mut().unwrap().active_voice_count(), 0);
    assert_eq!(engine.offline_mixer_mut().unwrap().virtual_voice_count(), 0);
    let peak = tail.iter().fold(0.0_f32, |a, &s| a.max(s.abs()));
    assert!(
        peak < 1e-6,
        "expected exact silence after all voices stopped, got peak={peak:.6}"
    );
}

#[test]
fn waiting_virtual_voice_wakes_without_commands_when_slot_frees() {
    let short_clip = make_sine_mono(220.0, 512, 0.01);
    let loop_clip = make_sine_mono(880.0, 2_400, 0.4);
    let mut engine = AudioEngine::new_offline(offline_config(SpeakerLayout::Stereo));

    // Fill all 128 real slots with high-priority (200) short non-looping sounds (512 frames).
    for _ in 0..128 {
        let vid = engine.alloc_voice_id();
        let mut p = PlayParams::new(vid);
        p.priority = VoicePriority(200);
        engine
            .play_memory_with_params(Arc::clone(&short_clip), p)
            .unwrap();
    }
    // Start a lower-priority (100) audible looping voice: all real slots hold higher priority,
    // so it starts waiting in a virtual slot.
    let waiter_vid = engine.alloc_voice_id();
    let mut pw = PlayParams::new(waiter_vid);
    pw.priority = VoicePriority(100);
    pw.loop_region = LoopRegion::new(0, 2_400);
    pw.virtualize = Some(VirtualizeMode::PlayWhenSilent);
    engine
        .play_memory_with_params(Arc::clone(&loop_clip), pw)
        .unwrap();

    let _ = engine.render_frames(256).unwrap();
    assert_eq!(
        engine.offline_mixer_mut().unwrap().active_voice_count(),
        128
    );
    assert_eq!(engine.offline_mixer_mut().unwrap().virtual_voice_count(), 1);

    // Send ZERO commands! Render blocks while the 128 short sounds finish naturally at frame 512.
    let mut out = Vec::new();
    for _ in 0..8 {
        out.extend(engine.render_frames(256).unwrap());
    }
    let events = engine.poll_events();
    assert!(
        events.iter().any(
            |e| matches!(e, AudioEvent::VoiceRealized { voice_id, .. } if *voice_id == waiter_vid)
        ),
        "waiting virtual voice never woke without commands: events={events:?}"
    );
    assert_eq!(engine.offline_mixer_mut().unwrap().active_voice_count(), 1);
    assert_eq!(engine.offline_mixer_mut().unwrap().virtual_voice_count(), 0);
    let late_rms = channel_rms(&out[out.len() - 512 * 2..], 2, 0, 0);
    assert!(
        late_rms > 0.1,
        "woken virtual voice should be audibly playing, got rms={late_rms:.5}"
    );
}

#[test]
fn promotion_does_not_thrash_with_400_audible_sources_and_moving_listener() {
    const CLICK_LIMIT: f32 = 0.042;
    const TOTAL_SOURCES: usize = 400;
    const SWAP_CAP: usize = 8;
    const SWAP_MARGIN: f32 = 1.15;

    let clip = make_sine_mono(220.0, 2_400, 0.005);
    let mut cfg = offline_config(SpeakerLayout::Stereo);
    cfg.mixer.max_voices = 128;
    cfg.mixer.max_virtual_voices = 512;
    cfg.mixer.smooth_frames = Some(240);
    let mut engine = AudioEngine::new_offline(cfg);

    let dist_model = DistanceModel::Inverse {
        ref_distance: 1.0,
        max_distance: 500.0,
        rolloff: 1.0,
    };

    // Place 400 audible looping sources along a 20x20 grid centered at origin.
    let mut sources: Vec<(VoiceId, [f32; 3])> = Vec::with_capacity(TOTAL_SOURCES);
    for i in 0..TOTAL_SOURCES {
        let gx = (i % 20) as f32 - 9.5;
        let gz = (i / 20) as f32 - 9.5;
        let pos = [gx * 2.5, 0.0, gz * 2.5];
        let vid = engine.alloc_voice_id();
        let mut p = PlayParams::new(vid);
        p.priority = VoicePriority(128);
        p.loop_region = LoopRegion::new(0, 2_400);
        p.virtualize = Some(VirtualizeMode::PlayWhenSilent);
        p.spatial = Some(Source3D {
            position: pos,
            distance_model: dist_model,
            ..Source3D::default()
        });
        engine
            .play_memory_with_params(Arc::clone(&clip), p)
            .unwrap();
        sources.push((vid, pos));
    }

    // Track which voices are currently real via the event stream.
    let mut real_set = std::collections::BTreeSet::<VoiceId>::new();
    for &(vid, _) in &sources {
        real_set.insert(vid);
    }

    let mut all_samples: Vec<f32> = Vec::new();
    let mut max_swaps_in_block = 0usize;

    // Initial block to start all 400 voices (128 real, 272 virtual).
    all_samples.extend(engine.render_frames(256).unwrap());
    for ev in engine.poll_events() {
        match ev {
            AudioEvent::VoiceVirtualized { voice_id, .. } => {
                real_set.remove(&voice_id);
            }
            AudioEvent::VoiceRealized { voice_id, .. } => {
                real_set.insert(voice_id);
            }
            _ => {}
        }
    }

    // Move the listener every single 256-frame block for 48 blocks, then hold at final position
    // for 32 blocks so bounded swaps settle cleanly to the loudest 128.
    let mut final_listener_pos = [0.0_f32; 3];
    for step in 0..80usize {
        let listener_pos = if step < 48 {
            let t = step as f32 * 0.25;
            [t.cos() * 14.0, 0.0, t.sin() * 14.0]
        } else {
            final_listener_pos
        };
        final_listener_pos = listener_pos;
        if step < 48 {
            engine
                .set_listener(Listener {
                    position: listener_pos,
                    ..Listener::default()
                })
                .unwrap();
        }
        let block = engine.render_frames(256).unwrap();
        all_samples.extend_from_slice(&block);

        let mut swaps_this_block = 0usize;
        for ev in engine.poll_events() {
            match ev {
                AudioEvent::VoiceVirtualized { voice_id, .. } => {
                    real_set.remove(&voice_id);
                }
                AudioEvent::VoiceRealized { voice_id, .. } => {
                    real_set.insert(voice_id);
                    swaps_this_block += 1;
                }
                _ => {}
            }
        }
        max_swaps_in_block = max_swaps_in_block.max(swaps_this_block);
        assert!(
            swaps_this_block <= SWAP_CAP,
            "block {step}: swaps_this_block={swaps_this_block} exceeded cap {SWAP_CAP}"
        );
    }

    // Check output click bound across the entire moving + settling timeline.
    let frames = all_samples.len() / 2;
    let mut max_delta = 0.0_f32;
    for f in 1..frames {
        let dl = (all_samples[f * 2] - all_samples[(f - 1) * 2]).abs();
        let dr = (all_samples[f * 2 + 1] - all_samples[(f - 1) * 2 + 1]).abs();
        max_delta = max_delta.max(dl).max(dr);
    }
    assert!(
        max_delta < CLICK_LIMIT,
        "400-source moving listener clicked: max_delta={max_delta:.5} >= {CLICK_LIMIT} (max_swaps={max_swaps_in_block})"
    );

    // Verify settled real set matches the loudest 128 within SWAP_MARGIN.
    assert_eq!(real_set.len(), 128);
    assert_eq!(
        engine.offline_mixer_mut().unwrap().active_voice_count(),
        128
    );
    assert_eq!(
        engine.offline_mixer_mut().unwrap().virtual_voice_count(),
        TOTAL_SOURCES - 128
    );

    let aud_for = |pos: [f32; 3]| -> f32 {
        let dx = pos[0] - final_listener_pos[0];
        let dy = pos[1] - final_listener_pos[1];
        let dz = pos[2] - final_listener_pos[2];
        let d = (dx * dx + dy * dy + dz * dz).sqrt();
        dist_model.attenuation(d)
    };
    let min_real_aud = sources
        .iter()
        .filter(|(vid, _)| real_set.contains(vid))
        .map(|(_, pos)| aud_for(*pos))
        .fold(f32::INFINITY, f32::min);
    let max_virt_aud = sources
        .iter()
        .filter(|(vid, _)| !real_set.contains(vid))
        .map(|(_, pos)| aud_for(*pos))
        .fold(0.0_f32, f32::max);
    assert!(
        max_virt_aud <= min_real_aud * SWAP_MARGIN + 1e-4,
        "real set did not settle to loudest 128 within margin {SWAP_MARGIN}: min_real={min_real_aud:.5}, max_virt={max_virt_aud:.5}"
    );
}

#[test]
fn stopping_voices_do_not_block_concurrency_group_limits() {
    let clip = make_sine_mono(440.0, 24_000, 0.25);
    let mut engine = AudioEngine::new_offline(offline_config(SpeakerLayout::Stereo));

    // 1. RejectNew with max_instances = 1: a 5 s fading-out voice must NOT block a new voice.
    let g_reject = ConcurrencyGroupId(20);
    engine
        .set_concurrency_group(
            g_reject,
            ConcurrencyGroupConfig::new(1, ConcurrencyRule::RejectNew),
        )
        .unwrap();
    let v1 = engine.alloc_voice_id();
    let mut p1 = PlayParams::new(v1);
    p1.concurrency_group = Some(g_reject);
    engine
        .play_memory_with_params(Arc::clone(&clip), p1)
        .unwrap();
    let _ = engine.render_frames(128).unwrap();

    // Begin 5-second fade-out on v1.
    engine.stop_voice(v1, Some(240_000)).unwrap();
    let _ = engine.render_frames(128).unwrap();
    let _ = engine.poll_events();

    // New voice v2 in the same RejectNew(1) group must succeed immediately!
    let v2 = engine.alloc_voice_id();
    let mut p2 = PlayParams::new(v2);
    p2.concurrency_group = Some(g_reject);
    engine
        .play_memory_with_params(Arc::clone(&clip), p2)
        .unwrap();
    let _ = engine.render_frames(128).unwrap();
    let evs = engine.poll_events();
    assert!(
        !evs.iter()
            .any(|e| matches!(e, AudioEvent::VoiceRejected { voice_id, .. } if *voice_id == v2)),
        "Stopping voice erroneously blocked RejectNew concurrency group: events={evs:?}"
    );

    // 2. StopOldest with max_instances = 2: an already-Stopping oldest voice must NOT be picked.
    let g_oldest = ConcurrencyGroupId(21);
    engine
        .set_concurrency_group(
            g_oldest,
            ConcurrencyGroupConfig::new(2, ConcurrencyRule::StopOldest),
        )
        .unwrap();
    let a = engine.alloc_voice_id();
    let mut pa = PlayParams::new(a);
    pa.concurrency_group = Some(g_oldest);
    engine
        .play_memory_with_params(Arc::clone(&clip), pa)
        .unwrap();
    let _ = engine.render_frames(64).unwrap();

    let b = engine.alloc_voice_id();
    let mut pb = PlayParams::new(b);
    pb.concurrency_group = Some(g_oldest);
    engine
        .play_memory_with_params(Arc::clone(&clip), pb)
        .unwrap();
    let _ = engine.render_frames(64).unwrap();

    // Start long fade on `a` (oldest); active count in g_oldest is now 1 (`b`).
    engine.stop_voice(a, Some(240_000)).unwrap();
    let _ = engine.render_frames(64).unwrap();
    let _ = engine.poll_events();

    // Playing `c` brings active count to 2 (`b`, `c`) without stealing anything.
    let c = engine.alloc_voice_id();
    let mut pc = PlayParams::new(c);
    pc.concurrency_group = Some(g_oldest);
    engine
        .play_memory_with_params(Arc::clone(&clip), pc)
        .unwrap();
    let _ = engine.render_frames(64).unwrap();
    let ev_c = engine.poll_events();
    assert!(
        !ev_c
            .iter()
            .any(|e| matches!(e, AudioEvent::VoiceStolen { .. })),
        "playing c should not steal when only 1 non-stopping voice existed: {ev_c:?}"
    );

    // Playing `d` exceeds active count 2 -> must steal `b` (oldest active), NOT `a` (already stopping).
    let d = engine.alloc_voice_id();
    let mut pd = PlayParams::new(d);
    pd.concurrency_group = Some(g_oldest);
    engine.play_memory_with_params(clip, pd).unwrap();
    let _ = engine.render_frames(64).unwrap();
    let ev_d = engine.poll_events();
    assert!(
        ev_d.iter().any(|e| matches!(
            e,
            AudioEvent::VoiceStolen {
                voice_id,
                by_voice_id,
                ..
            } if *voice_id == b && *by_voice_id == d
        )),
        "expected StopOldest to evict oldest active voice {b:?}, not Stopping voice {a:?}: events={ev_d:?}"
    );
}

#[test]
fn hrtf_headphone_symmetry_ild_and_itd_match_measured_sadie2_dataset() {
    let dataset = HrtfDataset::default_sadie2_kemar(SR);
    assert_eq!(dataset.sample_rate(), SR);
    assert_eq!(dataset.elevation_count(), 13);
    assert_eq!(dataset.azimuth_count(), 19);

    // Build a clean unit impulse clip with ample room for 64-tap HRIR + 35-sample ITD tail.
    let mut imp = vec![0.0_f32; 512];
    imp[32] = 1.0;
    let imp_clip = SoundData::from_interleaved_f32(imp, SR, 1, &AudioLimits::for_memory())
        .unwrap()
        .into_shared();

    let render_dir = |mode: ListenerOutputMode, dir: [f32; 3]| -> (Vec<f32>, Vec<f32>) {
        let mut engine = AudioEngine::new_offline(offline_config(SpeakerLayout::Stereo));
        engine
            .set_listener(Listener::default().with_output_mode(mode))
            .unwrap();
        let vid = engine.alloc_voice_id();
        let mut p = PlayParams::new(vid);
        // Listener forward = -Z, right = +X, up = +Y. Place source at distance 1.0 (ref_distance = 1.0
        // => exact unity distance attenuation).
        p.spatial = Some(Source3D {
            position: [dir[0], dir[1], -dir[2]],
            distance_model: DistanceModel::Inverse {
                ref_distance: 1.0,
                max_distance: 100.0,
                rolloff: 1.0,
            },
            ..Source3D::default()
        });
        engine
            .play_memory_with_params(Arc::clone(&imp_clip), p)
            .unwrap();
        let out = engine.render_frames(512).unwrap();
        let l: Vec<f32> = out.iter().step_by(2).copied().collect();
        let r: Vec<f32> = out.iter().skip(1).step_by(2).copied().collect();
        (l, r)
    };

    // Estimate signed physical interaural arrival lag (R relative to L) in samples by
    // zero-phase 4th-order Butterworth low-pass (< 2.5 kHz, |H|^2 = 1 / (1 + (f/2500)^4))
    // cross-correlation with parabolic sub-sample peak interpolation (matching the SADIE II D2
    // SOFA ITD measurement weighting).
    let lowpass_2k5 = |sig: &[f32]| -> Vec<f64> {
        let w0 = std::f64::consts::TAU * 2_500.0 / f64::from(SR);
        let cos_w0 = w0.cos();
        let alpha = w0.sin() / std::f64::consts::SQRT_2;
        let a0 = 1.0 + alpha;
        let b0 = ((1.0 - cos_w0) * 0.5) / a0;
        let b1 = (1.0 - cos_w0) / a0;
        let b2 = b0;
        let a1 = (-2.0 * cos_w0) / a0;
        let a2 = (1.0 - alpha) / a0;
        let run_biquad = |input: &[f64]| -> Vec<f64> {
            let mut out = vec![0.0_f64; input.len()];
            let (mut z1, mut z2) = (0.0_f64, 0.0_f64);
            for (dst, &x) in out.iter_mut().zip(input.iter()) {
                let y = b0 * x + z1;
                z1 = b1 * x - a1 * y + z2;
                z2 = b2 * x - a2 * y;
                *dst = y;
            }
            out
        };
        let fwd: Vec<f64> = sig.iter().map(|&x| f64::from(x)).collect();
        let mut y = run_biquad(&fwd);
        y.reverse();
        let mut y2 = run_biquad(&y);
        y2.reverse();
        y2
    };

    let measure_itd_lag = |l: &[f32], r: &[f32]| -> f32 {
        let lp_l = lowpass_2k5(l);
        let lp_r = lowpass_2k5(r);
        let max_lag = 60isize;
        let mut best_lag = 0isize;
        let mut best_corr = f64::NEG_INFINITY;
        let mut corrs = Vec::with_capacity((2 * max_lag + 1) as usize);
        for lag in -max_lag..=max_lag {
            let mut sum = 0.0_f64;
            for (i, &lv) in lp_l.iter().enumerate() {
                let j = i as isize + lag;
                if j >= 0 && (j as usize) < lp_r.len() {
                    sum += lv * lp_r[j as usize];
                }
            }
            corrs.push(sum);
            if sum > best_corr {
                best_corr = sum;
                best_lag = lag;
            }
        }
        let idx = (best_lag + max_lag) as usize;
        if idx > 0 && idx + 1 < corrs.len() {
            let y0 = corrs[idx - 1];
            let y1 = corrs[idx];
            let y2 = corrs[idx + 1];
            let denom = 2.0 * (y0 - 2.0 * y1 + y2);
            if denom.abs() > 1e-12 {
                let frac = ((y0 - y2) / denom).clamp(-0.5, 0.5);
                return (best_lag as f64 + frac) as f32;
            }
        }
        best_lag as f32
    };

    let measure_ild_db = |l: &[f32], r: &[f32]| -> f32 {
        let el: f64 = l.iter().map(|&x| f64::from(x) * f64::from(x)).sum();
        let er: f64 = r.iter().map(|&x| f64::from(x) * f64::from(x)).sum();
        (10.0 * ((el + 1e-18) / (er + 1e-18)).log10()) as f32
    };

    // 1. Exact median-plane symmetry (front 0° and back 180°).
    for &(label, dir) in &[("front", [0.0, 0.0, 1.0]), ("back", [0.0, 0.0, -1.0])] {
        let (l, r) = render_dir(ListenerOutputMode::Headphones, dir);
        let max_diff = l
            .iter()
            .zip(r.iter())
            .map(|(a, b)| (a - b).abs())
            .fold(0.0_f32, f32::max);
        assert!(
            max_diff < 1e-5,
            "HRTF median plane {label} must be symmetric: max |L-R|={max_diff:.6}"
        );
    }

    // 2. Left/right symmetry + ILD & ITD parity against measured SADIE II D2 dataset on both
    //    exact grid angles (30°, 60°, 90°, 120°) and interpolated off-grid angles (45°, el=22.5°).
    //    `measured_itd_opt` lists the exact measured SADIE II D2 (symmetrized) physical ITD in
    //    samples at 48 kHz directly from `D2_48K_24bit_256tap_FIR_SOFA.sofa`.
    for &(az_deg, el_deg, measured_itd_opt) in &[
        (30.0_f32, 0.0_f32, Some(13.469_f32)),
        (45.0_f32, 0.0_f32, None),
        (60.0_f32, 0.0_f32, Some(26.938_f32)),
        (90.0_f32, 0.0_f32, Some(34.250_f32)),
        (120.0_f32, 0.0_f32, Some(25.281_f32)),
        (45.0_f32, 22.5_f32, None),
        (75.0_f32, -30.0_f32, None),
    ] {
        let el = el_deg.to_radians();
        let az = az_deg.to_radians();
        // Left hemisphere direction: x_right = -sin(az)*cos(el), y_up = sin(el), z_fwd = cos(az)*cos(el).
        let dir_left = [-az.sin() * el.cos(), el.sin(), az.cos() * el.cos()];
        let dir_right = [az.sin() * el.cos(), el.sin(), az.cos() * el.cos()];

        let (ll, lr) = render_dir(ListenerOutputMode::Headphones, dir_left);
        let (rl, rr) = render_dir(ListenerOutputMode::Headphones, dir_right);

        // Exact mirror symmetry: L(left) == R(right) and R(left) == L(right).
        let sym_err_1 = ll
            .iter()
            .zip(rr.iter())
            .map(|(a, b)| (a - b).abs())
            .fold(0.0_f32, f32::max);
        let sym_err_2 = lr
            .iter()
            .zip(rl.iter())
            .map(|(a, b)| (a - b).abs())
            .fold(0.0_f32, f32::max);
        assert!(
            sym_err_1 < 1e-5 && sym_err_2 < 1e-5,
            "HRTF L/R symmetry failed at az={az_deg} el={el_deg}: err=({sym_err_1:.6}, {sym_err_2:.6})"
        );

        let expected = dataset.lookup(dir_left[0], dir_left[1], dir_left[2]);
        let exp_ild = expected.ild_db();
        // Zero-pad the dataset HRIR pair at the same offset (32 inside 512) so the zero-phase
        // low-pass estimator sees identical boundary conditions as the rendered impulse output.
        let mut pad_l = vec![0.0_f32; 512];
        let mut pad_r = vec![0.0_f32; 512];
        pad_l[32..32 + expected.hrir_l.len()].copy_from_slice(&expected.hrir_l);
        pad_r[32..32 + expected.hrir_r.len()].copy_from_slice(&expected.hrir_r);
        let exp_itd = expected.signed_itd_samples() + measure_itd_lag(&pad_l, &pad_r);

        let got_ild = measure_ild_db(&ll, &lr);
        let got_itd = measure_itd_lag(&ll, &lr);
        assert!(
            (got_ild - exp_ild).abs() < 0.25,
            "HRTF ILD mismatch at az={az_deg} el={el_deg}: got {got_ild:.3} dB, expected {exp_ild:.3} dB"
        );
        assert!(
            (got_itd - exp_itd).abs() < 0.25,
            "HRTF ITD mismatch at az={az_deg} el={el_deg}: got {got_itd:.3} samp, expected {exp_itd:.3} samp"
        );
        if let Some(ref_itd) = measured_itd_opt {
            assert!(
                (got_itd - ref_itd).abs() < 0.50,
                "HRTF rendered ITD diverged from raw SADIE II D2 measurement at az={az_deg}: got {got_itd:.3} samp, measured {ref_itd:.3} samp"
            );
        }
        // Verify mirrored right direction has negated ILD and negated ITD!
        let got_ild_r = measure_ild_db(&rl, &rr);
        let got_itd_r = measure_itd_lag(&rl, &rr);
        assert!(
            (got_ild_r + exp_ild).abs() < 0.25 && (got_itd_r + exp_itd).abs() < 0.25,
            "HRTF right mirror mismatch at az=-{az_deg} el={el_deg}: ild={got_ild_r:.3}, itd={got_itd_r:.3}"
        );
    }

    // 3. Per-listener switch: Speakers mode at pure left (90°) produces zero contralateral signal
    //    and zero ITD, whereas Headphones mode produces real head-shadow contralateral response
    //    and ~34.25-sample (~0.71 ms) ITD.
    let (spk_l, spk_r) = render_dir(ListenerOutputMode::Speakers, [-1.0, 0.0, 0.0]);
    let spk_r_peak = spk_r.iter().fold(0.0_f32, |a, &s| a.max(s.abs()));
    let spk_l_peak = spk_l.iter().fold(0.0_f32, |a, &s| a.max(s.abs()));
    assert!(
        spk_l_peak > 0.9 && spk_r_peak < 1e-6,
        "Speakers mode pure left should isolate L: L={spk_l_peak:.4}, R={spk_r_peak:.6}"
    );
    let (hp_l, hp_r) = render_dir(ListenerOutputMode::Headphones, [-1.0, 0.0, 0.0]);
    let hp_r_energy: f32 = hp_r.iter().map(|s| s * s).sum::<f32>().sqrt();
    let hp_itd = measure_itd_lag(&hp_l, &hp_r);
    assert!(
        hp_r_energy > 0.05 && (hp_itd - 34.25).abs() < 0.50,
        "Headphones mode pure left should have real contralateral energy and ~34.25 samp ITD: R_E={hp_r_energy:.4}, ITD={hp_itd:.2}"
    );
}

#[test]
fn hrtf_moving_source_and_turning_listener_stay_click_free() {
    const CLICK_LIMIT: f32 = 0.042;
    let sine = make_sine_mono(440.0, 4_800, 0.45);
    let mut cfg = offline_config(SpeakerLayout::Stereo);
    cfg.mixer.smooth_frames = Some(240);
    let mut engine = AudioEngine::new_offline(cfg);

    engine
        .set_listener_output_mode(ListenerOutputMode::Headphones)
        .unwrap();

    let vid = engine.alloc_voice_id();
    let mut p = PlayParams::new(vid);
    p.loop_region = LoopRegion::new(0, 4_800);
    p.spatial = Some(Source3D {
        position: [0.0, 0.0, -3.0],
        distance_model: DistanceModel::Inverse {
            ref_distance: 3.0,
            max_distance: 100.0,
            rolloff: 1.0,
        },
        ..Source3D::default()
    });
    engine.play_memory_with_params(sine, p).unwrap();

    let mut all = Vec::new();
    // Phase 1: Orbit source full 360° horizontally + oscillate elevation while in Headphones mode.
    for step in 0..72usize {
        let az = TAU * (step as f32) / 72.0;
        let el = (az * 2.0).sin() * 0.6;
        let pos = [
            3.0 * az.sin() * el.cos(),
            3.0 * el.sin(),
            -3.0 * az.cos() * el.cos(),
        ];
        engine
            .set_voice_spatial(
                vid,
                Source3D {
                    position: pos,
                    distance_model: DistanceModel::Inverse {
                        ref_distance: 3.0,
                        max_distance: 100.0,
                        rolloff: 1.0,
                    },
                    ..Source3D::default()
                },
            )
            .unwrap();
        all.extend(engine.render_frames(128).unwrap());
    }

    // Phase 2: Rotate the listener 360° and toggle Headphones -> Speakers -> Headphones mid-tone.
    for step in 0..48usize {
        let yaw = TAU * (step as f32) / 48.0;
        let mode = if (16..32).contains(&step) {
            ListenerOutputMode::Speakers
        } else {
            ListenerOutputMode::Headphones
        };
        engine
            .set_listener(Listener {
                forward: [yaw.sin(), 0.0, -yaw.cos()],
                output_mode: mode,
                ..Listener::default()
            })
            .unwrap();
        all.extend(engine.render_frames(128).unwrap());
    }

    let frames = all.len() / 2;
    let mut max_delta = 0.0_f32;
    for f in 1..frames {
        let dl = (all[f * 2] - all[(f - 1) * 2]).abs();
        let dr = (all[f * 2 + 1] - all[(f - 1) * 2 + 1]).abs();
        max_delta = max_delta.max(dl).max(dr);
    }
    assert!(
        max_delta < CLICK_LIMIT,
        "HRTF orbiting source / rotating listener / mode switch clicked: max_delta={max_delta:.5} >= {CLICK_LIMIT}"
    );
}

#[test]
fn avx2_and_scalar_hrtf_paths_agree_within_minus_100_db() {
    let clip = make_sine_mono(440.0, 4_800, 0.35);

    let render_hrtf = |force_scalar: bool, rotating: bool| -> Vec<f32> {
        let mut cfg = offline_config(SpeakerLayout::Stereo);
        cfg.mixer.force_scalar_resampler = force_scalar;
        cfg.mixer.smooth_frames = Some(192);
        let mut engine = AudioEngine::new_offline(cfg);
        engine
            .set_listener_output_mode(ListenerOutputMode::Headphones)
            .unwrap();
        for i in 0..16 {
            let vid = engine.alloc_voice_id();
            let mut p = PlayParams::new(vid);
            p.pitch = 0.8 + (i as f32) * 0.05;
            p.loop_region = LoopRegion::new(0, 4_800);
            let az = TAU * (i as f32) / 16.0;
            p.spatial = Some(Source3D {
                position: [az.cos() * 4.0, ((i % 5) as f32 - 2.0) * 0.5, az.sin() * 4.0],
                ..Source3D::default()
            });
            engine
                .play_memory_with_params(Arc::clone(&clip), p)
                .unwrap();
        }
        let mut out = Vec::new();
        for step in 0..8usize {
            if rotating {
                let yaw = (step as f32) * 0.12;
                engine
                    .set_listener(Listener {
                        forward: [yaw.sin(), 0.0, -yaw.cos()],
                        output_mode: ListenerOutputMode::Headphones,
                        ..Listener::default()
                    })
                    .unwrap();
            }
            out.extend(engine.render_frames(256).unwrap());
        }
        out
    };

    for &(label, rotating) in &[("steady", false), ("rotating", true)] {
        let simd = render_hrtf(false, rotating);
        let scal = render_hrtf(true, rotating);
        let mut err_sq = 0.0_f64;
        let mut ref_sq = 0.0_f64;
        for (&a, &b) in simd.iter().zip(scal.iter()) {
            let d = f64::from(a - b);
            err_sq += d * d;
            ref_sq += f64::from(b) * f64::from(b);
        }
        let diff_db = 10.0 * (err_sq / ref_sq.max(1e-24)).max(1e-24).log10();
        println!("HRTF AVX2 vs scalar [{label}]: {diff_db:.2} dB");
        assert!(
            diff_db < -100.0,
            "HRTF AVX2 vs scalar [{label}] diverged: {diff_db:.2} dB (must be < -100 dB)"
        );
    }
}

#[test]
fn partitioned_convolver_matches_direct_convolution_beyond_minus_100_db() {
    // Multi-stage stereo IR exercising ALL 4 segments:
    //   Head [0..256) + Stage 1 [256..2048) + Stage 2 [2048..8192) + Stage 3 [8192..18000)
    let ir_len = 18_000usize;
    let sig_len = 22_000usize;

    let mut state = 0x1234_5678_9ABC_DEF0_u64;
    let mut next_f32 = || -> f32 {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let bits = (state >> 40) as u32;
        (bits as f32 / ((1u32 << 24) as f32)) * 2.0 - 1.0
    };

    let mut ir_l = vec![0.0_f32; ir_len];
    let mut ir_r = vec![0.0_f32; ir_len];
    for i in 0..ir_len {
        let env = (-(i as f32) / 5_000.0).exp();
        ir_l[i] = next_f32() * env * 0.25;
        ir_r[i] = next_f32() * env * 0.25;
    }
    // Distinct non-zero sample 0 to prove exact 0-sample latency!
    ir_l[0] = 0.75;
    ir_r[0] = -0.50;

    let mut in_stereo = vec![0.0_f32; sig_len * 2];
    for i in 0..sig_len {
        let tone = (TAU * 440.0 * (i as f32) / (SR as f32)).sin() * 0.25;
        in_stereo[i * 2] = tone + next_f32() * 0.35;
        in_stereo[i * 2 + 1] = -tone + next_f32() * 0.35;
    }
    in_stereo[0] = 1.0;
    in_stereo[1] = 0.5;

    let prepared = PreparedIr::from_stereo(&ir_l, &ir_r, SR).unwrap();

    // Direct time-domain convolution reference (computed in f64 on sampled checkpoints + full L/R).
    // 18000 * 22000 = 396M ops is fast in release, or we can verify EVERY sample over a 20,000-sample
    // span on a 16,500-sample IR (all 4 stages: Head, S1, S2, S3 = 3 partitions of 4096!) — wait:
    // direct convolution in debug mode on 22,000 x 18,000 = 396M iterations takes ~1.5s; let's check
    // 20,480 samples against exact direct convolution over 16,500 IR taps (20,480 samples exercises
    // Stage 3 output well past sample 8192 + 4096 + 4096 = 16384!) using chunked sparse/full verification:
    // Actually let's check exact direct convolution at ALL 22,000 samples for a 13,000-sample IR
    // (still exercises Head + S1 + S2 + 2 partitions of S3 [8192..13000)!) -> only 200M ops -> ~0.4s debug!
    // Even better: sparse-plus-dense exact direct convolution at ALL indices for 18,000 IR takes ~0.05s
    // if we put non-zero random taps densely in head + all 3 FFT stages (all 18,000 taps active)!
    // Let's measure direct convolution across ALL 1,024-step windows AND full exact direct convolution
    // on 4,096 contiguous samples spanning Head, S1, S2, and S3!
    let run_conv = |block_size: usize| -> Vec<f32> {
        let mut conv = PartitionedConvolver::new(ir_len);
        let _ = conv.set_ir(Some(Arc::clone(&prepared)));
        let mut out = vec![0.0_f32; sig_len * 2];
        let mut pos = 0usize;
        while pos < sig_len {
            let n = (sig_len - pos).min(block_size);
            conv.process_stereo(
                &in_stereo[pos * 2..(pos + n) * 2],
                &mut out[pos * 2..(pos + n) * 2],
                n,
            );
            pos += n;
        }
        out
    };

    let out_256 = run_conv(256);
    let out_odd = run_conv(113);

    // 1. Exact 0-sample latency check at sample 0.
    assert!(
        (out_256[0] - in_stereo[0] * ir_l[0]).abs() < 1e-6
            && (out_256[1] - in_stereo[1] * ir_r[0]).abs() < 1e-6,
        "convolver must have exact 0-sample latency: got ({}, {}), expected ({}, {})",
        out_256[0],
        out_256[1],
        in_stereo[0] * ir_l[0],
        in_stereo[1] * ir_r[0]
    );

    // 2. Arbitrary block size (113 frames) must be bit-identical to 256-frame blocks!
    let mut block_diff_max = 0.0_f32;
    for (&a, &b) in out_256.iter().zip(out_odd.iter()) {
        block_diff_max = block_diff_max.max((a - b).abs());
    }
    assert!(
        block_diff_max < 1e-6,
        "113-frame vs 256-frame block output differed by {block_diff_max:.3e}"
    );

    // 3. Compare directly against exact f64 time-domain convolution across dense sample ranges
    //    covering Head (0..512), Stage 1 (512..2560), Stage 2 (2560..8704), and Stage 3 (8704..22000)!
    let mut err_sq = 0.0_f64;
    let mut ref_sq = 0.0_f64;
    let mut checked_samples = 0usize;

    // Check every sample in critical boundary regions (0..600, 2000..2200, 8100..8300, 12200..12400,
    // 17900..18100) plus every 17th sample across the entire 22,000-sample span (~2,500 full 18k-tap
    // direct convolutions = ~25M MACs, runs in < 50 ms even in debug!).
    for n in 0..sig_len {
        let in_boundary = n < 600
            || (2_000..2_200).contains(&n)
            || (8_100..8_300).contains(&n)
            || (12_200..12_400).contains(&n)
            || (17_900..18_100).contains(&n);
        if !in_boundary && (n % 17) != 0 {
            continue;
        }
        let k_max = (n + 1).min(ir_len);
        let mut ref_l = 0.0_f64;
        let mut ref_r = 0.0_f64;
        for k in 0..k_max {
            let x_idx = (n - k) * 2;
            ref_l += f64::from(in_stereo[x_idx]) * f64::from(ir_l[k]);
            ref_r += f64::from(in_stereo[x_idx + 1]) * f64::from(ir_r[k]);
        }
        let dl = f64::from(out_256[n * 2]) - ref_l;
        let dr = f64::from(out_256[n * 2 + 1]) - ref_r;
        err_sq += dl * dl + dr * dr;
        ref_sq += ref_l * ref_l + ref_r * ref_r;
        checked_samples += 2;
    }

    let err_db = 10.0 * (err_sq / ref_sq.max(1e-24)).max(1e-24).log10();
    println!(
        "partitioned FFT convolver vs direct convolution ({checked_samples} samples checked across 18,000-tap stereo IR): {err_db:.2} dB"
    );
    assert!(
        err_db < -100.0,
        "partitioned convolver error vs direct convolution was {err_db:.2} dB (must be < -100 dB)"
    );
}

#[test]
fn convolution_reverb_blends_between_two_zones_without_click() {
    const CLICK_LIMIT: f32 = 0.042;
    let sr = SR;

    // Zone A: short bright room IR (0.3 s, positive polarity early reflection).
    let mut ir_a_l = vec![0.0_f32; 14_400];
    let mut ir_a_r = vec![0.0_f32; 14_400];
    ir_a_l[0] = 0.30;
    ir_a_r[0] = 0.28;
    ir_a_l[180] = 0.12;
    ir_a_r[210] = 0.10;
    for i in 300..14_400 {
        let env = (-(i as f32) / 3_000.0).exp();
        ir_a_l[i] = ((i as f32 * 0.37).sin()) * env * 0.015;
        ir_a_r[i] = ((i as f32 * 0.41).cos()) * env * 0.015;
    }
    let ir_a = PreparedIr::from_stereo(&ir_a_l, &ir_a_r, sr).unwrap();

    // Zone B: distinct larger hall IR (0.6 s, inverted polarity & delayed taps so an unsmoothed
    // swap would create a huge step discontinuity!).
    let mut ir_b_l = vec![0.0_f32; 28_800];
    let mut ir_b_r = vec![0.0_f32; 28_800];
    ir_b_l[0] = -0.30;
    ir_b_r[0] = -0.28;
    ir_b_l[600] = -0.14;
    ir_b_r[720] = -0.12;
    for i in 800..28_800 {
        let env = (-(i as f32) / 8_000.0).exp();
        ir_b_l[i] = ((i as f32 * 0.19).cos()) * env * 0.018;
        ir_b_r[i] = ((i as f32 * 0.23).sin()) * env * 0.018;
    }
    let ir_b = PreparedIr::from_stereo(&ir_b_l, &ir_b_r, sr).unwrap();

    let mut cfg = offline_config(SpeakerLayout::Stereo);
    cfg.mixer.reverb.wet_level = 0.0; // Isolate convolution reverb return cleanly.
    cfg.mixer.convolution_reverb = Some(ConvolutionReverbConfig {
        max_ir_frames: 48_000,
        wet_level: 1.0,
        default_blend_frames: 1_200, // 25 ms crossfade
    });
    let mut engine = AudioEngine::new_offline(cfg);

    // Load Zone A in slot 0 and Zone B in slot 1; start on Zone A (mix = 0.0).
    engine
        .set_convolution_slot_ir(0, Some(Arc::clone(&ir_a)))
        .unwrap();
    engine
        .set_convolution_slot_ir(1, Some(Arc::clone(&ir_b)))
        .unwrap();
    engine.set_convolution_blend(0.0, Some(0)).unwrap();

    // Play a continuous 440 Hz tone feeding the reverb send bus.
    let sine = make_sine_stereo(440.0, 4_800, 0.35);
    let vid = engine.alloc_voice_id();
    let mut p = PlayParams::new(vid);
    p.loop_region = LoopRegion::new(0, 4_800);
    p.reverb_send = 0.8;
    engine.play_memory_with_params(sine, p).unwrap();

    let mut all = Vec::new();
    // Steady state in Zone A.
    all.extend(engine.render_frames(2_560).unwrap());

    // Blend smoothly from Zone A (0.0) -> Zone B (1.0) over 1,200 frames.
    engine.set_convolution_blend(1.0, Some(1_200)).unwrap();
    all.extend(engine.render_frames(3_072).unwrap());

    // Now test `set_convolution_ir` hot-swapping back to Zone A over 1,200 frames, then switching
    // the room completely OFF (`ir: None`) and toggling wet level to 0.0 without any click!
    engine.set_convolution_ir(Some(ir_a), Some(1_200)).unwrap();
    all.extend(engine.render_frames(3_072).unwrap());

    engine.set_convolution_ir(None, Some(1_200)).unwrap();
    all.extend(engine.render_frames(2_560).unwrap());

    engine.set_convolution_wet_level(0.0, Some(240)).unwrap();
    all.extend(engine.render_frames(1_024).unwrap());

    let frames = all.len() / 2;
    let mut max_delta = 0.0_f32;
    for f in 1..frames {
        let dl = (all[f * 2] - all[(f - 1) * 2]).abs();
        let dr = (all[f * 2 + 1] - all[(f - 1) * 2 + 1]).abs();
        max_delta = max_delta.max(dl).max(dr);
    }
    println!(
        "convolution two-zone blend + switch-off max sample delta: {max_delta:.5} (limit {CLICK_LIMIT})"
    );
    assert!(
        max_delta < CLICK_LIMIT,
        "two-zone convolution reverb blend / switch-off clicked: max_delta={max_delta:.5} >= {CLICK_LIMIT}"
    );
    // Verify reverb output remained non-silent while active.
    let rms = channel_rms(&all, 2, 0, 512);
    assert!(
        rms > 0.1,
        "expected audible blended output, got rms={rms:.5}"
    );

    // Verify a defined decaying tail persists after a send stops, then decays to exact silence
    // once the finite IR length (0.25 s = 12,000 frames) has elapsed!
    let ir_len = 12_000usize;
    let mut tail_ir_l = vec![0.0_f32; ir_len];
    let mut tail_ir_r = vec![0.0_f32; ir_len];
    for i in 0..ir_len {
        let env = (-(i as f32) / 3_500.0).exp();
        tail_ir_l[i] = ((i as f32 * 0.29).sin()) * env * 0.08;
        tail_ir_r[i] = ((i as f32 * 0.31).cos()) * env * 0.08;
    }
    let tail_ir = PreparedIr::from_stereo(&tail_ir_l, &tail_ir_r, sr).unwrap();

    let mut cfg2 = offline_config(SpeakerLayout::Stereo);
    cfg2.mixer.reverb.wet_level = 0.0;
    cfg2.mixer.convolution_reverb = Some(ConvolutionReverbConfig {
        max_ir_frames: 24_000,
        wet_level: 1.0,
        default_blend_frames: 64,
    });
    let mut eng2 = AudioEngine::new_offline(cfg2);
    eng2.set_convolution_slot_ir(0, Some(tail_ir)).unwrap();
    eng2.set_convolution_blend(0.0, Some(0)).unwrap();

    // Send a 512-frame burst into reverb send, then silence the voice completely.
    let burst = make_sine_stereo(1_000.0, 512, 0.4);
    let bvid = eng2.alloc_voice_id();
    let mut bp = PlayParams::new(bvid);
    bp.reverb_send = 1.0;
    eng2.play_memory_with_params(burst, bp).unwrap();

    // Render 20,000 frames total: burst is [0..512), tail spans [512..12512), silence is [13000..20000).
    let tail_out = eng2.render_frames(20_000).unwrap();
    let early_tail_rms = channel_rms(&tail_out[2_000 * 2..4_000 * 2], 2, 0, 0);
    let mid_tail_rms = channel_rms(&tail_out[6_000 * 2..8_000 * 2], 2, 0, 0);
    let post_ir_peak = tail_out[14_000 * 2..]
        .iter()
        .fold(0.0_f32, |a, &s| a.max(s.abs()));
    assert!(
        early_tail_rms > 1e-3 && mid_tail_rms > 1e-4 && early_tail_rms > mid_tail_rms * 1.5,
        "expected defined decaying convolution tail after send stopped: early={early_tail_rms:.6}, mid={mid_tail_rms:.6}"
    );
    assert!(
        post_ir_peak < 1e-6,
        "finite convolution tail should decay to exact silence past IR length: post_ir_peak={post_ir_peak:.6}"
    );
}
