//! Simple micro-benchmark timing helper (`std::hint::black_box`).

use std::time::{Duration, Instant};

pub fn measure<F, R>(iters: usize, mut f: F) -> Duration
where
    F: FnMut() -> R,
{
    let start = Instant::now();
    for _ in 0..iters {
        std::hint::black_box(f());
    }
    start.elapsed()
}

pub fn speedup_ratio(naive: Duration, accel: Duration) -> f64 {
    let a = accel.as_secs_f64().max(1e-12);
    naive.as_secs_f64() / a
}
