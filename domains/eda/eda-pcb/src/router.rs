use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};

use crate::board::{
    Geom2D, Layer, PadLayers, PcbBoard, ResolvedPad, TraceSegment, Via, check_finite,
    check_pos_finite, dist_point_aabb, dist_point_point, geom_distance, geom_distance_lt,
    segments_intersect,
};
use crate::drc::{DesignRules, DrcViolationKind, run_drc};
use crate::error::EdaError;
use crate::schematic::NetId;

const MAX_GRID_NODES_DEFAULT: usize = 1_048_576;
const MARGIN_EPS: f64 = 1e-6;

#[derive(Debug, Clone, PartialEq)]
pub struct RouterOptions {
    pub grid_pitch_mm: f64,
    pub trace_width_mm: f64,
    pub clearance_mm: f64,
    pub via_pad_mm: f64,
    pub via_drill_mm: f64,
    pub via_cost: f64,
    pub bend_cost: f64,
    pub octilinear: bool,
    pub max_ripup_passes: usize,
}

impl Default for RouterOptions {
    fn default() -> Self {
        Self {
            grid_pitch_mm: 0.25,
            trace_width_mm: 0.25,
            clearance_mm: 0.20,
            via_pad_mm: 0.60,
            via_drill_mm: 0.30,
            via_cost: 4.0,
            bend_cost: 0.15,
            octilinear: true,
            max_ripup_passes: 8,
        }
    }
}

impl RouterOptions {
    fn validate(&self) -> Result<(), EdaError> {
        check_pos_finite(self.grid_pitch_mm, "router.grid_pitch_mm")?;
        check_pos_finite(self.trace_width_mm, "router.trace_width_mm")?;
        check_nonneg_finite(self.clearance_mm, "router.clearance_mm")?;
        check_pos_finite(self.via_pad_mm, "router.via_pad_mm")?;
        check_pos_finite(self.via_drill_mm, "router.via_drill_mm")?;
        if self.via_pad_mm <= self.via_drill_mm {
            return Err(EdaError::invalid_input(
                "RouterOptions",
                "via_pad_mm must exceed via_drill_mm",
            ));
        }
        check_nonneg_finite(self.via_cost, "router.via_cost")?;
        check_nonneg_finite(self.bend_cost, "router.bend_cost")?;
        Ok(())
    }
}

fn check_nonneg_finite(v: f64, context: &str) -> Result<(), EdaError> {
    check_finite(v, context)?;
    if v < 0.0 {
        return Err(EdaError::invalid_input(
            context,
            format!("{context} must be >= 0, got {v}"),
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq)]
pub struct RouteSummary {
    pub routed_nets: usize,
    pub total_nets: usize,
    pub trace_segment_count: usize,
    pub via_count: usize,
    pub total_wirelength_mm: f64,
}

#[derive(Debug, Clone)]
struct PadInfo {
    net_id: Option<NetId>,
    layers: PadLayers,
    center: [f64; 2],
    geom: Geom2D,
    drill_r: Option<f64>,
    max_radius: f64,
}

#[derive(Debug, Clone)]
struct NetWork {
    net_id: NetId,
    name: String,
    pad_indices: Vec<usize>,
    mst_score: f64,
}

#[derive(Debug, Clone)]
struct CommittedTrace {
    net_id: NetId,
    layer: Layer,
    start: [f64; 2],
    end: [f64; 2],
    width_mm: f64,
    geom: Geom2D,
    fixed: bool,
}

#[derive(Debug, Clone)]
struct CommittedVia {
    net_id: NetId,
    center: [f64; 2],
    pad_diameter_mm: f64,
    drill_mm: f64,
    pad_geom: Geom2D,
    drill_r: f64,
    fixed: bool,
}

#[derive(Debug, Clone, Copy)]
struct SnapAnchor {
    gx: usize,
    gy: usize,
    layer_idx: usize,
    pad_center: [f64; 2],
    stub_len: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct HeapItem {
    f_cost: f64,
    g_cost: f64,
    node: usize,
}

impl Eq for HeapItem {}

impl Ord for HeapItem {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .f_cost
            .total_cmp(&self.f_cost)
            .then_with(|| other.g_cost.total_cmp(&self.g_cost))
            .then_with(|| self.node.cmp(&other.node))
    }
}

impl PartialOrd for HeapItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

struct GridSpec {
    nx: usize,
    ny: usize,
    pitch: f64,
    width_mm: f64,
    height_mm: f64,
    edge_clearance_mm: f64,
    drill_to_copper_mm: f64,
    drill_to_drill_mm: f64,
}

impl GridSpec {
    #[inline]
    fn xy(&self, ix: usize, iy: usize) -> [f64; 2] {
        [ix as f64 * self.pitch, iy as f64 * self.pitch]
    }

    /// Widest spacing rule any clearance check applies.
    fn max_rule_mm(&self, options: &RouterOptions) -> f64 {
        options
            .clearance_mm
            .max(self.drill_to_copper_mm)
            .max(self.drill_to_drill_mm)
    }

    #[inline]
    fn layer_size(&self) -> usize {
        self.nx * self.ny
    }

    #[inline]
    fn node_id(&self, layer_idx: usize, ix: usize, iy: usize) -> usize {
        layer_idx * self.layer_size() + iy * self.nx + ix
    }

    #[inline]
    fn decode(&self, node: usize) -> (usize, usize, usize) {
        let ls = self.layer_size();
        let layer_idx = node / ls;
        let rem = node % ls;
        let iy = rem / self.nx;
        let ix = rem % self.nx;
        (layer_idx, ix, iy)
    }
}

struct AstarScratch {
    g_score: Vec<f64>,
    parent: Vec<usize>,
    parent_dir: Vec<u8>,
    seen_gen: Vec<u32>,
    closed_gen: Vec<u32>,
    goal_gen: Vec<u32>,
    goal_anchor: Vec<SnapAnchor>,
    epoch: u32,
    heap: BinaryHeap<HeapItem>,
}

impl AstarScratch {
    fn new(total_nodes: usize) -> Self {
        let dummy = SnapAnchor {
            gx: 0,
            gy: 0,
            layer_idx: 0,
            pad_center: [0.0, 0.0],
            stub_len: 0.0,
        };
        Self {
            g_score: vec![0.0; total_nodes],
            parent: vec![usize::MAX; total_nodes],
            parent_dir: vec![255u8; total_nodes],
            seen_gen: vec![0u32; total_nodes],
            closed_gen: vec![0u32; total_nodes],
            goal_gen: vec![0u32; total_nodes],
            goal_anchor: vec![dummy; total_nodes],
            epoch: 0,
            heap: BinaryHeap::new(),
        }
    }

    #[inline]
    fn next_epoch(&mut self) -> u32 {
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.seen_gen.fill(0);
            self.closed_gen.fill(0);
            self.goal_gen.fill(0);
            self.epoch = 1;
        }
        self.heap.clear();
        self.epoch
    }
}

struct QueryScratch {
    tmp_traces: Vec<usize>,
    tmp_vias: Vec<usize>,
    seen_traces: Vec<u32>,
    seen_vias: Vec<u32>,
    stamp: u32,
}

impl QueryScratch {
    fn new(trace_len: usize, via_len: usize) -> Self {
        Self {
            tmp_traces: Vec::new(),
            tmp_vias: Vec::new(),
            seen_traces: vec![0u32; trace_len],
            seen_vias: vec![0u32; via_len],
            stamp: 0,
        }
    }

    #[inline]
    fn ensure_len(&mut self, trace_len: usize, via_len: usize) {
        if self.seen_traces.len() < trace_len {
            self.seen_traces.resize(trace_len, 0);
        }
        if self.seen_vias.len() < via_len {
            self.seen_vias.resize(via_len, 0);
        }
    }
}

struct SpatialBuckets {
    cell_size: f64,
    inv_cell_size: f64,
    bx: usize,
    by: usize,
    trace_buckets: Vec<Vec<usize>>,
    via_buckets: Vec<Vec<usize>>,
}

impl SpatialBuckets {
    fn new(
        width_mm: f64,
        height_mm: f64,
        traces: &[CommittedTrace],
        vias: &[CommittedVia],
    ) -> Self {
        let cell_size = 2.0f64;
        let bx = ((width_mm / cell_size).ceil() as usize).max(1) + 1;
        let by = ((height_mm / cell_size).ceil() as usize).max(1) + 1;
        let mut buckets = Self {
            cell_size,
            inv_cell_size: 1.0 / cell_size,
            bx,
            by,
            trace_buckets: vec![Vec::new(); bx * by],
            via_buckets: vec![Vec::new(); bx * by],
        };
        for (idx, tr) in traces.iter().enumerate() {
            buckets.insert_trace(idx, tr);
        }
        for (idx, via) in vias.iter().enumerate() {
            buckets.insert_via(idx, via);
        }
        buckets
    }

    fn rebuild(&mut self, traces: &[CommittedTrace], vias: &[CommittedVia]) {
        for b in &mut self.trace_buckets {
            b.clear();
        }
        for b in &mut self.via_buckets {
            b.clear();
        }
        for (idx, tr) in traces.iter().enumerate() {
            self.insert_trace(idx, tr);
        }
        for (idx, via) in vias.iter().enumerate() {
            self.insert_via(idx, via);
        }
    }

    #[inline]
    fn insert_trace(&mut self, idx: usize, tr: &CommittedTrace) {
        let (min, max) = tr.geom.aabb();
        let pad = 1.5;
        let x0 = (((min[0] - pad) * self.inv_cell_size).floor() as isize)
            .clamp(0, self.bx as isize - 1) as usize;
        let x1 = (((max[0] + pad) * self.inv_cell_size).floor() as isize)
            .clamp(0, self.bx as isize - 1) as usize;
        let y0 = (((min[1] - pad) * self.inv_cell_size).floor() as isize)
            .clamp(0, self.by as isize - 1) as usize;
        let y1 = (((max[1] + pad) * self.inv_cell_size).floor() as isize)
            .clamp(0, self.by as isize - 1) as usize;
        for cy in y0..=y1 {
            let row = cy * self.bx;
            for cx in x0..=x1 {
                self.trace_buckets[row + cx].push(idx);
            }
        }
    }

    #[inline]
    fn insert_via(&mut self, idx: usize, via: &CommittedVia) {
        let (min, max) = via.pad_geom.aabb();
        let pad = 1.5;
        let x0 = (((min[0] - pad) * self.inv_cell_size).floor() as isize)
            .clamp(0, self.bx as isize - 1) as usize;
        let x1 = (((max[0] + pad) * self.inv_cell_size).floor() as isize)
            .clamp(0, self.bx as isize - 1) as usize;
        let y0 = (((min[1] - pad) * self.inv_cell_size).floor() as isize)
            .clamp(0, self.by as isize - 1) as usize;
        let y1 = (((max[1] + pad) * self.inv_cell_size).floor() as isize)
            .clamp(0, self.by as isize - 1) as usize;
        for cy in y0..=y1 {
            let row = cy * self.bx;
            for cx in x0..=x1 {
                self.via_buckets[row + cx].push(idx);
            }
        }
    }

    fn query_region(&self, min: [f64; 2], max: [f64; 2], margin: f64, q: &mut QueryScratch) {
        q.stamp = q.stamp.wrapping_add(1);
        if q.stamp == 0 {
            q.seen_traces.fill(0);
            q.seen_vias.fill(0);
            q.stamp = 1;
        }
        let s = q.stamp;
        q.tmp_traces.clear();
        q.tmp_vias.clear();

        let _ = self.cell_size;
        let x0 = (((min[0] - margin) * self.inv_cell_size).floor() as isize)
            .clamp(0, self.bx as isize - 1) as usize;
        let x1 = (((max[0] + margin) * self.inv_cell_size).floor() as isize)
            .clamp(0, self.bx as isize - 1) as usize;
        let y0 = (((min[1] - margin) * self.inv_cell_size).floor() as isize)
            .clamp(0, self.by as isize - 1) as usize;
        let y1 = (((max[1] + margin) * self.inv_cell_size).floor() as isize)
            .clamp(0, self.by as isize - 1) as usize;

        for cy in y0..=y1 {
            let row = cy * self.bx;
            for cx in x0..=x1 {
                let b_idx = row + cx;
                for &ti in &self.trace_buckets[b_idx] {
                    if q.seen_traces[ti] != s {
                        q.seen_traces[ti] = s;
                        q.tmp_traces.push(ti);
                    }
                }
                for &vi in &self.via_buckets[b_idx] {
                    if q.seen_vias[vi] != s {
                        q.seen_vias[vi] = s;
                        q.tmp_vias.push(vi);
                    }
                }
            }
        }
    }
}

/// Pads bucketed by the cells their copper or drill can reach, so a clearance check only visits
/// pads that could fail it.
struct PadIndex {
    cell_mm: f64,
    bx: usize,
    by: usize,
    buckets: Vec<Vec<usize>>,
}

impl PadIndex {
    fn new(grid: &GridSpec, options: &RouterOptions, pads: &[PadInfo]) -> Self {
        // Cells no finer than the grid keep the index within the routing node limit.
        let cell_mm = grid.pitch.max(2.0);
        let cells = |length: f64| (length / cell_mm).floor() as usize + 1;
        let (bx, by) = (cells(grid.width_mm), cells(grid.height_mm));
        let mut index = Self {
            cell_mm,
            bx,
            by,
            buckets: vec![Vec::new(); bx * by],
        };
        let reach = grid.max_rule_mm(options) + 1e-3;
        for (idx, pad) in pads.iter().enumerate() {
            let (mut min, mut max) = pad.geom.aabb();
            let drill_r = pad.drill_r.unwrap_or(0.0);
            for axis in 0..2 {
                min[axis] = min[axis].min(pad.center[axis] - drill_r) - reach;
                max[axis] = max[axis].max(pad.center[axis] + drill_r) + reach;
            }
            for cell in index.cells(min, max) {
                index.buckets[cell].push(idx);
            }
        }
        index
    }

    fn cells(&self, min: [f64; 2], max: [f64; 2]) -> impl Iterator<Item = usize> + use<> {
        let cell = |v: f64, n: usize| {
            ((v / self.cell_mm).floor() as isize).clamp(0, n as isize - 1) as usize
        };
        let bx = self.bx;
        let (x0, x1) = (cell(min[0], bx), cell(max[0], bx));
        (cell(min[1], self.by)..=cell(max[1], self.by))
            .flat_map(move |cy| (x0..=x1).map(move |cx| cy * bx + cx))
    }

    /// Every pad within rule distance of `copper`; a pad spanning several cells can repeat.
    fn near(&self, copper: Geom2D) -> impl Iterator<Item = usize> + '_ {
        let (min, max) = copper.aabb();
        self.cells(min, max)
            .flat_map(|cell| self.buckets[cell].iter().copied())
    }
}

struct RouteEnv<'a> {
    pads: &'a [PadInfo],
    pad_index: &'a PadIndex,
    board: &'a PcbBoard,
    grid: &'a GridSpec,
    options: &'a RouterOptions,
    traces: &'a [CommittedTrace],
    vias: &'a [CommittedVia],
    buckets: &'a SpatialBuckets,
}

pub fn route_board(
    board: &mut PcbBoard,
    options: &RouterOptions,
) -> Result<RouteSummary, EdaError> {
    options.validate()?;
    check_pos_finite(board.width_mm, "board.width_mm")?;
    check_pos_finite(board.height_mm, "board.height_mm")?;

    let grid_count = |length: f64| {
        ((length / options.grid_pitch_mm).floor() as usize)
            .checked_add(1)
            .ok_or_else(|| EdaError::resource_limit("routing grid dimension overflow"))
    };
    let nx = grid_count(board.width_mm)?;
    let ny = grid_count(board.height_mm)?;
    let total_nodes = nx
        .checked_mul(ny)
        .and_then(|v| v.checked_mul(2))
        .ok_or_else(|| EdaError::resource_limit("routing grid size overflow"))?;
    if total_nodes > MAX_GRID_NODES_DEFAULT {
        return Err(EdaError::resource_limit(format!(
            "routing grid {nx}x{ny}x2 = {total_nodes} nodes exceeds max_grid_nodes={MAX_GRID_NODES_DEFAULT}"
        )));
    }

    let defaults = DesignRules::default();
    let grid = GridSpec {
        nx,
        ny,
        pitch: options.grid_pitch_mm,
        width_mm: board.width_mm,
        height_mm: board.height_mm,
        edge_clearance_mm: defaults.min_edge_clearance_mm.max(options.clearance_mm),
        drill_to_copper_mm: defaults.min_drill_to_copper_mm,
        drill_to_drill_mm: defaults.min_drill_to_drill_mm,
    };

    let resolved_pads = board.resolved_pads()?;
    let pads: Vec<PadInfo> = resolved_pads.iter().map(pad_to_info).collect();
    let pad_index = PadIndex::new(&grid, options, &pads);

    let mut missing_nets = Vec::new();
    let mut nets_to_route = Vec::new();

    for net in &board.netlist.nets {
        if net.pins.len() <= 1 {
            continue;
        }
        let mut pad_indices = Vec::with_capacity(net.pins.len());
        let mut ok = true;
        for pr in &net.pins {
            if let Some(idx) = resolved_pads.iter().position(|p| &p.pin_ref == pr) {
                pad_indices.push(idx);
            } else {
                ok = false;
                break;
            }
        }
        if !ok {
            missing_nets.push(net.name.clone());
            continue;
        }
        let mst_score = compute_mst_length(&pad_indices, &pads);
        nets_to_route.push(NetWork {
            net_id: net.id,
            name: net.name.clone(),
            pad_indices,
            mst_score,
        });
    }

    if !missing_nets.is_empty() {
        return Err(EdaError::RoutingFailed {
            unrouted_nets: missing_nets,
            detail: "one or more net pins have no footprint placement on the board".to_string(),
        });
    }

    nets_to_route.sort_by(|a, b| {
        a.mst_score
            .total_cmp(&b.mst_score)
            .then_with(|| a.net_id.cmp(&b.net_id))
    });

    let mut traces: Vec<CommittedTrace> = board
        .traces
        .iter()
        .map(|t| CommittedTrace {
            net_id: t.net_id,
            layer: t.layer,
            start: t.start,
            end: t.end,
            width_mm: t.width_mm,
            geom: Geom2D::Capsule {
                a: t.start,
                b: t.end,
                radius: t.width_mm * 0.5,
            },
            fixed: true,
        })
        .collect();

    let mut vias: Vec<CommittedVia> = board
        .vias
        .iter()
        .map(|v| CommittedVia {
            net_id: v.net_id,
            center: [v.x_mm, v.y_mm],
            pad_diameter_mm: v.pad_diameter_mm,
            drill_mm: v.drill_mm,
            pad_geom: Geom2D::Disk {
                center: [v.x_mm, v.y_mm],
                radius: v.pad_diameter_mm * 0.5,
            },
            drill_r: v.drill_mm * 0.5,
            fixed: true,
        })
        .collect();

    let initial_drc = run_drc(board, &defaults)?;
    let already_routed: BTreeSet<NetId> = nets_to_route
        .iter()
        .filter(|nw| {
            !initial_drc.violations.iter().any(|v| {
                v.kind == DrcViolationKind::UnroutedNet
                    && v.detail.contains(&format!("`{}`", nw.name))
            })
        })
        .map(|nw| nw.net_id)
        .collect();

    let mut routed_set: BTreeSet<NetId> = if !board.traces.is_empty() || !board.vias.is_empty() {
        already_routed
    } else {
        BTreeSet::new()
    };

    let mut buckets = SpatialBuckets::new(grid.width_mm, grid.height_mm, &traces, &vias);
    let mut query_scratch = QueryScratch::new(traces.len(), vias.len());
    let mut astar_scratch = AstarScratch::new(total_nodes);

    let mut unrouted: Vec<usize> = Vec::new();
    for (idx, nw) in nets_to_route.iter().enumerate() {
        if routed_set.contains(&nw.net_id) {
            continue;
        }
        if route_single_net(
            nw,
            &pads,
            &pad_index,
            board,
            &grid,
            options,
            &mut traces,
            &mut vias,
            &mut buckets,
            &mut query_scratch,
            &mut astar_scratch,
        )? {
            routed_set.insert(nw.net_id);
        } else {
            unrouted.push(idx);
        }
    }

    let mut pass = 0usize;
    while !unrouted.is_empty() && pass < options.max_ripup_passes {
        pass += 1;
        let target_idx = unrouted[0];
        let target_net = &nets_to_route[target_idx];

        let blockers = find_blocking_nets(
            target_net, &pads, &pad_index, board, &grid, options, &traces, &vias,
        );

        let mut ripped_indices = Vec::new();
        if !blockers.is_empty() {
            traces.retain(|t| t.fixed || !blockers.contains(&t.net_id));
            vias.retain(|v| v.fixed || !blockers.contains(&v.net_id));
            for (idx, nw) in nets_to_route.iter().enumerate() {
                if blockers.contains(&nw.net_id) {
                    routed_set.remove(&nw.net_id);
                    ripped_indices.push(idx);
                }
            }
        } else {
            traces.retain(|t| t.fixed);
            vias.retain(|v| v.fixed);
            for (idx, nw) in nets_to_route.iter().enumerate() {
                if routed_set.remove(&nw.net_id) {
                    ripped_indices.push(idx);
                }
            }
        }
        buckets.rebuild(&traces, &vias);
        query_scratch.ensure_len(traces.len(), vias.len());

        let mut retry_order = Vec::new();
        for &u in &unrouted {
            retry_order.push(u);
        }
        for r in ripped_indices {
            if !retry_order.contains(&r) {
                retry_order.push(r);
            }
        }

        let mut next_unrouted = Vec::new();
        for idx in retry_order {
            let nw = &nets_to_route[idx];
            if routed_set.contains(&nw.net_id) {
                continue;
            }
            if route_single_net(
                nw,
                &pads,
                &pad_index,
                board,
                &grid,
                options,
                &mut traces,
                &mut vias,
                &mut buckets,
                &mut query_scratch,
                &mut astar_scratch,
            )? {
                routed_set.insert(nw.net_id);
            } else {
                next_unrouted.push(idx);
            }
        }
        unrouted = next_unrouted;
    }

    board.traces = traces
        .iter()
        .map(|t| TraceSegment {
            net_id: t.net_id,
            layer: t.layer,
            start: t.start,
            end: t.end,
            width_mm: t.width_mm,
        })
        .collect();
    board.vias = vias
        .iter()
        .map(|v| Via {
            net_id: v.net_id,
            x_mm: v.center[0],
            y_mm: v.center[1],
            pad_diameter_mm: v.pad_diameter_mm,
            drill_mm: v.drill_mm,
        })
        .collect();

    if !unrouted.is_empty() {
        let failed_names: Vec<String> = unrouted
            .iter()
            .map(|&i| nets_to_route[i].name.clone())
            .collect();
        return Err(EdaError::RoutingFailed {
            unrouted_nets: failed_names,
            detail: format!("failed after {pass} rip-up pass(es)"),
        });
    }

    let total_wirelength_mm = board
        .traces
        .iter()
        .map(|t| dist_point_point(t.start, t.end))
        .sum();

    Ok(RouteSummary {
        routed_nets: board.netlist.nets.len(),
        total_nets: board.netlist.nets.len(),
        trace_segment_count: board.traces.len(),
        via_count: board.vias.len(),
        total_wirelength_mm,
    })
}

fn pad_to_info(pad: &ResolvedPad) -> PadInfo {
    let geom = Geom2D::from_pad(pad);
    let (min, max) = geom.aabb();
    let max_radius = ((max[0] - min[0]) * 0.5).hypot((max[1] - min[1]) * 0.5);
    PadInfo {
        net_id: pad.net_id,
        layers: pad.layers,
        center: [pad.x_mm, pad.y_mm],
        geom,
        drill_r: pad.drill_mm.map(|d| d * 0.5),
        max_radius,
    }
}

fn compute_mst_length(pad_indices: &[usize], pads: &[PadInfo]) -> f64 {
    if pad_indices.len() <= 1 {
        return 0.0;
    }
    let n = pad_indices.len();
    let mut in_tree = vec![false; n];
    let mut min_dist = vec![f64::INFINITY; n];
    min_dist[0] = 0.0;
    let mut total = 0.0;

    for _ in 0..n {
        let mut best = 0;
        let mut best_d = f64::INFINITY;
        for i in 0..n {
            if !in_tree[i] && min_dist[i] < best_d {
                best_d = min_dist[i];
                best = i;
            }
        }
        in_tree[best] = true;
        total += best_d;
        for v in 0..n {
            if !in_tree[v] {
                let d =
                    dist_point_point(pads[pad_indices[best]].center, pads[pad_indices[v]].center);
                if d < min_dist[v] {
                    min_dist[v] = d;
                }
            }
        }
    }
    total
}

fn mst_order(pad_indices: &[usize], pads: &[PadInfo]) -> Vec<(usize, usize)> {
    let n = pad_indices.len();
    if n <= 1 {
        return Vec::new();
    }
    let mut in_tree = vec![false; n];
    let mut min_dist = vec![f64::INFINITY; n];
    let mut parent = vec![0usize; n];
    min_dist[0] = 0.0;
    let mut order = Vec::with_capacity(n - 1);

    for step in 0..n {
        let mut best = 0;
        let mut best_d = f64::INFINITY;
        for i in 0..n {
            if !in_tree[i] && min_dist[i] < best_d {
                best_d = min_dist[i];
                best = i;
            }
        }
        in_tree[best] = true;
        if step > 0 {
            order.push((pad_indices[parent[best]], pad_indices[best]));
        }
        for v in 0..n {
            if !in_tree[v] {
                let d =
                    dist_point_point(pads[pad_indices[best]].center, pads[pad_indices[v]].center);
                if d < min_dist[v] {
                    min_dist[v] = d;
                    parent[v] = best;
                }
            }
        }
    }
    order
}

fn segment_static_clear(
    a: [f64; 2],
    b: [f64; 2],
    layer: Layer,
    net_id: NetId,
    env: &RouteEnv<'_>,
) -> bool {
    let seg = Geom2D::Capsule {
        a,
        b,
        radius: env.options.trace_width_mm * 0.5,
    };
    if seg.min_edge_clearance(env.grid.width_mm, env.grid.height_mm)
        < env.grid.edge_clearance_mm + MARGIN_EPS
    {
        return false;
    }
    for k in &env.board.keepouts {
        if let Some(kl) = k.layer
            && kl != layer
        {
            continue;
        }
        let k_geom = Geom2D::Rect {
            min: [k.min_x_mm, k.min_y_mm],
            max: [k.max_x_mm, k.max_y_mm],
        };
        if geom_distance_lt(seg, k_geom, MARGIN_EPS) {
            return false;
        }
    }

    let clr_limit = env.options.clearance_mm + MARGIN_EPS;
    let drill_limit = env.grid.drill_to_copper_mm + MARGIN_EPS;
    for pad in env.pad_index.near(seg).map(|idx| &env.pads[idx]) {
        if pad.net_id == Some(net_id) {
            continue;
        }
        if pad.layers.includes(layer) && geom_distance_lt(seg, pad.geom, clr_limit) {
            return false;
        }
        if let Some(drill_r) = pad.drill_r {
            let drill_disk = Geom2D::Disk {
                center: pad.center,
                radius: drill_r,
            };
            if geom_distance_lt(seg, drill_disk, drill_limit) {
                return false;
            }
        }
    }
    for hole in &env.board.mounting_holes {
        let drill_disk = Geom2D::Disk {
            center: [hole.x_mm, hole.y_mm],
            radius: hole.drill_mm * 0.5,
        };
        if geom_distance_lt(seg, drill_disk, drill_limit) {
            return false;
        }
    }
    true
}

fn segment_clear_for_net(
    a: [f64; 2],
    b: [f64; 2],
    layer: Layer,
    net_id: NetId,
    env: &RouteEnv<'_>,
    q: &mut QueryScratch,
) -> bool {
    if !segment_static_clear(a, b, layer, net_id, env) {
        return false;
    }

    let seg = Geom2D::Capsule {
        a,
        b,
        radius: env.options.trace_width_mm * 0.5,
    };
    let (min, max) = seg.aabb();
    let query_margin = env.options.clearance_mm
        + env.options.via_pad_mm * 0.5
        + env.grid.drill_to_copper_mm
        + env.options.trace_width_mm
        + 0.2;
    env.buckets.query_region(min, max, query_margin, q);

    let clr_limit = env.options.clearance_mm + MARGIN_EPS;
    let drill_limit = env.grid.drill_to_copper_mm + MARGIN_EPS;
    let is_diag = (a[0] - b[0]).abs() > 1e-6 && (a[1] - b[1]).abs() > 1e-6;
    for &ti in &q.tmp_traces {
        let tr = &env.traces[ti];
        if tr.net_id == net_id || tr.layer != layer {
            continue;
        }
        if geom_distance_lt(seg, tr.geom, clr_limit) {
            return false;
        }
        if is_diag {
            let cross_a = [a[0], b[1]];
            let cross_b = [b[0], a[1]];
            if segments_intersect(cross_a, cross_b, tr.start, tr.end) {
                return false;
            }
        }
    }

    for &vi in &q.tmp_vias {
        let via = &env.vias[vi];
        if via.net_id == net_id {
            continue;
        }
        if geom_distance_lt(seg, via.pad_geom, clr_limit) {
            return false;
        }
        let drill_disk = Geom2D::Disk {
            center: via.center,
            radius: via.drill_r,
        };
        if geom_distance_lt(seg, drill_disk, drill_limit) {
            return false;
        }
    }

    true
}

fn via_allowed_for_net(
    pos: [f64; 2],
    net_id: NetId,
    env: &RouteEnv<'_>,
    q: &mut QueryScratch,
) -> (bool, bool) {
    let query_margin = env.options.via_pad_mm * 0.5 + env.grid.max_rule_mm(env.options) + 1e-3;
    env.buckets.query_region(pos, pos, query_margin, q);

    for via in q.tmp_vias.iter().map(|&vi| &env.vias[vi]) {
        if via.net_id == net_id && dist_point_point(pos, via.center) <= 1e-6 {
            return (true, true);
        }
    }

    let via_pad_r = env.options.via_pad_mm * 0.5;
    let via_drill_r = env.options.via_drill_mm * 0.5;
    let via_pad_geom = Geom2D::Disk {
        center: pos,
        radius: via_pad_r,
    };
    let via_drill_geom = Geom2D::Disk {
        center: pos,
        radius: via_drill_r,
    };

    if via_pad_geom.min_edge_clearance(env.grid.width_mm, env.grid.height_mm)
        < env.grid.edge_clearance_mm + MARGIN_EPS
    {
        return (false, false);
    }

    let clr_limit = env.options.clearance_mm + MARGIN_EPS;
    let d2c_limit = env.grid.drill_to_copper_mm + MARGIN_EPS;
    let d2d_limit = env.grid.drill_to_drill_mm + MARGIN_EPS;

    for k in &env.board.keepouts {
        let k_geom = Geom2D::Rect {
            min: [k.min_x_mm, k.min_y_mm],
            max: [k.max_x_mm, k.max_y_mm],
        };
        if geom_distance_lt(via_pad_geom, k_geom, MARGIN_EPS) {
            return (false, false);
        }
    }

    for pad in env.pad_index.near(via_pad_geom).map(|idx| &env.pads[idx]) {
        if let Some(drill_r) = pad.drill_r {
            let lim = d2d_limit + via_drill_r + drill_r;
            let dx = pos[0] - pad.center[0];
            let dy = pos[1] - pad.center[1];
            if dx * dx + dy * dy < lim * lim {
                return (false, false);
            }
        }
        if pad.net_id == Some(net_id) {
            continue;
        }
        if geom_distance_lt(via_pad_geom, pad.geom, clr_limit) {
            return (false, false);
        }
        if geom_distance_lt(via_drill_geom, pad.geom, d2c_limit) {
            return (false, false);
        }
    }

    for hole in &env.board.mounting_holes {
        let hole_center = [hole.x_mm, hole.y_mm];
        let hole_r = hole.drill_mm * 0.5;
        let lim = d2d_limit + via_drill_r + hole_r;
        let dx = pos[0] - hole_center[0];
        let dy = pos[1] - hole_center[1];
        if dx * dx + dy * dy < lim * lim {
            return (false, false);
        }
        let hole_disk = Geom2D::Disk {
            center: hole_center,
            radius: hole_r,
        };
        if geom_distance_lt(via_pad_geom, hole_disk, d2c_limit) {
            return (false, false);
        }
    }

    for tr in q.tmp_traces.iter().map(|&ti| &env.traces[ti]) {
        if tr.net_id == net_id {
            continue;
        }
        if geom_distance_lt(via_pad_geom, tr.geom, clr_limit) {
            return (false, false);
        }
        if geom_distance_lt(via_drill_geom, tr.geom, d2c_limit) {
            return (false, false);
        }
    }

    for via in q.tmp_vias.iter().map(|&vi| &env.vias[vi]) {
        let lim = d2d_limit + via_drill_r + via.drill_r;
        let dx = pos[0] - via.center[0];
        let dy = pos[1] - via.center[1];
        if dx * dx + dy * dy < lim * lim {
            return (false, false);
        }
        if via.net_id == net_id {
            continue;
        }
        if geom_distance_lt(via_pad_geom, via.pad_geom, clr_limit) {
            return (false, false);
        }
        if geom_distance_lt(via_drill_geom, via.pad_geom, d2c_limit) {
            return (false, false);
        }
        let foreign_drill = Geom2D::Disk {
            center: via.center,
            radius: via.drill_r,
        };
        if geom_distance_lt(via_pad_geom, foreign_drill, d2c_limit) {
            return (false, false);
        }
    }

    (true, false)
}

fn find_snap_anchors_for_pad(
    pad: &PadInfo,
    net_id: NetId,
    env: &RouteEnv<'_>,
    q: &mut QueryScratch,
    static_only: bool,
) -> Vec<SnapAnchor> {
    let mut anchors = Vec::new();
    let search_r = (pad.max_radius + 1.5 * env.grid.pitch).max(1.5 * env.grid.pitch);
    let ix_min = (((pad.center[0] - search_r) / env.grid.pitch).floor() as isize)
        .clamp(0, env.grid.nx as isize - 1) as usize;
    let ix_max = (((pad.center[0] + search_r) / env.grid.pitch).ceil() as isize)
        .clamp(0, env.grid.nx as isize - 1) as usize;
    let iy_min = (((pad.center[1] - search_r) / env.grid.pitch).floor() as isize)
        .clamp(0, env.grid.ny as isize - 1) as usize;
    let iy_max = (((pad.center[1] + search_r) / env.grid.pitch).ceil() as isize)
        .clamp(0, env.grid.ny as isize - 1) as usize;

    let layers: &[Layer] = match pad.layers {
        PadLayers::TopOnly => &[Layer::TopCopper],
        PadLayers::BottomOnly => &[Layer::BottomCopper],
        PadLayers::ThroughHole => &[Layer::TopCopper, Layer::BottomCopper],
    };

    for &layer in layers {
        for iy in iy_min..=iy_max {
            for ix in ix_min..=ix_max {
                let gp = env.grid.xy(ix, iy);
                let stub_len = dist_point_point(pad.center, gp);
                if stub_len > search_r + 1e-9 {
                    continue;
                }
                let ok = if static_only {
                    segment_static_clear(pad.center, gp, layer, net_id, env)
                } else {
                    segment_clear_for_net(pad.center, gp, layer, net_id, env, q)
                };
                if ok {
                    anchors.push(SnapAnchor {
                        gx: ix,
                        gy: iy,
                        layer_idx: layer.index(),
                        pad_center: pad.center,
                        stub_len,
                    });
                }
            }
        }
    }

    anchors.sort_by(|a, b| a.stub_len.total_cmp(&b.stub_len));
    anchors
}

#[allow(clippy::too_many_arguments)]
fn route_single_net(
    net: &NetWork,
    pads: &[PadInfo],
    pad_index: &PadIndex,
    board: &PcbBoard,
    grid: &GridSpec,
    options: &RouterOptions,
    traces: &mut Vec<CommittedTrace>,
    vias: &mut Vec<CommittedVia>,
    buckets: &mut SpatialBuckets,
    q: &mut QueryScratch,
    scratch: &mut AstarScratch,
) -> Result<bool, EdaError> {
    let edges = mst_order(&net.pad_indices, pads);
    if edges.is_empty() {
        return Ok(true);
    }

    let snapshot_traces_len = traces.len();
    let snapshot_vias_len = vias.len();

    let mut routed_tree_nodes: Vec<usize> = Vec::new();
    let mut routed_tree_set: BTreeSet<usize> = BTreeSet::new();

    for (edge_idx, &(src_pad_idx, dst_pad_idx)) in edges.iter().enumerate() {
        q.ensure_len(traces.len(), vias.len());
        let env = RouteEnv {
            pads,
            pad_index,
            board,
            grid,
            options,
            traces,
            vias,
            buckets,
        };

        let src_anchors = if edge_idx == 0 {
            find_snap_anchors_for_pad(&pads[src_pad_idx], net.net_id, &env, q, false)
        } else {
            Vec::new()
        };

        let dst_anchors =
            find_snap_anchors_for_pad(&pads[dst_pad_idx], net.net_id, &env, q, false);

        if (edge_idx == 0 && src_anchors.is_empty()) || dst_anchors.is_empty() {
            if traces.len() != snapshot_traces_len || vias.len() != snapshot_vias_len {
                traces.truncate(snapshot_traces_len);
                vias.truncate(snapshot_vias_len);
                buckets.rebuild(traces, vias);
            }
            return Ok(false);
        }

        let mut source_map: BTreeMap<usize, Option<SnapAnchor>> = BTreeMap::new();
        if edge_idx == 0 {
            for a in src_anchors {
                let nid = grid.node_id(a.layer_idx, a.gx, a.gy);
                source_map.entry(nid).or_insert(Some(a));
            }
        } else {
            for &nid in &routed_tree_nodes {
                source_map.insert(nid, None);
            }
            let extra =
                find_snap_anchors_for_pad(&pads[src_pad_idx], net.net_id, &env, q, false);
            for a in extra {
                let nid = grid.node_id(a.layer_idx, a.gx, a.gy);
                source_map.entry(nid).or_insert(Some(a));
            }
        }

        let mut goal_map: BTreeMap<usize, SnapAnchor> = BTreeMap::new();
        for a in dst_anchors {
            let nid = grid.node_id(a.layer_idx, a.gx, a.gy);
            goal_map.entry(nid).or_insert(a);
        }

        let Some((path_nodes, used_src_anchor, used_dst_anchor)) =
            astar_route(net.net_id, &source_map, &goal_map, &env, q, scratch)
        else {
            if traces.len() != snapshot_traces_len || vias.len() != snapshot_vias_len {
                traces.truncate(snapshot_traces_len);
                vias.truncate(snapshot_vias_len);
                buckets.rebuild(traces, vias);
            }
            return Ok(false);
        };

        let prev_t = traces.len();
        let prev_v = vias.len();
        commit_path(
            net.net_id,
            &path_nodes,
            used_src_anchor,
            used_dst_anchor,
            grid,
            options,
            traces,
            vias,
            &mut routed_tree_nodes,
            &mut routed_tree_set,
        );
        for (ti, tr) in traces.iter().enumerate().skip(prev_t) {
            buckets.insert_trace(ti, tr);
        }
        for (vi, via) in vias.iter().enumerate().skip(prev_v) {
            buckets.insert_via(vi, via);
        }
    }

    Ok(true)
}

fn astar_route(
    net_id: NetId,
    sources: &BTreeMap<usize, Option<SnapAnchor>>,
    goals: &BTreeMap<usize, SnapAnchor>,
    env: &RouteEnv<'_>,
    q: &mut QueryScratch,
    scratch: &mut AstarScratch,
) -> Option<(Vec<usize>, Option<SnapAnchor>, SnapAnchor)> {
    let epoch = scratch.next_epoch();

    let mut goal_coords: Vec<[f64; 2]> = Vec::with_capacity(goals.len());
    for (&nid, &anchor) in goals {
        scratch.goal_gen[nid] = epoch;
        scratch.goal_anchor[nid] = anchor;
        let (_, gx, gy) = env.grid.decode(nid);
        goal_coords.push(env.grid.xy(gx, gy));
    }

    let heuristic = |ix: usize, iy: usize| -> f64 {
        let p = env.grid.xy(ix, iy);
        let mut min_d2 = f64::INFINITY;
        for &g in &goal_coords {
            let dx = p[0] - g[0];
            let dy = p[1] - g[1];
            let d2 = dx * dx + dy * dy;
            if d2 < min_d2 {
                min_d2 = d2;
            }
        }
        min_d2.sqrt()
    };

    for (&nid, &anchor_opt) in sources {
        let init_g = anchor_opt.map_or(0.0, |a| a.stub_len);
        let (_, ix, iy) = env.grid.decode(nid);
        scratch.seen_gen[nid] = epoch;
        scratch.g_score[nid] = init_g;
        scratch.parent[nid] = usize::MAX;
        scratch.parent_dir[nid] = 255;
        scratch.heap.push(HeapItem {
            f_cost: init_g + heuristic(ix, iy),
            g_cost: init_g,
            node: nid,
        });
    }

    const CARDINAL_DIRS: [(isize, isize, u8); 4] = [(1, 0, 0), (-1, 0, 1), (0, 1, 2), (0, -1, 3)];
    const OCTILINEAR_DIRS: [(isize, isize, u8); 8] = [
        (1, 0, 0),
        (-1, 0, 1),
        (0, 1, 2),
        (0, -1, 3),
        (1, 1, 4),
        (1, -1, 5),
        (-1, 1, 6),
        (-1, -1, 7),
    ];

    let dirs: &[(isize, isize, u8)] = if env.options.octilinear {
        &OCTILINEAR_DIRS
    } else {
        &CARDINAL_DIRS
    };
    let pitch = env.grid.pitch;
    let diag_pitch = pitch * std::f64::consts::SQRT_2;
    let bend_cost = env.options.bend_cost;
    let nx_i_max = env.grid.nx as isize;
    let ny_i_max = env.grid.ny as isize;
    let layer_size = env.grid.layer_size();

    let mut reached_goal: Option<(usize, f64)> = None;

    while let Some(cur) = scratch.heap.pop() {
        if let Some((_, best_goal_g)) = reached_goal
            && cur.f_cost >= best_goal_g
        {
            break;
        }
        if scratch.closed_gen[cur.node] == epoch {
            continue;
        }
        scratch.closed_gen[cur.node] = epoch;

        if scratch.goal_gen[cur.node] == epoch {
            let total_g = cur.g_cost + scratch.goal_anchor[cur.node].stub_len;
            if reached_goal.is_none_or(|(_, bg)| total_g < bg) {
                reached_goal = Some((cur.node, total_g));
            }
            continue;
        }

        let (layer_idx, ix, iy) = env.grid.decode(cur.node);
        let layer = Layer::from_index(layer_idx).unwrap();
        let cur_p = env.grid.xy(ix, iy);
        let cur_dir = scratch.parent_dir[cur.node];
        let layer_base = layer_idx * layer_size;

        for &(dx, dy, dir_code) in dirs {
            let nx_i = ix as isize + dx;
            let ny_i = iy as isize + dy;
            if nx_i < 0 || ny_i < 0 || nx_i >= nx_i_max || ny_i >= ny_i_max {
                continue;
            }
            let nx_u = nx_i as usize;
            let ny_u = ny_i as usize;
            let next_node = layer_base + ny_u * env.grid.nx + nx_u;
            if scratch.closed_gen[next_node] == epoch {
                continue;
            }

            let step_len = if dx != 0 && dy != 0 { diag_pitch } else { pitch };
            let bend = if cur_dir != 255 && cur_dir != dir_code {
                bend_cost
            } else {
                0.0
            };
            let next_g = cur.g_cost + step_len + bend;
            if scratch.seen_gen[next_node] == epoch && next_g >= scratch.g_score[next_node] {
                continue;
            }

            let next_p = env.grid.xy(nx_u, ny_u);
            if !segment_clear_for_net(cur_p, next_p, layer, net_id, env, q) {
                continue;
            }

            scratch.seen_gen[next_node] = epoch;
            scratch.g_score[next_node] = next_g;
            scratch.parent[next_node] = cur.node;
            scratch.parent_dir[next_node] = dir_code;
            scratch.heap.push(HeapItem {
                f_cost: next_g + heuristic(nx_u, ny_u),
                g_cost: next_g,
                node: next_node,
            });
        }

        let other_layer_idx = 1 - layer_idx;
        let via_node = other_layer_idx * layer_size + iy * env.grid.nx + ix;
        if scratch.closed_gen[via_node] != epoch
            && (scratch.seen_gen[via_node] != epoch || cur.g_cost < scratch.g_score[via_node])
        {
            let (allowed, exists) = via_allowed_for_net(cur_p, net_id, env, q);
            if allowed {
                let v_cost = if exists { 0.0 } else { env.options.via_cost };
                let next_g = cur.g_cost + v_cost;
                if scratch.seen_gen[via_node] != epoch || next_g < scratch.g_score[via_node] {
                    scratch.seen_gen[via_node] = epoch;
                    scratch.g_score[via_node] = next_g;
                    scratch.parent[via_node] = cur.node;
                    scratch.parent_dir[via_node] = 254;
                    scratch.heap.push(HeapItem {
                        f_cost: next_g + heuristic(ix, iy),
                        g_cost: next_g,
                        node: via_node,
                    });
                }
            }
        }
    }

    let (goal_node, _) = reached_goal?;
    let mut path = Vec::new();
    let mut cur = goal_node;
    while cur != usize::MAX {
        path.push(cur);
        if sources.contains_key(&cur) && scratch.parent[cur] == usize::MAX {
            break;
        }
        cur = scratch.parent[cur];
    }
    path.reverse();

    let start_node = *path.first()?;
    let src_anchor = sources.get(&start_node).copied().flatten();
    let dst_anchor = *goals.get(&goal_node)?;
    Some((path, src_anchor, dst_anchor))
}

#[allow(clippy::too_many_arguments)]
fn commit_path(
    net_id: NetId,
    path_nodes: &[usize],
    src_anchor: Option<SnapAnchor>,
    dst_anchor: SnapAnchor,
    grid: &GridSpec,
    options: &RouterOptions,
    traces: &mut Vec<CommittedTrace>,
    vias: &mut Vec<CommittedVia>,
    routed_tree_nodes: &mut Vec<usize>,
    routed_tree_set: &mut BTreeSet<usize>,
) {
    for &nid in path_nodes {
        if routed_tree_set.insert(nid) {
            routed_tree_nodes.push(nid);
        }
    }

    let mut raw_segments: Vec<(Layer, [f64; 2], [f64; 2])> = Vec::new();

    if let Some(a) = src_anchor
        && a.stub_len > 1e-6
    {
        let layer = Layer::from_index(a.layer_idx).unwrap();
        raw_segments.push((layer, a.pad_center, grid.xy(a.gx, a.gy)));
    }

    for win in path_nodes.windows(2) {
        let (l0, x0, y0) = grid.decode(win[0]);
        let (l1, x1, y1) = grid.decode(win[1]);
        if l0 != l1 {
            let pos = grid.xy(x0, y0);
            let exists = vias
                .iter()
                .any(|v| v.net_id == net_id && dist_point_point(v.center, pos) <= 1e-6);
            if !exists {
                vias.push(CommittedVia {
                    net_id,
                    center: pos,
                    pad_diameter_mm: options.via_pad_mm,
                    drill_mm: options.via_drill_mm,
                    pad_geom: Geom2D::Disk {
                        center: pos,
                        radius: options.via_pad_mm * 0.5,
                    },
                    drill_r: options.via_drill_mm * 0.5,
                    fixed: false,
                });
            }
        } else {
            let layer = Layer::from_index(l0).unwrap();
            raw_segments.push((layer, grid.xy(x0, y0), grid.xy(x1, y1)));
        }
    }

    if dst_anchor.stub_len > 1e-6 {
        let layer = Layer::from_index(dst_anchor.layer_idx).unwrap();
        raw_segments.push((
            layer,
            grid.xy(dst_anchor.gx, dst_anchor.gy),
            dst_anchor.pad_center,
        ));
    }

    let mut merged: Vec<(Layer, [f64; 2], [f64; 2])> = Vec::new();
    for (layer, a, b) in raw_segments {
        if dist_point_point(a, b) <= 1e-9 {
            continue;
        }
        if let Some(last) = merged.last_mut()
            && last.0 == layer
            && dist_point_point(last.2, a) <= 1e-9
            && are_collinear_same_dir(last.1, last.2, b)
        {
            last.2 = b;
            continue;
        }
        merged.push((layer, a, b));
    }

    for (layer, start, end) in merged {
        traces.push(CommittedTrace {
            net_id,
            layer,
            start,
            end,
            width_mm: options.trace_width_mm,
            geom: Geom2D::Capsule {
                a: start,
                b: end,
                radius: options.trace_width_mm * 0.5,
            },
            fixed: false,
        });
    }
}

fn are_collinear_same_dir(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> bool {
    let abx = b[0] - a[0];
    let aby = b[1] - a[1];
    let bcx = c[0] - b[0];
    let bcy = c[1] - b[1];
    let len_ab = abx.hypot(aby);
    let len_bc = bcx.hypot(bcy);
    if len_ab <= 1e-12 || len_bc <= 1e-12 {
        return false;
    }
    let cross = (abx * bcy - aby * bcx) / (len_ab * len_bc);
    let dot = (abx * bcx + aby * bcy) / (len_ab * len_bc);
    cross.abs() <= 1e-9 && dot > 0.999999
}

#[allow(clippy::too_many_arguments)]
fn find_blocking_nets(
    net: &NetWork,
    pads: &[PadInfo],
    pad_index: &PadIndex,
    board: &PcbBoard,
    grid: &GridSpec,
    options: &RouterOptions,
    traces: &[CommittedTrace],
    vias: &[CommittedVia],
) -> BTreeSet<NetId> {
    let mut blockers = BTreeSet::new();
    let edges = mst_order(&net.pad_indices, pads);
    if edges.is_empty() {
        return blockers;
    }

    let buckets = SpatialBuckets::new(grid.width_mm, grid.height_mm, traces, vias);
    let mut q = QueryScratch::new(traces.len(), vias.len());
    let env = RouteEnv {
        pads,
        pad_index,
        board,
        grid,
        options,
        traces,
        vias,
        buckets: &buckets,
    };

    for &(src_idx, dst_idx) in &edges {
        let src_anchors = find_snap_anchors_for_pad(&pads[src_idx], net.net_id, &env, &mut q, true);
        let dst_anchors = find_snap_anchors_for_pad(&pads[dst_idx], net.net_id, &env, &mut q, true);
        if src_anchors.is_empty() || dst_anchors.is_empty() {
            continue;
        }

        let start_node = grid.node_id(
            src_anchors[0].layer_idx,
            src_anchors[0].gx,
            src_anchors[0].gy,
        );
        let goal_node = grid.node_id(
            dst_anchors[0].layer_idx,
            dst_anchors[0].gx,
            dst_anchors[0].gy,
        );
        let goal_p = grid.xy(dst_anchors[0].gx, dst_anchors[0].gy);

        let total_nodes = 2 * grid.layer_size();
        let mut g_score = vec![f64::INFINITY; total_nodes];
        let mut parent = vec![usize::MAX; total_nodes];
        let mut closed = vec![false; total_nodes];
        let mut heap = BinaryHeap::new();

        g_score[start_node] = 0.0;
        heap.push(HeapItem {
            f_cost: dist_point_point(grid.xy(src_anchors[0].gx, src_anchors[0].gy), goal_p),
            g_cost: 0.0,
            node: start_node,
        });

        const DIRS: [(isize, isize); 4] = [(1, 0), (-1, 0), (0, 1), (0, -1)];
        let mut found = false;

        while let Some(cur) = heap.pop() {
            if cur.node == goal_node {
                found = true;
                break;
            }
            if closed[cur.node] {
                continue;
            }
            closed[cur.node] = true;

            let (l_idx, ix, iy) = grid.decode(cur.node);
            let layer = Layer::from_index(l_idx).unwrap();
            let p = grid.xy(ix, iy);

            for &(ox, oy) in &DIRS {
                let nx_i = ix as isize + ox;
                let ny_i = iy as isize + oy;
                if nx_i < 0 || ny_i < 0 || nx_i >= grid.nx as isize || ny_i >= grid.ny as isize {
                    continue;
                }
                let nx_u = nx_i as usize;
                let ny_u = ny_i as usize;
                let next_node = grid.node_id(l_idx, nx_u, ny_u);
                if closed[next_node] {
                    continue;
                }
                let np = grid.xy(nx_u, ny_u);
                if !segment_static_clear(p, np, layer, net.net_id, &env) {
                    continue;
                }

                let seg = Geom2D::Capsule {
                    a: p,
                    b: np,
                    radius: options.trace_width_mm * 0.5,
                };
                let (min, max) = seg.aabb();
                buckets.query_region(
                    min,
                    max,
                    options.clearance_mm + options.via_pad_mm + 0.5,
                    &mut q,
                );
                let mut penalty = 0.0;
                for &ti in &q.tmp_traces {
                    let tr = &traces[ti];
                    if tr.net_id != net.net_id
                        && tr.layer == layer
                        && geom_distance(seg, tr.geom) < options.clearance_mm + MARGIN_EPS
                    {
                        penalty += if tr.fixed { 1e6 } else { 50.0 };
                    }
                }
                for &vi in &q.tmp_vias {
                    let via = &vias[vi];
                    if via.net_id != net.net_id
                        && geom_distance(seg, via.pad_geom) < options.clearance_mm + MARGIN_EPS
                    {
                        penalty += if via.fixed { 1e6 } else { 50.0 };
                    }
                }

                let next_g = cur.g_cost + grid.pitch + penalty;
                if next_g < g_score[next_node] {
                    g_score[next_node] = next_g;
                    parent[next_node] = cur.node;
                    heap.push(HeapItem {
                        f_cost: next_g + dist_point_point(np, goal_p),
                        g_cost: next_g,
                        node: next_node,
                    });
                }
            }

            let via_node = grid.node_id(1 - l_idx, ix, iy);
            if !closed[via_node] {
                let mut static_via_ok = dist_point_aabb(
                    p,
                    [grid.edge_clearance_mm + options.via_pad_mm * 0.5; 2],
                    [
                        grid.width_mm - grid.edge_clearance_mm - options.via_pad_mm * 0.5,
                        grid.height_mm - grid.edge_clearance_mm - options.via_pad_mm * 0.5,
                    ],
                ) <= 1e-9;
                if static_via_ok {
                    let v_disk = Geom2D::Disk {
                        center: p,
                        radius: options.via_pad_mm * 0.5,
                    };
                    for k in &board.keepouts {
                        let kg = Geom2D::Rect {
                            min: [k.min_x_mm, k.min_y_mm],
                            max: [k.max_x_mm, k.max_y_mm],
                        };
                        if geom_distance(v_disk, kg) < MARGIN_EPS {
                            static_via_ok = false;
                            break;
                        }
                    }
                    if static_via_ok {
                        let via_drill_r = options.via_drill_mm * 0.5;
                        for hole in &board.mounting_holes {
                            let hc = [hole.x_mm, hole.y_mm];
                            let hr = hole.drill_mm * 0.5;
                            let h_disk = Geom2D::Disk {
                                center: hc,
                                radius: hr,
                            };
                            if dist_point_point(p, hc) - via_drill_r - hr
                                < grid.drill_to_drill_mm + MARGIN_EPS
                                || geom_distance(v_disk, h_disk)
                                    < grid.drill_to_copper_mm + MARGIN_EPS
                            {
                                static_via_ok = false;
                                break;
                            }
                        }
                    }
                }
                if static_via_ok {
                    let next_g = cur.g_cost + options.via_cost;
                    if next_g < g_score[via_node] {
                        g_score[via_node] = next_g;
                        parent[via_node] = cur.node;
                        heap.push(HeapItem {
                            f_cost: next_g + dist_point_point(p, goal_p),
                            g_cost: next_g,
                            node: via_node,
                        });
                    }
                }
            }
        }

        if found {
            let mut cur = goal_node;
            while parent[cur] != usize::MAX {
                let prev = parent[cur];
                let (l0, x0, y0) = grid.decode(prev);
                let (l1, x1, y1) = grid.decode(cur);
                if l0 == l1 {
                    let layer = Layer::from_index(l0).unwrap();
                    let seg = Geom2D::Capsule {
                        a: grid.xy(x0, y0),
                        b: grid.xy(x1, y1),
                        radius: options.trace_width_mm * 0.5,
                    };
                    for tr in traces {
                        if !tr.fixed
                            && tr.net_id != net.net_id
                            && tr.layer == layer
                            && geom_distance(seg, tr.geom) < options.clearance_mm + MARGIN_EPS
                        {
                            blockers.insert(tr.net_id);
                        }
                    }
                    for via in vias {
                        if !via.fixed
                            && via.net_id != net.net_id
                            && geom_distance(seg, via.pad_geom) < options.clearance_mm + MARGIN_EPS
                        {
                            blockers.insert(via.net_id);
                        }
                    }
                }
                cur = prev;
            }
        }
    }

    blockers
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The index may only skip pads that are too far away to fail any clearance check.
    #[test]
    fn pad_index_never_skips_a_pad_within_rule_distance() {
        let grid = GridSpec {
            nx: 121,
            ny: 81,
            pitch: 0.25,
            width_mm: 30.0,
            height_mm: 20.0,
            edge_clearance_mm: 0.3,
            drill_to_copper_mm: 0.25,
            drill_to_drill_mm: 0.25,
        };
        // Large and small pads, drills wider than their copper, and pads hanging off the board.
        let pads: Vec<PadInfo> = (0..60)
            .map(|i| {
                let center = [
                    (i * 37 % 65) as f64 * 0.5 - 1.0,
                    (i * 23 % 45) as f64 * 0.5 - 1.0,
                ];
                let half = 0.2 + (i % 7) as f64 * 0.45;
                let geom = if i % 2 == 0 {
                    Geom2D::Disk {
                        center,
                        radius: half,
                    }
                } else {
                    Geom2D::Rect {
                        min: [center[0] - half, center[1] - 0.3],
                        max: [center[0] + half, center[1] + 0.3],
                    }
                };
                PadInfo {
                    net_id: None,
                    layers: PadLayers::ThroughHole,
                    center,
                    geom,
                    drill_r: (i % 3 == 0).then_some(0.5),
                    max_radius: half,
                }
            })
            .collect();

        let mut hits = 0;
        for clearance_mm in [0.0, 0.2, 2.5] {
            let options = RouterOptions {
                clearance_mm,
                ..RouterOptions::default()
            };
            let rule = grid.max_rule_mm(&options) + MARGIN_EPS;
            let index = PadIndex::new(&grid, &options, &pads);
            for iy in (0..grid.ny).step_by(2) {
                for ix in (0..grid.nx).step_by(2) {
                    let a = grid.xy(ix, iy);
                    for (dx, dy) in [(0.0, 0.0), (0.25, 0.25), (-3.0, 1.0)] {
                        let query = Geom2D::Capsule {
                            a,
                            b: [a[0] + dx, a[1] + dy],
                            radius: 0.3,
                        };
                        let near: BTreeSet<usize> = index.near(query).collect();
                        for (idx, pad) in pads.iter().enumerate() {
                            let drill = Geom2D::Disk {
                                center: pad.center,
                                radius: pad.drill_r.unwrap_or(0.0),
                            };
                            if geom_distance(query, pad.geom) < rule
                                || geom_distance(query, drill) < rule
                            {
                                hits += 1;
                                assert!(near.contains(&idx), "pad {idx} missed near {a:?}");
                            }
                        }
                    }
                }
            }
        }
        assert!(hits > 1000, "only {hits} close pads exercised");
    }
}
