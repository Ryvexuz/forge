//! Tests for Step 9: per-voice modulation (LFO + ADSR), HDR loudness window, and true-stereo
//! (four-path LL/LR/RL/RR) partitioned FFT convolution reverb.

use std::f32::consts::TAU;

use game_audio::{
    AudioEngine, AudioLimits, BusId, ConvolutionReverbConfig, EngineConfig, HdrConfig, LfoWaveform,
    LimiterConfig, LoopRegion, MixerConfig, PartitionedConvolver, PlayParams, PreparedIr,
    ReverbParams, SoundData, SpeakerLayout, VoiceEnvelope, VoiceLfo, VoiceModConfig,
    VoiceModTarget,
};

fn sine_clip(sr: u32, freq_hz: f32, frames: usize, amp: f32) -> std::sync::Arc<SoundData> {
    let samples: Vec<f32> = (0..frames)
        .map(|i| amp * (TAU * freq_hz * (i as f32) / (sr as f32)).sin())
        .collect();
    SoundData::from_interleaved_f32(samples, sr, 1, &AudioLimits::for_memory())
        .unwrap()
        .into_shared()
}

fn dc_clip(sr: u32, frames: usize, amp: f32) -> std::sync::Arc<SoundData> {
    SoundData::from_interleaved_f32(vec![amp; frames], sr, 1, &AudioLimits::for_memory())
        .unwrap()
        .into_shared()
}

fn offline_engine(sr: u32, hdr: HdrConfig, conv: Option<ConvolutionReverbConfig>) -> AudioEngine {
    let mixer = MixerConfig {
        sample_rate: sr,
        layout: SpeakerLayout::Stereo,
        max_block_frames: 512,
        hdr,
        convolution_reverb: conv,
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
    AudioEngine::new_offline(EngineConfig {
        mixer,
        ..EngineConfig::default()
    })
}

fn render_stereo(eng: &mut AudioEngine, total_frames: usize, block_frames: usize) -> Vec<f32> {
    let mut out = Vec::with_capacity(total_frames * 2);
    let mut rem = total_frames;
    let mut buf = vec![0.0_f32; block_frames * 2];
    while rem > 0 {
        let n = rem.min(block_frames);
        eng.render_block(&mut buf[..n * 2]).unwrap();
        out.extend_from_slice(&buf[..n * 2]);
        rem -= n;
    }
    out
}

fn goertzel_mag(mono: &[f32], sr: u32, freq_hz: f32) -> f64 {
    let n = mono.len();
    let w = std::f64::consts::TAU * f64::from(freq_hz) / f64::from(sr);
    let coeff = 2.0 * w.cos();
    let mut s1 = 0.0_f64;
    let mut s2 = 0.0_f64;
    for &x in mono {
        let s0 = f64::from(x) + coeff * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    let re = s1 - s2 * w.cos();
    let im = s2 * w.sin();
    2.0 * (re * re + im * im).sqrt() / (n as f64)
}

#[test]
fn per_voice_lfo_modulates_gain_pitch_and_lowpass() {
    let sr = 48_000u32;

    // 1. Gain LFO (10 Hz sine, depth 0.5) on a constant 0.5 DC source -> swings between ~0.25 and ~0.75.
    let mut eng = offline_engine(sr, HdrConfig::default(), None);
    let dc = dc_clip(sr, 4_800, 0.5);
    let mut p = PlayParams::new(eng.alloc_voice_id());
    p.loop_region = LoopRegion::new(0, 4_800);
    p.modulation = VoiceModConfig {
        lfo: Some(VoiceLfo {
            waveform: LfoWaveform::Sine,
            rate_hz: 10.0,
            depth: 0.5,
            target: VoiceModTarget::Gain,
        }),
        envelope: None,
    };
    eng.play_memory_with_params(dc, p).unwrap();
    let out = render_stereo(&mut eng, 9_600, 256);
    // Measure peak and trough in the second period (frames 4800..9600, after initial smooth ramp).
    let left: Vec<f32> = out.iter().step_by(2).copied().collect();
    let seg = &left[4_800..9_600];
    let max_v = seg.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let min_v = seg.iter().copied().fold(f32::INFINITY, f32::min);
    // Stereo pan center gain = 1/sqrt(2) ~= 0.7071; base = 0.5 * 0.7071 = 0.3536.
    // With +-50% LFO: expected min ~= 0.1768, max ~= 0.5303.
    let expected_center = 0.5 * std::f32::consts::FRAC_1_SQRT_2;
    assert!(
        (max_v - expected_center * 1.5).abs() < 0.02,
        "gain LFO peak {max_v:.4} vs expected {:.4}",
        expected_center * 1.5
    );
    assert!(
        (min_v - expected_center * 0.5).abs() < 0.02,
        "gain LFO trough {min_v:.4} vs expected {:.4}",
        expected_center * 0.5
    );

    // 2. Pitch LFO (2 Hz square wave, +-12 semitones) on a 400 Hz tone -> first 0.25 s is 800 Hz,
    //    second 0.25 s is 200 Hz!
    let mut eng = offline_engine(sr, HdrConfig::default(), None);
    let tone = sine_clip(sr, 400.0, 48_000, 0.5);
    let mut p = PlayParams::new(eng.alloc_voice_id());
    p.loop_region = LoopRegion::new(0, 48_000);
    p.modulation = VoiceModConfig {
        lfo: Some(VoiceLfo {
            waveform: LfoWaveform::Square,
            rate_hz: 2.0,
            depth: 12.0,
            target: VoiceModTarget::PitchSemitones,
        }),
        envelope: None,
    };
    eng.play_memory_with_params(tone, p).unwrap();
    let out = render_stereo(&mut eng, 24_000, 256);
    let left: Vec<f32> = out.iter().step_by(2).copied().collect();
    // First half-cycle (frames 2400..9600, 7200 samples = exact cycles of 200/400/800 Hz): 800 Hz.
    let hi_800 = goertzel_mag(&left[2_400..9_600], sr, 800.0);
    let hi_200 = goertzel_mag(&left[2_400..9_600], sr, 200.0);
    assert!(
        hi_800 > hi_200 * 10.0 && hi_800 > 0.2,
        "pitch LFO +12 st half should be 800 Hz: mag800={hi_800:.4} mag200={hi_200:.4}"
    );
    // Second half-cycle (frames 14400..21600): 200 Hz.
    let lo_200 = goertzel_mag(&left[14_400..21_600], sr, 200.0);
    let lo_800 = goertzel_mag(&left[14_400..21_600], sr, 800.0);
    assert!(
        lo_200 > lo_800 * 10.0 && lo_200 > 0.2,
        "pitch LFO -12 st half should be 200 Hz: mag200={lo_200:.4} mag800={lo_800:.4}"
    );

    // 3. Low-pass LFO (2 Hz square wave, +-3500 Hz around 4000 Hz base) on a 2000 Hz tone:
    //    first half cutoff = 7500 Hz (passes 2 kHz), second half cutoff = 500 Hz (attenuates 2 kHz).
    let mut eng = offline_engine(sr, HdrConfig::default(), None);
    let tone2k = sine_clip(sr, 2_000.0, 48_000, 0.5);
    let mut p = PlayParams::new(eng.alloc_voice_id());
    p.loop_region = LoopRegion::new(0, 48_000);
    p.low_pass_hz = Some(4_000.0);
    p.modulation = VoiceModConfig {
        lfo: Some(VoiceLfo {
            waveform: LfoWaveform::Square,
            rate_hz: 2.0,
            depth: 3_500.0,
            target: VoiceModTarget::LowPassHz,
        }),
        envelope: None,
    };
    eng.play_memory_with_params(tone2k, p).unwrap();
    let out = render_stereo(&mut eng, 24_000, 256);
    let left: Vec<f32> = out.iter().step_by(2).copied().collect();
    let bright = goertzel_mag(&left[2_400..9_600], sr, 2_000.0);
    let dark = goertzel_mag(&left[14_400..21_600], sr, 2_000.0);
    assert!(
        bright > dark * 4.0,
        "LPF LFO should clearly open and close filter: bright={bright:.4} dark={dark:.4}"
    );
}

#[test]
fn per_voice_adsr_envelope_shapes_attack_decay_sustain_release() {
    let sr = 48_000u32;
    let mut eng = offline_engine(sr, HdrConfig::default(), None);
    let dc = dc_clip(sr, 4_800, 1.0);
    let vid = eng.alloc_voice_id();
    let mut p = PlayParams::new(vid);
    p.loop_region = LoopRegion::new(0, 4_800);
    // 50 ms attack (2400 f), 50 ms decay (2400 f) to 0.4 sustain, 50 ms release (2400 f).
    p.modulation = VoiceModConfig {
        lfo: None,
        envelope: Some(VoiceEnvelope {
            attack_ms: 50.0,
            decay_ms: 50.0,
            sustain: 0.4,
            release_ms: 50.0,
            depth: 1.0,
            target: VoiceModTarget::Gain,
        }),
    };
    eng.play_memory_with_params(dc, p).unwrap();

    let part1 = render_stereo(&mut eng, 9_600, 256);
    // Trigger stop with a long fade (200 ms) so the 50 ms ADSR release dominates.
    eng.stop_voice(vid, Some(9_600)).unwrap();
    let part2 = render_stereo(&mut eng, 4_800, 256);

    let l1: Vec<f32> = part1.iter().step_by(2).copied().collect();
    let l2: Vec<f32> = part2.iter().step_by(2).copied().collect();
    let base = std::f32::consts::FRAC_1_SQRT_2;

    // Near start (frame 48): almost silent (~2%).
    assert!(l1[48] < base * 0.06, "attack start too loud: {}", l1[48]);
    // At attack peak (frame 2400): near full amplitude (`base`).
    assert!(
        (l1[2_400] - base).abs() < 0.05,
        "attack peak {} vs expected {base:.4}",
        l1[2_400]
    );
    // In sustain region (frame 7200): near 0.4 * base.
    assert!(
        (l1[7_200] - 0.4 * base).abs() < 0.03,
        "sustain level {} vs expected {:.4}",
        l1[7_200],
        0.4 * base
    );
    // After 50 ms release (frame 2600 of part2): back to ~0.0.
    assert!(
        l2[2_600].abs() < 0.01,
        "release did not reach zero: {}",
        l2[2_600]
    );
}

#[test]
fn hdr_loudness_window_pushes_quiet_sounds_by_exact_window_db_and_recovers_without_clicks() {
    let sr = 48_000u32;
    let hdr = HdrConfig {
        enabled: true,
        window_db: 12.0,
        threshold_db: 0.0,
        attack_ms: 2.0,
        release_ms: 40.0,
    };
    let mut eng = offline_engine(sr, hdr, None);

    // Quiet ambience (0 dB loudness, 300 Hz on Music bus) plays continuously.
    let quiet_clip = sine_clip(sr, 300.0, 48_000, 0.25);
    let mut pq = PlayParams::new(eng.alloc_voice_id());
    pq.bus = BusId::Music;
    pq.loop_region = LoopRegion::new(0, 48_000);
    pq.hdr_loudness_db = 0.0;
    eng.play_memory_with_params(quiet_clip, pq).unwrap();

    // Phase 1: quiet sound alone -> HDR window stays at 0 dB -> 0 dB attenuation.
    let p1 = render_stereo(&mut eng, 9_600, 256);
    let l1: Vec<f32> = p1.iter().step_by(2).copied().collect();
    let mag_alone = goertzel_mag(&l1[4_800..9_600], sr, 300.0);

    // Phase 2: launch a +6 dB loud sound (1200 Hz on Effects bus) -> pushes 0 dB sound by -6.0 dB.
    let loud_clip = sine_clip(sr, 1_200.0, 48_000, 0.25);
    let loud1 = eng.alloc_voice_id();
    let mut pl1 = PlayParams::new(loud1);
    pl1.bus = BusId::Effects;
    pl1.loop_region = LoopRegion::new(0, 48_000);
    pl1.hdr_loudness_db = 6.0;
    eng.play_memory_with_params(loud_clip, pl1).unwrap();

    let p2 = render_stereo(&mut eng, 9_600, 256);
    let l2: Vec<f32> = p2.iter().step_by(2).copied().collect();
    let mag_under_6db = goertzel_mag(&l2[4_800..9_600], sr, 300.0);
    let drop_6db = 20.0 * (mag_under_6db / mag_alone).log10();
    assert!(
        (drop_6db - (-6.0)).abs() < 0.35,
        "expected quiet sound pushed by -6.0 dB under +6 dB sound, got {drop_6db:.2} dB"
    );

    // Phase 3: launch a +24 dB explosion (2400 Hz) -> window is 12 dB so quiet sound is pushed by
    // exact -12.0 dB (capped by window_db) while the +24 dB explosion itself gets 0 dB attenuation!
    eng.stop_voice(loud1, Some(128)).unwrap();
    let boom_clip = sine_clip(sr, 2_400.0, 48_000, 0.25);
    let boom_id = eng.alloc_voice_id();
    let mut pb = PlayParams::new(boom_id);
    pb.bus = BusId::Effects;
    pb.loop_region = LoopRegion::new(0, 48_000);
    pb.hdr_loudness_db = 24.0;
    eng.play_memory_with_params(boom_clip, pb).unwrap();

    let p3 = render_stereo(&mut eng, 14_400, 256);
    let l3: Vec<f32> = p3.iter().step_by(2).copied().collect();
    let mag_under_24db = goertzel_mag(&l3[9_600..14_400], sr, 300.0);
    let mag_boom = goertzel_mag(&l3[9_600..14_400], sr, 2_400.0);
    let drop_24db = 20.0 * (mag_under_24db / mag_alone).log10();
    let boom_rel = 20.0 * (mag_boom / mag_alone).log10();
    assert!(
        (drop_24db - (-12.0)).abs() < 0.35,
        "expected quiet sound capped at -12.0 dB window push, got {drop_24db:.2} dB"
    );
    assert!(
        boom_rel.abs() < 0.35,
        "loudest sound at window top should receive 0 dB attenuation, got {boom_rel:.2} dB"
    );

    // Phase 4: stop explosion -> quiet sound recovers smoothly back to 0 dB with no click!
    eng.stop_voice(boom_id, Some(256)).unwrap();
    let p4 = render_stereo(&mut eng, 24_000, 256);
    let l4: Vec<f32> = p4.iter().step_by(2).copied().collect();
    let mag_recovered = goertzel_mag(&l4[19_200..24_000], sr, 300.0);
    let rec_db = 20.0 * (mag_recovered / mag_alone).log10();
    assert!(
        rec_db.abs() < 0.35,
        "quiet sound did not recover to 0 dB after loud sound ended: {rec_db:.2} dB"
    );

    // Click check across the quiet-recovery region (after explosion fade-out completes at frame 256).
    let max_step = l4[512..]
        .windows(2)
        .map(|w| (w[1] - w[0]).abs())
        .fold(0.0_f32, f32::max);
    assert!(
        max_step < 0.042,
        "HDR release caused excessive sample step {max_step:.5}"
    );
    eprintln!(
        "hdr_window: drop_under_+6dB={drop_6db:.2} dB, drop_under_+24dB={drop_24db:.2} dB, boom_rel={boom_rel:.2} dB, recovered={rec_db:.2} dB, max_step={max_step:.5}"
    );
}

#[test]
fn true_stereo_four_path_convolver_matches_direct_convolution_below_minus_100_db() {
    let sr = 48_000u32;
    // 14,000-tap true-stereo IR spanning Head (256), Stage 1 (256), Stage 2 (1024), Stage 3 (4096).
    let ir_len = 14_000usize;
    let mut ll = vec![0.0_f32; ir_len];
    let mut lr = vec![0.0_f32; ir_len];
    let mut rl = vec![0.0_f32; ir_len];
    let mut rr = vec![0.0_f32; ir_len];

    // Distinct deterministic decaying patterns per matrix entry (plus sample-0 direct taps).
    let mut state = 0x1234_5678_9ABC_DEF0_u64;
    let mut next_f = || -> f32 {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        let bits = ((state >> 32) as u32) as f32 / (u32::MAX as f32);
        bits * 2.0 - 1.0
    };
    for i in 0..ir_len {
        let env = (-(i as f32) / 3_500.0).exp() * 0.04;
        ll[i] = next_f() * env;
        lr[i] = next_f() * env * 0.65;
        rl[i] = next_f() * env * 0.55;
        rr[i] = next_f() * env * 0.9;
    }
    ll[0] = 0.5;
    lr[0] = 0.25;
    rl[0] = -0.15;
    rr[0] = 0.4;

    let ir = PreparedIr::from_true_stereo(&ll, &lr, &rl, &rr, sr).unwrap();
    assert!(ir.is_true_stereo());
    assert_eq!(ir.length_frames(), ir_len);

    // Non-periodic stereo test signal with distinct L and R waveforms to exercise all 4 paths!
    let total_frames = 16_384usize;
    let mut in_l = vec![0.0_f32; total_frames];
    let mut in_r = vec![0.0_f32; total_frames];
    for i in 0..total_frames {
        let t = i as f32 / sr as f32;
        in_l[i] = if i < 6_000 {
            0.4 * (TAU * 317.0 * t).sin() + 0.2 * (TAU * 1_123.0 * t).cos()
        } else {
            0.0
        };
        in_r[i] = if (500..7_000).contains(&i) {
            0.35 * (TAU * 521.0 * t).cos() - 0.15 * (TAU * 1_907.0 * t).sin()
        } else {
            0.0
        };
    }

    // Run PartitionedConvolver with odd block sizes (193, 256, 77, 131) to prove exact framing.
    let mut conv = PartitionedConvolver::new(ir_len);
    conv.set_ir(Some(ir));
    let mut got_l = vec![0.0_f32; total_frames];
    let mut got_r = vec![0.0_f32; total_frames];
    let block_sizes = [193usize, 256, 77, 131, 256, 100];
    let mut pos = 0usize;
    let mut b_idx = 0usize;
    while pos < total_frames {
        let n = block_sizes[b_idx % block_sizes.len()].min(total_frames - pos);
        b_idx += 1;
        let mut inter_in = vec![0.0_f32; n * 2];
        let mut inter_out = vec![0.0_f32; n * 2];
        for i in 0..n {
            inter_in[i * 2] = in_l[pos + i];
            inter_in[i * 2 + 1] = in_r[pos + i];
        }
        conv.process_stereo(&inter_in, &mut inter_out, n);
        for i in 0..n {
            got_l[pos + i] = inter_out[i * 2];
            got_r[pos + i] = inter_out[i * 2 + 1];
        }
        pos += n;
    }

    // Exact f64 reference 4-path direct convolution:
    //   out_L[n] = sum_k (in_L[n-k] * LL[k] + in_R[n-k] * RL[k])
    //   out_R[n] = sum_k (in_L[n-k] * LR[k] + in_R[n-k] * RR[k])
    let mut err_sq = 0.0_f64;
    let mut sig_sq = 0.0_f64;
    let mut max_abs_err = 0.0_f64;
    for n in 0..total_frames {
        let k_max = n.min(ir_len - 1);
        let mut ref_l = 0.0_f64;
        let mut ref_r = 0.0_f64;
        for k in 0..=k_max {
            let xl = f64::from(in_l[n - k]);
            let xr = f64::from(in_r[n - k]);
            ref_l += xl * f64::from(ll[k]) + xr * f64::from(rl[k]);
            ref_r += xl * f64::from(lr[k]) + xr * f64::from(rr[k]);
        }
        let el = f64::from(got_l[n]) - ref_l;
        let er = f64::from(got_r[n]) - ref_r;
        err_sq += el * el + er * er;
        sig_sq += ref_l * ref_l + ref_r * ref_r;
        max_abs_err = max_abs_err.max(el.abs()).max(er.abs());
    }

    let rms_err_db = 10.0 * (err_sq / sig_sq.max(1e-30)).log10();
    assert!(
        rms_err_db < -110.0,
        "true-stereo 4-path convolver error {rms_err_db:.2} dB (max abs {max_abs_err:.3e}), expected < -110 dB"
    );

    // Explicit cross-feed check: impulse only on Left produces exact LR on Right at sample 0!
    let mut conv_cross = PartitionedConvolver::new(ir_len);
    conv_cross.set_ir(Some(
        PreparedIr::from_true_stereo(&ll, &lr, &rl, &rr, sr).unwrap(),
    ));
    let mut imp_l_in = vec![0.0_f32; 16 * 2];
    imp_l_in[0] = 1.0; // Left impulse at sample 0, Right = 0.
    let mut imp_out = vec![0.0_f32; 16 * 2];
    conv_cross.process_stereo(&imp_l_in, &mut imp_out, 16);
    assert!(
        (imp_out[0] - ll[0]).abs() < 1e-6 && (imp_out[1] - lr[0]).abs() < 1e-6,
        "zero-latency L->L/L->R impulse mismatch: got ({}, {}), expected ({}, {})",
        imp_out[0],
        imp_out[1],
        ll[0],
        lr[0]
    );
    eprintln!(
        "true_stereo_4path: ir_len={ir_len}, rms_err={rms_err_db:.2} dB, max_abs_err={max_abs_err:.3e}"
    );
}
