//! Benchmark for `audio-device` hot paths: SpscRing push/pop, PCM sample_convert,
//! interleave/deinterleave, Biquad::process_block, DcBlocker, and level_meter.

use std::hint::black_box;
use std::time::Instant;

use audio_device::biquad::{Biquad, FilterKind, design};
use audio_device::dc_blocker::DcBlocker;
use audio_device::fir_design::{self, Fir, FirKind, Window};
use audio_device::level_meter;
use audio_device::ring::SpscRing;
use audio_device::sample_convert::{
    ClipPolicy, SampleFormat, decode_to_f32, deinterleave, encode_from_f32, interleave, peak_dbfs,
};

fn bench_fn<F: FnMut() -> f64>(name: &str, iters: usize, mut f: F) {
    black_box(f());
    let mut times_us = Vec::with_capacity(iters);
    let mut chk = 0.0_f64;
    for _ in 0..iters {
        let t0 = Instant::now();
        chk += black_box(f());
        times_us.push(t0.elapsed().as_secs_f64() * 1e6);
    }
    times_us.sort_by(|a, b| a.total_cmp(b));
    let med = times_us[iters / 2];
    let min = times_us[0];
    let max = times_us[iters - 1];
    println!("[{name:28}] min={min:7.2} us | med={med:7.2} us | max={max:7.2} us | chk={chk:.3}");
}

fn main() {
    const N: usize = 48_000 * 2; // 1 second stereo
    let samples: Vec<f32> = (0..N).map(|i| ((i as f32) * 0.013).sin() * 0.85).collect();

    // 1. SpscRing push_slice + pop_slice across wrap boundary (4096-sample chunks, 64x)
    let (mut tx, mut rx) = SpscRing::<f32>::new(8_192).into_split();
    let chunk = &samples[..4_096];
    let mut dst = vec![0.0_f32; 4_096];
    // Offset head/tail so every call wraps around capacity
    tx.push_slice(&samples[..2_000]);
    rx.pop_slice(&mut dst[..2_000]);
    bench_fn("spsc_ring_256k_samples", 41, || {
        let mut s = 0.0_f64;
        for _ in 0..64 {
            tx.push_slice(chunk);
            rx.pop_slice(&mut dst);
            s += f64::from(dst[0]);
        }
        s
    });

    // 2. Sample format encode/decode
    let i16_bytes = encode_from_f32(SampleFormat::I16, &samples, ClipPolicy::Clamp).unwrap();
    let i24_bytes = encode_from_f32(SampleFormat::I24Packed, &samples, ClipPolicy::Clamp).unwrap();
    let i32_bytes = encode_from_f32(SampleFormat::I32, &samples, ClipPolicy::Clamp).unwrap();
    let f32_bytes = encode_from_f32(SampleFormat::F32, &samples, ClipPolicy::Clamp).unwrap();

    bench_fn("decode_i16_96k", 41, || {
        let v = decode_to_f32(SampleFormat::I16, &i16_bytes).unwrap();
        f64::from(v[0] + v[v.len() - 1])
    });
    bench_fn("decode_i24packed_96k", 41, || {
        let v = decode_to_f32(SampleFormat::I24Packed, &i24_bytes).unwrap();
        f64::from(v[0] + v[v.len() - 1])
    });
    bench_fn("decode_i32_96k", 41, || {
        let v = decode_to_f32(SampleFormat::I32, &i32_bytes).unwrap();
        f64::from(v[0] + v[v.len() - 1])
    });
    bench_fn("decode_f32_96k", 41, || {
        let v = decode_to_f32(SampleFormat::F32, &f32_bytes).unwrap();
        f64::from(v[0] + v[v.len() - 1])
    });
    bench_fn("encode_i16_96k", 41, || {
        let b = encode_from_f32(SampleFormat::I16, &samples, ClipPolicy::Clamp).unwrap();
        f64::from(b[0]) + f64::from(b[b.len() - 1])
    });
    bench_fn("encode_i24packed_96k", 41, || {
        let b = encode_from_f32(SampleFormat::I24Packed, &samples, ClipPolicy::Clamp).unwrap();
        f64::from(b[0]) + f64::from(b[b.len() - 1])
    });

    // 3. Interleave / deinterleave (stereo)
    let planes = deinterleave(&samples, 2).unwrap();
    let plane_refs: Vec<&[f32]> = planes.iter().map(Vec::as_slice).collect();
    bench_fn("interleave_2ch_48k", 41, || {
        let v = interleave(&plane_refs).unwrap();
        f64::from(v[0] + v[v.len() - 1])
    });
    bench_fn("deinterleave_2ch_48k", 41, || {
        let p = deinterleave(&samples, 2).unwrap();
        f64::from(p[0][0] + p[1][p[1].len() - 1])
    });

    // 4. Biquad, DcBlocker, level_meter
    let coeffs = design(FilterKind::LowPass, 48_000.0, 2_000.0, 0.707).unwrap();
    let mut bq = Biquad::new(coeffs);
    let mut work = samples.clone();
    bench_fn("biquad_process_96k", 41, || {
        work.copy_from_slice(&samples);
        bq.process_block(&mut work);
        f64::from(work[0] + work[work.len() - 1])
    });

    let mut dc = DcBlocker::new(48_000.0, 20.0, 2).unwrap();
    bench_fn("dc_blocker_2ch_48k", 41, || {
        work.copy_from_slice(&samples);
        dc.process_interleaved(&mut work).unwrap();
        f64::from(work[0] + work[work.len() - 1])
    });

    let taps = fir_design::design(
        FirKind::LowPass { cutoff_hz: 6_000.0 },
        127,
        48_000.0,
        Window::Kaiser { beta: 6.0 },
    )
    .unwrap();
    let mut fir = Fir::new(taps);
    let mut fir_out = vec![0.0_f32; N];
    bench_fn("fir_127tap_96k", 15, || {
        fir.process_block(&samples, &mut fir_out);
        f64::from(fir_out[0] + fir_out[fir_out.len() - 1])
    });

    bench_fn("peak_dbfs_96k", 41, || peak_dbfs(&samples).unwrap());
    bench_fn("level_meter_rms_96k", 41, || {
        level_meter::rms(&samples).unwrap()
    });
}
