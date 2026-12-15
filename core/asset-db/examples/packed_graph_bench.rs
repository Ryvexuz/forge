//! Comprehensive benchmark & oracle-parity suite for `asset-db` graph structures.
//!
//! Compares `PackedCsrGraph` + `PackedCsrOverlayBranch` (with `has_delta` bitmasks,
//! upgraded `EdgeDelta` >16 hash/merge, `MixHasher`, and `EpochMark`) against strong
//! conventional baselines across both `N=100,000` and `N=1,000,000`:
//!   (a) `SlotGraph`: generational slot array + `SmallVec<[u32; 4]>` + `&mut EpochMark`
//!   (b) `CowArcGraph`: `Vec<Arc<[u32]>>` per-node CoW + `&mut EpochMark`
//!   (c) `StaticCsr`: `PackedCsrGraph` (read-only CSR + `&mut EpochMark`, zero overlay)
//!   (d) `BTreeEpoch`: `BTreeMap<u32, BTreeSet<u32>>` + `&mut EpochMark`
//!       and `ArcBTreeDelta`: `Arc<BTreeGraph>` + sparse `BTreeMap` delta + `&mut EpochMark`
//!
//! Workloads:
//!   1. Sparse 1% edits (`B=1` & `B=64`) + 60% bulk dirtying
//!   2. 30% divergent branches
//!   3. 10K-fan-in star-hub removal (hub with 10K dependents + branch removals)
//!   4. 50% dynamic node/edge churn (`upsert`/`remove` with generational ID holes)
//!   5. 8-reader / 2-writer concurrency (`std::thread::scope`)
//!   6. Isolated-process RSS measurement (`WorkingSetSize`, `PeakWorkingSetSize`, `PagefileUsage`)
//!
//! Run in release mode:
//!   cargo run -p asset-db --example packed_graph_bench --release --offline --locked

use std::collections::{BTreeMap, BTreeSet};
use std::process::Command;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;

use asset_db::{
    EdgeAdj, EdgeDelta, EpochMark, PackedCsrGraph, PackedCsrOverlayBranch,
};

// ---------------------------------------------------------------------------
// Deterministic PRNG
// ---------------------------------------------------------------------------

struct Rng64(u64);

impl Rng64 {
    fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    #[inline]
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    #[inline]
    fn gen_range(&mut self, upper: u32) -> u32 {
        (self.next_u64() % u64::from(upper)) as u32
    }
}

// ---------------------------------------------------------------------------
// Process RSS / PeakWS / Private Commit sampling
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default)]
struct MemCountersMb {
    working_set_mb: f64,
    peak_working_set_mb: f64,
    commit_mb: f64,
}

#[cfg(target_os = "windows")]
fn process_memory_mb() -> MemCountersMb {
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
    // SAFETY: `GetCurrentProcess()` returns a valid pseudo-handle and `pmc` is sized to `cb` for `K32GetProcessMemoryInfo`.
    unsafe {
        let ptr = pmc.as_mut_ptr();
        (*ptr).cb = std::mem::size_of::<ProcessMemoryCounters>() as u32;
        if K32GetProcessMemoryInfo(GetCurrentProcess(), ptr, (*ptr).cb) != 0 {
            let c = pmc.assume_init();
            let mb = 1024.0 * 1024.0;
            return MemCountersMb {
                working_set_mb: c.WorkingSetSize as f64 / mb,
                peak_working_set_mb: c.PeakWorkingSetSize as f64 / mb,
                commit_mb: c.PagefileUsage as f64 / mb,
            };
        }
    }
    MemCountersMb::default()
}

#[cfg(not(target_os = "windows"))]
fn process_memory_mb() -> MemCountersMb {
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        let mut ws = 0.0;
        let mut peak = 0.0;
        let mut commit = 0.0;
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("VmRSS:") {
                ws = rest
                    .split_whitespace()
                    .next()
                    .and_then(|s| s.parse::<f64>().ok())
                    .unwrap_or(0.0)
                    / 1024.0;
            } else if let Some(rest) = line.strip_prefix("VmHWM:") {
                peak = rest
                    .split_whitespace()
                    .next()
                    .and_then(|s| s.parse::<f64>().ok())
                    .unwrap_or(0.0)
                    / 1024.0;
            } else if let Some(rest) = line.strip_prefix("VmData:") {
                commit = rest
                    .split_whitespace()
                    .next()
                    .and_then(|s| s.parse::<f64>().ok())
                    .unwrap_or(0.0)
                    / 1024.0;
            }
        }
        return MemCountersMb {
            working_set_mb: ws,
            peak_working_set_mb: peak,
            commit_mb: commit,
        };
    }
    MemCountersMb::default()
}

// ---------------------------------------------------------------------------
// Baseline (d): BTreeGraph + &mut EpochMark (and Arc<BTreeGraph> + Delta)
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

    fn reaches(&self, start: u32, target: u32, scratch: &mut EpochMark) -> bool {
        scratch.ensure_len(self.n as usize);
        scratch.reset();
        scratch.mark_if_unseen(start);
        scratch.stack.push(start);
        while let Some(cur) = scratch.stack.pop() {
            if cur == target {
                return true;
            }
            if let Some(nexts) = self.deps.get(&cur) {
                for &n in nexts {
                    if n == target {
                        return true;
                    }
                    if scratch.mark_if_unseen(n) {
                        scratch.stack.push(n);
                    }
                }
            }
        }
        false
    }

    fn add_dependency(
        &mut self,
        dependent: u32,
        depends_on: u32,
        scratch: &mut EpochMark,
    ) -> Result<(), ()> {
        if dependent >= self.n || depends_on >= self.n {
            return Err(());
        }
        if dependent == depends_on || self.reaches(depends_on, dependent, scratch) {
            return Err(());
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

    fn transitive_dependents(&self, root: u32, scratch: &mut EpochMark) -> Vec<u32> {
        let mut out = Vec::new();
        scratch.ensure_len(self.n as usize);
        scratch.reset();
        scratch.mark_if_unseen(root);
        scratch.stack.push(root);
        while let Some(cur) = scratch.stack.pop() {
            if let Some(nexts) = self.rev_deps.get(&cur) {
                for &d in nexts {
                    if scratch.mark_if_unseen(d) {
                        out.push(d);
                        scratch.stack.push(d);
                    }
                }
            }
        }
        out.sort_unstable();
        out
    }

    fn bulk_dirty_count(&self, roots: &[u32], scratch: &mut EpochMark) -> usize {
        scratch.ensure_len(self.n as usize);
        scratch.reset();
        let mut count = 0usize;
        for &r in roots {
            if r < self.n && scratch.mark_if_unseen(r) {
                scratch.stack.push(r);
                count += 1;
            }
        }
        while let Some(cur) = scratch.stack.pop() {
            if let Some(nexts) = self.rev_deps.get(&cur) {
                for &d in nexts {
                    if scratch.mark_if_unseen(d) {
                        scratch.stack.push(d);
                        count += 1;
                    }
                }
            }
        }
        count
    }
}

#[derive(Clone)]
struct ArcBTreeDelta {
    base: Arc<BTreeGraph>,
    fwd_delta: BTreeMap<u32, EdgeDelta>,
    rev_delta: BTreeMap<u32, EdgeDelta>,
}

impl ArcBTreeDelta {
    fn fork(base: &Arc<BTreeGraph>) -> Self {
        Self {
            base: Arc::clone(base),
            fwd_delta: BTreeMap::new(),
            rev_delta: BTreeMap::new(),
        }
    }

    fn visit_btree_delta<F: FnMut(u32)>(
        base_map: &BTreeMap<u32, BTreeSet<u32>>,
        delta_map: &BTreeMap<u32, EdgeDelta>,
        u: u32,
        mut f: F,
    ) {
        let base_set = base_map.get(&u);
        let delta = delta_map.get(&u);
        match (base_set, delta) {
            (None, None) => {}
            (Some(bs), None) => {
                for &v in bs {
                    f(v);
                }
            }
            (None, Some(d)) => {
                d.added.for_each(f);
            }
            (Some(bs), Some(d)) => {
                if d.removed.is_empty() {
                    for &v in bs {
                        f(v);
                    }
                } else {
                    for &v in bs {
                        if !d.removed.contains(v) {
                            f(v);
                        }
                    }
                }
                d.added.for_each(f);
            }
        }
    }

    fn has_fwd_edge(&self, u: u32, v: u32) -> bool {
        let in_base = self.base.deps.get(&u).is_some_and(|s| s.contains(&v));
        match self.fwd_delta.get(&u) {
            None => in_base,
            Some(d) => {
                if in_base {
                    !d.removed.contains(v)
                } else {
                    d.added.contains(v)
                }
            }
        }
    }

    fn reaches(&self, start: u32, target: u32, scratch: &mut EpochMark) -> bool {
        scratch.ensure_len(self.base.n as usize);
        scratch.reset();
        scratch.mark_if_unseen(start);
        scratch.stack.push(start);
        while let Some(cur) = scratch.stack.pop() {
            if cur == target {
                return true;
            }
            let mut found = false;
            Self::visit_btree_delta(&self.base.deps, &self.fwd_delta, cur, |n| {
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
        base_map: &BTreeMap<u32, BTreeSet<u32>>,
        delta_map: &mut BTreeMap<u32, EdgeDelta>,
        u: u32,
        v: u32,
    ) {
        let in_base = base_map.get(&u).is_some_and(|s| s.contains(&v));
        let d = delta_map.entry(u).or_default();
        if in_base {
            d.removed.remove(v);
        } else {
            d.added.insert(v);
        }
        if d.is_empty() {
            delta_map.remove(&u);
        }
    }

    fn remove_pair(
        base_map: &BTreeMap<u32, BTreeSet<u32>>,
        delta_map: &mut BTreeMap<u32, EdgeDelta>,
        u: u32,
        v: u32,
    ) -> bool {
        let in_base = base_map.get(&u).is_some_and(|s| s.contains(&v));
        if in_base {
            delta_map.entry(u).or_default().removed.insert(v)
        } else if let Some(d) = delta_map.get_mut(&u) {
            let r = d.added.remove(v);
            if d.is_empty() {
                delta_map.remove(&u);
            }
            r
        } else {
            false
        }
    }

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
        Self::insert_pair(&self.base.deps, &mut self.fwd_delta, dependent, depends_on);
        Self::insert_pair(&self.base.rev_deps, &mut self.rev_delta, depends_on, dependent);
        Ok(())
    }

    fn remove_dependency(&mut self, dependent: u32, depends_on: u32) -> bool {
        let r = Self::remove_pair(&self.base.deps, &mut self.fwd_delta, dependent, depends_on);
        if r {
            Self::remove_pair(&self.base.rev_deps, &mut self.rev_delta, depends_on, dependent);
        }
        r
    }

    fn transitive_dependents(&self, root: u32, scratch: &mut EpochMark) -> Vec<u32> {
        let mut out = Vec::new();
        scratch.ensure_len(self.base.n as usize);
        scratch.reset();
        scratch.mark_if_unseen(root);
        scratch.stack.push(root);
        while let Some(cur) = scratch.stack.pop() {
            Self::visit_btree_delta(&self.base.rev_deps, &self.rev_delta, cur, |d| {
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
        scratch.ensure_len(self.base.n as usize);
        scratch.reset();
        let mut count = 0usize;
        for &r in roots {
            if r < self.base.n && scratch.mark_if_unseen(r) {
                scratch.stack.push(r);
                count += 1;
            }
        }
        while let Some(cur) = scratch.stack.pop() {
            Self::visit_btree_delta(&self.base.rev_deps, &self.rev_delta, cur, |d| {
                if scratch.mark_if_unseen(d) {
                    scratch.stack.push(d);
                    count += 1;
                }
            });
        }
        count
    }
}

// ---------------------------------------------------------------------------
// Baseline (a): SlotGraph (Generational SlotMap + SmallVec<[u32; 4]> + EpochMark)
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct SlotNode {
    generation: u32,
    alive: bool,
    fwd: EdgeAdj,
    rev: EdgeAdj,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct SlotHandle {
    idx: u32,
    generation: u32,
}

#[derive(Clone)]
struct SlotGraph {
    nodes: Vec<SlotNode>,
    free: Vec<u32>,
}

impl SlotGraph {
    fn from_dag_edges(n: u32, edges: &[(u32, u32)]) -> Self {
        let mut nodes = Vec::with_capacity(n as usize);
        for _ in 0..n {
            nodes.push(SlotNode {
                generation: 1,
                alive: true,
                fwd: EdgeAdj::default(),
                rev: EdgeAdj::default(),
            });
        }
        for &(dep, target) in edges {
            if nodes[dep as usize].fwd.insert(target) {
                nodes[target as usize].rev.insert(dep);
            }
        }
        Self {
            nodes,
            free: Vec::new(),
        }
    }

    #[inline]
    fn is_alive(&self, idx: u32) -> bool {
        self.nodes.get(idx as usize).is_some_and(|n| n.alive)
    }

    fn insert_node(&mut self) -> SlotHandle {
        if let Some(idx) = self.free.pop() {
            let slot = &mut self.nodes[idx as usize];
            slot.alive = true;
            slot.fwd = EdgeAdj::default();
            slot.rev = EdgeAdj::default();
            SlotHandle {
                idx,
                generation: slot.generation,
            }
        } else {
            let idx = self.nodes.len() as u32;
            self.nodes.push(SlotNode {
                generation: 1,
                alive: true,
                fwd: EdgeAdj::default(),
                rev: EdgeAdj::default(),
            });
            SlotHandle { idx, generation: 1 }
        }
    }

    fn remove_node(&mut self, h: SlotHandle) -> bool {
        let Some(slot) = self.nodes.get_mut(h.idx as usize) else {
            return false;
        };
        if !slot.alive || slot.generation != h.generation {
            return false;
        }
        slot.alive = false;
        slot.generation = slot.generation.wrapping_add(1).max(1);
        let fwd = std::mem::take(&mut slot.fwd);
        let rev = std::mem::take(&mut slot.rev);
        fwd.for_each(|t| {
            self.nodes[t as usize].rev.remove(h.idx);
        });
        rev.for_each(|d| {
            self.nodes[d as usize].fwd.remove(h.idx);
        });
        self.free.push(h.idx);
        true
    }

    fn reaches(&self, start: u32, target: u32, scratch: &mut EpochMark) -> bool {
        if !self.is_alive(start) || !self.is_alive(target) {
            return false;
        }
        scratch.ensure_len(self.nodes.len());
        scratch.reset();
        scratch.mark_if_unseen(start);
        scratch.stack.push(start);
        while let Some(cur) = scratch.stack.pop() {
            if cur == target {
                return true;
            }
            let mut found = false;
            self.nodes[cur as usize].fwd.for_each(|n| {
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

    fn add_dependency(
        &mut self,
        dependent: u32,
        depends_on: u32,
        scratch: &mut EpochMark,
    ) -> Result<(), ()> {
        if !self.is_alive(dependent) || !self.is_alive(depends_on) {
            return Err(());
        }
        if dependent == depends_on || self.reaches(depends_on, dependent, scratch) {
            return Err(());
        }
        if self.nodes[dependent as usize].fwd.insert(depends_on) {
            self.nodes[depends_on as usize].rev.insert(dependent);
        }
        Ok(())
    }

    fn remove_dependency(&mut self, dependent: u32, depends_on: u32) -> bool {
        if !self.is_alive(dependent) || !self.is_alive(depends_on) {
            return false;
        }
        if self.nodes[dependent as usize].fwd.remove(depends_on) {
            self.nodes[depends_on as usize].rev.remove(dependent);
            true
        } else {
            false
        }
    }

    fn transitive_dependents(&self, root: u32, scratch: &mut EpochMark) -> Vec<u32> {
        if !self.is_alive(root) {
            return Vec::new();
        }
        let mut out = Vec::new();
        scratch.ensure_len(self.nodes.len());
        scratch.reset();
        scratch.mark_if_unseen(root);
        scratch.stack.push(root);
        while let Some(cur) = scratch.stack.pop() {
            self.nodes[cur as usize].rev.for_each(|d| {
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
        scratch.ensure_len(self.nodes.len());
        scratch.reset();
        let mut count = 0usize;
        for &r in roots {
            if self.is_alive(r) && scratch.mark_if_unseen(r) {
                scratch.stack.push(r);
                count += 1;
            }
        }
        while let Some(cur) = scratch.stack.pop() {
            self.nodes[cur as usize].rev.for_each(|d| {
                if scratch.mark_if_unseen(d) {
                    scratch.stack.push(d);
                    count += 1;
                }
            });
        }
        count
    }
}

// ---------------------------------------------------------------------------
// Baseline (b): CowArcGraph (Vec<Arc<[u32]>> per-node CoW + &mut EpochMark)
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct CowArcGraph {
    n: u32,
    fwd: Vec<Arc<[u32]>>,
    rev: Vec<Arc<[u32]>>,
}

impl CowArcGraph {
    fn from_dag_edges(n: u32, edges: &[(u32, u32)]) -> Self {
        let nu = n as usize;
        let mut f_tmp: Vec<Vec<u32>> = vec![Vec::new(); nu];
        let mut r_tmp: Vec<Vec<u32>> = vec![Vec::new(); nu];
        for &(dep, target) in edges {
            f_tmp[dep as usize].push(target);
            r_tmp[target as usize].push(dep);
        }
        let empty: Arc<[u32]> = Arc::from([]);
        let fwd = f_tmp
            .into_iter()
            .map(|mut v| {
                if v.is_empty() {
                    Arc::clone(&empty)
                } else {
                    v.sort_unstable();
                    v.dedup();
                    Arc::from(v)
                }
            })
            .collect();
        let rev = r_tmp
            .into_iter()
            .map(|mut v| {
                if v.is_empty() {
                    Arc::clone(&empty)
                } else {
                    v.sort_unstable();
                    v.dedup();
                    Arc::from(v)
                }
            })
            .collect();
        Self { n, fwd, rev }
    }

    fn reaches(&self, start: u32, target: u32, scratch: &mut EpochMark) -> bool {
        scratch.ensure_len(self.n as usize);
        scratch.reset();
        scratch.mark_if_unseen(start);
        scratch.stack.push(start);
        while let Some(cur) = scratch.stack.pop() {
            if cur == target {
                return true;
            }
            for &n in &*self.fwd[cur as usize] {
                if n == target {
                    return true;
                }
                if scratch.mark_if_unseen(n) {
                    scratch.stack.push(n);
                }
            }
        }
        false
    }

    fn insert_sorted_arc(slot: &mut Arc<[u32]>, val: u32) -> bool {
        match slot.binary_search(&val) {
            Ok(_) => false,
            Err(pos) => {
                let mut v = Vec::with_capacity(slot.len() + 1);
                v.extend_from_slice(&slot[..pos]);
                v.push(val);
                v.extend_from_slice(&slot[pos..]);
                *slot = Arc::from(v);
                true
            }
        }
    }

    fn remove_sorted_arc(slot: &mut Arc<[u32]>, val: u32) -> bool {
        match slot.binary_search(&val) {
            Ok(pos) => {
                let mut v = Vec::with_capacity(slot.len() - 1);
                v.extend_from_slice(&slot[..pos]);
                v.extend_from_slice(&slot[pos + 1..]);
                *slot = Arc::from(v);
                true
            }
            Err(_) => false,
        }
    }

    fn add_dependency(
        &mut self,
        dependent: u32,
        depends_on: u32,
        scratch: &mut EpochMark,
    ) -> Result<(), ()> {
        if dependent >= self.n || depends_on >= self.n {
            return Err(());
        }
        if dependent == depends_on || self.reaches(depends_on, dependent, scratch) {
            return Err(());
        }
        if Self::insert_sorted_arc(&mut self.fwd[dependent as usize], depends_on) {
            Self::insert_sorted_arc(&mut self.rev[depends_on as usize], dependent);
        }
        Ok(())
    }

    fn remove_dependency(&mut self, dependent: u32, depends_on: u32) -> bool {
        if dependent >= self.n || depends_on >= self.n {
            return false;
        }
        if Self::remove_sorted_arc(&mut self.fwd[dependent as usize], depends_on) {
            Self::remove_sorted_arc(&mut self.rev[depends_on as usize], dependent);
            true
        } else {
            false
        }
    }

    fn transitive_dependents(&self, root: u32, scratch: &mut EpochMark) -> Vec<u32> {
        let mut out = Vec::new();
        scratch.ensure_len(self.n as usize);
        scratch.reset();
        scratch.mark_if_unseen(root);
        scratch.stack.push(root);
        while let Some(cur) = scratch.stack.pop() {
            for &d in &*self.rev[cur as usize] {
                if scratch.mark_if_unseen(d) {
                    out.push(d);
                    scratch.stack.push(d);
                }
            }
        }
        out.sort_unstable();
        out
    }

    fn bulk_dirty_count(&self, roots: &[u32], scratch: &mut EpochMark) -> usize {
        scratch.ensure_len(self.n as usize);
        scratch.reset();
        let mut count = 0usize;
        for &r in roots {
            if r < self.n && scratch.mark_if_unseen(r) {
                scratch.stack.push(r);
                count += 1;
            }
        }
        while let Some(cur) = scratch.stack.pop() {
            for &d in &*self.rev[cur as usize] {
                if scratch.mark_if_unseen(d) {
                    scratch.stack.push(d);
                    count += 1;
                }
            }
        }
        count
    }
}

// ---------------------------------------------------------------------------
// Synthetic Workload Generators
// ---------------------------------------------------------------------------

const DAG_LAYERS: u32 = 10;

#[inline]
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
    edit_fraction: f64,
    seed: u64,
) -> (Vec<BranchOp>, Vec<u32>) {
    let mut rng = Rng64::new(seed);
    let edit_count = ((n as f64) * edit_fraction).round().max(10.0) as usize;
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

    let dirty_len = ((n as f64) * 0.60).round() as usize;
    let mut roots = Vec::with_capacity(dirty_len);
    for _ in 0..dirty_len {
        roots.push(rng.gen_range(n));
    }

    (ops, roots)
}

#[derive(Clone, Debug)]
struct ArmMetrics {
    name: &'static str,
    build_ms: f64,
    fork_ms: f64,
    edit_ms: f64,
    dirty_ms: f64,
    total_ms: f64,
    cycle_rejects: usize,
    dirty_sum: usize,
}

impl ArmMetrics {
    fn print_row(&self, workload: &str, n: u32, branches: usize) {
        println!(
            "{:<18} {:<13} N={:<7} B={:<2} | build={:>7.2}ms fork={:>7.2}ms edit={:>7.2}ms dirty={:>7.2}ms total={:>8.2}ms",
            workload,
            self.name,
            n,
            branches,
            self.build_ms,
            self.fork_ms,
            self.edit_ms,
            self.dirty_ms,
            self.total_ms
        );
    }
}

// ---------------------------------------------------------------------------
// Arm Runners (using uniform EpochMark scratch for every arm)
// ---------------------------------------------------------------------------

fn run_btree_epoch(
    n: u32,
    edges: &[(u32, u32)],
    branches: usize,
    workloads: &[(Vec<BranchOp>, Vec<u32>)],
) -> (ArmMetrics, Vec<BTreeGraph>) {
    let t0 = Instant::now();
    let base = BTreeGraph::from_dag_edges(n, edges);
    let build_ms = t0.elapsed().as_secs_f64() * 1e3;

    let t1 = Instant::now();
    let mut copies = Vec::with_capacity(branches);
    for _ in 0..branches {
        copies.push(base.clone());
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
    let dirty_ms = t3.elapsed().as_secs_f64() * 1e3;

    (
        ArmMetrics {
            name: "BTreeEpoch",
            build_ms,
            fork_ms,
            edit_ms,
            dirty_ms,
            total_ms: build_ms + fork_ms + edit_ms + dirty_ms,
            cycle_rejects,
            dirty_sum,
        },
        copies,
    )
}

fn run_arc_btree_delta(
    n: u32,
    edges: &[(u32, u32)],
    branches: usize,
    workloads: &[(Vec<BranchOp>, Vec<u32>)],
) -> (ArmMetrics, Vec<ArcBTreeDelta>) {
    let t0 = Instant::now();
    let base = Arc::new(BTreeGraph::from_dag_edges(n, edges));
    let build_ms = t0.elapsed().as_secs_f64() * 1e3;

    let t1 = Instant::now();
    let mut copies = Vec::with_capacity(branches);
    for _ in 0..branches {
        copies.push(ArcBTreeDelta::fork(&base));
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
    let dirty_ms = t3.elapsed().as_secs_f64() * 1e3;

    (
        ArmMetrics {
            name: "ArcBTreeDelta",
            build_ms,
            fork_ms,
            edit_ms,
            dirty_ms,
            total_ms: build_ms + fork_ms + edit_ms + dirty_ms,
            cycle_rejects,
            dirty_sum,
        },
        copies,
    )
}

fn run_slot_graph(
    n: u32,
    edges: &[(u32, u32)],
    branches: usize,
    workloads: &[(Vec<BranchOp>, Vec<u32>)],
) -> (ArmMetrics, Vec<SlotGraph>) {
    let t0 = Instant::now();
    let base = SlotGraph::from_dag_edges(n, edges);
    let build_ms = t0.elapsed().as_secs_f64() * 1e3;

    let t1 = Instant::now();
    let mut copies = Vec::with_capacity(branches);
    for _ in 0..branches {
        copies.push(base.clone());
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
    let dirty_ms = t3.elapsed().as_secs_f64() * 1e3;

    (
        ArmMetrics {
            name: "SlotSmallVec",
            build_ms,
            fork_ms,
            edit_ms,
            dirty_ms,
            total_ms: build_ms + fork_ms + edit_ms + dirty_ms,
            cycle_rejects,
            dirty_sum,
        },
        copies,
    )
}

fn run_cow_arc(
    n: u32,
    edges: &[(u32, u32)],
    branches: usize,
    workloads: &[(Vec<BranchOp>, Vec<u32>)],
) -> (ArmMetrics, Vec<CowArcGraph>) {
    let t0 = Instant::now();
    let base = CowArcGraph::from_dag_edges(n, edges);
    let build_ms = t0.elapsed().as_secs_f64() * 1e3;

    let t1 = Instant::now();
    let mut copies = Vec::with_capacity(branches);
    for _ in 0..branches {
        copies.push(base.clone());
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
    let dirty_ms = t3.elapsed().as_secs_f64() * 1e3;

    (
        ArmMetrics {
            name: "CowArc",
            build_ms,
            fork_ms,
            edit_ms,
            dirty_ms,
            total_ms: build_ms + fork_ms + edit_ms + dirty_ms,
            cycle_rejects,
            dirty_sum,
        },
        copies,
    )
}

fn run_packed_overlay(
    n: u32,
    edges: &[(u32, u32)],
    branches: usize,
    workloads: &[(Vec<BranchOp>, Vec<u32>)],
) -> (ArmMetrics, Vec<PackedCsrOverlayBranch>) {
    let t0 = Instant::now();
    let base = PackedCsrGraph::from_dense_dag_edges(n, edges);
    let build_ms = t0.elapsed().as_secs_f64() * 1e3;

    let t1 = Instant::now();
    let mut copies = Vec::with_capacity(branches);
    for _ in 0..branches {
        copies.push(PackedCsrOverlayBranch::fork(&base));
    }
    let fork_ms = t1.elapsed().as_secs_f64() * 1e3;

    let mut scratch = EpochMark::new(n);
    let mut cycle_rejects = 0usize;
    let t2 = Instant::now();
    for (g, (ops, _)) in copies.iter_mut().zip(workloads.iter()) {
        for &op in ops {
            match op {
                BranchOp::Add { dep, target } => {
                    let _ = g.add_dependency_idx(dep, target, &mut scratch);
                }
                BranchOp::Remove { dep, target } => {
                    g.remove_dependency_idx(dep, target);
                }
                BranchOp::CycleProbe { dep, target } => {
                    if g.add_dependency_idx(dep, target, &mut scratch).is_err() {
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
        dirty_sum += g.bulk_dirty_count_idx(roots, &mut scratch);
    }
    let dirty_ms = t3.elapsed().as_secs_f64() * 1e3;

    (
        ArmMetrics {
            name: "PackedOverlay",
            build_ms,
            fork_ms,
            edit_ms,
            dirty_ms,
            total_ms: build_ms + fork_ms + edit_ms + dirty_ms,
            cycle_rejects,
            dirty_sum,
        },
        copies,
    )
}

fn verify_arm_parity(
    n: u32,
    oracle: &[BTreeGraph],
    arc_bt: Option<&[ArcBTreeDelta]>,
    slot: Option<&[SlotGraph]>,
    cow: Option<&[CowArcGraph]>,
    packed: Option<&[PackedCsrOverlayBranch]>,
    workloads: &[(Vec<BranchOp>, Vec<u32>)],
) {
    let mut scratch = EpochMark::new(n);
    let mut rng = Rng64::new(0xDEADBEEF);
    let check_branches = oracle.len().min(4);
    for b_idx in 0..check_branches {
        let bt = &oracle[b_idx];
        for _ in 0..8 {
            let root = rng.gen_range(n);
            let ref_vec = bt.transitive_dependents(root, &mut scratch);
            if let Some(arr) = arc_bt {
                assert_eq!(ref_vec, arr[b_idx].transitive_dependents(root, &mut scratch));
            }
            if let Some(arr) = slot {
                assert_eq!(ref_vec, arr[b_idx].transitive_dependents(root, &mut scratch));
            }
            if let Some(arr) = cow {
                assert_eq!(ref_vec, arr[b_idx].transitive_dependents(root, &mut scratch));
            }
            if let Some(arr) = packed {
                assert_eq!(
                    ref_vec,
                    arr[b_idx].transitive_dependents_idx(root, &mut scratch)
                );
            }
        }
        let d_bt = bt.bulk_dirty_count(&workloads[b_idx].1, &mut scratch);
        if let Some(arr) = arc_bt {
            assert_eq!(d_bt, arr[b_idx].bulk_dirty_count(&workloads[b_idx].1, &mut scratch));
        }
        if let Some(arr) = slot {
            assert_eq!(d_bt, arr[b_idx].bulk_dirty_count(&workloads[b_idx].1, &mut scratch));
        }
        if let Some(arr) = cow {
            assert_eq!(d_bt, arr[b_idx].bulk_dirty_count(&workloads[b_idx].1, &mut scratch));
        }
        if let Some(arr) = packed {
            assert_eq!(
                d_bt,
                arr[b_idx].bulk_dirty_count_idx(&workloads[b_idx].1, &mut scratch)
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Workload Suites (run sequentially with explicit drops to stay within RAM)
// ---------------------------------------------------------------------------

fn bench_suite_for_scale(n: u32, sparse_branches: usize, div30_branches: usize) {
    let edges = generate_dag(n, 2, 0xA55E7 + u64::from(n));

    // 0. Static CSR (read-only 60% bulk dirty reference, no overlay)
    {
        let (_, roots) = generate_branch_workload(n, &edges, 0.01, 9001);
        let mut scratch = EpochMark::new(n);
        let t0 = Instant::now();
        let csr = PackedCsrGraph::from_dense_dag_edges(n, &edges);
        let build_ms = t0.elapsed().as_secs_f64() * 1e3;
        let t1 = Instant::now();
        let mut dirty_sum = 0usize;
        for _ in 0..sparse_branches {
            dirty_sum += csr.bulk_dirty_count_idx(&roots, &mut scratch);
        }
        let dirty_ms = t1.elapsed().as_secs_f64() * 1e3;
        println!(
            "{:<18} {:<13} N={:<7} B={:<2} | build={:>7.2}ms fork=   0.00ms edit=   0.00ms dirty={:>7.2}ms total={:>8.2}ms (read-only CSR, dirty_sum={dirty_sum})",
            "60%_bulk_static", "StaticCsr", n, sparse_branches, build_ms, dirty_ms, build_ms + dirty_ms
        );
    }

    // 1. Sparse 1% (B=1 & B=sparse_branches)
    for &b in &[1_usize, sparse_branches] {
        let workloads: Vec<_> = (0..b)
            .map(|i| generate_branch_workload(n, &edges, 0.01, 20_000 + i as u64))
            .collect();
        let oracle_b = if n >= 1_000_000 && b > 1 { 1 } else { b };

        let (bt_m, bt_c) = run_btree_epoch(n, &edges, oracle_b, &workloads[..oracle_b]);
        bt_m.print_row("sparse_1%", n, oracle_b);

        let (ab_m, ab_c) = run_arc_btree_delta(n, &edges, b, &workloads);
        ab_m.print_row("sparse_1%", n, b);
        verify_arm_parity(n, &bt_c, Some(&ab_c[..oracle_b]), None, None, None, &workloads);
        {
            let mut scratch = EpochMark::new(n);
            assert_eq!(
                bt_m.dirty_sum,
                ab_c[..oracle_b]
                    .iter()
                    .zip(&workloads[..oracle_b])
                    .map(|(g, (_, r))| g.bulk_dirty_count(r, &mut scratch))
                    .sum::<usize>()
            );
        }
        drop(ab_c);

        let (cow_m, cow_c) = run_cow_arc(n, &edges, b, &workloads);
        cow_m.print_row("sparse_1%", n, b);
        verify_arm_parity(n, &bt_c, None, None, Some(&cow_c[..oracle_b]), None, &workloads);
        assert_eq!(ab_m.cycle_rejects, cow_m.cycle_rejects);
        assert_eq!(ab_m.dirty_sum, cow_m.dirty_sum);
        drop(cow_c);

        // SlotGraph B=64 at 1M uses ~3.5GB; fits sequentially once previous arms are dropped.
        let (sl_m, sl_c) = run_slot_graph(n, &edges, b, &workloads);
        sl_m.print_row("sparse_1%", n, b);
        verify_arm_parity(n, &bt_c, None, Some(&sl_c[..oracle_b]), None, None, &workloads);
        assert_eq!(ab_m.cycle_rejects, sl_m.cycle_rejects);
        assert_eq!(ab_m.dirty_sum, sl_m.dirty_sum);
        drop(sl_c);

        let (pk_m, pk_c) = run_packed_overlay(n, &edges, b, &workloads);
        pk_m.print_row("sparse_1%", n, b);
        verify_arm_parity(n, &bt_c, None, None, None, Some(&pk_c[..oracle_b]), &workloads);
        assert_eq!(ab_m.cycle_rejects, pk_m.cycle_rejects);
        assert_eq!(ab_m.dirty_sum, pk_m.dirty_sum);

        println!(
            "  => speedup vs BTreeEpoch(B={}): Packed={:.2}x | CowArc={:.2}x | SlotSmallVec={:.2}x | ArcBTreeDelta={:.2}x",
            oracle_b,
            if b == oracle_b { bt_m.total_ms / pk_m.total_ms.max(1e-6) } else { (bt_m.total_ms * (b as f64)) / pk_m.total_ms.max(1e-6) },
            if b == oracle_b { bt_m.total_ms / cow_m.total_ms.max(1e-6) } else { (bt_m.total_ms * (b as f64)) / cow_m.total_ms.max(1e-6) },
            if b == oracle_b { bt_m.total_ms / sl_m.total_ms.max(1e-6) } else { (bt_m.total_ms * (b as f64)) / sl_m.total_ms.max(1e-6) },
            if b == oracle_b { bt_m.total_ms / ab_m.total_ms.max(1e-6) } else { (bt_m.total_ms * (b as f64)) / ab_m.total_ms.max(1e-6) },
        );
        drop(pk_c);
        drop(bt_c);
    }

    // 2. 30% divergent branches
    {
        let workloads: Vec<_> = (0..div30_branches)
            .map(|i| generate_branch_workload(n, &edges, 0.30, 40_000 + i as u64))
            .collect();
        let oracle_b = 1;
        let (bt_m, bt_c) = run_btree_epoch(n, &edges, oracle_b, &workloads[..oracle_b]);
        bt_m.print_row("diverge_30%", n, oracle_b);

        let (ab_m, ab_c) = run_arc_btree_delta(n, &edges, div30_branches, &workloads);
        ab_m.print_row("diverge_30%", n, div30_branches);
        verify_arm_parity(n, &bt_c, Some(&ab_c[..1]), None, None, None, &workloads);
        drop(ab_c);

        let (cow_m, cow_c) = run_cow_arc(n, &edges, div30_branches, &workloads);
        cow_m.print_row("diverge_30%", n, div30_branches);
        verify_arm_parity(n, &bt_c, None, None, Some(&cow_c[..1]), None, &workloads);
        assert_eq!(ab_m.cycle_rejects, cow_m.cycle_rejects);
        assert_eq!(ab_m.dirty_sum, cow_m.dirty_sum);
        drop(cow_c);

        let (sl_m, sl_c) = run_slot_graph(n, &edges, div30_branches, &workloads);
        sl_m.print_row("diverge_30%", n, div30_branches);
        verify_arm_parity(n, &bt_c, None, Some(&sl_c[..1]), None, None, &workloads);
        assert_eq!(ab_m.cycle_rejects, sl_m.cycle_rejects);
        assert_eq!(ab_m.dirty_sum, sl_m.dirty_sum);
        drop(sl_c);

        let (pk_m, pk_c) = run_packed_overlay(n, &edges, div30_branches, &workloads);
        pk_m.print_row("diverge_30%", n, div30_branches);
        verify_arm_parity(n, &bt_c, None, None, None, Some(&pk_c[..1]), &workloads);
        assert_eq!(ab_m.cycle_rejects, pk_m.cycle_rejects);
        assert_eq!(ab_m.dirty_sum, pk_m.dirty_sum);
        drop(pk_c);
        drop(bt_c);
    }

    // 3. 10K-fan-in star-hub removal (hub=0 with 10,000 direct dependents + 2,500 branch removals)
    {
        let hub: u32 = 0;
        let fanin = 10_000_u32.min(n - 1);
        let mut hub_edges = edges.clone();
        for d in 1..=fanin {
            hub_edges.push((d, hub));
        }
        hub_edges.sort_unstable();
        hub_edges.dedup();

        let mut rng = Rng64::new(0x57A4);
        let mut hub_ops = Vec::with_capacity(2_500);
        for _ in 0..2_500 {
            let dep = 1 + rng.gen_range(fanin);
            hub_ops.push(BranchOp::Remove { dep, target: hub });
        }
        let hub_workloads = vec![(hub_ops, vec![hub]); 16];

        let (bt_m, bt_c) = run_btree_epoch(n, &hub_edges, 1, &hub_workloads[..1]);
        let mut scratch = EpochMark::new(n);
        let t_q_bt = Instant::now();
        let bt_deps = bt_c[0].transitive_dependents(hub, &mut scratch);
        let q_bt_ms = t_q_bt.elapsed().as_secs_f64() * 1e3;

        let (pk_m, pk_c) = run_packed_overlay(n, &hub_edges, 16, &hub_workloads);
        let t_q_pk = Instant::now();
        let pk_deps = pk_c[0].transitive_dependents_idx(hub, &mut scratch);
        let q_pk_ms = t_q_pk.elapsed().as_secs_f64() * 1e3;

        assert_eq!(bt_deps, pk_deps, "10K star-hub parity mismatch");

        let (sl_m, sl_c) = run_slot_graph(n, &hub_edges, 16, &hub_workloads);
        let sl_deps = sl_c[0].transitive_dependents(hub, &mut scratch);
        assert_eq!(bt_deps, sl_deps, "10K star-hub SlotGraph parity mismatch");

        let (cow_m, cow_c) = run_cow_arc(n, &hub_edges, 16, &hub_workloads);
        let cow_deps = cow_c[0].transitive_dependents(hub, &mut scratch);
        assert_eq!(bt_deps, cow_deps, "10K star-hub CowArc parity mismatch");

        println!(
            "star_hub_10K       N={:<7} B=16 | BTreeEpoch(B=1)={:>7.2}ms(q={:.2}ms) | Slot={:>7.2}ms | CowArc={:>7.2}ms | Packed={:>7.2}ms(q={:.2}ms) | hub_deps={}",
            n, bt_m.total_ms, q_bt_ms, sl_m.total_ms, cow_m.total_ms, pk_m.total_ms, q_pk_ms, pk_deps.len()
        );
    }

    // 4. 50% dynamic node/edge churn (upsert/remove with generational ID holes)
    {
        let churn_ops = (n as usize) / 2;
        let mut rng = Rng64::new(0xC404);
        enum ChurnOp {
            RemoveNode(usize),
            InsertNodeAndLink(usize),
        }
        let mut ops = Vec::with_capacity(churn_ops);
        for i in 0..churn_ops {
            if i % 2 == 0 {
                ops.push(ChurnOp::RemoveNode(rng.gen_range(n) as usize));
            } else {
                ops.push(ChurnOp::InsertNodeAndLink(rng.gen_range(n) as usize));
            }
        }

        // BTreeMap dynamic churn oracle
        let mut bt = BTreeGraph::from_dag_edges(n, &edges);
        let mut bt_handles: Vec<Option<u32>> = (0..n).map(Some).collect();
        let mut bt_next_id = n;
        let mut scratch = EpochMark::new(n * 2);
        let t_bt = Instant::now();
        for op in &ops {
            match *op {
                ChurnOp::RemoveNode(slot) => {
                    if let Some(id) = bt_handles[slot].take() {
                        if let Some(targets) = bt.deps.remove(&id) {
                            for t in targets {
                                if let Some(s) = bt.rev_deps.get_mut(&t) {
                                    s.remove(&id);
                                }
                            }
                        }
                        if let Some(deps) = bt.rev_deps.remove(&id) {
                            for d in deps {
                                if let Some(s) = bt.deps.get_mut(&d) {
                                    s.remove(&id);
                                }
                            }
                        }
                    }
                }
                ChurnOp::InsertNodeAndLink(target_slot) => {
                    let id = bt_next_id;
                    bt_next_id += 1;
                    bt.n = bt_next_id;
                    if let Some(target_id) = bt_handles[target_slot] {
                        let _ = bt.add_dependency(id, target_id, &mut scratch);
                    }
                    bt_handles.push(Some(id));
                }
            }
        }
        let bt_churn_ms = t_bt.elapsed().as_secs_f64() * 1e3;

        // SlotGraph dynamic churn (O(1) slot reuse + generational handles + EpochMark)
        let mut sg = SlotGraph::from_dag_edges(n, &edges);
        let mut sg_handles: Vec<Option<SlotHandle>> = (0..n)
            .map(|idx| Some(SlotHandle { idx, generation: 1 }))
            .collect();
        let t_sg = Instant::now();
        for op in &ops {
            match *op {
                ChurnOp::RemoveNode(slot) => {
                    if let Some(h) = sg_handles[slot].take() {
                        sg.remove_node(h);
                    }
                }
                ChurnOp::InsertNodeAndLink(target_slot) => {
                    let h = sg.insert_node();
                    if let Some(th) = sg_handles[target_slot] {
                        let _ = sg.add_dependency(h.idx, th.idx, &mut scratch);
                    }
                    sg_handles.push(Some(h));
                }
            }
        }
        let sg_churn_ms = t_sg.elapsed().as_secs_f64() * 1e3;

        // PackedCsr periodic compaction cost (simulating 1 batch rebuild every 10% churn = 5 rebuilds)
        let rebuilds = 5;
        let t_pk = Instant::now();
        for _ in 0..rebuilds {
            let mut active_edges = Vec::with_capacity(edges.len());
            for &(u, v) in &edges {
                if u < n && v < n && sg_handles[u as usize].is_some() && sg_handles[v as usize].is_some() {
                    active_edges.push((u, v));
                }
            }
            let _rebuilt = PackedCsrGraph::from_dense_dag_edges(sg.nodes.len() as u32, &active_edges);
        }
        let pk_rebuild_ms = t_pk.elapsed().as_secs_f64() * 1e3;

        // Parity check on live nodes between BTree oracle and SlotGraph
        for probe in [1_usize, 7, 42, 123, (n as usize) / 2] {
            if let (Some(bt_id), Some(sg_h)) = (bt_handles[probe], sg_handles[probe]) {
                let bt_cnt = bt.transitive_dependents(bt_id, &mut scratch).len();
                let sg_cnt = sg.transitive_dependents(sg_h.idx, &mut scratch).len();
                assert_eq!(bt_cnt, sg_cnt, "50% dynamic churn parity mismatch at {probe}");
            }
        }

        println!(
            "churn_50%_holes    N={:<7} ops={:<6} | BTreeEpoch={:>7.2}ms | SlotSmallVec={:>7.2}ms ({:.2}x) | 5xPackedRebuild={:>7.2}ms",
            n,
            churn_ops,
            bt_churn_ms,
            sg_churn_ms,
            bt_churn_ms / sg_churn_ms.max(1e-6),
            pk_rebuild_ms
        );
    }

    // 5. 8-reader / 2-writer concurrency (std::thread::scope)
    {
        let csr = PackedCsrGraph::from_dense_dag_edges(n, &edges);
        let shared_snapshot = RwLock::new(Arc::clone(&csr));
        let shared_overlay = Mutex::new(PackedCsrOverlayBranch::fork(&csr));
        let shared_slot = RwLock::new(SlotGraph::from_dag_edges(n, &edges));

        // 8 readers x 500 queries each, while 2 writers perform 200 mutations + snapshot compacts.
        let t_snap = Instant::now();
        let snap_reads = std::thread::scope(|s| {
            for w in 0..2_u32 {
                let ov_ref = &shared_overlay;
                let snap_ref = &shared_snapshot;
                s.spawn(move || {
                    let mut scratch = EpochMark::new(n);
                    let mut rng = Rng64::new(0x7700 + u64::from(w));
                    for step in 0..100 {
                        let mut ov = ov_ref.lock().unwrap();
                        let a = rng.gen_range(n);
                        let b = rng.gen_range(n);
                        if node_layer(a) > node_layer(b) {
                            let _ = ov.add_dependency_idx(a, b, &mut scratch);
                        }
                        if step % 25 == 24 {
                            let compacted = ov.compact();
                            *snap_ref.write().unwrap() = compacted;
                        }
                    }
                });
            }
            let mut reader_handles = Vec::new();
            for r in 0..8_u32 {
                let snap_ref = &shared_snapshot;
                reader_handles.push(s.spawn(move || {
                    let mut scratch = EpochMark::new(n);
                    let mut rng = Rng64::new(0x8800 + u64::from(r));
                    let mut acc = 0usize;
                    for _ in 0..500 {
                        let snap = Arc::clone(&*snap_ref.read().unwrap());
                        let root = rng.gen_range(n);
                        acc += snap.transitive_dependents_idx(root, &mut scratch).len();
                    }
                    acc
                }));
            }
            reader_handles.into_iter().map(|h| h.join().unwrap()).sum::<usize>()
        });
        let snap_ms = t_snap.elapsed().as_secs_f64() * 1e3;

        let t_rw_slot = Instant::now();
        let slot_reads = std::thread::scope(|s| {
            for w in 0..2_u32 {
                let sl_ref = &shared_slot;
                s.spawn(move || {
                    let mut scratch = EpochMark::new(n);
                    let mut rng = Rng64::new(0x7700 + u64::from(w));
                    for _ in 0..100 {
                        let mut sg = sl_ref.write().unwrap();
                        let a = rng.gen_range(n);
                        let b = rng.gen_range(n);
                        if node_layer(a) > node_layer(b) {
                            let _ = sg.add_dependency(a, b, &mut scratch);
                        }
                    }
                });
            }
            let mut reader_handles = Vec::new();
            for r in 0..8_u32 {
                let sl_ref = &shared_slot;
                reader_handles.push(s.spawn(move || {
                    let mut scratch = EpochMark::new(n);
                    let mut rng = Rng64::new(0x8800 + u64::from(r));
                    let mut acc = 0usize;
                    for _ in 0..500 {
                        let sg = sl_ref.read().unwrap();
                        let root = rng.gen_range(n);
                        acc += sg.transitive_dependents(root, &mut scratch).len();
                    }
                    acc
                }));
            }
            reader_handles.into_iter().map(|h| h.join().unwrap()).sum::<usize>()
        });
        let rw_slot_ms = t_rw_slot.elapsed().as_secs_f64() * 1e3;

        // Verify final compacted overlay & SlotGraph parity
        let final_ov = shared_overlay.into_inner().unwrap();
        let final_sg = shared_slot.into_inner().unwrap();
        let mut scratch = EpochMark::new(n);
        for probe in [0_u32, 17, 99, n / 2] {
            assert_eq!(
                final_ov.transitive_dependents_idx(probe, &mut scratch),
                final_sg.transitive_dependents(probe, &mut scratch),
                "8R/2W concurrency final parity mismatch"
            );
        }

        println!(
            "conc_8R_2W         N={:<7}      | RwLock<SlotGraph>={:>7.2}ms (sum={slot_reads}) | ArcSnapshot+Overlay={:>7.2}ms (sum={snap_reads})",
            n, rw_slot_ms, snap_ms
        );
    }
}

// ---------------------------------------------------------------------------
// Isolated-Process RSS Worker & Orchestrator
// ---------------------------------------------------------------------------

fn run_rss_worker(arm: &str, n: u32, branches: usize) {
    let edges = generate_dag(n, 2, 0xA55E7 + u64::from(n));
    let workloads: Vec<_> = (0..branches)
        .map(|i| generate_branch_workload(n, &edges, 0.01, 20_000 + i as u64))
        .collect();

    let before = process_memory_mb();
    let _keep_alive_size: usize = match arm {
        "btree_epoch" => {
            let (m, c) = run_btree_epoch(n, &edges, branches, &workloads);
            let after = process_memory_mb();
            println!(
                "RSS_RESULT arm={arm} n={n} b={branches} ws_mb={:.1} peak_ws_mb={:.1} commit_mb={:.1} d_ws_mb={:.1} total_ms={:.2}",
                after.working_set_mb,
                after.peak_working_set_mb,
                after.commit_mb,
                (after.working_set_mb - before.working_set_mb).max(0.0),
                m.total_ms
            );
            c.len()
        }
        "arc_btree_delta" => {
            let (m, c) = run_arc_btree_delta(n, &edges, branches, &workloads);
            let after = process_memory_mb();
            println!(
                "RSS_RESULT arm={arm} n={n} b={branches} ws_mb={:.1} peak_ws_mb={:.1} commit_mb={:.1} d_ws_mb={:.1} total_ms={:.2}",
                after.working_set_mb,
                after.peak_working_set_mb,
                after.commit_mb,
                (after.working_set_mb - before.working_set_mb).max(0.0),
                m.total_ms
            );
            c.len()
        }
        "slot_smallvec" => {
            let (m, c) = run_slot_graph(n, &edges, branches, &workloads);
            let after = process_memory_mb();
            println!(
                "RSS_RESULT arm={arm} n={n} b={branches} ws_mb={:.1} peak_ws_mb={:.1} commit_mb={:.1} d_ws_mb={:.1} total_ms={:.2}",
                after.working_set_mb,
                after.peak_working_set_mb,
                after.commit_mb,
                (after.working_set_mb - before.working_set_mb).max(0.0),
                m.total_ms
            );
            c.len()
        }
        "cow_arc" => {
            let (m, c) = run_cow_arc(n, &edges, branches, &workloads);
            let after = process_memory_mb();
            println!(
                "RSS_RESULT arm={arm} n={n} b={branches} ws_mb={:.1} peak_ws_mb={:.1} commit_mb={:.1} d_ws_mb={:.1} total_ms={:.2}",
                after.working_set_mb,
                after.peak_working_set_mb,
                after.commit_mb,
                (after.working_set_mb - before.working_set_mb).max(0.0),
                m.total_ms
            );
            c.len()
        }
        "packed_overlay" => {
            let (m, c) = run_packed_overlay(n, &edges, branches, &workloads);
            let after = process_memory_mb();
            println!(
                "RSS_RESULT arm={arm} n={n} b={branches} ws_mb={:.1} peak_ws_mb={:.1} commit_mb={:.1} d_ws_mb={:.1} total_ms={:.2}",
                after.working_set_mb,
                after.peak_working_set_mb,
                after.commit_mb,
                (after.working_set_mb - before.working_set_mb).max(0.0),
                m.total_ms
            );
            c.len()
        }
        "static_csr" => {
            let csr = PackedCsrGraph::from_dense_dag_edges(n, &edges);
            let mut scratch = EpochMark::new(n);
            let t0 = Instant::now();
            let sum = csr.bulk_dirty_count_idx(&workloads[0].1, &mut scratch);
            let ms = t0.elapsed().as_secs_f64() * 1e3;
            let after = process_memory_mb();
            println!(
                "RSS_RESULT arm={arm} n={n} b=1 ws_mb={:.1} peak_ws_mb={:.1} commit_mb={:.1} d_ws_mb={:.1} total_ms={:.2}",
                after.working_set_mb,
                after.peak_working_set_mb,
                after.commit_mb,
                (after.working_set_mb - before.working_set_mb).max(0.0),
                ms
            );
            sum
        }
        other => panic!("unknown rss worker arm: {other}"),
    };
}

fn run_isolated_rss_suite() {
    let exe = std::env::current_exe().expect("current_exe");
    println!("\n=== Isolated-Process RSS Suite (fresh process per arm; WorkingSet / PeakWS / PrivateCommit) ===");
    let specs: &[(&str, u32, usize)] = &[
        ("btree_epoch", 100_000, 64),
        ("arc_btree_delta", 100_000, 64),
        ("slot_smallvec", 100_000, 64),
        ("cow_arc", 100_000, 64),
        ("packed_overlay", 100_000, 64),
        ("static_csr", 100_000, 1),
        ("btree_epoch", 1_000_000, 1),
        ("arc_btree_delta", 1_000_000, 64),
        ("slot_smallvec", 1_000_000, 64),
        ("cow_arc", 1_000_000, 64),
        ("packed_overlay", 1_000_000, 64),
        ("static_csr", 1_000_000, 1),
    ];

    for &(arm, n, b) in specs {
        let out = Command::new(&exe)
            .arg("--rss-worker")
            .arg(arm)
            .arg(n.to_string())
            .arg(b.to_string())
            .output()
            .expect("spawn isolated rss worker");
        assert!(
            out.status.success(),
            "rss worker {arm} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        for line in stdout.lines() {
            if line.starts_with("RSS_RESULT ") {
                println!("{line}");
            }
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--rss-worker") {
        let arm = args.get(2).expect("arm");
        let n: u32 = args.get(3).expect("n").parse().expect("u32 n");
        let b: usize = args.get(4).expect("b").parse().expect("usize b");
        run_rss_worker(arm, n, b);
        return;
    }

    if args.get(1).map(String::as_str) == Some("--isolated-rss") {
        run_isolated_rss_suite();
        return;
    }

    println!("=== Asset-DB Production Graph & Strong-Baseline Benchmark (100K & 1M) ===");
    println!("Baselines: BTreeEpoch, ArcBTreeDelta, SlotSmallVec, CowArc, StaticCsr, PackedOverlay");

    println!("\n--- Scale N=100,000 ---");
    bench_suite_for_scale(100_000, 64, 64);

    println!("\n--- Scale N=1,000,000 ---");
    bench_suite_for_scale(1_000_000, 64, 16);

    run_isolated_rss_suite();

    println!("\nPARITY CHECKS: ALL PASSED");
}
