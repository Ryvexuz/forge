//! Integration tests for `block_sim::pid_controller`.

use std::collections::VecDeque;

use block_sim::pid_controller::{
    AntiWindup, FopdtModel, Pid, PidConfig, PidError, PidGains, SIMC_TAU_C_EPSILON,
};

fn assert_approx(actual: f64, expected: f64, tol: f64, label: &str) {
    assert!(
        (actual - expected).abs() <= tol,
        "{label}: expected {expected} +/- {tol}, got {actual} (diff = {})",
        (actual - expected).abs()
    );
}

/// Simple first-order Euler plant: `tau * dy/dt + y = gain * u`.
struct FirstOrderPlant {
    gain: f64,
    tau: f64,
    y: f64,
}

impl FirstOrderPlant {
    fn new(gain: f64, tau: f64, y0: f64) -> Self {
        Self { gain, tau, y: y0 }
    }

    fn step(&mut self, u: f64, dt: f64) -> f64 {
        let dy = (self.gain * u - self.y) / self.tau;
        self.y += dy * dt;
        self.y
    }
}

/// Simple second-order underdamped plant: `y'' + 2 * zeta * wn * y' + wn^2 * y = wn^2 * u`.
struct SecondOrderPlant {
    wn: f64,
    zeta: f64,
    y: f64,
    ydot: f64,
}

impl SecondOrderPlant {
    fn new(wn: f64, zeta: f64) -> Self {
        Self {
            wn,
            zeta,
            y: 0.0,
            ydot: 0.0,
        }
    }

    fn step(&mut self, u: f64, dt: f64) -> f64 {
        let yddot = self.wn * self.wn * (u - self.y) - 2.0 * self.zeta * self.wn * self.ydot;
        self.ydot += yddot * dt;
        self.y += self.ydot * dt;
        self.y
    }
}

/// FOPDT plant with discrete ring-buffer dead time + Euler lag.
struct FopdtPlant {
    gain: f64,
    tau: f64,
    delay_line: VecDeque<f64>,
    y: f64,
}

impl FopdtPlant {
    fn new(model: FopdtModel, dt: f64) -> Self {
        let delay_steps = (model.dead_time / dt).round() as usize;
        let mut delay_line = VecDeque::with_capacity(delay_steps + 1);
        for _ in 0..delay_steps {
            delay_line.push_back(0.0);
        }
        Self {
            gain: model.gain,
            tau: model.tau,
            delay_line,
            y: 0.0,
        }
    }

    fn step(&mut self, u: f64, dt: f64) -> f64 {
        let u_delayed = if self.delay_line.is_empty() {
            u
        } else {
            self.delay_line.push_back(u);
            self.delay_line.pop_front().unwrap_or(0.0)
        };
        let dy = (self.gain * u_delayed - self.y) / self.tau;
        self.y += dy * dt;
        self.y
    }
}

// 1. P-only steady-state offset formula.
#[test]
fn p_only_steady_state_offset_matches_analytical_formula() {
    let kp = 3.5;
    let plant_gain = 2.0;
    let tau = 1.0;
    let dt = 0.005;
    let setpoint = 4.0;

    let config = PidConfig::new(PidGains::p(kp), dt);
    let mut pid = Pid::new(config).expect("valid P config");
    let mut plant = FirstOrderPlant::new(plant_gain, tau, 0.0);

    for _ in 0..4_000 {
        let u = pid.step(setpoint, plant.y).expect("step succeeds");
        plant.step(u, dt);
    }

    // Closed-loop steady state for P-only on G(s) = K / (tau s + 1):
    // y_ss = (kp * K / (1 + kp * K)) * r, e_ss = r / (1 + kp * K).
    let expected_y_ss = (kp * plant_gain / (1.0 + kp * plant_gain)) * setpoint;
    let expected_offset = setpoint / (1.0 + kp * plant_gain);

    assert_approx(plant.y, expected_y_ss, 1e-4, "P-only steady-state output");
    assert_approx(
        setpoint - plant.y,
        expected_offset,
        1e-4,
        "P-only steady-state offset",
    );
}

// 2. PI achieves zero steady-state error on a simulated first-order Euler plant.
#[test]
fn pi_zero_steady_state_error_on_first_order_plant() {
    let dt = 0.01;
    let setpoint = 5.0;
    let config = PidConfig::new(PidGains::pi(2.0, 2.5), dt);
    let mut pid = Pid::new(config).expect("valid PI config");
    let mut plant = FirstOrderPlant::new(1.5, 1.2, 0.0);

    for _ in 0..3_000 {
        let u = pid.step(setpoint, plant.y).expect("step succeeds");
        plant.step(u, dt);
    }

    assert_approx(plant.y, setpoint, 1e-5, "PI steady-state tracking");
    // At steady state, u_ss = setpoint / plant_gain, and P = 0 => I = u_ss.
    assert_approx(
        pid.integral(),
        setpoint / 1.5,
        1e-4,
        "PI integral holds steady-state drive",
    );
}

// 3. PID derivative damping reduces overshoot on an underdamped second-order plant compared to PI.
#[test]
fn pid_derivative_reduces_overshoot_compared_to_pi() {
    let dt = 0.005;
    let setpoint = 1.0;

    let run = |gains: PidGains| -> (f64, f64) {
        let mut pid = Pid::new(PidConfig::new(gains, dt)).expect("valid config");
        let mut plant = SecondOrderPlant::new(2.0, 0.25);
        let mut peak = 0.0_f64;
        for _ in 0..8_000 {
            let u = pid.step(setpoint, plant.y).expect("step succeeds");
            let y = plant.step(u, dt);
            peak = peak.max(y);
        }
        (peak, plant.y)
    };

    let (pi_peak, pi_final) = run(PidGains::pi(2.0, 1.5));
    let (pid_peak, pid_final) = run(PidGains::pid(2.0, 1.5, 1.0));

    assert_approx(pi_final, setpoint, 1e-3, "PI settles");
    assert_approx(pid_final, setpoint, 1e-3, "PID settles");
    assert!(
        pid_peak < pi_peak - 0.1,
        "PID peak ({pid_peak}) should be substantially lower than PI peak ({pi_peak})"
    );
}

// 4. Output clamping enforces [output_min, output_max] across all anti-windup modes.
#[test]
fn output_clamping_enforces_min_and_max_limits() {
    let modes = [
        AntiWindup::None,
        AntiWindup::Clamp,
        AntiWindup::BackCalculation { kt: 2.0 },
    ];
    for mode in modes {
        let config = PidConfig::new(PidGains::pid(10.0, 5.0, 1.0), 0.01)
            .with_output_limits(-3.5, 4.25)
            .with_anti_windup(mode);
        let mut pid = Pid::new(config).expect("valid config");

        for _ in 0..200 {
            let u = pid.step(100.0, 0.0).expect("step succeeds");
            assert!(
                (-3.5..=4.25).contains(&u),
                "mode {mode:?} output {u} escaped [-3.5, 4.25]"
            );
            assert_approx(u, 4.25, 1e-12, "upper saturation");
        }
        for _ in 0..400 {
            let u = pid.step(-100.0, 0.0).expect("step succeeds");
            assert!(
                (-3.5..=4.25).contains(&u),
                "mode {mode:?} output {u} escaped [-3.5, 4.25]"
            );
        }
        assert_approx(pid.last_output(), -3.5, 1e-12, "lower saturation");
    }
}

// 5. Clamp anti-windup recovers significantly faster than None after prolonged saturation.
#[test]
fn clamp_anti_windup_recovers_faster_than_none_after_saturation() {
    let dt = 0.01;
    let simulate = |mode: AntiWindup| -> (usize, f64) {
        let config = PidConfig::new(PidGains::pi(2.0, 3.0), dt)
            .with_output_limits(-1.0, 1.0)
            .with_anti_windup(mode);
        let mut pid = Pid::new(config).expect("valid config");
        let mut plant = FirstOrderPlant::new(1.0, 1.0, 0.0);

        // Phase 1: unreachable setpoint drives actuator into saturation for 5 seconds.
        for _ in 0..500 {
            let u = pid.step(5.0, plant.y).expect("step succeeds");
            plant.step(u, dt);
        }

        // Phase 2: step setpoint down to 0.2 and measure steps until output leaves upper rail
        // and final tracking after 3 seconds.
        let mut steps_to_desaturate = None;
        for step_idx in 0..300 {
            let u = pid.step(0.2, plant.y).expect("step succeeds");
            if steps_to_desaturate.is_none() && u < 0.999 {
                steps_to_desaturate = Some(step_idx);
            }
            plant.step(u, dt);
        }
        (
            steps_to_desaturate.unwrap_or(usize::MAX),
            (plant.y - 0.2).abs(),
        )
    };

    let (none_steps, none_err) = simulate(AntiWindup::None);
    let (clamp_steps, clamp_err) = simulate(AntiWindup::Clamp);

    assert!(
        clamp_steps < none_steps,
        "Clamp ({clamp_steps} steps) must desaturate faster than None ({none_steps} steps)"
    );
    assert_eq!(
        clamp_steps, 0,
        "Clamp should immediately desaturate when setpoint drops below y"
    );
    assert!(
        clamp_err < none_err,
        "Clamp residual error ({clamp_err}) should beat None ({none_err})"
    );
}

// 6. Back-calculation converges to exact analytical equilibrium under saturation and beats None.
#[test]
fn back_calculation_converges_to_equilibrium_and_recovers_faster_than_none() {
    let dt = 0.01;
    let kp = 2.0;
    let ki = 4.0;
    let kt = 2.5;
    let u_max = 1.0;

    // Part A: Under constant saturation (r = 5, y = 0, e = 5, P = 10, u_sat = 1),
    // dI/dt = ki * e + kt * (u_sat - (P + I)) = 0 => I_inf = (u_max - P) + (ki / kt) * e.
    let config = PidConfig::new(PidGains::pi(kp, ki), dt)
        .with_output_limits(-1.0, u_max)
        .with_anti_windup(AntiWindup::BackCalculation { kt });
    let mut pid = Pid::new(config).expect("valid config");

    for _ in 0..1_000 {
        let u = pid.step(5.0, 0.0).expect("step succeeds");
        assert_approx(u, u_max, 1e-12, "clamped at u_max");
    }

    let p_const = kp * 5.0;
    let expected_i_inf = (u_max - p_const) + (ki / kt) * 5.0;
    assert_approx(
        pid.integral(),
        expected_i_inf,
        1e-5,
        "back-calculation equilibrium integral",
    );

    // Part B: Closed-loop recovery after saturation beats AntiWindup::None.
    let simulate = |mode: AntiWindup| -> usize {
        let cfg = PidConfig::new(PidGains::pi(2.0, 3.0), dt)
            .with_output_limits(-1.0, 1.0)
            .with_anti_windup(mode);
        let mut c = Pid::new(cfg).expect("valid config");
        let mut plant = FirstOrderPlant::new(1.0, 1.0, 0.0);
        for _ in 0..500 {
            let u = c.step(5.0, plant.y).expect("step succeeds");
            plant.step(u, dt);
        }
        for step_idx in 0..500 {
            let u = c.step(0.2, plant.y).expect("step succeeds");
            if u < 0.999 {
                return step_idx;
            }
            plant.step(u, dt);
        }
        usize::MAX
    };

    let none_steps = simulate(AntiWindup::None);
    let bc_steps = simulate(AntiWindup::BackCalculation { kt: 4.0 });
    assert!(
        bc_steps < none_steps,
        "BackCalculation ({bc_steps}) must desaturate faster than None ({none_steps})"
    );
}

// 7. Implicit backward-Euler back-calculation remains stable even for large kt * dt >> 2.
#[test]
fn back_calculation_is_unconditionally_stable_for_large_kt() {
    let dt = 0.1;
    let kt = 500.0; // kt * dt = 50 >> 2 (explicit Euler would diverge exponentially).
    let config = PidConfig::new(PidGains::pi(2.0, 1.0), dt)
        .with_output_limits(-2.0, 2.0)
        .with_anti_windup(AntiWindup::BackCalculation { kt });
    let mut pid = Pid::new(config).expect("valid config");

    for _ in 0..200 {
        let u = pid.step(10.0, 0.0).expect("step succeeds");
        assert!(u.is_finite());
        assert!(pid.integral().is_finite());
    }
    let expected_i_inf = (2.0 - 20.0) + (1.0 / kt) * 10.0;
    assert_approx(
        pid.integral(),
        expected_i_inf,
        1e-4,
        "large kt converges smoothly",
    );
}

// 8. Default derivative acts strictly on measurement (c = 0.0) -> zero derivative kick on setpoint step.
#[test]
fn no_derivative_kick_on_setpoint_step() {
    let dt = 0.01;
    let gains = PidGains::pid(2.0, 0.5, 1.5);

    // Default c = 0.0: derivative on measurement only.
    let mut pid_no_kick = Pid::new(PidConfig::new(gains, dt)).expect("valid config");
    let _ = pid_no_kick.step(0.0, 0.0).expect("step 0");
    let u_step = pid_no_kick.step(10.0, 0.0).expect("step 1");
    assert_eq!(
        pid_no_kick.derivative(),
        0.0,
        "derivative must be strictly 0 on setpoint step"
    );
    // Expected u = P + I + 0 = 2*10 + 0.5*0.01*10 = 20.05.
    assert_approx(u_step, 20.05, 1e-12, "output without derivative kick");

    // Contrast with c = 1.0 (derivative on error): produces a sharp positive derivative kick.
    let mut pid_with_kick =
        Pid::new(PidConfig::new(gains, dt).with_setpoint_weights(1.0, 1.0)).expect("valid config");
    let _ = pid_with_kick.step(0.0, 0.0).expect("step 0");
    let _ = pid_with_kick.step(10.0, 0.0).expect("step 1");
    assert!(
        pid_with_kick.derivative() > 50.0,
        "c = 1.0 should produce a large derivative kick, got {}",
        pid_with_kick.derivative()
    );
}

// 9. Derivative filter attenuates high-frequency noise and matches exact discrete recurrence.
#[test]
fn derivative_filter_attenuates_noise_and_matches_exact_recurrence() {
    let dt = 0.01;
    let kp = 2.0;
    let kd = 0.5;
    let td = kd / kp; // 0.25 s

    // Part A: Exact sample-by-sample check against D[k] = (Td/(Td+N*dt))*D[k-1] - (kd*N/(Td+N*dt))*(y[k]-y[k-1]).
    let n = 8.0;
    let config = PidConfig::new(PidGains::pid(kp, 0.0, kd), dt).with_derivative_filter_n(n);
    let mut pid = Pid::new(config).expect("valid config");

    let ys = [0.0, 0.1, 0.35, 0.2, 0.6, 0.55, 0.9];
    let mut d_ref = 0.0;
    let alpha = td / (td + n * dt);
    let beta = (kd * n) / (td + n * dt);

    for (idx, &y) in ys.iter().enumerate() {
        let _ = pid.step(1.0, y).expect("step succeeds");
        if idx > 0 {
            d_ref = alpha * d_ref - beta * (y - ys[idx - 1]);
        }
        assert_approx(
            pid.derivative(),
            d_ref,
            1e-12,
            "exact filtered derivative recurrence",
        );
    }

    // Part B: High-frequency alternating measurement noise +/- 0.1 is strongly attenuated by smaller N.
    let measure_noise_rms = |filter_n: f64| -> f64 {
        let cfg = PidConfig::new(PidGains::pid(kp, 0.0, kd), dt).with_derivative_filter_n(filter_n);
        let mut c = Pid::new(cfg).expect("valid config");
        let mut sum_sq = 0.0;
        let samples = 400;
        for k in 0..samples {
            let noise = if k % 2 == 0 { 0.1 } else { -0.1 };
            let _ = c.step(0.0, noise).expect("step succeeds");
            if k >= 50 {
                let d = c.derivative();
                sum_sq += d * d;
            }
        }
        (sum_sq / (samples - 50) as f64).sqrt()
    };

    let rms_low_n = measure_noise_rms(2.0);
    let rms_mid_n = measure_noise_rms(10.0);
    let rms_high_n = measure_noise_rms(50.0);

    assert!(
        rms_low_n < rms_mid_n && rms_mid_n < rms_high_n,
        "smaller N must attenuate noise more: N=2 ({rms_low_n}) < N=10 ({rms_mid_n}) < N=50 ({rms_high_n})"
    );
    assert!(
        rms_low_n * 5.0 < rms_high_n,
        "N=2 should attenuate high-frequency noise by > 5x relative to N=50"
    );
}

// 10. Filtered derivative converges to exact `-kd * slope` on a measurement ramp.
#[test]
fn derivative_converges_to_negative_kd_times_ramp_slope() {
    let dt = 0.005;
    let kp = 2.0;
    let kd = 0.8;
    let slope = 3.0; // dy/dt = 3.0
    let config = PidConfig::new(PidGains::pid(kp, 0.0, kd), dt).with_derivative_filter_n(10.0);
    let mut pid = Pid::new(config).expect("valid config");

    for k in 0..2_000 {
        let y = slope * (k as f64) * dt;
        let _ = pid.step(0.0, y).expect("step succeeds");
    }

    assert_approx(
        pid.derivative(),
        -kd * slope,
        1e-6,
        "steady-state derivative on ramp",
    );
}

// 11. Setpoint weight `b` scales proportional step response without affecting steady-state tracking.
#[test]
fn setpoint_weight_b_scales_proportional_kick() {
    let dt = 0.01;
    let kp = 4.0;
    let setpoint = 5.0;

    for b in [0.0, 0.5, 1.0] {
        let cfg = PidConfig::new(PidGains::p(kp), dt).with_setpoint_weights(b, 0.0);
        let mut pid = Pid::new(cfg).expect("valid config");
        let u = pid.step(setpoint, 0.0).expect("step succeeds");
        assert_approx(u, kp * b * setpoint, 1e-12, "initial P output scaled by b");
    }
}

// 12. Bumpless gain and setpoint-weight change preserves control output at steady state.
#[test]
fn bumpless_parameter_change_preserves_output_at_steady_state() {
    let dt = 0.01;
    let config = PidConfig::new(PidGains::pid(2.0, 1.5, 0.3), dt);
    let mut pid = Pid::new(config).expect("valid config");
    let mut plant = FirstOrderPlant::new(1.0, 0.5, 0.0);

    // Reach steady state at r = 10, y = 10, u = 10.
    for _ in 0..2_000 {
        let u = pid.step(10.0, plant.y).expect("step succeeds");
        plant.step(u, dt);
    }
    let u_before = pid.last_output();
    assert_approx(plant.y, 10.0, 1e-4, "settled at 10");

    // Simultaneously change kp, ki, kd, and setpoint weight b.
    let new_config =
        PidConfig::new(PidGains::pid(6.0, 3.0, 0.9), dt).with_setpoint_weights(0.4, 0.0);
    pid.set_config(new_config)
        .expect("bumpless set_config succeeds");

    let u_after = pid.step(10.0, plant.y).expect("step after set_config");
    assert_approx(
        u_after,
        u_before,
        1e-4,
        "bumpless change preserves steady-state output",
    );
}

// 13. Bumpless change eliminates proportional jump even with non-zero error and absorbs D when kd -> 0.
#[test]
fn bumpless_change_preserves_output_with_nonzero_error_and_zeroing_kd() {
    let dt = 0.01;
    let config = PidConfig::new(PidGains::pid(2.0, 0.0, 1.0), dt);
    let mut pid = Pid::new(config).expect("valid config");

    // Build non-zero measurement error and non-zero derivative state.
    let _ = pid.step(10.0, 4.0).expect("step 0");
    let u_before = pid.step(10.0, 5.0).expect("step 1");
    assert!(
        pid.derivative().abs() > 1.0,
        "derivative should be non-zero"
    );

    // Change kp from 2.0 -> 8.0 and disable derivative (kd -> 0.0) while error = 5.0 != 0.
    pid.set_gains(PidGains::pid(8.0, 0.0, 0.0))
        .expect("bumpless set_gains succeeds");
    let u_after = pid.step(10.0, 5.0).expect("step after gain change");
    assert_approx(
        u_after,
        u_before,
        1e-12,
        "exact output preservation on bumpless change",
    );
    assert_eq!(pid.derivative(), 0.0, "derivative cleared when kd == 0");
}

// 14. Reset clears all internal state and replays bit-identically to a fresh instance.
#[test]
fn reset_clears_state_and_replays_identically() {
    let config = PidConfig::new(PidGains::pid(3.0, 1.2, 0.4), 0.02)
        .with_output_limits(-5.0, 5.0)
        .with_anti_windup(AntiWindup::BackCalculation { kt: 1.5 });
    let mut pid = Pid::new(config).expect("valid config");
    let mut fresh = Pid::new(config).expect("valid config");

    // Drive pid into complex transient/saturated state.
    for k in 0..100 {
        let _ = pid.step(10.0, (k as f64) * 0.05).expect("step");
    }
    assert!(pid.is_initialized());
    assert!(pid.integral().abs() > 0.0);

    pid.reset();
    assert!(!pid.is_initialized());
    assert_eq!(pid.integral(), 0.0);
    assert_eq!(pid.derivative(), 0.0);
    assert_eq!(pid.last_output(), 0.0);

    for k in 0..50 {
        let r = if k < 25 { 2.0 } else { -1.5 };
        let y = (k as f64) * 0.03;
        let u1 = pid.step(r, y).expect("step after reset");
        let u2 = fresh.step(r, y).expect("fresh step");
        assert_eq!(
            u1.to_bits(),
            u2.to_bits(),
            "reset replay must be bit-identical at k={k}"
        );
    }
}

// 15. Manual-to-automatic bumpless tracking via `track`.
#[test]
fn track_enables_bumpless_manual_to_auto_transfer() {
    let config = PidConfig::new(PidGains::pid(2.5, 1.0, 0.2), 0.01).with_output_limits(-10.0, 10.0);
    let mut pid = Pid::new(config).expect("valid config");

    pid.track(4.0, 4.0, 3.75).expect("track succeeds");
    assert!(pid.is_initialized());
    assert_approx(pid.last_output(), 3.75, 1e-12, "tracked last output");

    // First auto step at the same setpoint and measurement continues seamlessly at 3.75.
    let u = pid.step(4.0, 4.0).expect("step after track");
    assert_approx(u, 3.75, 1e-12, "bumpless first auto step");
}

// 16. Ziegler-Nichols open-loop tuning formulas match textbook values.
#[test]
fn ziegler_nichols_open_loop_matches_textbook_values() {
    let model = FopdtModel::new(2.0, 10.0, 2.0).expect("valid FOPDT");

    // P: kp = tau / (K * theta) = 10 / 4 = 2.5
    let p = model.ziegler_nichols_p().expect("ZN P");
    assert_approx(p.kp, 2.5, 1e-12, "ZN P kp");
    assert_eq!(p.ki, 0.0);
    assert_eq!(p.kd, 0.0);

    // PI: kp = 0.9 * 10 / 4 = 2.25; Ti = 2 / 0.3 = 20/3; ki = 2.25 / (20/3) = 0.3375
    let pi = model.ziegler_nichols_pi().expect("ZN PI");
    assert_approx(pi.kp, 2.25, 1e-12, "ZN PI kp");
    assert_approx(pi.ki, 0.3375, 1e-12, "ZN PI ki");
    assert_eq!(pi.kd, 0.0);

    // PID: kp = 1.2 * 10 / 4 = 3.0; Ti = 2*2 = 4.0 => ki = 0.75; Td = 0.5*2 = 1.0 => kd = 3.0
    let pid = model.ziegler_nichols_pid().expect("ZN PID");
    assert_approx(pid.kp, 3.0, 1e-12, "ZN PID kp");
    assert_approx(pid.ki, 0.75, 1e-12, "ZN PID ki");
    assert_approx(pid.kd, 3.0, 1e-12, "ZN PID kd");
}

// 17. Cohen-Coon tuning formulas match textbook values.
#[test]
fn cohen_coon_matches_textbook_values() {
    let model = FopdtModel::new(1.5, 8.0, 2.0).expect("valid FOPDT");
    // r = theta / tau = 2 / 8 = 0.25; tau / (K * theta) = 8 / 3.
    let r = 0.25;
    let base = 8.0 / 3.0;

    // P: kp = base * (1 + r/3)
    let p = model.cohen_coon_p().expect("CC P");
    assert_approx(p.kp, base * (1.0 + r / 3.0), 1e-12, "CC P kp");
    assert_eq!(p.ki, 0.0);
    assert_eq!(p.kd, 0.0);

    // PI: kp = base * (0.9 + r/12), Ti = theta * (30 + 3r) / (9 + 20r)
    let pi = model.cohen_coon_pi().expect("CC PI");
    let exp_pi_kp = base * (0.9 + r / 12.0);
    let exp_pi_ti = 2.0 * (30.0 + 3.0 * r) / (9.0 + 20.0 * r);
    assert_approx(pi.kp, exp_pi_kp, 1e-12, "CC PI kp");
    assert_approx(pi.ki, exp_pi_kp / exp_pi_ti, 1e-12, "CC PI ki");
    assert_eq!(pi.kd, 0.0);

    // PID: kp = base * (4/3 + r/4), Ti = theta * (32 + 6r) / (13 + 8r), Td = theta * 4 / (11 + 2r)
    let pid = model.cohen_coon_pid().expect("CC PID");
    let exp_pid_kp = base * (4.0 / 3.0 + r / 4.0);
    let exp_pid_ti = 2.0 * (32.0 + 6.0 * r) / (13.0 + 8.0 * r);
    let exp_pid_td = 2.0 * 4.0 / (11.0 + 2.0 * r);
    assert_approx(pid.kp, exp_pid_kp, 1e-12, "CC PID kp");
    assert_approx(pid.ki, exp_pid_kp / exp_pid_ti, 1e-12, "CC PID ki");
    assert_approx(pid.kd, exp_pid_kp * exp_pid_td, 1e-12, "CC PID kd");
}

// 18. SIMC (Skogestad) PI/PID formulas match textbook values in both normal and lag-dominant branches,
// and handle dead_time == 0 with the minimum epsilon floor.
#[test]
fn simc_pi_and_pid_match_textbook_values_and_zero_dead_time_epsilon() {
    // Branch 1: normal process where tau <= 4 * (tau_c + theta).
    // K = 2.0, tau = 5.0, theta = 1.0 => default tau_c = 1.0, 4*(1+1) = 8 > 5 => Ti = tau = 5.0.
    let normal = FopdtModel::new(2.0, 5.0, 1.0).expect("valid FOPDT");
    let pi_norm = normal.simc_pi().expect("SIMC PI normal");
    // kp = 5 / (2 * (1 + 1)) = 1.25; ki = 1.25 / 5 = 0.25.
    assert_approx(pi_norm.kp, 1.25, 1e-12, "SIMC PI normal kp");
    assert_approx(pi_norm.ki, 0.25, 1e-12, "SIMC PI normal ki");
    assert_eq!(pi_norm.kd, 0.0);

    // SIMC PID normal: denom = 1 + 0.5 = 1.5; Kc' = 5 / (2 * 1.5) = 5/3;
    // Ti' = min(5, 4 * 1.5) = 5.0; Td' = 0.5.
    // Parallel: kp = Kc'*(1 + 0.5/5) = (5/3)*1.1, ki = Kc'/5 = 1/3, kd = Kc'*0.5 = 5/6.
    let pid_norm = normal.simc_pid().expect("SIMC PID normal");
    assert_approx(pid_norm.kp, (5.0 / 3.0) * 1.1, 1e-12, "SIMC PID normal kp");
    assert_approx(pid_norm.ki, 1.0 / 3.0, 1e-12, "SIMC PID normal ki");
    assert_approx(pid_norm.kd, 5.0 / 6.0, 1e-12, "SIMC PID normal kd");

    // Branch 2: lag-dominant process where tau > 4 * (tau_c + theta).
    // K = 1.0, tau = 20.0, theta = 1.0 => default tau_c = 1.0, 4*(1+1) = 8 < 20 => Ti = 8.0.
    let lag_dom = FopdtModel::new(1.0, 20.0, 1.0).expect("valid FOPDT");
    let pi_lag = lag_dom.simc_pi().expect("SIMC PI lag-dominant");
    assert_approx(pi_lag.kp, 10.0, 1e-12, "SIMC PI lag-dom kp");
    assert_approx(pi_lag.ki, 10.0 / 8.0, 1e-12, "SIMC PI lag-dom ki");

    // SIMC PID lag-dominant: denom = 1.5; Kc' = 20 / 1.5; Ti' = min(20, 6) = 6; Td' = 0.5.
    let pid_lag = lag_dom.simc_pid().expect("SIMC PID lag-dominant");
    let kc_s = 20.0 / 1.5;
    assert_approx(
        pid_lag.kp,
        kc_s * (1.0 + 0.5 / 6.0),
        1e-12,
        "SIMC PID lag-dom kp",
    );
    assert_approx(pid_lag.ki, kc_s / 6.0, 1e-12, "SIMC PID lag-dom ki");
    assert_approx(pid_lag.kd, kc_s * 0.5, 1e-12, "SIMC PID lag-dom kd");

    // Dead time == 0.0: default tau_c clamps to SIMC_TAU_C_EPSILON, and PID reduces to PI (kd == 0).
    let zero_dt = FopdtModel::new(1.0, 2.0, 0.0).expect("zero dead time is valid");
    assert_eq!(zero_dt.default_simc_tau_c(), SIMC_TAU_C_EPSILON);
    let pi_zero = zero_dt.simc_pi().expect("SIMC PI with zero dead time");
    let pid_zero = zero_dt.simc_pid().expect("SIMC PID with zero dead time");
    assert!(pi_zero.kp.is_finite() && pi_zero.ki.is_finite());
    assert_eq!(
        pid_zero, pi_zero,
        "SIMC PID must match SIMC PI when dead_time == 0"
    );

    // Explicit tau_c works cleanly when dead_time == 0.0.
    let pi_custom = zero_dt
        .simc_pi_with_tau_c(0.5)
        .expect("SIMC PI with explicit tau_c");
    assert_approx(pi_custom.kp, 2.0 / 0.5, 1e-12, "explicit tau_c kp");
    assert_approx(pi_custom.ki, (2.0 / 0.5) / 2.0, 1e-12, "explicit tau_c ki");
}

// 19. Negative-gain (reverse-acting) FOPDT plant produces negative gains and stabilizes closed loop.
#[test]
fn reverse_acting_negative_gain_plant_tuning_and_control() {
    let model = FopdtModel::new(-2.0, 4.0, 0.5).expect("negative gain is valid");
    let gains = model.simc_pi().expect("SIMC PI for negative gain");
    assert!(
        gains.kp < 0.0 && gains.ki < 0.0,
        "gains must be negative for K < 0"
    );

    let dt = 0.01;
    let mut pid = Pid::new(PidConfig::new(gains, dt)).expect("valid config");
    let mut plant = FopdtPlant::new(model, dt);

    for _ in 0..3_000 {
        let u = pid.step(3.0, plant.y).expect("step succeeds");
        plant.step(u, dt);
    }
    assert_approx(
        plant.y,
        3.0,
        1e-3,
        "reverse-acting plant converges to setpoint",
    );
}

// 20. SIMC-tuned PI and PID controllers cleanly stabilize a simulated FOPDT plant with dead time.
#[test]
fn simc_tuned_controllers_stabilize_simulated_fopdt_plant() {
    let model = FopdtModel::new(1.8, 6.0, 1.0).expect("valid FOPDT");
    let dt = 0.02;
    let setpoint = 2.5;

    for gains in [
        model.simc_pi().expect("SIMC PI"),
        model.simc_pid().expect("SIMC PID"),
    ] {
        let mut pid = Pid::new(PidConfig::new(gains, dt)).expect("valid config");
        let mut plant = FopdtPlant::new(model, dt);
        let mut max_y = 0.0_f64;

        for _ in 0..2_500 {
            let u = pid.step(setpoint, plant.y).expect("step succeeds");
            let y = plant.step(u, dt);
            max_y = max_y.max(y);
        }

        assert_approx(plant.y, setpoint, 1e-3, "SIMC closed-loop steady state");
        assert!(
            max_y < setpoint * 1.25,
            "SIMC overshoot should be modest, got peak {max_y} for setpoint {setpoint}"
        );
    }
}

// 21. PidConfig validation rejects all invalid parameters (fail-closed).
#[test]
fn config_validation_rejects_invalid_parameters() {
    let base = PidConfig::new(PidGains::pid(1.0, 0.5, 0.1), 0.01).with_output_limits(-10.0, 10.0);
    assert!(Pid::new(base).is_ok());

    // Non-finite gains.
    for bad_gains in [
        PidGains::pid(f64::NAN, 0.0, 0.0),
        PidGains::pid(f64::INFINITY, 0.0, 0.0),
        PidGains::pid(1.0, f64::NEG_INFINITY, 0.0),
        PidGains::pid(1.0, 0.0, f64::NAN),
    ] {
        let mut c = base;
        c.gains = bad_gains;
        assert_eq!(Pid::new(c), Err(PidError::NonFiniteGain));
    }

    // Invalid dt (<= 0, NaN, Inf).
    for bad_dt in [0.0, -0.01, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut c = base;
        c.dt = bad_dt;
        assert!(matches!(Pid::new(c), Err(PidError::InvalidDt { .. })));
    }

    // Invalid output limits (min >= max, NaN, Inf).
    for (min, max) in [
        (5.0, 5.0),
        (6.0, 5.0),
        (f64::NAN, 10.0),
        (-10.0, f64::NAN),
        (f64::NEG_INFINITY, 10.0),
        (-10.0, f64::INFINITY),
    ] {
        let c = base.with_output_limits(min, max);
        assert!(matches!(
            Pid::new(c),
            Err(PidError::InvalidOutputLimits { .. })
        ));
    }

    // Invalid derivative filter N (<= 0, NaN, Inf).
    for bad_n in [0.0, -5.0, f64::NAN, f64::INFINITY] {
        let c = base.with_derivative_filter_n(bad_n);
        assert!(matches!(
            Pid::new(c),
            Err(PidError::InvalidDerivativeFilter { .. })
        ));
    }

    // Invalid setpoint weights (NaN, Inf).
    for (b, c_w) in [
        (f64::NAN, 0.0),
        (1.0, f64::INFINITY),
        (f64::NEG_INFINITY, 0.0),
    ] {
        let cfg = base.with_setpoint_weights(b, c_w);
        assert!(matches!(
            Pid::new(cfg),
            Err(PidError::InvalidSetpointWeight { .. })
        ));
    }

    // Invalid back-calculation tracking gain kt (<= 0, NaN, Inf).
    for bad_kt in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        let cfg = base.with_anti_windup(AntiWindup::BackCalculation { kt: bad_kt });
        assert!(matches!(
            Pid::new(cfg),
            Err(PidError::InvalidTrackingGain { .. })
        ));
    }
}

// 22. FopdtModel validation rejects invalid gain, tau, dead_time, tau_c, and zero dead_time for ZN/CC.
#[test]
fn fopdt_validation_rejects_invalid_models_and_rules() {
    for bad_gain in [0.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(matches!(
            FopdtModel::new(bad_gain, 5.0, 1.0),
            Err(PidError::InvalidProcessGain { .. })
        ));
    }
    for bad_tau in [0.0, -2.0, f64::NAN, f64::INFINITY] {
        assert!(matches!(
            FopdtModel::new(1.0, bad_tau, 1.0),
            Err(PidError::InvalidTimeConstant { .. })
        ));
    }
    for bad_dt in [-0.1, f64::NAN, f64::INFINITY] {
        assert!(matches!(
            FopdtModel::new(1.0, 5.0, bad_dt),
            Err(PidError::InvalidDeadTime { .. })
        ));
    }

    // Zero dead time is valid for FopdtModel and SIMC, but invalid for ZN and Cohen-Coon.
    let zero_dt = FopdtModel::new(1.0, 5.0, 0.0).expect("zero dead time valid");
    assert!(matches!(
        zero_dt.ziegler_nichols_p(),
        Err(PidError::InvalidDeadTime { .. })
    ));
    assert!(matches!(
        zero_dt.ziegler_nichols_pi(),
        Err(PidError::InvalidDeadTime { .. })
    ));
    assert!(matches!(
        zero_dt.ziegler_nichols_pid(),
        Err(PidError::InvalidDeadTime { .. })
    ));
    assert!(matches!(
        zero_dt.cohen_coon_p(),
        Err(PidError::InvalidDeadTime { .. })
    ));
    assert!(matches!(
        zero_dt.cohen_coon_pi(),
        Err(PidError::InvalidDeadTime { .. })
    ));
    assert!(matches!(
        zero_dt.cohen_coon_pid(),
        Err(PidError::InvalidDeadTime { .. })
    ));
    assert!(zero_dt.simc_pi().is_ok());
    assert!(zero_dt.simc_pid().is_ok());

    // Invalid explicit tau_c rejected.
    for bad_tau_c in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        assert!(matches!(
            zero_dt.simc_pi_with_tau_c(bad_tau_c),
            Err(PidError::InvalidClosedLoopTimeConstant { .. })
        ));
        assert!(matches!(
            zero_dt.simc_pid_with_tau_c(bad_tau_c),
            Err(PidError::InvalidClosedLoopTimeConstant { .. })
        ));
    }

    // Direct struct literal with invalid fields is still rejected by tuning methods.
    let unvalidated = FopdtModel {
        gain: 1.0,
        tau: -1.0,
        dead_time: 1.0,
    };
    assert!(matches!(
        unvalidated.simc_pi(),
        Err(PidError::InvalidTimeConstant { .. })
    ));
}

// 23. step() rejects NaN and Inf inputs without corrupting any internal state.
#[test]
fn step_rejects_nan_and_inf_without_corrupting_state() {
    let config = PidConfig::new(PidGains::pid(2.0, 1.5, 0.4), 0.01).with_output_limits(-20.0, 20.0);
    let mut pid = Pid::new(config).expect("valid config");
    let mut twin = Pid::new(config).expect("valid config");

    // Advance both controllers identically to establish non-trivial internal state.
    for k in 0..10 {
        let r = 3.0;
        let y = (k as f64) * 0.25;
        let u1 = pid.step(r, y).expect("valid step");
        let u2 = twin.step(r, y).expect("valid step");
        assert_eq!(u1.to_bits(), u2.to_bits());
    }

    let snapshot = pid;

    // Feed every bad combination into `pid`; every single one must fail without mutating state.
    for (bad_r, bad_y) in [
        (f64::NAN, 1.0),
        (1.0, f64::NAN),
        (f64::NAN, f64::NAN),
        (f64::INFINITY, 1.0),
        (1.0, f64::NEG_INFINITY),
    ] {
        let err = pid
            .step(bad_r, bad_y)
            .expect_err("non-finite input must fail");
        assert!(matches!(err, PidError::NonFiniteInput { .. }));
        assert_eq!(
            pid, snapshot,
            "controller state must remain byte-for-byte unchanged"
        );
    }

    // Subsequent valid steps must match the uninterrupted twin bit-for-bit.
    for k in 10..20 {
        let r = 3.0;
        let y = (k as f64) * 0.25;
        let u1 = pid.step(r, y).expect("valid step after rejection");
        let u2 = twin.step(r, y).expect("twin step");
        assert_eq!(
            u1.to_bits(),
            u2.to_bits(),
            "trajectory must remain bit-identical at k={k}"
        );
    }
}

// 24. Invalid set_gains / set_config / track fail closed without mutating config or state.
#[test]
fn invalid_reconfiguration_and_track_preserve_state() {
    let config = PidConfig::new(PidGains::pid(2.0, 1.0, 0.2), 0.01);
    let mut pid = Pid::new(config).expect("valid config");
    let _ = pid.step(5.0, 2.0).expect("step 0");
    let _ = pid.step(5.0, 2.5).expect("step 1");
    let snapshot = pid;

    assert_eq!(
        pid.set_gains(PidGains::pid(f64::NAN, 1.0, 0.0)),
        Err(PidError::NonFiniteGain)
    );
    assert_eq!(pid, snapshot);

    let bad_cfg = config.with_output_limits(5.0, -5.0);
    assert!(matches!(
        pid.set_config(bad_cfg),
        Err(PidError::InvalidOutputLimits { .. })
    ));
    assert_eq!(pid, snapshot);

    assert!(matches!(
        pid.track(f64::NAN, 1.0, 0.0),
        Err(PidError::NonFiniteInput { .. })
    ));
    assert!(matches!(
        pid.track(1.0, 1.0, f64::INFINITY),
        Err(PidError::NonFiniteOutput { .. })
    ));
    assert_eq!(pid, snapshot);
}

// 25. Bit-identical determinism across independent repeat runs.
#[test]
fn bit_identical_repeat_runs_are_deterministic() {
    let run_scenario = || -> Vec<u64> {
        let cfg = PidConfig::new(PidGains::pid(2.5, 1.8, 0.35), 0.01)
            .with_output_limits(-4.0, 4.0)
            .with_derivative_filter_n(12.0)
            .with_setpoint_weights(0.8, 0.0)
            .with_anti_windup(AntiWindup::BackCalculation { kt: 3.0 });
        let mut pid = Pid::new(cfg).expect("valid config");
        let mut plant = FirstOrderPlant::new(1.4, 0.9, 0.0);
        let mut bits = Vec::with_capacity(600);

        for k in 0..600 {
            if k == 250 {
                pid.set_gains(PidGains::pid(3.2, 2.1, 0.45))
                    .expect("bumpless retune");
            }
            if k == 450 {
                pid.reset();
            }
            let setpoint = if k < 150 {
                6.0
            } else if k < 350 {
                -2.0
            } else {
                3.0
            };
            let u = pid.step(setpoint, plant.y).expect("step succeeds");
            plant.step(u, 0.01);
            bits.push(u.to_bits());
        }
        bits
    };

    let run_a = run_scenario();
    let run_b = run_scenario();
    assert_eq!(
        run_a, run_b,
        "independent repeat runs must be bit-identical"
    );
}

// 26. Pure derivative controller (kp == 0, kd != 0) runs cleanly without NaN.
#[test]
fn pure_derivative_with_zero_kp_is_finite_and_well_behaved() {
    let dt = 0.01;
    let config = PidConfig::new(PidGains::pid(0.0, 0.0, 2.0), dt).with_derivative_filter_n(10.0);
    let mut pid = Pid::new(config).expect("valid pure-D config");

    let u0 = pid.step(0.0, 0.0).expect("step 0");
    assert_eq!(u0, 0.0);

    for k in 1..1_000 {
        let y = (k as f64) * dt; // unit ramp dy/dt = 1.0
        let u = pid.step(0.0, y).expect("step succeeds");
        assert!(u.is_finite());
    }
    // Steady-state filtered derivative on unit ramp must converge to -kd * 1.0 = -2.0.
    assert_approx(
        pid.last_output(),
        -2.0,
        1e-4,
        "pure-D steady-state on unit ramp",
    );
}
