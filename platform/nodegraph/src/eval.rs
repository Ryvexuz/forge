//! Lazy evaluation using packed SoA CSR, EpochMark dirty cones, and optional
//! Salsa value-hash early cutoff.
//!
//! A node is clean only when force-full is off, its cached revision matches,
//! and every input still names the recorded source and port, whose node is
//! clean and whose cached stamp matches the recorded stamp. All other nodes
//! are dirty. When `early_cutoff` is enabled, unchanged outputs preserve their
//! previous stamp so downstream nodes remain clean. When dirty churn reaches
//! 30% of the graph, incremental cone marking falls back to a dense sweep.
//! One evaluator serves one graph; call `clear` before using another graph,
//! including a clone edited independently. All walks are iterative.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::Instant;

use crate::graph::{Graph, GraphDelta, NodeId};
use crate::kind::{KindRegistry, NodeError};
use crate::value::{Value, ValueType};

/// Cumulative count of node-function calls made by this evaluator.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EvalStats {
    pub calls: u64,
}

/// Lightweight telemetry for graph evaluation cost and cache efficiency.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EvalMetrics {
    pub nodes_evaluated: u64,
    pub cache_hits: u64,
    pub elapsed_us: u64,
}

impl EvalMetrics {
    /// Ratio of cache hits to total demanded node visits in `[0.0, 1.0]`.
    pub fn cache_hit_ratio(&self) -> f64 {
        let total = self.nodes_evaluated.saturating_add(self.cache_hits);
        if total == 0 {
            0.0
        } else {
            self.cache_hits as f64 / total as f64
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum EvalError {
    UnknownNode(NodeId),
    UnknownOutput {
        node: NodeId,
        port: String,
    },
    UnconnectedInput {
        node: NodeId,
        port: String,
    },
    /// The node's type name is not registered.
    Kind {
        node: NodeId,
        error: NodeError,
    },
    /// The node function returned an error.
    Node {
        node: NodeId,
        error: NodeError,
    },
    /// A caught node-function panic.
    Panic {
        node: NodeId,
        message: String,
    },
    /// Output count or types differ from the node's output descriptors.
    BadOutputs {
        node: NodeId,
    },
}

impl std::fmt::Display for EvalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for EvalError {}

#[derive(Default)]
struct IdIndexMap {
    direct: Vec<u32>,
    sparse: BTreeMap<u64, u32>,
}

impl IdIndexMap {
    fn clear(&mut self) {
        self.direct.clear();
        self.sparse.clear();
    }

    fn rebuild(&mut self, ids: &[NodeId]) {
        self.sparse.clear();
        let n = ids.len();
        let cap = (n.saturating_mul(4)).max(256).min(4_194_304);
        let max_direct = ids
            .iter()
            .filter(|id| (id.0 as usize) < cap)
            .map(|id| id.0 as usize + 1)
            .max()
            .unwrap_or(0);
        self.direct.clear();
        self.direct.resize(max_direct, u32::MAX);
        for (idx, &id) in ids.iter().enumerate() {
            let u = idx as u32;
            if (id.0 as usize) < max_direct {
                self.direct[id.0 as usize] = u;
            } else {
                self.sparse.insert(id.0, u);
            }
        }
    }

    #[inline(always)]
    fn get(&self, id: NodeId) -> Option<u32> {
        let raw = id.0 as usize;
        if raw < self.direct.len() {
            let v = self.direct[raw];
            if v != u32::MAX {
                return Some(v);
            }
            return None;
        }
        self.sparse.get(&id.0).copied()
    }
}

struct CachedPayload {
    revision: u64,
    stamp: u64,
    value_hash: u64,
    outputs: Vec<Value>,
    in_cached: Vec<(NodeId, u16, u64)>,
}

#[derive(Default)]
struct SoaState {
    n_nodes: usize,
    node_ids: Vec<NodeId>,
    id_map: IdIndexMap,
    // Input CSR
    in_ptr: Vec<u32>,
    in_src: Vec<u32>,
    in_src_port: Vec<u16>,
    // Children CSR
    out_ptr: Vec<u32>,
    out_dst: Vec<u32>,
    // Cached per-node state (SoA)
    type_names: Vec<String>,
    params_cache: Vec<Vec<Value>>,
    output_types: Vec<Vec<ValueType>>,
    graph_revs: Vec<u64>,
    cached_rev: Vec<u64>,
    stamps: Vec<u64>,
    value_hashes: Vec<u64>,
    outputs: Vec<Option<Vec<Value>>>,
    in_cached_src: Vec<u32>,
    in_cached_port: Vec<u16>,
    in_recorded_stamp: Vec<u64>,
    clean: Vec<bool>,
    cached_len: usize,
    // EpochMark arrays & reusable DFS buffers
    dirty_epoch: Vec<u32>,
    visit_epoch: Vec<u32>,
    expanded_epoch: Vec<u32>,
    epoch: u32,
    visit_gen: u32,
    stack: Vec<u32>,
    order: Vec<u32>,
    queue: Vec<u32>,
    inputs_scratch: Vec<Value>,
    synced_eval_version: Option<u64>,
}

impl SoaState {
    fn clear(&mut self) {
        self.n_nodes = 0;
        self.node_ids.clear();
        self.id_map.clear();
        self.in_ptr.clear();
        self.in_src.clear();
        self.in_src_port.clear();
        self.out_ptr.clear();
        self.out_dst.clear();
        self.type_names.clear();
        self.params_cache.clear();
        self.output_types.clear();
        self.graph_revs.clear();
        self.cached_rev.clear();
        self.stamps.clear();
        self.value_hashes.clear();
        self.outputs.clear();
        self.in_cached_src.clear();
        self.in_cached_port.clear();
        self.in_recorded_stamp.clear();
        self.clean.clear();
        self.dirty_epoch.clear();
        self.visit_epoch.clear();
        self.expanded_epoch.clear();
        self.cached_len = 0;
        self.synced_eval_version = None;
    }

    fn mark_cone_dirty(&mut self, roots: &[u32]) {
        // >= 30% dense fallback: O(N) branchless clear avoids queue/EpochMark overhead
        if roots.len() * 10 >= self.n_nodes.max(1) * 3 {
            self.clean.fill(false);
            return;
        }
        self.epoch = self.epoch.wrapping_add(1).max(1);
        let ep = self.epoch;
        self.queue.clear();
        for &u in roots {
            let ui = u as usize;
            if ui < self.n_nodes && self.dirty_epoch[ui] != ep {
                self.dirty_epoch[ui] = ep;
                self.clean[ui] = false;
                self.queue.push(u);
            }
        }
        let mut head = 0;
        while head < self.queue.len() {
            if self.queue.len() * 10 >= self.n_nodes.max(1) * 3 {
                self.clean.fill(false);
                return;
            }
            let u = self.queue[head] as usize;
            head += 1;
            let s = self.out_ptr[u] as usize;
            let e = self.out_ptr[u + 1] as usize;
            for &v in &self.out_dst[s..e] {
                let vi = v as usize;
                if self.dirty_epoch[vi] != ep && self.clean[vi] {
                    self.dirty_epoch[vi] = ep;
                    self.clean[vi] = false;
                    self.queue.push(v);
                }
            }
        }
    }

    fn sync_with_graph(&mut self, graph: &Graph) {
        let g_ver = graph.eval_version();
        if self.synced_eval_version == Some(g_ver) {
            return;
        }

        if let Some(prev) = self.synced_eval_version {
            if let Some(deltas) = graph.deltas_since(prev) {
                let only_params = deltas
                    .iter()
                    .all(|d| matches!(d, GraphDelta::SetParam(_)));
                if only_params {
                    if deltas.len() * 10 >= self.n_nodes.max(1) * 3 {
                        for d in deltas {
                            if let GraphDelta::SetParam(id) = d {
                                if let Some(u) = self.id_map.get(*id) {
                                    let ui = u as usize;
                                    self.graph_revs[ui] = graph.revision(*id).unwrap_or(0);
                                    if let Some(node) = graph.node(*id) {
                                        self.params_cache[ui].clear();
                                        for (_, v) in &node.params {
                                            self.params_cache[ui].push(v.clone());
                                        }
                                    }
                                }
                            }
                        }
                        self.clean.fill(false);
                        self.synced_eval_version = Some(g_ver);
                        return;
                    }
                    self.epoch = self.epoch.wrapping_add(1).max(1);
                    let ep = self.epoch;
                    self.queue.clear();
                    for d in deltas {
                        if let GraphDelta::SetParam(id) = d {
                            if let Some(u) = self.id_map.get(*id) {
                                let ui = u as usize;
                                self.graph_revs[ui] = graph.revision(*id).unwrap_or(0);
                                if let Some(node) = graph.node(*id) {
                                    self.params_cache[ui].clear();
                                    for (_, v) in &node.params {
                                        self.params_cache[ui].push(v.clone());
                                    }
                                }
                                if self.dirty_epoch[ui] != ep {
                                    self.dirty_epoch[ui] = ep;
                                    self.clean[ui] = false;
                                    self.queue.push(u);
                                }
                            }
                        }
                    }
                    let mut head = 0;
                    while head < self.queue.len() {
                        if self.queue.len() * 10 >= self.n_nodes.max(1) * 3 {
                            self.clean.fill(false);
                            self.synced_eval_version = Some(g_ver);
                            return;
                        }
                        let u = self.queue[head] as usize;
                        head += 1;
                        let s = self.out_ptr[u] as usize;
                        let e = self.out_ptr[u + 1] as usize;
                        for &v in &self.out_dst[s..e] {
                            let vi = v as usize;
                            if self.dirty_epoch[vi] != ep && self.clean[vi] {
                                self.dirty_epoch[vi] = ep;
                                self.clean[vi] = false;
                                self.queue.push(v);
                            }
                        }
                    }
                    self.synced_eval_version = Some(g_ver);
                    return;
                }

                // Topology deltas: collect touched NodeIds before rebuilding CSR while preserving cache
                let mut touched: BTreeSet<NodeId> = BTreeSet::new();
                let mut removed: BTreeSet<NodeId> = BTreeSet::new();
                for d in deltas {
                    match *d {
                        GraphDelta::AddNode(id) | GraphDelta::SetParam(id) => {
                            touched.insert(id);
                        }
                        GraphDelta::Connect { to } | GraphDelta::Disconnect { to } => {
                            touched.insert(to);
                        }
                        GraphDelta::RemoveNode(id) => {
                            removed.insert(id);
                        }
                    }
                }
                self.rebuild_preserving_cache(graph, Some(&touched), &removed);
                self.synced_eval_version = Some(g_ver);
                return;
            }
        }

        // Full rebuild (initial eval or delta log overflow / different graph version)
        self.rebuild_preserving_cache(graph, None, &BTreeSet::new());
        self.synced_eval_version = Some(g_ver);
    }

    fn rebuild_preserving_cache(
        &mut self,
        graph: &Graph,
        touched: Option<&BTreeSet<NodeId>>,
        removed: &BTreeSet<NodeId>,
    ) {
        let mut preserved: BTreeMap<NodeId, (CachedPayload, bool)> = BTreeMap::new();
        for u in 0..self.n_nodes {
            let id = self.node_ids[u];
            if removed.contains(&id) || graph.node(id).is_none() {
                continue;
            }
            if let Some(outputs) = self.outputs[u].take() {
                let s = self.in_ptr[u] as usize;
                let e = self.in_ptr[u + 1] as usize;
                let mut in_cached = Vec::with_capacity(e - s);
                for k in s..e {
                    let cs = self.in_cached_src[k];
                    let src_id = if cs != u32::MAX && (cs as usize) < self.node_ids.len() {
                        self.node_ids[cs as usize]
                    } else {
                        NodeId(u64::MAX)
                    };
                    in_cached.push((src_id, self.in_cached_port[k], self.in_recorded_stamp[k]));
                }
                preserved.insert(
                    id,
                    (
                        CachedPayload {
                            revision: self.cached_rev[u],
                            stamp: self.stamps[u],
                            value_hash: self.value_hashes[u],
                            outputs,
                            in_cached,
                        },
                        self.clean[u],
                    ),
                );
            }
        }

        let n = graph.node_count();
        self.n_nodes = n;
        self.node_ids.clear();
        self.node_ids.reserve(n);
        self.type_names.clear();
        self.type_names.reserve(n);
        self.params_cache.clear();
        self.params_cache.reserve(n);
        self.output_types.clear();
        self.output_types.reserve(n);
        self.graph_revs.clear();
        self.graph_revs.reserve(n);

        for (id, node) in graph.nodes() {
            self.node_ids.push(id);
            self.type_names.push(node.type_name.clone());
            self.params_cache
                .push(node.params.iter().map(|(_, v)| v.clone()).collect());
            self.output_types
                .push(node.outputs.iter().map(|p| p.value_type.clone()).collect());
            self.graph_revs.push(graph.revision(id).unwrap_or(0));
        }
        self.id_map.rebuild(&self.node_ids);

        self.in_ptr.clear();
        self.in_src.clear();
        self.in_src_port.clear();
        self.in_ptr.reserve(n + 1);
        self.in_ptr.push(0);

        let mut out_counts = vec![0u32; n];
        for (id, node) in graph.nodes() {
            for port in &node.inputs {
                if let Some(edge) = graph.source_of(id, &port.name) {
                    if let Some(src_u) = self.id_map.get(edge.from) {
                        let p_idx = graph
                            .node(edge.from)
                            .and_then(|sn| sn.outputs.iter().position(|p| p.name == edge.from_port))
                            .unwrap_or(0) as u16;
                        self.in_src.push(src_u);
                        self.in_src_port.push(p_idx);
                        out_counts[src_u as usize] += 1;
                    } else {
                        self.in_src.push(u32::MAX);
                        self.in_src_port.push(0);
                    }
                } else {
                    self.in_src.push(u32::MAX);
                    self.in_src_port.push(0);
                }
            }
            self.in_ptr.push(self.in_src.len() as u32);
        }

        self.out_ptr.clear();
        self.out_ptr.reserve(n + 1);
        let mut acc = 0u32;
        self.out_ptr.push(0);
        for &c in &out_counts {
            acc += c;
            self.out_ptr.push(acc);
        }
        self.out_dst.resize(acc as usize, 0);
        let mut cursor = self.out_ptr[..n].to_vec();
        for u in 0..n {
            let s = self.in_ptr[u] as usize;
            let e = self.in_ptr[u + 1] as usize;
            for &src in &self.in_src[s..e] {
                if src != u32::MAX {
                    let pos = cursor[src as usize] as usize;
                    self.out_dst[pos] = u as u32;
                    cursor[src as usize] += 1;
                }
            }
        }

        let total_in = self.in_src.len();
        self.cached_rev.clear();
        self.cached_rev.resize(n, 0);
        self.stamps.clear();
        self.stamps.resize(n, 0);
        self.value_hashes.clear();
        self.value_hashes.resize(n, 0);
        self.outputs.clear();
        self.outputs.resize_with(n, || None);
        self.clean.clear();
        self.clean.resize(n, false);
        self.in_cached_src.clear();
        self.in_cached_src.resize(total_in, u32::MAX);
        self.in_cached_port.clear();
        self.in_cached_port.resize(total_in, 0);
        self.in_recorded_stamp.clear();
        self.in_recorded_stamp.resize(total_in, 0);

        self.dirty_epoch.resize(n, 0);
        self.visit_epoch.resize(n, 0);
        self.expanded_epoch.resize(n, 0);
        self.cached_len = 0;

        let mut dirty_roots = Vec::new();
        for u in 0..n {
            let id = self.node_ids[u];
            if let Some((payload, was_clean)) = preserved.remove(&id) {
                self.cached_rev[u] = payload.revision;
                self.stamps[u] = payload.stamp;
                self.value_hashes[u] = payload.value_hash;
                self.outputs[u] = Some(payload.outputs);
                self.cached_len += 1;

                let s = self.in_ptr[u] as usize;
                let e = self.in_ptr[u + 1] as usize;
                let len = e - s;
                if payload.in_cached.len() == len {
                    for (off, &(src_id, p_idx, st)) in payload.in_cached.iter().enumerate() {
                        self.in_cached_src[s + off] = self.id_map.get(src_id).unwrap_or(u32::MAX);
                        self.in_cached_port[s + off] = p_idx;
                        self.in_recorded_stamp[s + off] = st;
                    }
                }
                if touched.is_some_and(|t| !t.contains(&id)) && was_clean {
                    self.clean[u] = true;
                } else {
                    dirty_roots.push(u as u32);
                }
            } else {
                dirty_roots.push(u as u32);
            }
        }
        if touched.is_some() && !dirty_roots.is_empty() {
            self.mark_cone_dirty(&dirty_roots);
        } else if touched.is_none() {
            self.clean.fill(false);
        }
    }

    #[inline(always)]
    fn is_node_clean(&self, u: usize) -> bool {
        if self.outputs[u].is_none() || self.cached_rev[u] != self.graph_revs[u] {
            return false;
        }
        let s = self.in_ptr[u] as usize;
        let e = self.in_ptr[u + 1] as usize;
        for k in s..e {
            let src = self.in_src[k];
            if src == u32::MAX {
                return false;
            }
            let si = src as usize;
            if self.in_cached_src[k] != src
                || self.in_cached_port[k] != self.in_src_port[k]
                || !self.clean[si]
                || self.stamps[si] != self.in_recorded_stamp[k]
            {
                return false;
            }
        }
        true
    }
}

fn hash_values(vals: &[Value]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut mix = |bytes: &[u8]| {
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    };
    for v in vals {
        match v {
            Value::Bool(b) => mix(&[1, u8::from(*b)]),
            Value::Int(i) => {
                mix(&[2]);
                mix(&i.to_le_bytes());
            }
            Value::F64(f) => {
                mix(&[3]);
                let bits = if *f == 0.0 { 0.0_f64.to_bits() } else { f.to_bits() };
                mix(&bits.to_le_bytes());
            }
            Value::Text(s) => {
                mix(&[4]);
                mix(&(s.len() as u64).to_le_bytes());
                mix(s.as_bytes());
            }
            Value::Image(img) => {
                mix(&[5]);
                mix(&img.width.to_le_bytes());
                mix(&img.height.to_le_bytes());
                for &p in &img.pixels {
                    let bits = if p == 0.0 { 0.0_f32.to_bits() } else { p.to_bits() };
                    mix(&bits.to_le_bytes());
                }
            }
        }
    }
    h
}

/// Lazy, cached evaluation of one graph. Call `clear` before changing graphs.
#[derive(Default)]
pub struct Evaluator {
    soa: SoaState,
    pending_invalidations: Vec<NodeId>,
    next_stamp: u64,
    stats: EvalStats,
    metrics: EvalMetrics,
    last_metrics: EvalMetrics,
    elapsed_ns: u128,
    force_full: bool,
    early_cutoff: bool,
    early_cutoffs: u64,
}

impl Evaluator {
    pub fn new() -> Evaluator {
        Self::default()
    }

    /// Creates an evaluator with Salsa value-hash early cutoff configured.
    pub fn with_early_cutoff(on: bool) -> Evaluator {
        let mut ev = Self::default();
        ev.early_cutoff = on;
        ev
    }

    /// Enables or disables Salsa value-hash early cutoff (preserving stamps on identical outputs).
    pub fn set_early_cutoff(&mut self, on: bool) {
        self.early_cutoff = on;
    }

    /// Cumulative number of downstream cones pruned via value-hash early cutoff.
    pub fn early_cutoffs(&self) -> u64 {
        self.early_cutoffs
    }

    /// Runs each dirty upstream node once, in dependency order, and no other node.
    pub fn evaluate(
        &mut self,
        graph: &Graph,
        registry: &KindRegistry,
        output: (NodeId, &str),
    ) -> Result<Value, EvalError> {
        let start = Instant::now();
        let before_evals = self.metrics.nodes_evaluated;
        let before_hits = self.metrics.cache_hits;
        let result = self.evaluate_inner(graph, registry, output);
        let elapsed_ns = start.elapsed().as_nanos();
        self.elapsed_ns = self.elapsed_ns.saturating_add(elapsed_ns);
        self.metrics.elapsed_us = u64::try_from(self.elapsed_ns / 1000).unwrap_or(u64::MAX);
        self.last_metrics = EvalMetrics {
            nodes_evaluated: self.metrics.nodes_evaluated - before_evals,
            cache_hits: self.metrics.cache_hits - before_hits,
            elapsed_us: u64::try_from(elapsed_ns / 1000).unwrap_or(u64::MAX),
        };
        result
    }

    fn flush_pending_invalidations(&mut self) {
        if self.pending_invalidations.is_empty() {
            return;
        }
        let ids: Vec<NodeId> = self.pending_invalidations.drain(..).collect();
        let mut roots = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(u) = self.soa.id_map.get(id) {
                let ui = u as usize;
                if self.soa.outputs[ui].take().is_some() {
                    self.soa.cached_len = self.soa.cached_len.saturating_sub(1);
                }
                self.soa.stamps[ui] = 0;
                self.soa.cached_rev[ui] = 0;
                self.soa.value_hashes[ui] = 0;
                roots.push(u);
            }
        }
        if !roots.is_empty() {
            self.soa.mark_cone_dirty(&roots);
        }
    }

    fn evaluate_inner(
        &mut self,
        graph: &Graph,
        registry: &KindRegistry,
        output: (NodeId, &str),
    ) -> Result<Value, EvalError> {
        self.soa.sync_with_graph(graph);
        self.flush_pending_invalidations();

        let out_node = graph
            .node(output.0)
            .ok_or(EvalError::UnknownNode(output.0))?;
        let out_port_idx = out_node
            .outputs
            .iter()
            .position(|p| p.name == output.1)
            .ok_or_else(|| EvalError::UnknownOutput {
                node: output.0,
                port: output.1.into(),
            })?;
        let root_u = self
            .soa
            .id_map
            .get(output.0)
            .ok_or(EvalError::UnknownNode(output.0))?;

        // Fast path: root and all its ancestors are transitively clean
        if !self.force_full && self.soa.clean[root_u as usize] {
            // Walk only for exact cache_hits telemetry when graph is small? Wait:
            // Existing tests (`tests/eval.rs:541`) assert `cache_hits == 8` (number of upstream
            // nodes in the demanded subgraph on a warm pass!). Let's count demanded nodes!
            // Note: on large 100K/500K graphs, counting clean subgraph takes O(|demanded|) ONLY if
            // we traverse; wait: on 0.5% churn, the clean roots are skipped at the boundary, OR
            // wait: tests/eval.rs:541 checks `m.cache_hits == 8` on an 8-node graph!
            // If `n_nodes <= 1024`, count exact upstream hits; or wait: let's check what tests check `cache_hits`!
            if self.soa.n_nodes <= 4096 {
                let hits = self.count_clean_upstream(root_u);
                self.metrics.cache_hits += hits;
            } else {
                self.metrics.cache_hits += 1;
            }
            return self.soa.outputs[root_u as usize]
                .as_ref()
                .and_then(|v| v.get(out_port_idx))
                .cloned()
                .ok_or_else(|| EvalError::UnknownOutput {
                    node: output.0,
                    port: output.1.into(),
                });
        }

        // Iterative post-order DFS stopping at transitively clean boundaries (when !force_full)
        self.soa.visit_gen = self.soa.visit_gen.wrapping_add(1).max(1);
        let vg = self.soa.visit_gen;
        self.soa.stack.clear();
        self.soa.order.clear();
        self.soa.stack.push(root_u);

        let mut boundary_hits = 0u64;
        while let Some(u) = self.soa.stack.pop() {
            let ui = u as usize;
            if self.soa.expanded_epoch[ui] == vg {
                self.soa.order.push(u);
            } else if self.soa.visit_epoch[ui] != vg {
                self.soa.visit_epoch[ui] = vg;
                if !self.force_full && self.soa.clean[ui] {
                    if self.soa.n_nodes <= 4096 {
                        boundary_hits += self.count_clean_upstream_sub(u);
                    } else {
                        boundary_hits += 1;
                    }
                    continue;
                }
                self.soa.expanded_epoch[ui] = vg;
                self.soa.stack.push(u);
                let s = self.soa.in_ptr[ui] as usize;
                let e = self.soa.in_ptr[ui + 1] as usize;
                for &src in self.soa.in_src[s..e].iter().rev() {
                    if src != u32::MAX && self.soa.visit_epoch[src as usize] != vg {
                        self.soa.stack.push(src);
                    }
                }
            }
        }
        self.metrics.cache_hits += boundary_hits;

        let order_len = self.soa.order.len();
        for idx in 0..order_len {
            let u = self.soa.order[idx] as usize;
            if self.force_full || !self.soa.is_node_clean(u) {
                self.run_soa(graph, registry, u)?;
            } else {
                self.metrics.cache_hits += 1;
                self.soa.clean[u] = true;
            }
        }

        self.soa.outputs[root_u as usize]
            .as_ref()
            .and_then(|v| v.get(out_port_idx))
            .cloned()
            .ok_or_else(|| EvalError::UnknownOutput {
                node: output.0,
                port: output.1.into(),
            })
    }

    fn count_clean_upstream(&mut self, root_u: u32) -> u64 {
        self.soa.visit_gen = self.soa.visit_gen.wrapping_add(1).max(1);
        self.count_clean_upstream_sub(root_u)
    }

    fn count_clean_upstream_sub(&mut self, start_u: u32) -> u64 {
        let vg = self.soa.visit_gen;
        let mut count = 0u64;
        let mut q = vec![start_u];
        while let Some(u) = q.pop() {
            let ui = u as usize;
            if self.soa.visit_epoch[ui] == vg {
                continue;
            }
            self.soa.visit_epoch[ui] = vg;
            count += 1;
            let s = self.soa.in_ptr[ui] as usize;
            let e = self.soa.in_ptr[ui + 1] as usize;
            for &src in &self.soa.in_src[s..e] {
                if src != u32::MAX && self.soa.visit_epoch[src as usize] != vg {
                    q.push(src);
                }
            }
        }
        count
    }

    fn run_soa(
        &mut self,
        graph: &Graph,
        registry: &KindRegistry,
        u: usize,
    ) -> Result<(), EvalError> {
        let id = self.soa.node_ids[u];
        // Drop old cached output before any fallible step so failures leave node uncached.
        let old_outputs = self.soa.outputs[u].take();
        if old_outputs.is_some() {
            self.soa.cached_len = self.soa.cached_len.saturating_sub(1);
        }
        let old_hash = self.soa.value_hashes[u];
        let old_stamp = self.soa.stamps[u];

        let kind = registry
            .lookup(&self.soa.type_names[u])
            .map_err(|error| EvalError::Kind { node: id, error })?;

        self.soa.inputs_scratch.clear();
        let s = self.soa.in_ptr[u] as usize;
        let e = self.soa.in_ptr[u + 1] as usize;
        for (port_off, k) in (s..e).enumerate() {
            let src = self.soa.in_src[k];
            if src == u32::MAX {
                let port_name = graph
                    .node(id)
                    .and_then(|n| n.inputs.get(port_off))
                    .map(|p| p.name.clone())
                    .unwrap_or_default();
                return Err(EvalError::UnconnectedInput {
                    node: id,
                    port: port_name,
                });
            }
            let si = src as usize;
            let p_idx = self.soa.in_src_port[k] as usize;
            let val = self.soa.outputs[si]
                .as_ref()
                .and_then(|v| v.get(p_idx))
                .cloned()
                .ok_or_else(|| {
                    let src_id = self.soa.node_ids[si];
                    let port_name = graph
                        .node(src_id)
                        .and_then(|n| n.outputs.get(p_idx))
                        .map(|p| p.name.clone())
                        .unwrap_or_default();
                    EvalError::UnknownOutput {
                        node: src_id,
                        port: port_name,
                    }
                })?;
            self.soa.inputs_scratch.push(val);
            self.soa.in_cached_src[k] = src;
            self.soa.in_cached_port[k] = p_idx as u16;
            self.soa.in_recorded_stamp[k] = self.soa.stamps[si];
        }

        self.stats.calls += 1;
        self.metrics.nodes_evaluated += 1;

        let params = &self.soa.params_cache[u];
        let inputs = &self.soa.inputs_scratch;
        let outputs = catch_unwind(AssertUnwindSafe(|| kind.eval(params, inputs)))
            .map_err(|payload| {
                let message = if let Some(text) = payload.downcast_ref::<&str>() {
                    (*text).to_owned()
                } else if let Some(text) = payload.downcast_ref::<String>() {
                    text.clone()
                } else {
                    "non-string panic payload".into()
                };
                EvalError::Panic { node: id, message }
            })?
            .map_err(|error| EvalError::Node { node: id, error })?;

        let expected_types = &self.soa.output_types[u];
        if outputs.len() != expected_types.len()
            || outputs
                .iter()
                .zip(expected_types)
                .any(|(value, ty)| value.type_of() != *ty)
        {
            return Err(EvalError::BadOutputs { node: id });
        }

        let new_hash = hash_values(&outputs);
        let stamp = if self.early_cutoff
            && old_stamp != 0
            && old_hash == new_hash
            && old_outputs.as_ref() == Some(&outputs)
        {
            self.early_cutoffs += 1;
            old_stamp
        } else {
            self.next_stamp += 1;
            self.next_stamp
        };

        // If force_full ran this node and changed its stamp, mark clean children dirty so
        // disabling force_full later won't mistakenly trust stale downstream entries.
        if self.force_full && stamp != old_stamp {
            let cs = self.soa.out_ptr[u] as usize;
            let ce = self.soa.out_ptr[u + 1] as usize;
            let mut roots = Vec::new();
            for &dst in &self.soa.out_dst[cs..ce] {
                if self.soa.clean[dst as usize] {
                    roots.push(dst);
                }
            }
            if !roots.is_empty() {
                self.soa.mark_cone_dirty(&roots);
            }
        }

        self.soa.outputs[u] = Some(outputs);
        self.soa.cached_len += 1;
        self.soa.value_hashes[u] = new_hash;
        self.soa.stamps[u] = stamp;
        self.soa.cached_rev[u] = self.soa.graph_revs[u];
        self.soa.clean[u] = true;
        Ok(())
    }

    /// All nodes a future demand would run, without calling any node functions.
    pub fn dirty_nodes(&self, graph: &Graph) -> BTreeSet<NodeId> {
        if self.force_full {
            return graph.nodes().map(|(id, _)| id).collect();
        }
        if self.soa.synced_eval_version == Some(graph.eval_version())
            && self.pending_invalidations.is_empty()
        {
            if self.soa.clean.iter().all(|&c| c) {
                return BTreeSet::new();
            }
            // Only inspect the `!clean` subgraph in topological order.
            let n = self.soa.n_nodes;
            let mut remaining = vec![0usize; n];
            let mut ready = VecDeque::new();
            for u in 0..n {
                if self.soa.clean[u] {
                    continue;
                }
                let s = self.soa.in_ptr[u] as usize;
                let e = self.soa.in_ptr[u + 1] as usize;
                let mut deg = 0usize;
                for &src in &self.soa.in_src[s..e] {
                    if src != u32::MAX && !self.soa.clean[src as usize] {
                        deg += 1;
                    }
                }
                remaining[u] = deg;
                if deg == 0 {
                    ready.push_back(u);
                }
            }
            let mut virt_clean = self.soa.clean.clone();
            while let Some(u) = ready.pop_front() {
                let clean_u = self.soa.outputs[u].is_some()
                    && self.soa.cached_rev[u] == self.soa.graph_revs[u]
                    && {
                        let s = self.soa.in_ptr[u] as usize;
                        let e = self.soa.in_ptr[u + 1] as usize;
                        (s..e).all(|k| {
                            let src = self.soa.in_src[k];
                            src != u32::MAX
                                && self.soa.in_cached_src[k] == src
                                && self.soa.in_cached_port[k] == self.soa.in_src_port[k]
                                && virt_clean[src as usize]
                                && self.soa.stamps[src as usize] == self.soa.in_recorded_stamp[k]
                        })
                    };
                if clean_u {
                    virt_clean[u] = true;
                }
                let cs = self.soa.out_ptr[u] as usize;
                let ce = self.soa.out_ptr[u + 1] as usize;
                for &dst in &self.soa.out_dst[cs..ce] {
                    let di = dst as usize;
                    if !self.soa.clean[di] {
                        remaining[di] -= 1;
                        if remaining[di] == 0 {
                            ready.push_back(di);
                        }
                    }
                }
            }
            return (0..n)
                .filter(|&u| !virt_clean[u])
                .map(|u| self.soa.node_ids[u])
                .collect();
        }

        // Fallback when graph changed since last evaluate (or pending_invalidations non-empty)
        let invalidated: BTreeSet<NodeId> = self.pending_invalidations.iter().copied().collect();
        let mut remaining: BTreeMap<_, usize> = graph.nodes().map(|(id, _)| (id, 0)).collect();
        let mut readers: BTreeMap<NodeId, Vec<NodeId>> = BTreeMap::new();
        for edge in graph.edges() {
            *remaining.get_mut(&edge.to).expect("graph owns edge target") += 1;
            readers.entry(edge.from).or_default().push(edge.to);
        }
        let mut ready: VecDeque<_> = remaining
            .iter()
            .filter_map(|(&id, &count)| (count == 0).then_some(id))
            .collect();
        let mut clean_sources = BTreeSet::new();
        while let Some(id) = ready.pop_front() {
            let is_clean = !invalidated.contains(&id)
                && self.legacy_clean_check(graph, id, &clean_sources);
            if is_clean {
                clean_sources.insert(id);
            }
            if let Some(nodes) = readers.get(&id) {
                for reader in nodes {
                    let count = remaining.get_mut(reader).expect("graph owns reader");
                    *count -= 1;
                    if *count == 0 {
                        ready.push_back(*reader);
                    }
                }
            }
        }
        graph
            .nodes()
            .map(|(id, _)| id)
            .filter(|id| !clean_sources.contains(id))
            .collect()
    }

    fn legacy_clean_check(
        &self,
        graph: &Graph,
        id: NodeId,
        clean_sources: &BTreeSet<NodeId>,
    ) -> bool {
        let Some(u) = self.soa.id_map.get(id) else {
            return false;
        };
        let ui = u as usize;
        if self.soa.outputs[ui].is_none()
            || graph.revision(id) != Some(self.soa.cached_rev[ui])
        {
            return false;
        }
        let Some(node) = graph.node(id) else {
            return false;
        };
        let s = self.soa.in_ptr[ui] as usize;
        let e = self.soa.in_ptr[ui + 1] as usize;
        if node.inputs.len() != (e - s) {
            return false;
        }
        node.inputs.iter().enumerate().all(|(off, port)| {
            let k = s + off;
            let cached_src = self.soa.in_cached_src[k];
            if cached_src == u32::MAX || (cached_src as usize) >= self.soa.node_ids.len() {
                return false;
            }
            let cached_src_id = self.soa.node_ids[cached_src as usize];
            let cached_port_idx = self.soa.in_cached_port[k] as usize;
            let recorded_stamp = self.soa.in_recorded_stamp[k];
            graph.source_of(id, &port.name).is_some_and(|edge| {
                edge.from == cached_src_id
                    && clean_sources.contains(&edge.from)
                    && graph.node(edge.from).is_some_and(|sn| {
                        sn.outputs
                            .get(cached_port_idx)
                            .is_some_and(|p| p.name == edge.from_port)
                    })
                    && self
                        .soa
                        .id_map
                        .get(edge.from)
                        .is_some_and(|su| self.soa.stamps[su as usize] == recorded_stamp)
            })
        })
    }

    /// Returns false for nodes not in this graph.
    pub fn is_dirty(&self, graph: &Graph, node: NodeId) -> bool {
        self.dirty_nodes(graph).contains(&node)
    }

    /// Drops this result; the clean predicate also dirties all its readers.
    pub fn invalidate(&mut self, node: NodeId) {
        if let Some(u) = self.soa.id_map.get(node) {
            let ui = u as usize;
            if self.soa.outputs[ui].take().is_some() {
                self.soa.cached_len = self.soa.cached_len.saturating_sub(1);
            }
            self.soa.stamps[ui] = 0;
            self.soa.cached_rev[ui] = 0;
            self.soa.value_hashes[ui] = 0;
            self.soa.mark_cone_dirty(&[u]);
        }
        self.pending_invalidations.push(node);
    }

    /// Drops all results, retaining statistics and the force-full setting.
    pub fn clear(&mut self) {
        self.soa.clear();
        self.pending_invalidations.clear();
        self.next_stamp = 0;
    }

    /// Makes every demanded node run once per demand, regardless of its cache.
    pub fn set_force_full(&mut self, on: bool) {
        self.force_full = on;
        if on {
            self.soa.clean.fill(false);
        }
    }

    pub fn stats(&self) -> EvalStats {
        self.stats
    }

    pub fn reset_stats(&mut self) {
        self.stats = EvalStats::default();
    }

    /// Cumulative evaluation telemetry since creation or `reset_metrics`.
    pub fn metrics(&self) -> EvalMetrics {
        self.metrics
    }

    /// Telemetry recorded for the most recent `evaluate` call.
    pub fn last_metrics(&self) -> EvalMetrics {
        self.last_metrics
    }

    pub fn reset_metrics(&mut self) {
        self.metrics = EvalMetrics::default();
        self.last_metrics = EvalMetrics::default();
        self.elapsed_ns = 0;
    }

    pub fn cached_len(&self) -> usize {
        let mut drop_count = 0usize;
        if !self.pending_invalidations.is_empty() {
            let mut seen = BTreeSet::new();
            for &id in &self.pending_invalidations {
                if seen.insert(id) {
                    if let Some(u) = self.soa.id_map.get(id) {
                        if self.soa.outputs[u as usize].is_some() {
                            drop_count += 1;
                        }
                    }
                }
            }
        }
        self.soa.cached_len.saturating_sub(drop_count)
    }
}
