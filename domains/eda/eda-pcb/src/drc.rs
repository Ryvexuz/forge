use crate::board::{
    Geom2D, Layer, PadLayers, PadShape, PcbBoard, ResolvedPad, check_finite, check_pos_finite,
    dist_point_point, geom_distance,
};
use crate::copper_zone::{
    aabbs_electrically_connected, compute_board_zone_fills, spoke_connects_rect,
};
use crate::error::EdaError;
use crate::schematic::NetId;

const DRC_EPS: f64 = 1e-6;
// Roundoff at a tangent is permissible. A gap of one Gerber unit (1e-6 mm) is open.
const CONNECT_TOL_MM: f64 = 1e-9;

#[derive(Debug, Clone, PartialEq)]
pub struct DesignRules {
    pub min_trace_width_mm: f64,
    pub min_clearance_mm: f64,
    pub min_drill_mm: f64,
    pub min_annular_ring_mm: f64,
    pub min_drill_to_copper_mm: f64,
    pub min_drill_to_drill_mm: f64,
    pub min_edge_clearance_mm: f64,
    pub check_orphan_traces: bool,
}

impl Default for DesignRules {
    fn default() -> Self {
        Self {
            min_trace_width_mm: 0.25,
            min_clearance_mm: 0.20,
            min_drill_mm: 0.30,
            min_annular_ring_mm: 0.15,
            min_drill_to_copper_mm: 0.20,
            min_drill_to_drill_mm: 0.30,
            min_edge_clearance_mm: 0.30,
            check_orphan_traces: false,
        }
    }
}

impl DesignRules {
    /// Standard manufacturing design rules with orphan-trace / dangling-stub detection enabled.
    pub fn fab_ready() -> Self {
        Self {
            check_orphan_traces: true,
            ..Self::default()
        }
    }

    pub fn with_orphan_trace_check(mut self, enabled: bool) -> Self {
        self.check_orphan_traces = enabled;
        self
    }

    pub(crate) fn validate(&self) -> Result<(), EdaError> {
        check_pos_finite(self.min_trace_width_mm, "rules.min_trace_width_mm")?;
        check_nonneg_finite(self.min_clearance_mm, "rules.min_clearance_mm")?;
        check_pos_finite(self.min_drill_mm, "rules.min_drill_mm")?;
        check_nonneg_finite(self.min_annular_ring_mm, "rules.min_annular_ring_mm")?;
        check_nonneg_finite(self.min_drill_to_copper_mm, "rules.min_drill_to_copper_mm")?;
        check_nonneg_finite(self.min_drill_to_drill_mm, "rules.min_drill_to_drill_mm")?;
        check_nonneg_finite(self.min_edge_clearance_mm, "rules.min_edge_clearance_mm")?;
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrcViolationKind {
    ShortCircuit,
    CopperClearance,
    TraceWidth,
    DrillSize,
    AnnularRing,
    DrillToCopperClearance,
    DrillToDrillClearance,
    KeepoutViolation,
    BoardEdgeClearance,
    UnroutedNet,
    OrphanTrace,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DrcViolation {
    pub kind: DrcViolationKind,
    pub layer: Option<Layer>,
    pub location_mm: [f64; 2],
    pub measured_mm: f64,
    pub required_mm: f64,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DrcReport {
    pub passed: bool,
    pub violations: Vec<DrcViolation>,
    pub routed_nets: usize,
    pub total_nets: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CopperFeatureKind {
    Standard,
    ZoneRegion,
    ZoneSpoke,
}

#[derive(Debug, Clone)]
struct CopperFeature {
    net_id: Option<NetId>,
    layers: PadLayers,
    geom: Geom2D,
    label: String,
    is_pad_idx: Option<usize>,
    kind: CopperFeatureKind,
}

#[derive(Debug, Clone)]
struct DrillFeature {
    copper_idx: Option<usize>,
    net_id: Option<NetId>,
    center: [f64; 2],
    radius: f64,
    label: String,
}

struct UnionFind {
    parent: Vec<usize>,
}

impl UnionFind {
    fn new(n: usize) -> Self {
        Self {
            parent: (0..n).collect(),
        }
    }

    fn find(&mut self, x: usize) -> usize {
        let mut root = x;
        while self.parent[root] != root {
            root = self.parent[root];
        }
        let mut cur = x;
        while cur != root {
            let next = self.parent[cur];
            self.parent[cur] = root;
            cur = next;
        }
        root
    }

    fn union(&mut self, a: usize, b: usize) {
        let ra = self.find(a);
        let rb = self.find(b);
        if ra != rb {
            self.parent[rb] = ra;
        }
    }
}

pub fn run_drc(board: &PcbBoard, rules: &DesignRules) -> Result<DrcReport, EdaError> {
    rules.validate()?;
    check_pos_finite(board.width_mm, "board.width_mm")?;
    check_pos_finite(board.height_mm, "board.height_mm")?;

    let pads = board.resolved_pads()?;
    let mut violations = Vec::new();
    let mut copper = Vec::with_capacity(pads.len() + board.traces.len() + board.vias.len());
    let mut drills = Vec::new();

    for (pad_idx, pad) in pads.iter().enumerate() {
        let geom = Geom2D::from_pad(pad);
        let label = format!("pad {}.{}", pad.pin_ref.refdes, pad.pin_ref.pin);
        let edge_clear = geom.min_edge_clearance(board.width_mm, board.height_mm);
        if edge_clear < rules.min_edge_clearance_mm - DRC_EPS {
            violations.push(DrcViolation {
                kind: DrcViolationKind::BoardEdgeClearance,
                layer: single_layer_of(pad.layers),
                location_mm: [pad.x_mm, pad.y_mm],
                measured_mm: edge_clear,
                required_mm: rules.min_edge_clearance_mm,
                detail: format!(
                    "{label} edge clearance {edge_clear:.4} mm < {:.4} mm",
                    rules.min_edge_clearance_mm
                ),
            });
        }

        if pad.layers == PadLayers::ThroughHole && pad.drill_mm.is_none() {
            violations.push(DrcViolation {
                kind: DrcViolationKind::DrillSize,
                layer: None,
                location_mm: [pad.x_mm, pad.y_mm],
                measured_mm: 0.0,
                required_mm: rules.min_drill_mm,
                detail: format!("{label} is ThroughHole without drill_mm"),
            });
        }

        let copper_idx = copper.len();
        if let Some(drill) = pad.drill_mm {
            if drill < rules.min_drill_mm - DRC_EPS {
                violations.push(DrcViolation {
                    kind: DrcViolationKind::DrillSize,
                    layer: None,
                    location_mm: [pad.x_mm, pad.y_mm],
                    measured_mm: drill,
                    required_mm: rules.min_drill_mm,
                    detail: format!(
                        "{label} drill {drill:.4} mm < min {:.4} mm",
                        rules.min_drill_mm
                    ),
                });
            }
            let min_pad_dim = match pad.shape {
                PadShape::Circle { diameter_mm } => diameter_mm,
                PadShape::Rect {
                    width_mm,
                    height_mm,
                }
                | PadShape::Oblong {
                    width_mm,
                    height_mm,
                } => width_mm.min(height_mm),
            };
            let ring = (min_pad_dim - drill) * 0.5;
            if ring < rules.min_annular_ring_mm - DRC_EPS {
                violations.push(DrcViolation {
                    kind: DrcViolationKind::AnnularRing,
                    layer: single_layer_of(pad.layers),
                    location_mm: [pad.x_mm, pad.y_mm],
                    measured_mm: ring,
                    required_mm: rules.min_annular_ring_mm,
                    detail: format!(
                        "{label} annular ring {ring:.4} mm < min {:.4} mm",
                        rules.min_annular_ring_mm
                    ),
                });
            }
            drills.push(DrillFeature {
                copper_idx: Some(copper_idx),
                net_id: pad.net_id,
                center: [pad.x_mm, pad.y_mm],
                radius: drill * 0.5,
                label: label.clone(),
            });
        }

        copper.push(CopperFeature {
            net_id: pad.net_id,
            layers: pad.layers,
            geom,
            label,
            is_pad_idx: Some(pad_idx),
            kind: CopperFeatureKind::Standard,
        });
    }

    for (idx, trace) in board.traces.iter().enumerate() {
        check_finite(trace.start[0], "trace.start[0]")?;
        check_finite(trace.start[1], "trace.start[1]")?;
        check_finite(trace.end[0], "trace.end[0]")?;
        check_finite(trace.end[1], "trace.end[1]")?;
        check_pos_finite(trace.width_mm, "trace.width_mm")?;

        let mid = [
            (trace.start[0] + trace.end[0]) * 0.5,
            (trace.start[1] + trace.end[1]) * 0.5,
        ];
        if trace.width_mm < rules.min_trace_width_mm - DRC_EPS {
            violations.push(DrcViolation {
                kind: DrcViolationKind::TraceWidth,
                layer: Some(trace.layer),
                location_mm: mid,
                measured_mm: trace.width_mm,
                required_mm: rules.min_trace_width_mm,
                detail: format!(
                    "trace #{idx} (net {}) width {:.4} mm < min {:.4} mm",
                    trace.net_id.0, trace.width_mm, rules.min_trace_width_mm
                ),
            });
        }

        let geom = Geom2D::Capsule {
            a: trace.start,
            b: trace.end,
            radius: trace.width_mm * 0.5,
        };
        let edge_clear = geom.min_edge_clearance(board.width_mm, board.height_mm);
        if edge_clear < rules.min_edge_clearance_mm - DRC_EPS {
            violations.push(DrcViolation {
                kind: DrcViolationKind::BoardEdgeClearance,
                layer: Some(trace.layer),
                location_mm: mid,
                measured_mm: edge_clear,
                required_mm: rules.min_edge_clearance_mm,
                detail: format!(
                    "trace #{idx} edge clearance {edge_clear:.4} mm < {:.4} mm",
                    rules.min_edge_clearance_mm
                ),
            });
        }

        let layers = match trace.layer {
            Layer::TopCopper => PadLayers::TopOnly,
            Layer::BottomCopper => PadLayers::BottomOnly,
        };
        copper.push(CopperFeature {
            net_id: Some(trace.net_id),
            layers,
            geom,
            label: format!("trace #{idx} (net {})", trace.net_id.0),
            is_pad_idx: None,
            kind: CopperFeatureKind::Standard,
        });
    }

    for (idx, via) in board.vias.iter().enumerate() {
        check_finite(via.x_mm, "via.x_mm")?;
        check_finite(via.y_mm, "via.y_mm")?;
        check_pos_finite(via.pad_diameter_mm, "via.pad_diameter_mm")?;
        check_pos_finite(via.drill_mm, "via.drill_mm")?;

        if via.drill_mm < rules.min_drill_mm - DRC_EPS {
            violations.push(DrcViolation {
                kind: DrcViolationKind::DrillSize,
                layer: None,
                location_mm: [via.x_mm, via.y_mm],
                measured_mm: via.drill_mm,
                required_mm: rules.min_drill_mm,
                detail: format!(
                    "via #{idx} drill {:.4} mm < min {:.4} mm",
                    via.drill_mm, rules.min_drill_mm
                ),
            });
        }
        let ring = (via.pad_diameter_mm - via.drill_mm) * 0.5;
        if ring < rules.min_annular_ring_mm - DRC_EPS {
            violations.push(DrcViolation {
                kind: DrcViolationKind::AnnularRing,
                layer: None,
                location_mm: [via.x_mm, via.y_mm],
                measured_mm: ring,
                required_mm: rules.min_annular_ring_mm,
                detail: format!(
                    "via #{idx} annular ring {ring:.4} mm < min {:.4} mm",
                    rules.min_annular_ring_mm
                ),
            });
        }

        let geom = Geom2D::Disk {
            center: [via.x_mm, via.y_mm],
            radius: via.pad_diameter_mm * 0.5,
        };
        let edge_clear = geom.min_edge_clearance(board.width_mm, board.height_mm);
        if edge_clear < rules.min_edge_clearance_mm - DRC_EPS {
            violations.push(DrcViolation {
                kind: DrcViolationKind::BoardEdgeClearance,
                layer: None,
                location_mm: [via.x_mm, via.y_mm],
                measured_mm: edge_clear,
                required_mm: rules.min_edge_clearance_mm,
                detail: format!(
                    "via #{idx} edge clearance {edge_clear:.4} mm < {:.4} mm",
                    rules.min_edge_clearance_mm
                ),
            });
        }

        let copper_idx = copper.len();
        let label = format!("via #{idx} (net {})", via.net_id.0);
        drills.push(DrillFeature {
            copper_idx: Some(copper_idx),
            net_id: Some(via.net_id),
            center: [via.x_mm, via.y_mm],
            radius: via.drill_mm * 0.5,
            label: label.clone(),
        });
        copper.push(CopperFeature {
            net_id: Some(via.net_id),
            layers: PadLayers::ThroughHole,
            geom,
            label,
            is_pad_idx: None,
            kind: CopperFeatureKind::Standard,
        });
    }

    // NPTH mounting holes
    for (idx, hole) in board.mounting_holes.iter().enumerate() {
        check_finite(hole.x_mm, "mounting_hole.x_mm")?;
        check_finite(hole.y_mm, "mounting_hole.y_mm")?;
        check_pos_finite(hole.drill_mm, "mounting_hole.drill_mm")?;

        let label = format!("mounting hole #{idx}");
        if hole.drill_mm < rules.min_drill_mm - DRC_EPS {
            violations.push(DrcViolation {
                kind: DrcViolationKind::DrillSize,
                layer: None,
                location_mm: [hole.x_mm, hole.y_mm],
                measured_mm: hole.drill_mm,
                required_mm: rules.min_drill_mm,
                detail: format!(
                    "{label} drill {:.4} mm < min {:.4} mm",
                    hole.drill_mm, rules.min_drill_mm
                ),
            });
        }
        let geom = Geom2D::Disk {
            center: [hole.x_mm, hole.y_mm],
            radius: hole.drill_mm * 0.5,
        };
        let edge_clear = geom.min_edge_clearance(board.width_mm, board.height_mm);
        if edge_clear < rules.min_edge_clearance_mm - DRC_EPS {
            violations.push(DrcViolation {
                kind: DrcViolationKind::BoardEdgeClearance,
                layer: None,
                location_mm: [hole.x_mm, hole.y_mm],
                measured_mm: edge_clear,
                required_mm: rules.min_edge_clearance_mm,
                detail: format!(
                    "{label} edge clearance {edge_clear:.4} mm < {:.4} mm",
                    rules.min_edge_clearance_mm
                ),
            });
        }
        drills.push(DrillFeature {
            copper_idx: None,
            net_id: None,
            center: [hole.x_mm, hole.y_mm],
            radius: hole.drill_mm * 0.5,
            label,
        });
    }

    // Copper zones (poured regions + thermal-relief spokes)
    if !board.copper_zones.is_empty() {
        let filled_zones = compute_board_zone_fills(board, true)?;
        for (z_idx, (zone, filled)) in board.copper_zones.iter().zip(filled_zones).enumerate() {
            let layers = match zone.layer {
                Layer::TopCopper => PadLayers::TopOnly,
                Layer::BottomCopper => PadLayers::BottomOnly,
            };
            for (r_idx, rect) in filled.regions.iter().enumerate() {
                let geom = rect.to_geom();
                let edge_clear = geom.min_edge_clearance(board.width_mm, board.height_mm);
                if edge_clear < rules.min_edge_clearance_mm - DRC_EPS {
                    violations.push(DrcViolation {
                        kind: DrcViolationKind::BoardEdgeClearance,
                        layer: Some(zone.layer),
                        location_mm: geom.center(),
                        measured_mm: edge_clear,
                        required_mm: rules.min_edge_clearance_mm,
                        detail: format!(
                            "copper zone #{z_idx} region #{r_idx} (net {}) edge clearance {edge_clear:.4} mm < {:.4} mm",
                            zone.net_id.0, rules.min_edge_clearance_mm
                        ),
                    });
                }
                copper.push(CopperFeature {
                    net_id: Some(zone.net_id),
                    layers,
                    geom,
                    label: format!(
                        "copper zone #{z_idx} region #{r_idx} (net {})",
                        zone.net_id.0
                    ),
                    is_pad_idx: None,
                    kind: CopperFeatureKind::ZoneRegion,
                });
            }
            for (s_idx, spoke) in filled.thermal_spokes.iter().enumerate() {
                let geom = spoke.to_geom();
                let edge_clear = geom.min_edge_clearance(board.width_mm, board.height_mm);
                if edge_clear < rules.min_edge_clearance_mm - DRC_EPS {
                    violations.push(DrcViolation {
                        kind: DrcViolationKind::BoardEdgeClearance,
                        layer: Some(zone.layer),
                        location_mm: geom.center(),
                        measured_mm: edge_clear,
                        required_mm: rules.min_edge_clearance_mm,
                        detail: format!(
                            "copper zone #{z_idx} thermal spoke #{s_idx} (net {}) edge clearance {edge_clear:.4} mm < {:.4} mm",
                            zone.net_id.0, rules.min_edge_clearance_mm
                        ),
                    });
                }
                copper.push(CopperFeature {
                    net_id: Some(zone.net_id),
                    layers,
                    geom,
                    label: format!(
                        "copper zone #{z_idx} thermal spoke #{s_idx} (net {})",
                        zone.net_id.0
                    ),
                    is_pad_idx: None,
                    kind: CopperFeatureKind::ZoneSpoke,
                });
            }
        }
    }

    // Keepout checks
    for (k_idx, keepout) in board.keepouts.iter().enumerate() {
        check_finite(keepout.min_x_mm, "keepout.min_x_mm")?;
        check_finite(keepout.min_y_mm, "keepout.min_y_mm")?;
        check_finite(keepout.max_x_mm, "keepout.max_x_mm")?;
        check_finite(keepout.max_y_mm, "keepout.max_y_mm")?;
        if keepout.min_x_mm >= keepout.max_x_mm || keepout.min_y_mm >= keepout.max_y_mm {
            return Err(EdaError::invalid_input(
                "run_drc",
                "empty or inverted keepout",
            ));
        }
        let k_geom = Geom2D::Rect {
            min: [keepout.min_x_mm, keepout.min_y_mm],
            max: [keepout.max_x_mm, keepout.max_y_mm],
        };
        for feat in &copper {
            let matches_layer = match keepout.layer {
                None => true,
                Some(l) => feat.layers.includes(l),
            };
            if !matches_layer {
                continue;
            }
            let d = geom_distance(feat.geom, k_geom);
            if d < -DRC_EPS {
                violations.push(DrcViolation {
                    kind: DrcViolationKind::KeepoutViolation,
                    layer: keepout.layer.or_else(|| single_layer_of(feat.layers)),
                    location_mm: feat.geom.center(),
                    measured_mm: d,
                    required_mm: 0.0,
                    detail: format!("{} intrudes keepout #{k_idx} by {:.4} mm", feat.label, -d),
                });
            }
        }
    }

    // ShortCircuit and CopperClearance
    for i in 0..copper.len() {
        for j in (i + 1)..copper.len() {
            let a = &copper[i];
            let b = &copper[j];
            if a.net_id.is_some() && a.net_id == b.net_id {
                continue;
            }
            let shared_layer =
                if a.layers.includes(Layer::TopCopper) && b.layers.includes(Layer::TopCopper) {
                    Some(Layer::TopCopper)
                } else if a.layers.includes(Layer::BottomCopper)
                    && b.layers.includes(Layer::BottomCopper)
                {
                    Some(Layer::BottomCopper)
                } else {
                    None
                };
            let Some(layer) = shared_layer else {
                continue;
            };
            let d = geom_distance(a.geom, b.geom);
            if d <= DRC_EPS {
                let ca = a.geom.center();
                let cb = b.geom.center();
                violations.push(DrcViolation {
                    kind: DrcViolationKind::ShortCircuit,
                    layer: Some(layer),
                    location_mm: [(ca[0] + cb[0]) * 0.5, (ca[1] + cb[1]) * 0.5],
                    measured_mm: d.max(0.0),
                    required_mm: rules.min_clearance_mm,
                    detail: format!("short circuit between {} and {}", a.label, b.label),
                });
            } else if d < rules.min_clearance_mm - DRC_EPS {
                let ca = a.geom.center();
                let cb = b.geom.center();
                violations.push(DrcViolation {
                    kind: DrcViolationKind::CopperClearance,
                    layer: Some(layer),
                    location_mm: [(ca[0] + cb[0]) * 0.5, (ca[1] + cb[1]) * 0.5],
                    measured_mm: d,
                    required_mm: rules.min_clearance_mm,
                    detail: format!(
                        "clearance {d:.4} mm < {:.4} mm between {} and {}",
                        rules.min_clearance_mm, a.label, b.label
                    ),
                });
            }
        }
    }

    // DrillToCopperClearance
    for drill in &drills {
        let drill_geom = Geom2D::Disk {
            center: drill.center,
            radius: drill.radius,
        };
        for (c_idx, feat) in copper.iter().enumerate() {
            if drill.copper_idx == Some(c_idx) {
                continue;
            }
            if drill.net_id.is_some() && drill.net_id == feat.net_id {
                continue;
            }
            let d = geom_distance(drill_geom, feat.geom);
            if d < rules.min_drill_to_copper_mm - DRC_EPS {
                violations.push(DrcViolation {
                    kind: DrcViolationKind::DrillToCopperClearance,
                    layer: single_layer_of(feat.layers),
                    location_mm: drill.center,
                    measured_mm: d.max(0.0),
                    required_mm: rules.min_drill_to_copper_mm,
                    detail: format!(
                        "{} drill-to-copper {d:.4} mm < {:.4} mm against {}",
                        drill.label, rules.min_drill_to_copper_mm, feat.label
                    ),
                });
            }
        }
    }

    // DrillToDrillClearance
    for i in 0..drills.len() {
        for j in (i + 1)..drills.len() {
            let a = &drills[i];
            let b = &drills[j];
            let d = dist_point_point(a.center, b.center) - a.radius - b.radius;
            if d < rules.min_drill_to_drill_mm - DRC_EPS {
                violations.push(DrcViolation {
                    kind: DrcViolationKind::DrillToDrillClearance,
                    layer: None,
                    location_mm: [
                        (a.center[0] + b.center[0]) * 0.5,
                        (a.center[1] + b.center[1]) * 0.5,
                    ],
                    measured_mm: d.max(0.0),
                    required_mm: rules.min_drill_to_drill_mm,
                    detail: format!(
                        "drill-to-drill {d:.4} mm < {:.4} mm between {} and {}",
                        rules.min_drill_to_drill_mm, a.label, b.label
                    ),
                });
            }
        }
    }

    // Connectivity / UnroutedNet checks
    let total_nets = board.netlist.nets.len();
    let mut routed_nets = 0usize;

    for net in &board.netlist.nets {
        let mut net_pad_indices = Vec::new();
        let mut missing_pin = None;
        for pin_ref in &net.pins {
            if let Some(p_idx) = pads.iter().position(|p| &p.pin_ref == pin_ref) {
                net_pad_indices.push(p_idx);
            } else {
                missing_pin = Some(pin_ref);
                break;
            }
        }

        if let Some(missing) = missing_pin {
            violations.push(DrcViolation {
                kind: DrcViolationKind::UnroutedNet,
                layer: None,
                location_mm: [0.0, 0.0],
                measured_mm: 0.0,
                required_mm: 1.0,
                detail: format!(
                    "net `{}` pin `{}.{}` has no resolved pad placement",
                    net.name, missing.refdes, missing.pin
                ),
            });
            continue;
        }

        if net_pad_indices.len() <= 1 {
            routed_nets += 1;
            continue;
        }

        let net_items: Vec<&CopperFeature> =
            copper.iter().filter(|f| f.net_id == Some(net.id)).collect();

        let mut uf = UnionFind::new(net_items.len());
        for i in 0..net_items.len() {
            for j in (i + 1)..net_items.len() {
                let a = net_items[i];
                let b = net_items[j];
                let share_layer = (a.layers.includes(Layer::TopCopper)
                    && b.layers.includes(Layer::TopCopper))
                    || (a.layers.includes(Layer::BottomCopper)
                        && b.layers.includes(Layer::BottomCopper));
                if !share_layer {
                    continue;
                }
                let connected = match (a.kind, b.kind, a.geom, b.geom) {
                    (
                        CopperFeatureKind::ZoneRegion,
                        CopperFeatureKind::ZoneRegion,
                        Geom2D::Rect {
                            min: a_min,
                            max: a_max,
                        },
                        Geom2D::Rect {
                            min: b_min,
                            max: b_max,
                        },
                    ) => aabbs_electrically_connected(a_min, a_max, b_min, b_max),
                    (
                        CopperFeatureKind::ZoneSpoke,
                        CopperFeatureKind::ZoneRegion,
                        Geom2D::Rect {
                            min: s_min,
                            max: s_max,
                        },
                        Geom2D::Rect {
                            min: r_min,
                            max: r_max,
                        },
                    )
                    | (
                        CopperFeatureKind::ZoneRegion,
                        CopperFeatureKind::ZoneSpoke,
                        Geom2D::Rect {
                            min: r_min,
                            max: r_max,
                        },
                        Geom2D::Rect {
                            min: s_min,
                            max: s_max,
                        },
                    ) => spoke_connects_rect(s_min, s_max, r_min, r_max),
                    _ => geom_distance(a.geom, b.geom) <= CONNECT_TOL_MM,
                };
                if connected {
                    uf.union(i, j);
                }
            }
        }

        let pad_item_positions: Vec<usize> = net_items
            .iter()
            .enumerate()
            .filter_map(|(item_idx, f)| f.is_pad_idx.map(|_| item_idx))
            .collect();

        let connected = if let Some(&first) = pad_item_positions.first() {
            let root = uf.find(first);
            pad_item_positions.iter().all(|&idx| uf.find(idx) == root)
        } else {
            false
        };

        if connected {
            routed_nets += 1;
        } else {
            let loc = first_pad_loc(&pads, net_pad_indices[0]);
            violations.push(DrcViolation {
                kind: DrcViolationKind::UnroutedNet,
                layer: None,
                location_mm: loc,
                measured_mm: 0.0,
                required_mm: 1.0,
                detail: format!("net `{}` is disconnected (unrouted)", net.name),
            });
        }
    }

    if rules.check_orphan_traces {
        detect_orphan_traces(board, &pads, &mut violations);
    }

    Ok(DrcReport {
        passed: violations.is_empty(),
        violations,
        routed_nets,
        total_nets,
    })
}

fn detect_orphan_traces(
    board: &PcbBoard,
    pads: &[ResolvedPad],
    violations: &mut Vec<DrcViolation>,
) {
    struct NetPad {
        layers: PadLayers,
        geom: Geom2D,
    }
    struct NetTrace {
        board_idx: usize,
        layer: Layer,
        start: [f64; 2],
        end: [f64; 2],
        radius: f64,
        geom: Geom2D,
    }
    struct NetVia {
        geom: Geom2D,
    }

    for net in &board.netlist.nets {
        let net_traces: Vec<NetTrace> = board
            .traces
            .iter()
            .enumerate()
            .filter(|(_, t)| t.net_id == net.id)
            .map(|(idx, t)| NetTrace {
                board_idx: idx,
                layer: t.layer,
                start: t.start,
                end: t.end,
                radius: t.width_mm * 0.5,
                geom: Geom2D::Capsule {
                    a: t.start,
                    b: t.end,
                    radius: t.width_mm * 0.5,
                },
            })
            .collect();
        if net_traces.is_empty() {
            continue;
        }

        let net_pads: Vec<NetPad> = pads
            .iter()
            .filter(|p| p.net_id == Some(net.id))
            .map(|p| NetPad {
                layers: p.layers,
                geom: Geom2D::from_pad(p),
            })
            .collect();

        let net_vias: Vec<NetVia> = board
            .vias
            .iter()
            .filter(|v| v.net_id == net.id)
            .map(|v| NetVia {
                geom: Geom2D::Disk {
                    center: [v.x_mm, v.y_mm],
                    radius: v.pad_diameter_mm * 0.5,
                },
            })
            .collect();

        // Build connectivity UF across [pads..., traces..., vias...] for this net.
        let n_pads = net_pads.len();
        let n_traces = net_traces.len();
        let n_vias = net_vias.len();
        let total = n_pads + n_traces + n_vias;
        let mut uf = UnionFind::new(total);

        let item_layers = |idx: usize| -> PadLayers {
            if idx < n_pads {
                net_pads[idx].layers
            } else if idx < n_pads + n_traces {
                match net_traces[idx - n_pads].layer {
                    Layer::TopCopper => PadLayers::TopOnly,
                    Layer::BottomCopper => PadLayers::BottomOnly,
                }
            } else {
                PadLayers::ThroughHole
            }
        };
        let item_geom = |idx: usize| -> Geom2D {
            if idx < n_pads {
                net_pads[idx].geom
            } else if idx < n_pads + n_traces {
                net_traces[idx - n_pads].geom
            } else {
                net_vias[idx - n_pads - n_traces].geom
            }
        };

        for i in 0..total {
            let li = item_layers(i);
            let gi = item_geom(i);
            for j in (i + 1)..total {
                let lj = item_layers(j);
                let share_layer = (li.includes(Layer::TopCopper) && lj.includes(Layer::TopCopper))
                    || (li.includes(Layer::BottomCopper) && lj.includes(Layer::BottomCopper));
                if !share_layer {
                    continue;
                }
                if geom_distance(gi, item_geom(j)) <= CONNECT_TOL_MM {
                    uf.union(i, j);
                }
            }
        }

        // Count pads in each connected component.
        let mut pad_counts = vec![0usize; total];
        for p_idx in 0..n_pads {
            let r = uf.find(p_idx);
            pad_counts[r] += 1;
        }
        let min_pads_required = n_pads.min(2);

        let mut disconnected_island = vec![false; n_traces];
        let mut active_trace = vec![true; n_traces];
        for ti in 0..n_traces {
            let r = uf.find(n_pads + ti);
            if pad_counts[r] < min_pads_required {
                active_trace[ti] = false;
                disconnected_island[ti] = pad_counts[r] == 0;
            }
        }
        let mut active_via = vec![true; n_vias];
        for (vi, active) in active_via.iter_mut().enumerate() {
            let r = uf.find(n_pads + n_traces + vi);
            if pad_counts[r] < min_pads_required {
                *active = false;
            }
        }

        // Iterative leaf-peeling: prune dead-end vias and dangling trace stubs.
        loop {
            let mut changed = false;

            for vi in 0..n_vias {
                if !active_via[vi] {
                    continue;
                }
                let vg = net_vias[vi].geom;
                let touches_layer = |layer: Layer| -> bool {
                    net_pads.iter().any(|p| {
                        p.layers.includes(layer) && geom_distance(vg, p.geom) <= CONNECT_TOL_MM
                    }) || net_traces.iter().enumerate().any(|(ti, t)| {
                        active_trace[ti]
                            && t.layer == layer
                            && geom_distance(vg, t.geom) <= CONNECT_TOL_MM
                    })
                };
                if !(touches_layer(Layer::TopCopper) && touches_layer(Layer::BottomCopper)) {
                    active_via[vi] = false;
                    changed = true;
                }
            }

            for ti in 0..n_traces {
                if !active_trace[ti] {
                    continue;
                }
                let tr = &net_traces[ti];
                let check_end = |pt: [f64; 2]| -> (bool, Option<usize>, bool) {
                    let disk = Geom2D::Disk {
                        center: pt,
                        radius: tr.radius,
                    };
                    let mut pad_hit = None;
                    let mut multi_pads = false;
                    for (pi, p) in net_pads.iter().enumerate() {
                        if p.layers.includes(tr.layer)
                            && geom_distance(disk, p.geom) <= CONNECT_TOL_MM
                        {
                            if pad_hit.is_some() {
                                multi_pads = true;
                            } else {
                                pad_hit = Some(pi);
                            }
                        }
                    }
                    let mut touches_non_pad = false;
                    for (tj, other) in net_traces.iter().enumerate() {
                        if tj != ti
                            && active_trace[tj]
                            && other.layer == tr.layer
                            && geom_distance(disk, other.geom) <= CONNECT_TOL_MM
                        {
                            touches_non_pad = true;
                            break;
                        }
                    }
                    if !touches_non_pad {
                        for (vj, via) in net_vias.iter().enumerate() {
                            if active_via[vj] && geom_distance(disk, via.geom) <= CONNECT_TOL_MM {
                                touches_non_pad = true;
                                break;
                            }
                        }
                    }
                    (touches_non_pad, pad_hit, multi_pads)
                };

                let (s_other, s_pad, s_multi) = check_end(tr.start);
                let (e_other, e_pad, e_multi) = check_end(tr.end);
                let start_anchored = s_other || s_pad.is_some();
                let end_anchored = e_other || e_pad.is_some();
                let same_pad_only = !s_other
                    && !e_other
                    && !s_multi
                    && !e_multi
                    && s_pad.is_some()
                    && s_pad == e_pad;

                if !start_anchored || !end_anchored || same_pad_only {
                    active_trace[ti] = false;
                    changed = true;
                }
            }

            if !changed {
                break;
            }
        }

        for (ti, tr) in net_traces.iter().enumerate() {
            if !active_trace[ti] {
                let mid = [
                    (tr.start[0] + tr.end[0]) * 0.5,
                    (tr.start[1] + tr.end[1]) * 0.5,
                ];
                let seg_len = dist_point_point(tr.start, tr.end);
                let reason = if disconnected_island[ti] {
                    "floating disconnected trace"
                } else {
                    "dangling trace stub"
                };
                violations.push(DrcViolation {
                    kind: DrcViolationKind::OrphanTrace,
                    layer: Some(tr.layer),
                    location_mm: mid,
                    measured_mm: seg_len,
                    required_mm: 0.0,
                    detail: format!(
                        "trace #{} (net `{}`) is an orphan {reason}",
                        tr.board_idx, net.name
                    ),
                });
            }
        }
    }
}

pub fn enforce_drc(board: &PcbBoard, rules: &DesignRules) -> Result<DrcReport, EdaError> {
    let report = run_drc(board, rules)?;
    if !report.passed {
        let preview: Vec<String> = report
            .violations
            .iter()
            .take(5)
            .map(|v| format!("[{:?}] {}", v.kind, v.detail))
            .collect();
        return Err(EdaError::DrcViolation {
            violation_count: report.violations.len(),
            detail: preview.join("; "),
        });
    }
    Ok(report)
}

fn single_layer_of(layers: PadLayers) -> Option<Layer> {
    match layers {
        PadLayers::TopOnly => Some(Layer::TopCopper),
        PadLayers::BottomOnly => Some(Layer::BottomCopper),
        PadLayers::ThroughHole => None,
    }
}

fn first_pad_loc(pads: &[ResolvedPad], idx: usize) -> [f64; 2] {
    pads.get(idx).map_or([0.0, 0.0], |p| [p.x_mm, p.y_mm])
}
