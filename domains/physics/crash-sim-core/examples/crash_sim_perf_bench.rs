//! Release performance benchmark for `domains/physics/crash-sim-core` with bit-exact
//! full-run state checksums (FNV-1a 64 over all node positions and velocities).
//!
//! Covers:
//! 1. `crash_euler_serial_10k_300steps`: SymplecticEuler Serial (10,200 beams, 300 substeps)
//! 2. `crash_euler_soa_10k_300steps`: SymplecticEuler SoA (10,200 beams, 300 substeps)
//! 3. `crash_euler_par_10k_300steps`: SymplecticEuler ParallelColored (4 threads, 300 substeps)
//! 4. `crash_thin_shell_600el_120steps`: ThinShellSim (quad box impact, plasticity + self-contact)

use crash_sim_core::solver::{BeamExecMode, Solver, State, SymplecticEuler};
use crash_sim_core::statehash::Hasher;
use crash_sim_core::thin_shell::{
    ShellElement, ShellMaterial, ShellNode, ShellSolverConfig, ThinShellSim,
};
use crash_sim_core::{Beam, Vec3};
use std::hint::black_box;
use std::time::Instant;

fn build_lattice(nx: usize, ny: usize, nz: usize) -> (Vec<Vec3>, Vec<Vec3>, Vec<Beam>, Vec<f64>) {
    let n = nx * ny * nz;
    let mut pos = Vec::with_capacity(n);
    let mut vel = Vec::with_capacity(n);
    let mut mass = vec![1.0; n];
    let idx = |ix: usize, iy: usize, iz: usize| (ix * ny + iy) * nz + iz;
    for ix in 0..nx {
        for iy in 0..ny {
            for iz in 0..nz {
                pos.push(Vec3::new(
                    ix as f64 * 0.25,
                    2.0 + iy as f64 * 0.25,
                    iz as f64 * 0.25,
                ));
                vel.push(Vec3::new(if ix == 0 { 4.0 } else { 0.0 }, 0.0, 0.0));
                mass[idx(ix, iy, iz)] = 1.0 + 0.25 * ((ix + 2 * iy + iz) % 5) as f64;
            }
        }
    }
    let mut beams = Vec::new();
    let mut add = |a: usize, b: usize, k_mult: f64| {
        let rest = (pos[b] - pos[a]).length();
        beams.push(Beam {
            a,
            b,
            rest,
            stiffness: 25_000.0 * k_mult,
            damping: 20.0,
        });
    };
    for ix in 0..nx {
        for iy in 0..ny {
            for iz in 0..nz {
                let u = idx(ix, iy, iz);
                let km = if (ix + iy) % 4 == 0 { 10.0 } else { 1.0 };
                if ix + 1 < nx {
                    add(u, idx(ix + 1, iy, iz), km);
                }
                if iy + 1 < ny {
                    add(u, idx(ix, iy + 1, iz), 1.0);
                }
                if iz + 1 < nz {
                    add(u, idx(ix, iy, iz + 1), 1.0);
                }
                if ix + 1 < nx && iy + 1 < ny {
                    add(u, idx(ix + 1, iy + 1, iz), 1.0);
                }
                if ix + 1 < nx && iz + 1 < nz {
                    add(u, idx(ix + 1, iy, iz + 1), 1.0);
                }
                if iy + 1 < ny && iz + 1 < nz {
                    add(u, idx(ix, iy + 1, iz + 1), 1.0);
                }
            }
        }
    }
    (pos, vel, beams, mass)
}

fn hash_vecs(pos: &[Vec3], vel: &[Vec3]) -> u64 {
    let mut h = Hasher::new();
    for p in pos {
        h.write_f64(p.x).expect("finite");
        h.write_f64(p.y).expect("finite");
        h.write_f64(p.z).expect("finite");
    }
    for v in vel {
        h.write_f64(v.x).expect("finite");
        h.write_f64(v.y).expect("finite");
        h.write_f64(v.z).expect("finite");
    }
    h.finish()
}

fn run_euler(mode: BeamExecMode, threads: usize) -> (f64, String) {
    let (p0, v0, beams, mass) = build_lattice(16, 6, 20);
    let mut solver = SymplecticEuler::with_mode_and_threads(mode, threads);
    let mut p = p0;
    let mut v = v0;
    let t0 = Instant::now();
    for _ in 0..300 {
        solver.step(
            State {
                pos: &mut p,
                vel: &mut v,
                beams: &beams,
                mass: &mass,
                gravity: 9.81,
            },
            0.0002,
        );
    }
    let ms = t0.elapsed().as_secs_f64() * 1e3;
    assert!(solver.check().is_none(), "{:?}", solver.check());
    let hash = hash_vecs(&p, &v);
    black_box(hash);
    (ms, format!("0x{hash:016x}"))
}

fn run_thin_shell() -> (f64, String) {
    // Open-ended rectangular crash tube (16 rings x 24 perimeter = 384 quads, 408 nodes)
    // impacting a rigid wall at x = 0.805 with plasticity + self-contact.
    let nx_rings = 16usize;
    let n_perim = 24usize;
    let len_x = 0.80;
    let radius = 0.06;
    let mut nodes = Vec::with_capacity((nx_rings + 1) * n_perim);
    for ix in 0..=nx_rings {
        let x = len_x * (ix as f64) / (nx_rings as f64);
        let vx = 15.0;
        for ip in 0..n_perim {
            let theta = 2.0 * std::f64::consts::PI * (ip as f64) / (n_perim as f64);
            let y = 0.5 + radius * theta.cos();
            let z = radius * theta.sin();
            nodes.push(ShellNode::new(Vec3::new(x, y, z), Vec3::new(vx, 0.0, 0.0), 0.0, 0.0, 1));
        }
    }
    let mat = ShellMaterial::dp590();
    let mut elements = Vec::with_capacity(nx_rings * n_perim);
    for ix in 0..nx_rings {
        for ip in 0..n_perim {
            let ip_next = (ip + 1) % n_perim;
            let n0 = ix * n_perim + ip;
            let n1 = (ix + 1) * n_perim + ip;
            let n2 = (ix + 1) * n_perim + ip_next;
            let n3 = ix * n_perim + ip_next;
            elements.push(ShellElement::new_quad([n0, n1, n2, n3], 1, 0.0018, 5, mat.clone()));
        }
    }
    let cfg = ShellSolverConfig {
        dt_s: 2.0e-6,
        self_contact_enabled: true,
        self_contact_thickness_m: 0.006,
        ..ShellSolverConfig::default()
    };
    let mut sim = ThinShellSim::new(nodes, elements, Vec::new(), Some(0.802), cfg);
    let t0 = Instant::now();
    for _ in 0..200 {
        sim.step().expect("thin_shell step");
    }
    let ms = t0.elapsed().as_secs_f64() * 1e3;
    let mut h = Hasher::new();
    for nd in &sim.nodes {
        h.write_f64(nd.pos.x).expect("f");
        h.write_f64(nd.pos.y).expect("f");
        h.write_f64(nd.pos.z).expect("f");
        h.write_f64(nd.vel.x).expect("f");
        h.write_f64(nd.vel.y).expect("f");
        h.write_f64(nd.vel.z).expect("f");
    }
    let hash = h.finish();
    black_box(hash);
    (ms, format!("0x{hash:016x}"))
}

type CaseFn = fn() -> (f64, String);

fn main() {
    let cases: [(&str, CaseFn); 4] = [
        ("crash_euler_serial_10k_300steps", || run_euler(BeamExecMode::Serial, 1)),
        ("crash_euler_soa_10k_300steps", || run_euler(BeamExecMode::SoA, 1)),
        ("crash_euler_par4_10k_300steps", || run_euler(BeamExecMode::ParallelColored, 4)),
        ("crash_thin_shell_384el_200steps", run_thin_shell),
    ];
    for (name, f) in cases {
        let (ms, check) = f();
        println!("{name}: {ms:.3} ms (check={check})");
    }
}
