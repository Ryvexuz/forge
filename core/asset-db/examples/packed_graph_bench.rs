//! LL-inspired packed dependency graph prototype & benchmark vs `BTreeMap`/`BTreeSet`.
//!
//! Compares the baseline `BTreeMap<u32, BTreeSet<u32>>` dependency graph (the structure inside
//! `asset_db::AssetDb`) against an LL-inspired **Dense Slot-Index CSR + O(1)-Reset Epoch
//! `visit_mark` + Immutable Base + Sparse Delta Overlay**:
//! - Base DAG sits in immutable flat CSR arrays (`Arc<PackedCsrBase>`), shared across branches.
//! - Each counterfactual branch holds only a sparse per-node edge delta overlay (`FnvHashMap`)
//!   with O(1) fork cost instead of cloning O(N) `BTreeSet` heap allocations.
//! - Reachability (`reaches`) and dependent queries (`transitive_dependents`) reuse an `EpochMark`
//!   buffer whose reset between calls is a single `epoch += 1` integer increment (`O(1)`).
//! - Dynamic cycle injection (`CycleDetected`) performs check-before-commit plus rollback logging
//!   so failed edits leave branch state atomically unchanged.
//!
//! Run in release mode for realistic measurements:
//!   cargo run -p asset-db --example packed_graph_bench --release --offline --locked

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::Arc;
use std::time::Instant;

// ---------------------------------------------------------------------------
// Zero-dependency deterministic PRNG & fast FNV-1a hasher
// ---------------------------------------------------------------------------

struct Rng64(u64);

impl Rng64 {
    fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn gen_range(&mut self, upper: u32) -> u32 {
        (self.next_u64() % u64::from(upper)) as u32
    }
}

#[derive(Default)]
struct FnvHasher(u64);

impl Hasher for FnvHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        let mut h = if self.0 == 0 {
            0xcbf29ce484222325
        } else {
            self.0
        };
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x100000001b3);
        }
        self.0 = h;
    }

    fn write_u32(&mut self, i: u32) {
        let mut h = if self.0 == 0 {
            0xcbf29ce484222325
        } else {
            self.0
        };
        h ^= u64::from(i);
        h = h.wrapping_mul(0x100000001b3);
        self.0 = h;
    }
}

type FastMap<K, V> = HashMap<K, V, BuildHasherDefault<FnvHasher>>;

// ---------------------------------------------------------------------------
// Process RSS sampling (Windows K32GetProcessMemoryInfo / Unix fallback)
// ---------------------------------------------------------------------------

#[cfg(target_os = "windows")]
fn current_rss_mb() -> f64 {
    #[repr(C)]
    #[allow(non_snake_case)]
    struct ProcessMemoryCounters {
        cb: u32,
        PageFaultCount: u32,
        PeakWorkingSetSize: usize,
        WorkingSetSize: usize,
        QuotaPeakPagedPoolUsage: usize,
        QuotaPagedPoolUsage: usize,
        QuotaPeakNonPagedPoolUsage: usize,
        QuotaNonPagedPoolUsage: usize,
        PagefileUsage: usize,
        PeakPagefileUsage: usize,
    }

    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
        fn K32GetProcessMemoryInfo(
            process: isize,
            ppsmem_counters: *mut ProcessMemoryCounters,
            cb: u32,
        ) -> i32;
    }

    let mut pmc = std::mem::MaybeUninit::<ProcessMemoryCounters>::zeroed();
    unsafe {
        let ptr = pmc.as_mut_ptr();
        (*ptr).cb = std::mem::size_of::<ProcessMemoryCounters>() as u32;
        if K32GetProcessMemoryInfo(GetCurrentProcess(), ptr, (*ptr).cb) != 0 {
            let counters = pmc.assume_init();
            return counters.WorkingSetSize as f64 / (1024.0 * 1024.0);
        }
    }
    0.0
}

#[cfg(not(target_os = "windows"))]
fn current_rss_mb() -> f64 {
    0.0
}

// ---------------------------------------------------------------------------
// Baseline Oracle Graph (`BTreeMap<u32, BTreeSet<u32>>`, matching AssetDb)
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct BTreeGraph {
    n: u32,
    deps: BTreeMap<u32, BTreeSet<u32>>,
    rev_deps: BTreeMap<u32, BTreeSet<u32>>,
}

impl BTreeGraph {
    fn from_dag_edges(n: u32, edges: &[(u32, u32)]) -> Self {
        let mut deps: BTreeMap<u32, BTreeSet<u32>> = BTreeMap::new();
        let mut rev_deps: BTreeMap<u32, BTreeSet<u32>> = BTreeMap::new();
        for &(dep, target) in edges {
            deps.entry(dep).or_default().insert(target);
            rev_deps.entry(target).or_default().insert(dep);
        }
        Self { n, deps, rev_deps }
    }

    fn reaches(&self, start: u32, target: u32) -> bool {
        let mut visited = BTreeSet::new();
        let mut stack = vec![start];
        while let Some(cur) = stack.pop() {
            if cur == target {
                return true;
            }
            if !visited.insert(cur) {
                continue;
            }
            if let Some(nexts) = self.deps.get(&cur) {
                for &n in nexts {
                    if !visited.contains(&n) {
                        stack.push(n);
                    }
                }
            }
        }
        false
    }

    fn add_dependency(&mut self, dependent: u32, depends_on: u32) -> Result<(), ()> {
        if dependent >= self.n || depends_on >= self.n {
            return Err(());
        }
        if dependent == depends_on || self.reaches(depends_on, dependent) {
            return Err(());
        }
        if self
            .deps
            .get(&dependent)
            .is_some_and(|s| s.contains(&depends_on))
        {
            return Ok(());
        }
        self.deps.entry(dependent).or_default().insert(depends_on);
        self.rev_deps.entry(depends_on).or_default().insert(dependent);
        Ok(())
    }

    fn remove_dependency(&mut self, dependent: u32, depends_on: u32) -> bool {
        let mut removed = false;
        if let Some(set) = self.deps.get_mut(&dependent) {
            if set.remove(&depends_on) {
                removed = true;
            }
            if set.is_empty() {
                self.deps.remove(&dependent);
            }
        }
        if let Some(set) = self.rev_deps.get_mut(&depends_on) {
            set.remove(&dependent);
            if set.is_empty() {
                self.rev_deps.remove(&depends_on);
            }
        }
        removed
    }

    fn transitive_dependents(&self, root: u32) -> Vec<u32> {
        let mut out = BTreeSet::new();
        let mut stack = vec![root];
        let mut visited = BTreeSet::new();
        visited.insert(root);
        while let Some(cur) = stack.pop() {
            if let Some(nexts) = self.rev_deps.get(&cur) {
                for &d in nexts {
                    if visited.insert(d) {
                        out.insert(d);
                        stack.push(d);
                    }
                }
            }
        }
        out.into_iter().collect()
    }

    fn bulk_dirty_count(&self, roots: &[u32]) -> usize {
        let mut visited = BTreeSet::new();
        let mut stack = Vec::with_capacity(roots.len());
        for &r in roots {
            if visited.insert(r) {
                stack.push(r);
            }
        }
        while let Some(cur) = stack.pop() {
            if let Some(nexts) = self.rev_deps.get(&cur) {
                for &d in nexts {
                    if visited.insert(d) {
                        stack.push(d);
                    }
                }
            }
        }
        visited.len()
    }
}

// ---------------------------------------------------------------------------
// LL-inspired Packed CSR Base + Epoch Visit Mark + Sparse Delta Overlay
// ---------------------------------------------------------------------------

struct PackedCsrBase {
    n: u32,
    fwd_offsets: Vec<u32>,
    fwd_edges: Vec<u32>,
    rev_offsets: Vec<u32>,
    rev_edges: Vec<u32>,
}

impl PackedCsrBase {
    fn from_dag_edges(n: u32, edges: &[(u32, u32)]) -> Arc<Self> {
        let nu = n as usize;
        let mut fwd_deg = vec![0_u32; nu];
        let mut rev_deg = vec![0_u32; nu];
        for &(dep, target) in edges {
            fwd_deg[dep as usize] += 1;
            rev_deg[target as usize] += 1;
        }

        let mut fwd_offsets = Vec::with_capacity(nu + 1);
        let mut rev_offsets = Vec::with_capacity(nu + 1);
        let mut acc_f = 0_u32;
        let mut acc_r = 0_u32;
        fwd_offsets.push(0);
        rev_offsets.push(0);
        for i in 0..nu {
            acc_f += fwd_deg[i];
            acc_r += rev_deg[i];
            fwd_offsets.push(acc_f);
            rev_offsets.push(acc_r);
        }

        let mut fwd_cursor = fwd_offsets[..nu].to_vec();
        let mut rev_cursor = rev_offsets[..nu].to_vec();
        let mut fwd_edges = vec![0_u32; acc_f as usize];
        let mut rev_edges = vec![0_u32; acc_r as usize];
        for &(dep, target) in edges {
            let fi = fwd_cursor[dep as usize] as usize;
            fwd_edges[fi] = target;
            fwd_cursor[dep as usize] += 1;

            let ri = rev_cursor[target as usize] as usize;
            rev_edges[ri] = dep;
            rev_cursor[target as usize] += 1;
        }

        for u in 0..nu {
            let fs = fwd_offsets[u] as usize;
            let fe = fwd_offsets[u + 1] as usize;
            if fe - fs > 1 {
                fwd_edges[fs..fe].sort_unstable();
            }
            let rs = rev_offsets[u] as usize;
            let re = rev_offsets[u + 1] as usize;
            if re - rs > 1 {
                rev_edges[rs..re].sort_unstable();
            }
        }

        Arc::new(Self {
            n,
            fwd_offsets,
            fwd_edges,
            rev_offsets,
            rev_edges,
        })
    }

    #[inline]
    fn fwd_base(&self, u: u32) -> &[u32] {
        let i = u as usize;
        &self.fwd_edges[self.fwd_offsets[i] as usize..self.fwd_offsets[i + 1] as usize]
    }

    #[inline]
    fn rev_base(&self, u: u32) -> &[u32] {
        let i = u as usize;
        &self.rev_edges[self.rev_offsets[i] as usize..self.rev_offsets[i + 1] as usize]
    }
}

#[derive(Clone, Default, PartialEq, Eq)]
struct EdgeDelta {
    added: Vec<u32>,
    removed: Vec<u32>,
}

impl EdgeDelta {
    fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty()
    }
}

struct EpochMark {
    epoch: u32,
    marks: Vec<u32>,
    stack: Vec<u32>,
}

impl EpochMark {
    fn new(n: u32) -> Self {
        Self {
            epoch: 0,
            marks: vec![0; n as usize],
            stack: Vec::with_capacity(256),
        }
    }

    #[inline]
    fn reset(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.marks.fill(0);
            self.epoch = 1;
        }
        self.stack.clear();
    }

    #[inline]
    fn mark_if_unseen(&mut self, u: u32) -> bool {
        let slot = &mut self.marks[u as usize];
        if *slot == self.epoch {
            false
        } else {
            *slot = self.epoch;
            true
        }
    }
}

#[derive(Clone)]
struct PackedOverlayBranch {
    base: Arc<PackedCsrBase>,
    fwd_delta: FastMap<u32, EdgeDelta>,
    rev_delta: FastMap<u32, EdgeDelta>,
}

impl PackedOverlayBranch {
    fn fork(base: &Arc<PackedCsrBase>) -> Self {
        Self {
            base: Arc::clone(base),
            fwd_delta: FastMap::default(),
            rev_delta: FastMap::default(),
        }
    }

    #[inline]
    fn has_base_edge(base_slice: &[u32], v: u32) -> bool {
        base_slice.binary_search(&v).is_ok()
    }

    fn has_fwd_edge(&self, u: u32, v: u32) -> bool {
        let in_base = Self::has_base_edge(self.base.fwd_base(u), v);
        match self.fwd_delta.get(&u) {
            None => in_base,
            Some(d) => {
                if in_base {
                    !d.removed.contains(&v)
                } else {
                    d.added.contains(&v)
                }
            }
        }
    }

    #[inline]
    fn visit_neighbors<F>(base_slice: &[u32], delta: Option<&EdgeDelta>, mut f: F)
    where
        F: FnMut(u32),
    {
        match delta {
            None => {
                for &v in base_slice {
                    f(v);
                }
            }
            Some(d) => {
                if d.removed.is_empty() {
                    for &v in base_slice {
                        f(v);
                    }
                } else {
                    for &v in base_slice {
                        if !d.removed.contains(&v) {
                            f(v);
                        }
                    }
                }
                for &v in &d.added {
                    f(v);
                }
            }
        }
    }

    fn reaches(&self, start: u32, target: u32, scratch: &mut EpochMark) -> bool {
        scratch.reset();
        scratch.mark_if_unseen(start);
        scratch.stack.push(start);
        while let Some(cur) = scratch.stack.pop() {
            if cur == target {
                return true;
            }
            let base_slice = self.base.fwd_base(cur);
            let delta = self.fwd_delta.get(&cur);
            let mut found = false;
            Self::visit_neighbors(base_slice, delta, |n| {
                if n == target {
                    found = true;
                } else if scratch.mark_if_unseen(n) {
                    scratch.stack.push(n);
                }
            });
            if found {
                return true;
            }
        }
        false
    }

    fn insert_pair(
        base_slice: &[u32],
        delta_map: &mut FastMap<u32, EdgeDelta>,
        u: u32,
        v: u32,
    ) {
        let in_base = Self::has_base_edge(base_slice, v);
        let d = delta_map.entry(u).or_default();
        if in_base {
            d.removed.retain(|&x| x != v);
        } else if !d.added.contains(&v) {
            d.added.push(v);
        }
        if d.is_empty() {
            delta_map.remove(&u);
        }
    }

    fn remove_pair(
        base_slice: &[u32],
        delta_map: &mut FastMap<u32, EdgeDelta>,
        u: u32,
        v: u32,
    ) -> bool {
        let in_base = Self::has_base_edge(base_slice, v);
        if in_base {
            let d = delta_map.entry(u).or_default();
            if d.removed.contains(&v) {
                false
            } else {
                d.removed.push(v);
                true
            }
        } else if let Some(d) = delta_map.get_mut(&u) {
            let before = d.added.len();
            d.added.retain(|&x| x != v);
            let removed = d.added.len() < before;
            if d.is_empty() {
                delta_map.remove(&u);
            }
            removed
        } else {
            false
        }
    }

    /// Atomic cycle-checked `add_dependency(dependent, depends_on)`.
    fn add_dependency(
        &mut self,
        dependent: u32,
        depends_on: u32,
        scratch: &mut EpochMark,
    ) -> Result<(), ()> {
        if dependent >= self.base.n || depends_on >= self.base.n {
            return Err(());
        }
        if dependent == depends_on || self.reaches(depends_on, dependent, scratch) {
            return Err(());
        }
        if self.has_fwd_edge(dependent, depends_on) {
            return Ok(());
        }
        Self::insert_pair(
            self.base.fwd_base(dependent),
            &mut self.fwd_delta,
            dependent,
            depends_on,
        );
        Self::insert_pair(
            self.base.rev_base(depends_on),
            &mut self.rev_delta,
            depends_on,
            dependent,
        );
        Ok(())
    }

    fn remove_dependency(&mut self, dependent: u32, depends_on: u32) -> bool {
        let r = Self::remove_pair(
            self.base.fwd_base(dependent),
            &mut self.fwd_delta,
            dependent,
            depends_on,
        );
        if r {
            Self::remove_pair(
                self.base.rev_base(depends_on),
                &mut self.rev_delta,
                depends_on,
                dependent,
            );
        }
        r
    }

    /// Applies an atomic batch of additions; if any edge introduces a cycle, rolls back
    /// all prior additions in the batch so the branch state is completely unchanged.
    fn add_dependency_batch_atomic(
        &mut self,
        batch: &[(u32, u32)],
        scratch: &mut EpochMark,
    ) -> Result<(), ()> {
        let mut undo: Vec<(u32, u32)> = Vec::new();
        for &(dep, target) in batch {
            let already = self.has_fwd_edge(dep, target);
            match self.add_dependency(dep, target, scratch) {
                Ok(()) => {
                    if !already {
                        undo.push((dep, target));
                    }
                }
                Err(()) => {
                    for (u, v) in undo.into_iter().rev() {
                        self.remove_dependency(u, v);
                    }
                    return Err(());
                }
            }
        }
        Ok(())
    }

    fn transitive_dependents(&self, root: u32, scratch: &mut EpochMark) -> Vec<u32> {
        let mut out = Vec::new();
        scratch.reset();
        scratch.mark_if_unseen(root);
        scratch.stack.push(root);
        while let Some(cur) = scratch.stack.pop() {
            let base_slice = self.base.rev_base(cur);
            let delta = self.rev_delta.get(&cur);
            Self::visit_neighbors(base_slice, delta, |d| {
                if scratch.mark_if_unseen(d) {
                    out.push(d);
                    scratch.stack.push(d);
                }
            });
        }
        out.sort_unstable();
        out
    }

    fn bulk_dirty_count(&self, roots: &[u32], scratch: &mut EpochMark) -> usize {
        scratch.reset();
        let mut count = 0_usize;
        for &r in roots {
            if scratch.mark_if_unseen(r) {
                scratch.stack.push(r);
                count += 1;
            }
        }
        while let Some(cur) = scratch.stack.pop() {
            let base_slice = self.base.rev_base(cur);
            let delta = self.rev_delta.get(&cur);
            Self::visit_neighbors(base_slice, delta, |d| {
                if scratch.mark_if_unseen(d) {
                    scratch.stack.push(d);
                    count += 1;
                }
            });
        }
        count
    }

    fn overlay_entry_count(&self) -> usize {
        self.fwd_delta.len() + self.rev_delta.len()
    }
}

// ---------------------------------------------------------------------------
// Synthetic layered DAG generator (topologically ordered: dep > target)
// ---------------------------------------------------------------------------

const DAG_LAYERS: u32 = 10;

fn node_layer(u: u32) -> u32 {
    u % DAG_LAYERS
}

fn generate_dag(n: u32, avg_fanout: u32, seed: u64) -> Vec<(u32, u32)> {
    let mut rng = Rng64::new(seed);
    let mut edges = Vec::with_capacity((n as usize) * (avg_fanout as usize));
    let bucket = (n / DAG_LAYERS).max(1);
    for dep in 0..n {
        let ld = node_layer(dep);
        if ld == 0 {
            continue;
        }
        let fanout = 1 + rng.gen_range(avg_fanout * 2);
        for _ in 0..fanout {
            // Point to a strictly lower layer within a localized module neighborhood.
            let lt = rng.gen_range(ld);
            let dep_blk = dep / DAG_LAYERS;
            let local = rng.gen_range(8).min(dep_blk);
            let blk = if rng.gen_range(8) == 0 {
                rng.gen_range(bucket)
            } else {
                dep_blk - local
            };
            let target = blk * DAG_LAYERS + lt;
            if target < n && target != dep {
                edges.push((dep, target));
            }
        }
    }
    edges.sort_unstable();
    edges.dedup();
    edges
}

#[derive(Clone, Copy)]
enum BranchOp {
    Add { dep: u32, target: u32 },
    Remove { dep: u32, target: u32 },
    CycleProbe { dep: u32, target: u32 },
}

fn generate_branch_workload(
    n: u32,
    edges: &[(u32, u32)],
    edit_count: usize,
    seed: u64,
) -> (Vec<BranchOp>, Vec<u32>) {
    let mut rng = Rng64::new(seed);
    let mut ops = Vec::with_capacity(edit_count);
    let cycle_attempts = (edit_count / 10).max(4);
    let normal_edits = edit_count.saturating_sub(cycle_attempts);
    let bucket = (n / DAG_LAYERS).max(1);

    for i in 0..normal_edits {
        if i % 4 == 0 && !edges.is_empty() {
            let idx = (rng.next_u64() as usize) % edges.len();
            let (dep, target) = edges[idx];
            ops.push(BranchOp::Remove { dep, target });
        } else {
            // Add acyclic cross-layer edge (`layer(dep) > layer(target)`).
            let blk_d = rng.gen_range(bucket);
            let ld = 1 + rng.gen_range(DAG_LAYERS - 1);
            let dep = (blk_d * DAG_LAYERS + ld).min(n - 1);
            let lt = rng.gen_range(node_layer(dep).max(1));
            let blk_t = rng.gen_range(bucket);
            let target = (blk_t * DAG_LAYERS + lt).min(n - 1);
            if node_layer(dep) > node_layer(target) {
                ops.push(BranchOp::Add { dep, target });
            }
        }
    }

    // Inject known backward cycle attempts `(target, dep)` from existing base edges.
    for _ in 0..cycle_attempts {
        if !edges.is_empty() {
            let idx = (rng.next_u64() as usize) % edges.len();
            let (dep, target) = edges[idx];
            ops.push(BranchOp::CycleProbe {
                dep: target,
                target: dep,
            });
        }
    }

    // 60% bulk dirtying root set.
    let dirty_len = ((n as f64) * 0.60).round() as usize;
    let mut roots = Vec::with_capacity(dirty_len);
    for _ in 0..dirty_len {
        roots.push(rng.gen_range(n));
    }

    (ops, roots)
}

struct BenchMetrics {
    build_ms: f64,
    fork_ms: f64,
    edit_ms: f64,
    bulk_dirty_ms: f64,
    total_ms: f64,
    rss_delta_mb: f64,
    cycle_rejects: usize,
    dirty_sum: usize,
}

fn bench_btree(
    n: u32,
    edges: &[(u32, u32)],
    branches: usize,
    workloads: &[(Vec<BranchOp>, Vec<u32>)],
) -> (BenchMetrics, Vec<BTreeGraph>) {
    let rss0 = current_rss_mb();
    let t0 = Instant::now();
    let base = BTreeGraph::from_dag_edges(n, edges);
    let build_ms = t0.elapsed().as_secs_f64() * 1e3;

    let t1 = Instant::now();
    let mut copies = Vec::with_capacity(branches);
    for _ in 0..branches {
        copies.push(base.clone());
    }
    let fork_ms = t1.elapsed().as_secs_f64() * 1e3;

    let mut cycle_rejects = 0usize;
    let t2 = Instant::now();
    for (g, (ops, _)) in copies.iter_mut().zip(workloads.iter()) {
        for &op in ops {
            match op {
                BranchOp::Add { dep, target } => {
                    let _ = g.add_dependency(dep, target);
                }
                BranchOp::Remove { dep, target } => {
                    g.remove_dependency(dep, target);
                }
                BranchOp::CycleProbe { dep, target } => {
                    if g.add_dependency(dep, target).is_err() {
                        cycle_rejects += 1;
                    }
                }
            }
        }
    }
    let edit_ms = t2.elapsed().as_secs_f64() * 1e3;

    let mut dirty_sum = 0usize;
    let t3 = Instant::now();
    for (g, (_, roots)) in copies.iter().zip(workloads.iter()) {
        dirty_sum += g.bulk_dirty_count(roots);
    }
    let bulk_dirty_ms = t3.elapsed().as_secs_f64() * 1e3;
    let rss1 = current_rss_mb();

    (
        BenchMetrics {
            build_ms,
            fork_ms,
            edit_ms,
            bulk_dirty_ms,
            total_ms: build_ms + fork_ms + edit_ms + bulk_dirty_ms,
            rss_delta_mb: (rss1 - rss0).max(0.0),
            cycle_rejects,
            dirty_sum,
        },
        copies,
    )
}

fn bench_packed(
    n: u32,
    edges: &[(u32, u32)],
    branches: usize,
    workloads: &[(Vec<BranchOp>, Vec<u32>)],
) -> (BenchMetrics, Vec<PackedOverlayBranch>) {
    let rss0 = current_rss_mb();
    let t0 = Instant::now();
    let base = PackedCsrBase::from_dag_edges(n, edges);
    let build_ms = t0.elapsed().as_secs_f64() * 1e3;

    let t1 = Instant::now();
    let mut copies = Vec::with_capacity(branches);
    for _ in 0..branches {
        copies.push(PackedOverlayBranch::fork(&base));
    }
    let fork_ms = t1.elapsed().as_secs_f64() * 1e3;

    let mut scratch = EpochMark::new(n);
    let mut cycle_rejects = 0usize;
    let t2 = Instant::now();
    for (g, (ops, _)) in copies.iter_mut().zip(workloads.iter()) {
        for &op in ops {
            match op {
                BranchOp::Add { dep, target } => {
                    let _ = g.add_dependency(dep, target, &mut scratch);
                }
                BranchOp::Remove { dep, target } => {
                    g.remove_dependency(dep, target);
                }
                BranchOp::CycleProbe { dep, target } => {
                    if g.add_dependency(dep, target, &mut scratch).is_err() {
                        cycle_rejects += 1;
                    }
                }
            }
        }
    }
    let edit_ms = t2.elapsed().as_secs_f64() * 1e3;

    let mut dirty_sum = 0usize;
    let t3 = Instant::now();
    for (g, (_, roots)) in copies.iter().zip(workloads.iter()) {
        dirty_sum += g.bulk_dirty_count(roots, &mut scratch);
    }
    let bulk_dirty_ms = t3.elapsed().as_secs_f64() * 1e3;
    let rss1 = current_rss_mb();

    (
        BenchMetrics {
            build_ms,
            fork_ms,
            edit_ms,
            bulk_dirty_ms,
            total_ms: build_ms + fork_ms + edit_ms + bulk_dirty_ms,
            rss_delta_mb: (rss1 - rss0).max(0.0),
            cycle_rejects,
            dirty_sum,
        },
        copies,
    )
}

fn verify_exact_parity(
    n: u32,
    edges: &[(u32, u32)],
    btree_branches: &[BTreeGraph],
    packed_branches: &[PackedOverlayBranch],
    workloads: &[(Vec<BranchOp>, Vec<u32>)],
) {
    assert_eq!(btree_branches.len(), packed_branches.len());
    let mut scratch = EpochMark::new(n);
    let mut rng = Rng64::new(0xDEADBEEF);

    for (b_idx, (bt, pk)) in btree_branches.iter().zip(packed_branches.iter()).enumerate() {
        // Check 16 sampled transitive_dependents queries per branch against exact BTree oracle.
        for _ in 0..16 {
            let root = rng.gen_range(n);
            let oracle = bt.transitive_dependents(root);
            let candidate = pk.transitive_dependents(root, &mut scratch);
            assert_eq!(
                oracle, candidate,
                "branch {b_idx} root {root} transitive_dependents parity mismatch"
            );
        }
        // Check full 60% bulk dirty parity on sampled branches.
        if b_idx < 4 {
            let d_bt = bt.bulk_dirty_count(&workloads[b_idx].1);
            let d_pk = pk.bulk_dirty_count(&workloads[b_idx].1, &mut scratch);
            assert_eq!(d_bt, d_pk, "branch {b_idx} bulk dirty count mismatch");
        }
    }

    // Verify dynamic cycle rejection & atomic batch rollback on PackedOverlayBranch.
    if let Some((dep, target)) = edges.first().copied() {
        let mut branch = packed_branches[0].clone();
        let before_entries = branch.overlay_entry_count();
        let before_sample = branch.transitive_dependents(target, &mut scratch);

        let extra_a = (n - 1).min(dep + 1);
        let extra_b = target;
        // First edge may succeed; second edge `(target, dep)` closes a cycle and must roll back.
        let batch = [(extra_a, extra_b), (target, dep)];
        assert!(
            branch.add_dependency_batch_atomic(&batch, &mut scratch).is_err(),
            "expected cycle batch rejection"
        );
        assert_eq!(
            branch.overlay_entry_count(),
            before_entries,
            "atomic rollback failed to restore overlay map size"
        );
        assert_eq!(
            branch.transitive_dependents(target, &mut scratch),
            before_sample,
            "atomic rollback altered reachable dependents"
        );
    }
}

fn print_comparison(label: &str, n: u32, branches: usize, bt: &BenchMetrics, pk: &BenchMetrics) {
    let speedup = bt.total_ms / pk.total_ms.max(1e-6);
    println!(
        "{:<16} N={:<7} B={:<2} | BTree: build={:>7.2}ms fork={:>7.2}ms edit={:>7.2}ms dirty={:>8.2}ms total={:>8.2}ms dRSS={:>6.1}MB",
        label, n, branches, bt.build_ms, bt.fork_ms, bt.edit_ms, bt.bulk_dirty_ms, bt.total_ms, bt.rss_delta_mb
    );
    println!(
        "{:<16} {:<12}  | Packed:build={:>7.2}ms fork={:>7.2}ms edit={:>7.2}ms dirty={:>8.2}ms total={:>8.2}ms dRSS={:>6.1}MB | speedup={:.2}x",
        "", "", pk.build_ms, pk.fork_ms, pk.edit_ms, pk.bulk_dirty_ms, pk.total_ms, pk.rss_delta_mb, speedup
    );
    assert_eq!(bt.cycle_rejects, pk.cycle_rejects);
    assert_eq!(bt.dirty_sum, pk.dirty_sum);
}

fn main() {
    println!("=== Asset-DB LL Packed CSR + EpochMark + Sparse Overlay Benchmark ===");
    println!("Workload: 1% scattered edits (+ ~0.1% cycle probes) & 60% bulk dirtying per branch");

    // 0. Build-amortization crossover (B=1, 1 edit + Q transitive_dependents queries at N=10,000)
    //    Shows when one-shot BTree incremental update beats paying upfront O(N+E) CSR build.
    println!("\n--- Build-Amortization Crossover (N=10,000, B=1, pre-built vs fresh CSR build + Q queries) ---");
    {
        let n_x = 10_000_u32;
        let edges_x = generate_dag(n_x, 2, 0xBEEF);
        let bt_base = BTreeGraph::from_dag_edges(n_x, &edges_x);
        let mut scratch_x = EpochMark::new(n_x);
        let mut rng_x = Rng64::new(0xCAFE);
        let sample_roots: Vec<u32> = (0..100).map(|_| rng_x.gen_range(n_x)).collect();
        for &q in &[0_usize, 1, 5, 25, 100] {
            let t_bt = Instant::now();
            let mut bt_branch = bt_base.clone();
            let _ = bt_branch.add_dependency(n_x - 1, 0);
            let mut sum_bt = 0usize;
            for &r in &sample_roots[..q] {
                sum_bt += bt_branch.transitive_dependents(r).len();
            }
            let bt_ms = t_bt.elapsed().as_secs_f64() * 1e3;

            let t_pk = Instant::now();
            let csr = PackedCsrBase::from_dag_edges(n_x, &edges_x);
            let mut pk_branch = PackedOverlayBranch::fork(&csr);
            let _ = pk_branch.add_dependency(n_x - 1, 0, &mut scratch_x);
            let mut sum_pk = 0usize;
            for &r in &sample_roots[..q] {
                sum_pk += pk_branch.transitive_dependents(r, &mut scratch_x).len();
            }
            let pk_ms = t_pk.elapsed().as_secs_f64() * 1e3;
            assert_eq!(sum_bt, sum_pk);
            println!(
                "amortize_10k     Q={:<3} | BTree(clone+1edit+Q)={:>6.3}ms vs Packed(build+fork+1edit+Q)={:>6.3}ms (ratio={:.2}x)",
                q,
                bt_ms,
                pk_ms,
                bt_ms / pk_ms.max(1e-6)
            );
        }
    }

    // 1. Crossover sweep across N for single-branch vs multi-branch (B=64).
    println!("\n--- Crossover Sweep (B=1 vs B=64) ---");
    for &n in &[250_u32, 1_000, 10_000, 50_000] {
        let edges = generate_dag(n, 2, 0x1000 + u64::from(n));
        let edit_count = ((n as f64) * 0.01).round().max(10.0) as usize;
        for &branches in &[1_usize, 64_usize] {
            let workloads: Vec<_> = (0..branches)
                .map(|b| generate_branch_workload(n, &edges, edit_count, 10_000 + b as u64))
                .collect();
            let (bt_m, bt_b) = bench_btree(n, &edges, branches, &workloads);
            let (pk_m, pk_b) = bench_packed(n, &edges, branches, &workloads);
            verify_exact_parity(n, &edges, &bt_b, &pk_b, &workloads);
            print_comparison("crossover", n, branches, &bt_m, &pk_m);
        }
    }

    // 2. Primary benchmark: N=100,000, B=64 counterfactual branches + exact oracle parity.
    println!("\n--- Primary Target: N=100,000, B=64 Counterfactual Branches ---");
    let n100k = 100_000_u32;
    let edges100k = generate_dag(n100k, 2, 0xA55E7);
    let edits100k = ((n100k as f64) * 0.01).round() as usize;
    let workloads100k: Vec<_> = (0..64)
        .map(|b| generate_branch_workload(n100k, &edges100k, edits100k, 20_000 + b as u64))
        .collect();
    let (bt100k_m, bt100k_b) = bench_btree(n100k, &edges100k, 64, &workloads100k);
    let (pk100k_m, pk100k_b) = bench_packed(n100k, &edges100k, 64, &workloads100k);
    verify_exact_parity(n100k, &edges100k, &bt100k_b, &pk100k_b, &workloads100k);
    print_comparison("primary_100k", n100k, 64, &bt100k_m, &pk100k_m);
    drop(bt100k_b);
    drop(pk100k_b);

    // 3. Scale check: N=1,000,000 (B=64 for Packed CSR+Overlay; B=1 single-branch reference for BTree
    //    to avoid 64M BTreeMap/BTreeSet heap allocations exhausting workstation RAM).
    println!("\n--- 1M Scale Check: N=1,000,000 (Packed B=64 vs BTree B=1 reference) ---");
    let n1m = 1_000_000_u32;
    let edges1m = generate_dag(n1m, 2, 0x1_000_000);
    let edits1m = ((n1m as f64) * 0.01).round() as usize;
    let workloads1m: Vec<_> = (0..64)
        .map(|b| generate_branch_workload(n1m, &edges1m, edits1m, 30_000 + b as u64))
        .collect();
    let (bt1m_b1_m, bt1m_b1) = bench_btree(n1m, &edges1m, 1, &workloads1m[..1]);
    let rss_before_pk1m = current_rss_mb();
    let (pk1m_m, pk1m_b) = bench_packed(n1m, &edges1m, 64, &workloads1m);
    let rss_after_pk1m = current_rss_mb();
    verify_exact_parity(n1m, &edges1m, &bt1m_b1, &pk1m_b[..1], &workloads1m[..1]);
    println!(
        "scale_1m_btree   N={n1m} B=1  | build={:>7.2}ms fork={:>7.2}ms edit={:>7.2}ms dirty={:>8.2}ms total={:>8.2}ms dRSS={:>6.1}MB",
        bt1m_b1_m.build_ms, bt1m_b1_m.fork_ms, bt1m_b1_m.edit_ms, bt1m_b1_m.bulk_dirty_ms, bt1m_b1_m.total_ms, bt1m_b1_m.rss_delta_mb
    );
    println!(
        "scale_1m_packed  N={n1m} B=64 | build={:>7.2}ms fork={:>7.2}ms edit={:>7.2}ms dirty={:>8.2}ms total={:>8.2}ms RSS={:.1}->{:.1}MB (dRSS={:.1}MB)",
        pk1m_m.build_ms, pk1m_m.fork_ms, pk1m_m.edit_ms, pk1m_m.bulk_dirty_ms, pk1m_m.total_ms, rss_before_pk1m, rss_after_pk1m, pk1m_m.rss_delta_mb
    );
    println!("PARITY CHECKS: ALL PASSED");
}
