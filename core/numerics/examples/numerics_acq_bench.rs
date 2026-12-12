use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use core::f64::consts::PI;
use numerics::dense::{DMatrix, DVector};
use numerics::fft::{fft_std, Complex, FftPlan};
use numerics::sparse::CsrMatrix;

struct CountingAlloc;

static ALLOC_CALLS: AtomicUsize = AtomicUsize::new(0);
static ALLOC_BYTES: AtomicUsize = AtomicUsize::new(0);
static LIVE_BYTES: AtomicUsize = AtomicUsize::new(0);
static PEAK_LIVE_BYTES: AtomicUsize = AtomicUsize::new(0);

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

// SAFETY: CountingAlloc forwards directly to System while tracking live bytes atomically.
unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: `layout` satisfies the GlobalAlloc precondition forwarded from caller.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            ALLOC_CALLS.fetch_add(1, Ordering::Relaxed);
            let sz = layout.size();
            ALLOC_BYTES.fetch_add(sz, Ordering::Relaxed);
            let cur = LIVE_BYTES.fetch_add(sz, Ordering::Relaxed) + sz;
            let mut peak = PEAK_LIVE_BYTES.load(Ordering::Relaxed);
            while cur > peak {
                match PEAK_LIVE_BYTES.compare_exchange_weak(
                    peak,
                    cur,
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => break,
                    Err(actual) => peak = actual,
                }
            }
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE_BYTES.fetch_sub(layout.size(), Ordering::Relaxed);
        // SAFETY: `ptr` and `layout` were originally allocated by `System::alloc`.
        unsafe { System.dealloc(ptr, layout) };
    }
}

#[derive(Clone, Copy)]
struct MemStats {
    alloc_calls: usize,
    alloc_bytes: usize,
    peak_delta_bytes: usize,
}

fn measure_mem<R, F: FnOnce() -> R>(f: F) -> (R, f64, MemStats) {
    let base_live = LIVE_BYTES.load(Ordering::Relaxed);
    PEAK_LIVE_BYTES.store(base_live, Ordering::Relaxed);
    let calls0 = ALLOC_CALLS.load(Ordering::Relaxed);
    let bytes0 = ALLOC_BYTES.load(Ordering::Relaxed);
    let t0 = Instant::now();
    let res = f();
    let ms = t0.elapsed().as_secs_f64() * 1e3;
    let calls1 = ALLOC_CALLS.load(Ordering::Relaxed);
    let bytes1 = ALLOC_BYTES.load(Ordering::Relaxed);
    let peak = PEAK_LIVE_BYTES.load(Ordering::Relaxed);
    (
        res,
        ms,
        MemStats {
            alloc_calls: calls1.saturating_sub(calls0),
            alloc_bytes: bytes1.saturating_sub(bytes0),
            peak_delta_bytes: peak.saturating_sub(base_live),
        },
    )
}

fn build_spd(n: usize) -> (DMatrix, DVector) {
    let mut a = DMatrix::zeros(n, n);
    for i in 0..n {
        for j in 0..n {
            a[(i, j)] = if i == j {
                (n as f64) * 2.0 + 1.0
            } else {
                let d = (i as isize - j as isize).unsigned_abs() as f64;
                1.0 / (d + 1.0)
            };
        }
    }
    let x_true = DVector::from_vec((0..n).map(|i| ((i as f64) * 0.13).sin() + 1.0).collect());
    let b = a.mul_vec(&x_true).unwrap();
    (a, b)
}

fn rel_res(a: &DMatrix, x: &DVector, b: &DVector) -> f64 {
    let ax = a.mul_vec(x).unwrap();
    let mut r_sq = 0.0;
    for i in 0..b.len() {
        let d = ax.data[i] - b.data[i];
        r_sq += d * d;
    }
    r_sq.sqrt() / b.norm_l2().max(1e-30)
}

fn main() {
    println!("=== DENSE SOLVER BENCHMARK (std vs faer) ===");
    println!(
        "{:<8} {:<10} {:>10} {:>10} {:>12} {:>10} {:>12}",
        "Size", "Solver", "Cold(ms)", "Warm(ms)", "Residual", "Allocs", "PeakMem(KB)"
    );

    for &n in &[64usize, 128, 256, 512] {
        let (a, b) = build_spd(n);
        let warm_iters = if n <= 128 { 10 } else if n <= 256 { 5 } else { 3 };

        // std Cholesky
        let (x_cs, cold_cs, mem_cs) = measure_mem(|| a.solve_cholesky_std(&b).unwrap());
        let res_cs = rel_res(&a, &x_cs, &b);
        let t0 = Instant::now();
        for _ in 0..warm_iters {
            std::hint::black_box(a.solve_cholesky_std(&b).unwrap());
        }
        let warm_cs = t0.elapsed().as_secs_f64() * 1e3 / (warm_iters as f64);
        println!(
            "{:<8} {:<10} {:>10.3} {:>10.3} {:>12.3e} {:>10} {:>12.1}",
            format!("{n}x{n}"),
            "std_chol",
            cold_cs,
            warm_cs,
            res_cs,
            mem_cs.alloc_calls,
            mem_cs.peak_delta_bytes as f64 / 1024.0
        );

        // faer Cholesky
        let (x_cf, cold_cf, mem_cf) = measure_mem(|| a.solve_cholesky_faer(&b).unwrap());
        let res_cf = rel_res(&a, &x_cf, &b);
        let t0 = Instant::now();
        for _ in 0..warm_iters {
            std::hint::black_box(a.solve_cholesky_faer(&b).unwrap());
        }
        let warm_cf = t0.elapsed().as_secs_f64() * 1e3 / (warm_iters as f64);
        println!(
            "{:<8} {:<10} {:>10.3} {:>10.3} {:>12.3e} {:>10} {:>12.1}",
            format!("{n}x{n}"),
            "faer_chol",
            cold_cf,
            warm_cf,
            res_cf,
            mem_cf.alloc_calls,
            mem_cf.peak_delta_bytes as f64 / 1024.0
        );

        // std LU
        let (x_ls, cold_ls, mem_ls) = measure_mem(|| a.solve_lu_std(&b).unwrap());
        let res_ls = rel_res(&a, &x_ls, &b);
        let t0 = Instant::now();
        for _ in 0..warm_iters {
            std::hint::black_box(a.solve_lu_std(&b).unwrap());
        }
        let warm_ls = t0.elapsed().as_secs_f64() * 1e3 / (warm_iters as f64);
        println!(
            "{:<8} {:<10} {:>10.3} {:>10.3} {:>12.3e} {:>10} {:>12.1}",
            format!("{n}x{n}"),
            "std_lu",
            cold_ls,
            warm_ls,
            res_ls,
            mem_ls.alloc_calls,
            mem_ls.peak_delta_bytes as f64 / 1024.0
        );

        // faer LU
        let (x_lf, cold_lf, mem_lf) = measure_mem(|| a.solve_lu_faer(&b).unwrap());
        let res_lf = rel_res(&a, &x_lf, &b);
        let t0 = Instant::now();
        for _ in 0..warm_iters {
            std::hint::black_box(a.solve_lu_faer(&b).unwrap());
        }
        let warm_lf = t0.elapsed().as_secs_f64() * 1e3 / (warm_iters as f64);
        println!(
            "{:<8} {:<10} {:>10.3} {:>10.3} {:>12.3e} {:>10} {:>12.1}",
            format!("{n}x{n}"),
            "faer_lu",
            cold_lf,
            warm_lf,
            res_lf,
            mem_lf.alloc_calls,
            mem_lf.peak_delta_bytes as f64 / 1024.0
        );
    }

    println!("\n=== SPARSE SPD BENCHMARK (2000-DOF 1D Poisson/Beam-like Tridiagonal: CG vs faer LLT) ===");
    let sp_n = 2000;
    let mut triplets = Vec::with_capacity(sp_n * 3);
    for i in 0..sp_n {
        triplets.push((i, i, 2.001));
        if i + 1 < sp_n {
            triplets.push((i, i + 1, -1.0));
            triplets.push((i + 1, i, -1.0));
        }
    }
    let sp = CsrMatrix::from_triplets(sp_n, sp_n, &triplets).unwrap();
    let sp_x_true = DVector::from_vec((0..sp_n).map(|i| (i as f64 * 0.01).sin()).collect());
    let sp_b = sp.mul_vec(&sp_x_true).unwrap();

    let ((x_cg, cg_iters), ms_cg, mem_cg) = measure_mem(|| sp.cg_solve(&sp_b, 1e-10, 10_000).unwrap());
    let ax_cg = sp.mul_vec(&x_cg).unwrap();
    let res_cg = ax_cg.data.iter().zip(&sp_b.data).map(|(a, b)| (a - b).powi(2)).sum::<f64>().sqrt() / sp_b.norm_l2();
    println!(
        "sparse_cg (iters={cg_iters}): time={ms_cg:.3}ms residual={res_cg:.3e} allocs={} peak_kb={:.1}",
        mem_cg.alloc_calls,
        mem_cg.peak_delta_bytes as f64 / 1024.0
    );

    let (x_sp_f, ms_sp_f, mem_sp_f) = measure_mem(|| sp.cholesky_solve_faer(&sp_b).unwrap());
    let ax_sp_f = sp.mul_vec(&x_sp_f).unwrap();
    let res_sp_f = ax_sp_f.data.iter().zip(&sp_b.data).map(|(a, b)| (a - b).powi(2)).sum::<f64>().sqrt() / sp_b.norm_l2();
    println!(
        "sparse_faer_llt: time={ms_sp_f:.3}ms residual={res_sp_f:.3e} allocs={} peak_kb={:.1}",
        mem_sp_f.alloc_calls,
        mem_sp_f.peak_delta_bytes as f64 / 1024.0
    );

    println!("\n=== FFT BENCHMARK (std radix-2 vs rustfft FftPlan) ===");
    println!(
        "{:<8} {:<12} {:>10} {:>10} {:>12} {:>10} {:>12}",
        "Points", "Impl", "Cold(ms)", "Warm(ms)", "MaxParityErr", "Allocs", "AllocBytes(KB)"
    );
    for &n in &[1024usize, 8192, 65536] {
        let signal: Vec<Complex> = (0..n)
            .map(|k| {
                let t = (k as f64) / (n as f64);
                Complex::new((2.0 * PI * 7.0 * t).cos(), 0.5 * (2.0 * PI * 19.0 * t).sin())
            })
            .collect();
        let warm_iters = if n <= 1024 { 200 } else if n <= 8192 { 50 } else { 10 };

        let (spec_std, cold_std, mem_std) = measure_mem(|| fft_std(&signal).unwrap());
        let t0 = Instant::now();
        for _ in 0..warm_iters {
            std::hint::black_box(fft_std(&signal).unwrap());
        }
        let warm_std = t0.elapsed().as_secs_f64() * 1e3 / (warm_iters as f64);
        println!(
            "{:<8} {:<12} {:>10.3} {:>10.3} {:>12} {:>10} {:>12.1}",
            n,
            "fft_std",
            cold_std,
            warm_std,
            "ref",
            mem_std.alloc_calls,
            mem_std.alloc_bytes as f64 / 1024.0
        );

        let ((plan, spec_rustfft), cold_rf, mem_rf) = measure_mem(|| {
            let plan = FftPlan::new(n).unwrap();
            let out = plan.forward(&signal).unwrap();
            (plan, out)
        });
        let max_err = spec_std
            .iter()
            .zip(&spec_rustfft)
            .map(|(a, b)| (a.re - b.re).abs().max((a.im - b.im).abs()))
            .fold(0.0_f64, f64::max);
        let mut work_buf = signal.clone();
        let mut scratch = vec![numerics::fft::FftComplex::new(0.0, 0.0); plan.scratch_len()];
        let (_, warm_rf_total, mem_rf_warm) = measure_mem(|| {
            for _ in 0..warm_iters {
                work_buf.copy_from_slice(&signal);
                plan.forward_in_place_with_scratch(&mut work_buf, &mut scratch)
                    .unwrap();
                std::hint::black_box(&work_buf);
            }
        });
        let warm_rf = warm_rf_total / (warm_iters as f64);
        println!(
            "{:<8} {:<12} {:>10.3} {:>10.3} {:>12.3e} {:>10} {:>12.1}",
            n,
            "rustfft",
            cold_rf,
            warm_rf,
            max_err,
            mem_rf.alloc_calls,
            (mem_rf_warm.alloc_bytes / warm_iters) as f64 / 1024.0
        );
    }
}
