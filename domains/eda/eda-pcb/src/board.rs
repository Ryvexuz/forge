use std::collections::{BTreeMap, BTreeSet};

use crate::copper_zone::{CopperZone, ZonePourSummary, pour_board_zones};
use crate::error::EdaError;
use crate::schematic::{NetId, Netlist, PinRef, Schematic};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Layer {
    TopCopper,
    BottomCopper,
}

impl Layer {
    pub fn index(self) -> usize {
        match self {
            Self::TopCopper => 0,
            Self::BottomCopper => 1,
        }
    }

    pub fn from_index(idx: usize) -> Option<Self> {
        match idx {
            0 => Some(Self::TopCopper),
            1 => Some(Self::BottomCopper),
            _ => None,
        }
    }

    pub fn other(self) -> Self {
        match self {
            Self::TopCopper => Self::BottomCopper,
            Self::BottomCopper => Self::TopCopper,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PadLayers {
    TopOnly,
    BottomOnly,
    ThroughHole,
}

impl PadLayers {
    pub fn includes(self, layer: Layer) -> bool {
        match self {
            Self::TopOnly => layer == Layer::TopCopper,
            Self::BottomOnly => layer == Layer::BottomCopper,
            Self::ThroughHole => true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PadShape {
    Circle { diameter_mm: f64 },
    Rect { width_mm: f64, height_mm: f64 },
    Oblong { width_mm: f64, height_mm: f64 },
}

impl PadShape {
    pub(crate) fn validate(self, context: &str) -> Result<(), EdaError> {
        match self {
            Self::Circle { diameter_mm } => check_pos_finite(diameter_mm, context),
            Self::Rect {
                width_mm,
                height_mm,
            }
            | Self::Oblong {
                width_mm,
                height_mm,
            } => {
                check_pos_finite(width_mm, context)?;
                check_pos_finite(height_mm, context)
            }
        }
    }

    pub(crate) fn rotated_orthogonal(self, quarter_turns: u8) -> Self {
        if quarter_turns % 2 == 1 {
            match self {
                Self::Circle { diameter_mm } => Self::Circle { diameter_mm },
                Self::Rect {
                    width_mm,
                    height_mm,
                } => Self::Rect {
                    width_mm: height_mm,
                    height_mm: width_mm,
                },
                Self::Oblong {
                    width_mm,
                    height_mm,
                } => Self::Oblong {
                    width_mm: height_mm,
                    height_mm: width_mm,
                },
            }
        } else {
            self
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PadDef {
    pub pin: String,
    pub rel_x_mm: f64,
    pub rel_y_mm: f64,
    pub shape: PadShape,
    pub drill_mm: Option<f64>,
    pub layers: PadLayers,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FootprintPlacement {
    pub refdes: String,
    pub x_mm: f64,
    pub y_mm: f64,
    /// Orthogonal component rotation in `{0.0, 90.0, 180.0, 270.0}` degrees.
    pub rotation_deg: f64,
    pub side: Layer,
    pub pads: Vec<PadDef>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedPad {
    pub pin_ref: PinRef,
    pub net_id: Option<NetId>,
    pub x_mm: f64,
    pub y_mm: f64,
    pub shape: PadShape,
    pub drill_mm: Option<f64>,
    pub layers: PadLayers,
}

#[derive(Debug, Clone, PartialEq)]
pub struct KeepoutZone {
    pub min_x_mm: f64,
    pub min_y_mm: f64,
    pub max_x_mm: f64,
    pub max_y_mm: f64,
    pub layer: Option<Layer>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TraceSegment {
    pub net_id: NetId,
    pub layer: Layer,
    pub start: [f64; 2],
    pub end: [f64; 2],
    pub width_mm: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Via {
    pub net_id: NetId,
    pub x_mm: f64,
    pub y_mm: f64,
    pub pad_diameter_mm: f64,
    pub drill_mm: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MountingHole {
    pub x_mm: f64,
    pub y_mm: f64,
    pub drill_mm: f64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComponentMetadata {
    pub footprint: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PcbBoard {
    pub width_mm: f64,
    pub height_mm: f64,
    pub netlist: Netlist,
    pub placements: Vec<FootprintPlacement>,
    pub keepouts: Vec<KeepoutZone>,
    pub traces: Vec<TraceSegment>,
    pub vias: Vec<Via>,
    pub mounting_holes: Vec<MountingHole>,
    pub component_metadata: BTreeMap<String, ComponentMetadata>,
    pub copper_zones: Vec<CopperZone>,
}

impl PcbBoard {
    pub fn new(width_mm: f64, height_mm: f64, netlist: Netlist) -> Result<Self, EdaError> {
        check_pos_finite(width_mm, "board width_mm")?;
        check_pos_finite(height_mm, "board height_mm")?;
        Ok(Self {
            width_mm,
            height_mm,
            netlist,
            placements: Vec::new(),
            keepouts: Vec::new(),
            traces: Vec::new(),
            vias: Vec::new(),
            mounting_holes: Vec::new(),
            component_metadata: BTreeMap::new(),
            copper_zones: Vec::new(),
        })
    }

    pub fn add_placement(&mut self, placement: FootprintPlacement) -> Result<(), EdaError> {
        if placement.refdes.trim().is_empty() {
            return Err(EdaError::invalid_input(
                "PcbBoard::add_placement",
                "placement refdes cannot be empty",
            ));
        }
        if self.placements.iter().any(|p| p.refdes == placement.refdes) {
            return Err(EdaError::invalid_input(
                "PcbBoard::add_placement",
                format!("duplicate placement refdes `{}`", placement.refdes),
            ));
        }
        check_finite(placement.x_mm, "placement.x_mm")?;
        check_finite(placement.y_mm, "placement.y_mm")?;
        let _ = parse_quarter_turns(placement.rotation_deg)?;

        let mut seen_pins = BTreeSet::new();
        for pad in &placement.pads {
            if pad.pin.trim().is_empty() {
                return Err(EdaError::invalid_input(
                    "PcbBoard::add_placement",
                    format!(
                        "placement `{}` has pad with empty pin name",
                        placement.refdes
                    ),
                ));
            }
            if !seen_pins.insert(pad.pin.as_str()) {
                return Err(EdaError::invalid_input(
                    "PcbBoard::add_placement",
                    format!(
                        "placement `{}` has duplicate pad pin `{}`",
                        placement.refdes, pad.pin
                    ),
                ));
            }
            check_finite(pad.rel_x_mm, "pad.rel_x_mm")?;
            check_finite(pad.rel_y_mm, "pad.rel_y_mm")?;
            pad.shape
                .validate(&format!("pad `{}.{}` shape", placement.refdes, pad.pin))?;
            if let Some(drill) = pad.drill_mm {
                check_pos_finite(
                    drill,
                    &format!("pad `{}.{}` drill_mm", placement.refdes, pad.pin),
                )?;
            }
        }

        self.placements.push(placement);
        Ok(())
    }

    pub fn add_keepout(&mut self, keepout: KeepoutZone) -> Result<(), EdaError> {
        check_finite(keepout.min_x_mm, "keepout.min_x_mm")?;
        check_finite(keepout.min_y_mm, "keepout.min_y_mm")?;
        check_finite(keepout.max_x_mm, "keepout.max_x_mm")?;
        check_finite(keepout.max_y_mm, "keepout.max_y_mm")?;
        if keepout.min_x_mm >= keepout.max_x_mm || keepout.min_y_mm >= keepout.max_y_mm {
            return Err(EdaError::invalid_input(
                "PcbBoard::add_keepout",
                "keepout zone must satisfy min_x < max_x and min_y < max_y",
            ));
        }
        self.keepouts.push(keepout);
        Ok(())
    }

    pub fn add_mounting_hole(&mut self, hole: MountingHole) -> Result<(), EdaError> {
        check_finite(hole.x_mm, "mounting_hole.x_mm")?;
        check_finite(hole.y_mm, "mounting_hole.y_mm")?;
        check_pos_finite(hole.drill_mm, "mounting_hole.drill_mm")?;
        self.mounting_holes.push(hole);
        Ok(())
    }

    pub fn add_copper_zone(&mut self, zone: CopperZone) -> Result<(), EdaError> {
        zone.validate()?;
        if !self.netlist.nets.iter().any(|n| n.id == zone.net_id) {
            return Err(EdaError::invalid_input(
                "PcbBoard::add_copper_zone",
                format!("copper zone references unknown net {}", zone.net_id.0),
            ));
        }
        self.copper_zones.push(zone);
        Ok(())
    }

    pub fn pour_copper_zones(&mut self) -> Result<ZonePourSummary, EdaError> {
        pour_board_zones(self)
    }

    pub fn set_component_metadata(
        &mut self,
        refdes: impl Into<String>,
        footprint: impl Into<String>,
        value: impl Into<String>,
    ) {
        self.component_metadata.insert(
            refdes.into(),
            ComponentMetadata {
                footprint: footprint.into(),
                value: value.into(),
            },
        );
    }

    pub fn attach_schematic_metadata(&mut self, schematic: &Schematic) {
        for comp in &schematic.components {
            self.set_component_metadata(
                comp.refdes.clone(),
                comp.footprint.clone(),
                comp.value.clone(),
            );
        }
    }

    pub fn resolved_pads(&self) -> Result<Vec<ResolvedPad>, EdaError> {
        self.validate_net_ownership()?;
        let mut out = Vec::new();
        let mut seen_refdes = BTreeSet::new();
        for placement in &self.placements {
            if placement.refdes.trim().is_empty() || !seen_refdes.insert(placement.refdes.as_str())
            {
                return Err(EdaError::invalid_input(
                    "PcbBoard::resolved_pads",
                    format!("empty or duplicate placement refdes `{}`", placement.refdes),
                ));
            }
            check_finite(placement.x_mm, "placement.x_mm")?;
            check_finite(placement.y_mm, "placement.y_mm")?;
            let q = parse_quarter_turns(placement.rotation_deg)?;

            let mut seen_pins = BTreeSet::new();
            for pad in &placement.pads {
                if pad.pin.trim().is_empty() || !seen_pins.insert(pad.pin.as_str()) {
                    return Err(EdaError::invalid_input(
                        "PcbBoard::resolved_pads",
                        format!("empty or duplicate pad `{}.{}`", placement.refdes, pad.pin),
                    ));
                }
                check_finite(pad.rel_x_mm, "pad.rel_x_mm")?;
                check_finite(pad.rel_y_mm, "pad.rel_y_mm")?;
                pad.shape
                    .validate(&format!("pad `{}.{}` shape", placement.refdes, pad.pin))?;
                if let Some(drill) = pad.drill_mm {
                    check_pos_finite(drill, "pad.drill_mm")?;
                }
                let (dx, dy) = rotate_offset(pad.rel_x_mm, pad.rel_y_mm, q);
                check_finite(placement.x_mm + dx, "resolved pad x_mm")?;
                check_finite(placement.y_mm + dy, "resolved pad y_mm")?;
                let pin_ref = PinRef::new(&placement.refdes, &pad.pin);
                let net_id = self.netlist.pin_to_net.get(&pin_ref).copied();
                out.push(ResolvedPad {
                    pin_ref,
                    net_id,
                    x_mm: placement.x_mm + dx,
                    y_mm: placement.y_mm + dy,
                    shape: pad.shape.rotated_orthogonal(q),
                    drill_mm: pad.drill_mm,
                    layers: pad.layers,
                });
            }
        }
        Ok(out)
    }

    // Both sides of the compiled index remain publicly editable. A lost
    // pin mapping would silently remove that terminal from connectivity DRC.
    fn validate_net_ownership(&self) -> Result<(), EdaError> {
        let invalid = |detail| EdaError::invalid_input("board netlist", detail);
        let mut ids = BTreeSet::new();
        let mut names = BTreeSet::new();
        let mut pins = BTreeSet::new();
        for net in &self.netlist.nets {
            if !ids.insert(net.id)
                || net.name.trim().is_empty()
                || !names.insert(&net.name)
                || net.pins.len() < 2
            {
                return Err(invalid(format!("invalid or duplicate net `{}`", net.name)));
            }
            for pin in &net.pins {
                if !pins.insert(pin) || self.netlist.pin_to_net.get(pin) != Some(&net.id) {
                    return Err(invalid(format!(
                        "inconsistent owner for {}.{}",
                        pin.refdes, pin.pin
                    )));
                }
            }
        }
        if pins.len() != self.netlist.pin_to_net.len() {
            return Err(invalid("pin index contains undeclared pins".to_string()));
        }
        for id in self
            .traces
            .iter()
            .map(|t| t.net_id)
            .chain(self.vias.iter().map(|v| v.net_id))
            .chain(self.copper_zones.iter().map(|z| z.net_id))
        {
            if !ids.contains(&id) {
                return Err(invalid(format!("copper references unknown net {}", id.0)));
            }
        }
        Ok(())
    }
}

pub(crate) fn check_finite(v: f64, context: &str) -> Result<(), EdaError> {
    if !v.is_finite() {
        return Err(EdaError::non_finite(context));
    }
    Ok(())
}

pub(crate) fn check_pos_finite(v: f64, context: &str) -> Result<(), EdaError> {
    check_finite(v, context)?;
    if v <= 0.0 {
        return Err(EdaError::invalid_input(
            context,
            format!("{context} must be > 0, got {v}"),
        ));
    }
    Ok(())
}

pub(crate) fn parse_quarter_turns(rotation_deg: f64) -> Result<u8, EdaError> {
    check_finite(rotation_deg, "placement.rotation_deg")?;
    const TOL: f64 = 1e-9;
    if (rotation_deg - 0.0).abs() <= TOL {
        Ok(0)
    } else if (rotation_deg - 90.0).abs() <= TOL {
        Ok(1)
    } else if (rotation_deg - 180.0).abs() <= TOL {
        Ok(2)
    } else if (rotation_deg - 270.0).abs() <= TOL {
        Ok(3)
    } else {
        Err(EdaError::invalid_input(
            "placement.rotation_deg",
            format!("rotation_deg must be one of {{0, 90, 180, 270}}, got {rotation_deg}"),
        ))
    }
}

fn rotate_offset(rx: f64, ry: f64, quarter_turns: u8) -> (f64, f64) {
    match quarter_turns % 4 {
        0 => (rx, ry),
        1 => (-ry, rx),
        2 => (-rx, -ry),
        _ => (ry, -rx),
    }
}

// --- Exact Euclidean 2D Geometry Primitives shared by router and DRC ---

#[derive(Debug, Clone, Copy)]
pub(crate) enum Geom2D {
    Disk {
        center: [f64; 2],
        radius: f64,
    },
    Capsule {
        a: [f64; 2],
        b: [f64; 2],
        radius: f64,
    },
    Rect {
        min: [f64; 2],
        max: [f64; 2],
    },
}

impl Geom2D {
    pub(crate) fn from_pad(pad: &ResolvedPad) -> Self {
        Self::from_pad_shape([pad.x_mm, pad.y_mm], pad.shape)
    }

    pub(crate) fn from_pad_shape(c: [f64; 2], shape: PadShape) -> Self {
        match shape {
            PadShape::Circle { diameter_mm } => Self::Disk {
                center: c,
                radius: diameter_mm * 0.5,
            },
            PadShape::Rect {
                width_mm,
                height_mm,
            } => Self::Rect {
                min: [c[0] - width_mm * 0.5, c[1] - height_mm * 0.5],
                max: [c[0] + width_mm * 0.5, c[1] + height_mm * 0.5],
            },
            PadShape::Oblong {
                width_mm,
                height_mm,
            } => {
                if (width_mm - height_mm).abs() <= 1e-12 {
                    Self::Disk {
                        center: c,
                        radius: width_mm * 0.5,
                    }
                } else if width_mm > height_mm {
                    let half_span = (width_mm - height_mm) * 0.5;
                    Self::Capsule {
                        a: [c[0] - half_span, c[1]],
                        b: [c[0] + half_span, c[1]],
                        radius: height_mm * 0.5,
                    }
                } else {
                    let half_span = (height_mm - width_mm) * 0.5;
                    Self::Capsule {
                        a: [c[0], c[1] - half_span],
                        b: [c[0], c[1] + half_span],
                        radius: width_mm * 0.5,
                    }
                }
            }
        }
    }

    pub(crate) fn aabb(self) -> ([f64; 2], [f64; 2]) {
        match self {
            Self::Disk { center, radius } => (
                [center[0] - radius, center[1] - radius],
                [center[0] + radius, center[1] + radius],
            ),
            Self::Capsule { a, b, radius } => (
                [a[0].min(b[0]) - radius, a[1].min(b[1]) - radius],
                [a[0].max(b[0]) + radius, a[1].max(b[1]) + radius],
            ),
            Self::Rect { min, max } => (min, max),
        }
    }

    pub(crate) fn center(self) -> [f64; 2] {
        match self {
            Self::Disk { center, .. } => center,
            Self::Capsule { a, b, .. } => [(a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5],
            Self::Rect { min, max } => [(min[0] + max[0]) * 0.5, (min[1] + max[1]) * 0.5],
        }
    }

    pub(crate) fn min_edge_clearance(self, width_mm: f64, height_mm: f64) -> f64 {
        let (min, max) = self.aabb();
        min[0]
            .min(min[1])
            .min(width_mm - max[0])
            .min(height_mm - max[1])
    }
}

#[inline]
pub(crate) fn dist_point_point(a: [f64; 2], b: [f64; 2]) -> f64 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let d2 = dx * dx + dy * dy;
    if d2.is_finite() && (d2 == 0.0 || d2 >= 1e-300) {
        d2.sqrt()
    } else {
        dx.hypot(dy)
    }
}

#[inline]
pub(crate) fn dist2_point_segment(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let abx = b[0] - a[0];
    let aby = b[1] - a[1];
    let len2 = abx * abx + aby * aby;
    if len2 <= 1e-24 {
        let dx = p[0] - a[0];
        let dy = p[1] - a[1];
        return dx * dx + dy * dy;
    }
    let t = (((p[0] - a[0]) * abx + (p[1] - a[1]) * aby) / len2).clamp(0.0, 1.0);
    let dx = p[0] - (a[0] + t * abx);
    let dy = p[1] - (a[1] + t * aby);
    dx * dx + dy * dy
}

#[inline]
pub(crate) fn dist_point_segment(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    dist2_point_segment(p, a, b).sqrt()
}

#[inline]
fn orient2d(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> f64 {
    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
}

#[inline]
fn on_segment_bbox(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> bool {
    p[0] >= a[0].min(b[0]) - 1e-12
        && p[0] <= a[0].max(b[0]) + 1e-12
        && p[1] >= a[1].min(b[1]) - 1e-12
        && p[1] <= a[1].max(b[1]) + 1e-12
}

pub(crate) fn segments_intersect(a1: [f64; 2], a2: [f64; 2], b1: [f64; 2], b2: [f64; 2]) -> bool {
    if a1[0].max(a2[0]) < b1[0].min(b2[0]) - 1e-12
        || b1[0].max(b2[0]) < a1[0].min(a2[0]) - 1e-12
        || a1[1].max(a2[1]) < b1[1].min(b2[1]) - 1e-12
        || b1[1].max(b2[1]) < a1[1].min(a2[1]) - 1e-12
    {
        return false;
    }
    let o1 = orient2d(a1, a2, b1);
    let o2 = orient2d(a1, a2, b2);
    let o3 = orient2d(b1, b2, a1);
    let o4 = orient2d(b1, b2, a2);

    if ((o1 > 1e-12 && o2 < -1e-12) || (o1 < -1e-12 && o2 > 1e-12))
        && ((o3 > 1e-12 && o4 < -1e-12) || (o3 < -1e-12 && o4 > 1e-12))
    {
        return true;
    }
    if o1.abs() <= 1e-12 && on_segment_bbox(b1, a1, a2) {
        return true;
    }
    if o2.abs() <= 1e-12 && on_segment_bbox(b2, a1, a2) {
        return true;
    }
    if o3.abs() <= 1e-12 && on_segment_bbox(a1, b1, b2) {
        return true;
    }
    if o4.abs() <= 1e-12 && on_segment_bbox(a2, b1, b2) {
        return true;
    }
    false
}

#[inline]
pub(crate) fn dist2_segment_segment(a1: [f64; 2], a2: [f64; 2], b1: [f64; 2], b2: [f64; 2]) -> f64 {
    if segments_intersect(a1, a2, b1, b2) {
        return 0.0;
    }
    dist2_point_segment(a1, b1, b2)
        .min(dist2_point_segment(a2, b1, b2))
        .min(dist2_point_segment(b1, a1, a2))
        .min(dist2_point_segment(b2, a1, a2))
}

pub(crate) fn dist_segment_segment(a1: [f64; 2], a2: [f64; 2], b1: [f64; 2], b2: [f64; 2]) -> f64 {
    dist2_segment_segment(a1, a2, b1, b2).sqrt()
}

#[inline]
pub(crate) fn dist2_point_aabb(p: [f64; 2], min: [f64; 2], max: [f64; 2]) -> f64 {
    let dx = (min[0] - p[0]).max(0.0).max(p[0] - max[0]);
    let dy = (min[1] - p[1]).max(0.0).max(p[1] - max[1]);
    dx * dx + dy * dy
}

pub(crate) fn dist_point_aabb(p: [f64; 2], min: [f64; 2], max: [f64; 2]) -> f64 {
    dist2_point_aabb(p, min, max).sqrt()
}

pub(crate) fn dist_aabb_aabb(
    min1: [f64; 2],
    max1: [f64; 2],
    min2: [f64; 2],
    max2: [f64; 2],
) -> f64 {
    let dx = (min1[0] - max2[0]).max(min2[0] - max1[0]);
    let dy = (min1[1] - max2[1]).max(min2[1] - max1[1]);
    // Keepout checks need a signed gap. For overlapping rectangles the
    // shortest separation is along the axis of least penetration.
    if dx <= 0.0 && dy <= 0.0 {
        dx.max(dy)
    } else {
        let px = dx.max(0.0);
        let py = dy.max(0.0);
        (px * px + py * py).sqrt()
    }
}

fn segment_intersects_aabb(a: [f64; 2], b: [f64; 2], min: [f64; 2], max: [f64; 2]) -> bool {
    let mut t0 = 0.0f64;
    let mut t1 = 1.0f64;
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let checks = [
        (-dx, a[0] - min[0]),
        (dx, max[0] - a[0]),
        (-dy, a[1] - min[1]),
        (dy, max[1] - a[1]),
    ];
    for (p, q) in checks {
        if p.abs() <= 1e-15 {
            if q < -1e-12 {
                return false;
            }
        } else {
            let r = q / p;
            if p < 0.0 {
                if r > t1 {
                    return false;
                }
                if r > t0 {
                    t0 = r;
                }
            } else {
                if r < t0 {
                    return false;
                }
                if r < t1 {
                    t1 = r;
                }
            }
        }
    }
    t0 <= t1 + 1e-12
}

#[inline]
pub(crate) fn dist2_segment_aabb(a: [f64; 2], b: [f64; 2], min: [f64; 2], max: [f64; 2]) -> f64 {
    if segment_intersects_aabb(a, b, min, max) {
        return 0.0;
    }
    let c0 = [min[0], min[1]];
    let c1 = [max[0], min[1]];
    let c2 = [max[0], max[1]];
    let c3 = [min[0], max[1]];
    dist2_point_aabb(a, min, max)
        .min(dist2_point_aabb(b, min, max))
        .min(dist2_point_segment(c0, a, b))
        .min(dist2_point_segment(c1, a, b))
        .min(dist2_point_segment(c2, a, b))
        .min(dist2_point_segment(c3, a, b))
}

pub(crate) fn dist_segment_aabb(a: [f64; 2], b: [f64; 2], min: [f64; 2], max: [f64; 2]) -> f64 {
    dist2_segment_aabb(a, b, min, max).sqrt()
}

/// Fast exact `geom_distance(g1, g2) < limit` using AABB rejection and squared distances.
#[inline]
pub(crate) fn geom_distance_lt(g1: Geom2D, g2: Geom2D, limit: f64) -> bool {
    let (min1, max1) = g1.aabb();
    let (min2, max2) = g2.aabb();
    if max1[0] + limit <= min2[0]
        || max2[0] + limit <= min1[0]
        || max1[1] + limit <= min2[1]
        || max2[1] + limit <= min1[1]
    {
        return false;
    }
    match (g1, g2) {
        (
            Geom2D::Disk {
                center: c1,
                radius: r1,
            },
            Geom2D::Disk {
                center: c2,
                radius: r2,
            },
        ) => {
            let eff = limit + r1 + r2;
            if eff <= 0.0 {
                return false;
            }
            let dx = c1[0] - c2[0];
            let dy = c1[1] - c2[1];
            dx * dx + dy * dy < eff * eff
        }
        (
            Geom2D::Disk {
                center: c,
                radius: r1,
            },
            Geom2D::Capsule { a, b, radius: r2 },
        )
        | (
            Geom2D::Capsule { a, b, radius: r2 },
            Geom2D::Disk {
                center: c,
                radius: r1,
            },
        ) => {
            let eff = limit + r1 + r2;
            eff > 0.0 && dist2_point_segment(c, a, b) < eff * eff
        }
        (Geom2D::Disk { center, radius }, Geom2D::Rect { min, max })
        | (Geom2D::Rect { min, max }, Geom2D::Disk { center, radius }) => {
            let eff = limit + radius;
            eff > 0.0 && dist2_point_aabb(center, min, max) < eff * eff
        }
        (
            Geom2D::Capsule {
                a: a1,
                b: b1,
                radius: r1,
            },
            Geom2D::Capsule {
                a: a2,
                b: b2,
                radius: r2,
            },
        ) => {
            let eff = limit + r1 + r2;
            eff > 0.0 && dist2_segment_segment(a1, b1, a2, b2) < eff * eff
        }
        (Geom2D::Capsule { a, b, radius }, Geom2D::Rect { min, max })
        | (Geom2D::Rect { min, max }, Geom2D::Capsule { a, b, radius }) => {
            let eff = limit + radius;
            eff > 0.0 && dist2_segment_aabb(a, b, min, max) < eff * eff
        }
        (
            Geom2D::Rect {
                min: min1,
                max: max1,
            },
            Geom2D::Rect {
                min: min2,
                max: max2,
            },
        ) => dist_aabb_aabb(min1, max1, min2, max2) < limit,
    }
}

pub(crate) fn geom_distance(g1: Geom2D, g2: Geom2D) -> f64 {
    match (g1, g2) {
        (
            Geom2D::Disk {
                center: c1,
                radius: r1,
            },
            Geom2D::Disk {
                center: c2,
                radius: r2,
            },
        ) => dist_point_point(c1, c2) - r1 - r2,
        (
            Geom2D::Disk {
                center: c,
                radius: r1,
            },
            Geom2D::Capsule { a, b, radius: r2 },
        )
        | (
            Geom2D::Capsule { a, b, radius: r2 },
            Geom2D::Disk {
                center: c,
                radius: r1,
            },
        ) => dist_point_segment(c, a, b) - r1 - r2,
        (Geom2D::Disk { center, radius }, Geom2D::Rect { min, max })
        | (Geom2D::Rect { min, max }, Geom2D::Disk { center, radius }) => {
            dist_point_aabb(center, min, max) - radius
        }
        (
            Geom2D::Capsule {
                a: a1,
                b: b1,
                radius: r1,
            },
            Geom2D::Capsule {
                a: a2,
                b: b2,
                radius: r2,
            },
        ) => dist_segment_segment(a1, b1, a2, b2) - r1 - r2,
        (Geom2D::Capsule { a, b, radius }, Geom2D::Rect { min, max })
        | (Geom2D::Rect { min, max }, Geom2D::Capsule { a, b, radius }) => {
            dist_segment_aabb(a, b, min, max) - radius
        }
        (
            Geom2D::Rect {
                min: min1,
                max: max1,
            },
            Geom2D::Rect {
                min: min2,
                max: max2,
            },
        ) => dist_aabb_aabb(min1, max1, min2, max2),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schematic::{
        PinDirection, Schematic, SchematicComponent, SchematicNet, SchematicPin, compile_netlist,
    };

    #[test]
    fn rotation_swaps_rect_and_oblong_and_defers_clearance() {
        let mut sch = Schematic::new();
        sch.add_component(SchematicComponent {
            refdes: "U1".to_string(),
            footprint: "IC".to_string(),
            value: "IC".to_string(),
            pins: vec![
                SchematicPin {
                    name: "1".to_string(),
                    direction: PinDirection::Output,
                },
                SchematicPin {
                    name: "2".to_string(),
                    direction: PinDirection::Passive,
                },
            ],
        })
        .unwrap();
        sch.add_component(SchematicComponent {
            refdes: "R1".to_string(),
            footprint: "R".to_string(),
            value: "1k".to_string(),
            pins: vec![
                SchematicPin {
                    name: "1".to_string(),
                    direction: PinDirection::Input,
                },
                SchematicPin {
                    name: "2".to_string(),
                    direction: PinDirection::Passive,
                },
            ],
        })
        .unwrap();
        sch.add_net(SchematicNet {
            name: "SIG".to_string(),
            pins: vec![PinRef::new("U1", "1"), PinRef::new("R1", "1")],
        })
        .unwrap();
        let netlist = compile_netlist(&sch).unwrap();

        let mut board = PcbBoard::new(40.0, 30.0, netlist).unwrap();
        // Placement near edge and invalid rotation test
        assert!(
            board
                .add_placement(FootprintPlacement {
                    refdes: "BAD".to_string(),
                    x_mm: 5.0,
                    y_mm: 5.0,
                    rotation_deg: 45.0,
                    side: Layer::TopCopper,
                    pads: vec![],
                })
                .is_err()
        );

        board
            .add_placement(FootprintPlacement {
                refdes: "U1".to_string(),
                x_mm: 10.0,
                y_mm: 10.0,
                rotation_deg: 90.0,
                side: Layer::TopCopper,
                pads: vec![
                    PadDef {
                        pin: "1".to_string(),
                        rel_x_mm: 1.0,
                        rel_y_mm: 0.0,
                        shape: PadShape::Rect {
                            width_mm: 1.6,
                            height_mm: 0.8,
                        },
                        drill_mm: None,
                        layers: PadLayers::TopOnly,
                    },
                    PadDef {
                        pin: "2".to_string(),
                        rel_x_mm: 0.0,
                        rel_y_mm: 2.0,
                        shape: PadShape::Oblong {
                            width_mm: 2.0,
                            height_mm: 1.0,
                        },
                        drill_mm: Some(0.5),
                        layers: PadLayers::ThroughHole,
                    },
                ],
            })
            .unwrap();

        let resolved = board.resolved_pads().unwrap();
        assert_eq!(resolved.len(), 2);
        assert!((resolved[0].x_mm - 10.0).abs() < 1e-9);
        assert!((resolved[0].y_mm - 11.0).abs() < 1e-9);
        assert_eq!(
            resolved[0].shape,
            PadShape::Rect {
                width_mm: 0.8,
                height_mm: 1.6
            }
        );
        assert!((resolved[1].x_mm - 8.0).abs() < 1e-9);
        assert!((resolved[1].y_mm - 10.0).abs() < 1e-9);
        assert_eq!(
            resolved[1].shape,
            PadShape::Oblong {
                width_mm: 1.0,
                height_mm: 2.0
            }
        );
    }
}
