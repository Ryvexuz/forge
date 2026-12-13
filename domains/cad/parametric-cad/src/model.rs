use std::collections::BTreeSet;

use brep_kernel::brep::TopoRole;

use crate::settings::{ParametricConfig, ParametricError};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FeatureId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PartRevision(pub u64);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SemanticRef {
    EdgeByProvenance {
        owner_feature: FeatureId,
        role: TopoRole,
        local_id: u32,
    },
    FaceByProvenance {
        owner_feature: FeatureId,
        role: TopoRole,
        local_id: u32,
    },
    EdgeBySharedFaces {
        face_a: Box<SemanticRef>,
        face_b: Box<SemanticRef>,
        tag: Option<u32>,
    },
}

impl SemanticRef {
    pub fn is_face_ref(&self) -> bool {
        matches!(self, Self::FaceByProvenance { .. })
    }

    pub fn is_edge_ref(&self) -> bool {
        matches!(
            self,
            Self::EdgeByProvenance { .. } | Self::EdgeBySharedFaces { .. }
        )
    }

    pub fn validate(&self, depth: usize) -> Result<(), ParametricError> {
        if depth > 4 {
            return Err(ParametricError::invalid_input(
                "semantic_ref",
                "semantic reference nesting depth exceeds 4",
            ));
        }
        match self {
            Self::EdgeByProvenance { owner_feature, .. }
            | Self::FaceByProvenance { owner_feature, .. } => {
                if owner_feature.0 == 0 {
                    return Err(ParametricError::invalid_input(
                        "semantic_ref",
                        "owner_feature id must be >= 1",
                    ));
                }
                Ok(())
            }
            Self::EdgeBySharedFaces { face_a, face_b, .. } => {
                if !face_a.is_face_ref() || !face_b.is_face_ref() {
                    return Err(ParametricError::invalid_input(
                        "semantic_ref",
                        "EdgeBySharedFaces endpoints must be face references",
                    ));
                }
                if face_a == face_b {
                    return Err(ParametricError::invalid_input(
                        "semantic_ref",
                        "EdgeBySharedFaces requires two distinct face descriptors",
                    ));
                }
                face_a.validate(depth + 1)?;
                face_b.validate(depth + 1)?;
                Ok(())
            }
        }
    }

    pub fn describe(&self) -> String {
        match self {
            Self::EdgeByProvenance {
                owner_feature,
                role,
                local_id,
            } => format!("Edge({},{role:?},{local_id})", owner_feature.0),
            Self::FaceByProvenance {
                owner_feature,
                role,
                local_id,
            } => format!("Face({},{role:?},{local_id})", owner_feature.0),
            Self::EdgeBySharedFaces {
                face_a,
                face_b,
                tag,
            } => match tag {
                Some(t) => format!(
                    "SharedEdge({},{},tag={t})",
                    face_a.describe(),
                    face_b.describe()
                ),
                None => format!("SharedEdge({},{})", face_a.describe(), face_b.describe()),
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SketchPlane {
    XY,
    XZ,
    YZ,
    OnParentFace {
        parent: FeatureId,
        face: SemanticRef,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct SketchPoint {
    pub id: u32,
    pub x: f64,
    pub y: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SketchSegment {
    pub id: u32,
    pub start: u32,
    pub end: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DimensionAxis {
    X,
    Y,
    Euclidean,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SketchConstraint {
    FixedPoint {
        point: u32,
        x: f64,
        y: f64,
    },
    Coincident {
        p1: u32,
        p2: u32,
    },
    Horizontal {
        p1: u32,
        p2: u32,
    },
    Vertical {
        p1: u32,
        p2: u32,
    },
    DistanceX {
        p1: u32,
        p2: u32,
        value_mm: f64,
    },
    DistanceY {
        p1: u32,
        p2: u32,
        value_mm: f64,
    },
    Distance {
        p1: u32,
        p2: u32,
        value_mm: f64,
    },
    NamedDimension {
        name: String,
        p1: u32,
        p2: u32,
        axis: DimensionAxis,
        value_mm: f64,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct SketchSpec {
    pub plane: SketchPlane,
    pub points: Vec<SketchPoint>,
    pub segments: Vec<SketchSegment>,
    pub constraints: Vec<SketchConstraint>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExtrudeSpec {
    pub sketch: FeatureId,
    pub base_solid: Option<FeatureId>,
    pub attach_face: Option<SemanticRef>,
    pub height_mm: f64,
    pub height_dim_name: Option<String>,
    pub direction_sign: i8,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RevolveSpec {
    pub sketch: FeatureId,
    pub axis_origin: [f64; 2],
    pub axis_dir: [f64; 2],
    pub angle_deg: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FilletSpec {
    pub target_solid: FeatureId,
    pub edge: SemanticRef,
    pub radius_mm: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChamferSpec {
    pub target_solid: FeatureId,
    pub edge: SemanticRef,
    pub distance_mm: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum FeatureKind {
    Sketch(SketchSpec),
    Extrude(ExtrudeSpec),
    Revolve(RevolveSpec),
    Fillet(FilletSpec),
    Chamfer(ChamferSpec),
}

#[derive(Debug, Clone, PartialEq)]
pub struct FeatureNode {
    pub id: FeatureId,
    pub kind: FeatureKind,
}

impl FeatureNode {
    pub fn is_solid_producing(&self) -> bool {
        !matches!(self.kind, FeatureKind::Sketch(_))
    }

    pub fn dependencies(&self) -> Vec<FeatureId> {
        match &self.kind {
            FeatureKind::Sketch(s) => match &s.plane {
                SketchPlane::OnParentFace { parent, .. } => vec![*parent],
                SketchPlane::XY | SketchPlane::XZ | SketchPlane::YZ => Vec::new(),
            },
            FeatureKind::Extrude(e) => match e.base_solid {
                Some(b) if b != e.sketch => vec![e.sketch, b],
                _ => vec![e.sketch],
            },
            FeatureKind::Revolve(r) => vec![r.sketch],
            FeatureKind::Fillet(f) => vec![f.target_solid],
            FeatureKind::Chamfer(c) => vec![c.target_solid],
        }
    }

    pub fn validate(&self, config: &ParametricConfig) -> Result<(), ParametricError> {
        if self.id.0 == 0 {
            return Err(ParametricError::invalid_input(
                "feature.id",
                "feature id must be >= 1",
            ));
        }

        match &self.kind {
            FeatureKind::Sketch(s) => validate_sketch_spec(s, config),
            FeatureKind::Extrude(e) => {
                if e.sketch.0 == 0 {
                    return Err(ParametricError::invalid_input(
                        "extrude.sketch",
                        "sketch id must be >= 1",
                    ));
                }
                if e.direction_sign != 1 && e.direction_sign != -1 {
                    return Err(ParametricError::invalid_input(
                        "extrude.direction_sign",
                        format!("direction_sign must be +1 or -1, got {}", e.direction_sign),
                    ));
                }
                let _ = config.validate_dim(e.height_mm, "extrude.height_mm")?;
                if let Some(name) = &e.height_dim_name {
                    validate_identifier(name, "extrude.height_dim_name")?;
                }
                match (&e.base_solid, &e.attach_face) {
                    (Some(base), Some(face_ref)) => {
                        if base.0 == 0 {
                            return Err(ParametricError::invalid_input(
                                "extrude.base_solid",
                                "base_solid id must be >= 1",
                            ));
                        }
                        if e.direction_sign != 1 {
                            return Err(ParametricError::invalid_input(
                                "extrude.direction_sign",
                                "attached boss extrude requires direction_sign == 1",
                            ));
                        }
                        if !face_ref.is_face_ref() {
                            return Err(ParametricError::invalid_input(
                                "extrude.attach_face",
                                "attach_face must be a FaceByProvenance reference",
                            ));
                        }
                        face_ref.validate(0)?;
                    }
                    (None, None) => {}
                    _ => {
                        return Err(ParametricError::invalid_input(
                            "extrude.attach_face",
                            "base_solid and attach_face must either both be Some or both be None",
                        ));
                    }
                }
                Ok(())
            }
            FeatureKind::Revolve(r) => {
                if r.sketch.0 == 0 {
                    return Err(ParametricError::invalid_input(
                        "revolve.sketch",
                        "sketch id must be >= 1",
                    ));
                }
                let _ = config.validate_coord(r.axis_origin[0], "revolve.axis_origin[0]")?;
                let _ = config.validate_coord(r.axis_origin[1], "revolve.axis_origin[1]")?;
                let dx = config.validate_coord(r.axis_dir[0], "revolve.axis_dir[0]")?;
                let dy = config.validate_coord(r.axis_dir[1], "revolve.axis_dir[1]")?;
                if (dx * dx + dy * dy).sqrt() <= 1e-12 {
                    return Err(ParametricError::invalid_input(
                        "revolve.axis_dir",
                        "revolution axis direction must be non-zero",
                    ));
                }
                let _ = config.validate_angle_deg(r.angle_deg, "revolve.angle_deg")?;
                Ok(())
            }
            FeatureKind::Fillet(f) => {
                if f.target_solid.0 == 0 {
                    return Err(ParametricError::invalid_input(
                        "fillet.target_solid",
                        "target_solid id must be >= 1",
                    ));
                }
                if !f.edge.is_edge_ref() {
                    return Err(ParametricError::invalid_input(
                        "fillet.edge",
                        "fillet target must be an edge SemanticRef",
                    ));
                }
                f.edge.validate(0)?;
                let _ = config.validate_radius(f.radius_mm, "fillet.radius_mm")?;
                Ok(())
            }
            FeatureKind::Chamfer(c) => {
                if c.target_solid.0 == 0 {
                    return Err(ParametricError::invalid_input(
                        "chamfer.target_solid",
                        "target_solid id must be >= 1",
                    ));
                }
                if !c.edge.is_edge_ref() {
                    return Err(ParametricError::invalid_input(
                        "chamfer.edge",
                        "chamfer target must be an edge SemanticRef",
                    ));
                }
                c.edge.validate(0)?;
                let _ = config.validate_chamfer(c.distance_mm, "chamfer.distance_mm")?;
                Ok(())
            }
        }
    }
}

pub fn validate_identifier(name: &str, context: &str) -> Result<(), ParametricError> {
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(ParametricError::invalid_input(
            context,
            format!("invalid identifier `{name}`"),
        ));
    }
    Ok(())
}

fn validate_sketch_spec(s: &SketchSpec, config: &ParametricConfig) -> Result<(), ParametricError> {
    match &s.plane {
        SketchPlane::XY | SketchPlane::XZ | SketchPlane::YZ => {}
        SketchPlane::OnParentFace { parent, face } => {
            if parent.0 == 0 {
                return Err(ParametricError::invalid_input(
                    "sketch.plane.parent",
                    "parent feature id must be >= 1",
                ));
            }
            if !face.is_face_ref() {
                return Err(ParametricError::invalid_input(
                    "sketch.plane.face",
                    "OnParentFace must use FaceByProvenance",
                ));
            }
            face.validate(0)?;
        }
    }

    let total_entities = s
        .points
        .len()
        .saturating_add(s.segments.len())
        .saturating_add(s.constraints.len());
    if total_entities > config.max_sketch_entities {
        return Err(ParametricError::resource_limit(format!(
            "sketch entity count {total_entities} exceeds max_sketch_entities={}",
            config.max_sketch_entities
        )));
    }
    if s.points.len() < 3 {
        return Err(ParametricError::invalid_input(
            "sketch.points",
            format!("sketch requires >= 3 points, got {}", s.points.len()),
        ));
    }
    if s.segments.len() < 3 {
        return Err(ParametricError::invalid_input(
            "sketch.segments",
            format!("sketch requires >= 3 segments, got {}", s.segments.len()),
        ));
    }

    let mut point_ids = BTreeSet::new();
    for pt in &s.points {
        if !point_ids.insert(pt.id) {
            return Err(ParametricError::duplicate_id(
                "sketch point",
                pt.id.to_string(),
            ));
        }
        let _ = config.validate_coord(pt.x, "sketch.point.x")?;
        let _ = config.validate_coord(pt.y, "sketch.point.y")?;
    }

    let mut seg_ids = BTreeSet::new();
    for seg in &s.segments {
        if !seg_ids.insert(seg.id) {
            return Err(ParametricError::duplicate_id(
                "sketch segment",
                seg.id.to_string(),
            ));
        }
        if seg.start == seg.end {
            return Err(ParametricError::invalid_input(
                "sketch.segment",
                format!("segment {} has start == end ({})", seg.id, seg.start),
            ));
        }
        if !point_ids.contains(&seg.start) || !point_ids.contains(&seg.end) {
            return Err(ParametricError::invalid_input(
                "sketch.segment",
                format!("segment {} references unknown point", seg.id),
            ));
        }
    }

    // Verify segments form a single simple closed chain in loop order
    let mut loop_points = BTreeSet::new();
    let n_seg = s.segments.len();
    for i in 0..n_seg {
        let cur = s.segments[i];
        let next = s.segments[(i + 1) % n_seg];
        if cur.end != next.start {
            return Err(ParametricError::invalid_input(
                "sketch.segments",
                format!(
                    "open or disordered sketch loop between segment {} (end={}) and {} (start={})",
                    cur.id, cur.end, next.id, next.start
                ),
            ));
        }
        if !loop_points.insert(cur.start) {
            return Err(ParametricError::invalid_input(
                "sketch.segments",
                format!("figure-8 or repeated vertex {} in sketch loop", cur.start),
            ));
        }
    }

    let mut dim_names = BTreeSet::new();
    for c in &s.constraints {
        match c {
            SketchConstraint::FixedPoint { point, x, y } => {
                if !point_ids.contains(point) {
                    return Err(ParametricError::invalid_input(
                        "sketch.constraint",
                        format!("FixedPoint references unknown point {point}"),
                    ));
                }
                let _ = config.validate_coord(*x, "sketch.fixed.x")?;
                let _ = config.validate_coord(*y, "sketch.fixed.y")?;
            }
            SketchConstraint::Coincident { p1, p2 }
            | SketchConstraint::Horizontal { p1, p2 }
            | SketchConstraint::Vertical { p1, p2 } => {
                check_point_pair(&point_ids, *p1, *p2)?;
            }
            SketchConstraint::DistanceX { p1, p2, value_mm }
            | SketchConstraint::DistanceY { p1, p2, value_mm }
            | SketchConstraint::Distance { p1, p2, value_mm } => {
                check_point_pair(&point_ids, *p1, *p2)?;
                let _ = config.validate_dim(*value_mm, "sketch.distance")?;
            }
            SketchConstraint::NamedDimension {
                name,
                p1,
                p2,
                axis: _,
                value_mm,
            } => {
                validate_identifier(name, "sketch.dimension.name")?;
                if !dim_names.insert(name.clone()) {
                    return Err(ParametricError::duplicate_id("dimension", name.clone()));
                }
                check_point_pair(&point_ids, *p1, *p2)?;
                let _ = config.validate_dim(*value_mm, &format!("dim.{name}"))?;
            }
        }
    }

    Ok(())
}

fn check_point_pair(
    point_ids: &BTreeSet<u32>,
    p1: u32,
    p2: u32,
) -> Result<(), ParametricError> {
    if p1 == p2 {
        return Err(ParametricError::invalid_input(
            "sketch.constraint",
            format!("binary constraint requires p1 != p2 (got {p1})"),
        ));
    }
    if !point_ids.contains(&p1) || !point_ids.contains(&p2) {
        return Err(ParametricError::invalid_input(
            "sketch.constraint",
            format!("constraint references unknown point ({p1}, {p2})"),
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq)]
pub struct PartDocument {
    pub unit: String,
    pub revision: u64,
    /// Explicit suppression roots. Dependent features are inactive only while blocked.
    pub suppressed: BTreeSet<FeatureId>,
    pub features: Vec<FeatureNode>,
}

impl Default for PartDocument {
    fn default() -> Self {
        Self::new()
    }
}

impl PartDocument {
    pub fn new() -> Self {
        Self {
            unit: "mm".to_string(),
            revision: 0,
            suppressed: BTreeSet::new(),
            features: Vec::new(),
        }
    }

    pub fn feature(&self, id: FeatureId) -> Option<&FeatureNode> {
        self.features.iter().find(|f| f.id == id)
    }

    pub fn feature_mut(&mut self, id: FeatureId) -> Option<&mut FeatureNode> {
        self.features.iter_mut().find(|f| f.id == id)
    }

    pub fn validate(&self, config: &ParametricConfig) -> Result<(), ParametricError> {
        if self.unit != config.canonical_unit {
            return Err(ParametricError::invalid_input(
                "document.unit",
                format!(
                    "expected unit `{}`, got `{}`",
                    config.canonical_unit, self.unit
                ),
            ));
        }
        if self.features.len() > config.max_features {
            return Err(ParametricError::resource_limit(format!(
                "feature count {} exceeds max_features={}",
                self.features.len(),
                config.max_features
            )));
        }

        let mut seen_ids = BTreeSet::new();
        for f in &self.features {
            if !seen_ids.insert(f.id) {
                return Err(ParametricError::duplicate_id("feature", f.id.0.to_string()));
            }
            f.validate(config)?;
        }

        if let Some(id) = self.suppressed.difference(&seen_ids).next() {
            return Err(ParametricError::invalid_input(
                "document.suppressed",
                format!("unknown feature {}", id.0),
            ));
        }

        // Cross-feature existence and kind compatibility checks
        for f in &self.features {
            for dep_id in f.dependencies() {
                if dep_id == f.id {
                    return Err(ParametricError::CycleDetected { feature_id: f.id.0 });
                }
                if !seen_ids.contains(&dep_id) {
                    return Err(ParametricError::DanglingDependency {
                        feature_id: f.id.0,
                        missing_parent: dep_id.0,
                    });
                }
            }

            match &f.kind {
                FeatureKind::Sketch(s) => {
                    if let SketchPlane::OnParentFace { parent, .. } = &s.plane {
                        let parent_node = self.feature(*parent).unwrap();
                        if !parent_node.is_solid_producing() {
                            return Err(ParametricError::invalid_input(
                                "sketch.plane",
                                format!(
                                    "sketch {} OnParentFace parent {} is not a solid feature",
                                    f.id.0, parent.0
                                ),
                            ));
                        }
                    }
                }
                FeatureKind::Extrude(e) => {
                    let sk = self.feature(e.sketch).unwrap();
                    if !matches!(sk.kind, FeatureKind::Sketch(_)) {
                        return Err(ParametricError::invalid_input(
                            "extrude.sketch",
                            format!("feature {} is not a Sketch", e.sketch.0),
                        ));
                    }
                    if let Some(base) = e.base_solid {
                        let bn = self.feature(base).unwrap();
                        if !bn.is_solid_producing() {
                            return Err(ParametricError::invalid_input(
                                "extrude.base_solid",
                                format!("feature {} is not a solid feature", base.0),
                            ));
                        }
                    }
                }
                FeatureKind::Revolve(r) => {
                    let sk = self.feature(r.sketch).unwrap();
                    if !matches!(sk.kind, FeatureKind::Sketch(_)) {
                        return Err(ParametricError::invalid_input(
                            "revolve.sketch",
                            format!("feature {} is not a Sketch", r.sketch.0),
                        ));
                    }
                }
                FeatureKind::Fillet(fil) => {
                    let target = self.feature(fil.target_solid).unwrap();
                    if !target.is_solid_producing() {
                        return Err(ParametricError::invalid_input(
                            "fillet.target_solid",
                            format!("feature {} is not a solid feature", fil.target_solid.0),
                        ));
                    }
                }
                FeatureKind::Chamfer(ch) => {
                    let target = self.feature(ch.target_solid).unwrap();
                    if !target.is_solid_producing() {
                        return Err(ParametricError::invalid_input(
                            "chamfer.target_solid",
                            format!("feature {} is not a solid feature", ch.target_solid.0),
                        ));
                    }
                }
            }
        }

        Ok(())
    }
}
