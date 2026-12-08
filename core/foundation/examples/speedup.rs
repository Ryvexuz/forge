use foundation::jobs::ThreadPool;
use std::hint::black_box;
use std::time::Instant;

fn alu_work(seed: usize) -> u64 {
    let mut x = (seed as u64).wrapping_add(0x9e37_79b9_7f4a_7c15);
    for _ in 0..80_000 {
        x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        x ^= x >> 29;
    }
    x
}

fn main() {
    let items = 4096;
    let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);

    let t1_start = Instant::now();
    let pool1 = ThreadPool::new(1);
    let _ = pool1.parallel_for(items, |i| {
        black_box(alu_work(i));
    });
    let t1 = t1_start.elapsed().as_secs_f64();
    println!("workers=1 time={:.4}s speedup=1.00x efficiency=1.000", t1);

    let mut counts = vec![2, 4, 8, 16];
    if cores > 16 && !counts.contains(&cores) {
        counts.push(cores);
    }
    for &w in &counts {
        if w > cores {
            continue;
        }
        let pool = ThreadPool::new(w);
        let start = Instant::now();
        let _ = pool.parallel_for(items, |i| {
            black_box(alu_work(i));
        });
        let tw = start.elapsed().as_secs_f64();
        let speedup = t1 / tw;
        let eff = speedup / (w as f64);
        println!("workers={w} time={tw:.4}s speedup={speedup:.2}x efficiency={eff:.3}");
    }
}
