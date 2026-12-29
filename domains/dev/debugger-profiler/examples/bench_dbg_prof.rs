//! Benchmark for `debugger-profiler` hot paths: `parse_folded`, `to_folded`,
//! `inclusive_counts`, `LogHistogram::record`/`summary`, and `demangle`.

use std::hint::black_box;
use std::time::Instant;

use debugger_profiler::demangle::demangle;
use debugger_profiler::flame_fold::parse_folded;
use debugger_profiler::log_histogram::LogHistogram;

fn bench_fn<F: FnMut() -> usize>(name: &str, iters: usize, mut f: F) {
    black_box(f());
    let mut times_us = Vec::with_capacity(iters);
    let mut chk = 0usize;
    for _ in 0..iters {
        let t0 = Instant::now();
        chk = chk.wrapping_add(black_box(f()));
        times_us.push(t0.elapsed().as_secs_f64() * 1e6);
    }
    times_us.sort_by(|a, b| a.total_cmp(b));
    let min = times_us[0];
    let med = times_us[iters / 2];
    let max = times_us[iters - 1];
    println!("[{name:28}] min={min:8.1} us | med={med:8.1} us | max={max:8.1} us | chk={chk}");
}

fn main() {
    // Build a realistic 10,000-line folded flamegraph profile
    let mut folded = String::with_capacity(1_200_000);
    for i in 0..10_000usize {
        let a = i % 17;
        let b = (i / 17) % 23;
        let c = (i / 391) % 31;
        folded.push_str(&format!(
            "main;engine::tick_{a};subsystem::step_{b};kernel::inner_{c};leaf::work_{} {}\n",
            i % 64,
            (i % 97) + 1
        ));
    }

    bench_fn("flame_parse_folded_10k", 11, || {
        let p = parse_folded(&folded).unwrap();
        p.total() as usize
    });

    let profile = parse_folded(&folded).unwrap();
    bench_fn("flame_to_folded_10k", 11, || profile.to_folded().len());
    bench_fn("flame_inclusive_counts", 15, || {
        profile.inclusive_counts().len()
    });

    // LogHistogram: 200k records + 200 summaries
    bench_fn("log_hist_record_200k", 15, || {
        let mut h = LogHistogram::new(7, 10_000_000).unwrap();
        let mut x = 123_456_789u64;
        for _ in 0..200_000 {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
            h.record(x % 10_000_000).unwrap();
        }
        let s = h.summary().unwrap();
        (s.p99 + s.p50) as usize
    });

    let syms = [
        "_ZN4core3ptr13drop_in_place17h0123456789abcdefE",
        "_ZN10game_audio5mixer5Mixer13process_block17habcdef0123456789E",
        "_ZN5alloc3vec16Vec$LT$T$C$A$GT$4push17h1122334455667788E",
        "_RNvCs1234_9audio_dsp6filter7process",
        "_RNvMNtCs4abc_3daw7sessionNtB2_10DawSession14mixdown_stereo",
    ];
    bench_fn("demangle_20k_symbols", 15, || {
        let mut acc = 0usize;
        for i in 0..20_000 {
            if let Some(d) = demangle(syms[i % syms.len()]) {
                acc += d.without_hash.len();
            }
        }
        acc
    });
}
