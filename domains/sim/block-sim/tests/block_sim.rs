use std::path::PathBuf;

use block_sim::{
    BlockDiagram, BlockKind, BlockSimConfig, ConfigError, MotorMode, MotorSupervisor, SimError,
};

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn block_sim_inventory_and_rejections() {
    let cfg = BlockSimConfig::load_from_crate_dir(&crate_dir()).unwrap();
    assert_eq!(cfg.max_blocks, 512);
    assert_eq!(BlockSimConfig::parse_toml_str("bad"), Err(ConfigError::MalformedLine(1)));
}

#[test]
fn block_sim_rk4_exponential_accuracy() {
    let cfg = BlockSimConfig::load_from_crate_dir(&crate_dir()).unwrap();
    // Solve dx/dt = -2.0 * x, x(0) = 1.0 -> exact x(1.0) = exp(-2.0)
    let mut g = BlockDiagram::new(cfg.max_blocks);
    let gain = g.add_block(BlockKind::Gain { input: 1, k: -2.0 }).unwrap();
    let integ = g.add_block(BlockKind::Integrator { input: gain, init: 1.0 }).unwrap();
    let _sc = g.add_block(BlockKind::Scope { input: integ }).unwrap();

    let trace = g.simulate_rk4(0.01, 100).unwrap();
    let x_end = trace.scope_samples[0].last().unwrap().1;
    let exact = (-2.0_f64).exp();
    assert!((x_end - exact).abs() <= cfg.rk4_tol, "rk4 {x_end} vs {exact}");
}

#[test]
fn block_sim_pid_dc_motor_tracks_target() {
    let cfg = BlockSimConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let target_omega = 100.0_f64;
    let mut g = BlockDiagram::new(cfg.max_blocks);

    // 0: Step setpoint 0 -> 100 rad/s at t=0
    let sp = g.add_block(BlockKind::Step { t_step: 0.0, low: 0.0, high: target_omega }).unwrap();
    // 1: Error = sp - motor(3)  [reserve idx 3 = motor]
    let err = g.add_block(BlockKind::SumDiff { pos: sp, neg: 3 }).unwrap();
    // 2: PID voltage drive
    let pid = g.add_block(BlockKind::Pid {
        err_in: err,
        kp: 1.2,
        ki: 1.8,
        kd: 0.02,
        max_out: 48.0,
    }).unwrap();
    // 3: DC Motor model
    let motor = g.add_block(BlockKind::DcMotor {
        voltage_in: pid,
        r: 1.0,
        l: 0.01,
        kt: 0.1,
        ke: 0.1,
        j: 0.002,
        b: 0.004,
    }).unwrap();
    // 4: Scope recording speed
    let _sc = g.add_block(BlockKind::Scope { input: motor }).unwrap();

    let trace = g.simulate_rk4(0.001, 2000).unwrap();
    let speeds = &trace.scope_samples[0];
    let max_speed = speeds.iter().map(|s| s.1).fold(0.0_f64, f64::max);
    let final_speed = speeds.last().unwrap().1;
    let ss_err = ((final_speed - target_omega) / target_omega).abs();
    let overshoot = ((max_speed - target_omega) / target_omega).max(0.0);

    assert!(ss_err <= cfg.pid_ss_err_tol, "ss_err {ss_err:.6} > {}", cfg.pid_ss_err_tol);
    assert!(overshoot <= cfg.max_overshoot, "overshoot {overshoot:.6} > {}", cfg.max_overshoot);
}

#[test]
fn block_sim_state_machine_transitions() {
    let mut fsm = MotorSupervisor::new();
    assert_eq!(fsm.step(false, 0.0, 100.0, false), MotorMode::Idle);
    assert_eq!(fsm.step(true, 15.0, 100.0, false), MotorMode::RampUp);
    assert_eq!(fsm.step(true, 99.5, 100.0, false), MotorMode::Cruise);
    assert_eq!(fsm.step(true, 99.5, 100.0, true), MotorMode::Fault);
}

#[test]
fn block_sim_rejects_algebraic_loop_cycle() {
    let cfg = BlockSimConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let mut g = BlockDiagram::new(cfg.max_blocks);
    let _a = g.add_block(BlockKind::Gain { input: 1, k: 2.0 }).unwrap();
    let _b = g.add_block(BlockKind::Gain { input: 0, k: 0.5 }).unwrap();
    assert_eq!(g.simulate_rk4(0.01, 10).unwrap_err(), SimError::AlgebraicLoop);
}
