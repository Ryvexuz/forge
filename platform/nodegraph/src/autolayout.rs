#![forbid(unsafe_code)]

//! Sugiyama layered auto-layout for standalone node graphs.
//!
//! Operates independently of [`crate::graph`] types using plain [`NodeBox`]
//! rectangles and `(from, to)` edge pairs.
//!
//! # Pipeline
//! 1. **Cycle breaking**: deterministic iterative DFS ordered by ascending node
//!    id reverses back-edges, producing an acyclic graph and reporting original
//!    reversed edges in [`Layout::reversed_edges`].
//! 2. **Layering**: longest-path assignment guarantees every directed edge goes
//!    strictly from a lower layer to a higher layer.
//! 3. **Dummy nodes**: edges spanning more than one layer are subdivided with
//!    internal dummy nodes for crossing minimization, then stripped from the
//!    final output.
//! 4. **Crossing minimization**: alternating down/up barycenter sweeps with
//!    exact rational comparison and id tie-breaking, keeping the best ordering
//!    seen.
//! 5. **Coordinate assignment**: packs nodes per layer with `node_gap`, centers
//!    each layer around `0.0` on the cross axis, and offsets each layer by the
//!    maximum node extent of the preceding layer plus `layer_gap`.

use std::cmp::Ordering;
use std::collections::{BTreeMap, VecDeque};
use std::fmt;

/// Rectangular node dimensions for auto-layout.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NodeBox {
    pub id: u64,
    pub w: f32,
    pub h: f32,
}

/// Standalone graph input for [`layout`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LayoutInput {
    pub nodes: Vec<NodeBox>,
    pub edges: Vec<(u64, u64)>,
}

/// Primary progression axis of layered layout.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Direction {
    /// Layers advance along `+X`; nodes within a layer stack along `+Y`.
    #[default]
    LeftToRight,
    /// Layers advance along `+Y`; nodes within a layer pack along `+X`.
    TopToBottom,
}

/// Configuration parameters for [`layout`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LayoutOptions {
    pub layer_gap: f32,
    pub node_gap: f32,
    pub sweeps: u32,
    pub direction: Direction,
}

impl Default for LayoutOptions {
    fn default() -> Self {
        Self {
            layer_gap: 60.0,
            node_gap: 24.0,
            sweeps: 8,
            direction: Direction::LeftToRight,
        }
    }
}

/// Computed layered layout output.
///
/// Coordinates in `positions` are top-left corners `[x, y]` of each node box
/// occupying `[x, x + w] x [y, y + h]`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    pub positions: BTreeMap<u64, [f32; 2]>,
    pub layers: Vec<Vec<u64>>,
    pub crossings: usize,
    pub reversed_edges: Vec<(u64, u64)>,
}

/// Validation and computation errors returned by [`layout`].
#[derive(Clone, Debug, PartialEq)]
pub enum LayoutError {
    /// Two or more input nodes share the same identifier.
    DuplicateId(u64),
    /// An edge references a node identifier not present in `LayoutInput::nodes`.
    UnknownNode(u64),
    /// An edge starts and ends at the same node.
    SelfLoop(u64),
    /// A node box has non-finite or non-positive width or height.
    InvalidNodeSize { id: u64, w: f32, h: f32 },
    /// Layout options contain non-finite or negative spacing.
    InvalidOptions { layer_gap: f32, node_gap: f32 },
    /// Computed coordinates exceeded finite `f32` range.
    CoordinateOverflow,
}

impl fmt::Display for LayoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateId(id) => write!(f, "duplicate node id {id}"),
            Self::UnknownNode(id) => write!(f, "edge references unknown node id {id}"),
            Self::SelfLoop(id) => write!(f, "self-loop on node id {id}"),
            Self::InvalidNodeSize { id, w, h } => {
                write!(f, "invalid dimensions ({w}, {h}) for node id {id}")
            }
            Self::InvalidOptions {
                layer_gap,
                node_gap,
            } => write!(
                f,
                "invalid layout options (layer_gap={layer_gap}, node_gap={node_gap})"
            ),
            Self::CoordinateOverflow => {
                write!(f, "computed layout coordinates overflowed finite f32")
            }
        }
    }
}

impl std::error::Error for LayoutError {}

/// Compute a deterministic Sugiyama layered layout for `input`.
pub fn layout(input: &LayoutInput, options: &LayoutOptions) -> Result<Layout, LayoutError> {
    validate_options(options)?;
    let (nodes, id_to_idx) = canonicalize_nodes(&input.nodes)?;
    let edges = canonicalize_edges(&input.edges, &id_to_idx)?;

    if nodes.is_empty() {
        return Ok(Layout::default());
    }

    let n = nodes.len();

    // Stage 1: Deterministic cycle breaking via iterative DFS ordered by id.
    let CycleBreakResult {
        mut dag_edges,
        reversed_edges,
    } = break_cycles(n, &nodes, &edges);
    dag_edges.sort_unstable();

    // Stage 2: Longest-path layering on the resulting DAG.
    let node_layer = longest_path_layers(n, &dag_edges);
    let num_layers = node_layer.iter().copied().max().map_or(0, |m| m + 1);

    // Stage 3: Subdivide long edges (> 1 layer span) with internal dummy nodes.
    let proper = build_proper_layered_graph(n, num_layers, &node_layer, &dag_edges);

    // Stage 4: Crossing minimization via alternating down/up barycenter sweeps.
    let (best_proper_layers, crossings) = minimize_crossings(&proper, options.sweeps);

    // Strip dummy nodes (indices >= n) to produce the final real-node layers.
    let layers: Vec<Vec<u64>> = best_proper_layers
        .into_iter()
        .map(|layer| {
            layer
                .into_iter()
                .filter(|&idx| idx < n)
                .map(|idx| nodes[idx].id)
                .collect()
        })
        .collect();

    // Stage 5: Width-aware, centered coordinate assignment.
    let positions = assign_coordinates(&layers, &nodes, &id_to_idx, options)?;

    Ok(Layout {
        positions,
        layers,
        crossings,
        reversed_edges,
    })
}

/// Count edge crossings across all adjacent layer pairs as a bilayer inversion count.
///
/// Only edges whose endpoints belong to adjacent layers (`|layer(u) - layer(v)| == 1`)
/// contribute to the count. Edges referencing nodes absent from `layers` or connecting
/// non-adjacent/identical layers are ignored.
pub fn count_crossings(layers: &[Vec<u64>], edges: &[(u64, u64)]) -> usize {
    if layers.len() < 2 || edges.is_empty() {
        return 0;
    }

    let mut loc: BTreeMap<u64, (usize, usize)> = BTreeMap::new();
    for (layer_idx, layer) in layers.iter().enumerate() {
        for (pos, &id) in layer.iter().enumerate() {
            loc.entry(id).or_insert((layer_idx, pos));
        }
    }

    let mut per_bilayer: Vec<Vec<(usize, usize)>> = vec![Vec::new(); layers.len() - 1];
    for &(u, v) in edges {
        let (Some(&(lu, pu)), Some(&(lv, pv))) = (loc.get(&u), loc.get(&v)) else {
            continue;
        };
        if lu + 1 == lv {
            per_bilayer[lu].push((pu, pv));
        } else if lv + 1 == lu {
            per_bilayer[lv].push((pv, pu));
        }
    }

    let mut total = 0usize;
    for (layer_idx, mut pairs) in per_bilayer.into_iter().enumerate() {
        let next_len = layers[layer_idx + 1].len();
        total += bilayer_inversions(&mut pairs, next_len);
    }
    total
}

fn validate_options(options: &LayoutOptions) -> Result<(), LayoutError> {
    if !options.layer_gap.is_finite()
        || !options.node_gap.is_finite()
        || options.layer_gap < 0.0
        || options.node_gap < 0.0
    {
        return Err(LayoutError::InvalidOptions {
            layer_gap: options.layer_gap,
            node_gap: options.node_gap,
        });
    }
    Ok(())
}

fn canonicalize_nodes(
    raw_nodes: &[NodeBox],
) -> Result<(Vec<NodeBox>, BTreeMap<u64, usize>), LayoutError> {
    let mut sorted: Vec<NodeBox> = raw_nodes.to_vec();
    sorted.sort_by_key(|n| n.id);

    for pair in sorted.windows(2) {
        if pair[0].id == pair[1].id {
            return Err(LayoutError::DuplicateId(pair[0].id));
        }
    }

    let mut id_to_idx = BTreeMap::new();
    for (idx, node) in sorted.iter().enumerate() {
        if !node.w.is_finite() || !node.h.is_finite() || node.w <= 0.0 || node.h <= 0.0 {
            return Err(LayoutError::InvalidNodeSize {
                id: node.id,
                w: node.w,
                h: node.h,
            });
        }
        id_to_idx.insert(node.id, idx);
    }

    Ok((sorted, id_to_idx))
}

fn canonicalize_edges(
    raw_edges: &[(u64, u64)],
    id_to_idx: &BTreeMap<u64, usize>,
) -> Result<Vec<(usize, usize)>, LayoutError> {
    let mut sorted_raw: Vec<(u64, u64)> = raw_edges.to_vec();
    sorted_raw.sort_unstable();

    let mut edges = Vec::with_capacity(sorted_raw.len());
    for (u_id, v_id) in sorted_raw {
        let Some(&u) = id_to_idx.get(&u_id) else {
            return Err(LayoutError::UnknownNode(u_id));
        };
        let Some(&v) = id_to_idx.get(&v_id) else {
            return Err(LayoutError::UnknownNode(v_id));
        };
        if u == v {
            return Err(LayoutError::SelfLoop(u_id));
        }
        edges.push((u, v));
    }
    Ok(edges)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DfsState {
    Unvisited,
    Active,
    Done,
}

struct CycleBreakResult {
    dag_edges: Vec<(usize, usize)>,
    reversed_edges: Vec<(u64, u64)>,
}

fn break_cycles(n: usize, nodes: &[NodeBox], edges: &[(usize, usize)]) -> CycleBreakResult {
    // `edges` is already sorted by `(u, v)`, so each adjacency list is sorted by target id.
    let mut out_adj: Vec<Vec<(usize, usize)>> = vec![Vec::new(); n];
    for (edge_idx, &(u, v)) in edges.iter().enumerate() {
        out_adj[u].push((v, edge_idx));
    }

    let mut state = vec![DfsState::Unvisited; n];
    let mut reversed_flags = vec![false; edges.len()];
    let mut stack: Vec<(usize, usize)> = Vec::new();

    for root in 0..n {
        if state[root] != DfsState::Unvisited {
            continue;
        }
        state[root] = DfsState::Active;
        stack.push((root, 0));

        while let Some((u, cursor)) = stack.last_mut() {
            let u = *u;
            let idx = *cursor;
            if idx < out_adj[u].len() {
                *cursor = idx + 1;
                let (v, edge_idx) = out_adj[u][idx];
                match state[v] {
                    DfsState::Active => {
                        reversed_flags[edge_idx] = true;
                    }
                    DfsState::Unvisited => {
                        state[v] = DfsState::Active;
                        stack.push((v, 0));
                    }
                    DfsState::Done => {}
                }
            } else {
                state[u] = DfsState::Done;
                stack.pop();
            }
        }
    }

    let mut dag_edges = Vec::with_capacity(edges.len());
    let mut reversed_edges = Vec::new();
    for (edge_idx, &(u, v)) in edges.iter().enumerate() {
        if reversed_flags[edge_idx] {
            dag_edges.push((v, u));
            reversed_edges.push((nodes[u].id, nodes[v].id));
        } else {
            dag_edges.push((u, v));
        }
    }

    CycleBreakResult {
        dag_edges,
        reversed_edges,
    }
}

fn longest_path_layers(n: usize, dag_edges: &[(usize, usize)]) -> Vec<usize> {
    let mut in_degree = vec![0usize; n];
    let mut out_adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    for &(u, v) in dag_edges {
        out_adj[u].push(v);
        in_degree[v] += 1;
    }

    let mut queue = VecDeque::new();
    for (u, &deg) in in_degree.iter().enumerate() {
        if deg == 0 {
            queue.push_back(u);
        }
    }

    let mut layer = vec![0usize; n];
    while let Some(u) = queue.pop_front() {
        let next_layer = layer[u] + 1;
        for &v in &out_adj[u] {
            if next_layer > layer[v] {
                layer[v] = next_layer;
            }
            in_degree[v] -= 1;
            if in_degree[v] == 0 {
                queue.push_back(v);
            }
        }
    }
    layer
}

struct ProperGraph {
    total_nodes: usize,
    layers: Vec<Vec<usize>>,
    /// Adjacent-layer edges grouped by lower layer `l` (each connects `l` -> `l + 1`).
    bilayer_edges: Vec<Vec<(usize, usize)>>,
    /// Incoming neighbors (in `l - 1`) for every node.
    up_neighbors: Vec<Vec<usize>>,
    /// Outgoing neighbors (in `l + 1`) for every node.
    down_neighbors: Vec<Vec<usize>>,
}

fn build_proper_layered_graph(
    real_count: usize,
    num_layers: usize,
    node_layer: &[usize],
    dag_edges: &[(usize, usize)],
) -> ProperGraph {
    let mut layers: Vec<Vec<usize>> = vec![Vec::new(); num_layers];
    for (u, &l) in node_layer.iter().enumerate() {
        layers[l].push(u);
    }

    let mut next_dummy = real_count;
    let mut bilayer_edges: Vec<Vec<(usize, usize)>> =
        vec![Vec::new(); num_layers.saturating_sub(1)];

    for &(u, v) in dag_edges {
        let lu = node_layer[u];
        let lv = node_layer[v];
        debug_assert!(lv > lu);

        if lv == lu + 1 {
            bilayer_edges[lu].push((u, v));
        } else {
            let mut prev = u;
            for l in (lu + 1)..lv {
                let dummy = next_dummy;
                next_dummy += 1;
                layers[l].push(dummy);
                bilayer_edges[l - 1].push((prev, dummy));
                prev = dummy;
            }
            bilayer_edges[lv - 1].push((prev, v));
        }
    }

    let total_nodes = next_dummy;
    let mut up_neighbors: Vec<Vec<usize>> = vec![Vec::new(); total_nodes];
    let mut down_neighbors: Vec<Vec<usize>> = vec![Vec::new(); total_nodes];
    for edges_in_gap in &bilayer_edges {
        for &(u, v) in edges_in_gap {
            down_neighbors[u].push(v);
            up_neighbors[v].push(u);
        }
    }

    ProperGraph {
        total_nodes,
        layers,
        bilayer_edges,
        up_neighbors,
        down_neighbors,
    }
}

fn minimize_crossings(graph: &ProperGraph, sweeps: u32) -> (Vec<Vec<usize>>, usize) {
    let mut current = graph.layers.clone();
    if current.len() < 2 {
        return (current, 0);
    }

    let mut pos = vec![0usize; graph.total_nodes];
    refresh_positions(&current, &mut pos);

    let mut best = current.clone();
    let mut best_crossings = proper_total_crossings(&current, &graph.bilayer_edges, &pos);
    if best_crossings == 0 || sweeps == 0 {
        return (best, best_crossings);
    }

    let num_layers = current.len();
    let mut pair_changed = false;

    for sweep in 0..sweeps {
        let mut sweep_changed = false;
        if sweep % 2 == 0 {
            pair_changed = false;
            // Down sweep: reorder each layer `l` from neighbors in `l - 1`.
            for layer in current.iter_mut().skip(1) {
                if reorder_layer_by_barycenter(layer, &graph.up_neighbors, &mut pos) {
                    sweep_changed = true;
                }
            }
        } else {
            // Up sweep: reorder each layer `l` from neighbors in `l + 1`.
            for layer in current[..(num_layers - 1)].iter_mut().rev() {
                if reorder_layer_by_barycenter(layer, &graph.down_neighbors, &mut pos) {
                    sweep_changed = true;
                }
            }
        }
        pair_changed |= sweep_changed;

        let crossings = proper_total_crossings(&current, &graph.bilayer_edges, &pos);
        if crossings < best_crossings {
            best_crossings = crossings;
            best = current.clone();
            if best_crossings == 0 {
                break;
            }
        }

        // Fixed point: neither the down nor the up pass changed any layer ordering.
        if sweep % 2 == 1 && !pair_changed {
            break;
        }
    }

    (best, best_crossings)
}

fn refresh_positions(layers: &[Vec<usize>], pos: &mut [usize]) {
    for layer in layers {
        for (p, &node) in layer.iter().enumerate() {
            pos[node] = p;
        }
    }
}

/// Reorder a single layer by exact rational barycenter of its neighbors in the
/// adjacent fixed layer, breaking ties by internal index (which is strictly
/// ascending by user node id for real nodes).
fn reorder_layer_by_barycenter(
    layer: &mut [usize],
    neighbors: &[Vec<usize>],
    pos: &mut [usize],
) -> bool {
    if layer.len() < 2 {
        return false;
    }

    // Store (node_idx, numerator, denominator) where barycenter = num / den.
    // Unconnected nodes keep their current position (`current_pos / 1`).
    let mut keyed: Vec<(usize, u128, u128)> = Vec::with_capacity(layer.len());
    for (current_pos, &node) in layer.iter().enumerate() {
        let adj = &neighbors[node];
        if adj.is_empty() {
            keyed.push((node, current_pos as u128, 1));
        } else {
            let sum: u128 = adj.iter().map(|&nb| pos[nb] as u128).sum();
            keyed.push((node, sum, adj.len() as u128));
        }
    }

    keyed.sort_by(|&(node_a, num_a, den_a), &(node_b, num_b, den_b)| {
        let lhs = num_a * den_b;
        let rhs = num_b * den_a;
        match lhs.cmp(&rhs) {
            Ordering::Equal => node_a.cmp(&node_b),
            ord => ord,
        }
    });

    let mut changed = false;
    for (new_pos, &(node, _, _)) in keyed.iter().enumerate() {
        if layer[new_pos] != node {
            layer[new_pos] = node;
            changed = true;
        }
        pos[node] = new_pos;
    }
    changed
}

fn proper_total_crossings(
    layers: &[Vec<usize>],
    bilayer_edges: &[Vec<(usize, usize)>],
    pos: &[usize],
) -> usize {
    let mut total = 0usize;
    let mut pairs = Vec::new();
    for (l, edges_in_gap) in bilayer_edges.iter().enumerate() {
        if edges_in_gap.len() < 2 {
            continue;
        }
        pairs.clear();
        pairs.extend(edges_in_gap.iter().map(|&(u, v)| (pos[u], pos[v])));
        total += bilayer_inversions(&mut pairs, layers[l + 1].len());
    }
    total
}

/// Bilayer inversion count using a Fenwick tree (Binary Indexed Tree).
///
/// Sorts `pairs` by `(u_pos, v_pos)` ascending; for each edge, counts how many
/// earlier edges had a strictly larger `v_pos`. Because equal `u_pos` values are
/// sorted by `v_pos` ascending, shared-source and shared-target edges never
/// falsely register as crossings.
fn bilayer_inversions(pairs: &mut [(usize, usize)], next_layer_len: usize) -> usize {
    if pairs.len() < 2 || next_layer_len < 2 {
        return 0;
    }
    pairs.sort_unstable();

    let mut bit = FenwickTree::new(next_layer_len);
    let mut inversions = 0usize;
    for (seen, &(_, v)) in pairs.iter().enumerate() {
        let le_count = bit.prefix_sum(v + 1);
        inversions += seen - le_count;
        bit.add(v + 1, 1);
    }
    inversions
}

struct FenwickTree {
    tree: Vec<usize>,
}

impl FenwickTree {
    fn new(len: usize) -> Self {
        Self {
            tree: vec![0; len + 1],
        }
    }

    fn add(&mut self, mut idx: usize, delta: usize) {
        while idx < self.tree.len() {
            self.tree[idx] += delta;
            idx += idx & idx.wrapping_neg();
        }
    }

    fn prefix_sum(&self, mut idx: usize) -> usize {
        let mut sum = 0;
        while idx > 0 {
            sum += self.tree[idx];
            idx &= idx - 1;
        }
        sum
    }
}

fn assign_coordinates(
    layers: &[Vec<u64>],
    nodes: &[NodeBox],
    id_to_idx: &BTreeMap<u64, usize>,
    options: &LayoutOptions,
) -> Result<BTreeMap<u64, [f32; 2]>, LayoutError> {
    let mut positions = BTreeMap::new();
    let layer_gap = f64::from(options.layer_gap);
    let node_gap = f64::from(options.node_gap);

    let mut major_cursor = 0.0f64;

    for layer in layers {
        if layer.is_empty() {
            continue;
        }

        let mut max_major = 0.0f64;
        let mut total_minor = 0.0f64;

        for (i, &id) in layer.iter().enumerate() {
            let node = nodes[id_to_idx[&id]];
            let (major_ext, minor_ext) = extents(node, options.direction);
            if major_ext > max_major {
                max_major = major_ext;
            }
            total_minor += minor_ext;
            if i > 0 {
                total_minor += node_gap;
            }
        }

        let mut minor_cursor = -0.5 * total_minor;

        for &id in layer {
            let node = nodes[id_to_idx[&id]];
            let (_, minor_ext) = extents(node, options.direction);

            let (x64, y64) = match options.direction {
                Direction::LeftToRight => (major_cursor, minor_cursor),
                Direction::TopToBottom => (minor_cursor, major_cursor),
            };
            let x = normalize_f32(x64)?;
            let y = normalize_f32(y64)?;
            positions.insert(id, [x, y]);

            minor_cursor += minor_ext + node_gap;
        }

        major_cursor += max_major + layer_gap;
    }

    Ok(positions)
}

fn extents(node: NodeBox, direction: Direction) -> (f64, f64) {
    match direction {
        Direction::LeftToRight => (f64::from(node.w), f64::from(node.h)),
        Direction::TopToBottom => (f64::from(node.h), f64::from(node.w)),
    }
}

fn normalize_f32(value: f64) -> Result<f32, LayoutError> {
    let v = value as f32;
    if !v.is_finite() {
        return Err(LayoutError::CoordinateOverflow);
    }
    Ok(if v == 0.0 { 0.0 } else { v })
}
