//! Benchmark for `audio-dsp` processors: EqChain, Compressor, Limiter, NoiseGate,
//! FftConvolver, SpectralAnalyzer, GainAutomation, BiquadEffect, DelayEffect.

use std::hint::black_box;
use std::time::Instant;

use audio_dsp::automation::{AutomationCurve, AutomationPoint, GainAutomation, Interpolation};
use audio_dsp::block::{Block, XorShift64};
use audio_dsp::dynamics::{
    Compressor, Detector, DynamicsParams, Limiter, NoiseGate, NoiseGateParams,
};
use audio_dsp::effect::{BiquadEffect, DelayEffect};
use audio_dsp::filters::{EqChain, FilterEffect, RbjKind};
use audio_dsp::processor::Processor;
use audio_dsp::spectral::{FftConvolver, SpectralAnalyzer};

const SR: u32 = 48_000;
const CH: usize = 2;
const FRAMES: usize = 512;

fn make_signal(seed: u64, frames: usize) -> Block {
    let mut rng = XorShift64::new(seed);
    let mut blk = Block::new(frames, CH, SR).unwrap();
    for s in blk.samples_mut() {
        *s = rng.next_f32_signed() * 0.5;
    }
    blk
}

fn bench_proc<P: Processor>(name: &str, proc: &mut P, blocks: usize) {
    let seed = make_signal(0x1234_5678_9ABC_DEF0, FRAMES);
    let mut work = seed.clone();
    // Warmup
    for _ in 0..32 {
        work.samples_mut().copy_from_slice(seed.samples());
        proc.process(&mut work).unwrap();
    }
    let mut times_ns = Vec::with_capacity(blocks);
    let mut chk = 0.0_f64;
    for _ in 0..blocks {
        work.samples_mut().copy_from_slice(seed.samples());
        let t0 = Instant::now();
        proc.process(&mut work).unwrap();
        times_ns.push(t0.elapsed().as_nanos() as u64);
        chk += f64::from(black_box(work.samples()[0]))
            + f64::from(black_box(work.samples()[work.samples().len() - 1]));
    }
    times_ns.sort_unstable();
    let p50 = times_ns[blocks / 2] as f64 / 1e3;
    let p99 = times_ns[(blocks * 99) / 100] as f64 / 1e3;
    let max = times_ns[blocks - 1] as f64 / 1e3;
    let mfps = (FRAMES as f64) / p50;
    println!(
        "[{name:24}] p50={p50:6.2} us | p99={p99:6.2} us | max={max:6.2} us | {mfps:6.2} Mframes/s | chk={chk:.3}"
    );
}

fn main() {
    let mut eq = EqChain::new(vec![
        FilterEffect::new(RbjKind::HighPass, 80.0, 0.707).unwrap(),
        FilterEffect::new(RbjKind::LowShelf { gain_db: 2.5 }, 160.0, 0.707).unwrap(),
        FilterEffect::new(RbjKind::Peaking { gain_db: -3.0 }, 420.0, 1.4).unwrap(),
        FilterEffect::new(RbjKind::Peaking { gain_db: 1.5 }, 1800.0, 1.0).unwrap(),
        FilterEffect::new(RbjKind::Peaking { gain_db: 2.0 }, 5200.0, 0.9).unwrap(),
        FilterEffect::new(RbjKind::HighShelf { gain_db: 1.5 }, 10_000.0, 0.707).unwrap(),
        FilterEffect::new(RbjKind::Notch, 120.0, 8.0).unwrap(),
        FilterEffect::new(RbjKind::LowPass, 18_000.0, 0.707).unwrap(),
    ])
    .unwrap();
    eq.prepare(SR, FRAMES).unwrap();
    bench_proc("eq_chain_8band_stereo", &mut eq, 400);

    let mut comp_peak = Compressor::new(
        DynamicsParams {
            threshold_db: -18.0,
            ratio: 4.0,
            knee_db: 6.0,
            attack_ms: 5.0,
            release_ms: 80.0,
            makeup_db: 3.0,
            lookahead_samples: 64,
        },
        Detector::Peak,
    )
    .unwrap();
    comp_peak.prepare(SR, FRAMES).unwrap();
    bench_proc("compressor_peak_la64", &mut comp_peak, 400);

    let mut comp_rms = Compressor::new(
        DynamicsParams {
            threshold_db: -18.0,
            ratio: 4.0,
            knee_db: 6.0,
            attack_ms: 5.0,
            release_ms: 80.0,
            makeup_db: 3.0,
            lookahead_samples: 0,
        },
        Detector::Rms { window_ms: 10.0 },
    )
    .unwrap();
    comp_rms.prepare(SR, FRAMES).unwrap();
    bench_proc("compressor_rms", &mut comp_rms, 400);

    let mut lim = Limiter::new(-1.0, 50.0, 128).unwrap();
    lim.prepare(SR, FRAMES).unwrap();
    bench_proc("limiter_la128", &mut lim, 400);

    let mut gate = NoiseGate::new(NoiseGateParams::default()).unwrap();
    gate.prepare(SR, FRAMES).unwrap();
    bench_proc("noise_gate", &mut gate, 400);

    let mut rng = XorShift64::new(0xC0FF_EE00_0001);
    let ir: Vec<f32> = (0..2048)
        .map(|i| rng.next_f32_signed() * (-(i as f32) * 0.002).exp())
        .collect();
    let mut conv = FftConvolver::new(ir, FRAMES).unwrap();
    conv.prepare(SR, FRAMES).unwrap();
    bench_proc("fft_convolver_2048", &mut conv, 400);

    let mut bq = BiquadEffect::new(1500.0, 0.707).unwrap();
    bq.prepare(SR, FRAMES).unwrap();
    bench_proc("biquad_stereo", &mut bq, 400);

    let mut delay = DelayEffect::with_channels(47, CH);
    delay.prepare(SR, FRAMES).unwrap();
    bench_proc("delay_47", &mut delay, 400);

    let pts: Vec<AutomationPoint> = (0..64)
        .map(|i| AutomationPoint {
            sample: i * 4096,
            value: 0.4 + 0.5 * ((i % 2) as f32),
            mode: Interpolation::Linear,
        })
        .collect();
    let mut auto = GainAutomation::new(AutomationCurve::new(pts).unwrap());
    auto.prepare(SR, FRAMES).unwrap();
    bench_proc("gain_automation_64pts", &mut auto, 400);

    // SpectralAnalyzer
    let mut spec = SpectralAnalyzer::new(2048).unwrap();
    let sig: Vec<f32> = (0..2048).map(|i| ((i as f32) * 0.1).sin()).collect();
    let mut mags = vec![0.0_f32; 2048];
    for _ in 0..16 {
        spec.magnitude_spectrum(&sig, &mut mags).unwrap();
    }
    let mut times_ns = Vec::with_capacity(400);
    let mut chk = 0.0_f64;
    for _ in 0..400 {
        let t0 = Instant::now();
        spec.magnitude_spectrum(&sig, &mut mags).unwrap();
        times_ns.push(t0.elapsed().as_nanos() as u64);
        chk += f64::from(black_box(mags[10]));
    }
    times_ns.sort_unstable();
    let p50 = times_ns[200] as f64 / 1e3;
    let p99 = times_ns[396] as f64 / 1e3;
    let max = times_ns[399] as f64 / 1e3;
    println!(
        "[spectral_analyzer_2048  ] p50={p50:6.2} us | p99={p99:6.2} us | max={max:6.2} us | chk={chk:.3}"
    );
}
