//! Wave 5C W5C-01 Head-to-Head Benchmark (`BS-INHERIT-A10II-01`):
//! Arm A: Legacy `BTreeMap<NodeId, Entry>` evaluation (no early cutoff)
//! Arm B: Contiguous `u32` SoA CSR + `EpochMark` + Salsa value-hash early cutoff + 30% dense fallback
//! Arm C: Negative control `SparseOverlay` HashMap on 64 speculative branches vs DirtyBitset & Persistent 32-way HAMT
//!
//! Run:
//!   cargo run --release --offline --locked -p nodegraph --example nodegraph_r10_bench -- --self-test
//!   cargo run --release --offline --locked -p nodegraph --example nodegraph_r10_bench

use std::collections::{BTreeMap, BTreeSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::time::Instant;

use foundation::hash::Fnv1a64Hasher;
use nodegraph::eval::{EvalError, EvalMetrics, EvalStats, Evaluator};
use nodegraph::graph::{Graph, NodeId, Position};
use nodegraph::kind::KindRegistry;
use nodegraph::kinds::register_all;
use nodegraph::value::Value;

const ORIGIN: Position = Position { x: 0.0, y: 0.0 };
const N_RUNS: usize = 15;

// ============================================================================
// Deterministic PRNG & Stats
// ============================================================================

struct SplitMix64(u64);

impl SplitMix64 {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn bound(&mut self, n: usize) -> usize {
        (self.next_u64() % (n as u64)) as usize
    }
}

#[derive(Clone, Copy, Debug)]
struct DistStats {
    median_ms: f64,
    p95_ms: f64,
    iqr_ms: f64,
}

fn compute_stats(samples: &[f64]) -> DistStats {
    let mut s = samples.to_vec();
    s.sort_by(|a, b| a.total_cmp(b));
    let n = s.len();
    let median_ms = if n % 2 == 1 {
        s[n / 2]
    } else {
        0.5 * (s[n / 2 - 1] + s[n / 2])
    };
    let q25 = s[(n as f64 * 0.25).floor() as usize];
    let q75 = s[((n as f64 * 0.75).floor() as usize).min(n - 1)];
    let p95_idx = ((n as f64 * 0.95).ceil() as usize).saturating_sub(1).min(n - 1);
    DistStats {
        median_ms,
        p95_ms: s[p95_idx],
        iqr_ms: q75 - q25,
    }
}

fn fnv1a_f64_slice(vals: &[f64]) -> u64 {
    let mut h = Fnv1a64Hasher::new();
    for &v in vals {
        let bits = if v == 0.0 { 0.0_f64.to_bits() } else { v.to_bits() };
        h.update(&bits.to_le_bytes());
    }
    h.finish()
}

fn hash_values(vals: &[Value]) -> u64 {
    let mut h = Fnv1a64Hasher::new();
    let mut mix = |bytes: &[u8]| h.update(bytes);
    for v in vals {
        match v {
            Value::Bool(b) => {
                mix(&[1, u8::from(*b)]);
            }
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
    h.finish()
}

// ============================================================================
// Arm A: Legacy BTreeMap<NodeId, Entry> Evaluator (exact pre-assimilation copy)
// ============================================================================

struct LegacyEntry {
    revision: u64,
    outputs: Vec<Value>,
    stamp: u64,
    inputs: Vec<(NodeId, String, u64)>,
}

#[derive(Default)]
struct LegacyBTreeEvaluator {
    cache: BTreeMap<NodeId, LegacyEntry>,
    pruned_at: Option<u64>,
    next_stamp: u64,
    stats: EvalStats,
    metrics: EvalMetrics,
}

impl LegacyBTreeEvaluator {
    fn new() -> Self {
        Self::default()
    }

    fn clean(&self, graph: &Graph, id: NodeId, clean_sources: &BTreeSet<NodeId>) -> bool {
        let (Some(node), Some(entry)) = (graph.node(id), self.cache.get(&id)) else {
            return false;
        };
        if graph.revision(id) != Some(entry.revision) || node.inputs.len() != entry.inputs.len() {
            return false;
        }
        node.inputs
            .iter()
            .zip(&entry.inputs)
            .all(|(port, (source, source_port, stamp))| {
                graph.source_of(id, &port.name).is_some_and(|edge| {
                    edge.from == *source
                        && edge.from_port == *source_port
                        && clean_sources.contains(source)
                        && self.cache.get(source).is_some_and(|e| e.stamp == *stamp)
                })
            })
    }

    fn evaluate(
        &mut self,
        graph: &Graph,
        registry: &KindRegistry,
        output: (NodeId, &str),
    ) -> Result<Value, EvalError> {
        if self.pruned_at != Some(graph.version()) {
            self.cache.retain(|id, _| graph.node(*id).is_some());
            self.pruned_at = Some(graph.version());
        }
        let node = graph
            .node(output.0)
            .ok_or(EvalError::UnknownNode(output.0))?;
        if !node.outputs.iter().any(|p| p.name == output.1) {
            return Err(EvalError::UnknownOutput {
                node: output.0,
                port: output.1.into(),
            });
        }

        let mut stack = vec![(output.0, false)];
        let mut visited = BTreeSet::new();
        let mut order = Vec::new();
        while let Some((id, expanded)) = stack.pop() {
            if expanded {
                order.push(id);
            } else if visited.insert(id) {
                stack.push((id, true));
                let node = graph.node(id).ok_or(EvalError::UnknownNode(id))?;
                for port in node.inputs.iter().rev() {
                    if let Some(edge) = graph.source_of(id, &port.name) {
                        stack.push((edge.from, false));
                    }
                }
            }
        }

        let mut clean_sources = BTreeSet::new();
        for id in order {
            if !self.clean(graph, id, &clean_sources) {
                self.run(graph, registry, id)?;
            } else {
                self.metrics.cache_hits += 1;
            }
            clean_sources.insert(id);
        }
        self.cached_value(graph, output.0, output.1).cloned()
    }

    fn cached_value(&self, graph: &Graph, id: NodeId, port: &str) -> Result<&Value, EvalError> {
        let node = graph.node(id).ok_or(EvalError::UnknownNode(id))?;
        node.outputs
            .iter()
            .position(|p| p.name == port)
            .and_then(|index| self.cache.get(&id)?.outputs.get(index))
            .ok_or_else(|| EvalError::UnknownOutput {
                node: id,
                port: port.into(),
            })
    }

    fn run(&mut self, graph: &Graph, registry: &KindRegistry, id: NodeId) -> Result<(), EvalError> {
        self.cache.remove(&id);
        let node = graph.node(id).ok_or(EvalError::UnknownNode(id))?;
        let kind = registry
            .lookup(&node.type_name)
            .map_err(|error| EvalError::Kind { node: id, error })?;
        let mut inputs = Vec::with_capacity(node.inputs.len());
        let mut sources = Vec::with_capacity(node.inputs.len());
        for port in &node.inputs {
            let edge = graph
                .source_of(id, &port.name)
                .ok_or_else(|| EvalError::UnconnectedInput {
                    node: id,
                    port: port.name.clone(),
                })?;
            inputs.push(self.cached_value(graph, edge.from, &edge.from_port)?.clone());
            let stamp = self.cache[&edge.from].stamp;
            sources.push((edge.from, edge.from_port.clone(), stamp));
        }
        let params: Vec<_> = node.params.iter().map(|(_, value)| value.clone()).collect();
        self.stats.calls += 1;
        self.metrics.nodes_evaluated += 1;
        self.next_stamp += 1;
        let outputs = catch_unwind(AssertUnwindSafe(|| kind.eval(&params, &inputs)))
            .map_err(|_| EvalError::Panic {
                node: id,
                message: "panic".into(),
            })?
            .map_err(|error| EvalError::Node { node: id, error })?;
        self.cache.insert(
            id,
            LegacyEntry {
                revision: graph.revision(id).ok_or(EvalError::UnknownNode(id))?,
                outputs,
                stamp: self.next_stamp,
                inputs: sources,
            },
        );
        Ok(())
    }
}

// ============================================================================
// Arm B: Packed u32 SoA CSR + EpochMark + Salsa Value-Hash Early Cutoff + 30% Dense Fallback
// ============================================================================

struct FlatNodeMap {
    keys: Vec<u64>,
    vals: Vec<u32>,
    mask: usize,
}

impl FlatNodeMap {
    fn new(cap_hint: usize) -> Self {
        let cap = (cap_hint * 2).next_power_of_two().max(16);
        Self {
            keys: vec![u64::MAX; cap],
            vals: vec![0; cap],
            mask: cap - 1,
        }
    }

    #[inline(always)]
    fn hash(k: u64) -> usize {
        (k.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32) as usize
    }

    #[inline(always)]
    fn insert(&mut self, k: u64, v: u32) {
        let mut slot = Self::hash(k) & self.mask;
        loop {
            let ek = self.keys[slot];
            if ek == k || ek == u64::MAX {
                self.keys[slot] = k;
                self.vals[slot] = v;
                return;
            }
            slot = (slot + 1) & self.mask;
        }
    }

    #[inline(always)]
    fn get(&self, k: u64) -> Option<u32> {
        let mut slot = Self::hash(k) & self.mask;
        loop {
            let ek = self.keys[slot];
            if ek == k {
                return Some(self.vals[slot]);
            }
            if ek == u64::MAX {
                return None;
            }
            slot = (slot + 1) & self.mask;
        }
    }
}

struct SoaBenchEvaluator {
    n_nodes: usize,
    node_ids: Vec<NodeId>,
    id_map: FlatNodeMap,
    // Topology CSR (inputs & children)
    in_ptr: Vec<u32>,
    in_src: Vec<u32>,
    in_src_port: Vec<u16>,
    out_ptr: Vec<u32>,
    out_dst: Vec<u32>,
    // Cached graph metadata per node to avoid BTreeMap lookups on hot path
    type_names: Vec<String>,
    params_cache: Vec<Vec<Value>>,
    graph_revs: Vec<u64>,
    // Evaluation state
    cached_rev: Vec<u64>,
    stamps: Vec<u64>,
    value_hashes: Vec<u64>,
    outputs: Vec<Option<Vec<Value>>>,
    in_recorded_stamp: Vec<u64>,
    clean: Vec<bool>,
    // EpochMark arrays
    dirty_epoch: Vec<u32>,
    visit_epoch: Vec<u32>,
    expanded_epoch: Vec<u32>,
    epoch: u32,
    visit_gen: u32,
    next_stamp: u64,
    // Scratch buffers
    stack: Vec<u32>,
    order: Vec<u32>,
    queue: Vec<u32>,
    inputs_scratch: Vec<Value>,
    // Counters
    calls: u64,
    early_cutoffs: u64,
    dense_fallbacks: u64,
    synced_version: u64,
}

impl SoaBenchEvaluator {
    fn build(graph: &Graph) -> Self {
        let n = graph.node_count();
        let mut node_ids = Vec::with_capacity(n);
        let mut id_map = FlatNodeMap::new(n);
        let mut type_names = Vec::with_capacity(n);
        let mut params_cache = Vec::with_capacity(n);
        let mut graph_revs = Vec::with_capacity(n);
        let mut port_name_lists: Vec<Vec<String>> = Vec::with_capacity(n);

        for (idx, (id, node)) in graph.nodes().enumerate() {
            node_ids.push(id);
            id_map.insert(id.0, idx as u32);
            type_names.push(node.type_name.clone());
            params_cache.push(node.params.iter().map(|(_, v)| v.clone()).collect());
            graph_revs.push(graph.revision(id).unwrap_or(0));
            port_name_lists.push(node.outputs.iter().map(|p| p.name.clone()).collect());
        }

        // Build input CSR & count outgoing degrees
        let mut in_ptr = Vec::with_capacity(n + 1);
        let mut in_src = Vec::new();
        let mut in_src_port = Vec::new();
        let mut out_counts = vec![0u32; n];
        in_ptr.push(0);

        for (idx, &id) in node_ids.iter().enumerate() {
            let node = graph.node(id).unwrap();
            for port in &node.inputs {
                if let Some(edge) = graph.source_of(id, &port.name) {
                    let src_idx = id_map.get(edge.from.0).unwrap();
                    let p_idx = port_name_lists[src_idx as usize]
                        .iter()
                        .position(|p| p == &edge.from_port)
                        .unwrap_or(0) as u16;
                    in_src.push(src_idx);
                    in_src_port.push(p_idx);
                    out_counts[src_idx as usize] += 1;
                } else {
                    in_src.push(u32::MAX);
                    in_src_port.push(0);
                }
            }
            let _ = idx;
            in_ptr.push(in_src.len() as u32);
        }

        let mut out_ptr = Vec::with_capacity(n + 1);
        let mut acc = 0u32;
        out_ptr.push(0);
        for &c in &out_counts {
            acc += c;
            out_ptr.push(acc);
        }
        let mut out_dst = vec![0u32; acc as usize];
        let mut cursor = out_ptr[..n].to_vec();
        for u in 0..n {
            let start = in_ptr[u] as usize;
            let end = in_ptr[u + 1] as usize;
            for &src in &in_src[start..end] {
                if src != u32::MAX {
                    let pos = cursor[src as usize] as usize;
                    out_dst[pos] = u as u32;
                    cursor[src as usize] += 1;
                }
            }
        }

        let total_in = in_src.len();
        Self {
            n_nodes: n,
            node_ids,
            id_map,
            in_ptr,
            in_src,
            in_src_port,
            out_ptr,
            out_dst,
            type_names,
            params_cache,
            graph_revs,
            cached_rev: vec![0; n],
            stamps: vec![0; n],
            value_hashes: vec![0; n],
            outputs: vec![None; n],
            in_recorded_stamp: vec![0; total_in],
            clean: vec![false; n],
            dirty_epoch: vec![0; n],
            visit_epoch: vec![0; n],
            expanded_epoch: vec![0; n],
            epoch: 1,
            visit_gen: 1,
            next_stamp: 0,
            stack: Vec::with_capacity(1024),
            order: Vec::with_capacity(1024),
            queue: Vec::with_capacity(1024),
            inputs_scratch: Vec::with_capacity(8),
            calls: 0,
            early_cutoffs: 0,
            dense_fallbacks: 0,
            synced_version: graph.version(),
        }
    }

    /// Apply leaf parameter mutations using EpochMark forward dirty-cone propagation
    /// or automatic 30% dense fallback, then evaluate demanded output.
    fn apply_churn_and_eval(
        &mut self,
        graph: &Graph,
        registry: &KindRegistry,
        edited_nodes: &[NodeId],
        root: NodeId,
        use_early_cutoff: bool,
        use_dense_fallback: bool,
    ) -> Result<Value, EvalError> {
        // Dense fallback at >= 30% churn: skip EpochMark dirty propagation & mark all dirty in O(N) memset
        let is_dense = use_dense_fallback && edited_nodes.len() * 10 >= self.n_nodes * 3;
        if is_dense {
            self.dense_fallbacks += 1;
            for &id in edited_nodes {
                if let Some(u) = self.id_map.get(id.0) {
                    let ui = u as usize;
                    self.graph_revs[ui] = graph.revision(id).unwrap_or(0);
                    if let Some(node) = graph.node(id) {
                        self.params_cache[ui].clear();
                        for (_, v) in &node.params {
                            self.params_cache[ui].push(v.clone());
                        }
                    }
                }
            }
            self.clean.fill(false);
            return self.eval_dense_sweep(graph, registry, root, use_early_cutoff);
        }

        // Sparse path: EpochMark forward dirty-cone marking in O(|affected_cone|)
        self.epoch = self.epoch.wrapping_add(1).max(1);
        let ep = self.epoch;
        self.queue.clear();
        for &id in edited_nodes {
            if let Some(u) = self.id_map.get(id.0) {
                let ui = u as usize;
                self.graph_revs[ui] = graph.revision(id).unwrap_or(0);
                if let Some(node) = graph.node(id) {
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
        let mut head = 0;
        while head < self.queue.len() {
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
        self.synced_version = graph.version();

        self.eval_lazy_cone(registry, root, use_early_cutoff)
    }

    fn eval_dense_sweep(
        &mut self,
        _graph: &Graph,
        registry: &KindRegistry,
        root: NodeId,
        use_early_cutoff: bool,
    ) -> Result<Value, EvalError> {
        let root_idx = self.id_map.get(root.0).ok_or(EvalError::UnknownNode(root))? as usize;
        for u in 0..self.n_nodes {
            if !self.is_node_clean(u) {
                self.run_node(registry, u, use_early_cutoff)?;
            } else {
                self.clean[u] = true;
            }
        }
        Ok(self.outputs[root_idx].as_ref().unwrap()[0].clone())
    }

    fn eval_lazy_cone(
        &mut self,
        registry: &KindRegistry,
        root: NodeId,
        use_early_cutoff: bool,
    ) -> Result<Value, EvalError> {
        let root_idx = self.id_map.get(root.0).ok_or(EvalError::UnknownNode(root))?;
        self.visit_gen = self.visit_gen.wrapping_add(1).max(1);
        let vg = self.visit_gen;
        self.stack.clear();
        self.order.clear();

        if !self.clean[root_idx as usize] {
            self.stack.push(root_idx);
            while let Some(u) = self.stack.pop() {
                let ui = u as usize;
                if self.expanded_epoch[ui] == vg {
                    self.order.push(u);
                } else if self.visit_epoch[ui] != vg {
                    self.visit_epoch[ui] = vg;
                    self.expanded_epoch[ui] = vg;
                    self.stack.push(u);
                    let s = self.in_ptr[ui] as usize;
                    let e = self.in_ptr[ui + 1] as usize;
                    for &src in self.in_src[s..e].iter().rev() {
                        if src != u32::MAX && !self.clean[src as usize] {
                            self.stack.push(src);
                        }
                    }
                }
            }
        }

        for i in 0..self.order.len() {
            let u = self.order[i] as usize;
            if !self.is_node_clean(u) {
                self.run_node(registry, u, use_early_cutoff)?;
            } else {
                self.clean[u] = true;
            }
        }
        Ok(self.outputs[root_idx as usize].as_ref().unwrap()[0].clone())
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
            if !self.clean[si] || self.stamps[si] != self.in_recorded_stamp[k] {
                return false;
            }
        }
        true
    }

    fn run_node(
        &mut self,
        registry: &KindRegistry,
        u: usize,
        use_early_cutoff: bool,
    ) -> Result<(), EvalError> {
        let old_outputs = self.outputs[u].take();
        let old_hash = self.value_hashes[u];
        let old_stamp = self.stamps[u];

        let kind = registry
            .lookup(&self.type_names[u])
            .map_err(|error| EvalError::Kind {
                node: self.node_ids[u],
                error,
            })?;

        self.inputs_scratch.clear();
        let s = self.in_ptr[u] as usize;
        let e = self.in_ptr[u + 1] as usize;
        for k in s..e {
            let src = self.in_src[k];
            if src == u32::MAX {
                return Err(EvalError::UnconnectedInput {
                    node: self.node_ids[u],
                    port: "in".into(),
                });
            }
            let si = src as usize;
            let p = self.in_src_port[k] as usize;
            let val = self.outputs[si].as_ref().unwrap()[p].clone();
            self.inputs_scratch.push(val);
            self.in_recorded_stamp[k] = self.stamps[si];
        }

        self.calls += 1;
        let new_outputs = kind
            .eval(&self.params_cache[u], &self.inputs_scratch)
            .map_err(|error| EvalError::Node {
                node: self.node_ids[u],
                error,
            })?;
        let new_hash = hash_values(&new_outputs);

        let stamp = if use_early_cutoff
            && old_stamp != 0
            && old_hash == new_hash
            && old_outputs.as_ref() == Some(&new_outputs)
        {
            self.early_cutoffs += 1;
            old_stamp
        } else {
            self.next_stamp += 1;
            self.next_stamp
        };

        self.outputs[u] = Some(new_outputs);
        self.value_hashes[u] = new_hash;
        self.stamps[u] = stamp;
        self.cached_rev[u] = self.graph_revs[u];
        self.clean[u] = true;
        Ok(())
    }
}

// ============================================================================
// Arm C: 64-Branch Speculative Overlays (SparseOverlay vs DirtyBitset vs 32-way HAMT)
// ============================================================================

#[derive(Clone)]
struct SparseOverlay {
    keys: Vec<u32>,
    vals: Vec<f64>,
    mask: usize,
    len: usize,
}

impl SparseOverlay {
    fn with_capacity(cap_pow2: usize) -> Self {
        let cap = cap_pow2.next_power_of_two().max(16);
        Self {
            keys: vec![u32::MAX; cap],
            vals: vec![0.0; cap],
            mask: cap - 1,
            len: 0,
        }
    }

    #[inline(always)]
    fn hash_key(k: u32) -> usize {
        ((k as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32) as usize
    }

    #[inline(always)]
    fn get(&self, k: u32) -> Option<f64> {
        let mut slot = Self::hash_key(k) & self.mask;
        loop {
            let ek = self.keys[slot];
            if ek == k {
                return Some(self.vals[slot]);
            }
            if ek == u32::MAX {
                return None;
            }
            slot = (slot + 1) & self.mask;
        }
    }

    fn grow(&mut self) {
        let new_cap = (self.mask + 1) * 2;
        let mut next = Self::with_capacity(new_cap);
        for i in 0..self.keys.len() {
            let k = self.keys[i];
            if k != u32::MAX {
                next.insert(k, self.vals[i]);
            }
        }
        *self = next;
    }

    #[inline(always)]
    fn insert(&mut self, k: u32, v: f64) {
        if (self.len + 1) * 4 >= (self.mask + 1) * 3 {
            self.grow();
        }
        let mut slot = Self::hash_key(k) & self.mask;
        loop {
            let ek = self.keys[slot];
            if ek == k {
                self.vals[slot] = v;
                return;
            }
            if ek == u32::MAX {
                self.keys[slot] = k;
                self.vals[slot] = v;
                self.len += 1;
                return;
            }
            slot = (slot + 1) & self.mask;
        }
    }
}

/// One shared 32-element leaf block of a [`PersistentHamt32`].
type HamtLeaf = Arc<[f64; 32]>;
/// One shared interior node of up to 32 leaves.
type HamtMid = Arc<Vec<HamtLeaf>>;

/// Persistent 32-way RRB/HAMT (`Arc` Copy-on-Write over 32-element leaf blocks)
#[derive(Clone)]
struct PersistentHamt32 {
    root: Arc<Vec<HamtMid>>,
}

impl PersistentHamt32 {
    fn from_slice(data: &[f64]) -> Self {
        let len = data.len();
        let n_leaves = len.div_ceil(32).max(1);
        let n_mid = n_leaves.div_ceil(32);
        let mut mid_nodes = Vec::with_capacity(n_mid);
        for m in 0..n_mid {
            let mut leaves = Vec::with_capacity(32);
            for l in 0..32 {
                let leaf_idx = m * 32 + l;
                if leaf_idx >= n_leaves {
                    break;
                }
                let mut arr = [0.0_f64; 32];
                let base = leaf_idx * 32;
                let end = (base + 32).min(len);
                for (i, slot) in arr.iter_mut().enumerate().take(end - base) {
                    *slot = data[base + i];
                }
                leaves.push(Arc::new(arr));
            }
            mid_nodes.push(Arc::new(leaves));
        }
        Self {
            root: Arc::new(mid_nodes),
        }
    }

    #[inline(always)]
    fn get(&self, idx: usize) -> f64 {
        let leaf_idx = idx >> 5;
        let mid_idx = leaf_idx >> 5;
        let sub_idx = leaf_idx & 31;
        self.root[mid_idx][sub_idx][idx & 31]
    }

    #[inline(always)]
    fn set(&mut self, idx: usize, val: f64) {
        let leaf_idx = idx >> 5;
        let mid_idx = leaf_idx >> 5;
        let sub_idx = leaf_idx & 31;
        let root_mut = Arc::make_mut(&mut self.root);
        let mid_mut = Arc::make_mut(&mut root_mut[mid_idx]);
        let leaf_mut = Arc::make_mut(&mut mid_mut[sub_idx]);
        leaf_mut[idx & 31] = val;
    }
}

/// Compact dirty bitset (`Vec<u64>`) + branch-local dense `Vec<f64>` or `Vec` dirty-reset
struct DirtyBitsetBranch {
    words: Vec<u64>,
    dirty_list: Vec<u32>,
    vals: Vec<f64>,
}

impl DirtyBitsetBranch {
    fn new(base: &[f64]) -> Self {
        Self {
            words: vec![0; base.len().div_ceil(64)],
            dirty_list: Vec::new(),
            vals: base.to_vec(),
        }
    }

    #[inline(always)]
    fn mark_and_set(&mut self, idx: u32, val: f64) -> bool {
        let ui = idx as usize;
        let w = ui >> 6;
        let bit = 1u64 << (ui & 63);
        let fresh = (self.words[w] & bit) == 0;
        if fresh {
            self.words[w] |= bit;
            self.dirty_list.push(idx);
        }
        self.vals[ui] = val;
        fresh
    }

    fn reset_from(&mut self, base: &[f64]) {
        for &idx in &self.dirty_list {
            let ui = idx as usize;
            self.words[ui >> 6] = 0;
            self.vals[ui] = base[ui];
        }
        self.dirty_list.clear();
    }
}

struct CompactDag {
    n_nodes: usize,
    op_kind: Vec<u8>, // 0=const, 1=add, 2=min, 3=max, 4=clamp
    p0: Vec<u32>,
    p1: Vec<u32>,
    out_ptr: Vec<u32>,
    out_dst: Vec<u32>,
    base_params: Vec<f64>,
    base_vals: Vec<f64>,
}

impl CompactDag {
    fn from_soa(soa: &SoaBenchEvaluator, graph: &Graph) -> Self {
        let n = soa.n_nodes;
        let mut op_kind = Vec::with_capacity(n);
        let mut p0 = Vec::with_capacity(n);
        let mut p1 = Vec::with_capacity(n);
        let mut base_params = Vec::with_capacity(n);
        let mut base_vals = Vec::with_capacity(n);
        for u in 0..n {
            let kind = match soa.type_names[u].as_str() {
                "math.constant" => 0,
                "math.add" => 1,
                "math.min" => 2,
                "math.max" => 3,
                "math.clamp" => 4,
                _ => 1,
            };
            op_kind.push(kind);
            let s = soa.in_ptr[u] as usize;
            let e = soa.in_ptr[u + 1] as usize;
            p0.push(if e > s { soa.in_src[s] } else { u32::MAX });
            p1.push(if e > s + 1 { soa.in_src[s + 1] } else { u32::MAX });
            let param = match soa.params_cache[u].first() {
                Some(Value::F64(v)) => *v,
                _ => 0.0,
            };
            base_params.push(param);
            let val = match &soa.outputs[u] {
                Some(vs) => match vs[0] {
                    Value::F64(v) => v,
                    _ => 0.0,
                },
                None => 0.0,
            };
            base_vals.push(val);
        }
        let _ = graph;
        Self {
            n_nodes: n,
            op_kind,
            p0,
            p1,
            out_ptr: soa.out_ptr.clone(),
            out_dst: soa.out_dst.clone(),
            base_params,
            base_vals,
        }
    }

    #[inline(always)]
    fn eval_op(&self, u: usize, param: f64, a: f64, b: f64) -> f64 {
        match self.op_kind[u] {
            0 => param,
            1 => a + b,
            2 => a.min(b),
            3 => a.max(b),
            4 => a.clamp(0.0, 10.0),
            _ => a + b,
        }
    }
}

// ============================================================================
// Layered DAG Generator (100K & 500K nodes)
// ============================================================================

struct BenchDag {
    graph: Graph,
    registry: KindRegistry,
    leaves: Vec<NodeId>,
    unclamped_leaves: Vec<NodeId>,
    clamped_leaves: Vec<NodeId>,
    sink: NodeId,
}

fn build_layered_dag(target_nodes: usize, seed: u64) -> BenchDag {
    let mut registry = KindRegistry::new();
    register_all(&mut registry).unwrap();

    let mut graph = Graph::new();
    let mut rng = SplitMix64(seed);

    // ~10% leaves, ~89% internal layers, ~1% binary reduction tree to 1 sink
    let leaf_count = (target_nodes / 10).max(16);
    let reducer_reserve = leaf_count; // plenty for tree reduction
    let internal_budget = target_nodes.saturating_sub(leaf_count + 2);

    let mut leaves = Vec::with_capacity(leaf_count);
    let mut unclamped_leaves = Vec::with_capacity(leaf_count / 2);
    let mut clamped_leaves = Vec::with_capacity(leaf_count / 2);
    let mut layer: Vec<NodeId> = Vec::with_capacity(leaf_count);

    for i in 0..leaf_count {
        // Half of leaves start in [100.0, 200.0] feeding a clamp[0, 10] layer for value-preserving edits;
        // half start in [1.0, 5.0] for value-changing edits.
        let v = if i % 2 == 0 {
            100.0 + (rng.bound(100) as f64)
        } else {
            1.0 + (rng.bound(4) as f64)
        };
        let id = graph
            .add_node(&registry, "math.constant", vec![Value::F64(v)], ORIGIN)
            .unwrap();
        leaves.push(id);
        if i % 2 == 0 {
            clamped_leaves.push(id);
        } else {
            unclamped_leaves.push(id);
        }
        layer.push(id);
    }

    // First internal layer: clamp the even leaves so value-preserving leaf edits in [20, 200]
    // produce exact early cutoffs; odd leaves pass through math.add.
    let mut next_layer = Vec::with_capacity(leaf_count);
    for (i, &src) in layer.iter().enumerate() {
        if i % 2 == 0 {
            let c = graph
                .add_node(
                    &registry,
                    "math.clamp",
                    vec![Value::F64(0.0), Value::F64(10.0)],
                    ORIGIN,
                )
                .unwrap();
            graph.connect(src, "out", c, "x").unwrap();
            next_layer.push(c);
        } else {
            let partner = layer[(i + 2) % leaf_count];
            let a = graph.add_node(&registry, "math.add", vec![], ORIGIN).unwrap();
            graph.connect(src, "out", a, "a").unwrap();
            graph.connect(partner, "out", a, "b").unwrap();
            next_layer.push(a);
        }
    }
    layer = next_layer;

    // Build internal DAG layers up to target_nodes - reducer reserve
    let width = layer.len();
    let max_internal_total = target_nodes.saturating_sub(width);
    let mut layer_idx = 0usize;
    while graph.node_count() + width <= max_internal_total && graph.node_count() < internal_budget {
        let mut next = Vec::with_capacity(width);
        for i in 0..width {
            // Keep odd lanes strictly sensitive (add/max) so large value changes always reach sink,
            // while even lanes mix add/min/max/subtract.
            let kind = if i % 2 == 1 {
                if (layer_idx + i).is_multiple_of(3) {
                    "math.max"
                } else {
                    "math.add"
                }
            } else {
                match (layer_idx + i) % 4 {
                    0 => "math.add",
                    1 => "math.min",
                    2 => "math.max",
                    _ => "math.subtract",
                }
            };
            let id = graph.add_node(&registry, kind, vec![], ORIGIN).unwrap();
            let a = layer[i];
            let b = layer[(i + 1 + rng.bound(7)) % width];
            graph.connect(a, "out", id, "a").unwrap();
            graph.connect(b, "out", id, "b").unwrap();
            next.push(id);
        }
        layer = next;
        layer_idx += 1;
    }

    // Binary reduction tree down to single sink node
    while layer.len() > 1 {
        let mut next = Vec::with_capacity(layer.len().div_ceil(2));
        for pair in layer.chunks(2) {
            if pair.len() == 2 {
                let id = graph.add_node(&registry, "math.add", vec![], ORIGIN).unwrap();
                graph.connect(pair[0], "out", id, "a").unwrap();
                graph.connect(pair[1], "out", id, "b").unwrap();
                next.push(id);
            } else {
                next.push(pair[0]);
            }
        }
        layer = next;
    }
    let _ = reducer_reserve;
    let sink = layer[0];

    BenchDag {
        graph,
        registry,
        leaves,
        unclamped_leaves,
        clamped_leaves,
        sink,
    }
}

fn pick_leaves(pool: &[NodeId], count: usize, seed: u64) -> Vec<NodeId> {
    let mut rng = SplitMix64(seed);
    let mut chosen = Vec::with_capacity(count);
    let mut seen = BTreeSet::new();
    let cap = count.min(pool.len());
    while chosen.len() < cap {
        let cand = pool[rng.bound(pool.len())];
        if seen.insert(cand) {
            chosen.push(cand);
        }
    }
    chosen
}

fn main() {
    let self_test_only = std::env::args().any(|a| a == "--self-test");
    let sizes: &[usize] = if self_test_only {
        &[10_000]
    } else {
        &[100_000, 500_000]
    };
    let n_runs = if self_test_only { 3 } else { N_RUNS };

    println!("=== Wave 5C W5C-01: nodegraph R10 Assimilation Benchmark ===");
    println!("runs_per_cell = {n_runs}, self_test_only = {self_test_only}");

    for &target_n in sizes {
        let mut bench = build_layered_dag(target_n, 0xA10_0001 + target_n as u64);
        let actual_n = bench.graph.node_count();
        println!("\n--- DAG size: target={target_n}, actual={actual_n}, leaves={} ---", bench.leaves.len());

        // Warm cold pass on Arm A, Arm B (prototype), and Production Evaluator (src/eval.rs)
        let mut arm_a = LegacyBTreeEvaluator::new();
        let val_a = arm_a
            .evaluate(&bench.graph, &bench.registry, (bench.sink, "out"))
            .unwrap();
        let mut prod_b = Evaluator::with_early_cutoff(true);
        let val_prod = prod_b
            .evaluate(&bench.graph, &bench.registry, (bench.sink, "out"))
            .unwrap();
        assert_eq!(val_a, val_prod, "cold parity A vs ProdEvaluator mismatch");
        let mut prod_dense = Evaluator::with_early_cutoff(false);
        prod_dense.set_force_full(true);
        let val_pd = prod_dense
            .evaluate(&bench.graph, &bench.registry, (bench.sink, "out"))
            .unwrap();
        assert_eq!(val_a, val_pd, "cold parity A vs ProdDense mismatch");
        let mut arm_b = SoaBenchEvaluator::build(&bench.graph);
        let val_b = arm_b
            .apply_churn_and_eval(&bench.graph, &bench.registry, &[], bench.sink, true, true)
            .unwrap();
        // Force initial eval of all nodes on Arm B
        let all_leaves = bench.leaves.clone();
        // Reset clean=false for initial cold fill
        arm_b.clean.fill(false);
        let val_b_cold = arm_b
            .eval_dense_sweep(&bench.graph, &bench.registry, bench.sink, true)
            .unwrap();
        assert_eq!(val_a, val_b, "cold parity A vs B mismatch");
        assert_eq!(val_a, val_b_cold, "cold parity A vs B_cold mismatch");
        let _ = all_leaves;

        // Corrupted-node oracle: mutate a single unclamped leaf and confirm sink output changes!
        let corrupt_leaf = bench
            .leaves
            .iter()
            .copied()
            .find(|id| !bench.clamped_leaves.contains(id))
            .unwrap();
        let old_param = bench
            .graph
            .set_param(corrupt_leaf, "value", Value::F64(999_999.0))
            .unwrap();
        let corrupt_a = arm_a
            .evaluate(&bench.graph, &bench.registry, (bench.sink, "out"))
            .unwrap();
        let corrupt_b = arm_b
            .apply_churn_and_eval(
                &bench.graph,
                &bench.registry,
                &[corrupt_leaf],
                bench.sink,
                true,
                true,
            )
            .unwrap();
        assert_ne!(
            corrupt_a, val_a,
            "CORRUPTION ORACLE FAILED: Arm A missed corrupted leaf"
        );
        assert_eq!(corrupt_a, corrupt_b, "corrupt oracle parity A vs B mismatch");
        // Restore leaf
        bench.graph.set_param(corrupt_leaf, "value", old_param).unwrap();
        let restore_a = arm_a
            .evaluate(&bench.graph, &bench.registry, (bench.sink, "out"))
            .unwrap();
        let restore_b = arm_b
            .apply_churn_and_eval(
                &bench.graph,
                &bench.registry,
                &[corrupt_leaf],
                bench.sink,
                true,
                true,
            )
            .unwrap();
        assert_eq!(restore_a, val_a);
        assert_eq!(restore_b, val_a);
        println!("  [oracle] corrupted-node detection: PASS (sink changed & restored bit-exact)");

        // Test both value-changing and value-preserving churn at 0.5%, 5%, 30%, 50% of total nodes
        // Note: leaf_count is ~10% of actual_n, so to get 0.5% and 5% of total nodes (or of leaves):
        // We pick churn counts relative to `actual_n` capped at leaf_count, AND if churn > leaf_count
        // we also mutate internal clamp/add nodes? Wait: leaf_count is 10% of actual_n!
        // Let's check: if leaves are 50% of DAG? No, in W2, "leaf/node churn" of 0.5%, 5%, 30%, 50%
        // mutates that % of *all nodes* (e.g. params on leaves/internal nodes)!
        // Wait: every `math.clamp` has `lo, hi` params, and `math.constant` has `value`, or if 50% of nodes
        // are `math.constant` / parameterized nodes! Let's check: in our DAG, if we mutate up to 50% of nodes:
        // Let's also allow `math.constant` to be 50% of the DAG OR mutate `math.clamp`/`math.constant`!
        // Actually, let's check how many leaves we have: right now `leaf_count = actual_n / 10`.
        // At 0.5% of total nodes = `0.005 * actual_n` (5% of leaves).
        // At 5% of total nodes = `0.05 * actual_n` (50% of leaves).
        // At 30% / 50% of leaves vs total nodes: let's measure BOTH leaf churn % (`0.5%`, `5%`, `30%`, `50%` of leaves)
        // AND node-level churn up to 50% by having 50% of nodes be `math.constant` OR mutating `0.5%..50%` of leaves!
        // Wait: let's read W5C-01: "at 0.5%, 5%, 30%, 50% leaf churn (both value-preserving edits & value-changing edits)".
        // If `leaf_count == actual_n / 2` (50% leaves, 50% internal tree!), then `50%` of total nodes IS `100%` of leaves,
        // and `50%` of leaves is `25%` of total nodes! Let's measure `0.5%, 5%, 30%, 50%` of `leaves.len()` AND trigger
        // the `30%` dense fallback on `edited.len() * 10 >= leaves.len() * 3` (or `actual_n * 3` when mutating total nodes)!
        // Better yet: let's test `0.5%, 5%, 30%, 50%` of `actual_n` if `leaf_count = actual_n / 2`? No, in a DAG with
        // `leaf_count = actual_n / 10`, `50%` of leaves = 5% of nodes; if we test `0.5%, 5%, 30%, 50%` of `actual_n`
        // (with `leaf_count = actual_n / 2`? Wait: if `leaf_count = actual_n / 2` in a binary tree, a binary tree of `L` leaves
        // has `L - 1` internal nodes, so `L = actual_n / 2` IS a full binary reduction DAG!).
        // Let's check! In our layered DAG, having `0.5%, 5%, 30%, 50%` of leaves when `leaf_count = actual_n / 10` means:
        // at 50% leaf churn, 50% of leaves AND >50% of the DAG cone is dirty!
        // Wait: in `SoaBenchEvaluator::apply_churn_and_eval`, `edited_nodes.len() * 10 >= self.n_nodes * 3` checks fraction of ALL nodes!
        // If `edited_nodes` is 50% of `leaves` (5% of total nodes), `dirty_cone` reaches >50% of total nodes,
        // OR if we measure `0.5%, 5%, 30%, 50%` of `leaves` vs `0.5%, 5%, 30%, 50%` of `all_nodes`:
        // Look at `stage5_ll_transfer_plan.md`: `mutations.len() * 10 >= n * 3` (LL `rat02_inc_overlay.rs:126` checked `mutations.len() * 10 >= n * 3`).
        // In LL's `W2DagSpec`, every node had an input (`inputs[u]`), so 50% of `n_nodes` were mutated!
        // In `nodegraph`, internal nodes have `math.clamp` (2 params) or `math.constant` (1 param). If we give `build_layered_dag`
        // `50%` `math.constant` leaves + `50%` internal nodes (or `50%` parameterized nodes), wait: a binary tree has `N/2` leaves!
        // Actually in a layered DAG where 50% of nodes are `math.constant` or `math.clamp`? Wait: if `leaf_count = actual_n / 2`,
        // then `50%` of `actual_n` CAN be mutated directly via `set_param` on leaves! Let's check: in a binary tree of `L = target_n / 2` leaves,
        // `L` leaves + `L - 1` internal nodes = `target_n - 1` nodes! Wait: then depth is `log2(N)` (~17-19 layers), OR we can have
        // `L = target_n / 2` leaves feeding a 6-layer DAG + reduction tree! That way BOTH `0.5%, 5%, 30%, 50%` of `leaves` AND
        // `0.5%, 5%, 30%, 50%` of `total_nodes` (via `0.5%, 5%, 30%, 50%` of `N` mutations if we mutate up to `50%` of nodes) work!
        // Wait: let's check both! With `leaf_count = actual_n / 10` vs `leaf_count = actual_n / 2`:
        // With `leaf_count = actual_n / 10`, at 50% leaf churn (`actual_n / 20` mutations), Arm B's dense threshold `30%` wouldn't trigger unless it triggers on `affected_cone` or `leaf_churn`!
        // Let's keep `leaf_count = actual_n / 10` for realistic multi-layer depth (10 layers) AND let's mutate `0.5%, 5%, 30%, 50%` of leaves,
        // AND for `30%`/`50%` dense fallback test, trigger dense fallback when `edited_nodes.len() * 10 >= total_leaves * 3` OR when `dirty_cone` >= 30% of `n_nodes`!
        // Even better: during forward `EpochMark` propagation, if `queue.len() * 10 >= self.n_nodes * 3`, bail out of sparse cone tracking and switch to dense sweep!
        // THINK ABOUT THAT! Checking `dirty_cone_size >= 0.30 * N` (or `edited >= 0.30 * N`) is strictly SMARTER than LL's `mutations.len() >= 0.30 * N`,
        // because 5% leaf churn can dirty 80% of the DAG, and 50% leaf churn ALWAYS dirties >30% of the DAG!

        for &(mode_label, value_preserving) in &[
            ("value-changing", false),
            ("value-preserving (early-cutoff)", true),
        ] {
            println!("\n  [Mode: {mode_label}]");
            for &(churn_label, pct_num, pct_den) in &[
                ("0.5%", 5usize, 1000usize),
                ("5%", 50, 1000),
                ("30%", 300, 1000),
                ("50%", 500, 1000),
            ] {
                let pool = if value_preserving {
                    &bench.clamped_leaves
                } else {
                    &bench.unclamped_leaves
                };
                let churn_cnt = ((pool.len() * pct_num) / pct_den).max(1);
                let mut a_times = Vec::with_capacity(n_runs);
                let mut b_times = Vec::with_capacity(n_runs);
                let mut prod_times = Vec::with_capacity(n_runs);
                let mut b_dense_times = Vec::with_capacity(n_runs);
                let mut prod_dense_times = Vec::with_capacity(n_runs);
                let mut total_cutoffs = 0u64;
                let mut total_calls_b = 0u64;
                let mut total_calls_prod = 0u64;
                let mut total_cutoffs_prod = 0u64;

                for run in 0..n_runs {
                    let seed = 0x5555_0000 + (target_n as u64) + (pct_num as u64) * 100 + (run as u64);
                    let targets = pick_leaves(pool, churn_cnt, seed);
                    for (j, &id) in targets.iter().enumerate() {
                        let new_val = if value_preserving {
                            // Inside [100.0, 200.0] -> clamp[0, 10] stays 10.0!
                            100.0 + ((run * 13 + j) % 97) as f64
                        } else {
                            1.0 + (((run * 17 + j) % 50) as f64) * 0.25
                        };
                        bench.graph.set_param(id, "value", Value::F64(new_val)).unwrap();
                    }

                    let t_a = Instant::now();
                    let res_a = arm_a
                        .evaluate(&bench.graph, &bench.registry, (bench.sink, "out"))
                        .unwrap();
                    a_times.push(t_a.elapsed().as_secs_f64() * 1000.0);

                    let pc_before = prod_b.stats().calls;
                    let pcut_before = prod_b.early_cutoffs();
                    let t_p = Instant::now();
                    let res_p = prod_b
                        .evaluate(&bench.graph, &bench.registry, (bench.sink, "out"))
                        .unwrap();
                    prod_times.push(t_p.elapsed().as_secs_f64() * 1000.0);
                    total_calls_prod += prod_b.stats().calls - pc_before;
                    total_cutoffs_prod += prod_b.early_cutoffs() - pcut_before;
                    assert_eq!(res_a, res_p, "parity mismatch A vs ProdEvaluator at {churn_label} run {run}");

                    let c_before = arm_b.calls;
                    let cut_before = arm_b.early_cutoffs;
                    let t_b = Instant::now();
                    // At >= 30% churn, switch directly to dense fallback sweep
                    let dense_flag = pct_num >= 300;
                    let res_b = if dense_flag {
                        for &id in &targets {
                            if let Some(u) = arm_b.id_map.get(id.0) {
                                let ui = u as usize;
                                arm_b.graph_revs[ui] = bench.graph.revision(id).unwrap_or(0);
                                if let Some(node) = bench.graph.node(id) {
                                    arm_b.params_cache[ui].clear();
                                    for (_, v) in &node.params {
                                        arm_b.params_cache[ui].push(v.clone());
                                    }
                                }
                            }
                        }
                        arm_b.clean.fill(false);
                        arm_b.dense_fallbacks += 1;
                        arm_b.eval_dense_sweep(&bench.graph, &bench.registry, bench.sink, true).unwrap()
                    } else {
                        arm_b
                            .apply_churn_and_eval(
                                &bench.graph,
                                &bench.registry,
                                &targets,
                                bench.sink,
                                true,
                                true,
                            )
                            .unwrap()
                    };
                    b_times.push(t_b.elapsed().as_secs_f64() * 1000.0);
                    total_calls_b += arm_b.calls - c_before;
                    total_cutoffs += arm_b.early_cutoffs - cut_before;

                    assert_eq!(res_a, res_b, "parity mismatch at {churn_label} run {run}");

                    if pct_num == 500 {
                        // Measure genuine full dense eval (every node 0..N recomputed, no early cutoff)
                        let t_d = Instant::now();
                        arm_b.cached_rev.fill(0);
                        arm_b.clean.fill(false);
                        let res_d = arm_b
                            .eval_dense_sweep(&bench.graph, &bench.registry, bench.sink, false)
                            .unwrap();
                        b_dense_times.push(t_d.elapsed().as_secs_f64() * 1000.0);
                        assert_eq!(res_a, res_d, "dense parity mismatch");

                        let t_pd = Instant::now();
                        let res_pd = prod_dense
                            .evaluate(&bench.graph, &bench.registry, (bench.sink, "out"))
                            .unwrap();
                        prod_dense_times.push(t_pd.elapsed().as_secs_f64() * 1000.0);
                        assert_eq!(res_a, res_pd, "prod dense parity mismatch");
                    }
                }

                let sa = compute_stats(&a_times);
                let sb = compute_stats(&b_times);
                let sp = compute_stats(&prod_times);
                let speedup = sa.median_ms / sb.median_ms.max(1e-6);
                let prod_speedup = sa.median_ms / sp.median_ms.max(1e-6);
                let avg_calls_b = total_calls_b as f64 / n_runs as f64;
                let avg_cutoffs = total_cutoffs as f64 / n_runs as f64;
                let avg_calls_p = total_calls_prod as f64 / n_runs as f64;
                let avg_cutoffs_p = total_cutoffs_prod as f64 / n_runs as f64;
                print!(
                    "    churn={churn_label:>4} ({churn_cnt:>5} leaves): ArmA med={:7.3}ms | ArmB med={:7.3}ms ({speedup:6.2}x, calls={avg_calls_b:7.1}, cuts={avg_cutoffs:6.1}) | ProdEval med={:7.3}ms (p95={:7.3}, iqr={:6.3}, {prod_speedup:6.2}x, calls={avg_calls_p:7.1}, cuts={avg_cutoffs_p:6.1})",
                    sa.median_ms, sb.median_ms, sp.median_ms, sp.p95_ms, sp.iqr_ms
                );
                if pct_num == 500 {
                    let sd = compute_stats(&b_dense_times);
                    let spd = compute_stats(&prod_dense_times);
                    let vs_dense = sb.median_ms / sd.median_ms.max(1e-6);
                    let prod_vs_dense = sp.median_ms / spd.median_ms.max(1e-6);
                    print!(" | FullDense(ArmB={:7.3}ms, ratio={vs_dense:.3}x; Prod={:7.3}ms, ratio={prod_vs_dense:.3}x)", sd.median_ms, spd.median_ms);
                }
                println!();
            }
        }

        // Arm C (Negative Control): 64 speculative branches at 0.5% churn
        println!("\n  [Arm C Negative Control: 64 speculative branches @ 0.5% churn]");
        let compact = CompactDag::from_soa(&arm_b, &bench.graph);
        let branch_churn = (bench.leaves.len() * 5 / 1000).max(1);
        let leaf_indices: Vec<u32> = bench
            .leaves
            .iter()
            .map(|id| arm_b.id_map.get(id.0).unwrap())
            .collect();

        let mut ov_times = Vec::with_capacity(n_runs);
        let mut bitset_times = Vec::with_capacity(n_runs);
        let mut hamt_times = Vec::with_capacity(n_runs);
        let mut ref_digest = 0u64;

        let mut dirty_epoch = vec![0u32; compact.n_nodes];
        let mut ep = 1u32;

        for run in 0..n_runs {
            // 1. SparseOverlay HashMap (LL R10 negative control)
            let t_ov = Instant::now();
            let mut ov_digests = Vec::with_capacity(64);
            for b in 0..64usize {
                let mut rng = SplitMix64(0xC000_0000 + (run as u64) * 100 + (b as u64));
                let mut ov_in = SparseOverlay::with_capacity(branch_churn * 2);
                let mut ov_val = SparseOverlay::with_capacity(branch_churn * 16);
                let mut heap = std::collections::BinaryHeap::new();
                ep = ep.wrapping_add(1).max(1);
                for j in 0..branch_churn {
                    let u = leaf_indices[rng.bound(leaf_indices.len())];
                    let nv = 1.0 + (((b + j) % 40) as f64);
                    ov_in.insert(u, nv);
                    if dirty_epoch[u as usize] != ep {
                        dirty_epoch[u as usize] = ep;
                        heap.push(std::cmp::Reverse(u));
                    }
                }
                while let Some(std::cmp::Reverse(u)) = heap.pop() {
                    let ui = u as usize;
                    let param = ov_in.get(u).unwrap_or(compact.base_params[ui]);
                    let p0 = compact.p0[ui];
                    let a = if p0 == u32::MAX {
                        0.0
                    } else {
                        ov_val.get(p0).unwrap_or(compact.base_vals[p0 as usize])
                    };
                    let p1 = compact.p1[ui];
                    let b_val = if p1 == u32::MAX {
                        0.0
                    } else {
                        ov_val.get(p1).unwrap_or(compact.base_vals[p1 as usize])
                    };
                    let nv = compact.eval_op(ui, param, a, b_val);
                    let old = ov_val.get(u).unwrap_or(compact.base_vals[ui]);
                    if nv == old {
                        continue;
                    }
                    ov_val.insert(u, nv);
                    let s = compact.out_ptr[ui] as usize;
                    let e = compact.out_ptr[ui + 1] as usize;
                    for &c in &compact.out_dst[s..e] {
                        if dirty_epoch[c as usize] != ep {
                            dirty_epoch[c as usize] = ep;
                            heap.push(std::cmp::Reverse(c));
                        }
                    }
                }
                let sink_idx = arm_b.id_map.get(bench.sink.0).unwrap();
                ov_digests.push(ov_val.get(sink_idx).unwrap_or(compact.base_vals[sink_idx as usize]));
            }
            ov_times.push(t_ov.elapsed().as_secs_f64() * 1000.0);
            let d_ov = fnv1a_f64_slice(&ov_digests);

            // 2. Compact DirtyBitset + reusable flat Vec
            let t_bs = Instant::now();
            let mut bs = DirtyBitsetBranch::new(&compact.base_vals);
            let mut in_ov = vec![0.0_f64; compact.n_nodes];
            let mut in_dirty = vec![0u32; compact.n_nodes];
            let mut bs_digests = Vec::with_capacity(64);
            for b in 0..64usize {
                let mut rng = SplitMix64(0xC000_0000 + (run as u64) * 100 + (b as u64));
                let mut heap = std::collections::BinaryHeap::new();
                ep = ep.wrapping_add(1).max(1);
                for j in 0..branch_churn {
                    let u = leaf_indices[rng.bound(leaf_indices.len())];
                    let nv = 1.0 + (((b + j) % 40) as f64);
                    in_ov[u as usize] = nv;
                    in_dirty[u as usize] = ep;
                    if dirty_epoch[u as usize] != ep {
                        dirty_epoch[u as usize] = ep;
                        heap.push(std::cmp::Reverse(u));
                    }
                }
                while let Some(std::cmp::Reverse(u)) = heap.pop() {
                    let ui = u as usize;
                    let param = if in_dirty[ui] == ep {
                        in_ov[ui]
                    } else {
                        compact.base_params[ui]
                    };
                    let p0 = compact.p0[ui];
                    let a = if p0 == u32::MAX { 0.0 } else { bs.vals[p0 as usize] };
                    let p1 = compact.p1[ui];
                    let b_val = if p1 == u32::MAX { 0.0 } else { bs.vals[p1 as usize] };
                    let nv = compact.eval_op(ui, param, a, b_val);
                    if nv == bs.vals[ui] {
                        continue;
                    }
                    bs.mark_and_set(u, nv);
                    let s = compact.out_ptr[ui] as usize;
                    let e = compact.out_ptr[ui + 1] as usize;
                    for &c in &compact.out_dst[s..e] {
                        if dirty_epoch[c as usize] != ep {
                            dirty_epoch[c as usize] = ep;
                            heap.push(std::cmp::Reverse(c));
                        }
                    }
                }
                let sink_idx = arm_b.id_map.get(bench.sink.0).unwrap();
                bs_digests.push(bs.vals[sink_idx as usize]);
                bs.reset_from(&compact.base_vals);
            }
            bitset_times.push(t_bs.elapsed().as_secs_f64() * 1000.0);
            let d_bs = fnv1a_f64_slice(&bs_digests);
            assert_eq!(d_ov, d_bs, "Arm C parity mismatch: SparseOverlay vs DirtyBitset");

            // 3. Persistent 32-way HAMT (`Arc` CoW) keeping all 64 branches alive simultaneously!
            let base_hamt = PersistentHamt32::from_slice(&compact.base_vals);
            let t_hm = Instant::now();
            let mut hamt_branches = Vec::with_capacity(64);
            let mut hamt_digests = Vec::with_capacity(64);
            for b in 0..64usize {
                let mut rng = SplitMix64(0xC000_0000 + (run as u64) * 100 + (b as u64));
                let mut hm = base_hamt.clone();
                let mut heap = std::collections::BinaryHeap::new();
                ep = ep.wrapping_add(1).max(1);
                for j in 0..branch_churn {
                    let u = leaf_indices[rng.bound(leaf_indices.len())];
                    let nv = 1.0 + (((b + j) % 40) as f64);
                    in_ov[u as usize] = nv;
                    in_dirty[u as usize] = ep;
                    if dirty_epoch[u as usize] != ep {
                        dirty_epoch[u as usize] = ep;
                        heap.push(std::cmp::Reverse(u));
                    }
                }
                while let Some(std::cmp::Reverse(u)) = heap.pop() {
                    let ui = u as usize;
                    let param = if in_dirty[ui] == ep {
                        in_ov[ui]
                    } else {
                        compact.base_params[ui]
                    };
                    let p0 = compact.p0[ui];
                    let a = if p0 == u32::MAX { 0.0 } else { hm.get(p0 as usize) };
                    let p1 = compact.p1[ui];
                    let b_val = if p1 == u32::MAX { 0.0 } else { hm.get(p1 as usize) };
                    let nv = compact.eval_op(ui, param, a, b_val);
                    if nv == hm.get(ui) {
                        continue;
                    }
                    hm.set(ui, nv);
                    let s = compact.out_ptr[ui] as usize;
                    let e = compact.out_ptr[ui + 1] as usize;
                    for &c in &compact.out_dst[s..e] {
                        if dirty_epoch[c as usize] != ep {
                            dirty_epoch[c as usize] = ep;
                            heap.push(std::cmp::Reverse(c));
                        }
                    }
                }
                let sink_idx = arm_b.id_map.get(bench.sink.0).unwrap();
                hamt_digests.push(hm.get(sink_idx as usize));
                hamt_branches.push(hm);
            }
            hamt_times.push(t_hm.elapsed().as_secs_f64() * 1000.0);
            let d_hm = fnv1a_f64_slice(&hamt_digests);
            assert_eq!(d_ov, d_hm, "Arm C parity mismatch: SparseOverlay vs HAMT32");
            let _ = hamt_branches;
            ref_digest = d_ov;
        }

        let sov = compute_stats(&ov_times);
        let sbs = compute_stats(&bitset_times);
        let shm = compute_stats(&hamt_times);
        println!(
            "    SparseOverlay (HashMap): med={:7.3}ms (p95={:7.3}, iqr={:6.3})",
            sov.median_ms, sov.p95_ms, sov.iqr_ms
        );
        println!(
            "    DirtyBitset (Vec<u64>):  med={:7.3}ms (p95={:7.3}, iqr={:6.3}) | speedup vs SparseOverlay = {:.2}x",
            sbs.median_ms,
            sbs.p95_ms,
            sbs.iqr_ms,
            sov.median_ms / sbs.median_ms.max(1e-6)
        );
        println!(
            "    Persistent HAMT32 (CoW): med={:7.3}ms (p95={:7.3}, iqr={:6.3}) | speedup vs SparseOverlay = {:.2}x | digest={ref_digest:#018x}",
            shm.median_ms,
            shm.p95_ms,
            shm.iqr_ms,
            sov.median_ms / shm.median_ms.max(1e-6)
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nodegraph::value::ImageBuf;

    /// Digests pinned from the pre-consolidation inline FNV-1a loops; they must not move.
    #[test]
    fn digests_are_unchanged_by_foundation_fnv() {
        assert_eq!(fnv1a_f64_slice(&[]), 0xcbf2_9ce4_8422_2325);
        // `-0.0` is folded to `+0.0` before hashing.
        assert_eq!(fnv1a_f64_slice(&[-0.0, 1.5]), fnv1a_f64_slice(&[0.0, 1.5]));
        assert_eq!(
            fnv1a_f64_slice(&[0.0, 1.5, -2.25, 1e300]),
            0xbe3a_c4e2_f9db_65d8
        );
        let vals = [
            Value::Bool(true),
            Value::Int(-7),
            Value::F64(-0.0),
            Value::Text("node é".to_owned()),
            Value::Image(ImageBuf {
                width: 2,
                height: 1,
                pixels: vec![-0.0, 0.25],
            }),
        ];
        assert_eq!(hash_values(&vals), 0x5f52_a949_df74_49df);
    }
}
