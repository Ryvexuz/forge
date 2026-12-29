//! Automatic plugin delay compensation (PDC) for `MixerGraph` routing.
//!
//! [`plan_delay_compensation`] computes, from per-node processing latencies, the
//! exact longest-path arrival latency of every node, the delay each edge needs so
//! that all inputs of a node line up, and the pad each Master needs so that every
//! Master reaches the output with the same total latency.
//! [`DelayCompensatedRunner`] executes such a plan block by block with
//! pre-allocated scratch blocks and interleaved circular delay lines, without
//! heap allocations in [`DelayCompensatedRunner::evaluate_in_place`].

use crate::block::Block;
use crate::graph::{MixerGraph, NodeId, NodeKind};
use crate::processor::DspError;

/// One routing edge and the delay (in frames) inserted on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompensatedEdge {
    pub from: NodeId,
    pub to: NodeId,
    /// Frames of delay applied to `from`'s output before it is summed into `to`.
    pub delay: usize,
}

/// Delay compensation for one graph and one set of node latencies (all in frames).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DelayCompensationPlan {
    order: Vec<NodeId>,
    node_latencies: Vec<usize>,
    arrival: Vec<usize>,
    /// Incoming edges grouped by destination node, in graph insertion order.
    edges: Vec<CompensatedEdge>,
    /// `edges[edge_start[v]..edge_start[v + 1]]` are the incoming edges of `v`.
    edge_start: Vec<usize>,
    masters: Vec<NodeId>,
    master_pads: Vec<usize>,
    total_latency: usize,
}

fn overflow(what: &str) -> DspError {
    DspError::InvalidConfig(format!("delay compensation overflows usize ({what})"))
}

/// Builds the delay compensation plan for `graph` given each node's latency in frames.
///
/// `arrival[v] = max(arrival[u] + latency[u])` over incoming `u` (0 for sources),
/// `edge_delay(u -> v) = arrival[v] - (arrival[u] + latency[u])`,
/// `total_latency = max(arrival[m] + latency[m])` over Masters `m`, and
/// `master_pad[m] = total_latency - (arrival[m] + latency[m])`.
pub fn plan_delay_compensation(
    graph: &MixerGraph,
    node_latencies: &[usize],
) -> Result<DelayCompensationPlan, DspError> {
    let n = graph.node_count();
    if node_latencies.len() != n {
        return Err(DspError::InvalidConfig(format!(
            "node latency slice length ({}) must equal node count ({n})",
            node_latencies.len()
        )));
    }
    let order = graph.eval_order()?;
    let masters: Vec<NodeId> = (0..n)
        .filter(|&id| graph.node_kind(id) == Some(NodeKind::Master))
        .collect();
    if masters.is_empty() {
        return Err(DspError::InvalidConfig(
            "MixerGraph has no Master node".into(),
        ));
    }

    // Output latency of a node = its input arrival plus its own processing latency.
    let mut arrival = vec![0usize; n];
    for &v in &order {
        let mut latest = 0usize;
        for &u in graph.incoming_of(v) {
            let out = arrival[u]
                .checked_add(node_latencies[u])
                .ok_or_else(|| overflow("node output latency"))?;
            latest = latest.max(out);
        }
        arrival[v] = latest;
    }

    let mut edges = Vec::new();
    let mut edge_start = Vec::with_capacity(n + 1);
    for v in 0..n {
        edge_start.push(edges.len());
        for &u in graph.incoming_of(v) {
            // Cannot overflow: checked above while computing `arrival`.
            let out = arrival[u] + node_latencies[u];
            edges.push(CompensatedEdge {
                from: u,
                to: v,
                delay: arrival[v] - out,
            });
        }
    }
    edge_start.push(edges.len());

    let mut master_outs = Vec::with_capacity(masters.len());
    for &m in &masters {
        master_outs.push(
            arrival[m]
                .checked_add(node_latencies[m])
                .ok_or_else(|| overflow("master output latency"))?,
        );
    }
    let total_latency = master_outs.iter().copied().max().unwrap_or(0);
    let master_pads = master_outs.iter().map(|&out| total_latency - out).collect();

    Ok(DelayCompensationPlan {
        order,
        node_latencies: node_latencies.to_vec(),
        arrival,
        edges,
        edge_start,
        masters,
        master_pads,
        total_latency,
    })
}

impl MixerGraph {
    /// See [`plan_delay_compensation`].
    pub fn plan_delay_compensation(
        &self,
        node_latencies: &[usize],
    ) -> Result<DelayCompensationPlan, DspError> {
        plan_delay_compensation(self, node_latencies)
    }
}

impl DelayCompensationPlan {
    /// Number of nodes the plan was built for.
    pub fn node_count(&self) -> usize {
        self.arrival.len()
    }

    /// Topological evaluation order (identical to `MixerGraph::eval_order`).
    pub fn order(&self) -> &[NodeId] {
        &self.order
    }

    /// Processing latency of `id` as supplied to the planner.
    pub fn node_latency(&self, id: NodeId) -> Option<usize> {
        self.node_latencies.get(id).copied()
    }

    /// Latency at which aligned signal arrives at `id`'s input.
    pub fn arrival(&self, id: NodeId) -> Option<usize> {
        self.arrival.get(id).copied()
    }

    /// All edges with their compensation delays, grouped by destination node.
    pub fn edges(&self) -> &[CompensatedEdge] {
        &self.edges
    }

    /// Incoming edges of `id` in graph insertion order (empty for unknown IDs).
    pub fn incoming(&self, id: NodeId) -> &[CompensatedEdge] {
        match (self.edge_start.get(id), self.edge_start.get(id + 1)) {
            (Some(&s), Some(&e)) => &self.edges[s..e],
            _ => &[],
        }
    }

    /// Compensation delay on edge `from -> to`, if that edge exists.
    pub fn edge_delay(&self, from: NodeId, to: NodeId) -> Option<usize> {
        self.incoming(to)
            .iter()
            .find(|e| e.from == from)
            .map(|e| e.delay)
    }

    /// Master nodes in ascending ID order.
    pub fn masters(&self) -> &[NodeId] {
        &self.masters
    }

    /// Output pad of Master `id` (`None` if `id` is not a Master).
    pub fn master_pad(&self, id: NodeId) -> Option<usize> {
        self.masters
            .iter()
            .position(|&m| m == id)
            .map(|i| self.master_pads[i])
    }

    /// Total input-to-output latency of the compensated graph in frames.
    pub fn total_latency(&self) -> usize {
        self.total_latency
    }
}

/// Interleaved circular delay line of `delay_frames * channels` samples.
#[derive(Debug)]
struct DelayLine {
    ring: Vec<f32>,
    pos: usize,
}

impl DelayLine {
    /// Adds `src` delayed by the line length into `dst`, pushing `src` into the ring.
    fn process_add(&mut self, src: &[f32], dst: &mut [f32]) {
        let len = self.ring.len();
        let n = src.len().min(dst.len());
        let mut offset = 0usize;
        let mut pos = self.pos;
        while offset < n {
            let take = (n - offset).min(len - pos);
            let ring_seg = &mut self.ring[pos..pos + take];
            let dst_seg = &mut dst[offset..offset + take];
            let src_seg = &src[offset..offset + take];
            for (d, &r) in dst_seg.iter_mut().zip(ring_seg.iter()) {
                *d += r;
            }
            ring_seg.copy_from_slice(src_seg);
            offset += take;
            pos += take;
            if pos == len {
                pos = 0;
            }
        }
        self.pos = pos;
    }

    fn reset(&mut self) {
        self.ring.fill(0.0);
        self.pos = 0;
    }
}

#[derive(Debug, Clone, Copy)]
struct RunnerEdge {
    from: NodeId,
    line: Option<usize>,
}

/// Pre-allocated, delay-compensated graph evaluator for zero-allocation block loops.
///
/// Like `GraphRunner`, nodes without incoming edges keep whatever the caller wrote
/// via [`node_block_mut`](Self::node_block_mut); every other node is cleared and
/// receives the delay-aligned sum of its inputs before `run_node` is called.
#[derive(Debug)]
pub struct DelayCompensatedRunner {
    plan: DelayCompensationPlan,
    frames: usize,
    channels: usize,
    sample_rate: u32,
    edges: Vec<RunnerEdge>,
    master_lines: Vec<Option<usize>>,
    lines: Vec<DelayLine>,
    node_blocks: Vec<Block>,
}

fn check_dims(
    block: &Block,
    frames: usize,
    channels: usize,
    sample_rate: u32,
    what: &str,
) -> Result<(), DspError> {
    if block.frames() != frames
        || block.channels() != channels
        || block.sample_rate() != sample_rate
    {
        return Err(DspError::BlockMismatch(format!(
            "{what}: expected {frames} frames x {channels} ch @ {sample_rate} Hz, got {} frames x {} ch @ {} Hz",
            block.frames(),
            block.channels(),
            block.sample_rate()
        )));
    }
    Ok(())
}

/// Returns `(&blocks[src], &mut blocks[dst])` for `src != dst`.
fn src_dst(blocks: &mut [Block], src: usize, dst: usize) -> (&Block, &mut Block) {
    if src < dst {
        let (left, right) = blocks.split_at_mut(dst);
        (&left[src], &mut right[0])
    } else {
        let (left, right) = blocks.split_at_mut(src);
        (&right[0], &mut left[dst])
    }
}

impl DelayCompensatedRunner {
    /// Compiles `plan` for `graph`, pre-allocating one scratch block per node and
    /// one interleaved ring buffer per positive edge delay or Master pad.
    ///
    /// `max_delay_samples_budget` bounds the total ring storage in interleaved
    /// samples (sum of `delay_frames * channels`); it and every size computation
    /// are checked before anything is allocated.
    pub fn compile(
        graph: &MixerGraph,
        plan: &DelayCompensationPlan,
        frames: usize,
        channels: usize,
        sample_rate: u32,
        max_delay_samples_budget: usize,
    ) -> Result<Self, DspError> {
        let n = graph.node_count();
        if plan.node_count() != n {
            return Err(DspError::InvalidConfig(format!(
                "plan covers {} nodes but graph has {n}",
                plan.node_count()
            )));
        }
        for v in 0..n {
            let graph_in = graph.incoming_of(v);
            let plan_in = plan.incoming(v);
            if graph_in.len() != plan_in.len()
                || graph_in.iter().zip(plan_in).any(|(&u, e)| e.from != u)
            {
                return Err(DspError::InvalidConfig(format!(
                    "plan edges for node id:{v} do not match the graph"
                )));
            }
        }
        if !(0..n)
            .filter(|&id| graph.node_kind(id) == Some(NodeKind::Master))
            .eq(plan.masters.iter().copied())
        {
            return Err(DspError::InvalidConfig(
                "plan Master nodes do not match the graph".into(),
            ));
        }
        if channels == 0 {
            return Err(DspError::InvalidConfig("channels must be > 0".into()));
        }
        if sample_rate == 0 {
            return Err(DspError::InvalidConfig("sample_rate must be > 0".into()));
        }
        let block_len = frames
            .checked_mul(channels)
            .ok_or_else(|| overflow("frames * channels"))?;
        if block_len
            .checked_mul(size_of::<f32>())
            .is_none_or(|bytes| bytes > isize::MAX as usize)
        {
            return Err(overflow("scratch block exceeds isize::MAX bytes"));
        }

        let delays = plan
            .edges
            .iter()
            .map(|e| e.delay)
            .chain(plan.master_pads.iter().copied());
        let mut ring_total = 0usize;
        for delay in delays {
            let len = delay
                .checked_mul(channels)
                .ok_or_else(|| overflow("delay * channels"))?;
            ring_total = ring_total
                .checked_add(len)
                .ok_or_else(|| overflow("total delay storage"))?;
        }
        if ring_total
            .checked_mul(size_of::<f32>())
            .is_none_or(|bytes| bytes > isize::MAX as usize)
        {
            return Err(overflow("delay storage exceeds isize::MAX bytes"));
        }
        if ring_total > max_delay_samples_budget {
            return Err(DspError::InvalidConfig(format!(
                "delay compensation needs {ring_total} ring samples, budget is {max_delay_samples_budget}"
            )));
        }

        let mut lines = Vec::new();
        let mut new_line = |delay: usize| -> Option<usize> {
            (delay > 0).then(|| {
                lines.push(DelayLine {
                    ring: vec![0.0; delay * channels],
                    pos: 0,
                });
                lines.len() - 1
            })
        };
        let edges: Vec<RunnerEdge> = plan
            .edges
            .iter()
            .map(|e| RunnerEdge {
                from: e.from,
                line: new_line(e.delay),
            })
            .collect();
        let master_lines: Vec<Option<usize>> =
            plan.master_pads.iter().map(|&pad| new_line(pad)).collect();

        let mut node_blocks = Vec::with_capacity(n);
        for _ in 0..n {
            node_blocks.push(Block::new(frames, channels, sample_rate)?);
        }

        Ok(Self {
            plan: plan.clone(),
            frames,
            channels,
            sample_rate,
            edges,
            master_lines,
            lines,
            node_blocks,
        })
    }

    /// The plan this runner executes.
    pub fn plan(&self) -> &DelayCompensationPlan {
        &self.plan
    }

    /// Returns a mutable reference to a node's pre-allocated scratch block.
    pub fn node_block_mut(&mut self, id: NodeId) -> Result<&mut Block, DspError> {
        self.node_blocks
            .get_mut(id)
            .ok_or_else(|| DspError::UnknownNode(format!("id:{id}")))
    }

    /// Clears every delay line and node block, dropping all pending tails.
    pub fn reset(&mut self) {
        for line in &mut self.lines {
            line.reset();
        }
        for block in &mut self.node_blocks {
            block.clear();
        }
    }

    /// Evaluates one block with delay-aligned inputs into `master_out`, without heap allocations.
    pub fn evaluate_in_place<F>(
        &mut self,
        mut run_node: F,
        master_out: &mut Block,
    ) -> Result<(), DspError>
    where
        F: FnMut(NodeId, &mut Block) -> Result<(), DspError>,
    {
        let (frames, channels, rate) = (self.frames, self.channels, self.sample_rate);
        check_dims(master_out, frames, channels, rate, "master_out")?;
        for block in &self.node_blocks {
            check_dims(block, frames, channels, rate, "node block")?;
        }

        for idx in 0..self.plan.order.len() {
            let v = self.plan.order[idx];
            let (start, end) = (self.plan.edge_start[v], self.plan.edge_start[v + 1]);
            if start != end {
                self.node_blocks[v].clear();
                for k in start..end {
                    let edge = self.edges[k];
                    let (src, dst) = src_dst(&mut self.node_blocks, edge.from, v);
                    let dst = dst.samples_mut();
                    match edge.line {
                        Some(line) => self.lines[line].process_add(src.samples(), dst),
                        None => {
                            for (d, &s) in dst.iter_mut().zip(src.samples()) {
                                *d += s;
                            }
                        }
                    }
                }
            }
            run_node(v, &mut self.node_blocks[v])?;
            check_dims(
                &self.node_blocks[v],
                frames,
                channels,
                rate,
                "processed node block",
            )?;
        }

        master_out.clear();
        let dst = master_out.samples_mut();
        for (i, &m) in self.plan.masters.iter().enumerate() {
            let src = self.node_blocks[m].samples();
            match self.master_lines[i] {
                Some(line) => self.lines[line].process_add(src, dst),
                None => {
                    for (d, &s) in dst.iter_mut().zip(src) {
                        *d += s;
                    }
                }
            }
        }
        Ok(())
    }
}
