use audio_dsp::block::{Block, XorShift64};
use audio_dsp::dynamics::{
    Compressor, Detector, DynamicsParams, Limiter, MAX_LOOKAHEAD_SAMPLES, NoiseGate,
    NoiseGateParams,
};
use audio_dsp::processor::{DspError, Processor};
use core::f64::consts::PI;

const SR_U: u32 = 48_000;
const SR: f64 = 48_000.0;

fn db(x: f64) -> f64 {
    20.0 * x.log10()
}

fn assert_invalid<T: core::fmt::Debug>(r: Result<T, DspError>, what: &str) {
    match r {
        Err(DspError::InvalidConfig(_)) => {}
        other => panic!("{what}: expected InvalidConfig, got {other:?}"),
    }
}

/// Stereo interleaved sine (same on both channels), phase continuous from `start`.
fn stereo_sine(amp: f64, freq: f64, start: usize, frames: usize) -> Vec<f32> {
    let mut v = Vec::with_capacity(frames * 2);
    for n in start..start + frames {
        let s = (amp * (2.0 * PI * freq * n as f64 / SR).sin()) as f32;
        v.push(s);
        v.push(s);
    }
    v
}

/// Runs `p` over `input` (stereo) in 480-frame blocks and returns the output.
fn run<P: Processor>(p: &mut P, input: &[f32]) -> Vec<f32> {
    let mut out = Vec::with_capacity(input.len());
    for chunk in input.chunks(480 * 2) {
        let mut b = Block::from_interleaved(chunk.len() / 2, 2, SR_U, chunk.to_vec()).expect("blk");
        p.process(&mut b).expect("process");
        out.extend_from_slice(b.samples());
    }
    out
}

fn rms_left(x: &[f32]) -> f64 {
    let n = x.len() / 2;
    (x.iter()
        .step_by(2)
        .map(|&s| (s as f64).powi(2))
        .sum::<f64>()
        / n as f64)
        .sqrt()
}

fn peak(x: &[f32]) -> f64 {
    x.iter().fold(0.0f64, |m, &s| m.max((s as f64).abs()))
}

fn base_params(knee_db: f64) -> DynamicsParams {
    DynamicsParams {
        threshold_db: -20.0,
        ratio: 4.0,
        knee_db,
        attack_ms: 5.0,
        release_ms: 50.0,
        makeup_db: 2.0,
        lookahead_samples: 0,
    }
}

#[test]
fn static_curve_matches_threshold_ratio_law() {
    let hard = base_params(0.0);
    assert_eq!(hard.static_curve_db(-30.0), -30.0);
    assert!((hard.static_curve_db(-4.0) - (-20.0 + 16.0 / 4.0)).abs() < 1e-12);
    let soft = base_params(12.0);
    // Continuity at the knee edges.
    assert!((soft.static_curve_db(-26.0) - -26.0).abs() < 1e-12);
    assert!((soft.static_curve_db(-14.0) - (-20.0 + 6.0 / 4.0)).abs() < 1e-12);
    // Knee centre: x + (1/R - 1) * (W/2)^2 / (2W) = -20 - 0.75 * 36 / 24.
    assert!((soft.static_curve_db(-20.0) - (-20.0 - 1.125)).abs() < 1e-12);
}

#[test]
fn rms_compressor_settles_on_static_curve_for_steady_sine() {
    for knee in [0.0, 12.0] {
        let params = base_params(knee);
        for in_rms_db in [-32.0, -24.0, -20.0, -17.0, -10.0, 0.0] {
            let mut c = Compressor::new(params, Detector::Rms { window_ms: 50.0 }).expect("comp");
            c.prepare(SR_U, 480).expect("prep");
            let amp = 10f64.powf(in_rms_db / 20.0) * 2f64.sqrt();
            let frames = 2 * 48_000;
            let out = run(&mut c, &stereo_sine(amp, 1_000.0, 0, frames));
            // Last 0.5 s = 500 whole cycles.
            let tail = &out[(frames - 24_000) * 2..];
            let got = db(rms_left(tail));
            let want = params.static_curve_db(in_rms_db) + params.makeup_db;
            assert!(
                (got - want).abs() <= 0.05,
                "knee={knee} in={in_rms_db} dB: got {got:.4} want {want:.4}"
            );
            let gr = in_rms_db - params.static_curve_db(in_rms_db);
            assert!((c.gain_reduction_db() as f64 - gr).abs() <= 0.05, "meter");
        }
    }
}

#[test]
fn peak_compressor_settles_on_static_curve_for_steady_sine() {
    for knee in [0.0, 12.0] {
        let params = DynamicsParams {
            attack_ms: 0.0,
            release_ms: 500.0,
            ..base_params(knee)
        };
        for in_peak_db in [-30.0, -22.0, -16.0, -6.0] {
            let mut c = Compressor::new(params, Detector::Peak).expect("comp");
            c.prepare(SR_U, 480).expect("prep");
            let amp = 10f64.powf(in_peak_db / 20.0);
            // 750 Hz = 64 samples/cycle, so sample 16 lands exactly on the crest.
            let frames = 48_000;
            let out = run(&mut c, &stereo_sine(amp, 750.0, 0, frames));
            let tail = &out[(frames - 4_800) * 2..];
            let got = db(peak(tail));
            let want = params.static_curve_db(db(amp)) + params.makeup_db;
            assert!(
                (got - want).abs() <= 0.05,
                "knee={knee} in={in_peak_db} dB: got {got:.4} want {want:.4}"
            );
        }
    }
}

/// Gain reduction per frame from a DC (constant) stereo input, makeup 0.
fn gr_trace(c: &mut Compressor, input: &[f32]) -> Vec<f64> {
    let out = run(c, input);
    out.iter()
        .step_by(2)
        .zip(input.iter().step_by(2))
        .map(|(&y, &x)| -db(y as f64 / x as f64))
        .collect()
}

#[test]
fn attack_and_release_time_constants_within_five_percent() {
    let attack_ms = 5.0;
    let release_ms = 80.0;
    let params = DynamicsParams {
        threshold_db: -20.0,
        ratio: 4.0,
        knee_db: 0.0,
        attack_ms,
        release_ms,
        makeup_db: 0.0,
        lookahead_samples: 0,
    };
    let mut c = Compressor::new(params, Detector::Peak).expect("comp");
    c.prepare(SR_U, 480).expect("prep");

    let quiet = 0.01f32; // -40 dBFS: below threshold, no reduction.
    let loud = 1.0f32; // 0 dBFS: 15 dB target reduction.
    let seg = 48_000;
    let mut input = vec![quiet; seg * 2];
    input.extend(vec![loud; seg * 2]);
    input.extend(vec![quiet; seg * 2]);
    let gr = gr_trace(&mut c, &input);

    let full = params.gain_reduction_for_db(0.0);
    assert!((full - 15.0).abs() < 1e-12);
    assert!(gr[seg - 1].abs() < 1e-6, "no reduction before step");
    assert!((gr[2 * seg - 1] - full).abs() < 1e-3, "settled at full GR");

    let one_minus_inv_e = 1.0 - (-1.0f64).exp();
    let attack_n = (seg..2 * seg)
        .position(|i| gr[i] >= full * one_minus_inv_e)
        .expect("attack crossing") as f64
        + 1.0;
    let measured_attack = attack_n / SR * 1e3;
    assert!(
        (measured_attack - attack_ms).abs() <= 0.05 * attack_ms,
        "attack {measured_attack} ms"
    );

    let start = gr[2 * seg - 1];
    let release_n = (2 * seg..3 * seg)
        .position(|i| gr[i] <= start * (-1.0f64).exp())
        .expect("release crossing") as f64
        + 1.0;
    let measured_release = release_n / SR * 1e3;
    assert!(
        (measured_release - release_ms).abs() <= 0.05 * release_ms,
        "release {measured_release} ms"
    );
}

#[test]
fn compressor_lookahead_delays_audio_by_latency() {
    // Ratio 1:1 with no makeup is unity gain, so the output is the pure delay.
    let params = DynamicsParams {
        ratio: 1.0,
        makeup_db: 0.0,
        lookahead_samples: 37,
        ..base_params(0.0)
    };
    let mut c = Compressor::new(params, Detector::Peak).expect("comp");
    assert_eq!(c.latency_samples(), 37);
    c.prepare(SR_U, 480).expect("prep");
    let mut rng = XorShift64::new(0xC0FF_EE00_0001);
    let input: Vec<f32> = (0..4_800 * 2).map(|_| rng.next_f32_signed()).collect();
    let out = run(&mut c, &input);
    for i in 0..out.len() {
        let want = if i < 37 * 2 { 0.0 } else { input[i - 37 * 2] };
        assert_eq!(out[i].to_bits(), want.to_bits(), "sample {i}");
    }
}

#[test]
fn limiter_never_exceeds_ceiling_on_hot_noise() {
    let ceiling_db = -1.0;
    let drive = 10f64.powf(12.0 / 20.0);
    for lookahead in [0usize, 1, 48, 240] {
        let mut lim = Limiter::new(ceiling_db, 50.0, lookahead).expect("lim");
        lim.prepare(SR_U, 480).expect("prep");
        let ceiling = lim.ceiling_lin();
        let mut rng = XorShift64::new(0x11A1_7E40_0000 + lookahead as u64);
        let mut max_out = 0.0f64;
        // 10 s at 48 kHz stereo, 480-frame blocks.
        for _ in 0..1_000 {
            let samples: Vec<f32> = (0..480 * 2)
                .map(|_| (rng.next_f32_signed() as f64 * drive) as f32)
                .collect();
            let mut b = Block::from_interleaved(480, 2, SR_U, samples).expect("blk");
            lim.process(&mut b).expect("process");
            for &s in b.samples() {
                let a = (s as f64).abs();
                assert!(a <= ceiling, "lookahead {lookahead}: |{s}| > {ceiling}");
                max_out = max_out.max(a);
            }
        }
        // It limits rather than silencing: peaks reach the ceiling.
        assert!(max_out >= 0.99 * ceiling, "max {max_out}");
        assert!(lim.gain_reduction_db() > 0.0);
    }
}

#[test]
fn limiter_is_transparent_below_ceiling_and_ramps_ahead_of_peaks() {
    let lookahead = 96;
    let mut lim = Limiter::new(-1.0, 100.0, lookahead).expect("lim");
    assert_eq!(lim.latency_samples(), lookahead);
    lim.prepare(SR_U, 480).expect("prep");
    let quiet = stereo_sine(0.1, 440.0, 0, 9_600);
    let out = run(&mut lim, &quiet);
    for i in 0..out.len() {
        let want = if i < lookahead * 2 {
            0.0
        } else {
            quiet[i - lookahead * 2]
        };
        assert_eq!(out[i].to_bits(), want.to_bits(), "transparent sample {i}");
    }
    assert_eq!(lim.gain_reduction_db(), 0.0);

    // A single 4.0 spike: the gain starts falling `lookahead` frames before it
    // reaches the output, so the sample just before the spike is attenuated.
    let mut lim = Limiter::with_channels(-1.0, 100.0, lookahead, 1).expect("lim");
    lim.prepare(SR_U, 2_048).expect("prep");
    let mut x = vec![0.5f32; 2_048];
    x[1_000] = 4.0;
    let mut b = Block::from_interleaved(2_048, 1, SR_U, x).expect("blk");
    lim.process(&mut b).expect("process");
    let y = b.samples();
    let ceiling = lim.ceiling_lin();
    let spike_out = y[1_000 + lookahead] as f64;
    assert!(
        spike_out <= ceiling && spike_out > 0.99 * ceiling,
        "{spike_out}"
    );
    assert!((y[1_000 + lookahead - 1] as f64) < 0.5, "pre-ramp");
    assert!(
        (y[1_000] as f64) < 0.5,
        "ramp starts `lookahead` frames ahead"
    );
    assert_eq!(y[999], 0.5, "before the ramp: untouched");
}

fn gate_params() -> NoiseGateParams {
    NoiseGateParams {
        threshold_db: -30.0,
        hysteresis_db: 10.0,
        hold_ms: 10.0,
        range_db: -60.0,
        attack_ms: 1.0,
        release_ms: 20.0,
    }
}

#[test]
fn gate_opens_closes_and_respects_hysteresis() {
    let mut g = NoiseGate::new(gate_params()).expect("gate");
    g.prepare(SR_U, 480).expect("prep");
    assert!(!g.is_open());
    let seg = 24_000; // 0.5 s
    let mut t = 0;
    let mut step = |g: &mut NoiseGate, level_db: f64| {
        let amp = 10f64.powf(level_db / 20.0);
        let input = stereo_sine(amp, 1_000.0, t, seg);
        t += seg;
        let out = run(g, &input);
        let tail_in = &input[(seg - 4_800) * 2..];
        let tail_out = &out[(seg - 4_800) * 2..];
        db(rms_left(tail_out)) - db(rms_left(tail_in))
    };

    // Starts closed; between the close and open thresholds it stays closed.
    let gain = step(&mut g, -35.0);
    assert!(!g.is_open(), "must not open inside the hysteresis band");
    assert!((gain + 60.0).abs() < 0.05, "closed gain {gain}");

    // Above threshold: opens fully.
    let gain = step(&mut g, -25.0);
    assert!(g.is_open());
    assert!(gain.abs() < 0.05, "open gain {gain}");
    assert!(g.gain_reduction_db() < 0.05);

    // Back into the hysteresis band: stays open.
    let gain = step(&mut g, -35.0);
    assert!(g.is_open(), "must stay open inside the hysteresis band");
    assert!(gain.abs() < 0.05, "open gain {gain}");

    // Below the close threshold: closes to the range.
    let gain = step(&mut g, -45.0);
    assert!(!g.is_open());
    assert!((gain + 60.0).abs() < 0.05, "closed gain {gain}");
    assert!((g.gain_reduction_db() - 60.0).abs() < 0.05);
}

#[test]
fn gate_hold_delays_closing() {
    let params = NoiseGateParams {
        hold_ms: 10.0,
        release_ms: 0.0,
        attack_ms: 0.0,
        ..gate_params()
    };
    let mut g3 = NoiseGate::with_channels(params, 1).expect("gate");
    g3.prepare(SR_U, 4_800).expect("prep");
    let mut probe = vec![0.5f32; 100];
    probe.extend(vec![0.005f32; 1_000]); // -46 dBFS: below close threshold.
    let mut b3 = Block::from_interleaved(probe.len(), 1, SR_U, probe).expect("blk");
    g3.process(&mut b3).expect("process");
    let y = b3.samples();
    // hold = 10 ms = 480 frames below the close threshold, then the gate closes
    // (attack/release are instantaneous here).
    let hold = 480;
    assert_eq!(y[100], 0.005, "open right after the drop");
    assert_eq!(y[100 + hold - 1], 0.005, "open through the hold");
    let closed = 0.005 * 10f64.powf(-60.0 / 20.0);
    assert!(
        ((y[100 + hold] as f64) - closed).abs() < 1e-9,
        "closed after hold"
    );
    assert!(!g3.is_open());
}

#[test]
fn invalid_parameters_are_rejected() {
    let good = DynamicsParams::default();
    good.validate().expect("default params valid");
    let bad = [
        DynamicsParams { ratio: 0.5, ..good },
        DynamicsParams {
            ratio: f64::INFINITY,
            ..good
        },
        DynamicsParams {
            threshold_db: f64::NAN,
            ..good
        },
        DynamicsParams {
            threshold_db: 30.0,
            ..good
        },
        DynamicsParams {
            knee_db: -1.0,
            ..good
        },
        DynamicsParams {
            attack_ms: -1.0,
            ..good
        },
        DynamicsParams {
            release_ms: f64::NAN,
            ..good
        },
        DynamicsParams {
            makeup_db: 60.0,
            ..good
        },
        DynamicsParams {
            lookahead_samples: MAX_LOOKAHEAD_SAMPLES + 1,
            ..good
        },
    ];
    for p in bad {
        assert_invalid(Compressor::new(p, Detector::Peak), "compressor params");
    }
    assert_invalid(
        Compressor::new(good, Detector::Rms { window_ms: 0.0 }),
        "rms window",
    );
    assert_invalid(
        Compressor::with_channels(good, Detector::Peak, 0),
        "channels",
    );
    let mut c = Compressor::new(good, Detector::Peak).expect("comp");
    assert_invalid(
        c.set_params(DynamicsParams { ratio: 0.0, ..good }),
        "set_params",
    );

    assert_invalid(Limiter::new(f64::NAN, 50.0, 0), "ceiling");
    assert_invalid(Limiter::new(-1.0, -1.0, 0), "release");
    assert_invalid(
        Limiter::new(-1.0, 50.0, MAX_LOOKAHEAD_SAMPLES + 1),
        "lookahead",
    );
    assert_invalid(Limiter::with_channels(-1.0, 50.0, 0, 0), "channels");

    let gp = NoiseGateParams::default();
    for p in [
        NoiseGateParams {
            hysteresis_db: -1.0,
            ..gp
        },
        NoiseGateParams {
            range_db: 6.0,
            ..gp
        },
        NoiseGateParams {
            hold_ms: f64::NAN,
            ..gp
        },
        NoiseGateParams {
            threshold_db: f64::INFINITY,
            ..gp
        },
    ] {
        assert_invalid(NoiseGate::new(p), "gate params");
    }
}

#[test]
fn process_before_prepare_is_an_error() {
    let mut block = Block::new(64, 2, SR_U).expect("blk");
    let mut c = Compressor::new(DynamicsParams::default(), Detector::Peak).expect("c");
    assert_invalid(c.process(&mut block), "compressor");
    let mut l = Limiter::new(-1.0, 50.0, 16).expect("l");
    assert_invalid(l.process(&mut block), "limiter");
    let mut g = NoiseGate::new(NoiseGateParams::default()).expect("g");
    assert_invalid(g.process(&mut block), "gate");

    // Changing lookahead requires a fresh prepare.
    c.prepare(SR_U, 64).expect("prep");
    c.process(&mut block).expect("prepared");
    c.set_params(DynamicsParams {
        lookahead_samples: 8,
        ..DynamicsParams::default()
    })
    .expect("set");
    assert_invalid(c.process(&mut block), "after lookahead change");
    c.prepare(SR_U, 64).expect("re-prep");
    c.process(&mut block).expect("ok");
}

fn check_nan_rejection<P: Processor + Clone>(mut p: P, what: &str) {
    let mut twin = p.clone();
    p.prepare(SR_U, 256).expect("prep");
    twin.prepare(SR_U, 256).expect("prep");
    let mut rng = XorShift64::new(0xBAD0_0000_0001);
    let input: Vec<f32> = (0..256 * 2).map(|_| rng.next_f32_signed() * 2.0).collect();
    let warm_a = run(&mut p, &input);
    let warm_b = run(&mut twin, &input);
    assert_eq!(warm_a, warm_b);
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let mut poisoned = input.clone();
        poisoned[101] = bad;
        let mut b = Block::from_interleaved(256, 2, SR_U, poisoned.clone()).expect("blk");
        assert_invalid(p.process(&mut b), what);
        for (x, y) in b.samples().iter().zip(poisoned.iter()) {
            assert_eq!(x.to_bits(), y.to_bits(), "{what}: block modified");
        }
    }
    assert_eq!(run(&mut p, &input), run(&mut twin, &input), "{what}: state");
}

#[test]
fn non_finite_input_is_rejected_without_touching_state() {
    check_nan_rejection(
        Compressor::new(
            DynamicsParams {
                lookahead_samples: 13,
                ..DynamicsParams::default()
            },
            Detector::Rms { window_ms: 5.0 },
        )
        .expect("c"),
        "compressor",
    );
    check_nan_rejection(Limiter::new(-3.0, 20.0, 32).expect("l"), "limiter");
    check_nan_rejection(
        NoiseGate::new(NoiseGateParams {
            threshold_db: -6.0,
            ..NoiseGateParams::default()
        })
        .expect("g"),
        "gate",
    );
}

#[test]
fn channel_mismatch_is_block_mismatch() {
    let mut l = Limiter::new(-1.0, 50.0, 4).expect("l");
    l.prepare(SR_U, 64).expect("prep");
    let mut mono = Block::new(64, 1, SR_U).expect("blk");
    assert!(matches!(
        l.process(&mut mono),
        Err(DspError::BlockMismatch(_))
    ));
    let mut c = Compressor::new(DynamicsParams::default(), Detector::Peak).expect("c");
    c.prepare(SR_U, 64).expect("prep");
    let mut other_rate = Block::new(64, 2, 44_100).expect("blk");
    assert!(matches!(
        c.process(&mut other_rate),
        Err(DspError::BlockMismatch(_))
    ));
}

// ---------------------------------------------------------------------------
// HR-G1902 regressions
// ---------------------------------------------------------------------------

/// `lookahead * channels` overflowing `usize` must be rejected by `prepare`
/// (no debug-build panic, no release-build wrap to an empty delay line) and
/// must leave the processor unprepared.
#[test]
fn prepare_rejects_lookahead_channel_overflow() {
    let huge = usize::MAX / 2 + 1;

    let mut lim = Limiter::with_channels(-1.0, 50.0, 2, huge).expect("construct");
    assert_invalid(
        lim.prepare(SR_U, 480),
        "limiter lookahead*channels overflow",
    );
    let mut lim = Limiter::with_channels(-1.0, 50.0, MAX_LOOKAHEAD_SAMPLES, huge).expect("c");
    assert_invalid(lim.prepare(SR_U, 480), "limiter max lookahead overflow");
    // Not prepared: process must still fail closed.
    let mut b = Block::from_interleaved(1, 1, SR_U, vec![0.5]).expect("blk");
    assert!(lim.process(&mut b).is_err(), "limiter must stay unprepared");

    let mut params = base_params(0.0);
    params.lookahead_samples = 2;
    let mut comp = Compressor::with_channels(params, Detector::Peak, huge).expect("construct");
    assert_invalid(
        comp.prepare(SR_U, 480),
        "compressor lookahead*channels overflow",
    );
    let mut b = Block::from_interleaved(1, 1, SR_U, vec![0.5]).expect("blk");
    assert!(
        comp.process(&mut b).is_err(),
        "compressor must stay unprepared"
    );
}

/// Sizes that do not overflow `usize` but exceed `isize::MAX` bytes are
/// reported as `InvalidConfig` instead of aborting on allocation.
#[test]
fn prepare_rejects_unallocatable_buffers() {
    let huge = usize::MAX / 2 + 1;

    let mut lim = Limiter::with_channels(-1.0, 50.0, 1, huge).expect("construct");
    assert_invalid(lim.prepare(SR_U, 480), "limiter delay capacity overflow");

    // Zero lookahead: the per-channel detector state alone is unallocatable.
    let mut comp = Compressor::with_channels(base_params(0.0), Detector::Peak, huge).expect("c");
    assert_invalid(
        comp.prepare(SR_U, 480),
        "compressor detector capacity overflow",
    );
}

/// When the peak exceeds the ceiling by more than the fixed-point resolution
/// (`2^32`), the limiter's gain floors to exactly zero. The reported gain
/// reduction must stay finite (the `-LEVEL_FLOOR_DB` floor), never `+inf`,
/// and the output must still respect the ceiling.
#[test]
fn limiter_gain_reduction_is_finite_when_gain_floors_to_zero() {
    for &(ceiling_db, amp) in &[(-120.0, 1.0e5f32), (0.0, 1.0e10f32)] {
        let lookahead = 4;
        let mut lim = Limiter::with_channels(ceiling_db, 50.0, lookahead, 1).expect("lim");
        lim.prepare(SR_U, 64).expect("prepare");
        let frames = 64;
        let mut b = Block::from_interleaved(frames, 1, SR_U, vec![amp; frames]).expect("blk");
        lim.process(&mut b).expect("process");
        let gr = lim.gain_reduction_db();
        assert!(
            gr.is_finite(),
            "ceiling {ceiling_db} dB, amp {amp}: gr = {gr}"
        );
        assert_eq!(gr, 200.0, "ceiling {ceiling_db} dB, amp {amp}: floor GR");
        let ceiling = lim.ceiling_lin();
        for (i, &s) in b.samples().iter().enumerate().skip(lookahead) {
            assert!(
                (s as f64).abs() <= ceiling,
                "sample {i}: |{s}| > ceiling {ceiling}"
            );
        }
    }
}
