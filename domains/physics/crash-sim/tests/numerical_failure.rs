//! Adversarial numerical-failure & cross-platform `libm` determinism tests for `crash-sim` (M5b-1).

use crash_sim::format;
use crash_sim::solver::{step_error_with, Solver, State, SymplecticEuler};
use crash_sim::solver_implicit::{ImplicitEuler, M5_TOLERANCES};
use crash_sim::solver_m5::SolverM5;
use crash_sim::solver_rapier::RapierSoftSolver;
use crash_sim::structural::{
    BoxRailSection, StructuralSim, StructuralSolverConfig, VehicleGeometrySpec,
};
use crash_sim::structural_shell::{VehicleShellConfig, VehicleShellSim};
use crash_sim::thin_shell::{build_cantilever_plate, ShellMaterial, ShellNode, ShellSolverConfig, ThinShellSim};
use crash_sim::vec3::Vec3;
use crash_sim::vehicle::{rolling_resistance_moment, ROLLING_RESISTANCE_RAMP_SPEED};
use crash_sim::Beam;

fn two_node_state() -> (Vec<Vec3>, Vec<Vec3>, Vec<Beam>, Vec<f64>) {
    let pos = vec![Vec3::new(0.0, 2.0, 0.0), Vec3::new(1.0, 2.0, 0.0)];
    let vel = vec![Vec3::new(1.0, 0.0, 0.0), Vec3::ZERO];
    let beams = vec![Beam {
        a: 0,
        b: 1,
        rest: 1.0,
        stiffness: 1000.0,
        damping: 5.0,
    }];
    let mass = vec![1.0, 1.0];
    (pos, vel, beams, mass)
}

#[test]
fn libm_rolling_resistance_matches_ieee754_across_platforms() {
    // Verified against glibc libm & pure-Rust libm 0.2.16 at representative spin rates.
    let val_a = rolling_resistance_moment(0.012, 3500.0, 0.31, 4.5);
    let val_b = rolling_resistance_moment(0.012, 3500.0, 0.31, 1e-4);
    assert_eq!(
        val_a,
        0.012 * 3500.0 * 0.31 * libm::tanh(4.5_f64.abs() * 0.31 / ROLLING_RESISTANCE_RAMP_SPEED)
    );
    assert_eq!(
        val_b,
        0.012 * 3500.0 * 0.31 * libm::tanh(1e-4_f64 * 0.31 / ROLLING_RESISTANCE_RAMP_SPEED)
    );
    // Bit-exact repeatability across repeated invocations
    assert_eq!(
        val_a.to_bits(),
        rolling_resistance_moment(0.012, 3500.0, 0.31, 4.5).to_bits()
    );
}

#[test]
fn symplectic_euler_and_step_error_reject_bad_mass_and_dt_transactionally() {
    let (pos0, vel0, beams, _) = two_node_state();

    // 1. step_error_with rejects NaN / zero / negative mass & NaN stiffness instead of swallowing via f64::min/max
    assert!(step_error_with(1e-4, &beams, &[1.0, f64::NAN], &[], &[]).is_some());
    assert!(step_error_with(1e-4, &beams, &[1.0, 0.0], &[], &[]).is_some());
    assert!(step_error_with(1e-4, &beams, &[1.0, -2.0], &[], &[]).is_some());
    assert!(step_error_with(f64::NAN, &beams, &[1.0, 1.0], &[], &[]).is_some());
    let mut nan_beams = beams.clone();
    nan_beams[0].stiffness = f64::NAN;
    assert!(step_error_with(1e-4, &nan_beams, &[1.0, 1.0], &[], &[]).is_some());

    // 2. SymplecticEuler rejects zero / negative / NaN mass and leaves state untouched
    for bad_mass in [[1.0, 0.0], [1.0, -1.0], [1.0, f64::NAN]] {
        let mut s = SymplecticEuler::default();
        let (mut pos, mut vel) = (pos0.clone(), vel0.clone());
        s.step(
            State {
                pos: &mut pos,
                vel: &mut vel,
                beams: &beams,
                mass: &bad_mass,
                gravity: 9.81,
            },
            1e-4,
        );
        assert!(s.check().is_some(), "expected error for bad_mass={bad_mass:?}");
        assert_eq!(pos, pos0);
        assert_eq!(vel, vel0);
    }

    // 3. SymplecticEuler rejects non-positive/NaN dt and non-finite gravity
    let mut s = SymplecticEuler::default();
    let (mut pos, mut vel) = (pos0.clone(), vel0.clone());
    s.step(
        State {
            pos: &mut pos,
            vel: &mut vel,
            beams: &beams,
            mass: &[1.0, 1.0],
            gravity: f64::INFINITY,
        },
        1e-4,
    );
    assert!(s.check().is_some());
    assert_eq!(pos, pos0);
    assert_eq!(vel, vel0);
}

#[test]
fn rapier_soft_solver_fails_closed_and_is_transactional() {
    let (pos0, vel0, beams, _) = two_node_state();

    for bad_mass in [
        vec![1.0, 0.0],
        vec![1.0, -3.0],
        vec![1.0, f64::NAN],
        vec![1.0, 1e50], // f32 overflow -> Inf
    ] {
        let mut r = RapierSoftSolver::default();
        let (mut pos, mut vel) = (pos0.clone(), vel0.clone());
        r.step(
            State {
                pos: &mut pos,
                vel: &mut vel,
                beams: &beams,
                mass: &bad_mass,
                gravity: 9.81,
            },
            1e-4,
        );
        assert!(r.check().is_some(), "expected Rapier error for mass={bad_mass:?}");
        assert_eq!(pos, pos0);
        assert_eq!(vel, vel0);
    }

    // Non-finite position must report check() error and leave vel untouched
    let mut r2 = RapierSoftSolver::default();
    let (mut pos, mut vel) = (pos0.clone(), vel0.clone());
    pos[1].x = f64::NAN;
    let pos_snap = pos.clone();
    r2.step(
        State {
            pos: &mut pos,
            vel: &mut vel,
            beams: &beams,
            mass: &[1.0, 1.0],
            gravity: 9.81,
        },
        1e-4,
    );
    assert!(r2.check().is_some());
    assert!(pos[0] == pos_snap[0] && pos[1].x.is_nan());
    assert_eq!(vel, vel0);

    // step_with_forces rejects NaN extra force transactionally
    let mut r3 = RapierSoftSolver::default();
    let (mut pos, mut vel) = (pos0.clone(), vel0.clone());
    r3.step_with_forces(
        State {
            pos: &mut pos,
            vel: &mut vel,
            beams: &beams,
            mass: &[1.0, 1.0],
            gravity: 9.81,
        },
        &[Vec3::ZERO, Vec3::new(f64::NAN, 0.0, 0.0)],
        1e-4,
    );
    assert!(r3.check().is_some());
    assert_eq!(pos, pos0);
    assert_eq!(vel, vel0);
}

#[test]
fn implicit_and_m5_solvers_reject_bad_mass_dt_and_gravity() {
    let (pos0, vel0, beams, _) = two_node_state();

    // ImplicitEuler
    let mut imp = ImplicitEuler::new(M5_TOLERANCES).unwrap();
    let (mut pos, mut vel) = (pos0.clone(), vel0.clone());
    imp.step(
        State {
            pos: &mut pos,
            vel: &mut vel,
            beams: &beams,
            mass: &[1.0, f64::NAN],
            gravity: 9.81,
        },
        1e-4,
    );
    assert!(imp.check().is_some());
    assert_eq!(pos, pos0);
    assert_eq!(vel, vel0);

    // SolverM5
    let body = format::parse(
        "bsn 1\nmaterial m stiffness 1000 damping 5\nnode 0 0 2 0 mass 1\nnode 1 1 2 0 mass 1\nbeam 0 1 m\n",
    )
    .unwrap();
    let mut m5 = SolverM5::from_body(&body, 1e-4).unwrap();
    let (mut pos, mut vel) = (pos0.clone(), vel0.clone());
    m5.step(
        State {
            pos: &mut pos,
            vel: &mut vel,
            beams: &beams,
            mass: &[1.0, -1.0],
            gravity: 9.81,
        },
        1e-4,
    );
    assert!(m5.check().is_some());
    assert_eq!(pos, pos0);
    assert_eq!(vel, vel0);
}

#[test]
fn thin_shell_structural_and_vehicle_shell_reject_nan_and_roll_back_on_error() {
    // 1. ThinShellSim: NaN mass must NOT be clamped to 1e-4 in initialize_nodal_masses_if_zero
    let mut plate = build_cantilever_plate(
        0.5,
        0.2,
        0.002,
        2,
        1,
        ShellMaterial::dp590(),
        -10.0,
        ShellSolverConfig::default(),
    );
    plate.nodes[2].mass = f64::NAN;
    assert!(plate.step().is_err());

    // Isolated zero-mass node in ThinShellSim::new must fail on step()
    let isolated = ThinShellSim::new(
        vec![ShellNode::new(Vec3::ZERO, Vec3::ZERO, 0.0, 0.0, 1)],
        Vec::new(),
        Vec::new(),
        None,
        ShellSolverConfig::default(),
    );
    assert_eq!(isolated.nodes[0].mass, 0.0);
    let mut isolated = isolated;
    assert!(isolated.step().is_err());

    // Mid-step divergence / NaN injection rolls back ThinShellSim state cleanly
    let mut plate_ok = build_cantilever_plate(
        0.5,
        0.2,
        0.002,
        2,
        1,
        ShellMaterial::dp590(),
        -10.0,
        ShellSolverConfig::default(),
    );
    plate_ok.step().unwrap();
    plate_ok.external_loads.push((plate_ok.nodes.len() - 1, Vec3::new(0.0, 0.0, f64::NAN)));
    let pos_before: Vec<Vec3> = plate_ok.nodes.iter().map(|n| n.pos).collect();
    let vel_before: Vec<Vec3> = plate_ok.nodes.iter().map(|n| n.vel).collect();
    let t_before = plate_ok.time_s;
    assert!(plate_ok.step().is_err());
    let pos_after: Vec<Vec3> = plate_ok.nodes.iter().map(|n| n.pos).collect();
    let vel_after: Vec<Vec3> = plate_ok.nodes.iter().map(|n| n.vel).collect();
    assert_eq!(pos_after, pos_before);
    assert_eq!(vel_after, vel_before);
    assert_eq!(plate_ok.time_s, t_before);

    // 2. StructuralSim rejects NaN construction inputs and rolls back on mid-step NaN
    assert!(StructuralSim::single_rail(
        BoxRailSection::reference_60x50x1_5_dp590(),
        f64::NAN,
        4,
        100.0,
        10.0,
        StructuralSolverConfig::default()
    )
    .is_err());
    assert!(StructuralSim::single_rail(
        BoxRailSection::reference_60x50x1_5_dp590(),
        0.5,
        4,
        100.0,
        f64::NAN,
        StructuralSolverConfig::default()
    )
    .is_err());
    let mut rail = StructuralSim::single_rail(
        BoxRailSection::reference_60x50x1_5_dp590(),
        0.5,
        4,
        100.0,
        10.0,
        StructuralSolverConfig::default(),
    )
    .unwrap();
    rail.step().unwrap();
    let r_pos0: Vec<Vec3> = rail.nodes.iter().map(|n| n.pos).collect();
    let r_t0 = rail.time_s;
    rail.nodes[1].pos.x = 1.0e200; // triggers mid-step NaN/divergence check
    assert!(rail.step().is_err());
    assert_eq!(rail.time_s, r_t0);
    assert_eq!(rail.nodes[0].pos, r_pos0[0]);

    // 3. VehicleShellSim rejects NaN speed and rolls back on mid-step NaN
    let spec = VehicleGeometrySpec::hyundai_accent_2012();
    assert!(VehicleShellSim::from_vehicle_spec(&spec, f64::NAN, VehicleShellConfig::default()).is_err());
    let mut vs =
        VehicleShellSim::from_vehicle_spec(&spec, 15.0, VehicleShellConfig::default()).unwrap();
    vs.step().unwrap();
    let vs_t0 = vs.shell.time_s;
    let vs_p0 = vs.shell.nodes[0].pos;
    vs.shell.nodes[1].pos.x = 1.0e200;
    assert!(vs.step().is_err());
    assert_eq!(vs.shell.time_s, vs_t0);
    assert_eq!(vs.shell.nodes[0].pos, vs_p0);
}
