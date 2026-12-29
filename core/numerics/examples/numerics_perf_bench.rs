use std::alloc::{GlobalAlloc, Layout, System};
use std::f64::consts::PI;
use std::hint::black_box;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use numerics::dense::{DMatrix, DVector};
use numerics::fft::{Complex, FftComplex, FftPlan, PreparedFft};
use numerics::nedo::{MeshFairingProblem, NedoConfig, NedoCpuOptimizer, NedoHistory};
use numerics::sparse::{CsrMatrix, SparseCholeskyFactor};
use numerics::sparse_eigen::{SparseEigenConfig, sparse_generalized_eigen_smallest};

struct CountingAlloc;

static ALLOC_CALLS: AtomicUsize = AtomicUsize::new(0);
static ALLOC_BYTES: AtomicUsize = AtomicUsize::new(0);

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

// SAFETY: Forwards allocation requests directly to System while counting calls and bytes atomically.
unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: Caller upholds GlobalAlloc layout preconditions.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            ALLOC_CALLS.fetch_add(1, Ordering::Relaxed);
            ALLOC_BYTES.fetch_add(layout.size(), Ordering::Relaxed);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: Pointer and layout came from System::alloc above.
        unsafe { System.dealloc(ptr, layout) };
    }
}

fn time_case<R>(name: &str, f: impl FnOnce() -> R) -> R {
    let c0 = ALLOC_CALLS.load(Ordering::Relaxed);
    let b0 = ALLOC_BYTES.load(Ordering::Relaxed);
    let t0 = Instant::now();
    let res = f();
    let ms = t0.elapsed().as_secs_f64() * 1e3;
    let calls = ALLOC_CALLS.load(Ordering::Relaxed).saturating_sub(c0);
    let kb = ALLOC_BYTES.load(Ordering::Relaxed).saturating_sub(b0) as f64 / 1024.0;
    println!("{name:<28} {ms:>10.3} ms | allocs={calls:<7} alloc_kb={kb:>10.1}");
    res
}

fn laplacian_2d_triplets(g: usize, diag_boost: f64, asym: f64) -> Vec<(usize, usize, f64)> {
    let mut t = Vec::with_capacity(g * g * 5);
    for r in 0..g {
        for c in 0..g {
            let idx = r * g + c;
            t.push((idx, idx, 4.0 + diag_boost));
            if r > 0 {
                t.push((idx, idx - g, -1.0 - asym));
            }
            if r + 1 < g {
                t.push((idx, idx + g, -1.0 + asym));
            }
            if c > 0 {
                t.push((idx, idx - 1, -1.0 - asym));
            }
            if c + 1 < g {
                t.push((idx, idx + 1, -1.0 + asym));
            }
        }
    }
    t
}

fn build_spd_dense(n: usize) -> (DMatrix, DVector) {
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
    let x = DVector::from_vec((0..n).map(|i| ((i as f64) * 0.13).sin() + 1.0).collect());
    let b = a.mul_vec(&x).unwrap();
    (a, b)
}

fn main() {
    let filter = std::env::args().nth(1);
    let run = |tag: &str| filter.as_deref().is_none_or(|f| tag.contains(f));

    // 1. FFT
    if run("fft") {
        let n = 65536usize;
        let signal: Vec<Complex> = (0..n)
            .map(|k| {
                let t = k as f64 / n as f64;
                Complex::new((2.0 * PI * 7.0 * t).cos(), 0.5 * (2.0 * PI * 19.0 * t).sin())
            })
            .collect();
        let plan = FftPlan::new(n).unwrap();
        let mut scratch = vec![FftComplex::new(0.0, 0.0); plan.scratch_len()];
        let mut buf = signal.clone();
        time_case("fft_plan_65k_x80", || {
            for _ in 0..80 {
                buf.copy_from_slice(&signal);
                plan.forward_in_place_with_scratch(&mut buf, &mut scratch)
                    .unwrap();
                plan.inverse_in_place_with_scratch(&mut buf, &mut scratch)
                    .unwrap();
                black_box(&buf);
            }
        });
        let mut prep = PreparedFft::rustfft(n).unwrap();
        time_case("fft_prepared_65k_x80", || {
            for _ in 0..80 {
                buf.copy_from_slice(&signal);
                prep.forward_in_place(&mut buf).unwrap();
                prep.inverse_in_place(&mut buf).unwrap();
                black_box(&buf);
            }
        });
    }

    // 2. Sparse
    if run("sparse") {
        let triplets_big = laplacian_2d_triplets(200, 0.01, 0.0);
        let n_big = 200 * 200;
        let csr_big = time_case("sparse_from_triplets_40k", || {
            black_box(CsrMatrix::from_triplets(n_big, n_big, &triplets_big).unwrap())
        });
        let x_big = DVector::from_vec((0..n_big).map(|i| (i as f64 * 0.01).sin()).collect());
        let b_big = csr_big.mul_vec(&x_big).unwrap();
        time_case("sparse_cg_40k", || {
            black_box(csr_big.cg_solve(&b_big, 1e-10, 5000).unwrap())
        });

        let triplets_ns = laplacian_2d_triplets(150, 0.05, 0.2);
        let n_ns = 150 * 150;
        let csr_ns = CsrMatrix::from_triplets(n_ns, n_ns, &triplets_ns).unwrap();
        let x_ns = DVector::from_vec((0..n_ns).map(|i| (i as f64 * 0.01).cos()).collect());
        let b_ns = csr_ns.mul_vec(&x_ns).unwrap();
        time_case("sparse_bicgstab_22k", || {
            black_box(csr_ns.bicgstab_solve(&b_ns, 1e-10, 5000).unwrap())
        });

        let triplets_chol = laplacian_2d_triplets(80, 0.01, 0.0);
        let n_chol = 80 * 80;
        let csr_chol = CsrMatrix::from_triplets(n_chol, n_chol, &triplets_chol).unwrap();
        let x_chol = DVector::from_vec((0..n_chol).map(|i| (i as f64 * 0.02).sin()).collect());
        let b_chol = csr_chol.mul_vec(&x_chol).unwrap();
        let factor = time_case("sparse_chol_factor_6400", || {
            black_box(SparseCholeskyFactor::factorize(&csr_chol).unwrap())
        });
        time_case("sparse_chol_solve_6400_x100", || {
            for _ in 0..100 {
                black_box(factor.solve(&b_chol).unwrap());
            }
        });

        let triplets_eig = laplacian_2d_triplets(30, 0.0, 0.0);
        let n_eig = 30 * 30;
        let k_eig = CsrMatrix::from_triplets(n_eig, n_eig, &triplets_eig).unwrap();
        let m_triplets: Vec<(usize, usize, f64)> = (0..n_eig).map(|i| (i, i, 1.0)).collect();
        let m_eig = CsrMatrix::from_triplets(n_eig, n_eig, &m_triplets).unwrap();
        let cfg_eig = SparseEigenConfig::default();
        time_case("sparse_eigen_900_k8", || {
            black_box(sparse_generalized_eigen_smallest(&k_eig, &m_eig, 8, &cfg_eig).unwrap())
        });
    }

    // 3. Dense
    if run("dense") {
        let (a512, b512) = build_spd_dense(512);
        time_case("dense_matmul_512_x5", || {
            for _ in 0..5 {
                black_box(a512.matmul(&a512).unwrap());
            }
        });
        time_case("dense_solve_lu_512_x5", || {
            for _ in 0..5 {
                black_box(a512.solve_lu(&b512).unwrap());
            }
        });
        time_case("dense_solve_chol_512_x5", || {
            for _ in 0..5 {
                black_box(a512.solve_cholesky(&b512).unwrap());
            }
        });
        time_case("dense_mul_vec_512_x500", || {
            for _ in 0..500 {
                black_box(a512.mul_vec(&b512).unwrap());
            }
        });
    }

    // 4. NeDO CPU
    if run("nedo") {
        let prob = MeshFairingProblem::perturbed_patch(64, 64, 2.0, 2.0, 10.0).unwrap();
        let opt = NedoCpuOptimizer::with_embedded_weights(NedoConfig {
            initial_scale: 1e-3,
            max_log_scale: -2.0,
            ..Default::default()
        })
        .unwrap();
        let mut grad = vec![[0.0_f32; 3]; prob.positions.len()];
        prob.eval_energy_grad(&prob.positions, &mut grad);
        let mut hist = NedoHistory::new(prob.positions.len(), opt.config.initial_scale);
        time_case("nedo_cpu_step_4096v_x10", || {
            for _ in 0..10 {
                black_box(opt.step(&prob.graph, &grad, &prob.pinned, &mut hist).unwrap());
            }
        });
    }
}
