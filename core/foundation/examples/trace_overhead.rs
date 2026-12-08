use foundation::trace;
use std::hint::black_box;
use std::time::Instant;

fn main() {
    const N: usize = 10_000_000;
    trace::set_enabled(false);

    let t0 = Instant::now();
    let mut acc0 = 0_u64;
    for i in 0..N {
        acc0 = acc0.wrapping_add(black_box(i as u64));
    }
    let empty_ns = t0.elapsed().as_nanos() as f64;
    black_box(acc0);

    let t1 = Instant::now();
    let mut acc1 = 0_u64;
    for i in 0..N {
        let _g = trace::span("disabled");
        acc1 = acc1.wrapping_add(black_box(i as u64));
    }
    let disabled_ns = t1.elapsed().as_nanos() as f64;
    black_box(acc1);

    let ratio = disabled_ns / empty_ns.max(1.0);
    println!(
        "trace_overhead ({N} iters): empty={:.2}ms disabled_span={:.2}ms ratio={:.2}x",
        empty_ns / 1e6,
        disabled_ns / 1e6,
        ratio
    );
}
