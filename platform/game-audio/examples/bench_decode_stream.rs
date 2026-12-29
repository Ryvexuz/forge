//! Benchmark: opening, full in-memory decoding, seeking, and disk streaming of
//! FLAC, Ogg Vorbis, Ogg Opus, and MP3 fixtures.

use std::hint::black_box;
use std::path::PathBuf;
use std::time::Instant;

use game_audio::{AudioLimits, LoopRegion, StreamWorker, load_file};

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(name)
}

fn bench_load(name: &str, iters: usize) {
    let path = fixture(name);
    let limits = AudioLimits::for_memory();
    // Warmup (page cache + once-locks)
    let first = load_file(&path, &limits).expect("warmup load");
    let frames = first.frames();
    let channels = first.channels();

    let mut times_us = Vec::with_capacity(iters);
    let mut chk = 0.0_f64;
    for _ in 0..iters {
        let t0 = Instant::now();
        let data = load_file(&path, &limits).expect("bench load");
        let us = t0.elapsed().as_secs_f64() * 1e6;
        times_us.push(us);
        chk += f64::from(black_box(data.samples()[0]))
            + f64::from(black_box(data.samples()[data.samples().len() - 1]));
    }
    times_us.sort_by(|a, b| a.total_cmp(b));
    let med = times_us[iters / 2];
    let min = times_us[0];
    let max = times_us[iters - 1];
    let mfps = (frames as f64) / med;
    println!(
        "[load_file {name}] {frames} frames x {channels}ch | min={min:.1} us | med={med:.1} us | max={max:.1} us | {mfps:.2} Mframes/s | chk={chk:.3}"
    );
}

fn bench_stream_open(worker: &StreamWorker, name: &str, start_frame: u64, iters: usize) {
    let path = fixture(name);
    let limits = AudioLimits::for_stream();
    let loop_region = LoopRegion::new(10_000, 80_000);
    // Warmup
    {
        let s = worker
            .open_stream(&path, &limits, loop_region, start_frame)
            .expect("warmup stream open");
        s.signal_stop();
        worker.sync_pump();
    }

    let mut times_us = Vec::with_capacity(iters);
    for _ in 0..iters {
        let t0 = Instant::now();
        let s = worker
            .open_stream(&path, &limits, loop_region, start_frame)
            .expect("bench stream open");
        let us = t0.elapsed().as_secs_f64() * 1e6;
        times_us.push(us);
        s.signal_stop();
        worker.sync_pump();
    }
    times_us.sort_by(|a, b| a.total_cmp(b));
    let med = times_us[iters / 2];
    let min = times_us[0];
    let max = times_us[iters - 1];
    println!(
        "[open_stream {name} @{start_frame}] min={min:.1} us | med={med:.1} us | max={max:.1} us"
    );
}

fn main() {
    for name in [
        "tune.flac",
        "tune_vorbis.ogg",
        "tune_opus.ogg",
        "tune.mp3",
        "six_vorbis.ogg",
        "six_opus.ogg",
    ] {
        bench_load(name, 15);
    }

    let worker = StreamWorker::new();
    for name in ["tune.flac", "tune_vorbis.ogg", "tune_opus.ogg", "tune.mp3"] {
        bench_stream_open(&worker, name, 0, 15);
        bench_stream_open(&worker, name, 50_000, 15);
    }
}
