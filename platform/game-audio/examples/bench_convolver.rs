//! Benchmark: zero-latency non-uniform partitioned FFT convolution reverb for 1 s, 2 s, 3 s, and
//! 4 s stereo impulse responses at 48 kHz in 256-frame blocks (offline, never opens speakers).
//! Reports min / avg / p50 / p95 / p99 / max and per-sub-block Stage-3 phase averages to show
//! that spread tail scheduling prevents single-block spikes.

use std::f32::consts::TAU;
use std::sync::Arc;
use std::time::Instant;

use game_audio::{PartitionedConvolver, PreparedIr};

const SAMPLE_RATE: u32 = 48_000;
const BLOCK_FRAMES: usize = 256;
const WARMUP_BLOCKS: usize = 64;
const MEASURED_BLOCKS: usize = 512; // 32 complete 16-block Stage-3 cycles

fn bench_room(seconds: usize) {
    let ir_frames = SAMPLE_RATE as usize * seconds;
    let mut state = 0xCAFE_BABE_1234_5678_u64 ^ (seconds as u64);
    let mut next_f32 = || -> f32 {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((state >> 40) as u32 as f32 / ((1u32 << 24) as f32)) * 2.0 - 1.0
    };

    let mut ir_l = vec![0.0_f32; ir_frames];
    let mut ir_r = vec![0.0_f32; ir_frames];
    let tau_frames = (seconds as f32 * 0.25) * SAMPLE_RATE as f32;
    for i in 0..ir_frames {
        let env = (-(i as f32) / tau_frames).exp();
        ir_l[i] = next_f32() * env * 0.05;
        ir_r[i] = next_f32() * env * 0.05;
    }
    let prepared = PreparedIr::from_stereo(&ir_l, &ir_r, SAMPLE_RATE).expect("valid stereo IR");
    let mut conv = PartitionedConvolver::new(ir_frames);
    let _ = conv.set_ir(Some(Arc::clone(&prepared)));

    let mut input = vec![0.0_f32; BLOCK_FRAMES * 2];
    for f in 0..BLOCK_FRAMES {
        let s = 0.25 * (TAU * 440.0 * (f as f32) / (SAMPLE_RATE as f32)).sin();
        input[f * 2] = s;
        input[f * 2 + 1] = -s;
    }
    let mut output = vec![0.0_f32; BLOCK_FRAMES * 2];

    for _ in 0..WARMUP_BLOCKS {
        conv.process_stereo(&input, &mut output, BLOCK_FRAMES);
    }

    let mut times_us = Vec::with_capacity(MEASURED_BLOCKS);
    let mut phase_sums = [0.0_f64; 16];
    let mut phase_counts = [0usize; 16];
    let mut checksum = 0.0_f64;

    for b in 0..MEASURED_BLOCKS {
        let t0 = Instant::now();
        conv.process_stereo(&input, &mut output, BLOCK_FRAMES);
        let us = t0.elapsed().as_secs_f64() * 1e6;
        times_us.push(us);
        phase_sums[b % 16] += us;
        phase_counts[b % 16] += 1;
        checksum += f64::from(output[0]) + f64::from(output[output.len() - 1]);
    }

    times_us.sort_by(|a, b| a.total_cmp(b));
    let avg_us = times_us.iter().sum::<f64>() / (times_us.len() as f64);
    let min_us = times_us[0];
    let p50_us = times_us[times_us.len() / 2];
    let p95_us = times_us[(times_us.len() * 95) / 100];
    let p99_us = times_us[(times_us.len() * 99) / 100];
    let max_us = times_us[times_us.len() - 1];
    let budget_us = (BLOCK_FRAMES as f64 / f64::from(SAMPLE_RATE)) * 1e6;

    println!(
        "[{seconds}.0 s stereo partitioned FFT convolution ({ir_frames} frames/ch)] @ 48 kHz / 256 frames (RT budget {budget_us:.1} us):\n  min={min_us:.1} us | avg={avg_us:.1} us ({:.2}% RT) | p50={p50_us:.1} us | p95={p95_us:.1} us | p99={p99_us:.1} us | max={max_us:.1} us | chk={checksum:.3}",
        (avg_us / budget_us) * 100.0
    );
    if seconds == 3 {
        print!("  Stage-3 16-phase avg (us):");
        for p in 0..16 {
            print!(" p{p}={:.1}", phase_sums[p] / (phase_counts[p] as f64));
        }
        println!();
    }
}

fn main() {
    for secs in [1, 2, 3, 4] {
        bench_room(secs);
    }
}
