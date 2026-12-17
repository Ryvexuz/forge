use std::collections::BTreeSet;

use crate::board::{
    Geom2D, Layer, PcbBoard, ResolvedPad, check_finite, check_pos_finite, geom_distance,
    segments_intersect,
};
use crate::error::EdaError;
use crate::schematic::{NetId, PinRef};

const POUR_EPS_MM: f64 = 2e-5;
const KEEPOUT_EPS_MM: f64 = 1e-4;
const MERGE_TOL_MM: f64 = 1e-6;
const CONNECT_TOL_MM: f64 = 1e-6;
const MIN_OVERLAP_CONNECT_MM: f64 = 0.02;
const MAX_SCANLINE_SLABS: usize = 20_000;

/// How a copper zone connects to same-net component pads on the zone's layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZoneConnection {
    /// 4-spoke thermal relief (East/West/North/South) across a thermal air gap.
    ThermalRelief,
    /// Direct solid copper connection without a thermal air gap.
    Solid,
}

/// Cardinal direction of a thermal-relief spoke extending from a same-net pad.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SpokeDirection {
    East,
    West,
    North,
    South,
}

/// One axis-aligned copper rectangle produced by pouring a [`CopperZone`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PouredRect {
    pub min_mm: [f64; 2],
    pub max_mm: [f64; 2],
}

impl PouredRect {
    pub fn width_mm(&self) -> f64 {
        (self.max_mm[0] - self.min_mm[0]).max(0.0)
    }

    pub fn height_mm(&self) -> f64 {
        (self.max_mm[1] - self.min_mm[1]).max(0.0)
    }

    pub fn area_mm2(&self) -> f64 {
        self.width_mm() * self.height_mm()
    }

    /// Returns counter-clockwise closed-contour vertices (without duplicating the first vertex).
    pub fn to_polygon(&self) -> Vec<[f64; 2]> {
        vec![
            [self.min_mm[0], self.min_mm[1]],
            [self.max_mm[0], self.min_mm[1]],
            [self.max_mm[0], self.max_mm[1]],
            [self.min_mm[0], self.max_mm[1]],
        ]
    }

    pub(crate) fn to_geom(self) -> Geom2D {
        Geom2D::Rect {
            min: self.min_mm,
            max: self.max_mm,
        }
    }
}

/// One thermal-relief spoke bridging a same-net pad across its thermal gap into poured copper.
#[derive(Debug, Clone, PartialEq)]
pub struct ThermalSpoke {
    pub pad_pin: PinRef,
    pub direction: SpokeDirection,
    pub start_mm: [f64; 2],
    pub end_mm: [f64; 2],
    pub width_mm: f64,
    pub min_mm: [f64; 2],
    pub max_mm: [f64; 2],
}

impl ThermalSpoke {
    /// Returns counter-clockwise contour vertices for Gerber `G36*`..`G37*` region export.
    pub fn to_polygon(&self) -> Vec<[f64; 2]> {
        vec![
            [self.min_mm[0], self.min_mm[1]],
            [self.max_mm[0], self.min_mm[1]],
            [self.max_mm[0], self.max_mm[1]],
            [self.min_mm[0], self.max_mm[1]],
        ]
    }

    pub(crate) fn to_geom(&self) -> Geom2D {
        Geom2D::Rect {
            min: self.min_mm,
            max: self.max_mm,
        }
    }
}

/// Computed pour geometry of a [`CopperZone`].
#[derive(Debug, Clone, PartialEq)]
pub struct FilledCopperZone {
    pub regions: Vec<PouredRect>,
    pub thermal_spokes: Vec<ThermalSpoke>,
    pub connected_pads: Vec<PinRef>,
    pub poured_area_mm2: f64,
    pub removed_isolated_islands: usize,
}

impl FilledCopperZone {
    /// Returns all filled polygons (poured copper slabs + thermal-relief spokes)
    /// as counter-clockwise contours ready for Gerber `G36*`..`G37*` region emission.
    pub fn gerber_polygons(&self) -> Vec<Vec<[f64; 2]>> {
        let mut out = Vec::with_capacity(self.regions.len() + self.thermal_spokes.len());
        for rect in &self.regions {
            out.push(rect.to_polygon());
        }
        for spoke in &self.thermal_spokes {
            out.push(spoke.to_polygon());
        }
        out
    }

    /// Number of thermal-relief spokes generated for a specific component pin.
    pub fn spoke_count_for_pad(&self, pin: &PinRef) -> usize {
        self.thermal_spokes
            .iter()
            .filter(|s| &s.pad_pin == pin)
            .count()
    }
}

/// Summary returned by [`pour_board_zones`].
#[derive(Debug, Clone, PartialEq)]
pub struct ZonePourSummary {
    pub zones_poured: usize,
    pub total_regions: usize,
    pub total_thermal_spokes: usize,
    pub total_poured_area_mm2: f64,
    pub total_removed_islands: usize,
}

/// Copper polygon pour bound to a net on a copper layer.
#[derive(Debug, Clone, PartialEq)]
pub struct CopperZone {
    pub net_id: NetId,
    pub layer: Layer,
    /// Simple closed polygon vertices in millimeters (at least 3 vertices; closing edge implicit).
    pub outline_mm: Vec<[f64; 2]>,
    /// Clearance pullback from foreign-net copper, drills, and mounting holes (mm).
    pub clearance_mm: f64,
    /// Minimum inset from board edges (mm).
    pub edge_clearance_mm: f64,
    /// Connection style for same-net pads on `layer`.
    pub connection: ZoneConnection,
    /// Width of each thermal-relief spoke (mm).
    pub thermal_spoke_width_mm: f64,
    /// Thermal air-gap distance around same-net pads (mm).
    pub thermal_gap_mm: f64,
    /// Minimum horizontal copper strip width retained during pour (mm).
    pub min_width_mm: f64,
    /// Vertical scanline resolution for pour generation (mm).
    pub slab_step_mm: f64,
    /// Prune copper islands disconnected from all same-net copper on this layer.
    pub remove_isolated_islands: bool,
    /// Pour priority (higher pours first; lower pulls back from higher-priority foreign zones).
    pub priority: i32,
    /// Cached filled pour geometry computed by [`pour_board_zones`] / [`PcbBoard::pour_copper_zones`].
    pub filled: Option<FilledCopperZone>,
}

impl CopperZone {
    /// Creates a rectangular copper zone with manufacturing-safe defaults (thermal reliefs enabled).
    pub fn rectangle(
        net_id: NetId,
        layer: Layer,
        min_x_mm: f64,
        min_y_mm: f64,
        max_x_mm: f64,
        max_y_mm: f64,
    ) -> Self {
        Self::polygon(
            net_id,
            layer,
            vec![
                [min_x_mm, min_y_mm],
                [max_x_mm, min_y_mm],
                [max_x_mm, max_y_mm],
                [min_x_mm, max_y_mm],
            ],
        )
    }

    /// Creates a polygonal copper zone with manufacturing-safe defaults (thermal reliefs enabled).
    pub fn polygon(net_id: NetId, layer: Layer, outline_mm: Vec<[f64; 2]>) -> Self {
        Self {
            net_id,
            layer,
            outline_mm,
            clearance_mm: 0.30,
            edge_clearance_mm: 0.35,
            connection: ZoneConnection::ThermalRelief,
            thermal_spoke_width_mm: 0.35,
            thermal_gap_mm: 0.30,
            min_width_mm: 0.20,
            slab_step_mm: 0.125,
            remove_isolated_islands: true,
            priority: 0,
            filled: None,
        }
    }

    pub fn with_clearance(mut self, clearance_mm: f64) -> Self {
        self.clearance_mm = clearance_mm;
        self.filled = None;
        self
    }

    pub fn with_edge_clearance(mut self, edge_clearance_mm: f64) -> Self {
        self.edge_clearance_mm = edge_clearance_mm;
        self.filled = None;
        self
    }

    pub fn with_thermal_relief(mut self, gap_mm: f64, spoke_width_mm: f64) -> Self {
        self.connection = ZoneConnection::ThermalRelief;
        self.thermal_gap_mm = gap_mm;
        self.thermal_spoke_width_mm = spoke_width_mm;
        self.filled = None;
        self
    }

    pub fn with_solid_connection(mut self) -> Self {
        self.connection = ZoneConnection::Solid;
        self.filled = None;
        self
    }

    pub fn with_min_width(mut self, min_width_mm: f64) -> Self {
        self.min_width_mm = min_width_mm;
        self.filled = None;
        self
    }

    pub fn with_slab_step(mut self, slab_step_mm: f64) -> Self {
        self.slab_step_mm = slab_step_mm;
        self.filled = None;
        self
    }

    pub fn with_remove_isolated_islands(mut self, remove: bool) -> Self {
        self.remove_isolated_islands = remove;
        self.filled = None;
        self
    }

    pub fn with_priority(mut self, priority: i32) -> Self {
        self.priority = priority;
        self.filled = None;
        self
    }

    pub fn clear_fill(&mut self) {
        self.filled = None;
    }

    pub fn validate(&self) -> Result<(), EdaError> {
        check_nonneg_finite(self.clearance_mm, "copper_zone.clearance_mm")?;
        check_nonneg_finite(self.edge_clearance_mm, "copper_zone.edge_clearance_mm")?;
        check_pos_finite(
            self.thermal_spoke_width_mm,
            "copper_zone.thermal_spoke_width_mm",
        )?;
        check_nonneg_finite(self.thermal_gap_mm, "copper_zone.thermal_gap_mm")?;
        check_pos_finite(self.min_width_mm, "copper_zone.min_width_mm")?;
        check_pos_finite(self.slab_step_mm, "copper_zone.slab_step_mm")?;
        validate_simple_polygon(&self.outline_mm, "copper_zone.outline_mm")?;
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

fn validate_simple_polygon(pts: &[[f64; 2]], context: &str) -> Result<(), EdaError> {
    if pts.len() < 3 {
        return Err(EdaError::invalid_input(
            context,
            format!("polygon requires at least 3 vertices, got {}", pts.len()),
        ));
    }
    for p in pts {
        check_finite(p[0], context)?;
        check_finite(p[1], context)?;
    }
    let area = polygon_signed_area(pts).abs();
    if area <= 1e-6 {
        return Err(EdaError::invalid_input(
            context,
            "polygon must have positive area",
        ));
    }
    let n = pts.len();
    for i in 0..n {
        let a1 = pts[i];
        let a2 = pts[(i + 1) % n];
        if (a1[0] - a2[0]).hypot(a1[1] - a2[1]) <= 1e-9 {
            return Err(EdaError::invalid_input(
                context,
                format!("polygon has zero-length edge at vertex {i}"),
            ));
        }
        for j in (i + 1)..n {
            // Skip adjacent edges (including closing edge to edge 0)
            if j == i + 1 || (i == 0 && j == n - 1) {
                continue;
            }
            let b1 = pts[j];
            let b2 = pts[(j + 1) % n];
            if segments_intersect(a1, a2, b1, b2) {
                return Err(EdaError::invalid_input(
                    context,
                    format!("polygon self-intersects between edges {i} and {j}"),
                ));
            }
        }
    }
    Ok(())
}

fn polygon_signed_area(pts: &[[f64; 2]]) -> f64 {
    let n = pts.len();
    let mut sum = 0.0;
    for i in 0..n {
        let a = pts[i];
        let b = pts[(i + 1) % n];
        sum += a[0] * b[1] - b[0] * a[1];
    }
    0.5 * sum
}

/// Point-in-polygon test using ray casting (even-odd rule) with boundary inclusion.
pub(crate) fn point_in_polygon(p: [f64; 2], poly: &[[f64; 2]]) -> bool {
    let n = poly.len();
    if n < 3 {
        return false;
    }
    let mut inside = false;
    for i in 0..n {
        let a = poly[i];
        let b = poly[(i + 1) % n];
        // Boundary check
        if crate::board::dist_point_segment(p, a, b) <= 1e-9 {
            return true;
        }
        let cond = (a[1] > p[1]) != (b[1] > p[1]);
        if cond {
            let x_cross = a[0] + (p[1] - a[1]) * (b[0] - a[0]) / (b[1] - a[1]);
            if p[0] < x_cross {
                inside = !inside;
            }
        }
    }
    inside
}

/// Computes all copper zones on `board` in descending priority order and caches the filled
/// geometry on each [`CopperZone`].
pub fn pour_board_zones(board: &mut PcbBoard) -> Result<ZonePourSummary, EdaError> {
    let filled_list = compute_board_zone_fills(board, false)?;
    let mut summary = ZonePourSummary {
        zones_poured: filled_list.len(),
        total_regions: 0,
        total_thermal_spokes: 0,
        total_poured_area_mm2: 0.0,
        total_removed_islands: 0,
    };
    for (zone, filled) in board.copper_zones.iter_mut().zip(filled_list) {
        summary.total_regions += filled.regions.len();
        summary.total_thermal_spokes += filled.thermal_spokes.len();
        summary.total_poured_area_mm2 += filled.poured_area_mm2;
        summary.total_removed_islands += filled.removed_isolated_islands;
        zone.filled = Some(filled);
    }
    Ok(summary)
}

/// Resolves filled geometry for every copper zone on `board` without mutating `board`.
///
/// When `use_cached` is `true`, zones that already have `zone.filled == Some(_)` keep their
/// cached geometry (enabling stale-pour DRC checks); un-poured zones are computed on the fly.
pub(crate) fn compute_board_zone_fills(
    board: &PcbBoard,
    use_cached: bool,
) -> Result<Vec<FilledCopperZone>, EdaError> {
    if board.copper_zones.is_empty() {
        return Ok(Vec::new());
    }
    let pads = board.resolved_pads()?;
    for zone in &board.copper_zones {
        zone.validate()?;
    }

    // Order zones by descending priority, preserving declaration order on ties.
    let mut order: Vec<usize> = (0..board.copper_zones.len()).collect();
    order.sort_by(|&a, &b| {
        board.copper_zones[b]
            .priority
            .cmp(&board.copper_zones[a].priority)
            .then_with(|| a.cmp(&b))
    });

    let mut results: Vec<Option<FilledCopperZone>> = vec![None; board.copper_zones.len()];
    let mut higher_priority_pours: Vec<(Layer, NetId, f64, Vec<Geom2D>)> = Vec::new();

    for idx in order {
        let zone = &board.copper_zones[idx];
        let filled = if use_cached && let Some(cached) = &zone.filled {
            cached.clone()
        } else {
            pour_single_zone(board, &pads, zone, &higher_priority_pours)?
        };
        let mut geoms = Vec::with_capacity(filled.regions.len() + filled.thermal_spokes.len());
        for r in &filled.regions {
            geoms.push(r.to_geom());
        }
        for s in &filled.thermal_spokes {
            geoms.push(s.to_geom());
        }
        higher_priority_pours.push((zone.layer, zone.net_id, zone.clearance_mm, geoms));
        results[idx] = Some(filled);
    }

    Ok(results.into_iter().map(Option::unwrap).collect())
}

#[derive(Debug, Clone, Copy)]
struct PourObstacle {
    geom: Geom2D,
    clearance: f64,
}

fn pour_single_zone(
    board: &PcbBoard,
    pads: &[ResolvedPad],
    zone: &CopperZone,
    higher_priority_pours: &[(Layer, NetId, f64, Vec<Geom2D>)],
) -> Result<FilledCopperZone, EdaError> {
    let eps = if zone.clearance_mm > 0.0 {
        POUR_EPS_MM
    } else {
        0.0
    };
    let eff_clearance = zone.clearance_mm + eps;

    // Foreign obstacles that NEVER may be violated (checked for both main pour and thermal spokes).
    let mut foreign_obstacles: Vec<PourObstacle> = Vec::new();
    let mut keepout_obstacles: Vec<PourObstacle> = Vec::new();
    let mut thermal_cutouts: Vec<PourObstacle> = Vec::new();
    let mut same_net_pads: Vec<&ResolvedPad> = Vec::new();

    for pad in pads {
        let is_same_net = pad.net_id == Some(zone.net_id);
        let pad_geom = Geom2D::from_pad(pad);
        if pad.layers.includes(zone.layer) {
            if is_same_net {
                same_net_pads.push(pad);
                if zone.connection == ZoneConnection::ThermalRelief {
                    let gap_eps = if zone.thermal_gap_mm > 0.0 {
                        POUR_EPS_MM
                    } else {
                        0.0
                    };
                    thermal_cutouts.push(PourObstacle {
                        geom: pad_geom,
                        clearance: zone.thermal_gap_mm + gap_eps,
                    });
                }
            } else {
                foreign_obstacles.push(PourObstacle {
                    geom: pad_geom,
                    clearance: eff_clearance,
                });
            }
        }
        // Foreign drill holes penetrate both layers.
        if !is_same_net && let Some(drill) = pad.drill_mm {
            foreign_obstacles.push(PourObstacle {
                geom: Geom2D::Disk {
                    center: [pad.x_mm, pad.y_mm],
                    radius: drill * 0.5,
                },
                clearance: eff_clearance,
            });
        }
    }

    for trace in &board.traces {
        if trace.layer == zone.layer && trace.net_id != zone.net_id {
            foreign_obstacles.push(PourObstacle {
                geom: Geom2D::Capsule {
                    a: trace.start,
                    b: trace.end,
                    radius: trace.width_mm * 0.5,
                },
                clearance: eff_clearance,
            });
        }
    }

    for via in &board.vias {
        if via.net_id != zone.net_id {
            foreign_obstacles.push(PourObstacle {
                geom: Geom2D::Disk {
                    center: [via.x_mm, via.y_mm],
                    radius: via.pad_diameter_mm * 0.5,
                },
                clearance: eff_clearance,
            });
            foreign_obstacles.push(PourObstacle {
                geom: Geom2D::Disk {
                    center: [via.x_mm, via.y_mm],
                    radius: via.drill_mm * 0.5,
                },
                clearance: eff_clearance,
            });
        }
    }

    for hole in &board.mounting_holes {
        foreign_obstacles.push(PourObstacle {
            geom: Geom2D::Disk {
                center: [hole.x_mm, hole.y_mm],
                radius: hole.drill_mm * 0.5,
            },
            clearance: eff_clearance,
        });
    }

    for keepout in &board.keepouts {
        let applies = match keepout.layer {
            None => true,
            Some(l) => l == zone.layer,
        };
        if applies {
            keepout_obstacles.push(PourObstacle {
                geom: Geom2D::Rect {
                    min: [keepout.min_x_mm, keepout.min_y_mm],
                    max: [keepout.max_x_mm, keepout.max_y_mm],
                },
                clearance: KEEPOUT_EPS_MM,
            });
        }
    }

    for (other_layer, other_net, other_clear, other_geoms) in higher_priority_pours {
        if *other_layer == zone.layer && *other_net != zone.net_id {
            let c = eff_clearance.max(*other_clear + POUR_EPS_MM);
            for &g in other_geoms {
                foreign_obstacles.push(PourObstacle {
                    geom: g,
                    clearance: c,
                });
            }
        }
    }

    let edge_inset = zone.edge_clearance_mm
        + if zone.edge_clearance_mm > 0.0 {
            POUR_EPS_MM
        } else {
            0.0
        };
    // Note: clipping assumes PcbBoard's current rectangular [0, width_mm] x [0, height_mm]
    // board outline model. If non-rectangular board outlines are added later, replace this
    // axis-aligned inset with polygon-inset clipping against the board outline.
    let clip_x_min = edge_inset;
    let clip_x_max = board.width_mm - edge_inset;
    let clip_y_min = edge_inset;
    let clip_y_max = board.height_mm - edge_inset;

    if clip_x_min >= clip_x_max || clip_y_min >= clip_y_max {
        return Ok(FilledCopperZone {
            regions: Vec::new(),
            thermal_spokes: Vec::new(),
            connected_pads: Vec::new(),
            poured_area_mm2: 0.0,
            removed_isolated_islands: 0,
        });
    }

    let poly_y_min = zone
        .outline_mm
        .iter()
        .map(|p| p[1])
        .fold(f64::INFINITY, f64::min)
        .max(clip_y_min);
    let poly_y_max = zone
        .outline_mm
        .iter()
        .map(|p| p[1])
        .fold(f64::NEG_INFINITY, f64::max)
        .min(clip_y_max);

    if poly_y_min >= poly_y_max {
        return Ok(FilledCopperZone {
            regions: Vec::new(),
            thermal_spokes: Vec::new(),
            connected_pads: Vec::new(),
            poured_area_mm2: 0.0,
            removed_isolated_islands: 0,
        });
    }

    // Build Y scanline boundaries: uniform grid + polygon vertices + pad centers/thermal edges.
    let est_steps = ((poly_y_max - poly_y_min) / zone.slab_step_mm).ceil() as usize;
    if est_steps > MAX_SCANLINE_SLABS {
        return Err(EdaError::resource_limit(format!(
            "copper zone scanline count {est_steps} exceeds limit {MAX_SCANLINE_SLABS}"
        )));
    }
    let mut ys =
        Vec::with_capacity(est_steps + zone.outline_mm.len() + same_net_pads.len() * 3 + 4);
    ys.push(poly_y_min);
    ys.push(poly_y_max);
    let mut y_cur = poly_y_min + zone.slab_step_mm;
    while y_cur < poly_y_max - 1e-9 {
        ys.push(y_cur);
        y_cur += zone.slab_step_mm;
    }
    for v in &zone.outline_mm {
        if v[1] > poly_y_min && v[1] < poly_y_max {
            ys.push(v[1]);
        }
    }
    for pad in &same_net_pads {
        let (pmin, pmax) = Geom2D::from_pad(pad).aabb();
        for cy in [
            pad.y_mm,
            pmin[1] - zone.thermal_gap_mm - POUR_EPS_MM,
            pmax[1] + zone.thermal_gap_mm + POUR_EPS_MM,
        ] {
            if cy > poly_y_min && cy < poly_y_max {
                ys.push(cy);
            }
        }
    }
    ys.sort_by(|a, b| a.total_cmp(b));
    ys.dedup_by(|a, b| (*a - *b).abs() <= 1e-6);
    if ys.len() > MAX_SCANLINE_SLABS {
        return Err(EdaError::resource_limit(format!(
            "copper zone scanline count {} exceeds limit {MAX_SCANLINE_SLABS}",
            ys.len()
        )));
    }

    // Compute per-slab poured X intervals, subtracting all obstacles conservatively.
    let mut slab_rows: Vec<SlabRow> = Vec::with_capacity(ys.len());
    for win in ys.windows(2) {
        let y0 = win[0];
        let y1 = win[1];
        if y1 - y0 <= 1e-7 {
            continue;
        }
        let mut intervals = polygon_slab_x_intervals(&zone.outline_mm, y0, y1);
        intervals = clip_intervals(intervals, clip_x_min, clip_x_max);
        if intervals.is_empty() {
            continue;
        }
        for obs in foreign_obstacles
            .iter()
            .chain(keepout_obstacles.iter())
            .chain(thermal_cutouts.iter())
        {
            if let Some((fx0, fx1)) =
                obstacle_forbidden_x_over_slab(obs.geom, obs.clearance, y0, y1)
            {
                intervals = subtract_interval(intervals, fx0, fx1);
                if intervals.is_empty() {
                    break;
                }
            }
        }
        intervals.retain(|&(a, b)| b - a >= zone.min_width_mm);
        if !intervals.is_empty() {
            slab_rows.push((y0, y1, intervals));
        }
    }

    // Vertically merge adjacent slabs with matching [x0, x1] bounds.
    let mut regions = merge_slabs_vertically(&slab_rows);

    // Generate 4-spoke thermal reliefs on same-net pads inside the zone outline.
    let mut thermal_spokes: Vec<ThermalSpoke> = Vec::new();
    if zone.connection == ZoneConnection::ThermalRelief {
        for pad in &same_net_pads {
            if !point_in_polygon([pad.x_mm, pad.y_mm], &zone.outline_mm) {
                continue;
            }
            let spokes = generate_pad_thermal_spokes(
                board,
                zone,
                pad,
                &regions,
                &foreign_obstacles,
                &keepout_obstacles,
                eff_clearance,
                edge_inset,
            );
            thermal_spokes.extend(spokes);
        }
    }

    // Optionally prune isolated copper islands disconnected from all same-net anchors.
    // When no anchors exist on this layer, every poured region is floating dead copper and is
    // removed and counted as isolated island(s).
    let mut removed_isolated_islands = 0usize;
    if zone.remove_isolated_islands && !regions.is_empty() {
        let mut same_net_anchors: Vec<IslandAnchor> = Vec::new();
        for spoke in &thermal_spokes {
            same_net_anchors.push(IslandAnchor::Spoke(spoke.min_mm, spoke.max_mm));
        }
        if zone.connection == ZoneConnection::Solid {
            for pad in &same_net_pads {
                same_net_anchors.push(IslandAnchor::Other(Geom2D::from_pad(pad)));
            }
        }
        for trace in &board.traces {
            if trace.layer == zone.layer && trace.net_id == zone.net_id {
                same_net_anchors.push(IslandAnchor::Other(Geom2D::Capsule {
                    a: trace.start,
                    b: trace.end,
                    radius: trace.width_mm * 0.5,
                }));
            }
        }
        for via in &board.vias {
            if via.net_id == zone.net_id {
                same_net_anchors.push(IslandAnchor::Other(Geom2D::Disk {
                    center: [via.x_mm, via.y_mm],
                    radius: via.pad_diameter_mm * 0.5,
                }));
            }
        }

        let (kept, removed) = prune_isolated_islands(&regions, &same_net_anchors);
        removed_isolated_islands = removed;
        regions = kept;
        // Drop any spoke whose outer end no longer overlaps a retained poured region.
        thermal_spokes.retain(|s| {
            regions
                .iter()
                .any(|r| spoke_connects_rect(s.min_mm, s.max_mm, r.min_mm, r.max_mm))
        });
    }

    // Determine connected same-net pads.
    let mut connected_set: BTreeSet<PinRef> = BTreeSet::new();
    match zone.connection {
        ZoneConnection::ThermalRelief => {
            for spoke in &thermal_spokes {
                connected_set.insert(spoke.pad_pin.clone());
            }
        }
        ZoneConnection::Solid => {
            for pad in &same_net_pads {
                let pg = Geom2D::from_pad(pad);
                if regions
                    .iter()
                    .any(|r| geom_distance(pg, r.to_geom()) <= CONNECT_TOL_MM)
                {
                    connected_set.insert(pad.pin_ref.clone());
                }
            }
        }
    }

    let poured_area_mm2: f64 = regions.iter().map(PouredRect::area_mm2).sum::<f64>()
        + thermal_spokes
            .iter()
            .map(|s| (s.max_mm[0] - s.min_mm[0]) * (s.max_mm[1] - s.min_mm[1]))
            .sum::<f64>();

    Ok(FilledCopperZone {
        regions,
        thermal_spokes,
        connected_pads: connected_set.into_iter().collect(),
        poured_area_mm2,
        removed_isolated_islands,
    })
}

#[allow(clippy::too_many_arguments)]
fn generate_pad_thermal_spokes(
    board: &PcbBoard,
    zone: &CopperZone,
    pad: &ResolvedPad,
    regions: &[PouredRect],
    foreign_obstacles: &[PourObstacle],
    keepout_obstacles: &[PourObstacle],
    eff_clearance: f64,
    edge_inset: f64,
) -> Vec<ThermalSpoke> {
    let pad_geom = Geom2D::from_pad(pad);
    let (pmin, pmax) = pad_geom.aabb();
    let cx = pad.x_mm;
    let cy = pad.y_mm;
    let pw = pmax[0] - pmin[0];
    let ph = pmax[1] - pmin[1];
    let spoke_w_ew = zone.thermal_spoke_width_mm.min(ph * 0.85);
    let spoke_w_ns = zone.thermal_spoke_width_mm.min(pw * 0.85);
    let hs_y = spoke_w_ew * 0.5;
    let hs_x = spoke_w_ns * 0.5;
    let reach_pad = zone.thermal_gap_mm + 0.05;

    let candidates = [
        (
            SpokeDirection::East,
            [cx, cy],
            [pmax[0] + reach_pad, cy],
            spoke_w_ew,
            [cx, cy - hs_y],
            [pmax[0] + reach_pad, cy + hs_y],
        ),
        (
            SpokeDirection::West,
            [cx, cy],
            [pmin[0] - reach_pad, cy],
            spoke_w_ew,
            [pmin[0] - reach_pad, cy - hs_y],
            [cx, cy + hs_y],
        ),
        (
            SpokeDirection::North,
            [cx, cy],
            [cx, pmax[1] + reach_pad],
            spoke_w_ns,
            [cx - hs_x, cy],
            [cx + hs_x, pmax[1] + reach_pad],
        ),
        (
            SpokeDirection::South,
            [cx, cy],
            [cx, pmin[1] - reach_pad],
            spoke_w_ns,
            [cx - hs_x, pmin[1] - reach_pad],
            [cx + hs_x, cy],
        ),
    ];

    let mut out = Vec::new();
    for (dir, start_mm, end_mm, width_mm, min_mm, max_mm) in candidates {
        let spoke_geom = Geom2D::Rect {
            min: min_mm,
            max: max_mm,
        };
        // Must stay inside board edge clearance and zone outline.
        if spoke_geom.min_edge_clearance(board.width_mm, board.height_mm) < edge_inset - 1e-6 {
            continue;
        }
        let corners = [
            [min_mm[0], min_mm[1]],
            [max_mm[0], min_mm[1]],
            [max_mm[0], max_mm[1]],
            [min_mm[0], max_mm[1]],
        ];
        if !corners
            .iter()
            .all(|&pt| point_in_polygon(pt, &zone.outline_mm))
        {
            continue;
        }
        // Must actually reach and overlap poured copper outside the thermal gap
        // (mere corner or tangent-edge contact does not count as connected).
        let reaches_pour = regions
            .iter()
            .any(|r| spoke_connects_rect(min_mm, max_mm, r.min_mm, r.max_mm));
        if !reaches_pour {
            continue;
        }
        // Must clear all foreign copper/drills and keepouts.
        let clears_foreign = foreign_obstacles.iter().all(|obs| {
            geom_distance(spoke_geom, obs.geom) >= obs.clearance.max(eff_clearance) - 1e-7
        });
        if !clears_foreign {
            continue;
        }
        let clears_keepouts = keepout_obstacles
            .iter()
            .all(|obs| geom_distance(spoke_geom, obs.geom) >= 0.0);
        if !clears_keepouts {
            continue;
        }

        out.push(ThermalSpoke {
            pad_pin: pad.pin_ref.clone(),
            direction: dir,
            start_mm,
            end_mm,
            width_mm,
            min_mm,
            max_mm,
        });
    }
    out
}

fn polygon_x_intervals_at_y(poly: &[[f64; 2]], y: f64) -> Vec<(f64, f64)> {
    let n = poly.len();
    let mut xs = Vec::new();
    for i in 0..n {
        let a = poly[i];
        let b = poly[(i + 1) % n];
        if (a[1] <= y && b[1] > y) || (b[1] <= y && a[1] > y) {
            let t = (y - a[1]) / (b[1] - a[1]);
            xs.push(a[0] + t * (b[0] - a[0]));
        }
    }
    xs.sort_by(|a, b| a.total_cmp(b));
    let mut out = Vec::new();
    for pair in xs.as_chunks::<2>().0 {
        if pair[1] > pair[0] + 1e-9 {
            out.push((pair[0], pair[1]));
        }
    }
    out
}

fn polygon_slab_x_intervals(poly: &[[f64; 2]], y0: f64, y1: f64) -> Vec<(f64, f64)> {
    let eps = ((y1 - y0) * 1e-4).min(1e-6);
    let a = polygon_x_intervals_at_y(poly, y0 + eps);
    let b = polygon_x_intervals_at_y(poly, y1 - eps);
    let m = polygon_x_intervals_at_y(poly, (y0 + y1) * 0.5);
    intersect_intervals(intersect_intervals(a, b), m)
}

fn intersect_intervals(a: Vec<(f64, f64)>, b: Vec<(f64, f64)>) -> Vec<(f64, f64)> {
    let mut out = Vec::new();
    let (mut i, mut j) = (0usize, 0usize);
    while i < a.len() && j < b.len() {
        let lo = a[i].0.max(b[j].0);
        let hi = a[i].1.min(b[j].1);
        if hi > lo + 1e-9 {
            out.push((lo, hi));
        }
        if a[i].1 < b[j].1 {
            i += 1;
        } else {
            j += 1;
        }
    }
    out
}

fn clip_intervals(intervals: Vec<(f64, f64)>, min_x: f64, max_x: f64) -> Vec<(f64, f64)> {
    intervals
        .into_iter()
        .filter_map(|(a, b)| {
            let lo = a.max(min_x);
            let hi = b.min(max_x);
            (hi > lo + 1e-9).then_some((lo, hi))
        })
        .collect()
}

fn subtract_interval(intervals: Vec<(f64, f64)>, fx0: f64, fx1: f64) -> Vec<(f64, f64)> {
    let mut out = Vec::with_capacity(intervals.len() + 1);
    for (a, b) in intervals {
        if fx1 <= a || fx0 >= b {
            out.push((a, b));
        } else {
            if fx0 > a + 1e-9 {
                out.push((a, fx0));
            }
            if fx1 < b - 1e-9 {
                out.push((fx1, b));
            }
        }
    }
    out
}

fn disk_forbidden_x_over_slab(
    center: [f64; 2],
    radius: f64,
    y0: f64,
    y1: f64,
) -> Option<(f64, f64)> {
    let dy_min = if center[1] < y0 {
        y0 - center[1]
    } else if center[1] > y1 {
        center[1] - y1
    } else {
        0.0
    };
    if dy_min >= radius {
        return None;
    }
    let dx = (radius * radius - dy_min * dy_min).max(0.0).sqrt();
    Some((center[0] - dx, center[0] + dx))
}

fn segment_x_range_in_y_band(p0: [f64; 2], p1: [f64; 2], y0: f64, y1: f64) -> Option<(f64, f64)> {
    let dy = p1[1] - p0[1];
    if dy.abs() <= 1e-12 {
        if p0[1] >= y0 && p0[1] <= y1 {
            return Some((p0[0].min(p1[0]), p0[0].max(p1[0])));
        }
        return None;
    }
    let mut t0 = (y0 - p0[1]) / dy;
    let mut t1 = (y1 - p0[1]) / dy;
    if t0 > t1 {
        std::mem::swap(&mut t0, &mut t1);
    }
    let lo = t0.max(0.0);
    let hi = t1.min(1.0);
    if hi < lo {
        return None;
    }
    let x_lo = p0[0] + lo * (p1[0] - p0[0]);
    let x_hi = p0[0] + hi * (p1[0] - p0[0]);
    Some((x_lo.min(x_hi), x_lo.max(x_hi)))
}

/// Computes an exact conservative X-interval `[fx0, fx1]` covering every point `(x, y)` with
/// `y in [y0, y1]` whose Euclidean distance to `geom` is `< clearance`.
fn obstacle_forbidden_x_over_slab(
    geom: Geom2D,
    clearance: f64,
    y0: f64,
    y1: f64,
) -> Option<(f64, f64)> {
    match geom {
        Geom2D::Disk { center, radius } => {
            disk_forbidden_x_over_slab(center, radius + clearance, y0, y1)
        }
        Geom2D::Rect { min, max } => {
            if y1 <= min[1] - clearance || y0 >= max[1] + clearance {
                return None;
            }
            Some((min[0] - clearance, max[0] + clearance))
        }
        Geom2D::Capsule { a, b, radius } => {
            let r = radius + clearance;
            if y1 <= a[1].min(b[1]) - r || y0 >= a[1].max(b[1]) + r {
                return None;
            }
            let dx = b[0] - a[0];
            let dy = b[1] - a[1];
            let len = dx.hypot(dy);
            if len <= 1e-12 {
                return disk_forbidden_x_over_slab(a, r, y0, y1);
            }
            let mut x_min = f64::INFINITY;
            let mut x_max = f64::NEG_INFINITY;
            let mut absorb = |(lo, hi): (f64, f64)| {
                x_min = x_min.min(lo);
                x_max = x_max.max(hi);
            };
            if let Some(iv) = disk_forbidden_x_over_slab(a, r, y0, y1) {
                absorb(iv);
            }
            if let Some(iv) = disk_forbidden_x_over_slab(b, r, y0, y1) {
                absorb(iv);
            }
            // Convex stadium boundary = two endpoint semicircles + two parallel tangent segments.
            let nx = -dy / len * r;
            let ny = dx / len * r;
            for sign in [-1.0, 1.0] {
                let p0 = [a[0] + sign * nx, a[1] + sign * ny];
                let p1 = [b[0] + sign * nx, b[1] + sign * ny];
                if let Some(iv) = segment_x_range_in_y_band(p0, p1, y0, y1) {
                    absorb(iv);
                }
            }
            if x_min < x_max {
                Some((x_min, x_max))
            } else {
                None
            }
        }
    }
}

type SlabRow = (f64, f64, Vec<(f64, f64)>);

fn merge_slabs_vertically(slab_rows: &[SlabRow]) -> Vec<PouredRect> {
    let mut finished: Vec<PouredRect> = Vec::new();
    let mut active: Vec<PouredRect> = Vec::new();

    for (y0, y1, intervals) in slab_rows {
        let mut next_active: Vec<PouredRect> = Vec::with_capacity(intervals.len());
        let mut used = vec![false; active.len()];

        for &(x0, x1) in intervals {
            let mut merged = false;
            for (idx, prev) in active.iter().enumerate() {
                if !used[idx]
                    && (prev.max_mm[1] - *y0).abs() <= MERGE_TOL_MM
                    && (prev.min_mm[0] - x0).abs() <= MERGE_TOL_MM
                    && (prev.max_mm[0] - x1).abs() <= MERGE_TOL_MM
                {
                    used[idx] = true;
                    next_active.push(PouredRect {
                        min_mm: prev.min_mm,
                        max_mm: [prev.max_mm[0], *y1],
                    });
                    merged = true;
                    break;
                }
            }
            if !merged {
                next_active.push(PouredRect {
                    min_mm: [x0, *y0],
                    max_mm: [x1, *y1],
                });
            }
        }

        for (idx, prev) in active.into_iter().enumerate() {
            if !used[idx] {
                finished.push(prev);
            }
        }
        active = next_active;
    }

    finished.extend(active);
    finished
}

struct IslandUf {
    parent: Vec<usize>,
}

impl IslandUf {
    fn new(n: usize) -> Self {
        Self {
            parent: (0..n).collect(),
        }
    }

    fn find(&mut self, x: usize) -> usize {
        let mut r = x;
        while self.parent[r] != r {
            r = self.parent[r];
        }
        let mut cur = x;
        while cur != r {
            let next = self.parent[cur];
            self.parent[cur] = r;
            cur = next;
        }
        r
    }

    fn union(&mut self, a: usize, b: usize) {
        let ra = self.find(a);
        let rb = self.find(b);
        if ra != rb {
            self.parent[rb] = ra;
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum IslandAnchor {
    Spoke([f64; 2], [f64; 2]),
    Other(Geom2D),
}

/// Returns `true` when two axis-aligned poured copper rectangles share a real electrical bridge:
/// either they meet along a shared horizontal/vertical seam with at least `MIN_OVERLAP_CONNECT_MM`
/// of contact length, or their interiors overlap by at least `MIN_OVERLAP_CONNECT_MM` on both axes.
pub(crate) fn aabbs_electrically_connected(
    a_min: [f64; 2],
    a_max: [f64; 2],
    b_min: [f64; 2],
    b_max: [f64; 2],
) -> bool {
    let x_overlap = a_max[0].min(b_max[0]) - a_min[0].max(b_min[0]);
    let y_overlap = a_max[1].min(b_max[1]) - a_min[1].max(b_min[1]);
    let y_touch = (a_max[1] - b_min[1]).abs() <= CONNECT_TOL_MM
        || (b_max[1] - a_min[1]).abs() <= CONNECT_TOL_MM;
    let x_touch = (a_max[0] - b_min[0]).abs() <= CONNECT_TOL_MM
        || (b_max[0] - a_min[0]).abs() <= CONNECT_TOL_MM;
    (y_touch && x_overlap >= MIN_OVERLAP_CONNECT_MM)
        || (x_touch && y_overlap >= MIN_OVERLAP_CONNECT_MM)
        || (x_overlap >= MIN_OVERLAP_CONNECT_MM && y_overlap >= MIN_OVERLAP_CONNECT_MM)
}

/// Returns `true` when a thermal-relief spoke genuinely overlaps a poured copper rectangle
/// by at least `MIN_OVERLAP_CONNECT_MM` on both axes (a corner or tangent-edge touch is rejected).
pub(crate) fn spoke_connects_rect(
    spoke_min: [f64; 2],
    spoke_max: [f64; 2],
    rect_min: [f64; 2],
    rect_max: [f64; 2],
) -> bool {
    let x_overlap = spoke_max[0].min(rect_max[0]) - spoke_min[0].max(rect_min[0]);
    let y_overlap = spoke_max[1].min(rect_max[1]) - spoke_min[1].max(rect_min[1]);
    x_overlap >= MIN_OVERLAP_CONNECT_MM && y_overlap >= MIN_OVERLAP_CONNECT_MM
}

fn rects_electrically_connected(a: &PouredRect, b: &PouredRect) -> bool {
    aabbs_electrically_connected(a.min_mm, a.max_mm, b.min_mm, b.max_mm)
}

fn prune_isolated_islands(
    regions: &[PouredRect],
    anchors: &[IslandAnchor],
) -> (Vec<PouredRect>, usize) {
    let n = regions.len();
    let mut uf = IslandUf::new(n);
    for i in 0..n {
        for j in (i + 1)..n {
            if rects_electrically_connected(&regions[i], &regions[j]) {
                uf.union(i, j);
            }
        }
    }

    let mut anchored_roots = BTreeSet::new();
    for (i, rect) in regions.iter().enumerate() {
        let rg = rect.to_geom();
        let connected = anchors.iter().any(|&a| match a {
            IslandAnchor::Spoke(s_min, s_max) => {
                spoke_connects_rect(s_min, s_max, rect.min_mm, rect.max_mm)
            }
            IslandAnchor::Other(geom) => geom_distance(rg, geom) <= CONNECT_TOL_MM,
        });
        if connected {
            anchored_roots.insert(uf.find(i));
        }
    }

    let mut all_roots = BTreeSet::new();
    let mut kept = Vec::with_capacity(n);
    for (i, &rect) in regions.iter().enumerate() {
        let root = uf.find(i);
        all_roots.insert(root);
        if anchored_roots.contains(&root) {
            kept.push(rect);
        }
    }
    let removed_islands = all_roots.len().saturating_sub(anchored_roots.len());
    (kept, removed_islands)
}
