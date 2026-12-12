//! Parity and correctness tests for M5b-2 solver acceleration hypotheses (`H-P1`..`H-P5`):
//! - Serial AoS vs SoA vs RCM+SoA vs Graph-Colored Parallel (`SymplecticEuler`)
//! - `Auto` small-mesh serial gate (`beams < COLOR_PARALLEL_THRESHOLD`)
//! - Jacobi-PCG (`sparse::pcg`) vs `faer` Sparse Cholesky (`ImplicitEuler`)

use crash_sim_core::solver::{BeamExecMode, Solver, State, SymplecticEuler, COLOR_PARALLEL_THRESHOLD};
use crash_sim_core::solver_implicit::{ImplicitEuler, LinearSolver, M5_TOLERANCES};
use crash_sim_core::vec3::Vec3;
use crash_sim_core::{to_csv, Beam, Config, Sim};

fn build_3d_lattice(nx: usize, ny: usize, nz: usize, stiffness: f64, damping: f64) -> (Vec<Vec3>, Vec<Vec3>, Vec<Beam>, Vec<f64>) {
    let n = nx * ny * nz;
    let mut pos = Vec::with_capacity(n);
    let mut vel = Vec::with_capacity(n);
    let mut mass = vec![1.0; n];
    let idx = |ix: usize, iy: usize, iz: usize| (ix * ny + iy) * nz + iz;

    for ix in 0..nx {
        for iy in 0..ny {
            for iz in 0..nz {
                pos.push(Vec3::new(ix as f64 * 0.25, 2.0 + iy as f64 * 0.25, iz as f64 * 0.25));
                // Give leading face initial compression velocity to excite all beams.
                let vx = if ix == 0 { 4.0 } else { 0.0 };
                vel.push(Vec3::new(vx, 0.0, 0.0));
                mass[idx(ix, iy, iz)] = 1.0 + 0.1 * ((ix + iy + iz) % 3) as f64;
            }
        }
    }

    let mut beams = Vec::new();
    let add = |beams: &mut Vec<Beam>, a: usize, b: usize, pos: &[Vec3]| {
        let rest = (pos[b] - pos[a]).length();
        beams.push(Beam {
            a,
            b,
            rest,
            stiffness,
            damping,
        });
    };

    for ix in 0..nx {
        for iy in 0..ny {
            for iz in 0..nz {
                let u = idx(ix, iy, iz);
                if ix + 1 < nx {
                    add(&mut beams, u, idx(ix + 1, iy, iz), &pos);
                }
                if iy + 1 < ny {
                    add(&mut beams, u, idx(ix, iy + 1, iz), &pos);
                }
                if iz + 1 < nz {
                    add(&mut beams, u, idx(ix, iy, iz + 1), &pos);
                }
                if ix + 1 < nx && iy + 1 < ny {
                    add(&mut beams, u, idx(ix + 1, iy + 1, iz), &pos);
                }
                if ix + 1 < nx && iz + 1 < nz {
                    add(&mut beams, u, idx(ix + 1, iy, iz + 1), &pos);
                }
                if iy + 1 < ny && iz + 1 < nz {
                    add(&mut beams, u, idx(ix, iy + 1, iz + 1), &pos);
                }
            }
        }
    }

    (pos, vel, beams, mass)
}

#[test]
fn auto_mode_keeps_small_cube_byte_identical_to_serial() {
    let cfg = Config::default();
    let mut sim_serial = Sim::with_solver(cfg.clone(), Box::new(SymplecticEuler::with_mode(BeamExecMode::Serial)));
    let mut sim_auto = Sim::with_solver(cfg, Box::new(SymplecticEuler::with_mode(BeamExecMode::Auto)));
    let mut s_rows = vec![sim_serial.sample()];
    let mut a_rows = vec![sim_auto.sample()];
    for _ in 0..100 {
        sim_serial.advance();
        sim_auto.advance();
        sim_serial.check().unwrap();
        sim_auto.check().unwrap();
        s_rows.push(sim_serial.sample());
        a_rows.push(sim_auto.sample());
    }
    assert_eq!(to_csv(&s_rows), to_csv(&a_rows));
}

#[test]
fn explicit_modes_match_physics_on_cube_and_large_lattice() {
    // 1) Cube (28 beams) across Serial / SoA / RcmSoA / ParallelColored
    let cfg = Config::default();
    let run_cube = |mode: BeamExecMode| {
        let mut sim = Sim::with_solver(cfg.clone(), Box::new(SymplecticEuler::with_mode(mode)));
        for _ in 0..50 {
            sim.advance();
            sim.check().unwrap();
        }
        let e = sim.total_energy();
        (sim.pos, sim.vel, e)
    };
    let (p_ref, v_ref, e_ref) = run_cube(BeamExecMode::Serial);
    for mode in [BeamExecMode::SoA, BeamExecMode::RcmSoA, BeamExecMode::ParallelColored] {
        let (p, v, e) = run_cube(mode);
        let max_dp = p_ref.iter().zip(&p).map(|(a, b)| (*a - *b).length()).fold(0.0_f64, f64::max);
        let max_dv = v_ref.iter().zip(&v).map(|(a, b)| (*a - *b).length()).fold(0.0_f64, f64::max);
        assert!(max_dp < 1e-12, "{mode:?} cube dp={max_dp}");
        assert!(max_dv < 1e-12, "{mode:?} cube dv={max_dv}");
        assert!((e - e_ref).abs() < 1e-11, "{mode:?} cube dE={}", e - e_ref);
    }

    // 2) Large lattice (> COLOR_PARALLEL_THRESHOLD = 2048 beams): 16x6x20 = 1920 nodes, ~10k beams
    let (p0, v0, beams, mass) = build_3d_lattice(16, 6, 20, 25_000.0, 20.0);
    assert!(beams.len() > COLOR_PARALLEL_THRESHOLD, "beams={}", beams.len());

    let run_lat = |mode: BeamExecMode| {
        let mut solver = SymplecticEuler::with_mode_and_threads(mode, 4);
        let mut pos = p0.clone();
        let mut vel = v0.clone();
        for _ in 0..30 {
            solver.step(
                State {
                    pos: &mut pos,
                    vel: &mut vel,
                    beams: &beams,
                    mass: &mass,
                    gravity: 9.81,
                },
                0.0005,
            );
            assert!(solver.check().is_none(), "{:?}", solver.check());
        }
        (pos, vel, solver.color_count())
    };
    let (p_ser, v_ser, _) = run_lat(BeamExecMode::Serial);
    for mode in [BeamExecMode::SoA, BeamExecMode::RcmSoA, BeamExecMode::ParallelColored, BeamExecMode::Auto] {
        let (p, v, nc) = run_lat(mode);
        let max_dp = p_ser.iter().zip(&p).map(|(a, b)| (*a - *b).length()).fold(0.0_f64, f64::max);
        let max_dv = v_ser.iter().zip(&v).map(|(a, b)| (*a - *b).length()).fold(0.0_f64, f64::max);
        assert!(max_dp < 1e-12, "{mode:?} lattice dp={max_dp}");
        assert!(max_dv < 1e-11, "{mode:?} lattice dv={max_dv}");
        if matches!(mode, BeamExecMode::ParallelColored | BeamExecMode::Auto) {
            assert!((2..=32).contains(&nc), "unexpected color count {nc}");
        }
    }
}

#[test]
fn implicit_faer_cholesky_matches_pcg_to_machine_tolerance() {
    let (p0, v0, beams, mass) = build_3d_lattice(5, 3, 4, 2.0e6, 50.0);
    let mut pcg = ImplicitEuler::new_with_linear(M5_TOLERANCES, LinearSolver::Pcg).unwrap();
    let mut faer = ImplicitEuler::new_with_linear(M5_TOLERANCES, LinearSolver::FaerCholesky).unwrap();

    let (mut p_p, mut v_p) = (p0.clone(), v0.clone());
    let (mut p_f, mut v_f) = (p0, v0);
    for _ in 0..8 {
        pcg.step(
            State {
                pos: &mut p_p,
                vel: &mut v_p,
                beams: &beams,
                mass: &mass,
                gravity: 9.81,
            },
            0.001,
        );
        faer.step(
            State {
                pos: &mut p_f,
                vel: &mut v_f,
                beams: &beams,
                mass: &mass,
                gravity: 9.81,
            },
            0.001,
        );
        assert!(pcg.check().is_none(), "pcg err: {:?}", pcg.check());
        assert!(faer.check().is_none(), "faer err: {:?}", faer.check());
    }
    assert_eq!(pcg.stats().steps, 8);
    assert_eq!(faer.stats().steps, 8);
    let max_dp = p_p.iter().zip(&p_f).map(|(a, b)| (*a - *b).length()).fold(0.0_f64, f64::max);
    let max_dv = v_p.iter().zip(&v_f).map(|(a, b)| (*a - *b).length()).fold(0.0_f64, f64::max);
    assert!(max_dp < 1e-10, "faer vs pcg dp={max_dp}");
    assert!(max_dv < 1e-9, "faer vs pcg dv={max_dv}");
}
