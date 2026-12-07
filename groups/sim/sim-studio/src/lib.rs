//! Node 4.8: Unified Simulation & Analysis Studio (`sim-studio`).
//!
//! Orchestrates the five `groups/sim/*` solvers (`fem`, `cfd`, `multiphysics`,
//! `block-sim`, `matrix-lang`) in one deterministic benchmark workflow with
//! fail-closed validation and targeted fault injection.

use std::fmt;
use std::time::Instant;

use block_sim::{BlockDiagram, BlockKind, BlockSimConfig, MotorMode, MotorSupervisor};
use cfd::{CfdConfig, MacCavity};
use fem::{cantilever_fundamental_omega1, solve_cantilever_beam, FemConfig};
use matrix_lang::{render_svg_line_plot, MatrixLangConfig, Notebook};
use multiphysics::{
    solve_bimetallic_strip, solve_coupled_thermo_bar, timoshenko_bimetallic_tip_deflection,
    MultiPhysicsConfig,
};

/// Target solver crate within `sim-studio` for reporting and fault injection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FaultTarget {
    Fem,
    Cfd,
    Multiphysics,
    BlockSim,
    MatrixLang,
}

impl FaultTarget {
    /// All five benchmark targets in execution order.
    pub const ALL: [Self; 5] = [
        Self::Fem,
        Self::Cfd,
        Self::Multiphysics,
        Self::BlockSim,
        Self::MatrixLang,
    ];

    /// Parses a CLI fault target name (`fem|cfd|multiphysics|block-sim|matrix-lang`).
    pub fn parse(raw: &str) -> Result<Self, StudioError> {
        match raw.trim() {
            "fem" => Ok(Self::Fem),
            "cfd" => Ok(Self::Cfd),
            "multiphysics" => Ok(Self::Multiphysics),
            "block-sim" => Ok(Self::BlockSim),
            "matrix-lang" => Ok(Self::MatrixLang),
            other => Err(StudioError::InvalidFaultTarget(other.to_string())),
        }
    }

    /// Returns the canonical crate/CLI identifier for this target.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fem => "fem",
            Self::Cfd => "cfd",
            Self::Multiphysics => "multiphysics",
            Self::BlockSim => "block-sim",
            Self::MatrixLang => "matrix-lang",
        }
    }
}

impl fmt::Display for FaultTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Fail-closed error returned by `SimStudioApp`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StudioError {
    InvalidFaultTarget(String),
    SolverFailure { target: FaultTarget, detail: String },
    ValidationFailure { target: FaultTarget, detail: String },
}

impl StudioError {
    /// Returns the solver target associated with a solver/validation failure, if any.
    #[must_use]
    pub const fn target(&self) -> Option<FaultTarget> {
        match self {
            Self::InvalidFaultTarget(_) => None,
            Self::SolverFailure { target, .. } | Self::ValidationFailure { target, .. } => {
                Some(*target)
            }
        }
    }
}

impl fmt::Display for StudioError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidFaultTarget(raw) => write!(
                f,
                "invalid fault target {raw:?} (expected fem|cfd|multiphysics|block-sim|matrix-lang)"
            ),
            Self::SolverFailure { target, detail } => {
                write!(f, "solver failure in {target}: {detail}")
            }
            Self::ValidationFailure { target, detail } => {
                write!(f, "validation failure in {target}: {detail}")
            }
        }
    }
}

impl std::error::Error for StudioError {}

/// Single-solver benchmark output recorded inside [`BenchmarkSuiteReport`].
#[derive(Debug, Clone, PartialEq)]
pub struct BenchmarkResult {
    pub target: FaultTarget,
    pub passed: bool,
    pub duration_ms: f64,
    pub summary: String,
}

/// Aggregated report across all five simulation engines in `sim-studio`.
#[derive(Debug, Clone, PartialEq)]
pub struct BenchmarkSuiteReport {
    pub benchmarks: Vec<BenchmarkResult>,
    pub total_ms: f64,
}

impl BenchmarkSuiteReport {
    /// Number of benchmarks in this report that passed validation.
    #[must_use]
    pub fn passed_count(&self) -> usize {
        self.benchmarks.iter().filter(|b| b.passed).count()
    }

    /// Returns `true` iff all five benchmarks ran and passed.
    #[must_use]
    pub fn all_passed(&self) -> bool {
        self.benchmarks.len() == FaultTarget::ALL.len()
            && self.benchmarks.iter().all(|b| b.passed)
    }
}

/// Unified Simulation & Analysis Studio orchestrator.
pub struct SimStudioApp;

impl SimStudioApp {
    /// Executes all five solver benchmarks sequentially, failing closed on any
    /// solver error, numerical tolerance breach, or injected fault.
    pub fn run_all_benchmarks(
        inject_fault: Option<FaultTarget>,
    ) -> Result<BenchmarkSuiteReport, StudioError> {
        let suite_start = Instant::now();
        let mut benchmarks = Vec::with_capacity(FaultTarget::ALL.len());

        for target in FaultTarget::ALL {
            let fault = inject_fault == Some(target);
            let res = match target {
                FaultTarget::Fem => run_fem_benchmark(fault)?,
                FaultTarget::Cfd => run_cfd_benchmark(fault)?,
                FaultTarget::Multiphysics => run_multiphysics_benchmark(fault)?,
                FaultTarget::BlockSim => run_block_sim_benchmark(fault)?,
                FaultTarget::MatrixLang => run_matrix_lang_benchmark(fault)?,
            };
            if !res.passed {
                return Err(StudioError::ValidationFailure {
                    target,
                    detail: format!("benchmark did not pass: {}", res.summary),
                });
            }
            benchmarks.push(res);
        }

        Ok(BenchmarkSuiteReport {
            benchmarks,
            total_ms: suite_start.elapsed().as_secs_f64() * 1000.0,
        })
    }
}

fn solver_err<E: fmt::Display>(target: FaultTarget, err: E) -> StudioError {
    StudioError::SolverFailure {
        target,
        detail: err.to_string(),
    }
}

fn check_threshold(
    target: FaultTarget,
    ok: bool,
    detail: impl FnOnce() -> String,
) -> Result<(), StudioError> {
    if ok {
        Ok(())
    } else {
        Err(StudioError::ValidationFailure {
            target,
            detail: detail(),
        })
    }
}

fn run_fem_benchmark(fault: bool) -> Result<BenchmarkResult, StudioError> {
    let t0 = Instant::now();
    let cfg = FemConfig {
        max_config_bytes: 65536,
        max_dofs: 65536,
        cg_max_iters: 5000,
        cg_tol: 1e-10,
        deflection_tol_rel: 0.01,
        modal_tol_rel: 0.02,
        run_id: "sim-studio-fem".to_string(),
        artifact_subdir: "sim-studio".to_string(),
    };

    let (l, e_raw, i_z, p, rho_a) = (2.0_f64, 210e9_f64, 4.0e-6_f64, -1200.0_f64, 5.0_f64);
    let youngs = if fault { -e_raw } else { e_raw };
    let n_elems = 24;
    let dofs = solve_cantilever_beam(l, youngs, i_z, p, n_elems, &cfg)
        .map_err(|err| solver_err(FaultTarget::Fem, err))?;

    let w_tip = dofs[2 * n_elems];
    let analytic_w = p * l * l * l / (3.0 * youngs * i_z);
    let rel_err = ((w_tip - analytic_w) / analytic_w).abs();
    check_threshold(
        FaultTarget::Fem,
        rel_err.is_finite() && rel_err < cfg.deflection_tol_rel,
        || format!("cantilever rel_err {rel_err:.6} >= {}", cfg.deflection_tol_rel),
    )?;

    let omega1 = cantilever_fundamental_omega1(l, youngs, i_z, rho_a, 16)
        .map_err(|err| solver_err(FaultTarget::Fem, err))?;
    let beta1 = 1.875_104_068_711_961_2_f64;
    let analytic_omega1 = (beta1 * beta1 / (l * l)) * (youngs * i_z / rho_a).sqrt();
    let modal_rel_err = ((omega1 - analytic_omega1) / analytic_omega1).abs();
    check_threshold(
        FaultTarget::Fem,
        modal_rel_err.is_finite() && modal_rel_err < cfg.modal_tol_rel,
        || format!("modal rel_err {modal_rel_err:.6} >= {}", cfg.modal_tol_rel),
    )?;

    Ok(BenchmarkResult {
        target: FaultTarget::Fem,
        passed: true,
        duration_ms: t0.elapsed().as_secs_f64() * 1000.0,
        summary: format!(
            "tip_w={w_tip:.6e} analytic={analytic_w:.6e} tip_err_pct={:.6} omega1={omega1:.4}",
            rel_err * 100.0
        ),
    })
}

fn run_cfd_benchmark(fault: bool) -> Result<BenchmarkResult, StudioError> {
    let t0 = Instant::now();
    let cfg = CfdConfig {
        max_config_bytes: 65536,
        max_grid: 256,
        pressure_iters: 80,
        sor_omega: 1.75,
        div_tol: 1e-5,
        ghia_rms_tol: 0.03,
        poiseuille_tol: 1e-4,
        run_id: "sim-studio-cfd".to_string(),
        artifact_subdir: "sim-studio".to_string(),
    };

    let re = if fault { -100.0_f64 } else { 100.0_f64 };
    let mut sim = MacCavity::new(32, 32, 1.0, 1.0, re, 1.0, cfg.max_grid)
        .map_err(|err| solver_err(FaultTarget::Cfd, err))?;

    let mut max_div = 0.0_f64;
    for _ in 0..2500 {
        max_div = sim
            .step(0.005, cfg.pressure_iters, cfg.sor_omega)
            .map_err(|err| solver_err(FaultTarget::Cfd, err))?;
    }
    check_threshold(
        FaultTarget::Cfd,
        max_div.is_finite() && max_div <= cfg.div_tol,
        || format!("max_div {max_div:.6e} > {}", cfg.div_tol),
    )?;

    // Ghia, Ghia & Shin (1982) Re=100 centerline references
    let ghia_u: &[(f64, f64)] = &[
        (0.0000, 0.00000),
        (0.0547, -0.03717),
        (0.1016, -0.06434),
        (0.1719, -0.10150),
        (0.2813, -0.15662),
        (0.4531, -0.21090),
        (0.5000, -0.20581),
        (0.6172, -0.13641),
        (0.7344, 0.00332),
        (0.8516, 0.23151),
        (0.9531, 0.68717),
        (0.9688, 0.78871),
        (1.0000, 1.00000),
    ];
    let ghia_v: &[(f64, f64)] = &[
        (0.0000, 0.00000),
        (0.0625, 0.09233),
        (0.1563, 0.16077),
        (0.2344, 0.17527),
        (0.5000, 0.05454),
        (0.8047, -0.24533),
        (0.8594, -0.22445),
        (0.9063, -0.16914),
        (0.9453, -0.10313),
        (1.0000, 0.00000),
    ];

    let rms_u = (ghia_u
        .iter()
        .map(|&(y, u_ref)| (sim.sample_u_vertical_centerline(y) - u_ref).powi(2))
        .sum::<f64>()
        / ghia_u.len() as f64)
        .sqrt();
    let rms_v = (ghia_v
        .iter()
        .map(|&(x, v_ref)| (sim.sample_v_horizontal_centerline(x) - v_ref).powi(2))
        .sum::<f64>()
        / ghia_v.len() as f64)
        .sqrt();

    check_threshold(
        FaultTarget::Cfd,
        rms_u.is_finite() && rms_u <= cfg.ghia_rms_tol,
        || format!("ghia_rms_u {rms_u:.5} > {}", cfg.ghia_rms_tol),
    )?;
    check_threshold(
        FaultTarget::Cfd,
        rms_v.is_finite() && rms_v <= cfg.ghia_rms_tol,
        || format!("ghia_rms_v {rms_v:.5} > {}", cfg.ghia_rms_tol),
    )?;

    Ok(BenchmarkResult {
        target: FaultTarget::Cfd,
        passed: true,
        duration_ms: t0.elapsed().as_secs_f64() * 1000.0,
        summary: format!(
            "re=100 max_div={max_div:.3e} ghia_rms_u={rms_u:.5} ghia_rms_v={rms_v:.5}"
        ),
    })
}

fn run_multiphysics_benchmark(fault: bool) -> Result<BenchmarkResult, StudioError> {
    let t0 = Instant::now();
    let cfg = MultiPhysicsConfig {
        max_config_bytes: 65536,
        max_elems: 8192,
        poisson_tol: 1e-6,
        thermal_tol: 1e-6,
        bimetallic_tol_rel: 0.01,
        run_id: "sim-studio-multiphysics".to_string(),
        artifact_subdir: "sim-studio".to_string(),
    };

    let (l_bar, area, e_bar_raw, alpha, dt_bar) = (2.0_f64, 0.01_f64, 200e9_f64, 12e-6_f64, 100.0_f64);
    let e_bar = if fault { -e_bar_raw } else { e_bar_raw };

    let (_t_free, _u_free, free_res) = solve_coupled_thermo_bar(
        l_bar,
        area,
        e_bar,
        alpha,
        50.0,
        10,
        cfg.max_elems,
        100.0,
        100.0,
        0.0,
        false,
    )
    .map_err(|err| solver_err(FaultTarget::Multiphysics, err))?;

    let exact_dl = alpha * l_bar * dt_bar;
    let dl_err = (free_res.elongation - exact_dl).abs();
    check_threshold(
        FaultTarget::Multiphysics,
        dl_err.is_finite() && dl_err <= cfg.thermal_tol,
        || format!("free thermal elongation err {dl_err:.6e} > {}", cfg.thermal_tol),
    )?;

    let (_t_clamp, _u_clamp, clamped_res) = solve_coupled_thermo_bar(
        l_bar,
        area,
        e_bar,
        alpha,
        50.0,
        10,
        cfg.max_elems,
        100.0,
        100.0,
        0.0,
        true,
    )
    .map_err(|err| solver_err(FaultTarget::Multiphysics, err))?;
    let exact_stress = -e_bar * alpha * dt_bar;
    let stress_rel_err = ((clamped_res.constrained_stress - exact_stress) / exact_stress).abs();
    check_threshold(
        FaultTarget::Multiphysics,
        stress_rel_err.is_finite() && stress_rel_err <= 1e-6,
        || format!("constrained stress rel_err {stress_rel_err:.6e} > 1e-6"),
    )?;

    let (l, w, t1, t2, e1, e2, a1, a2, dt) =
        (0.20_f64, 0.01_f64, 0.001_f64, 0.001_f64, 200e9_f64, 100e9_f64, 12e-6_f64, 24e-6_f64, 80.0_f64);
    let fem_tip = solve_bimetallic_strip(l, w, t1, t2, e1, e2, a1, a2, dt, 32, cfg.max_elems)
        .map_err(|err| solver_err(FaultTarget::Multiphysics, err))?;
    let analytic = timoshenko_bimetallic_tip_deflection(l, t1, t2, e1, e2, a1, a2, dt);
    let bimetal_rel_err = ((fem_tip.abs() - analytic.abs()) / analytic.abs()).abs();
    check_threshold(
        FaultTarget::Multiphysics,
        bimetal_rel_err.is_finite() && bimetal_rel_err <= cfg.bimetallic_tol_rel,
        || format!("bimetallic rel_err {bimetal_rel_err:.6} > {}", cfg.bimetallic_tol_rel),
    )?;

    Ok(BenchmarkResult {
        target: FaultTarget::Multiphysics,
        passed: true,
        duration_ms: t0.elapsed().as_secs_f64() * 1000.0,
        summary: format!(
            "free_dl={:.6e} dl_err={dl_err:.3e} bimetallic_err_pct={:.6}",
            free_res.elongation,
            bimetal_rel_err * 100.0
        ),
    })
}

fn run_block_sim_benchmark(fault: bool) -> Result<BenchmarkResult, StudioError> {
    let t0 = Instant::now();
    let cfg = BlockSimConfig {
        max_config_bytes: 65536,
        max_blocks: 512,
        rk4_tol: 1e-6,
        pid_ss_err_tol: 0.005,
        max_overshoot: 0.10,
        run_id: "sim-studio-block-sim".to_string(),
        artifact_subdir: "sim-studio".to_string(),
    };

    if fault {
        let mut bad_graph = BlockDiagram::new(cfg.max_blocks);
        bad_graph
            .add_block(BlockKind::Gain { input: 1, k: 2.0 })
            .map_err(|err| solver_err(FaultTarget::BlockSim, err))?;
        bad_graph
            .add_block(BlockKind::Gain { input: 0, k: 0.5 })
            .map_err(|err| solver_err(FaultTarget::BlockSim, err))?;
        bad_graph
            .simulate_rk4(0.01, 10)
            .map_err(|err| solver_err(FaultTarget::BlockSim, err))?;
        return Err(StudioError::ValidationFailure {
            target: FaultTarget::BlockSim,
            detail: "injected algebraic loop unexpectedly succeeded".to_string(),
        });
    }

    let target_omega = 100.0_f64;
    let mut g = BlockDiagram::new(cfg.max_blocks);
    let sp = g
        .add_block(BlockKind::Step {
            t_step: 0.0,
            low: 0.0,
            high: target_omega,
        })
        .map_err(|err| solver_err(FaultTarget::BlockSim, err))?;
    let err = g
        .add_block(BlockKind::SumDiff { pos: sp, neg: 3 })
        .map_err(|err| solver_err(FaultTarget::BlockSim, err))?;
    let pid = g
        .add_block(BlockKind::Pid {
            err_in: err,
            kp: 1.2,
            ki: 1.8,
            kd: 0.02,
            max_out: 48.0,
        })
        .map_err(|err| solver_err(FaultTarget::BlockSim, err))?;
    let motor = g
        .add_block(BlockKind::DcMotor {
            voltage_in: pid,
            r: 1.0,
            l: 0.01,
            kt: 0.1,
            ke: 0.1,
            j: 0.002,
            b: 0.004,
        })
        .map_err(|err| solver_err(FaultTarget::BlockSim, err))?;
    g.add_block(BlockKind::Scope { input: motor })
        .map_err(|err| solver_err(FaultTarget::BlockSim, err))?;

    let trace = g
        .simulate_rk4(0.001, 2000)
        .map_err(|err| solver_err(FaultTarget::BlockSim, err))?;
    let speeds = trace.scope_samples.first().ok_or_else(|| StudioError::ValidationFailure {
        target: FaultTarget::BlockSim,
        detail: "missing scope trace".to_string(),
    })?;
    let max_speed = speeds.iter().map(|s| s.1).fold(0.0_f64, f64::max);
    let final_speed = speeds.last().map(|s| s.1).ok_or_else(|| StudioError::ValidationFailure {
        target: FaultTarget::BlockSim,
        detail: "empty scope samples".to_string(),
    })?;

    let ss_err = ((final_speed - target_omega) / target_omega).abs();
    let overshoot = ((max_speed - target_omega) / target_omega).max(0.0);
    check_threshold(
        FaultTarget::BlockSim,
        ss_err.is_finite() && ss_err <= cfg.pid_ss_err_tol,
        || format!("pid ss_err {ss_err:.6} > {}", cfg.pid_ss_err_tol),
    )?;
    check_threshold(
        FaultTarget::BlockSim,
        overshoot.is_finite() && overshoot <= cfg.max_overshoot,
        || format!("pid overshoot {overshoot:.6} > {}", cfg.max_overshoot),
    )?;

    let mut fsm = MotorSupervisor::new();
    let m0 = fsm.step(false, 0.0, target_omega, false);
    let m1 = fsm.step(true, 15.0, target_omega, false);
    let m2 = fsm.step(true, final_speed, target_omega, false);
    check_threshold(
        FaultTarget::BlockSim,
        m0 == MotorMode::Idle && m1 == MotorMode::RampUp && m2 == MotorMode::Cruise,
        || format!("unexpected supervisor transitions: {m0:?} -> {m1:?} -> {m2:?}"),
    )?;

    Ok(BenchmarkResult {
        target: FaultTarget::BlockSim,
        passed: true,
        duration_ms: t0.elapsed().as_secs_f64() * 1000.0,
        summary: format!(
            "samples={} target={target_omega:.2} final_w={final_speed:.4} ss_err={ss_err:.6} overshoot={overshoot:.6}",
            trace.times.len()
        ),
    })
}

fn run_matrix_lang_benchmark(fault: bool) -> Result<BenchmarkResult, StudioError> {
    let t0 = Instant::now();
    let cfg = MatrixLangConfig {
        max_config_bytes: 65536,
        max_elements: 131072,
        solve_tol: 1e-9,
        passband_db_tol: 1.5,
        stopband_min_atten_db: 20.0,
        run_id: "sim-studio-matrix-lang".to_string(),
        artifact_subdir: "sim-studio".to_string(),
    };

    let mut nb = Notebook::new(cfg.max_elements);
    if fault {
        nb.run_cell("fault_out = undefined_signal + 1.0")
            .map_err(|err| solver_err(FaultTarget::MatrixLang, err))?;
        return Err(StudioError::ValidationFailure {
            target: FaultTarget::MatrixLang,
            detail: "injected notebook error unexpectedly succeeded".to_string(),
        });
    }

    nb.run_cell(
        "
        t = linspace(0, 1.0 - 1.0/1024, 1024)
        sig = sin(2 * pi * 50 * t) + 0.8 * sin(2 * pi * 220 * t)
        mag_in = fft_mag(sig)
    ",
    )
    .map_err(|err| solver_err(FaultTarget::MatrixLang, err))?;

    nb.run_cell(
        "
        h = fir_lowpass(65, 110, 1024)
        clean = conv(sig, h)
        mag_out = fft_mag(clean)
    ",
    )
    .map_err(|err| solver_err(FaultTarget::MatrixLang, err))?;

    let mag_in = &nb
        .vars
        .get("mag_in")
        .ok_or_else(|| StudioError::ValidationFailure {
            target: FaultTarget::MatrixLang,
            detail: "missing mag_in variable".to_string(),
        })?
        .data;
    let mag_out = &nb
        .vars
        .get("mag_out")
        .ok_or_else(|| StudioError::ValidationFailure {
            target: FaultTarget::MatrixLang,
            detail: "missing mag_out variable".to_string(),
        })?
        .data;

    check_threshold(
        FaultTarget::MatrixLang,
        mag_in.len() > 220 && mag_out.len() > 220 && mag_in[50] > 0.90 && mag_in[220] > 0.70,
        || "input spectrum bins missing expected 50 Hz / 220 Hz tones".to_string(),
    )?;

    let pass_db = 20.0 * (mag_out[50] / mag_in[50]).log10();
    let stop_atten_db = -20.0 * (mag_out[220].max(1e-12) / mag_in[220]).log10();

    check_threshold(
        FaultTarget::MatrixLang,
        pass_db.is_finite() && pass_db.abs() <= cfg.passband_db_tol,
        || format!("passband gain drift {pass_db:.3} dB exceeds +/-{}", cfg.passband_db_tol),
    )?;
    check_threshold(
        FaultTarget::MatrixLang,
        stop_atten_db.is_finite() && stop_atten_db >= cfg.stopband_min_atten_db,
        || format!(
            "stopband attenuation {stop_atten_db:.2} dB < {}",
            cfg.stopband_min_atten_db
        ),
    )?;

    let svg = render_svg_line_plot(mag_out, 400, 180);
    check_threshold(
        FaultTarget::MatrixLang,
        svg.contains("<svg") && svg.contains("<polyline"),
        || "SVG spectrum render missing <svg> or <polyline>".to_string(),
    )?;

    Ok(BenchmarkResult {
        target: FaultTarget::MatrixLang,
        passed: true,
        duration_ms: t0.elapsed().as_secs_f64() * 1000.0,
        summary: format!(
            "pass50_db={pass_db:.3} stop220_atten_db={stop_atten_db:.2} svg_bytes={}",
            svg.len()
        ),
    })
}
