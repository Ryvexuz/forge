//! Block-diagram DAG, RK4 ODE solver, DC motor + PID controller, Scope, and guarded FSM.

use std::fmt;
use std::ops::ControlFlow;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SimError {
    BlockLimitExceeded,
    InvalidConnection,
    AlgebraicLoop,
    InvalidTimeStep,
    /// A graph node whose kind is not a `block.*` simulation kind.
    UnknownNodeKind {
        node: u64,
        type_name: String,
    },
    /// A block input port with no incoming signal.
    UnconnectedInput {
        node: u64,
        port: String,
    },
    /// A missing, mistyped, non-finite or physically invalid block parameter.
    InvalidParameter {
        node: u64,
        name: String,
    },
    /// A `block.from` tag with no matching `block.goto`.
    UnresolvedFeedbackTag(i64),
    /// Two `block.goto` nodes publish the same tag.
    DuplicateFeedbackTag(i64),
    /// Graph text or structure that cannot be compiled into a block diagram.
    InvalidGraph(String),
}

impl fmt::Display for SimError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BlockLimitExceeded => write!(f, "block count exceeds max_blocks"),
            Self::InvalidConnection => write!(f, "invalid signal block id"),
            Self::AlgebraicLoop => write!(f, "algebraic loop detected in direct feedthrough path"),
            Self::InvalidTimeStep => write!(f, "dt and duration must be positive finite"),
            Self::UnknownNodeKind { node, type_name } => {
                write!(f, "node {node} has unsupported block kind {type_name}")
            }
            Self::UnconnectedInput { node, port } => {
                write!(f, "node {node} input {port} is not connected")
            }
            Self::InvalidParameter { node, name } => {
                write!(f, "node {node} parameter {name} is invalid")
            }
            Self::UnresolvedFeedbackTag(tag) => write!(f, "no block.goto publishes tag {tag}"),
            Self::DuplicateFeedbackTag(tag) => {
                write!(f, "more than one block.goto publishes tag {tag}")
            }
            Self::InvalidGraph(why) => write!(f, "invalid block graph: {why}"),
        }
    }
}

impl std::error::Error for SimError {}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BlockKind {
    Constant(f64),
    Step {
        t_step: f64,
        low: f64,
        high: f64,
    },
    Gain {
        input: usize,
        k: f64,
    },
    SumDiff {
        pos: usize,
        neg: usize,
    },
    Saturation {
        input: usize,
        lo: f64,
        hi: f64,
    },
    /// Integrator: output is state `y`, state derivative is `input`. Breaks algebraic loops.
    Integrator {
        input: usize,
        init: f64,
    },
    /// First-order lag `tau * y' = input - y`: output is state `y` (starts at `init`). Breaks algebraic loops.
    FirstOrderLag {
        input: usize,
        tau: f64,
        init: f64,
    },
    /// 2nd-order / electromechanical DC motor: state = [omega, current]. Output = omega.
    DcMotor {
        voltage_in: usize,
        r: f64,
        l: f64,
        kt: f64,
        ke: f64,
        j: f64,
        b: f64,
    },
    /// PID controller: internal integral state + input-derivative state; Breaks direct loop cleanly if integral+deriv, or direct P+D uses algebraic input.
    Pid {
        err_in: usize,
        kp: f64,
        ki: f64,
        kd: f64,
        max_out: f64,
    },
    Scope {
        input: usize,
    },
}

pub struct BlockDiagram {
    max_blocks: usize,
    pub blocks: Vec<BlockKind>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SimTrace {
    pub times: Vec<f64>,
    pub scope_samples: Vec<Vec<(usize, f64)>>,
}

/// One streamed scope row: the time of `step` and one value per scope.
///
/// `values` is borrowed from the solver and only valid during the callback.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScopeRow<'a> {
    pub step: usize,
    pub t: f64,
    pub values: &'a [f64],
}

/// How a streamed run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamEnd {
    /// Every row from step 0 to `steps` was delivered (`rows == steps + 1`).
    Completed { rows: usize },
    /// The visitor broke at `step`; no further step was integrated.
    Stopped { step: usize, rows: usize },
}

impl BlockDiagram {
    #[must_use]
    pub fn new(max_blocks: usize) -> Self {
        Self {
            max_blocks,
            blocks: Vec::new(),
        }
    }

    pub fn add_block(&mut self, b: BlockKind) -> Result<usize, SimError> {
        if self.blocks.len() >= self.max_blocks {
            return Err(SimError::BlockLimitExceeded);
        }
        let id = self.blocks.len();
        self.blocks.push(b);
        Ok(id)
    }

    /// Topological evaluation order for direct-feedthrough signals (state blocks act as cycle breakers).
    fn topo_direct_order(&self) -> Result<Vec<usize>, SimError> {
        let n = self.blocks.len();
        let direct_deps = |b: BlockKind| -> Vec<usize> {
            match b {
                BlockKind::Constant(_)
                | BlockKind::Step { .. }
                | BlockKind::Integrator { .. }
                | BlockKind::FirstOrderLag { .. }
                | BlockKind::DcMotor { .. } => Vec::new(),
                BlockKind::Gain { input, .. }
                | BlockKind::Saturation { input, .. }
                | BlockKind::Scope { input } => vec![input],
                BlockKind::SumDiff { pos, neg } => vec![pos, neg],
                BlockKind::Pid { err_in, .. } => vec![err_in],
            }
        };

        for b in &self.blocks {
            let all_inputs = match *b {
                BlockKind::Constant(_) | BlockKind::Step { .. } => vec![],
                BlockKind::Gain { input, .. }
                | BlockKind::Saturation { input, .. }
                | BlockKind::Integrator { input, .. }
                | BlockKind::FirstOrderLag { input, .. }
                | BlockKind::Scope { input } => vec![input],
                BlockKind::SumDiff { pos, neg } => vec![pos, neg],
                BlockKind::DcMotor { voltage_in, .. } => vec![voltage_in],
                BlockKind::Pid { err_in, .. } => vec![err_in],
            };
            if all_inputs.iter().any(|&i| i >= n) {
                return Err(SimError::InvalidConnection);
            }
        }

        let mut vis = vec![0_u8; n];
        let mut order = Vec::with_capacity(n);
        fn dfs(
            u: usize,
            blocks: &[BlockKind],
            direct_deps: &dyn Fn(BlockKind) -> Vec<usize>,
            vis: &mut [u8],
            order: &mut Vec<usize>,
        ) -> Result<(), SimError> {
            match vis[u] {
                1 => return Err(SimError::AlgebraicLoop),
                2 => return Ok(()),
                _ => {}
            }
            vis[u] = 1;
            for d in direct_deps(blocks[u]) {
                dfs(d, blocks, direct_deps, vis, order)?;
            }
            vis[u] = 2;
            order.push(u);
            Ok(())
        }
        for i in 0..n {
            if vis[i] == 0 {
                dfs(i, &self.blocks, &direct_deps, &mut vis, &mut order)?;
            }
        }
        Ok(order)
    }

    /// Validate signal ids and reject direct-feedthrough cycles without simulating.
    pub fn check_algebraic_loops(&self) -> Result<(), SimError> {
        self.topo_direct_order().map(|_| ())
    }

    pub fn simulate_rk4(&self, dt: f64, steps: usize) -> Result<SimTrace, SimError> {
        let mut times = Vec::new();
        let mut scope_samples: Vec<Vec<(usize, f64)>> = Vec::new();
        self.stream_rk4_with(dt, steps, |row, scope_ids| {
            if row.step == 0 {
                // Validation has passed: size the trace once, as before.
                times.reserve_exact(steps + 1);
                scope_samples = vec![Vec::with_capacity(steps + 1); scope_ids.len()];
            }
            times.push(row.t);
            for ((samples, &bid), &v) in scope_samples.iter_mut().zip(scope_ids).zip(row.values) {
                samples.push((bid, v));
            }
            ControlFlow::Continue(())
        })?;
        Ok(SimTrace {
            times,
            scope_samples,
        })
    }

    /// Integrate like [`Self::simulate_rk4`] but hand each scope row to
    /// `visit` as soon as it exists instead of retaining a trace.
    ///
    /// `visit` sees step zero and then every completed step, with one value
    /// per scope block in ascending block index order (the
    /// [`SimTrace::scope_samples`] order). Returning [`ControlFlow::Break`]
    /// stops before another step is integrated. The solver's working storage
    /// depends only on the diagram size, never on `steps`.
    ///
    /// The times, values and errors are bitwise identical to
    /// [`Self::simulate_rk4`]; invalid `dt`/`steps` and algebraic loops are
    /// reported before the first callback.
    pub fn stream_rk4<F>(&self, dt: f64, steps: usize, mut visit: F) -> Result<StreamEnd, SimError>
    where
        F: FnMut(ScopeRow<'_>) -> ControlFlow<()>,
    {
        self.stream_rk4_with(dt, steps, |row, _| visit(row))
    }

    /// Shared RK4 loop; `visit` also receives the scope block ids.
    fn stream_rk4_with<F>(&self, dt: f64, steps: usize, mut visit: F) -> Result<StreamEnd, SimError>
    where
        F: FnMut(ScopeRow<'_>, &[usize]) -> ControlFlow<()>,
    {
        if !dt.is_finite() || dt <= 0.0 || steps == 0 {
            return Err(SimError::InvalidTimeStep);
        }
        let order = self.topo_direct_order()?;
        let n = self.blocks.len();

        // Continuous state vector: 2 slots per block [s0, s1]
        let mut states = vec![[0.0_f64; 2]; n];
        for (i, b) in self.blocks.iter().enumerate() {
            if let BlockKind::Integrator { init, .. } | BlockKind::FirstOrderLag { init, .. } = *b {
                states[i][0] = init;
            }
        }

        let mut scope_ids = Vec::new();
        for (i, b) in self.blocks.iter().enumerate() {
            if matches!(b, BlockKind::Scope { .. }) {
                scope_ids.push(i);
            }
        }

        // Fixed working storage, reused by every step.
        let mut out0 = vec![0.0_f64; n];
        let mut out = vec![0.0_f64; n];
        let mut k1 = vec![[0.0_f64; 2]; n];
        let mut k2 = vec![[0.0_f64; 2]; n];
        let mut k3 = vec![[0.0_f64; 2]; n];
        let mut k4 = vec![[0.0_f64; 2]; n];
        let mut stage = vec![[0.0_f64; 2]; n];
        let mut row = vec![0.0_f64; scope_ids.len()];
        let mut prev_err = vec![0.0_f64; n];

        let eval_outputs_and_derivs =
            |t: f64, st: &[[f64; 2]], prev_err: &[f64], out: &mut [f64], deriv: &mut [[f64; 2]]| {
                for &i in &order {
                    out[i] = match self.blocks[i] {
                        BlockKind::Constant(v) => v,
                        BlockKind::Step { t_step, low, high } => {
                            if t >= t_step {
                                high
                            } else {
                                low
                            }
                        }
                        BlockKind::Gain { input, k } => out[input] * k,
                        BlockKind::SumDiff { pos, neg } => out[pos] - out[neg],
                        BlockKind::Saturation { input, lo, hi } => out[input].clamp(lo, hi),
                        BlockKind::Integrator { .. } | BlockKind::FirstOrderLag { .. } => st[i][0],
                        BlockKind::DcMotor { .. } => st[i][0], // omega
                        BlockKind::Pid {
                            err_in,
                            kp,
                            ki,
                            kd,
                            max_out,
                        } => {
                            let e = out[err_in];
                            let d_term = kd * (e - prev_err[i]) / dt;
                            (kp * e + ki * st[i][0] + d_term).clamp(-max_out, max_out)
                        }
                        BlockKind::Scope { input } => out[input],
                    };
                }
                for i in 0..n {
                    deriv[i] = [0.0; 2];
                    match self.blocks[i] {
                        BlockKind::Integrator { input, .. } => {
                            deriv[i][0] = out[input];
                        }
                        BlockKind::FirstOrderLag { input, tau, .. } => {
                            deriv[i][0] = (out[input] - st[i][0]) / tau;
                        }
                        BlockKind::DcMotor {
                            voltage_in,
                            r,
                            l,
                            kt,
                            ke,
                            j,
                            b,
                        } => {
                            let v = out[voltage_in];
                            let omega = st[i][0];
                            let cur = st[i][1];
                            deriv[i][0] = (kt * cur - b * omega) / j;
                            deriv[i][1] = (v - r * cur - ke * omega) / l;
                        }
                        BlockKind::Pid {
                            err_in,
                            kp,
                            ki,
                            kd,
                            max_out,
                        } => {
                            let e = out[err_in];
                            let unsat = kp * e + ki * st[i][0] + kd * (e - prev_err[i]) / dt;
                            // Anti-windup clamping prevents integral windup when actuator voltage saturates
                            deriv[i][0] = if unsat.abs() >= max_out && e.signum() == unsat.signum()
                            {
                                0.0
                            } else {
                                e
                            };
                        }
                        _ => {}
                    }
                }
            };

        for step in 0..=steps {
            let t = step as f64 * dt;
            eval_outputs_and_derivs(t, &states, &prev_err, &mut out0, &mut k1);
            for (v, &bid) in row.iter_mut().zip(&scope_ids) {
                *v = out0[bid];
            }
            let flow = visit(
                ScopeRow {
                    step,
                    t,
                    values: &row,
                },
                &scope_ids,
            );
            if flow.is_break() {
                return Ok(StreamEnd::Stopped {
                    step,
                    rows: step + 1,
                });
            }
            if step == steps {
                break;
            }

            stage.copy_from_slice(&states);
            for (s, k) in stage.iter_mut().zip(&k1) {
                s[0] += 0.5 * dt * k[0];
                s[1] += 0.5 * dt * k[1];
            }
            eval_outputs_and_derivs(t + 0.5 * dt, &stage, &prev_err, &mut out, &mut k2);

            stage.copy_from_slice(&states);
            for (s, k) in stage.iter_mut().zip(&k2) {
                s[0] += 0.5 * dt * k[0];
                s[1] += 0.5 * dt * k[1];
            }
            eval_outputs_and_derivs(t + 0.5 * dt, &stage, &prev_err, &mut out, &mut k3);

            stage.copy_from_slice(&states);
            for (s, k) in stage.iter_mut().zip(&k3) {
                s[0] += dt * k[0];
                s[1] += dt * k[1];
            }
            eval_outputs_and_derivs(t + dt, &stage, &prev_err, &mut out, &mut k4);

            for (i, b) in self.blocks.iter().enumerate() {
                if let BlockKind::Pid { err_in, .. } = *b {
                    prev_err[i] = out0[err_in];
                }
                states[i][0] +=
                    (dt / 6.0) * (k1[i][0] + 2.0 * k2[i][0] + 2.0 * k3[i][0] + k4[i][0]);
                states[i][1] +=
                    (dt / 6.0) * (k1[i][1] + 2.0 * k2[i][1] + 2.0 * k3[i][1] + k4[i][1]);
            }
        }

        Ok(StreamEnd::Completed { rows: steps + 1 })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MotorMode {
    Idle,
    RampUp,
    Cruise,
    Fault,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MotorSupervisor {
    pub mode: MotorMode,
}

impl MotorSupervisor {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            mode: MotorMode::Idle,
        }
    }

    pub fn step(
        &mut self,
        enable: bool,
        omega: f64,
        target: f64,
        fault_overcurrent: bool,
    ) -> MotorMode {
        if fault_overcurrent {
            self.mode = MotorMode::Fault;
            return self.mode;
        }
        self.mode = match self.mode {
            MotorMode::Idle => {
                if enable {
                    MotorMode::RampUp
                } else {
                    MotorMode::Idle
                }
            }
            MotorMode::RampUp => {
                if !enable {
                    MotorMode::Idle
                } else if (omega - target).abs() <= 0.02 * target.abs().max(1.0) {
                    MotorMode::Cruise
                } else {
                    MotorMode::RampUp
                }
            }
            MotorMode::Cruise => {
                if !enable {
                    MotorMode::Idle
                } else if (omega - target).abs() > 0.05 * target.abs().max(1.0) {
                    MotorMode::RampUp
                } else {
                    MotorMode::Cruise
                }
            }
            MotorMode::Fault => MotorMode::Fault,
        };
        self.mode
    }
}

impl Default for MotorSupervisor {
    fn default() -> Self {
        Self::new()
    }
}
