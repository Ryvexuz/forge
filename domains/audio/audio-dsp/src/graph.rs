use crate::block::Block;
use crate::processor::{DspError, Processor};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};

/// Node identifier inside a `MixerGraph`.
pub type NodeId = usize;

/// Role of a node inside the mixer routing graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeKind {
    Track(u32),
    Bus(u32),
    Master,
}

#[derive(Debug, Clone)]
struct GraphNode {
    name: String,
    kind: NodeKind,
}

/// Directed acyclic mixer routing graph with deterministic topological ordering.
#[derive(Debug, Default, Clone)]
pub struct MixerGraph {
    nodes: Vec<GraphNode>,
    name_to_id: HashMap<String, NodeId>,
    outgoing: Vec<Vec<NodeId>>,
    incoming: Vec<Vec<NodeId>>,
}

impl MixerGraph {
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of nodes in the graph.
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// Returns a node's name by ID.
    pub fn node_name(&self, id: NodeId) -> Option<&str> {
        self.nodes.get(id).map(|n| n.name.as_str())
    }

    /// Returns a node's kind by ID.
    pub fn node_kind(&self, id: NodeId) -> Option<NodeKind> {
        self.nodes.get(id).map(|n| n.kind)
    }

    /// Source nodes feeding `id`, in edge insertion order (empty for unknown IDs).
    pub(crate) fn incoming_of(&self, id: NodeId) -> &[NodeId] {
        self.incoming.get(id).map_or(&[], Vec::as_slice)
    }

    /// Adds a named node to the graph, rejecting duplicate or empty names.
    pub fn add_node(
        &mut self,
        name: impl Into<String>,
        kind: NodeKind,
    ) -> Result<NodeId, DspError> {
        let name = name.into();
        if name.is_empty() {
            return Err(DspError::InvalidConfig(
                "graph node name cannot be empty".into(),
            ));
        }
        if self.name_to_id.contains_key(&name) {
            return Err(DspError::DuplicateNode(name));
        }
        let id = self.nodes.len();
        self.name_to_id.insert(name.clone(), id);
        self.nodes.push(GraphNode { name, kind });
        self.outgoing.push(Vec::new());
        self.incoming.push(Vec::new());
        Ok(id)
    }

    /// Connects `from -> to` (deduplicating identical edges).
    pub fn add_edge(&mut self, from: NodeId, to: NodeId) -> Result<(), DspError> {
        if from >= self.nodes.len() {
            return Err(DspError::UnknownNode(format!("id:{from}")));
        }
        if to >= self.nodes.len() {
            return Err(DspError::UnknownNode(format!("id:{to}")));
        }
        if !self.outgoing[from].contains(&to) {
            self.outgoing[from].push(to);
            self.incoming[to].push(from);
        }
        Ok(())
    }

    /// Computes a deterministic Kahn topological order with explicit step bound `<= node_count`.
    pub fn eval_order(&self) -> Result<Vec<NodeId>, DspError> {
        let n = self.nodes.len();
        let mut in_degree: Vec<usize> = self.incoming.iter().map(Vec::len).collect();
        let mut ready: BinaryHeap<Reverse<NodeId>> = BinaryHeap::new();
        for (id, &deg) in in_degree.iter().enumerate() {
            if deg == 0 {
                ready.push(Reverse(id));
            }
        }

        let mut order = Vec::with_capacity(n);
        let mut steps = 0usize;
        while let Some(Reverse(u)) = ready.pop() {
            if steps >= n {
                break;
            }
            steps += 1;
            order.push(u);
            for &v in &self.outgoing[u] {
                in_degree[v] -= 1;
                if in_degree[v] == 0 {
                    ready.push(Reverse(v));
                }
            }
        }

        if order.len() < n {
            let cycle_nodes = in_degree
                .iter()
                .enumerate()
                .filter(|(_, deg)| **deg > 0)
                .map(|(id, _)| self.nodes[id].name.clone())
                .collect();
            return Err(DspError::CycleDetected { nodes: cycle_nodes });
        }

        Ok(order)
    }

    /// Evaluates the graph into `master_out`, returning the evaluation order used.
    pub fn evaluate(
        &self,
        track_blocks: &[(NodeId, &Block)],
        processors: &mut [Option<Box<dyn Processor>>],
        master_out: &mut Block,
    ) -> Result<Vec<NodeId>, DspError> {
        let order = self.eval_order()?;
        if processors.len() != self.nodes.len() {
            return Err(DspError::InvalidConfig(format!(
                "processors slice length ({}) must equal node count ({})",
                processors.len(),
                self.nodes.len()
            )));
        }
        for &(id, block) in track_blocks {
            if id >= self.nodes.len() {
                return Err(DspError::UnknownNode(format!("id:{id}")));
            }
            master_out.check_compatible(block)?;
        }

        let frames = master_out.frames();
        let channels = master_out.channels();
        let sample_rate = master_out.sample_rate();
        let mut node_blocks = Vec::with_capacity(self.nodes.len());
        for _ in 0..self.nodes.len() {
            node_blocks.push(Block::new(frames, channels, sample_rate)?);
        }

        for &(id, block) in track_blocks {
            let dst = node_blocks[id].samples_mut();
            for (d, &s) in dst.iter_mut().zip(block.samples().iter()) {
                *d += s;
            }
        }

        for &node_id in &order {
            if !self.incoming[node_id].is_empty() {
                let (left, right) = node_blocks.split_at_mut(node_id);
                let (dst_slice, tail) = right.split_at_mut(1);
                let dst = dst_slice[0].samples_mut();
                for &src_id in &self.incoming[node_id] {
                    let src = if src_id < node_id {
                        left[src_id].samples()
                    } else {
                        tail[src_id - node_id - 1].samples()
                    };
                    for (d, &s) in dst.iter_mut().zip(src.iter()) {
                        *d += s;
                    }
                }
            }
            if let Some(proc) = processors[node_id].as_mut() {
                proc.process(&mut node_blocks[node_id])?;
            }
        }

        master_out.clear();
        let mut master_count = 0usize;
        for (id, node) in self.nodes.iter().enumerate() {
            if node.kind == NodeKind::Master {
                master_count += 1;
                let dst = master_out.samples_mut();
                for (d, &s) in dst.iter_mut().zip(node_blocks[id].samples().iter()) {
                    *d += s;
                }
            }
        }
        if master_count == 0 {
            return Err(DspError::InvalidConfig(
                "MixerGraph has no Master node".into(),
            ));
        }

        Ok(order)
    }
}

/// Pre-allocated graph evaluator for zero-allocation real-time block loops.
pub struct GraphRunner {
    order: Vec<NodeId>,
    incoming: Vec<Vec<NodeId>>,
    master_nodes: Vec<NodeId>,
    node_blocks: Vec<Block>,
}

impl GraphRunner {
    /// Compiles a `MixerGraph` and pre-allocates scratch blocks for every node.
    pub fn compile(
        graph: &MixerGraph,
        frames: usize,
        channels: usize,
        sample_rate: u32,
    ) -> Result<Self, DspError> {
        let order = graph.eval_order()?;
        let mut master_nodes = Vec::new();
        for (id, node) in graph.nodes.iter().enumerate() {
            if node.kind == NodeKind::Master {
                master_nodes.push(id);
            }
        }
        if master_nodes.is_empty() {
            return Err(DspError::InvalidConfig(
                "MixerGraph has no Master node".into(),
            ));
        }

        let mut node_blocks = Vec::with_capacity(graph.nodes.len());
        for _ in 0..graph.nodes.len() {
            node_blocks.push(Block::new(frames, channels, sample_rate)?);
        }

        Ok(Self {
            order,
            incoming: graph.incoming.clone(),
            master_nodes,
            node_blocks,
        })
    }

    pub fn order(&self) -> &[NodeId] {
        &self.order
    }

    /// Returns a mutable reference to a node's pre-allocated scratch block.
    pub fn node_block_mut(&mut self, id: NodeId) -> Result<&mut Block, DspError> {
        self.node_blocks
            .get_mut(id)
            .ok_or_else(|| DspError::UnknownNode(format!("id:{id}")))
    }

    /// Clears all non-source node buffers and evaluates the graph without heap allocations.
    pub fn evaluate_in_place<F>(
        &mut self,
        mut run_node: F,
        master_out: &mut Block,
    ) -> Result<(), DspError>
    where
        F: FnMut(NodeId, &mut Block) -> Result<(), DspError>,
    {
        for idx in 0..self.order.len() {
            let node_id = self.order[idx];
            let incoming = &self.incoming[node_id];
            if !incoming.is_empty() {
                let (left, right) = self.node_blocks.split_at_mut(node_id);
                let (dst_slice, tail) = right.split_at_mut(1);
                let dst = dst_slice[0].samples_mut();
                let first_src = incoming[0];
                let first_samples = if first_src < node_id {
                    left[first_src].samples()
                } else {
                    tail[first_src - node_id - 1].samples()
                };
                dst.copy_from_slice(first_samples);
                for &src_id in &incoming[1..] {
                    let src = if src_id < node_id {
                        left[src_id].samples()
                    } else {
                        tail[src_id - node_id - 1].samples()
                    };
                    for (d, &s) in dst.iter_mut().zip(src.iter()) {
                        *d += s;
                    }
                }
            }
            run_node(node_id, &mut self.node_blocks[node_id])?;
        }

        let dst = master_out.samples_mut();
        dst.copy_from_slice(self.node_blocks[self.master_nodes[0]].samples());
        for &master_id in &self.master_nodes[1..] {
            for (d, &s) in dst
                .iter_mut()
                .zip(self.node_blocks[master_id].samples().iter())
            {
                *d += s;
            }
        }
        Ok(())
    }
}
