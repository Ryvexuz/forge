//! The solver interface: one physics substep on a node-beam state, behind a trait so the
//! integrator can be swapped. `SymplecticEuler` is today's integrator, moved here unchanged
//! in maths and order of operations (docs/PHYSICS.md, "Integrator").

use crate::vec3::Vec3;
use crate::Beam;
use foundation::jobs::ThreadPool;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Default minimum beam count before [`BeamExecMode::Auto`] dispatches across worker threads.
/// Below this threshold, thread-pool wake/barrier overhead exceeds serial Euler step cost.
pub const COLOR_PARALLEL_THRESHOLD: usize = 2048;

/// Execution layout and parallelization strategy for [`SymplecticEuler`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum BeamExecMode {
    /// Original AoS serial loop (100% bit-identical to frozen Stage 6/7 baselines).
    #[default]
    Serial,
    /// Single-threaded Structure-of-Arrays layout with bounds-check elimination.
    SoA,
    /// Single-threaded Reverse Cuthill-McKee (RCM) node/beam permutation + SoA layout.
    RcmSoA,
    /// Graph-colored + RCM SoA two-phase lock-free parallel compute & nodal gather via `ThreadPool`.
    ParallelColored,
    /// `Serial` below [`COLOR_PARALLEL_THRESHOLD`] beams; `ParallelColored` at or above threshold.
    Auto,
}

/// The state a solver advances: node positions and velocities (mutable), and the beams and
/// per-node masses it reads, plus the gravitational acceleration. Beams carry their own
/// stiffness and damping.
pub struct State<'a> {
    pub pos: &'a mut [Vec3],
    pub vel: &'a mut [Vec3],
    pub beams: &'a [Beam],
    /// Mass of each node (kg), one per node.
    pub mass: &'a [f64],
    /// Gravitational acceleration, m/s^2, pointing down (-y).
    pub gravity: f64,
}

/// Advances a state by one physics substep of length `h` seconds. A solver may keep its own
/// working data between calls but must not need anything else from the caller.
pub trait Solver {
    fn step(&mut self, state: State<'_>, h: f64);

    /// Like `step`, with an extra force (N) on every node on top of gravity and the beams
    /// (`extra[i]` acts on node i; the wheels' suspension reactions and a tilted gravity's
    /// horizontal part come in this way, docs/PHYSICS.md "Wheels, suspension and tyres").
    /// The default is operator splitting: each node's velocity first gets `extra * h / m`, then
    /// `step` runs, so any solver takes the forces; `SymplecticEuler` instead adds them into its
    /// own force sum. `extra` must have one entry per node.
    fn step_with_forces(&mut self, state: State<'_>, extra: &[Vec3], h: f64) {
        assert_eq!(extra.len(), state.pos.len(), "one extra force per node");
        for i in 0..state.vel.len() {
            state.vel[i] += extra[i] * (h / state.mass[i]);
        }
        self.step(state, h);
    }

    /// True if this solver simulates a body's solids and tets (docs/PHYSICS.md "Solids"). A
    /// solver that does not is refused a body with tets by `Sim`, because the tets would be
    /// dropped. The default is false: a node-beam solver knows nothing of tets.
    fn handles_solids(&self) -> bool {
        false
    }

    /// True if this solver integrates the beams explicitly, so `Sim` holds the step below the
    /// explicit beam limit (`step_error_with` with the beams). Only an implicit beam solver
    /// (`solver_implicit::ImplicitEuler`) returns false: then the beams leave the bound, and the
    /// wheels, suspension and tyres, which the vehicle code integrates explicitly, stay in it.
    /// The default is true, the strict side: a solver that does not say otherwise is held to
    /// the explicit limit.
    fn explicit_beams(&self) -> bool {
        true
    }

    /// The first error this solver found in its own working data (for the m5 solver: an
    /// inverted or collapsed tet, or an exceeded stiffness bound), or None. `Sim::check` returns
    /// it, so the run ends like it does on a beam strain. The default is None: a solver that
    /// keeps no working data has nothing to report.
    fn check(&self) -> Option<String> {
        None
    }

    /// Copy per-beam yield, break and the original rest length. The default ignores them.
    /// `Sim` calls this once when the body is built. Beam order matches `beams`.
    fn bind_materials(
        &mut self,
        _beams: &[Beam],
        _yield_strain: &[Option<f64>],
        _break_strain: &[Option<f64>],
        _rest0: &[f64],
    ) {
    }

    /// Planes for this substep (ground first, then the body's). The default ignores them:
    /// `Sim` runs `collide::apply` after the step.
    fn prepare(&mut self, _planes: &[crate::Plane]) {}

    /// True when the solver moved nodes out of the planes itself. `Sim` then skips
    /// `collide::apply`, so the legacy restitution and velocity-drag rule stay on the
    /// default solver only.
    fn handles_contact(&self) -> bool {
        false
    }

    /// True when the solver already updated beam rest lengths for plasticity. `Sim` then
    /// skips `apply_yield`, which would otherwise flow the same beams a second time.
    fn handles_plasticity(&self) -> bool {
        false
    }

    /// True when `Sim::apply_unload` can move rest lengths and the solver will keep those
    /// lengths. A solver that owns the rest lengths itself returns false, and `Sim` refuses
    /// a body that sets `unload_return` rather than applying the shift and then losing it.
    fn handles_unload(&self) -> bool {
        true
    }

    /// Rest length of each beam passed to the last `step`, or None if the solver did not
    /// change them. `Sim` copies these onto its beams after the break pass, so a break is
    /// judged against the rest length from before this step's plastic flow.
    fn rest_updates(&self) -> Option<&[f64]> {
        None
    }

    /// One more contact pass after the vehicle code moves mount nodes. The default does nothing.
    fn finish_contacts(&mut self, _pos: &mut [Vec3], _vel: &mut [Vec3], _mass: &[f64], _h: f64) {}
}

/// Semi-implicit (symplectic) Euler. Contact with the ground and the walls is not here:
/// `Sim` applies `collide::apply` after every solver step.
///
/// A non-finite node, force or update stops the substep before anything is written: the
/// first such error is kept (`check` returns it, so `Sim::check` ends the run with it) and no
/// later substep applies anything. Build it with `SymplecticEuler::default()`.
///
/// The happy path is the old arithmetic plus one fused finiteness test per node, on the new
/// position (a non-finite contribution makes the force sum non-finite, which makes the new
/// velocity and position non-finite; so does a non-finite input node). The new values go to
/// working buffers and are copied over `pos` and `vel` only if every node passed. Only on a
/// failure does `diagnose` run, recomputing the forces contribution by contribution to name the
/// node and the source.
#[derive(Clone, Debug, Default)]
struct CachedAccel {
    n_nodes: usize,
    n_beams: usize,
    topo_hash: u64,
    mode_key: u8,
    has_rcm: bool,
    /// `perm_to_orig[new_node] = old_node` (identity when `!has_rcm`).
    perm_to_orig: Vec<usize>,
    /// `orig_to_perm[old_node] = new_node`.
    orig_to_perm: Vec<usize>,
    /// Node SoA buffers (indexed in `0..n_nodes` working order).
    px: Vec<f64>,
    py: Vec<f64>,
    pz: Vec<f64>,
    vx: Vec<f64>,
    vy: Vec<f64>,
    vz: Vec<f64>,
    fx: Vec<f64>,
    fy: Vec<f64>,
    fz: Vec<f64>,
    inv_m: Vec<f64>,
    nvx: Vec<f64>,
    nvy: Vec<f64>,
    nvz: Vec<f64>,
    npx: Vec<f64>,
    npy: Vec<f64>,
    npz: Vec<f64>,
    /// Beam SoA buffers (reordered by RCM and/or greedy graph color).
    bm_a: Vec<u32>,
    bm_b: Vec<u32>,
    bm_rest: Vec<f64>,
    bm_k: Vec<f64>,
    bm_c: Vec<f64>,
    bm_orig: Vec<u32>,
    /// Greedy graph color count & per-beam force buffers for lock-free parallel compute.
    num_colors: usize,
    bfx: Vec<f64>,
    bfy: Vec<f64>,
    bfz: Vec<f64>,
    /// Nodal incident CSR into reordered beams (`(beam_idx << 1) | sign_bit`, sign_bit=1 => subtract).
    node_head: Vec<usize>,
    node_inc: Vec<u32>,
}

#[derive(Clone)]
pub struct SymplecticEuler {
    /// Substeps taken so far, counting the one in progress.
    substep: u64,
    /// The first error found, if any.
    error: Option<String>,
    /// Selected execution strategy.
    mode: BeamExecMode,
    /// Optional worker count override (`None` -> available parallelism clamped to 2..=16).
    threads: Option<usize>,
    /// Lazy persistent worker pool (zero threads allocated on serial runs).
    pool: Option<Arc<ThreadPool>>,
    /// Working buffers, kept between substeps so the step allocates nothing once warm.
    force: Vec<Vec3>,
    new_vel: Vec<Vec3>,
    new_pos: Vec<Vec3>,
    /// Cached SoA / RCM / graph-coloring acceleration buffers.
    accel: CachedAccel,
}

impl Default for SymplecticEuler {
    fn default() -> Self {
        Self {
            substep: 0,
            error: None,
            mode: BeamExecMode::Serial,
            threads: None,
            pool: None,
            force: Vec::new(),
            new_vel: Vec::new(),
            new_pos: Vec::new(),
            accel: CachedAccel::default(),
        }
    }
}

impl std::fmt::Debug for SymplecticEuler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SymplecticEuler")
            .field("substep", &self.substep)
            .field("error", &self.error)
            .field("mode", &self.mode)
            .field("threads", &self.threads)
            .field("num_colors", &self.accel.num_colors)
            .finish()
    }
}

fn finite(v: Vec3) -> bool {
    v.x.is_finite() && v.y.is_finite() && v.z.is_finite()
}

/// The unchanged inputs of one failed substep, for `SymplecticEuler::diagnose`.
struct Frame<'a> {
    pos: &'a [Vec3],
    vel: &'a [Vec3],
    beams: &'a [Beam],
    mass: &'a [f64],
    gravity: f64,
    extra: Option<&'a [Vec3]>,
    h: f64,
}

/// Branch-light finiteness of a vector (no short circuit).
#[inline(always)]
fn finite_fused(v: Vec3) -> bool {
    v.x.is_finite() & v.y.is_finite() & v.z.is_finite()
}

impl SymplecticEuler {
    pub fn with_mode(mode: BeamExecMode) -> Self {
        Self {
            mode,
            ..Self::default()
        }
    }

    pub fn with_mode_and_threads(mode: BeamExecMode, threads: usize) -> Self {
        Self {
            mode,
            threads: Some(threads.max(1)),
            ..Self::default()
        }
    }

    pub fn exec_mode(&self) -> BeamExecMode {
        self.mode
    }

    pub fn color_count(&self) -> usize {
        self.accel.num_colors
    }

    fn effective_mode(&self, n_beams: usize) -> BeamExecMode {
        match self.mode {
            BeamExecMode::Auto => {
                if n_beams >= COLOR_PARALLEL_THRESHOLD {
                    BeamExecMode::ParallelColored
                } else {
                    BeamExecMode::Serial
                }
            }
            other => other,
        }
    }

    fn fail(&mut self, msg: String) {
        if self.error.is_none() {
            self.error = Some(msg);
        }
    }

    fn ensure_pool(&mut self) -> Arc<ThreadPool> {
        if let Some(pool) = &self.pool {
            return pool.clone();
        }
        let workers = self.threads.unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(4)
                .clamp(2, 16)
        });
        let pool = Arc::new(ThreadPool::new(workers));
        self.pool = Some(pool.clone());
        pool
    }

    fn prepare_accel(&mut self, beams: &[Beam], n_nodes: usize, mode: BeamExecMode) -> Result<(), String> {
        let mode_key = match mode {
            BeamExecMode::SoA => 1,
            BeamExecMode::RcmSoA => 2,
            BeamExecMode::ParallelColored => 3,
            BeamExecMode::Serial | BeamExecMode::Auto => 0,
        };
        let mut h = 0xcbf29ce484222325u64;
        for bm in beams {
            if bm.a >= n_nodes || bm.b >= n_nodes {
                return Err(format!(
                    "beam endpoint out of range ({}, {} for {n_nodes} nodes)",
                    bm.a, bm.b
                ));
            }
            h ^= (bm.a as u64).wrapping_mul(0x9e3779b97f4a7c15) ^ (bm.b as u64);
            h = h.wrapping_mul(0x100000001b3);
        }

        if self.accel.n_nodes == n_nodes
            && self.accel.n_beams == beams.len()
            && self.accel.topo_hash == h
            && self.accel.mode_key == mode_key
        {
            // Keep rest lengths and stiffness synced if yield/plasticity modified `beams`.
            let n_b = self.accel.bm_orig.len();
            for k in 0..n_b {
                let orig = self.accel.bm_orig[k] as usize;
                let bm = &beams[orig];
                self.accel.bm_rest[k] = bm.rest;
                self.accel.bm_k[k] = bm.stiffness;
                self.accel.bm_c[k] = bm.damping;
            }
            return Ok(());
        }

        let has_rcm = matches!(mode, BeamExecMode::RcmSoA | BeamExecMode::ParallelColored);
        let (perm_to_orig, orig_to_perm) = if has_rcm && n_nodes > 0 && !beams.is_empty() {
            rcm_permutation(n_nodes, beams)
        } else {
            ((0..n_nodes).collect(), (0..n_nodes).collect())
        };

        // Order beams by `(min(pa, pb), max(pa, pb), orig_idx)` for cache locality.
        let mut beam_order: Vec<usize> = (0..beams.len()).collect();
        if has_rcm {
            beam_order.sort_by_key(|&i| {
                let a = orig_to_perm[beams[i].a];
                let b = orig_to_perm[beams[i].b];
                (a.min(b), a.max(b), i)
            });
        }

        // Greedy graph coloring (vertex-disjoint beam groups) on working node indices.
        let (num_colors, final_order) = if matches!(mode, BeamExecMode::ParallelColored) && !beams.is_empty() {
            let (colors, nc) = greedy_edge_coloring(n_nodes, beams, &beam_order, &orig_to_perm);
            let mut by_color: Vec<(usize, usize)> = beam_order
                .iter()
                .enumerate()
                .map(|(pos_idx, &orig_idx)| (colors[pos_idx], orig_idx))
                .collect();
            by_color.sort_by_key(|&(col, orig)| {
                let a = orig_to_perm[beams[orig].a];
                let b = orig_to_perm[beams[orig].b];
                (col, a.min(b), a.max(b), orig)
            });
            (nc, by_color.into_iter().map(|(_, o)| o).collect::<Vec<_>>())
        } else {
            (1, beam_order)
        };

        let n_b = final_order.len();
        let mut bm_a = Vec::with_capacity(n_b);
        let mut bm_b = Vec::with_capacity(n_b);
        let mut bm_rest = Vec::with_capacity(n_b);
        let mut bm_k = Vec::with_capacity(n_b);
        let mut bm_c = Vec::with_capacity(n_b);
        let mut bm_orig = Vec::with_capacity(n_b);

        for orig in final_order {
            let bm = &beams[orig];
            bm_a.push(orig_to_perm[bm.a] as u32);
            bm_b.push(orig_to_perm[bm.b] as u32);
            bm_rest.push(bm.rest);
            bm_k.push(bm.stiffness);
            bm_c.push(bm.damping);
            bm_orig.push(orig as u32);
        }

        // Build nodal incident CSR for deterministic parallel gather (`ParallelColored`).
        let mut deg = vec![0usize; n_nodes];
        for i in 0..n_b {
            deg[bm_a[i] as usize] += 1;
            deg[bm_b[i] as usize] += 1;
        }
        let mut node_head = Vec::with_capacity(n_nodes + 1);
        let mut sum = 0usize;
        node_head.push(0);
        for d in &deg {
            sum += *d;
            node_head.push(sum);
        }
        let mut cursor = node_head[..n_nodes].to_vec();
        let mut node_inc = vec![0u32; sum];
        for i in 0..n_b {
            let a = bm_a[i] as usize;
            let b = bm_b[i] as usize;
            node_inc[cursor[a]] = (i as u32) << 1;
            cursor[a] += 1;
            node_inc[cursor[b]] = ((i as u32) << 1) | 1;
            cursor[b] += 1;
        }

        let acc = &mut self.accel;
        acc.n_nodes = n_nodes;
        acc.n_beams = beams.len();
        acc.topo_hash = h;
        acc.mode_key = mode_key;
        acc.has_rcm = has_rcm;
        acc.perm_to_orig = perm_to_orig;
        acc.orig_to_perm = orig_to_perm;
        acc.px.resize(n_nodes, 0.0);
        acc.py.resize(n_nodes, 0.0);
        acc.pz.resize(n_nodes, 0.0);
        acc.vx.resize(n_nodes, 0.0);
        acc.vy.resize(n_nodes, 0.0);
        acc.vz.resize(n_nodes, 0.0);
        acc.fx.resize(n_nodes, 0.0);
        acc.fy.resize(n_nodes, 0.0);
        acc.fz.resize(n_nodes, 0.0);
        acc.inv_m.resize(n_nodes, 0.0);
        acc.nvx.resize(n_nodes, 0.0);
        acc.nvy.resize(n_nodes, 0.0);
        acc.nvz.resize(n_nodes, 0.0);
        acc.npx.resize(n_nodes, 0.0);
        acc.npy.resize(n_nodes, 0.0);
        acc.npz.resize(n_nodes, 0.0);
        acc.bm_a = bm_a;
        acc.bm_b = bm_b;
        acc.bm_rest = bm_rest;
        acc.bm_k = bm_k;
        acc.bm_c = bm_c;
        acc.bm_orig = bm_orig;
        acc.num_colors = num_colors;
        acc.bfx.resize(n_b, 0.0);
        acc.bfy.resize(n_b, 0.0);
        acc.bfz.resize(n_b, 0.0);
        acc.node_head = node_head;
        acc.node_inc = node_inc;
        Ok(())
    }

    fn step_inner(&mut self, s: State<'_>, extra: Option<&[Vec3]>, h: f64) {
        let State {
            pos,
            vel,
            beams,
            mass,
            gravity,
        } = s;
        self.substep += 1;
        if self.error.is_some() {
            return;
        }
        if !h.is_finite() || h <= 0.0 {
            self.fail(format!("substep {} has invalid step h = {h}", self.substep));
            return;
        }
        if !gravity.is_finite() {
            self.fail(format!(
                "substep {} has non-finite gravity = {gravity}",
                self.substep
            ));
            return;
        }
        if mass.len() != pos.len() || vel.len() != pos.len() {
            self.fail(format!(
                "state length mismatch at substep {} (pos={}, vel={}, mass={})",
                self.substep,
                pos.len(),
                vel.len(),
                mass.len()
            ));
            return;
        }
        if let Some(i) = mass.iter().position(|&m| !(m.is_finite() && m > 0.0)) {
            self.fail(format!(
                "mass of node {i} = {} is not finite and > 0 at substep {}",
                mass[i], self.substep
            ));
            return;
        }
        if let Some(e) = extra
            && e.len() != pos.len() {
                self.fail(format!(
                    "extra force length mismatch at substep {} (pos={}, extra={})",
                    self.substep,
                    pos.len(),
                    e.len()
                ));
                return;
            }

        let eff = self.effective_mode(beams.len());
        if eff != BeamExecMode::Serial {
            if let Err(msg) = self.prepare_accel(beams, pos.len(), eff) {
                self.fail(format!("{msg} at substep {}", self.substep));
                return;
            }
            let ok = match eff {
                BeamExecMode::ParallelColored => self.step_parallel_colored(pos, vel, mass, gravity, extra, h),
                BeamExecMode::SoA | BeamExecMode::RcmSoA => self.step_soa(pos, vel, mass, gravity, extra, h),
                BeamExecMode::Serial | BeamExecMode::Auto => unreachable!(),
            };
            if !ok {
                self.diagnose(Frame {
                    pos,
                    vel,
                    beams,
                    mass,
                    gravity,
                    extra,
                    h,
                });
            }
            return;
        }

        let mut force = std::mem::take(&mut self.force);
        force.clear();
        force.extend(mass.iter().map(|&m| Vec3::new(0.0, -gravity * m, 0.0)));
        for bm in beams {
            let d = pos[bm.b] - pos[bm.a];
            let len = d.length();
            if len < 1e-12 {
                continue;
            }
            let dir = d * (1.0 / len);
            let rel_v = (vel[bm.b] - vel[bm.a]).dot(dir);
            let mag = bm.stiffness * (len - bm.rest) + bm.damping * rel_v;
            let f = dir * mag;
            force[bm.a] += f;
            force[bm.b] += -f;
        }
        if let Some(extra) = extra {
            for (f, e) in force.iter_mut().zip(extra) {
                *f += *e;
            }
        }
        let (mut nv, mut np) = (
            std::mem::take(&mut self.new_vel),
            std::mem::take(&mut self.new_pos),
        );
        nv.resize(pos.len(), Vec3::ZERO);
        np.resize(pos.len(), Vec3::ZERO);
        let mut ok = true;
        for i in 0..pos.len() {
            // semi-implicit Euler: velocity first, then position with the new velocity
            let v = vel[i] + force[i] * (h / mass[i]);
            let p = pos[i] + v * h;
            // One test on the new position covers the rest: a non-finite input node, force sum
            // or new velocity makes it non-finite too (h is finite and > 0, checked by `Config`).
            ok &= finite_fused(p);
            nv[i] = v;
            np[i] = p;
        }
        if ok {
            vel.copy_from_slice(&nv);
            pos.copy_from_slice(&np);
        } else {
            self.diagnose(Frame {
                pos,
                vel,
                beams,
                mass,
                gravity,
                extra,
                h,
            });
        }
        self.force = force;
        self.new_vel = nv;
        self.new_pos = np;
    }

    fn step_soa(
        &mut self,
        pos: &mut [Vec3],
        vel: &mut [Vec3],
        mass: &[f64],
        gravity: f64,
        extra: Option<&[Vec3]>,
        h: f64,
    ) -> bool {
        let acc = &mut self.accel;
        let nn = acc.n_nodes;
        let nb = acc.bm_a.len();
        assert!(
            acc.px.len() == nn
                && acc.py.len() == nn
                && acc.pz.len() == nn
                && acc.vx.len() == nn
                && acc.vy.len() == nn
                && acc.vz.len() == nn
                && acc.fx.len() == nn
                && acc.fy.len() == nn
                && acc.fz.len() == nn
                && acc.inv_m.len() == nn
                && acc.nvx.len() == nn
                && acc.nvy.len() == nn
                && acc.nvz.len() == nn
                && acc.npx.len() == nn
                && acc.npy.len() == nn
                && acc.npz.len() == nn
                && acc.perm_to_orig.len() == nn
        );
        if acc.has_rcm {
            for i in 0..nn {
                let o = acc.perm_to_orig[i];
                let p = pos[o];
                let v = vel[o];
                let m = mass[o];
                acc.px[i] = p.x;
                acc.py[i] = p.y;
                acc.pz[i] = p.z;
                acc.vx[i] = v.x;
                acc.vy[i] = v.y;
                acc.vz[i] = v.z;
                acc.fx[i] = 0.0;
                acc.fy[i] = -gravity * m;
                acc.fz[i] = 0.0;
                acc.inv_m[i] = h / m;
            }
            if let Some(ex) = extra {
                for i in 0..nn {
                    let e = ex[acc.perm_to_orig[i]];
                    acc.fx[i] += e.x;
                    acc.fy[i] += e.y;
                    acc.fz[i] += e.z;
                }
            }
        } else {
            for i in 0..nn {
                let p = pos[i];
                let v = vel[i];
                let m = mass[i];
                acc.px[i] = p.x;
                acc.py[i] = p.y;
                acc.pz[i] = p.z;
                acc.vx[i] = v.x;
                acc.vy[i] = v.y;
                acc.vz[i] = v.z;
                acc.fx[i] = 0.0;
                acc.fy[i] = -gravity * m;
                acc.fz[i] = 0.0;
                acc.inv_m[i] = h / m;
            }
            if let Some(ex) = extra {
                for i in 0..nn {
                    let e = ex[i];
                    acc.fx[i] += e.x;
                    acc.fy[i] += e.y;
                    acc.fz[i] += e.z;
                }
            }
        }

        let px = &acc.px[..nn];
        let py = &acc.py[..nn];
        let pz = &acc.pz[..nn];
        let vx = &acc.vx[..nn];
        let vy = &acc.vy[..nn];
        let vz = &acc.vz[..nn];
        let fx = &mut acc.fx[..nn];
        let fy = &mut acc.fy[..nn];
        let fz = &mut acc.fz[..nn];
        for e in 0..nb {
            let a = acc.bm_a[e] as usize;
            let b = acc.bm_b[e] as usize;
            // Pre-validated at `prepare_accel`.
            let dx = px[b] - px[a];
            let dy = py[b] - py[a];
            let dz = pz[b] - pz[a];
            let len = (dx * dx + dy * dy + dz * dz).sqrt();
            if len < 1e-12 {
                continue;
            }
            let inv_l = 1.0 / len;
            let dir_x = dx * inv_l;
            let dir_y = dy * inv_l;
            let dir_z = dz * inv_l;
            let rel_v = (vx[b] - vx[a]) * dir_x + (vy[b] - vy[a]) * dir_y + (vz[b] - vz[a]) * dir_z;
            let mag = acc.bm_k[e] * (len - acc.bm_rest[e]) + acc.bm_c[e] * rel_v;
            let fbx = dir_x * mag;
            let fby = dir_y * mag;
            let fbz = dir_z * mag;
            fx[a] += fbx;
            fy[a] += fby;
            fz[a] += fbz;
            fx[b] -= fbx;
            fy[b] -= fby;
            fz[b] -= fbz;
        }

        let mut ok = true;
        for i in 0..nn {
            let hm = acc.inv_m[i];
            let nvx = vx[i] + fx[i] * hm;
            let nvy = vy[i] + fy[i] * hm;
            let nvz = vz[i] + fz[i] * hm;
            let npx = px[i] + nvx * h;
            let npy = py[i] + nvy * h;
            let npz = pz[i] + nvz * h;
            ok &= npx.is_finite() & npy.is_finite() & npz.is_finite();
            acc.nvx[i] = nvx;
            acc.nvy[i] = nvy;
            acc.nvz[i] = nvz;
            acc.npx[i] = npx;
            acc.npy[i] = npy;
            acc.npz[i] = npz;
        }
        if ok {
            if acc.has_rcm {
                for i in 0..nn {
                    let o = acc.perm_to_orig[i];
                    vel[o] = Vec3::new(acc.nvx[i], acc.nvy[i], acc.nvz[i]);
                    pos[o] = Vec3::new(acc.npx[i], acc.npy[i], acc.npz[i]);
                }
            } else {
                for i in 0..nn {
                    vel[i] = Vec3::new(acc.nvx[i], acc.nvy[i], acc.nvz[i]);
                    pos[i] = Vec3::new(acc.npx[i], acc.npy[i], acc.npz[i]);
                }
            }
        }
        ok
    }

    fn step_parallel_colored(
        &mut self,
        pos: &mut [Vec3],
        vel: &mut [Vec3],
        mass: &[f64],
        gravity: f64,
        extra: Option<&[Vec3]>,
        h: f64,
    ) -> bool {
        let pool = self.ensure_pool();
        let workers = pool.worker_count();
        let acc = &mut self.accel;
        let nn = acc.n_nodes;
        let nb = acc.bm_a.len();
        assert!(
            acc.px.len() == nn
                && acc.py.len() == nn
                && acc.pz.len() == nn
                && acc.vx.len() == nn
                && acc.vy.len() == nn
                && acc.vz.len() == nn
                && acc.fx.len() == nn
                && acc.fy.len() == nn
                && acc.fz.len() == nn
                && acc.inv_m.len() == nn
                && acc.nvx.len() == nn
                && acc.nvy.len() == nn
                && acc.nvz.len() == nn
                && acc.npx.len() == nn
                && acc.npy.len() == nn
                && acc.npz.len() == nn
                && acc.perm_to_orig.len() == nn
        );
        for i in 0..nn {
            let o = acc.perm_to_orig[i];
            let p = pos[o];
            let v = vel[o];
            let m = mass[o];
            acc.px[i] = p.x;
            acc.py[i] = p.y;
            acc.pz[i] = p.z;
            acc.vx[i] = v.x;
            acc.vy[i] = v.y;
            acc.vz[i] = v.z;
            acc.fx[i] = 0.0;
            acc.fy[i] = -gravity * m;
            acc.fz[i] = 0.0;
            acc.inv_m[i] = h / m;
        }
        if let Some(ex) = extra {
            for i in 0..nn {
                let e = ex[acc.perm_to_orig[i]];
                acc.fx[i] += e.x;
                acc.fy[i] += e.y;
                acc.fz[i] += e.z;
            }
        }

        // Phase 1: Parallel lock-free beam force compute into disjoint beam slices.
        if nb > 0 {
            let px = &acc.px[..nn];
            let py = &acc.py[..nn];
            let pz = &acc.pz[..nn];
            let vx = &acc.vx[..nn];
            let vy = &acc.vy[..nn];
            let vz = &acc.vz[..nn];
            let bm_a = &acc.bm_a[..nb];
            let bm_b = &acc.bm_b[..nb];
            let bm_rest = &acc.bm_rest[..nb];
            let bm_k = &acc.bm_k[..nb];
            let bm_c = &acc.bm_c[..nb];

            type BeamForceChunk<'a> = Mutex<(usize, &'a mut [f64], &'a mut [f64], &'a mut [f64])>;
            let b_chunk = (nb.div_ceil(workers * 2)).max(128);
            let b_tasks: Vec<BeamForceChunk<'_>> = acc.bfx[..nb]
                .chunks_mut(b_chunk)
                .zip(acc.bfy[..nb].chunks_mut(b_chunk))
                .zip(acc.bfz[..nb].chunks_mut(b_chunk))
                .enumerate()
                .map(|(cid, ((sx, sy), sz))| Mutex::new((cid * b_chunk, sx, sy, sz)))
                .collect();
            let _ = pool.parallel_for(b_tasks.len(), |tid| {
                let mut guard = b_tasks[tid].lock().unwrap();
                let (start, sx, sy, sz) = &mut *guard;
                let s = *start;
                for local in 0..sx.len() {
                    let e = s + local;
                    let a = bm_a[e] as usize;
                    let b = bm_b[e] as usize;
                    let dx = px[b] - px[a];
                    let dy = py[b] - py[a];
                    let dz = pz[b] - pz[a];
                    let len = (dx * dx + dy * dy + dz * dz).sqrt();
                    if len < 1e-12 {
                        sx[local] = 0.0;
                        sy[local] = 0.0;
                        sz[local] = 0.0;
                        continue;
                    }
                    let inv_l = 1.0 / len;
                    let dir_x = dx * inv_l;
                    let dir_y = dy * inv_l;
                    let dir_z = dz * inv_l;
                    let rel_v = (vx[b] - vx[a]) * dir_x
                        + (vy[b] - vy[a]) * dir_y
                        + (vz[b] - vz[a]) * dir_z;
                    let mag = bm_k[e] * (len - bm_rest[e]) + bm_c[e] * rel_v;
                    sx[local] = dir_x * mag;
                    sy[local] = dir_y * mag;
                    sz[local] = dir_z * mag;
                }
            });
        }

        // Phase 2: Parallel nodal CSR gather & symplectic Euler integration into disjoint node slices.
        let all_ok = AtomicBool::new(true);
        if nn > 0 {
            let px = &acc.px[..nn];
            let py = &acc.py[..nn];
            let pz = &acc.pz[..nn];
            let vx = &acc.vx[..nn];
            let vy = &acc.vy[..nn];
            let vz = &acc.vz[..nn];
            let fx0 = &acc.fx[..nn];
            let fy0 = &acc.fy[..nn];
            let fz0 = &acc.fz[..nn];
            let inv_m = &acc.inv_m[..nn];
            let bfx = &acc.bfx[..nb];
            let bfy = &acc.bfy[..nb];
            let bfz = &acc.bfz[..nb];
            let node_head = &acc.node_head[..=nn];
            let node_inc = &acc.node_inc;

            type NodeGatherChunk<'a> = Mutex<(
                usize,
                &'a mut [f64],
                &'a mut [f64],
                &'a mut [f64],
                &'a mut [f64],
                &'a mut [f64],
                &'a mut [f64],
            )>;
            let n_chunk = (nn.div_ceil(workers * 2)).max(64);
            let n_tasks: Vec<NodeGatherChunk<'_>> =
                acc.nvx[..nn]
                    .chunks_mut(n_chunk)
                    .zip(acc.nvy[..nn].chunks_mut(n_chunk))
                    .zip(acc.nvz[..nn].chunks_mut(n_chunk))
                    .zip(acc.npx[..nn].chunks_mut(n_chunk))
                    .zip(acc.npy[..nn].chunks_mut(n_chunk))
                    .zip(acc.npz[..nn].chunks_mut(n_chunk))
                    .enumerate()
                    .map(|(cid, (((((svx, svy), svz), spx), spy), spz))| {
                        Mutex::new((cid * n_chunk, svx, svy, svz, spx, spy, spz))
                    })
                    .collect();

            let _ = pool.parallel_for(n_tasks.len(), |tid| {
                let mut guard = n_tasks[tid].lock().unwrap();
                let (start, svx, svy, svz, spx, spy, spz) = &mut *guard;
                let s = *start;
                let mut local_ok = true;
                for local in 0..svx.len() {
                    let i = s + local;
                    let mut sum_x = fx0[i];
                    let mut sum_y = fy0[i];
                    let mut sum_z = fz0[i];
                    let begin = node_head[i];
                    let end = node_head[i + 1];
                    for &enc in &node_inc[begin..end] {
                        let e = (enc >> 1) as usize;
                        if (enc & 1) == 0 {
                            sum_x += bfx[e];
                            sum_y += bfy[e];
                            sum_z += bfz[e];
                        } else {
                            sum_x -= bfx[e];
                            sum_y -= bfy[e];
                            sum_z -= bfz[e];
                        }
                    }
                    let hm = inv_m[i];
                    let nvx = vx[i] + sum_x * hm;
                    let nvy = vy[i] + sum_y * hm;
                    let nvz = vz[i] + sum_z * hm;
                    let npx = px[i] + nvx * h;
                    let npy = py[i] + nvy * h;
                    let npz = pz[i] + nvz * h;
                    local_ok &= npx.is_finite() & npy.is_finite() & npz.is_finite();
                    svx[local] = nvx;
                    svy[local] = nvy;
                    svz[local] = nvz;
                    spx[local] = npx;
                    spy[local] = npy;
                    spz[local] = npz;
                }
                if !local_ok {
                    all_ok.store(false, Ordering::Relaxed);
                }
            });
        }

        let ok = all_ok.load(Ordering::Relaxed);
        if ok {
            for i in 0..nn {
                let o = acc.perm_to_orig[i];
                vel[o] = Vec3::new(acc.nvx[i], acc.nvy[i], acc.nvz[i]);
                pos[o] = Vec3::new(acc.npx[i], acc.npy[i], acc.npz[i]);
            }
        }
        ok
    }

    /// Cold path: the substep failed, nothing was written. Recomputes from the unchanged state,
    /// checking each contribution, and records the first error with its node and source.
    fn diagnose(&mut self, fr: Frame<'_>) {
        let Frame {
            pos,
            vel,
            beams,
            mass,
            gravity,
            extra,
            h,
        } = fr;
        let n = self.substep;
        if !h.is_finite() || h <= 0.0 {
            self.fail(format!("substep {n} has invalid step h = {h}"));
            return;
        }
        if !gravity.is_finite() {
            self.fail(format!("substep {n} has non-finite gravity = {gravity}"));
            return;
        }
        if let Some(i) = mass.iter().position(|&m| !(m.is_finite() && m > 0.0)) {
            self.fail(format!(
                "mass of node {i} = {} is not finite and > 0 at substep {n}",
                mass[i]
            ));
            return;
        }
        if let Some(i) = (0..pos.len()).find(|&i| !(finite(pos[i]) && finite(vel[i]))) {
            self.fail(format!("node {i} is not finite at substep {n}"));
            return;
        }
        let mut force: Vec<Vec3> = mass
            .iter()
            .map(|&m| Vec3::new(0.0, -gravity * m, 0.0))
            .collect();
        if let Some(i) = force.iter().position(|&f| !finite(f)) {
            self.fail(format!(
                "force on node {i} is not finite at substep {n} (from gravity)"
            ));
            return;
        }
        for bm in beams {
            let d = pos[bm.b] - pos[bm.a];
            let len = d.length();
            if len < 1e-12 {
                continue;
            }
            let dir = d * (1.0 / len);
            let rel_v = (vel[bm.b] - vel[bm.a]).dot(dir);
            let mag = bm.stiffness * (len - bm.rest) + bm.damping * rel_v;
            let f = dir * mag;
            let (fa, fb) = (force[bm.a] + f, force[bm.b] + -f);
            if !(finite(f) && finite(fa) && finite(fb)) {
                let at = if finite(f) && finite(fa) { bm.b } else { bm.a };
                self.fail(format!(
                    "force on node {at} is not finite at substep {n} (from beams)"
                ));
                return;
            }
            force[bm.a] = fa;
            force[bm.b] = fb;
        }
        if let Some(extra) = extra {
            for (i, (f, e)) in force.iter_mut().zip(extra).enumerate() {
                let sum = *f + *e;
                if !finite(sum) {
                    self.fail(format!(
                        "force on node {i} is not finite at substep {n} (from extra forces)"
                    ));
                    return;
                }
                *f = sum;
            }
        }
        let i = (0..pos.len())
            .find(|&i| {
                let nv = vel[i] + force[i] * (h / mass[i]);
                !(finite(nv) && finite(pos[i] + nv * h))
            })
            .unwrap_or(0);
        self.fail(format!("update of node {i} is not finite at substep {n}"));
    }
}

fn rcm_permutation(n_nodes: usize, beams: &[Beam]) -> (Vec<usize>, Vec<usize>) {
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n_nodes];
    for bm in beams {
        if bm.a != bm.b {
            adj[bm.a].push(bm.b);
            adj[bm.b].push(bm.a);
        }
    }
    for nbrs in &mut adj {
        nbrs.sort_unstable();
        nbrs.dedup();
    }
    let mut visited = vec![false; n_nodes];
    let mut order = Vec::with_capacity(n_nodes);
    let mut q = VecDeque::new();
    let mut nodes_by_deg: Vec<usize> = (0..n_nodes).collect();
    nodes_by_deg.sort_by_key(|&i| (adj[i].len(), i));

    for &start in &nodes_by_deg {
        if visited[start] {
            continue;
        }
        visited[start] = true;
        q.push_back(start);
        let comp_start = order.len();
        while let Some(u) = q.pop_front() {
            order.push(u);
            let mut nbrs = adj[u].clone();
            nbrs.sort_by_key(|&v| (adj[v].len(), v));
            for v in nbrs {
                if !visited[v] {
                    visited[v] = true;
                    q.push_back(v);
                }
            }
        }
        order[comp_start..].reverse();
    }

    let mut orig_to_perm = vec![0usize; n_nodes];
    for (new_idx, &old_idx) in order.iter().enumerate() {
        orig_to_perm[old_idx] = new_idx;
    }
    (order, orig_to_perm)
}

fn greedy_edge_coloring(
    n_nodes: usize,
    beams: &[Beam],
    beam_order: &[usize],
    orig_to_perm: &[usize],
) -> (Vec<usize>, usize) {
    let mut node_used_colors: Vec<u64> = vec![0u64; n_nodes];
    let mut overflow_colors: Vec<Vec<usize>> = Vec::new();
    let mut colors = Vec::with_capacity(beam_order.len());
    let mut max_color = 0usize;

    for &orig_idx in beam_order {
        let a = orig_to_perm[beams[orig_idx].a];
        let b = orig_to_perm[beams[orig_idx].b];
        let mask = node_used_colors[a] | node_used_colors[b];
        let c = if mask != u64::MAX {
            (!mask).trailing_zeros() as usize
        } else {
            if overflow_colors.is_empty() {
                overflow_colors.resize_with(n_nodes, Vec::new);
            }
            let mut candidate = 64usize;
            while overflow_colors[a].contains(&candidate)
                || overflow_colors[b].contains(&candidate)
            {
                candidate += 1;
            }
            overflow_colors[a].push(candidate);
            overflow_colors[b].push(candidate);
            candidate
        };
        if c < 64 {
            let bit = 1u64 << c;
            node_used_colors[a] |= bit;
            node_used_colors[b] |= bit;
        }
        max_color = max_color.max(c + 1);
        colors.push(c);
    }
    (colors, max_color)
}

impl Solver for SymplecticEuler {
    fn step(&mut self, s: State<'_>, h: f64) {
        self.step_inner(s, None, h);
    }

    fn step_with_forces(&mut self, s: State<'_>, extra: &[Vec3], h: f64) {
        assert_eq!(extra.len(), s.pos.len(), "one extra force per node");
        self.step_inner(s, Some(extra), h);
    }

    fn check(&self) -> Option<String> {
        self.error.clone()
    }
}

/// The largest beam stiffness, the largest beam damping and the lightest node mass of a
/// state: the (k, c, m) that the step-limit checks use. With no beams, k and c are 0.
pub fn step_limit_params(beams: &[Beam], mass: &[f64]) -> (f64, f64, f64) {
    let k = beams.iter().map(|b| b.stiffness).fold(0.0, f64::max);
    let c = beams.iter().map(|b| b.damping).fold(0.0, f64::max);
    let m = mass.iter().cloned().fold(f64::INFINITY, f64::min);
    (k, c, m)
}

/// Gershgorin bound on the highest angular frequency (rad/s) of a state, ignoring damping:
/// omega_max^2 <= 2 * max over nodes of (sum of the stiffnesses of the beams at that node)
/// / lightest mass. Valid for any body, unlike `STIFFEST_MODE_EIGENVALUE`, which is true
/// for the cube only.
pub fn gershgorin_omega_max(n_nodes: usize, beams: &[Beam], mass: &[f64]) -> f64 {
    let mut per_node = vec![0.0_f64; n_nodes];
    for b in beams {
        per_node[b.a] += b.stiffness;
        per_node[b.b] += b.stiffness;
    }
    let ksum = per_node.iter().cloned().fold(0.0, f64::max);
    let m = mass.iter().cloned().fold(f64::INFINITY, f64::min);
    (2.0 * ksum / m).sqrt()
}

/// Largest step (s) for which symplectic Euler is stable for this state, ignoring damping:
/// 2 / `gershgorin_omega_max` (the step must keep omega_max * h below 2).
pub fn gershgorin_step_limit(n_nodes: usize, beams: &[Beam], mass: &[f64]) -> f64 {
    2.0 / gershgorin_omega_max(n_nodes, beams, mass)
}

/// Error text if step `h` is not safe for a body of any shape, else None. The cube's
/// `STIFFEST_MODE_EIGENVALUE` = 8 does not hold for another body, so both the spring rate and
/// the damping rate of the stiffest mode are replaced by their Gershgorin bounds:
///     w2 = 2 * (largest sum of beam stiffnesses at one node) / (lightest mass)
///     g  = 2 * (largest sum of beam dampings at one node)    / (lightest mass)
/// and the step must meet the cube's coupled condition with them, h^2 w2 + 2 h g < 4 (see
/// `stable_step_limit_with_cause`). The spring part is a proven bound for any body. Pairing it
/// with the damping bound is conservative but not proven when beams of different materials
/// make the damping matrix not proportional to the stiffness matrix; for a body of one
/// material it is the cube's argument with 8 replaced by the larger bound.
pub fn body_step_error(h: f64, beams: &[Beam], mass: &[f64]) -> Option<String> {
    step_error_with(h, beams, mass, &[], &[])
}

/// One spring-damper of the step-limit check that is not a beam: its force is k (or c) times
/// the weighted sum of the coordinates of its ends, `ends` = (degree of freedom, weight).
/// A spring to the fixed ground has one end; a suspension pulls a wheel against the centroid of
/// n mount nodes (weight 1/n each, and -1 on the wheel).
#[derive(Clone, Debug, PartialEq)]
pub struct LimitElement {
    pub ends: Vec<(usize, f64)>,
    /// Stiffness (N/m).
    pub k: f64,
    /// Damping (N s/m).
    pub c: f64,
}

/// `body_step_error` for a body with extra degrees of freedom and elements (the wheels of
/// docs/PHYSICS.md "Wheels, suspension and tyres"). Degrees of freedom 0..mass.len() are the
/// nodes; mass.len() + j has mass `extra_mass[j]`. An element with stiffness matrix
/// k w w^T has Gershgorin row sum k |w_i| sum_j |w_j| at degree of freedom i, which is what a
/// beam contributes with k_at = k |w_i| sum_j |w_j| / 2 (for a beam, w = (1, -1): k). So each
/// element adds k |w_i| sum|w| / 2 to k_at[i] (and the same with c to c_at[i]), the lightest
/// mass is taken over nodes and extra masses, and the condition is the same
/// h^2 w2 + 2 h g < 4. With no extras the numbers are exactly those of `body_step_error`.
pub fn step_error_with(
    h: f64,
    beams: &[Beam],
    mass: &[f64],
    extra_mass: &[f64],
    elements: &[LimitElement],
) -> Option<String> {
    if !h.is_finite() || h <= 0.0 {
        return Some(format!("physics step h = {h} must be finite and > 0"));
    }
    let n = mass.len() + extra_mass.len();
    let mut k_at = vec![0.0_f64; n];
    let mut c_at = vec![0.0_f64; n];
    for b in beams {
        if !b.stiffness.is_finite() || b.stiffness < 0.0 || !b.damping.is_finite() || b.damping < 0.0
        {
            return Some(format!(
                "beam ({}, {}) has invalid stiffness/damping ({}, {})",
                b.a, b.b, b.stiffness, b.damping
            ));
        }
        k_at[b.a] += b.stiffness;
        k_at[b.b] += b.stiffness;
        c_at[b.a] += b.damping;
        c_at[b.b] += b.damping;
    }
    for e in elements {
        if !e.k.is_finite() || e.k < 0.0 || !e.c.is_finite() || e.c < 0.0 {
            return Some("element has non-finite or negative stiffness/damping".to_string());
        }
        let wsum: f64 = e.ends.iter().map(|(_, w)| w.abs()).sum();
        for &(i, w) in &e.ends {
            k_at[i] += e.k * w.abs() * wsum / 2.0;
            c_at[i] += e.c * w.abs() * wsum / 2.0;
        }
    }
    let mut m = f64::INFINITY;
    for (i, &mi) in mass.iter().chain(extra_mass).enumerate() {
        if !mi.is_finite() || mi <= 0.0 {
            return Some(format!(
                "node {i} has non-finite or non-positive mass ({mi})"
            ));
        }
        m = m.min(mi);
    }
    if n > 0 && !m.is_finite() {
        return Some("non-finite minimum node mass".to_string());
    }
    let mut k_max = 0.0_f64;
    for &k in &k_at {
        if !k.is_finite() || k < 0.0 {
            return Some("non-finite or negative nodal stiffness bound".to_string());
        }
        k_max = k_max.max(k);
    }
    let mut c_max = 0.0_f64;
    for &c in &c_at {
        if !c.is_finite() || c < 0.0 {
            return Some("non-finite or negative nodal damping bound".to_string());
        }
        c_max = c_max.max(c);
    }
    let w2 = 2.0 * k_max / m;
    let g = 2.0 * c_max / m;
    if h * h * w2 + 2.0 * h * g < 4.0 {
        return None;
    }
    // The positive root of h^2 w2 + 2 h g = 4, written without cancellation (as in
    // `stable_step_limit_with_cause`); with w2 = 0 the limit is 2/g.
    let limit = 4.0 / (g + (g * g + 4.0 * w2).sqrt());
    Some(format!(
        "physics step h = dt/substeps = {h:.6} s reaches the body's stability limit {limit:.6} s (h^2*w2 + 2*h*g < 4 with the Gershgorin bounds w2 = {w2}, g = {g}); raise --substeps or lower --dt"
    ))
}
