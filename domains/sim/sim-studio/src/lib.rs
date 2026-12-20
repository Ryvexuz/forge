//! Node 4.8: Unified Simulation & Analysis Studio (`sim-studio`).
//!
//! Orchestrates the five `groups/sim/*` solvers (`fem`, `cfd`, `multiphysics`,
//! `block-sim`, `matrix-lang`) in one deterministic benchmark workflow with
//! fail-closed validation and targeted fault injection.

pub mod cht;
pub mod convergence;

pub use cht::{ChtConfig, ChtIteration, ChtReport, ChtWall, solve_cht_picard};

use std::fmt;
use std::time::Instant;

use block_sim::{BlockDiagram, BlockKind, BlockSimConfig, MotorMode, MotorSupervisor, SimTrace};
use cfd::{CfdConfig, MacCavity, measure_cavity};
use fem::{FemConfig, cantilever_fundamental_omega1, solve_cantilever_beam};
use matrix_lang::{MAX_ELEMENTS, Matrix, MatrixLangConfig, NotebookDocument, TUTORIAL};
use multiphysics::{
    AxialRestraint, MultiPhysicsConfig, ThermalBox, solve_bimetallic_strip,
    solve_coupled_thermo_bar, timoshenko_bimetallic_tip_deflection,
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
        self.benchmarks.len() == FaultTarget::ALL.len() && self.benchmarks.iter().all(|b| b.passed)
    }

    /// Looks up a benchmark result by solver target.
    #[must_use]
    pub fn result_for(&self, target: FaultTarget) -> Option<&BenchmarkResult> {
        self.benchmarks.iter().find(|b| b.target == target)
    }

    /// Returns the first benchmark target that failed or was not run, if any.
    #[must_use]
    pub fn first_failing_target(&self) -> Option<FaultTarget> {
        self.benchmarks
            .iter()
            .find(|b| !b.passed)
            .map(|b| b.target)
            .or_else(|| {
                FaultTarget::ALL
                    .into_iter()
                    .find(|&t| self.result_for(t).is_none())
            })
    }

    /// Formats a structured semicolon-delimited report suitable for `AssetDb` storage.
    #[must_use]
    pub fn to_kv_report(&self) -> String {
        let status = |target: FaultTarget| match self.result_for(target) {
            Some(r) if r.passed => "ok",
            Some(_) => "failed",
            None => "not_run",
        };
        format!(
            "suite={};fem={};cfd={};multiphysics={};block_sim={};matrix_lang={};passed={}/{};total_ms={:.3}",
            if self.all_passed() {
                "all_5_passed"
            } else {
                "incomplete"
            },
            status(FaultTarget::Fem),
            status(FaultTarget::Cfd),
            status(FaultTarget::Multiphysics),
            status(FaultTarget::BlockSim),
            status(FaultTarget::MatrixLang),
            self.passed_count(),
            FaultTarget::ALL.len(),
            self.total_ms,
        )
    }

    /// Serializes this suite report as deterministic JSON without external serializer crates.
    #[must_use]
    pub fn to_json(&self) -> String {
        let mut out = String::from("{\n");
        out.push_str(&format!(
            "  \"all_passed\": {},\n  \"passed_count\": {},\n  \"total_benchmarks\": {},\n  \"total_ms\": {:.3},\n  \"benchmarks\": [\n",
            self.all_passed(),
            self.passed_count(),
            FaultTarget::ALL.len(),
            self.total_ms
        ));
        for (idx, b) in self.benchmarks.iter().enumerate() {
            let comma = if idx + 1 < self.benchmarks.len() {
                ","
            } else {
                ""
            };
            out.push_str(&format!(
                "    {{\"target\": \"{}\", \"passed\": {}, \"duration_ms\": {:.3}, \"summary\": \"{}\"}}{comma}\n",
                b.target.as_str(),
                b.passed,
                b.duration_ms,
                escape_json_str(&b.summary),
            ));
        }
        out.push_str("  ]\n}\n");
        out
    }
}

/// Real 2D staggered-MAC Navier-Stokes velocity and pressure field snapshot from `cfd::MacCavity`.
#[derive(Debug, Clone, PartialEq)]
pub struct CfdFieldSnapshot {
    pub nx: usize,
    pub ny: usize,
    pub re: f64,
    pub lid_speed: f64,
    pub steps: usize,
    pub max_div: f64,
    /// Cell-centered horizontal velocity `u` (length `nx * ny`, row-major `j * nx + i`).
    pub u_center: Vec<f64>,
    /// Cell-centered vertical velocity `v` (length `nx * ny`, row-major `j * nx + i`).
    pub v_center: Vec<f64>,
    /// Cell-centered velocity magnitude `sqrt(u^2 + v^2)` (length `nx * ny`).
    pub speed: Vec<f64>,
    /// Cell-centered pressure `p` (length `nx * ny`).
    pub pressure: Vec<f64>,
    pub max_speed: f64,
    pub min_pressure: f64,
    pub max_pressure: f64,
}

/// Real 3D coupled thermo-elastic field snapshot produced by `multiphysics::ThermalBox`.
#[derive(Debug, Clone, PartialEq)]
pub struct MultiphysicsThermalSnapshot {
    pub nx: usize,
    pub ny: usize,
    pub nz: usize,
    pub slice_z: usize,
    pub size_m: [f64; 3],
    pub end_k: [f64; 2],
    pub reference_k: f64,
    /// Mid-plane 2D temperature slice in Kelvin, length `(nx + 1) * (ny + 1)`.
    pub slice_temperatures_k: Vec<f64>,
    /// Mid-plane 2D Von Mises stress slice in Pa, length `(nx + 1) * (ny + 1)`.
    pub slice_von_mises_pa: Vec<f64>,
    pub min_temp_k: f64,
    pub max_temp_k: f64,
    pub max_von_mises_pa: f64,
    pub max_disp_m: f64,
    pub heat_in_w: [f64; 2],
    pub generated_w: f64,
    pub axial_reactions_n: [f64; 2],
}

/// Combined Simulation Suite execution output containing all 5 benchmark results
/// alongside real CFD and Multiphysics solver field snapshots for visualization.
#[derive(Debug, Clone, PartialEq)]
pub struct SuiteRunOutput {
    pub report: BenchmarkSuiteReport,
    pub cfd_field: CfdFieldSnapshot,
    pub thermal_field: MultiphysicsThermalSnapshot,
}

fn escape_json_str(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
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

    /// Solves a real 2D lid-driven cavity on a staggered MAC grid and returns
    /// cell-centered velocity, speed, and pressure fields for visualization.
    pub fn solve_cfd_field(
        nx: usize,
        ny: usize,
        re: f64,
        lid_speed: f64,
        steps: usize,
    ) -> Result<CfdFieldSnapshot, StudioError> {
        let cfg = CfdConfig::parse_toml_str(include_str!("../../cfd/broadsword.toml"))
            .map_err(|err| solver_err(FaultTarget::Cfd, err))?;
        if steps == 0 {
            return Err(StudioError::ValidationFailure {
                target: FaultTarget::Cfd,
                detail: "steps must be > 0".to_string(),
            });
        }
        let mut cavity = MacCavity::new(nx, ny, 1.0, 1.0, re, lid_speed, cfg.max_grid)
            .map_err(|err| solver_err(FaultTarget::Cfd, err))?;
        let dt = 0.005_f64;
        let div_tol = cfg.div_tol.min(1e-5);
        let mut max_div = 0.0_f64;

        for _ in 0..steps {
            let mut accepted = None;
            for mult in [1usize, 2, 4, 8, 16] {
                let sweeps = cfg.pressure_iters.saturating_mul(mult);
                let mut candidate = cavity.clone();
                let div = candidate
                    .step(dt, sweeps, cfg.sor_omega)
                    .map_err(|err| solver_err(FaultTarget::Cfd, err))?;
                if div.is_finite() && div <= div_tol {
                    accepted = Some((candidate, div));
                    break;
                }
            }
            let (next, div) = accepted.ok_or_else(|| StudioError::ValidationFailure {
                target: FaultTarget::Cfd,
                detail: format!(
                    "pressure projection failed to converge within div_tol={div_tol:.2e}"
                ),
            })?;
            max_div = max_div.max(div);
            cavity = next;
        }

        let cell_count = nx * ny;
        let mut u_center = Vec::with_capacity(cell_count);
        let mut v_center = Vec::with_capacity(cell_count);
        let mut speed = Vec::with_capacity(cell_count);
        let mut pressure = Vec::with_capacity(cell_count);
        let mut max_speed = 0.0_f64;
        let mut min_pressure = f64::INFINITY;
        let mut max_pressure = f64::NEG_INFINITY;

        for j in 0..ny {
            for i in 0..nx {
                let u_left = cavity.u[j * (nx + 1) + i];
                let u_right = cavity.u[j * (nx + 1) + i + 1];
                let v_bot = cavity.v[j * nx + i];
                let v_top = cavity.v[(j + 1) * nx + i];
                let uc = 0.5 * (u_left + u_right);
                let vc = 0.5 * (v_bot + v_top);
                let sp = (uc * uc + vc * vc).sqrt();
                let p = cavity.p[j * nx + i];
                u_center.push(uc);
                v_center.push(vc);
                speed.push(sp);
                pressure.push(p);
                max_speed = max_speed.max(sp);
                min_pressure = min_pressure.min(p);
                max_pressure = max_pressure.max(p);
            }
        }

        check_threshold(
            FaultTarget::Cfd,
            max_speed.is_finite()
                && max_speed > 0.0
                && min_pressure.is_finite()
                && max_pressure.is_finite()
                && max_div.is_finite()
                && max_div <= div_tol,
            || format!("invalid CFD field snapshot (max_speed={max_speed}, max_div={max_div})"),
        )?;

        Ok(CfdFieldSnapshot {
            nx,
            ny,
            re,
            lid_speed,
            steps,
            max_div,
            u_center,
            v_center,
            speed,
            pressure,
            max_speed,
            min_pressure,
            max_pressure,
        })
    }

    /// Solves the default studio 2D Re=100 cavity field (`24x24`, 120 projection steps).
    pub fn default_cfd_field(fault: bool) -> Result<CfdFieldSnapshot, StudioError> {
        let lid = if fault { -1.0 } else { 1.0 };
        Self::solve_cfd_field(24, 24, 100.0, lid, 120)
    }

    /// Solves a real 3D coupled thermo-elastic box via `multiphysics::ThermalBox` and
    /// extracts the mid-plane temperature and Von Mises stress fields.
    pub fn solve_multiphysics_thermal(
        spec: ThermalBox,
    ) -> Result<MultiphysicsThermalSnapshot, StudioError> {
        let fem_cfg = FemConfig {
            max_config_bytes: 65536,
            max_dofs: 65536,
            cg_max_iters: 5000,
            cg_tol: 1e-10,
            deflection_tol_rel: 0.01,
            modal_tol_rel: 0.02,
            run_id: "sim-studio-thermal-fem".to_string(),
            artifact_subdir: "sim-studio".to_string(),
        };
        let mp_cfg = MultiPhysicsConfig {
            max_config_bytes: 65536,
            max_elems: 8192,
            poisson_tol: 1e-6,
            thermal_tol: 1e-6,
            bimetallic_tol_rel: 0.01,
            run_id: "sim-studio-thermal-mp".to_string(),
            artifact_subdir: "sim-studio".to_string(),
        };

        let study = spec
            .solve(&fem_cfg, &mp_cfg)
            .map_err(|err| solver_err(FaultTarget::Multiphysics, err))?;

        let [nx, ny, nz] = spec.cells;
        let slice_z = nz / 2;
        let slice_len = (nx + 1) * (ny + 1);
        let mut slice_temperatures_k = Vec::with_capacity(slice_len);
        let mut slice_von_mises_pa = Vec::with_capacity(slice_len);

        for j in 0..=ny {
            for i in 0..=nx {
                let idx = (slice_z * (ny + 1) + j) * (nx + 1) + i;
                let t = *study.temperatures_k.get(idx).ok_or_else(|| {
                    StudioError::ValidationFailure {
                        target: FaultTarget::Multiphysics,
                        detail: format!("temperature vertex index {idx} out of bounds"),
                    }
                })?;
                let vm = *study.mechanics.vertex_peaks_pa.get(idx).ok_or_else(|| {
                    StudioError::ValidationFailure {
                        target: FaultTarget::Multiphysics,
                        detail: format!("stress vertex index {idx} out of bounds"),
                    }
                })?;
                slice_temperatures_k.push(t);
                slice_von_mises_pa.push(vm);
            }
        }

        let min_temp_k = slice_temperatures_k
            .iter()
            .copied()
            .fold(f64::INFINITY, f64::min);
        let max_temp_k = slice_temperatures_k
            .iter()
            .copied()
            .fold(f64::NEG_INFINITY, f64::max);
        let max_disp_m = study
            .mechanics
            .displacements
            .as_chunks::<3>()
            .0
            .iter()
            .map(|c| (c[0] * c[0] + c[1] * c[1] + c[2] * c[2]).sqrt())
            .fold(0.0_f64, f64::max);

        check_threshold(
            FaultTarget::Multiphysics,
            min_temp_k.is_finite()
                && max_temp_k.is_finite()
                && max_temp_k > min_temp_k
                && study.mechanics.max_von_mises_pa.is_finite()
                && max_disp_m.is_finite(),
            || format!("invalid thermal field snapshot (min_T={min_temp_k}, max_T={max_temp_k})"),
        )?;

        Ok(MultiphysicsThermalSnapshot {
            nx,
            ny,
            nz,
            slice_z,
            size_m: spec.size_m,
            end_k: spec.end_k,
            reference_k: spec.reference_k,
            slice_temperatures_k,
            slice_von_mises_pa,
            min_temp_k,
            max_temp_k,
            max_von_mises_pa: study.mechanics.max_von_mises_pa,
            max_disp_m,
            heat_in_w: study.heat_in_w,
            generated_w: study.generated_w,
            axial_reactions_n: study.axial_reactions_n,
        })
    }

    /// Solves the default studio 3D coupled thermo-elastic box (clamped ends, internal heat source).
    pub fn default_multiphysics_thermal(
        fault: bool,
    ) -> Result<MultiphysicsThermalSnapshot, StudioError> {
        let spec = ThermalBox {
            size_m: [0.20, 0.08, 0.06],
            cells: [8, 4, 2],
            conductivity_w_m_k: 45.0,
            heat_source_w_m3: 2.5e5,
            end_k: [300.0, 420.0],
            reference_k: 293.15,
            young_pa: if fault { -200e9 } else { 200e9 },
            poisson: 0.30,
            alpha_per_k: 12e-6,
            restraint: AxialRestraint::BothEnds,
        };
        Self::solve_multiphysics_thermal(spec)
    }

    /// Executes all five solver benchmarks and produces real CFD + Multiphysics field
    /// snapshots for interactive/offscreen studio visualization. Fails closed on any
    /// solver error, tolerance breach, or injected fault.
    pub fn run_suite_with_fields(
        inject_fault: Option<FaultTarget>,
    ) -> Result<SuiteRunOutput, StudioError> {
        let report = Self::run_all_benchmarks(inject_fault)?;
        if !report.all_passed() {
            return Err(StudioError::ValidationFailure {
                target: report.first_failing_target().unwrap_or(FaultTarget::Fem),
                detail: "suite report did not pass all 5 benchmarks".to_string(),
            });
        }
        let cfd_field = Self::default_cfd_field(false)?;
        let thermal_field = Self::default_multiphysics_thermal(false)?;
        Ok(SuiteRunOutput {
            report,
            cfd_field,
            thermal_field,
        })
    }
}

/// Run `notebook` on one scope of a batch block-sim trace.
///
/// Binds the sample times as the `1 x N` row vector `time_name` and the
/// samples of the scope block `scope_block` as the `1 x N` row vector
/// `signal_name`, then runs the notebook from a clean state through
/// [`NotebookDocument::run_with_inputs`]. Exactly one channel of the trace may
/// hold samples of that scope, every sample of that channel must come from it,
/// and the channel must have one sample per time. Times must be finite and
/// strictly increasing. Sizes are checked against the notebook element budget
/// before the trace is copied. The bound inputs are never written to the saved
/// notebook. On any failure the notebook keeps no outputs.
pub fn run_trace_notebook(
    notebook: &mut NotebookDocument,
    trace: &SimTrace,
    scope_block: usize,
    time_name: &str,
    signal_name: &str,
) -> Result<(), StudioError> {
    let bound = bind_scope(trace, scope_block);
    let (time, signal) = match bound {
        Ok(pair) => pair,
        Err(err) => {
            notebook.clear_outputs();
            return Err(err);
        }
    };
    notebook
        .run_with_inputs(&[(time_name, &time), (signal_name, &signal)])
        .map_err(|err| solver_err(FaultTarget::MatrixLang, err))
}

fn bind_scope(trace: &SimTrace, scope_block: usize) -> Result<(Matrix, Matrix), StudioError> {
    let invalid = |detail: String| StudioError::ValidationFailure {
        target: FaultTarget::BlockSim,
        detail,
    };
    let mut channels = trace
        .scope_samples
        .iter()
        .filter(|samples| samples.iter().any(|&(id, _)| id == scope_block));
    let channel = channels
        .next()
        .ok_or_else(|| invalid(format!("trace has no scope block {scope_block}")))?;
    if channels.next().is_some() {
        return Err(invalid(format!(
            "scope {scope_block} is ambiguous: several channels hold its samples"
        )));
    }
    if channel.iter().any(|&(id, _)| id != scope_block) {
        return Err(invalid(format!(
            "scope {scope_block} channel mixes samples from other blocks"
        )));
    }
    let n = trace.times.len();
    if channel.len() != n {
        return Err(invalid(format!(
            "scope {scope_block} has {} samples for {n} times",
            channel.len(),
        )));
    }
    if let Some(k) = trace.times.iter().position(|t| !t.is_finite()) {
        return Err(invalid(format!("trace time {k} is non-finite")));
    }
    if let Some(k) = trace.times.windows(2).position(|w| w[0] >= w[1]) {
        return Err(invalid(format!(
            "trace times are not strictly increasing at sample {}: {} then {}",
            k + 1,
            trace.times[k],
            trace.times[k + 1]
        )));
    }
    // Time and signal are both bound, so together they need 2n elements.
    if n.saturating_mul(2) > MAX_ELEMENTS {
        return Err(solver_err(
            FaultTarget::MatrixLang,
            format!("trace of {n} samples: inputs exceed the element budget of {MAX_ELEMENTS}"),
        ));
    }
    let row = |data: Vec<f64>| {
        Matrix::from_vec(1, n, data, MAX_ELEMENTS)
            .map_err(|err| invalid(format!("scope {scope_block} trace: {err}")))
    };
    Ok((
        row(trace.times.clone())?,
        row(channel.iter().map(|&(_, v)| v).collect())?,
    ))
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
        || {
            format!(
                "cantilever rel_err {rel_err:.6} >= {}",
                cfg.deflection_tol_rel
            )
        },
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
    let cfg = CfdConfig::parse_toml_str(include_str!("../../cfd/broadsword.toml"))
        .map_err(|err| solver_err(FaultTarget::Cfd, err))?;
    let report = measure_cavity(32, if fault { 1.5 } else { 1.0 }, &cfg)
        .map_err(|err| solver_err(FaultTarget::Cfd, err))?;
    check_threshold(FaultTarget::Cfd, report.passes(&cfg), || report.to_string())?;
    Ok(BenchmarkResult {
        target: FaultTarget::Cfd,
        passed: true,
        duration_ms: t0.elapsed().as_secs_f64() * 1000.0,
        summary: report.to_string(),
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

    let (l_bar, area, e_bar_raw, alpha, dt_bar) =
        (2.0_f64, 0.01_f64, 200e9_f64, 12e-6_f64, 100.0_f64);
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
        || {
            format!(
                "free thermal elongation err {dl_err:.6e} > {}",
                cfg.thermal_tol
            )
        },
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

    let (l, w, t1, t2, e1, e2, a1, a2, dt) = (
        0.20_f64, 0.01_f64, 0.001_f64, 0.001_f64, 200e9_f64, 100e9_f64, 12e-6_f64, 24e-6_f64,
        80.0_f64,
    );
    let fem_tip = solve_bimetallic_strip(l, w, t1, t2, e1, e2, a1, a2, dt, 32, cfg.max_elems)
        .map_err(|err| solver_err(FaultTarget::Multiphysics, err))?;
    let analytic = timoshenko_bimetallic_tip_deflection(l, t1, t2, e1, e2, a1, a2, dt);
    let bimetal_rel_err = ((fem_tip.abs() - analytic.abs()) / analytic.abs()).abs();
    check_threshold(
        FaultTarget::Multiphysics,
        bimetal_rel_err.is_finite() && bimetal_rel_err <= cfg.bimetallic_tol_rel,
        || {
            format!(
                "bimetallic rel_err {bimetal_rel_err:.6} > {}",
                cfg.bimetallic_tol_rel
            )
        },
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
    let speeds = trace
        .scope_samples
        .first()
        .ok_or_else(|| StudioError::ValidationFailure {
            target: FaultTarget::BlockSim,
            detail: "missing scope trace".to_string(),
        })?;
    let max_speed = speeds.iter().map(|s| s.1).fold(0.0_f64, f64::max);
    let final_speed = speeds
        .last()
        .map(|s| s.1)
        .ok_or_else(|| StudioError::ValidationFailure {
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

    let label = FaultTarget::MatrixLang;
    let mut nb = NotebookDocument::parse(TUTORIAL).map_err(|err| solver_err(label, err))?;
    if fault {
        nb.edit("source", "mag_in = undefined_signal + 1.0")
            .map_err(|err| solver_err(label, err))?;
    }
    nb.run().map_err(|err| solver_err(label, err))?;
    if fault {
        return Err(StudioError::ValidationFailure {
            target: label,
            detail: "injected notebook error unexpectedly succeeded".to_string(),
        });
    }

    let mag_in = &nb
        .value("mag_in")
        .ok_or_else(|| StudioError::ValidationFailure {
            target: FaultTarget::MatrixLang,
            detail: "missing mag_in variable".to_string(),
        })?
        .data;
    let mag_out = &nb
        .value("mag_out")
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
        || {
            format!(
                "passband gain drift {pass_db:.3} dB exceeds +/-{}",
                cfg.passband_db_tol
            )
        },
    )?;
    check_threshold(
        FaultTarget::MatrixLang,
        stop_atten_db.is_finite() && stop_atten_db >= cfg.stopband_min_atten_db,
        || {
            format!(
                "stopband attenuation {stop_atten_db:.2} dB < {}",
                cfg.stopband_min_atten_db
            )
        },
    )?;

    let plot = nb
        .plot("filter")
        .ok_or_else(|| StudioError::ValidationFailure {
            target: label,
            detail: "missing filter plot".into(),
        })?;
    // The 50 Hz line reaches the top of the chart, the attenuated 220 Hz line does not.
    let peak = |x: usize| (10..30).any(|y| plot.rgba[(y * 400 + x) * 4 + 1] > 70);
    check_threshold(
        label,
        plot.svg.contains("<svg")
            && plot.svg.contains("<polyline")
            && (plot.width, plot.height) == (400, 180)
            && plot.rgba.len() == 400 * 180 * 4
            && peak(47)
            && !peak(173)
            && mag_out.len() == 513
            && (mag_out[512] - 0.0002657722710981093).abs() < cfg.solve_tol,
        || "unexpected filtered spectrum or plot pixels".to_string(),
    )?;

    Ok(BenchmarkResult {
        target: FaultTarget::MatrixLang,
        passed: true,
        duration_ms: t0.elapsed().as_secs_f64() * 1000.0,
        summary: format!(
            "pass50_db={pass_db:.3} stop220_atten_db={stop_atten_db:.2} svg_bytes={} rgba_bytes={}",
            plot.svg.len(),
            plot.rgba.len()
        ),
    })
}
