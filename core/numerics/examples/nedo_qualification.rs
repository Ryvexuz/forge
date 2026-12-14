//! Matched CPU qualification. Discard trial zero, then compare five trials.
//! Each output includes the final FP32 bit patterns for independent residual checks.
//! ROW fields after status are accepted learned steps, fallback steps, rejected
//! proposals, accepted energy increases and objective calls. CG and PCG use
//! matrix products directly and do not track objective histories.
#[cfg(not(feature = "nedo"))]
fn main() -> Result<(), &'static str> {
    Err("opt in with --features nedo to run this comparison")
}

#[cfg(feature = "nedo")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    qualification::run()
}

#[cfg(feature = "nedo")]
mod qualification {
    use numerics::nedo::{
        MeshGraphCsr, NedoConfig, NedoCpuOptimizer, NedoVerifyFallbackConfig,
        cpu::try_compute_free_rms,
    };
    use std::time::Instant;

    type V = [f32; 3];
    const SIDE: usize = 12;
    const N: usize = SIDE * SIDE;
    const LIMIT: usize = 64;
    const FREE: [bool; N] = [false; N];

    struct Grid {
        edges: Vec<(usize, usize, f32)>,
        graph: MeshGraphCsr,
    }

    fn dot(x: &[V], y: &[V]) -> f32 {
        x.iter()
            .flatten()
            .zip(y.iter().flatten())
            .map(|(a, b)| a * b)
            .sum()
    }

    impl Grid {
        fn new(heterogeneous: bool) -> Self {
            let mut edges = Vec::new();
            for a in 0..N {
                for b in [a + 1, a + SIDE] {
                    if b >= N || (b == a + 1 && b % SIDE == 0) {
                        continue;
                    }
                    let weight = if heterogeneous {
                        [1., 10., 100., 1000.][(a * 17 + b * 13 + a / SIDE) % 4]
                    } else {
                        1000.
                    };
                    edges.push((a, b, weight));
                }
            }
            let pairs: Vec<_> = edges
                .iter()
                .map(|&(a, b, _)| [a as u32, b as u32])
                .collect();
            let graph = MeshGraphCsr::from_edges(N, &pairs).unwrap();
            Self { edges, graph }
        }

        // Positive definite I + graph Laplacian. The exact solution is zero.
        fn apply(&self, x: &[V], g: &mut [V]) {
            g.copy_from_slice(x);
            for &(a, b, k) in &self.edges {
                for j in 0..3 {
                    let delta = k * (x[a][j] - x[b][j]);
                    g[a][j] += delta;
                    g[b][j] -= delta;
                }
            }
        }
        fn eval(&self, x: &[V], g: &mut [V]) -> f32 {
            self.apply(x, g);
            0.5 * dot(x, g)
        }

        fn cg(&self, x: &mut [V], jacobi: bool, tol: f32) -> Stats {
            let mut inv = [1.; N];
            if jacobi {
                for &(a, b, k) in &self.edges {
                    inv[a] += k;
                    inv[b] += k;
                }
                for d in &mut inv {
                    *d = 1. / *d;
                }
            }
            let scale = |r: &[V], out: &mut [V]| {
                for i in 0..N {
                    out[i] = r[i].map(|s| s * inv[i]);
                }
            };
            let mut r = vec![[0.; 3]; N];
            self.apply(x, &mut r);
            for v in r.iter_mut().flatten() {
                *v = -*v;
            }
            let mut p = vec![[0.; 3]; N];
            scale(&r, &mut p);
            let mut z = vec![[0.; 3]; N];
            let mut rho = dot(&p, &r);
            let mut ap = vec![[0.; 3]; N];
            let mut stats = Stats::default();
            for i in 1..=LIMIT {
                self.apply(&p, &mut ap);
                let pap = dot(&p, &ap);
                assert!(pap.is_finite() && pap > 0.);
                let alpha = rho / pap;
                for v in 0..N {
                    for c in 0..3 {
                        x[v][c] += alpha * p[v][c];
                        r[v][c] -= alpha * ap[v][c];
                    }
                }
                stats.iterations = i;
                stats.reported_rms = try_compute_free_rms(&r, &FREE).unwrap();
                if stats.reported_rms <= tol {
                    self.apply(x, &mut ap);
                    if try_compute_free_rms(&ap, &FREE).unwrap() <= tol {
                        stats.converged = true;
                        break;
                    }
                }
                scale(&r, &mut z);
                let next = dot(&z, &r);
                let beta = next / rho;
                for v in 0..N {
                    for c in 0..3 {
                        p[v][c] = z[v][c] + beta * p[v][c];
                    }
                }
                rho = next;
            }
            stats
        }
    }

    #[derive(Default)]
    struct Stats {
        iterations: usize,
        proposals: usize,
        fallbacks: usize,
        rejections: usize,
        reported_rms: f32,
        converged: bool,
    }
    fn dump(case: &str, trial: usize, solver: &str, x: &[V]) {
        let bits = x
            .iter()
            .flatten()
            .map(|s| format!("{:08x}", s.to_bits()))
            .collect::<Vec<_>>()
            .join(" ");
        println!("X {case} {trial} {solver} {bits}");
    }

    pub fn run() -> Result<(), Box<dyn std::error::Error>> {
        let initial: Vec<V> = (0..N)
            .map(|a| {
                std::array::from_fn(|c| {
                    let k = 3 * a + c;
                    (((k * k * 17 + 13 * k + 71) % 257) as f32 - 128.) / 131072.
                })
            })
            .collect();
        for (case, heterogeneous, scale) in [
            ("stiff", false, 1e-4),
            ("mixed", true, 1e-4),
            ("stress", true, 0.5),
        ] {
            let grid = Grid::new(heterogeneous);
            let opt = NedoCpuOptimizer::with_embedded_weights(NedoConfig {
                initial_scale: scale,
                ..Default::default()
            })?;
            let mut g = vec![[0.; 3]; N];
            let e0 = grid.eval(&initial, &mut g);
            let rms0 = try_compute_free_rms(&g, &FREE)?;
            let tol = rms0 * 1e-4;
            println!("CASE {case} {scale} {e0} {rms0} {tol}");
            dump(case, 0, "initial", &initial);
            for &(a, b, w) in &grid.edges {
                println!("EDGE {case} {a} {b} {w}");
            }
            for trial in 0..=5 {
                for slot in 0..4 {
                    let solver = ["pure", "verified", "cg", "jacobi"][(slot + trial) % 4];
                    let mut x = initial.clone();
                    let mut evals = 0;
                    let mut last = e0;
                    let mut increases = 0;
                    let mut eval = |p: &[V], d: &mut [V]| {
                        let e = grid.eval(p, d);
                        evals += 1;
                        if e > last {
                            increases += 1;
                        }
                        last = e;
                        e
                    };
                    let start = Instant::now();
                    let stats = match solver {
                        "pure" => {
                            let r = opt.minimize_energy(
                                &grid.graph,
                                &mut x,
                                &FREE,
                                LIMIT,
                                tol,
                                &mut eval,
                                None,
                            )?;
                            Stats {
                                iterations: r.iterations,
                                proposals: r.iterations,
                                reported_rms: r.final_grad_rms,
                                converged: r.converged,
                                ..Stats::default()
                            }
                        }
                        "verified" => {
                            let r = opt.minimize_energy_verified(
                                &grid.graph,
                                &mut x,
                                &FREE,
                                LIMIT,
                                tol,
                                NedoVerifyFallbackConfig::default(),
                                &mut eval,
                                None,
                            )?;
                            increases = r.energy_increase_steps;
                            Stats {
                                iterations: r.iterations,
                                proposals: r.proposer_steps,
                                fallbacks: r.fallback_steps,
                                rejections: r.rejected_proposals,
                                reported_rms: r.final_grad_rms,
                                converged: r.converged,
                            }
                        }
                        _ => grid.cg(&mut x, solver == "jacobi", tol),
                    };
                    let ns = start.elapsed().as_nanos();
                    let energy = grid.eval(&x, &mut g);
                    let rms = try_compute_free_rms(&g, &FREE)?;
                    let Stats {
                        iterations,
                        proposals,
                        fallbacks,
                        rejections,
                        reported_rms,
                        converged,
                    } = stats;
                    let status = if converged {
                        if rms <= tol {
                            "pass"
                        } else {
                            "false_convergence"
                        }
                    } else if iterations >= LIMIT {
                        "cap"
                    } else {
                        "stalled"
                    };
                    let history = if matches!(solver, "cg" | "jacobi") {
                        "n/a n/a".to_owned()
                    } else {
                        format!("{increases} {evals}")
                    };
                    println!(
                        "ROW {case} {trial} {solver} {ns} {iterations} {energy} {rms} {reported_rms} {status} {proposals} {fallbacks} {rejections} {history}"
                    );
                    dump(case, trial, solver, &x);
                }
            }
        }
        Ok(())
    }
}
