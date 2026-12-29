use std::collections::{BTreeMap, BTreeSet};
use std::f64::consts::PI;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::config::{BrepConfig, validate_physical_f64};
use crate::error::CadError;
use crate::math::{
    GL16_NODES, GL16_WEIGHTS, Vec3, add3, check_finite_f64, check_vec3_bounded,
    check_vec3_finite, cross3, default_ortho_ref, dist3, dot3, norm3, normalize3,
    orthonormal_frame, scale3, sub3,
};
use crate::nurbs::{NurbsCurve, NurbsSurface, unique_knot_spans};

static NEXT_SOLID_ID: AtomicU64 = AtomicU64::new(1);

pub(crate) fn allocate_solid_id() -> SolidId {
    SolidId(NEXT_SOLID_ID.fetch_add(1, Ordering::Relaxed))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SolidId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct VertexId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EdgeId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FaceId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EdgeHandle {
    pub solid_id: SolidId,
    pub generation: u64,
    pub edge_id: EdgeId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FaceHandle {
    pub solid_id: SolidId,
    pub generation: u64,
    pub face_id: FaceId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum TopoRole {
    CapStart,
    CapEnd,
    SideWall(u32),
    RevolveStep(u32),
    RevolveOuter(u32),
    FilletCyl(u32),
    ChamferBevel(u32),
    BossWall(u32),
    BossTop,
    Imported(u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SemanticTag {
    pub feature_id: u64,
    pub role: TopoRole,
    pub local_id: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CurveGeom {
    Line {
        origin: Vec3,
        dir: Vec3,
    },
    Circle {
        center: Vec3,
        axis: Vec3,
        ref_dir: Vec3,
        radius: f64,
    },
    Nurbs(NurbsCurve),
}

impl CurveGeom {
    pub fn evaluate(&self, t: f64) -> Result<Vec3, CadError> {
        let t = check_finite_f64(t, "curve.t")?;
        match self {
            Self::Line { origin, dir } => Ok(add3(*origin, scale3(*dir, t))),
            Self::Circle {
                center,
                axis,
                ref_dir,
                radius,
            } => {
                let y_axis = cross3(*axis, *ref_dir);
                let (sin_t, cos_t) = t.sin_cos();
                Ok(add3(
                    *center,
                    scale3(
                        add3(scale3(*ref_dir, cos_t), scale3(y_axis, sin_t)),
                        *radius,
                    ),
                ))
            }
            Self::Nurbs(curve) => curve.evaluate(t),
        }
    }

    pub fn derivative(&self, t: f64) -> Result<Vec3, CadError> {
        let t = check_finite_f64(t, "curve.t")?;
        match self {
            Self::Line { dir, .. } => Ok(*dir),
            Self::Circle {
                axis,
                ref_dir,
                radius,
                ..
            } => {
                let y_axis = cross3(*axis, *ref_dir);
                let (sin_t, cos_t) = t.sin_cos();
                Ok(scale3(
                    add3(scale3(*ref_dir, -sin_t), scale3(y_axis, cos_t)),
                    *radius,
                ))
            }
            Self::Nurbs(curve) => Ok(curve.derivatives(t)?.d1),
        }
    }

    pub fn tangent(&self, t: f64) -> Result<Vec3, CadError> {
        normalize3(self.derivative(t)?, "curve.tangent")
    }

    pub fn validate(&self, config: &BrepConfig) -> Result<(), CadError> {
        match self {
            Self::Line { origin, dir } => {
                let _ = check_vec3_bounded(*origin, config.coord_abs_max_mm, "line.origin")?;
                let d = normalize3(*dir, "line.dir")?;
                if (norm3(*dir) - 1.0).abs() > 1e-9 || dist3(*dir, d) > 1e-9 {
                    return Err(CadError::invalid_input(
                        "line.dir",
                        "line direction must be a unit vector",
                    ));
                }
                Ok(())
            }
            Self::Circle {
                center,
                axis,
                ref_dir,
                radius,
            } => {
                let _ = check_vec3_bounded(*center, config.coord_abs_max_mm, "circle.center")?;
                validate_physical_f64(
                    "circle.radius",
                    *radius,
                    config.radius_min_mm,
                    config.radius_max_mm,
                )?;
                let (u, _, n) = orthonormal_frame(*axis, *ref_dir, "circle.frame")?;
                if dist3(*axis, n) > 1e-9 || dist3(*ref_dir, u) > 1e-9 {
                    return Err(CadError::invalid_input(
                        "circle.frame",
                        "circle axis and ref_dir must be orthonormal",
                    ));
                }
                Ok(())
            }
            Self::Nurbs(curve) => curve.validate(config),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum SurfaceGeom {
    Plane {
        origin: Vec3,
        normal: Vec3,
        ref_dir: Vec3,
    },
    Cylinder {
        origin: Vec3,
        axis: Vec3,
        ref_dir: Vec3,
        radius: f64,
    },
    Nurbs(NurbsSurface),
}

impl SurfaceGeom {
    pub fn validate(&self, config: &BrepConfig) -> Result<(), CadError> {
        match self {
            Self::Plane {
                origin,
                normal,
                ref_dir,
            } => {
                let _ = check_vec3_bounded(*origin, config.coord_abs_max_mm, "plane.origin")?;
                let (u, _, n) = orthonormal_frame(*normal, *ref_dir, "plane.frame")?;
                if dist3(*normal, n) > 1e-9 || dist3(*ref_dir, u) > 1e-9 {
                    return Err(CadError::invalid_input(
                        "plane.frame",
                        "plane normal and ref_dir must be orthonormal",
                    ));
                }
                Ok(())
            }
            Self::Cylinder {
                origin,
                axis,
                ref_dir,
                radius,
            } => {
                let _ = check_vec3_bounded(*origin, config.coord_abs_max_mm, "cylinder.origin")?;
                validate_physical_f64(
                    "cylinder.radius",
                    *radius,
                    config.radius_min_mm,
                    config.radius_max_mm,
                )?;
                let (u, _, n) = orthonormal_frame(*axis, *ref_dir, "cylinder.frame")?;
                if dist3(*axis, n) > 1e-9 || dist3(*ref_dir, u) > 1e-9 {
                    return Err(CadError::invalid_input(
                        "cylinder.frame",
                        "cylinder axis and ref_dir must be orthonormal",
                    ));
                }
                Ok(())
            }
            Self::Nurbs(surf) => surf.validate(config),
        }
    }

    pub fn unit_normal_at(&self, point: Vec3, same_sense: bool) -> Result<Vec3, CadError> {
        let p = check_vec3_finite(point, "surface.point")?;
        let base_n = match self {
            Self::Plane { normal, .. } => *normal,
            Self::Cylinder { origin, axis, .. } => {
                let rel = sub3(p, *origin);
                let axial = dot3(rel, *axis);
                let radial = sub3(rel, scale3(*axis, axial));
                normalize3(radial, "cylinder.normal")?
            }
            Self::Nurbs(surf) => {
                let (u, v) = project_point_to_nurbs(surf, p)?;
                surf.derivatives(u, v)?.normal
            }
        };
        Ok(if same_sense {
            base_n
        } else {
            scale3(base_n, -1.0)
        })
    }

    pub fn signed_distance_abs(&self, point: Vec3) -> Result<f64, CadError> {
        let p = check_vec3_finite(point, "surface.point")?;
        match self {
            Self::Plane { origin, normal, .. } => Ok(dot3(sub3(p, *origin), *normal).abs()),
            Self::Cylinder {
                origin,
                axis,
                radius,
                ..
            } => {
                let rel = sub3(p, *origin);
                let axial = dot3(rel, *axis);
                let radial = sub3(rel, scale3(*axis, axial));
                Ok((norm3(radial) - *radius).abs())
            }
            Self::Nurbs(surf) => {
                let (u, v) = project_point_to_nurbs(surf, p)?;
                let q = surf.evaluate(u, v)?;
                Ok(dist3(p, q))
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Vertex {
    pub id: VertexId,
    pub point: Vec3,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Edge {
    pub id: EdgeId,
    pub start: VertexId,
    pub end: VertexId,
    pub curve: CurveGeom,
    pub t_start: f64,
    pub t_end: f64,
    pub tag: Option<SemanticTag>,
}

impl Edge {
    pub fn evaluate(&self, t: f64) -> Result<Vec3, CadError> {
        self.curve.evaluate(t)
    }

    pub fn arc_length_approx(&self) -> Result<f64, CadError> {
        match &self.curve {
            CurveGeom::Line { .. } => Ok((self.t_end - self.t_start).abs()),
            CurveGeom::Circle { radius, .. } => Ok(radius * (self.t_end - self.t_start).abs()),
            CurveGeom::Nurbs(c) => {
                let spans = unique_knot_spans(&c.knots, self.t_start, self.t_end);
                let mut len = 0.0;
                for (a, b) in spans {
                    let mid = 0.5 * (a + b);
                    let half = 0.5 * (b - a);
                    let mut sum = 0.0;
                    for i in 0..16 {
                        let t = mid + half * GL16_NODES[i];
                        let d = c.derivatives(t)?.d1;
                        sum += GL16_WEIGHTS[i] * norm3(d);
                    }
                    len += half * sum;
                }
                Ok(len)
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OrientedEdge {
    pub edge_id: EdgeId,
    pub forward: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EdgeLoop {
    pub edges: Vec<OrientedEdge>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Face {
    pub id: FaceId,
    pub surface: SurfaceGeom,
    pub same_sense: bool,
    pub outer_loop: EdgeLoop,
    pub inner_loops: Vec<EdgeLoop>,
    pub tag: Option<SemanticTag>,
}

impl Face {
    pub fn all_loops(&self) -> impl Iterator<Item = &EdgeLoop> {
        std::iter::once(&self.outer_loop).chain(self.inner_loops.iter())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SurfaceTypeCounts {
    pub planar: usize,
    pub cylindrical: usize,
    pub nurbs: usize,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoundingBox {
    pub min: Vec3,
    pub max: Vec3,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MassProperties {
    pub volume_mm3: f64,
    pub surface_area_mm2: f64,
    pub centroid_mm: Vec3,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TangencyWitness {
    pub edge_id: EdgeId,
    pub sample_point: Vec3,
    pub fillet_normal: Vec3,
    pub adjacent_normal: Vec3,
    pub normal_diff: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Axis {
    X,
    Y,
    Z,
}

#[derive(Debug, Clone, PartialEq)]
pub enum EdgePredicate {
    MidpointNear {
        target: Vec3,
        tol: f64,
    },
    EndpointsMatch {
        a: Vec3,
        b: Vec3,
        tol: f64,
    },
    AxisAlignedThrough {
        axis: Axis,
        coord_a: f64,
        coord_b: f64,
        tol: f64,
    },
    SemanticTagMatch {
        feature_id: u64,
        role: TopoRole,
        local_id: u32,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum FacePredicate {
    SemanticTagMatch {
        feature_id: u64,
        role: TopoRole,
        local_id: u32,
    },
    PlanarAtZ {
        z: f64,
        tol: f64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SketchPlaneFrame {
    pub origin: Vec3,
    pub x_axis: Vec3,
    pub y_axis: Vec3,
    pub normal: Vec3,
}

impl SketchPlaneFrame {
    pub fn xy() -> Self {
        Self {
            origin: [0.0, 0.0, 0.0],
            x_axis: [1.0, 0.0, 0.0],
            y_axis: [0.0, 1.0, 0.0],
            normal: [0.0, 0.0, 1.0],
        }
    }

    pub fn xz() -> Self {
        Self {
            origin: [0.0, 0.0, 0.0],
            x_axis: [1.0, 0.0, 0.0],
            y_axis: [0.0, 0.0, 1.0],
            normal: [0.0, -1.0, 0.0],
        }
    }

    pub fn yz() -> Self {
        Self {
            origin: [0.0, 0.0, 0.0],
            x_axis: [0.0, 1.0, 0.0],
            y_axis: [0.0, 0.0, 1.0],
            normal: [1.0, 0.0, 0.0],
        }
    }

    pub fn new(origin: Vec3, x_axis: Vec3, normal: Vec3) -> Result<Self, CadError> {
        let o = check_vec3_finite(origin, "sketch_plane.origin")?;
        let (x, y, n) = orthonormal_frame(normal, x_axis, "sketch_plane")?;
        Ok(Self {
            origin: o,
            x_axis: x,
            y_axis: y,
            normal: n,
        })
    }

    pub fn from_plane_face(face: &Face) -> Result<Self, CadError> {
        match &face.surface {
            SurfaceGeom::Plane {
                origin,
                normal,
                ref_dir,
            } => {
                let outward_n = if face.same_sense {
                    *normal
                } else {
                    scale3(*normal, -1.0)
                };
                Self::new(*origin, *ref_dir, outward_n)
            }
            _ => Err(CadError::invalid_input(
                "sketch_plane",
                "target face is not planar",
            )),
        }
    }

    pub fn point_3d(&self, p2: [f64; 2]) -> Vec3 {
        add3(
            self.origin,
            add3(scale3(self.x_axis, p2[0]), scale3(self.y_axis, p2[1])),
        )
    }

    pub fn project_2d(&self, p3: Vec3) -> [f64; 2] {
        let rel = sub3(p3, self.origin);
        [dot3(rel, self.x_axis), dot3(rel, self.y_axis)]
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Solid {
    id: SolidId,
    generation: u64,
    vertices: Vec<Vertex>,
    edges: Vec<Edge>,
    faces: Vec<Face>,
}

impl Solid {
    pub fn from_parts(
        id: SolidId,
        generation: u64,
        vertices: Vec<Vertex>,
        edges: Vec<Edge>,
        faces: Vec<Face>,
        config: &BrepConfig,
    ) -> Result<Self, CadError> {
        let solid = Self {
            id,
            generation,
            vertices,
            edges,
            faces,
        };
        solid.validate(config)?;
        Ok(solid)
    }

    pub fn id(&self) -> SolidId {
        self.id
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn vertices(&self) -> &[Vertex] {
        &self.vertices
    }

    pub fn edges(&self) -> &[Edge] {
        &self.edges
    }

    pub fn faces(&self) -> &[Face] {
        &self.faces
    }

    pub fn face(&self, handle: FaceHandle) -> Result<&Face, CadError> {
        if handle.solid_id != self.id || handle.generation != self.generation {
            return Err(CadError::selection(format!(
                "stale or foreign FaceHandle ({:?}, gen {}) for solid {:?} gen {}",
                handle.solid_id, handle.generation, self.id, self.generation
            )));
        }
        self.faces
            .iter()
            .find(|f| f.id == handle.face_id)
            .ok_or_else(|| CadError::selection(format!("missing face {:?}", handle.face_id)))
    }

    pub fn edge(&self, handle: EdgeHandle) -> Result<&Edge, CadError> {
        if handle.solid_id != self.id || handle.generation != self.generation {
            return Err(CadError::selection(format!(
                "stale or foreign EdgeHandle ({:?}, gen {}) for solid {:?} gen {}",
                handle.solid_id, handle.generation, self.id, self.generation
            )));
        }
        self.edges
            .iter()
            .find(|e| e.id == handle.edge_id)
            .ok_or_else(|| CadError::selection(format!("missing edge {:?}", handle.edge_id)))
    }

    pub(crate) fn vertex_map(&self) -> BTreeMap<VertexId, &Vertex> {
        self.vertices.iter().map(|v| (v.id, v)).collect()
    }

    pub(crate) fn edge_map(&self) -> BTreeMap<EdgeId, &Edge> {
        self.edges.iter().map(|e| (e.id, e)).collect()
    }

    pub fn face_handle(&self, face_id: FaceId) -> FaceHandle {
        FaceHandle {
            solid_id: self.id,
            generation: self.generation,
            face_id,
        }
    }

    pub fn edge_handle(&self, edge_id: EdgeId) -> EdgeHandle {
        EdgeHandle {
            solid_id: self.id,
            generation: self.generation,
            edge_id,
        }
    }

    pub fn select_face(&self, pred: &FacePredicate) -> Result<FaceHandle, CadError> {
        let mut matches = Vec::new();
        for face in &self.faces {
            let matched = match pred {
                FacePredicate::SemanticTagMatch {
                    feature_id,
                    role,
                    local_id,
                } => face.tag.is_some_and(|t| {
                    t.feature_id == *feature_id && t.role == *role && t.local_id == *local_id
                }),
                FacePredicate::PlanarAtZ { z, tol } => {
                    if !z.is_finite() || !tol.is_finite() || *tol < 0.0 {
                        return Err(CadError::invalid_input(
                            "face_predicate",
                            "non-finite or negative tolerance",
                        ));
                    }
                    match &face.surface {
                        SurfaceGeom::Plane { origin, normal, .. } => {
                            normal[2].abs() >= 1.0 - 1e-6 && (origin[2] - *z).abs() <= *tol
                        }
                        _ => false,
                    }
                }
            };
            if matched {
                matches.push(self.face_handle(face.id));
            }
        }
        match matches.len() {
            1 => Ok(matches[0]),
            0 => Err(CadError::selection("face predicate matched 0 faces")),
            n => Err(CadError::selection(format!(
                "face predicate ambiguous: matched {n} faces"
            ))),
        }
    }

    pub fn surface_type_counts(&self) -> SurfaceTypeCounts {
        let mut counts = SurfaceTypeCounts {
            planar: 0,
            cylindrical: 0,
            nurbs: 0,
        };
        for face in &self.faces {
            match &face.surface {
                SurfaceGeom::Plane { .. } => counts.planar += 1,
                SurfaceGeom::Cylinder { .. } => counts.cylindrical += 1,
                SurfaceGeom::Nurbs(_) => counts.nurbs += 1,
            }
        }
        counts
    }

    pub fn face_normal_at(&self, face: FaceHandle, point: Vec3) -> Result<Vec3, CadError> {
        let f = self.face(face)?;
        f.surface.unit_normal_at(point, f.same_sense)
    }

    pub fn tangency_witnesses_for_face(
        &self,
        fillet_face: FaceHandle,
    ) -> Result<Vec<TangencyWitness>, CadError> {
        let f = self.face(fillet_face)?;
        if !matches!(f.surface, SurfaceGeom::Cylinder { .. }) {
            return Err(CadError::invalid_input(
                "tangency_witnesses",
                "target face is not cylindrical",
            ));
        }

        let emap = self.edge_map();
        let mut line_edges = Vec::new();
        for oe in &f.outer_loop.edges {
            let e = emap.get(&oe.edge_id).ok_or_else(|| {
                CadError::topology(format!("missing edge {:?}", oe.edge_id))
            })?;
            if matches!(e.curve, CurveGeom::Line { .. }) {
                line_edges.push(*e);
            }
        }
        if line_edges.len() != 2 {
            return Err(CadError::invalid_input(
                "tangency_witnesses",
                format!(
                    "expected 2 straight tangency edges on fillet face, found {}",
                    line_edges.len()
                ),
            ));
        }

        let mut witnesses = Vec::with_capacity(6);
        for edge in line_edges {
            let adj_face = self
                .faces
                .iter()
                .find(|other| {
                    other.id != f.id
                        && other
                            .all_loops()
                            .any(|lp| lp.edges.iter().any(|oe| oe.edge_id == edge.id))
                })
                .ok_or_else(|| {
                    CadError::topology(format!(
                        "missing adjacent face for tangency edge {:?}",
                        edge.id
                    ))
                })?;

            for &frac in &[0.0, 0.5, 1.0] {
                let t = edge.t_start + frac * (edge.t_end - edge.t_start);
                let pt = edge.evaluate(t)?;
                let n_fillet = f.surface.unit_normal_at(pt, f.same_sense)?;
                let n_adj = adj_face.surface.unit_normal_at(pt, adj_face.same_sense)?;
                let diff = dist3(n_fillet, n_adj);
                witnesses.push(TangencyWitness {
                    edge_id: edge.id,
                    sample_point: pt,
                    fillet_normal: n_fillet,
                    adjacent_normal: n_adj,
                    normal_diff: diff,
                });
            }
        }
        Ok(witnesses)
    }

    pub fn permute_enumeration_for_test(&mut self, seed: u64) {
        let mut state = if seed == 0 { 0x9e37_79b9_7f4a_7c15 } else { seed };
        let mut next_u64 = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let n_faces = self.faces.len();
        for i in (1..n_faces).rev() {
            let j = (next_u64() as usize) % (i + 1);
            self.faces.swap(i, j);
        }
        let n_edges = self.edges.len();
        for i in (1..n_edges).rev() {
            let j = (next_u64() as usize) % (i + 1);
            self.edges.swap(i, j);
        }
    }

    pub fn validate(&self, config: &BrepConfig) -> Result<(), CadError> {
        if self.faces.is_empty() {
            return Err(CadError::topology("solid has zero faces"));
        }
        if self.faces.len() > config.max_faces {
            return Err(CadError::resource_limit(format!(
                "face count {} exceeds max_faces={}",
                self.faces.len(),
                config.max_faces
            )));
        }
        if self.edges.len() > config.max_edges {
            return Err(CadError::resource_limit(format!(
                "edge count {} exceeds max_edges={}",
                self.edges.len(),
                config.max_edges
            )));
        }
        if self.vertices.len() > config.max_vertices {
            return Err(CadError::resource_limit(format!(
                "vertex count {} exceeds max_vertices={}",
                self.vertices.len(),
                config.max_vertices
            )));
        }

        let mut vmap = BTreeMap::new();
        for v in &self.vertices {
            let _ = check_vec3_bounded(v.point, config.coord_abs_max_mm, "vertex.point")?;
            if vmap.insert(v.id, v).is_some() {
                return Err(CadError::topology(format!("duplicate vertex {:?}", v.id)));
            }
        }

        let mut emap = BTreeMap::new();
        for e in &self.edges {
            if emap.insert(e.id, e).is_some() {
                return Err(CadError::topology(format!("duplicate edge {:?}", e.id)));
            }
            let vs = vmap.get(&e.start).ok_or_else(|| {
                CadError::topology(format!("edge {:?} missing start vertex {:?}", e.id, e.start))
            })?;
            let ve = vmap.get(&e.end).ok_or_else(|| {
                CadError::topology(format!("edge {:?} missing end vertex {:?}", e.id, e.end))
            })?;
            e.curve.validate(config)?;
            let ts = check_finite_f64(e.t_start, "edge.t_start")?;
            let te = check_finite_f64(e.t_end, "edge.t_end")?;
            if ts >= te {
                return Err(CadError::topology(format!(
                    "edge {:?} invalid parameter range [{ts}, {te}]",
                    e.id
                )));
            }
            let ps = e.evaluate(ts)?;
            let pe = e.evaluate(te)?;
            if dist3(ps, vs.point) > config.length_tol_mm {
                return Err(CadError::topology(format!(
                    "edge {:?} start mismatch: dist={} > tol={}",
                    e.id,
                    dist3(ps, vs.point),
                    config.length_tol_mm
                )));
            }
            if dist3(pe, ve.point) > config.length_tol_mm {
                return Err(CadError::topology(format!(
                    "edge {:?} end mismatch: dist={} > tol={}",
                    e.id,
                    dist3(pe, ve.point),
                    config.length_tol_mm
                )));
            }
            let len = e.arc_length_approx()?;
            if len < config.length_min_mm {
                return Err(CadError::topology(format!(
                    "edge {:?} length {len} < length_min_mm {}",
                    e.id, config.length_min_mm
                )));
            }
            if let CurveGeom::Circle { .. } = &e.curve
                && (e.start == e.end)
                && ((te - ts) - 2.0 * PI).abs() > 1e-7
            {
                return Err(CadError::topology(format!(
                    "closed circle edge {:?} must span 2*PI, got {}",
                    e.id,
                    te - ts
                )));
            }
        }

        let mut fmap = BTreeSet::new();
        let mut edge_use_fwd: BTreeMap<EdgeId, usize> = BTreeMap::new();
        let mut edge_use_rev: BTreeMap<EdgeId, usize> = BTreeMap::new();

        for f in &self.faces {
            if !fmap.insert(f.id) {
                return Err(CadError::topology(format!("duplicate face {:?}", f.id)));
            }
            f.surface.validate(config)?;

            for lp in f.all_loops() {
                if lp.edges.is_empty() {
                    return Err(CadError::topology(format!(
                        "face {:?} contains empty edge loop",
                        f.id
                    )));
                }
                let n_lp = lp.edges.len();
                for idx in 0..n_lp {
                    let cur = lp.edges[idx];
                    let nxt = lp.edges[(idx + 1) % n_lp];
                    let ce = emap.get(&cur.edge_id).ok_or_else(|| {
                        CadError::topology(format!(
                            "face {:?} references missing edge {:?}",
                            f.id, cur.edge_id
                        ))
                    })?;
                    let ne = emap.get(&nxt.edge_id).ok_or_else(|| {
                        CadError::topology(format!(
                            "face {:?} references missing edge {:?}",
                            f.id, nxt.edge_id
                        ))
                    })?;
                    let cur_end = if cur.forward { ce.end } else { ce.start };
                    let nxt_start = if nxt.forward { ne.start } else { ne.end };
                    if cur_end != nxt_start {
                        return Err(CadError::topology(format!(
                            "face {:?} loop discontinuity between {:?} and {:?}",
                            f.id, cur.edge_id, nxt.edge_id
                        )));
                    }

                    if cur.forward {
                        *edge_use_fwd.entry(cur.edge_id).or_insert(0) += 1;
                    } else {
                        *edge_use_rev.entry(cur.edge_id).or_insert(0) += 1;
                    }

                    // Sample points along the edge to confirm incidence on the face's surface
                    for &frac in &[0.0, 0.25, 0.5, 0.75, 1.0] {
                        let t = ce.t_start + frac * (ce.t_end - ce.t_start);
                        let pt = ce.evaluate(t)?;
                        let dist = f.surface.signed_distance_abs(pt)?;
                        if dist > config.length_tol_mm {
                            return Err(CadError::topology(format!(
                                "edge {:?} point not on face {:?} surface: dist={dist} > {}",
                                ce.id, f.id, config.length_tol_mm
                            )));
                        }
                    }
                }
            }

            if let SurfaceGeom::Nurbs(surf) = &f.surface {
                validate_nurbs_face_boundary(f, surf, &emap, config.length_tol_mm)?;
            }
        }

        for e in &self.edges {
            let fwd = edge_use_fwd.get(&e.id).copied().unwrap_or(0);
            let rev = edge_use_rev.get(&e.id).copied().unwrap_or(0);
            if fwd != 1 || rev != 1 {
                return Err(CadError::topology(format!(
                    "non-manifold or open edge {:?}: forward_uses={fwd}, reverse_uses={rev}",
                    e.id
                )));
            }
        }

        let mut total_area = 0.0;
        let mut total_vol_sum = 0.0;
        let min_face_area = config.length_min_mm * config.length_min_mm;
        for face in &self.faces {
            let contrib = face_divergence_integral(face, &emap)?;
            if !contrib.area.is_finite() || contrib.area <= min_face_area {
                return Err(CadError::topology(format!(
                    "face {:?} has non-positive or degenerate signed area {}",
                    face.id, contrib.area
                )));
            }
            if !contrib.vol_3x.is_finite() {
                return Err(CadError::topology(format!(
                    "face {:?} has non-finite volume contribution",
                    face.id
                )));
            }
            total_area += contrib.area;
            total_vol_sum += contrib.vol_3x;
        }
        let volume_mm3 = total_vol_sum / 3.0;
        if !volume_mm3.is_finite() || volume_mm3 <= 0.0 {
            return Err(CadError::topology(format!(
                "solid has non-positive or non-finite volume {volume_mm3}"
            )));
        }
        if !total_area.is_finite() || total_area <= 0.0 {
            return Err(CadError::topology(format!(
                "solid has non-positive or non-finite area {total_area}"
            )));
        }

        Ok(())
    }

    pub fn bounds(&self) -> Result<BoundingBox, CadError> {
        if self.vertices.is_empty() {
            return Err(CadError::topology("cannot compute bounds of empty solid"));
        }
        let mut min = [f64::INFINITY; 3];
        let mut max = [f64::NEG_INFINITY; 3];
        let mut include_pt = |p: Vec3| -> Result<(), CadError> {
            let p = check_vec3_finite(p, "bounds.point")?;
            for k in 0..3 {
                if p[k] < min[k] {
                    min[k] = p[k];
                }
                if p[k] > max[k] {
                    max[k] = p[k];
                }
            }
            Ok(())
        };

        for v in &self.vertices {
            include_pt(v.point)?;
        }

        // Exact analytical extrema for Circle edges
        for e in &self.edges {
            if let CurveGeom::Circle {
                center,
                axis,
                ref_dir,
                radius,
            } = &e.curve
            {
                let y_axis = cross3(*axis, *ref_dir);
                for k in 0..3 {
                    let a = ref_dir[k];
                    let b = y_axis[k];
                    if a * a + b * b > 1e-24 {
                        let theta0 = b.atan2(a);
                        for cand in [
                            theta0,
                            theta0 + PI,
                            theta0 + 2.0 * PI,
                            theta0 - PI,
                            theta0 - 2.0 * PI,
                        ] {
                            // Shift by multiples of 2*PI to test inside [t_start, t_end]
                            for shift in -2..=2 {
                                let t = cand + (shift as f64) * 2.0 * PI;
                                if t >= e.t_start - 1e-12 && t <= e.t_end + 1e-12 {
                                    let clamped = t.clamp(e.t_start, e.t_end);
                                    let pt = add3(
                                        *center,
                                        scale3(
                                            add3(
                                                scale3(*ref_dir, clamped.cos()),
                                                scale3(y_axis, clamped.sin()),
                                            ),
                                            *radius,
                                        ),
                                    );
                                    include_pt(pt)?;
                                }
                            }
                        }
                    }
                }
            } else if let CurveGeom::Nurbs(c) = &e.curve {
                for i in 0..=32 {
                    let frac = (i as f64) / 32.0;
                    let t = e.t_start + frac * (e.t_end - e.t_start);
                    include_pt(c.evaluate(t)?)?;
                }
            }
        }

        // Dense 33x33 grid + boundaries for NurbsSurface faces
        for f in &self.faces {
            if let SurfaceGeom::Nurbs(surf) = &f.surface {
                let ((u_min, u_max), (v_min, v_max)) = surf.domain();
                for iu in 0..=32 {
                    let u = u_min + ((iu as f64) / 32.0) * (u_max - u_min);
                    for iv in 0..=32 {
                        let v = v_min + ((iv as f64) / 32.0) * (v_max - v_min);
                        include_pt(surf.evaluate(u, v)?)?;
                    }
                }
            }
        }

        Ok(BoundingBox { min, max })
    }

    pub fn mass_properties(&self) -> Result<MassProperties, CadError> {
        let emap = self.edge_map();
        let mut total_area = 0.0;
        let mut total_vol_sum = 0.0;
        let mut moment_sum = [0.0; 3];

        for face in &self.faces {
            let contrib = face_divergence_integral(face, &emap)?;
            total_area += contrib.area;
            total_vol_sum += contrib.vol_3x;
            for k in 0..3 {
                moment_sum[k] += contrib.moment_2x[k];
            }
        }

        let volume_mm3 = total_vol_sum / 3.0;
        // Scale-invariant volume significance threshold against A^(3/2) avoids returning a zero
        // centroid for valid micro-scale solids (e.g. 1e-6 mm cubes) while still guarding 0/0.
        let vol_sig = (total_area.max(0.0).powf(1.5) * 1e-12).max(1e-300);
        let centroid_mm = if volume_mm3.abs() > vol_sig {
            [
                moment_sum[0] / (2.0 * volume_mm3),
                moment_sum[1] / (2.0 * volume_mm3),
                moment_sum[2] / (2.0 * volume_mm3),
            ]
        } else {
            [0.0, 0.0, 0.0]
        };

        Ok(MassProperties {
            volume_mm3,
            surface_area_mm2: total_area,
            centroid_mm,
        })
    }

    /// Builds an axis-aligned box `[0, a] x [0, b] x [0, l]`.
    pub fn box_mm(a: f64, b: f64, l: f64, config: &BrepConfig) -> Result<Self, CadError> {
        let a = config.validate_length(a, "box.a")?;
        let b = config.validate_length(b, "box.b")?;
        let l = config.validate_length(l, "box.l")?;
        let _ = config.validate_coord(a, "box.a")?;
        let _ = config.validate_coord(b, "box.b")?;
        let _ = config.validate_coord(l, "box.l")?;

        Self::extrude_profile_on_plane(
            SketchPlaneFrame::xy(),
            &[[0.0, 0.0], [a, 0.0], [a, b], [0.0, b]],
            l,
            1,
            0,
            config,
        )
    }

    /// Extrudes a simple CCW 2D profile on `plane` by `height_mm` along `direction_sign * plane.normal`.
    pub fn extrude_profile_on_plane(
        plane: SketchPlaneFrame,
        profile_ccw: &[[f64; 2]],
        height_mm: f64,
        direction_sign: i8,
        feature_id: u64,
        config: &BrepConfig,
    ) -> Result<Self, CadError> {
        if direction_sign != 1 && direction_sign != -1 {
            return Err(CadError::invalid_input(
                "extrude.direction_sign",
                format!("direction_sign must be +1 or -1, got {direction_sign}"),
            ));
        }
        let h = config.validate_length(height_mm, "extrude.height_mm")?;
        validate_simple_ccw_polygon(profile_ccw, config)?;

        let n = profile_ccw.len();
        let extrude_vec = scale3(plane.normal, (direction_sign as f64) * h);
        let mut vertices = Vec::with_capacity(2 * n);
        for (i, &p2) in profile_ccw.iter().enumerate() {
            let p_bot = plane.point_3d(p2);
            let _ = check_vec3_bounded(p_bot, config.coord_abs_max_mm, "extrude.bot_vertex")?;
            vertices.push(Vertex {
                id: VertexId((i + 1) as u64),
                point: p_bot,
            });
        }
        for (i, &p2) in profile_ccw.iter().enumerate() {
            let p_top = add3(plane.point_3d(p2), extrude_vec);
            let _ = check_vec3_bounded(p_top, config.coord_abs_max_mm, "extrude.top_vertex")?;
            vertices.push(Vertex {
                id: VertexId((n + i + 1) as u64),
                point: p_top,
            });
        }

        // Edges:
        // 1..=n: bottom loop bot[i] -> bot[(i+1)%n]
        // n+1..=2n: top loop top[i] -> top[(i+1)%n]
        // 2n+1..=3n: vertical edges bot[i] -> top[i]
        let mut edges = Vec::with_capacity(3 * n);
        for i in 0..n {
            let j = (i + 1) % n;
            let p0 = vertices[i].point;
            let p1 = vertices[j].point;
            let len = dist3(p0, p1);
            let dir = normalize3(sub3(p1, p0), "extrude.bot_edge")?;
            edges.push(Edge {
                id: EdgeId((i + 1) as u64),
                start: VertexId((i + 1) as u64),
                end: VertexId((j + 1) as u64),
                curve: CurveGeom::Line { origin: p0, dir },
                t_start: 0.0,
                t_end: len,
                tag: Some(SemanticTag {
                    feature_id,
                    role: TopoRole::CapStart,
                    local_id: i as u32,
                }),
            });
        }
        for i in 0..n {
            let j = (i + 1) % n;
            let p0 = vertices[n + i].point;
            let p1 = vertices[n + j].point;
            let len = dist3(p0, p1);
            let dir = normalize3(sub3(p1, p0), "extrude.top_edge")?;
            edges.push(Edge {
                id: EdgeId((n + i + 1) as u64),
                start: VertexId((n + i + 1) as u64),
                end: VertexId((n + j + 1) as u64),
                curve: CurveGeom::Line { origin: p0, dir },
                t_start: 0.0,
                t_end: len,
                tag: Some(SemanticTag {
                    feature_id,
                    role: TopoRole::CapEnd,
                    local_id: i as u32,
                }),
            });
        }
        for i in 0..n {
            let p0 = vertices[i].point;
            let p1 = vertices[n + i].point;
            let len = dist3(p0, p1);
            let dir = normalize3(sub3(p1, p0), "extrude.vert_edge")?;
            edges.push(Edge {
                id: EdgeId((2 * n + i + 1) as u64),
                start: VertexId((i + 1) as u64),
                end: VertexId((n + i + 1) as u64),
                curve: CurveGeom::Line { origin: p0, dir },
                t_start: 0.0,
                t_end: len,
                tag: Some(SemanticTag {
                    feature_id,
                    role: TopoRole::SideWall(i as u32),
                    local_id: i as u32,
                }),
            });
        }

        let mut faces = Vec::with_capacity(n + 2);
        let bot_ccw_loop = EdgeLoop {
            edges: (0..n)
                .map(|i| OrientedEdge {
                    edge_id: EdgeId((i + 1) as u64),
                    forward: true,
                })
                .collect(),
        };
        let bot_cw_loop = EdgeLoop {
            edges: (0..n)
                .rev()
                .map(|i| OrientedEdge {
                    edge_id: EdgeId((i + 1) as u64),
                    forward: false,
                })
                .collect(),
        };
        let top_ccw_loop = EdgeLoop {
            edges: (0..n)
                .map(|i| OrientedEdge {
                    edge_id: EdgeId((n + i + 1) as u64),
                    forward: true,
                })
                .collect(),
        };
        let top_cw_loop = EdgeLoop {
            edges: (0..n)
                .rev()
                .map(|i| OrientedEdge {
                    edge_id: EdgeId((n + i + 1) as u64),
                    forward: false,
                })
                .collect(),
        };

        let (cap_start_normal, cap_start_loop, cap_end_normal, cap_end_loop) = if direction_sign == 1
        {
            (
                scale3(plane.normal, -1.0),
                bot_cw_loop,
                plane.normal,
                top_ccw_loop,
            )
        } else {
            (
                plane.normal,
                bot_ccw_loop,
                scale3(plane.normal, -1.0),
                top_cw_loop,
            )
        };

        faces.push(Face {
            id: FaceId(1),
            surface: SurfaceGeom::Plane {
                origin: vertices[0].point,
                normal: cap_start_normal,
                ref_dir: plane.x_axis,
            },
            same_sense: true,
            outer_loop: cap_start_loop,
            inner_loops: Vec::new(),
            tag: Some(SemanticTag {
                feature_id,
                role: TopoRole::CapStart,
                local_id: 0,
            }),
        });
        faces.push(Face {
            id: FaceId(2),
            surface: SurfaceGeom::Plane {
                origin: vertices[n].point,
                normal: cap_end_normal,
                ref_dir: plane.x_axis,
            },
            same_sense: true,
            outer_loop: cap_end_loop,
            inner_loops: Vec::new(),
            tag: Some(SemanticTag {
                feature_id,
                role: TopoRole::CapEnd,
                local_id: 0,
            }),
        });

        for i in 0..n {
            let j = (i + 1) % n;
            let p0 = vertices[i].point;
            let p1 = vertices[j].point;
            let seg_dir = normalize3(sub3(p1, p0), "extrude.side_seg")?;
            let side_normal = normalize3(cross3(seg_dir, plane.normal), "extrude.side_normal")?;
            let loop_edges = if direction_sign == 1 {
                vec![
                    OrientedEdge {
                        edge_id: EdgeId((i + 1) as u64),
                        forward: true,
                    },
                    OrientedEdge {
                        edge_id: EdgeId((2 * n + j + 1) as u64),
                        forward: true,
                    },
                    OrientedEdge {
                        edge_id: EdgeId((n + i + 1) as u64),
                        forward: false,
                    },
                    OrientedEdge {
                        edge_id: EdgeId((2 * n + i + 1) as u64),
                        forward: false,
                    },
                ]
            } else {
                vec![
                    OrientedEdge {
                        edge_id: EdgeId((2 * n + i + 1) as u64),
                        forward: true,
                    },
                    OrientedEdge {
                        edge_id: EdgeId((n + i + 1) as u64),
                        forward: true,
                    },
                    OrientedEdge {
                        edge_id: EdgeId((2 * n + j + 1) as u64),
                        forward: false,
                    },
                    OrientedEdge {
                        edge_id: EdgeId((i + 1) as u64),
                        forward: false,
                    },
                ]
            };

            faces.push(Face {
                id: FaceId((3 + i) as u64),
                surface: SurfaceGeom::Plane {
                    origin: p0,
                    normal: side_normal,
                    ref_dir: seg_dir,
                },
                same_sense: true,
                outer_loop: EdgeLoop { edges: loop_edges },
                inner_loops: Vec::new(),
                tag: Some(SemanticTag {
                    feature_id,
                    role: TopoRole::SideWall(i as u32),
                    local_id: i as u32,
                }),
            });
        }

        Self::from_parts(allocate_solid_id(), 1, vertices, edges, faces, config)
    }

    /// Revolves a simple CCW 2D profile `(r, z)` around the axis defined by
    /// `(axis_origin_2d, axis_dir_2d)` in 2D, mapping into 3D around `+Z` (`[0, 0, 1]`).
    pub fn revolve_profile_rz(
        profile_rz_ccw: &[[f64; 2]],
        axis_origin_2d: [f64; 2],
        axis_dir_2d: [f64; 2],
        angle_deg: f64,
        feature_id: u64,
        config: &BrepConfig,
    ) -> Result<Self, CadError> {
        let angle_deg = check_finite_f64(angle_deg, "revolve.angle_deg")?;
        if !(1.0..=360.0).contains(&angle_deg) {
            return Err(CadError::out_of_band(
                "revolve.angle_deg",
                format!("angle_deg={angle_deg} outside [1.0, 360.0]"),
            ));
        }
        validate_simple_ccw_polygon(profile_rz_ccw, config)?;

        let ax_o = [
            check_finite_f64(axis_origin_2d[0], "revolve.axis_origin[0]")?,
            check_finite_f64(axis_origin_2d[1], "revolve.axis_origin[1]")?,
        ];
        let ax_d_raw = [
            check_finite_f64(axis_dir_2d[0], "revolve.axis_dir[0]")?,
            check_finite_f64(axis_dir_2d[1], "revolve.axis_dir[1]")?,
        ];
        let ax_len = (ax_d_raw[0] * ax_d_raw[0] + ax_d_raw[1] * ax_d_raw[1]).sqrt();
        if ax_len <= 1e-12 {
            return Err(CadError::invalid_input(
                "revolve.axis_dir",
                "zero-length revolution axis direction",
            ));
        }
        let d = [ax_d_raw[0] / ax_len, ax_d_raw[1] / ax_len];
        // Right-handed 2D perpendicular: r_axis = (-d_y, d_x) or (d_y, -d_x).
        // Let's determine consistent side sign so all points have r >= 0.
        let n_perp = [d[1], -d[0]];
        let mut sign_choice: f64 = 0.0;
        let mut rz_pts: Vec<[f64; 2]> = Vec::with_capacity(profile_rz_ccw.len());
        for &p in profile_rz_ccw {
            let rel = [p[0] - ax_o[0], p[1] - ax_o[1]];
            let z_ax = rel[0] * d[0] + rel[1] * d[1];
            let r_signed = rel[0] * n_perp[0] + rel[1] * n_perp[1];
            if r_signed.abs() > 1e-12 {
                if sign_choice == 0.0 {
                    sign_choice = r_signed.signum();
                } else if r_signed.signum() != sign_choice {
                    return Err(CadError::invalid_input(
                        "revolve.profile",
                        "revolve profile crosses the revolution axis",
                    ));
                }
            }
            rz_pts.push([r_signed, z_ax]);
        }
        if sign_choice == 0.0 {
            return Err(CadError::invalid_input(
                "revolve.profile",
                "all profile vertices lie on the revolution axis",
            ));
        }
        // Normalize so r >= 0 and check orientation in (r, z) plane.
        for p in &mut rz_pts {
            p[0] *= sign_choice;
            if p[0] < 1e-12 {
                p[0] = 0.0;
            } else if p[0] < config.radius_min_mm {
                return Err(CadError::out_of_band(
                    "revolve.radius",
                    format!("radius {} < radius_min_mm {}", p[0], config.radius_min_mm),
                ));
            }
        }
        let area_rz = signed_area_2d(&rz_pts);
        if area_rz < 0.0 {
            rz_pts.reverse();
        }

        if (angle_deg - 360.0).abs() <= 1e-9 {
            build_revolve_360(&rz_pts, feature_id, config)
        } else {
            build_revolve_partial(&rz_pts, angle_deg, feature_id, config)
        }
    }

    /// Attaches a planar extruded boss onto `target_face` of `parent`.
    pub fn attach_extrude_boss(
        parent: &Solid,
        target_face: FaceHandle,
        boss_profile_ccw: &[[f64; 2]],
        height_mm: f64,
        feature_id: u64,
        config: &BrepConfig,
    ) -> Result<Self, CadError> {
        let face = parent.face(target_face)?;
        let plane = SketchPlaneFrame::from_plane_face(face)?;
        let h = config.validate_length(height_mm, "boss.height_mm")?;
        validate_simple_ccw_polygon(boss_profile_ccw, config)?;

        // Check strict interior containment inside `face`'s outer loop and outside inner loops
        let parent_vmap = parent.vertex_map();
        let parent_emap = parent.edge_map();
        let outer_2d = discretize_face_loop_2d(&face.outer_loop, &plane, &parent_emap, &parent_vmap)?;
        let mut inner_2ds = Vec::with_capacity(face.inner_loops.len());
        for ilp in &face.inner_loops {
            inner_2ds.push(discretize_face_loop_2d(ilp, &plane, &parent_emap, &parent_vmap)?);
        }

        for &bp in boss_profile_ccw {
            if !point_in_polygon_2d(bp, &outer_2d) {
                return Err(CadError::invalid_input(
                    "boss.containment",
                    "boss footprint vertex is outside target face outer boundary",
                ));
            }
            let dist_out =
                min_dist_to_loop_edges_exact_2d(bp, &face.outer_loop, &plane, &parent_emap, &parent_vmap)?;
            if dist_out < config.length_min_mm {
                return Err(CadError::invalid_input(
                    "boss.containment",
                    format!(
                        "boss footprint clearance {dist_out} < length_min_mm {}",
                        config.length_min_mm
                    ),
                ));
            }
            for (ilp, inner_poly) in face.inner_loops.iter().zip(inner_2ds.iter()) {
                if point_in_polygon_2d(bp, inner_poly) {
                    return Err(CadError::invalid_input(
                        "boss.containment",
                        "boss footprint overlaps existing inner hole",
                    ));
                }
                let dist_in =
                    min_dist_to_loop_edges_exact_2d(bp, ilp, &plane, &parent_emap, &parent_vmap)?;
                if dist_in < config.length_min_mm {
                    return Err(CadError::invalid_input(
                        "boss.containment",
                        "boss footprint clearance to inner hole insufficient",
                    ));
                }
            }
        }
        // Check boss segments against outer & inner boundary segments and circular holes
        let nb = boss_profile_ccw.len();
        for (ilp, inner_poly) in face.inner_loops.iter().zip(inner_2ds.iter()) {
            if let Some((c, _)) = loop_pure_circle_2d(ilp, &plane, &parent_emap)? {
                if point_in_polygon_2d(c, boss_profile_ccw) {
                    return Err(CadError::invalid_input(
                        "boss.containment",
                        "boss footprint encloses existing circular inner hole",
                    ));
                }
            } else if let Some(&pt_in) = inner_poly.first()
                && point_in_polygon_2d(pt_in, boss_profile_ccw)
            {
                return Err(CadError::invalid_input(
                    "boss.containment",
                    "boss footprint encloses existing inner hole",
                ));
            }
        }
        for i in 0..nb {
            let a = boss_profile_ccw[i];
            let b = boss_profile_ccw[(i + 1) % nb];
            if segment_intersects_polygon(a, b, &outer_2d) {
                return Err(CadError::invalid_input(
                    "boss.containment",
                    "boss footprint edge crosses target face outer boundary",
                ));
            }
            for (ilp, inner_poly) in face.inner_loops.iter().zip(inner_2ds.iter()) {
                if let Some((c, r)) = loop_pure_circle_2d(ilp, &plane, &parent_emap)? {
                    let seg_d = point_to_segment_dist_2d(c, a, b);
                    if seg_d < r + config.length_min_mm {
                        return Err(CadError::invalid_input(
                            "boss.containment",
                            "boss footprint edge crosses or grazes circular inner hole",
                        ));
                    }
                } else if segment_intersects_polygon(a, b, inner_poly) {
                    return Err(CadError::invalid_input(
                        "boss.containment",
                        "boss footprint edge crosses existing inner hole",
                    ));
                }
            }
        }

        let mut vertices = parent.vertices.clone();
        let mut edges = parent.edges.clone();
        let mut faces = parent.faces.clone();

        let mut next_vid = vertices.iter().map(|v| v.id.0).max().unwrap_or(0) + 1;
        let mut next_eid = edges.iter().map(|e| e.id.0).max().unwrap_or(0) + 1;
        let mut next_fid = faces.iter().map(|f| f.id.0).max().unwrap_or(0) + 1;

        let extrude_vec = scale3(plane.normal, h);
        let mut bot_vids = Vec::with_capacity(nb);
        let mut top_vids = Vec::with_capacity(nb);
        let mut bot_pts = Vec::with_capacity(nb);
        let mut top_pts = Vec::with_capacity(nb);

        for &p2 in boss_profile_ccw {
            let p_bot = plane.point_3d(p2);
            let _ = check_vec3_bounded(p_bot, config.coord_abs_max_mm, "boss.bot_vertex")?;
            let vid = VertexId(next_vid);
            next_vid += 1;
            vertices.push(Vertex { id: vid, point: p_bot });
            bot_vids.push(vid);
            bot_pts.push(p_bot);
        }
        for &bp in &bot_pts {
            let p_top = add3(bp, extrude_vec);
            let _ = check_vec3_bounded(p_top, config.coord_abs_max_mm, "boss.top_vertex")?;
            let vid = VertexId(next_vid);
            next_vid += 1;
            vertices.push(Vertex { id: vid, point: p_top });
            top_vids.push(vid);
            top_pts.push(p_top);
        }

        let mut bot_eids = Vec::with_capacity(nb);
        let mut top_eids = Vec::with_capacity(nb);
        let mut vert_eids = Vec::with_capacity(nb);

        for i in 0..nb {
            let j = (i + 1) % nb;
            let len = dist3(bot_pts[i], bot_pts[j]);
            let dir = normalize3(sub3(bot_pts[j], bot_pts[i]), "boss.bot_edge")?;
            let eid = EdgeId(next_eid);
            next_eid += 1;
            edges.push(Edge {
                id: eid,
                start: bot_vids[i],
                end: bot_vids[j],
                curve: CurveGeom::Line {
                    origin: bot_pts[i],
                    dir,
                },
                t_start: 0.0,
                t_end: len,
                tag: Some(SemanticTag {
                    feature_id,
                    role: TopoRole::BossWall(i as u32),
                    local_id: i as u32,
                }),
            });
            bot_eids.push(eid);
        }
        for i in 0..nb {
            let j = (i + 1) % nb;
            let len = dist3(top_pts[i], top_pts[j]);
            let dir = normalize3(sub3(top_pts[j], top_pts[i]), "boss.top_edge")?;
            let eid = EdgeId(next_eid);
            next_eid += 1;
            edges.push(Edge {
                id: eid,
                start: top_vids[i],
                end: top_vids[j],
                curve: CurveGeom::Line {
                    origin: top_pts[i],
                    dir,
                },
                t_start: 0.0,
                t_end: len,
                tag: Some(SemanticTag {
                    feature_id,
                    role: TopoRole::BossTop,
                    local_id: i as u32,
                }),
            });
            top_eids.push(eid);
        }
        for i in 0..nb {
            let len = dist3(bot_pts[i], top_pts[i]);
            let dir = normalize3(sub3(top_pts[i], bot_pts[i]), "boss.vert_edge")?;
            let eid = EdgeId(next_eid);
            next_eid += 1;
            edges.push(Edge {
                id: eid,
                start: bot_vids[i],
                end: top_vids[i],
                curve: CurveGeom::Line {
                    origin: bot_pts[i],
                    dir,
                },
                t_start: 0.0,
                t_end: len,
                tag: Some(SemanticTag {
                    feature_id,
                    role: TopoRole::BossWall(i as u32),
                    local_id: (nb + i) as u32,
                }),
            });
            vert_eids.push(eid);
        }

        // Insert inner hole loop (CW in target_face's frame = reversed bot edges)
        let hole_loop = EdgeLoop {
            edges: (0..nb)
                .rev()
                .map(|i| OrientedEdge {
                    edge_id: bot_eids[i],
                    forward: false,
                })
                .collect(),
        };
        let target_mut = faces
            .iter_mut()
            .find(|f| f.id == target_face.face_id)
            .ok_or_else(|| CadError::selection("target face disappeared"))?;
        target_mut.inner_loops.push(hole_loop);

        // Add boss top face
        let boss_top_id = FaceId(next_fid);
        next_fid += 1;
        faces.push(Face {
            id: boss_top_id,
            surface: SurfaceGeom::Plane {
                origin: top_pts[0],
                normal: plane.normal,
                ref_dir: plane.x_axis,
            },
            same_sense: true,
            outer_loop: EdgeLoop {
                edges: (0..nb)
                    .map(|i| OrientedEdge {
                        edge_id: top_eids[i],
                        forward: true,
                    })
                    .collect(),
            },
            inner_loops: Vec::new(),
            tag: Some(SemanticTag {
                feature_id,
                role: TopoRole::BossTop,
                local_id: 0,
            }),
        });

        // Add boss wall faces
        for i in 0..nb {
            let j = (i + 1) % nb;
            let seg_dir = normalize3(sub3(bot_pts[j], bot_pts[i]), "boss.wall_dir")?;
            let wall_n = normalize3(cross3(seg_dir, plane.normal), "boss.wall_normal")?;
            let fid = FaceId(next_fid);
            next_fid += 1;
            faces.push(Face {
                id: fid,
                surface: SurfaceGeom::Plane {
                    origin: bot_pts[i],
                    normal: wall_n,
                    ref_dir: seg_dir,
                },
                same_sense: true,
                outer_loop: EdgeLoop {
                    edges: vec![
                        OrientedEdge {
                            edge_id: bot_eids[i],
                            forward: true,
                        },
                        OrientedEdge {
                            edge_id: vert_eids[j],
                            forward: true,
                        },
                        OrientedEdge {
                            edge_id: top_eids[i],
                            forward: false,
                        },
                        OrientedEdge {
                            edge_id: vert_eids[i],
                            forward: false,
                        },
                    ],
                },
                inner_loops: Vec::new(),
                tag: Some(SemanticTag {
                    feature_id,
                    role: TopoRole::BossWall(i as u32),
                    local_id: i as u32,
                }),
            });
        }

        Self::from_parts(
            allocate_solid_id(),
            parent.generation + 1,
            vertices,
            edges,
            faces,
            config,
        )
    }

    /// Closed manifold quarter-cylinder sector solid (`0 <= x, 0 <= y, x^2+y^2 <= R^2, 0 <= z <= H`)
    /// with 1 rational NURBS cylindrical face and 4 planar faces.
    pub fn make_nurbs_sector_solid(
        radius: f64,
        height: f64,
        config: &BrepConfig,
    ) -> Result<Self, CadError> {
        let patch = NurbsSurface::quarter_cylinder_patch(radius, height, config)?;
        let w1 = std::f64::consts::FRAC_1_SQRT_2;

        let bot_arc = NurbsCurve::new(
            2,
            vec![0.0, 0.0, 0.0, 1.0, 1.0, 1.0],
            vec![[radius, 0.0, 0.0], [radius, radius, 0.0], [0.0, radius, 0.0]],
            vec![1.0, w1, 1.0],
            config,
        )?;
        let top_arc = NurbsCurve::new(
            2,
            vec![0.0, 0.0, 0.0, 1.0, 1.0, 1.0],
            vec![
                [radius, 0.0, height],
                [radius, radius, height],
                [0.0, radius, height],
            ],
            vec![1.0, w1, 1.0],
            config,
        )?;

        let vertices = vec![
            Vertex {
                id: VertexId(1),
                point: [0.0, 0.0, 0.0],
            },
            Vertex {
                id: VertexId(2),
                point: [radius, 0.0, 0.0],
            },
            Vertex {
                id: VertexId(3),
                point: [0.0, radius, 0.0],
            },
            Vertex {
                id: VertexId(4),
                point: [0.0, 0.0, height],
            },
            Vertex {
                id: VertexId(5),
                point: [radius, 0.0, height],
            },
            Vertex {
                id: VertexId(6),
                point: [0.0, radius, height],
            },
        ];

        let edges = vec![
            // 1: O_bot -> X_bot
            Edge {
                id: EdgeId(1),
                start: VertexId(1),
                end: VertexId(2),
                curve: CurveGeom::Line {
                    origin: [0.0, 0.0, 0.0],
                    dir: [1.0, 0.0, 0.0],
                },
                t_start: 0.0,
                t_end: radius,
                tag: None,
            },
            // 2: X_bot -> Y_bot (NURBS arc)
            Edge {
                id: EdgeId(2),
                start: VertexId(2),
                end: VertexId(3),
                curve: CurveGeom::Nurbs(bot_arc),
                t_start: 0.0,
                t_end: 1.0,
                tag: None,
            },
            // 3: Y_bot -> O_bot
            Edge {
                id: EdgeId(3),
                start: VertexId(3),
                end: VertexId(1),
                curve: CurveGeom::Line {
                    origin: [0.0, radius, 0.0],
                    dir: [0.0, -1.0, 0.0],
                },
                t_start: 0.0,
                t_end: radius,
                tag: None,
            },
            // 4: O_top -> X_top
            Edge {
                id: EdgeId(4),
                start: VertexId(4),
                end: VertexId(5),
                curve: CurveGeom::Line {
                    origin: [0.0, 0.0, height],
                    dir: [1.0, 0.0, 0.0],
                },
                t_start: 0.0,
                t_end: radius,
                tag: None,
            },
            // 5: X_top -> Y_top (NURBS arc)
            Edge {
                id: EdgeId(5),
                start: VertexId(5),
                end: VertexId(6),
                curve: CurveGeom::Nurbs(top_arc),
                t_start: 0.0,
                t_end: 1.0,
                tag: None,
            },
            // 6: Y_top -> O_top
            Edge {
                id: EdgeId(6),
                start: VertexId(6),
                end: VertexId(4),
                curve: CurveGeom::Line {
                    origin: [0.0, radius, height],
                    dir: [0.0, -1.0, 0.0],
                },
                t_start: 0.0,
                t_end: radius,
                tag: None,
            },
            // 7: O_bot -> O_top
            Edge {
                id: EdgeId(7),
                start: VertexId(1),
                end: VertexId(4),
                curve: CurveGeom::Line {
                    origin: [0.0, 0.0, 0.0],
                    dir: [0.0, 0.0, 1.0],
                },
                t_start: 0.0,
                t_end: height,
                tag: None,
            },
            // 8: X_bot -> X_top
            Edge {
                id: EdgeId(8),
                start: VertexId(2),
                end: VertexId(5),
                curve: CurveGeom::Line {
                    origin: [radius, 0.0, 0.0],
                    dir: [0.0, 0.0, 1.0],
                },
                t_start: 0.0,
                t_end: height,
                tag: None,
            },
            // 9: Y_bot -> Y_top
            Edge {
                id: EdgeId(9),
                start: VertexId(3),
                end: VertexId(6),
                curve: CurveGeom::Line {
                    origin: [0.0, radius, 0.0],
                    dir: [0.0, 0.0, 1.0],
                },
                t_start: 0.0,
                t_end: height,
                tag: None,
            },
        ];

        let faces = vec![
            // Bottom z=0 (-Z)
            Face {
                id: FaceId(1),
                surface: SurfaceGeom::Plane {
                    origin: [0.0, 0.0, 0.0],
                    normal: [0.0, 0.0, -1.0],
                    ref_dir: [1.0, 0.0, 0.0],
                },
                same_sense: true,
                outer_loop: EdgeLoop {
                    edges: vec![
                        OrientedEdge {
                            edge_id: EdgeId(3),
                            forward: false,
                        },
                        OrientedEdge {
                            edge_id: EdgeId(2),
                            forward: false,
                        },
                        OrientedEdge {
                            edge_id: EdgeId(1),
                            forward: false,
                        },
                    ],
                },
                inner_loops: Vec::new(),
                tag: None,
            },
            // Top z=H (+Z)
            Face {
                id: FaceId(2),
                surface: SurfaceGeom::Plane {
                    origin: [0.0, 0.0, height],
                    normal: [0.0, 0.0, 1.0],
                    ref_dir: [1.0, 0.0, 0.0],
                },
                same_sense: true,
                outer_loop: EdgeLoop {
                    edges: vec![
                        OrientedEdge {
                            edge_id: EdgeId(4),
                            forward: true,
                        },
                        OrientedEdge {
                            edge_id: EdgeId(5),
                            forward: true,
                        },
                        OrientedEdge {
                            edge_id: EdgeId(6),
                            forward: true,
                        },
                    ],
                },
                inner_loops: Vec::new(),
                tag: None,
            },
            // Side y=0 (-Y)
            Face {
                id: FaceId(3),
                surface: SurfaceGeom::Plane {
                    origin: [0.0, 0.0, 0.0],
                    normal: [0.0, -1.0, 0.0],
                    ref_dir: [1.0, 0.0, 0.0],
                },
                same_sense: true,
                outer_loop: EdgeLoop {
                    edges: vec![
                        OrientedEdge {
                            edge_id: EdgeId(1),
                            forward: true,
                        },
                        OrientedEdge {
                            edge_id: EdgeId(8),
                            forward: true,
                        },
                        OrientedEdge {
                            edge_id: EdgeId(4),
                            forward: false,
                        },
                        OrientedEdge {
                            edge_id: EdgeId(7),
                            forward: false,
                        },
                    ],
                },
                inner_loops: Vec::new(),
                tag: None,
            },
            // Side x=0 (-X)
            Face {
                id: FaceId(4),
                surface: SurfaceGeom::Plane {
                    origin: [0.0, 0.0, 0.0],
                    normal: [-1.0, 0.0, 0.0],
                    ref_dir: [0.0, 1.0, 0.0],
                },
                same_sense: true,
                outer_loop: EdgeLoop {
                    edges: vec![
                        OrientedEdge {
                            edge_id: EdgeId(3),
                            forward: true,
                        },
                        OrientedEdge {
                            edge_id: EdgeId(7),
                            forward: true,
                        },
                        OrientedEdge {
                            edge_id: EdgeId(6),
                            forward: false,
                        },
                        OrientedEdge {
                            edge_id: EdgeId(9),
                            forward: false,
                        },
                    ],
                },
                inner_loops: Vec::new(),
                tag: None,
            },
            // NURBS curved face
            Face {
                id: FaceId(5),
                surface: SurfaceGeom::Nurbs(patch),
                same_sense: true,
                outer_loop: EdgeLoop {
                    edges: vec![
                        OrientedEdge {
                            edge_id: EdgeId(2),
                            forward: true,
                        },
                        OrientedEdge {
                            edge_id: EdgeId(9),
                            forward: true,
                        },
                        OrientedEdge {
                            edge_id: EdgeId(5),
                            forward: false,
                        },
                        OrientedEdge {
                            edge_id: EdgeId(8),
                            forward: false,
                        },
                    ],
                },
                inner_loops: Vec::new(),
                tag: None,
            },
        ];

        Self::from_parts(allocate_solid_id(), 1, vertices, edges, faces, config)
    }
}

// =========================================================================
// Exact Divergence / Green / Gauss-Legendre Mass Properties
// =========================================================================

struct FaceDivergenceContrib {
    area: f64,
    vol_3x: f64,
    moment_2x: Vec3,
}

fn face_divergence_integral(
    face: &Face,
    emap: &BTreeMap<EdgeId, &Edge>,
) -> Result<FaceDivergenceContrib, CadError> {
    match &face.surface {
        SurfaceGeom::Plane {
            origin,
            normal,
            ref_dir,
        } => {
            let n_out = if face.same_sense {
                *normal
            } else {
                scale3(*normal, -1.0)
            };
            let u_ax = *ref_dir;
            let v_ax = normalize3(cross3(n_out, u_ax), "plane.v_ax")?;

            let mut area = 0.0;
            let mut i_u = 0.0;
            let mut i_v = 0.0;
            let mut i_uu = 0.0;
            let mut i_uv = 0.0;
            let mut i_vv = 0.0;

            for lp in face.all_loops() {
                for oe in &lp.edges {
                    let edge = emap.get(&oe.edge_id).ok_or_else(|| {
                        CadError::topology(format!("missing edge {:?}", oe.edge_id))
                    })?;
                    let spans = edge_quadrature_spans(edge);
                    let sign = if oe.forward { 1.0 } else { -1.0 };
                    for (ta, tb) in spans {
                        let mid = 0.5 * (ta + tb);
                        let half = 0.5 * (tb - ta);
                        for i in 0..16 {
                            let t = mid + half * GL16_NODES[i];
                            let w = half * GL16_WEIGHTS[i] * sign;
                            let p = edge.evaluate(t)?;
                            let dp = edge.curve.derivative(t)?;
                            let rel = sub3(p, *origin);
                            let u = dot3(rel, u_ax);
                            let v = dot3(rel, v_ax);
                            let du = dot3(dp, u_ax);
                            let dv = dot3(dp, v_ax);

                            area += w * 0.5 * (u * dv - v * du);
                            i_u += w * 0.5 * (u * u * dv);
                            i_v += w * (-0.5 * v * v * du);
                            i_uu += w * (1.0 / 3.0) * (u * u * u * dv);
                            i_vv += w * (-1.0 / 3.0) * (v * v * v * du);
                            i_uv += w * 0.5 * (u * u * v * dv);
                        }
                    }
                }
            }

            let vol_3x = dot3(*origin, n_out) * area;
            let mut moment_2x = [0.0; 3];
            for k in 0..3 {
                let o = origin[k];
                let uk = u_ax[k];
                let vk = v_ax[k];
                let int_xk2 = o * o * area
                    + 2.0 * o * uk * i_u
                    + 2.0 * o * vk * i_v
                    + uk * uk * i_uu
                    + 2.0 * uk * vk * i_uv
                    + vk * vk * i_vv;
                moment_2x[k] = n_out[k] * int_xk2;
            }

            Ok(FaceDivergenceContrib {
                area,
                vol_3x,
                moment_2x,
            })
        }
        SurfaceGeom::Cylinder {
            origin,
            axis,
            ref_dir,
            radius,
        } => {
            let e1 = *ref_dir;
            let e2 = normalize3(cross3(*axis, e1), "cyl.e2")?;
            let a = *axis;
            let r = *radius;
            let s = if face.same_sense { 1.0 } else { -1.0 };

            let mut area = 0.0;
            let mut vol_3x = 0.0;
            let mut moment_2x = [0.0; 3];

            for lp in face.all_loops() {
                for oe in &lp.edges {
                    let edge = emap.get(&oe.edge_id).ok_or_else(|| {
                        CadError::topology(format!("missing edge {:?}", oe.edge_id))
                    })?;
                    let spans = edge_quadrature_spans(edge);
                    let dir_sign = if oe.forward { 1.0 } else { -1.0 };
                    for (ta, tb) in spans {
                        let mid = 0.5 * (ta + tb);
                        let half = 0.5 * (tb - ta);
                        for i in 0..16 {
                            let t = mid + half * GL16_NODES[i];
                            let w = half * GL16_WEIGHTS[i] * dir_sign;
                            let p = edge.evaluate(t)?;
                            let dp = edge.curve.derivative(t)?;
                            let rel = sub3(p, *origin);
                            let u1 = dot3(rel, e1);
                            let u2 = dot3(rel, e2);
                            let z = dot3(rel, a);
                            let cos_t = u1 / r;
                            let sin_t = u2 / r;
                            let theta_perp = add3(scale3(e1, -sin_t), scale3(e2, cos_t));
                            let dtheta = dot3(dp, theta_perp) / r;
                            let weight = -s * r * w * dtheta;

                            // Surface area: int_0^z 1 d\zeta = z
                            area += weight * z;

                            // Radial base point on cylinder at z=0: b = o + r*(cos*e1 + sin*e2)
                            let n_out = scale3(add3(scale3(e1, cos_t), scale3(e2, sin_t)), s);
                            let b = add3(*origin, scale3(add3(scale3(e1, cos_t), scale3(e2, sin_t)), r));
                            // x(z) . n_out = b . n_out + z * (a . n_out); note a . n_out == 0
                            let b_dot_n = dot3(b, n_out);
                            vol_3x += weight * b_dot_n * z;

                            // int_0^z (b_k + \zeta a_k)^2 d\zeta = b_k^2 z + b_k a_k z^2 + a_k^2 z^3 / 3
                            for k in 0..3 {
                                let bk = b[k];
                                let ak = a[k];
                                let gz = bk * bk * z + bk * ak * z * z + (1.0 / 3.0) * ak * ak * z * z * z;
                                moment_2x[k] += weight * n_out[k] * gz;
                            }
                        }
                    }
                }
            }

            Ok(FaceDivergenceContrib {
                area,
                vol_3x,
                moment_2x,
            })
        }
        SurfaceGeom::Nurbs(surf) => {
            let ((u_min, u_max), (v_min, v_max)) = surf.domain();
            let u_spans = unique_knot_spans(&surf.knots_u, u_min, u_max);
            let v_spans = unique_knot_spans(&surf.knots_v, v_min, v_max);
            let s = if face.same_sense { 1.0 } else { -1.0 };

            let mut area = 0.0;
            let mut vol_3x = 0.0;
            let mut moment_2x = [0.0; 3];

            for &(ua, ub) in &u_spans {
                let umid = 0.5 * (ua + ub);
                let uhalf = 0.5 * (ub - ua);
                let mut u_nodes = [0.0; 16];
                let mut u_weights = [0.0; 16];
                for iu in 0..16 {
                    u_nodes[iu] = umid + uhalf * GL16_NODES[iu];
                    u_weights[iu] = uhalf * GL16_WEIGHTS[iu];
                }
                for &(va, vb) in &v_spans {
                    let vmid = 0.5 * (va + vb);
                    let vhalf = 0.5 * (vb - va);
                    let mut v_nodes = [0.0; 16];
                    let mut v_weights = [0.0; 16];
                    for iv in 0..16 {
                        v_nodes[iv] = vmid + vhalf * GL16_NODES[iv];
                        v_weights[iv] = vhalf * GL16_WEIGHTS[iv];
                    }
                    let (sa, sv, sm) =
                        surf.integrate_gl16_span(&u_nodes, &u_weights, &v_nodes, &v_weights, s)?;
                    area += sa;
                    vol_3x += sv;
                    for k in 0..3 {
                        moment_2x[k] += sm[k];
                    }
                }
            }

            Ok(FaceDivergenceContrib {
                area,
                vol_3x,
                moment_2x,
            })
        }
    }
}

fn edge_quadrature_spans(edge: &Edge) -> Vec<(f64, f64)> {
    match &edge.curve {
        CurveGeom::Line { .. } => vec![(edge.t_start, edge.t_end)],
        CurveGeom::Circle { .. } => {
            let dt = edge.t_end - edge.t_start;
            let n = ((dt.abs() / (0.5 * PI)).ceil() as usize).max(1);
            let step = dt / (n as f64);
            (0..n)
                .map(|i| {
                    let a = edge.t_start + (i as f64) * step;
                    let b = if i + 1 == n {
                        edge.t_end
                    } else {
                        edge.t_start + ((i + 1) as f64) * step
                    };
                    (a, b)
                })
                .collect()
        }
        CurveGeom::Nurbs(c) => unique_knot_spans(&c.knots, edge.t_start, edge.t_end),
    }
}

// =========================================================================
// NURBS Surface Helpers & Boundary Validation
// =========================================================================

fn project_point_to_nurbs(surf: &NurbsSurface, target: Vec3) -> Result<(f64, f64), CadError> {
    let ((u_min, u_max), (v_min, v_max)) = surf.domain();
    let mut best_u = u_min;
    let mut best_v = v_min;
    let mut best_d2 = f64::INFINITY;

    let steps = 16usize;
    for iu in 0..=steps {
        let u = u_min + ((iu as f64) / (steps as f64)) * (u_max - u_min);
        for iv in 0..=steps {
            let v = v_min + ((iv as f64) / (steps as f64)) * (v_max - v_min);
            let p = surf.evaluate(u, v)?;
            let d = dist3(p, target);
            let d2 = d * d;
            if d2 < best_d2 {
                best_d2 = d2;
                best_u = u;
                best_v = v;
            }
        }
    }

    // Damped Gauss-Newton refinement
    let mut u = best_u;
    let mut v = best_v;
    for _ in 0..16 {
        let sample = match surf.derivatives(u, v) {
            Ok(s) => s,
            Err(_) => break,
        };
        let r = sub3(sample.point, target);
        if norm3(r) < 1e-13 {
            break;
        }
        let j11 = dot3(sample.du, sample.du);
        let j12 = dot3(sample.du, sample.dv);
        let j22 = dot3(sample.dv, sample.dv);
        let det = j11 * j22 - j12 * j12;
        if det.abs() <= 1e-24 {
            break;
        }
        let b1 = -dot3(sample.du, r);
        let b2 = -dot3(sample.dv, r);
        let du = (b1 * j22 - b2 * j12) / det;
        let dv = (j11 * b2 - j12 * b1) / det;
        let next_u = (u + du).clamp(u_min, u_max);
        let next_v = (v + dv).clamp(v_min, v_max);
        let next_p = surf.evaluate(next_u, next_v)?;
        let d_next = dist3(next_p, target);
        if d_next * d_next <= best_d2 {
            best_d2 = d_next * d_next;
            u = next_u;
            v = next_v;
        } else {
            break;
        }
    }

    Ok((u, v))
}

fn validate_nurbs_face_boundary(
    face: &Face,
    surf: &NurbsSurface,
    emap: &BTreeMap<EdgeId, &Edge>,
    tol: f64,
) -> Result<(), CadError> {
    if !face.inner_loops.is_empty() {
        return Err(CadError::topology(format!(
            "NURBS face {:?} inner hole loops are unsupported",
            face.id
        )));
    }
    if face.outer_loop.edges.len() != 4 {
        return Err(CadError::topology(format!(
            "NURBS face {:?} must have 4 domain boundary edges, got {}",
            face.id,
            face.outer_loop.edges.len()
        )));
    }
    let ((u_min, u_max), (v_min, v_max)) = surf.domain();
    let u_mid = 0.5 * (u_min + u_max);
    let v_mid = 0.5 * (v_min + v_max);
    let expected_mids = [
        surf.evaluate(u_mid, v_min)?,
        surf.evaluate(u_max, v_mid)?,
        surf.evaluate(u_mid, v_max)?,
        surf.evaluate(u_min, v_mid)?,
    ];
    let mut matched = [false; 4];
    let mut side_order = Vec::with_capacity(4);
    for oe in &face.outer_loop.edges {
        let e = emap.get(&oe.edge_id).ok_or_else(|| {
            CadError::topology(format!("missing edge {:?}", oe.edge_id))
        })?;
        let mid_pt = e.evaluate(0.5 * (e.t_start + e.t_end))?;
        let mut found_side = None;
        for (side_idx, &em) in expected_mids.iter().enumerate() {
            if dist3(mid_pt, em) <= tol {
                found_side = Some(side_idx);
                break;
            }
        }
        let Some(side_idx) = found_side else {
            return Err(CadError::topology(format!(
                "NURBS face {:?} edge {:?} does not match surface domain boundary",
                face.id, oe.edge_id
            )));
        };
        if matched[side_idx] {
            return Err(CadError::topology(format!(
                "NURBS face {:?} has duplicate boundary side {side_idx}",
                face.id
            )));
        }
        matched[side_idx] = true;
        side_order.push(side_idx);
    }
    if !matched.iter().all(|&m| m) {
        return Err(CadError::topology(format!(
            "NURBS face {:?} does not cover all 4 domain boundaries",
            face.id
        )));
    }
    let expected_step = if face.same_sense { 1 } else { 3 };
    for i in 0..4 {
        let prev = side_order[i];
        let next = side_order[(i + 1) % 4];
        if (next + 4 - prev) % 4 != expected_step {
            return Err(CadError::topology(format!(
                "NURBS face {:?} boundary loop orientation does not match same_sense={}",
                face.id, face.same_sense
            )));
        }
    }
    Ok(())
}

// =========================================================================
// 2D Geometry & Revolve Helpers
// =========================================================================

pub(crate) fn signed_area_2d(pts: &[[f64; 2]]) -> f64 {
    let n = pts.len();
    let mut sum = 0.0;
    for i in 0..n {
        let a = pts[i];
        let b = pts[(i + 1) % n];
        sum += a[0] * b[1] - b[0] * a[1];
    }
    0.5 * sum
}

fn validate_simple_ccw_polygon(pts: &[[f64; 2]], config: &BrepConfig) -> Result<(), CadError> {
    if pts.len() < 3 {
        return Err(CadError::invalid_input(
            "profile",
            format!("polygon requires >= 3 vertices, got {}", pts.len()),
        ));
    }
    for (i, &p) in pts.iter().enumerate() {
        let _ = config.validate_coord(p[0], &format!("profile[{i}][0]"))?;
        let _ = config.validate_coord(p[1], &format!("profile[{i}][1]"))?;
    }
    let n = pts.len();
    for i in 0..n {
        let a = pts[i];
        let b = pts[(i + 1) % n];
        let len = ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2)).sqrt();
        if len < config.length_min_mm {
            return Err(CadError::invalid_input(
                "profile",
                format!("profile segment {i} length {len} < length_min_mm"),
            ));
        }
    }
    for i in 0..n {
        let a1 = pts[i];
        let a2 = pts[(i + 1) % n];
        for j in (i + 2)..n {
            if i == 0 && j == n - 1 {
                continue;
            }
            let b1 = pts[j];
            let b2 = pts[(j + 1) % n];
            if segments_intersect_2d(a1, a2, b1, b2) {
                return Err(CadError::invalid_input(
                    "profile",
                    format!("self-intersecting polygon between edges {i} and {j}"),
                ));
            }
        }
    }
    let area = signed_area_2d(pts);
    let min_area = (config.length_min_mm * config.length_min_mm * 1e-3).clamp(1e-30, 1e-9);
    if area <= min_area {
        return Err(CadError::invalid_input(
            "profile",
            format!("polygon must be strictly counter-clockwise with positive area, got {area}"),
        ));
    }
    Ok(())
}

fn segments_intersect_2d(a1: [f64; 2], a2: [f64; 2], b1: [f64; 2], b2: [f64; 2]) -> bool {
    let orient = |p: [f64; 2], q: [f64; 2], r: [f64; 2]| -> f64 {
        (q[0] - p[0]) * (r[1] - p[1]) - (q[1] - p[1]) * (r[0] - p[0])
    };
    let edge_scale = ((a2[0] - a1[0]).hypot(a2[1] - a1[1]))
        .max((b2[0] - b1[0]).hypot(b2[1] - b1[1]));
    let coord_scale = a1[0]
        .abs()
        .max(a1[1].abs())
        .max(a2[0].abs())
        .max(a2[1].abs())
        .max(b1[0].abs())
        .max(b1[1].abs())
        .max(b2[0].abs())
        .max(b2[1].abs());
    let len_tol = (edge_scale * 1e-12)
        .max(coord_scale * 1e-14)
        .max(1e-30);
    let area_tol = (edge_scale * edge_scale * 1e-12)
        .max(edge_scale * coord_scale * 1e-14)
        .max(1e-60);

    let o1 = orient(a1, a2, b1);
    let o2 = orient(a1, a2, b2);
    let o3 = orient(b1, b2, a1);
    let o4 = orient(b1, b2, a2);

    if (o1 > area_tol && o2 < -area_tol || o1 < -area_tol && o2 > area_tol)
        && (o3 > area_tol && o4 < -area_tol || o3 < -area_tol && o4 > area_tol)
    {
        return true;
    }
    let on_seg = |p: [f64; 2], q: [f64; 2], r: [f64; 2]| -> bool {
        q[0] >= p[0].min(r[0]) - len_tol
            && q[0] <= p[0].max(r[0]) + len_tol
            && q[1] >= p[1].min(r[1]) - len_tol
            && q[1] <= p[1].max(r[1]) + len_tol
    };
    (o1.abs() <= area_tol && on_seg(a1, b1, a2))
        || (o2.abs() <= area_tol && on_seg(a1, b2, a2))
        || (o3.abs() <= area_tol && on_seg(b1, a1, b2))
        || (o4.abs() <= area_tol && on_seg(b1, a2, b2))
}

fn point_in_polygon_2d(pt: [f64; 2], poly: &[[f64; 2]]) -> bool {
    let mut inside = false;
    let n = poly.len();
    for i in 0..n {
        let a = poly[i];
        let b = poly[(i + 1) % n];
        if (a[1] > pt[1]) != (b[1] > pt[1]) {
            let x_int = (b[0] - a[0]) * (pt[1] - a[1]) / (b[1] - a[1]) + a[0];
            if pt[0] < x_int {
                inside = !inside;
            }
        }
    }
    inside
}

fn point_to_segment_dist_2d(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let vx = b[0] - a[0];
    let vy = b[1] - a[1];
    let wx = p[0] - a[0];
    let wy = p[1] - a[1];
    let c2 = vx * vx + vy * vy;
    let coord_eps = a[0].abs().max(a[1].abs()).max(b[0].abs()).max(b[1].abs()) * 1e-15;
    if c2 <= (coord_eps * coord_eps).max(1e-300) {
        return (wx * wx + wy * wy).sqrt();
    }
    let t = ((wx * vx + wy * vy) / c2).clamp(0.0, 1.0);
    let dx = p[0] - (a[0] + t * vx);
    let dy = p[1] - (a[1] + t * vy);
    (dx * dx + dy * dy).sqrt()
}

fn loop_pure_circle_2d(
    lp: &EdgeLoop,
    plane: &SketchPlaneFrame,
    emap: &BTreeMap<EdgeId, &Edge>,
) -> Result<Option<([f64; 2], f64)>, CadError> {
    if lp.edges.is_empty() {
        return Err(CadError::topology("empty edge loop in containment check"));
    }
    let mut all_same_circle: Option<([f64; 2], f64, f64)> = None;
    for oe in &lp.edges {
        let e = emap
            .get(&oe.edge_id)
            .ok_or_else(|| CadError::topology(format!("missing edge {:?}", oe.edge_id)))?;
        if let CurveGeom::Circle { center, radius, .. } = &e.curve {
            let c2 = plane.project_2d(*center);
            let span = (e.t_end - e.t_start).abs();
            match all_same_circle {
                None => all_same_circle = Some((c2, *radius, span)),
                Some((prev_c, prev_r, ref mut total_span)) => {
                    let tol = ((*radius).max(prev_r) * 1e-9).max(1e-18);
                    if (c2[0] - prev_c[0]).abs() < tol
                        && (c2[1] - prev_c[1]).abs() < tol
                        && (*radius - prev_r).abs() < tol
                    {
                        *total_span += span;
                    } else {
                        return Ok(None);
                    }
                }
            }
        } else {
            return Ok(None);
        }
    }
    if let Some((c, r, total_span)) = all_same_circle
        && (total_span - 2.0 * PI).abs() < 1e-6
    {
        return Ok(Some((c, r)));
    }
    Ok(None)
}

fn min_dist_to_loop_edges_exact_2d(
    pt: [f64; 2],
    lp: &EdgeLoop,
    plane: &SketchPlaneFrame,
    emap: &BTreeMap<EdgeId, &Edge>,
    vmap: &BTreeMap<VertexId, &Vertex>,
) -> Result<f64, CadError> {
    if let Some((c, r)) = loop_pure_circle_2d(lp, plane, emap)? {
        let d_center = ((pt[0] - c[0]).powi(2) + (pt[1] - c[1]).powi(2)).sqrt();
        return Ok((d_center - r).abs());
    }

    let mut min_d = f64::INFINITY;
    let p3 = plane.point_3d(pt);
    for oe in &lp.edges {
        let e = emap
            .get(&oe.edge_id)
            .ok_or_else(|| CadError::topology(format!("missing edge {:?}", oe.edge_id)))?;
        match &e.curve {
            CurveGeom::Line { .. } => {
                let p0 = plane.project_2d(
                    vmap.get(&e.start)
                        .ok_or_else(|| CadError::topology("missing start vertex"))?
                        .point,
                );
                let p1 = plane.project_2d(
                    vmap.get(&e.end)
                        .ok_or_else(|| CadError::topology("missing end vertex"))?
                        .point,
                );
                min_d = min_d.min(point_to_segment_dist_2d(pt, p0, p1));
            }
            CurveGeom::Circle {
                center,
                axis,
                ref_dir,
                radius,
            } => {
                let c2 = plane.project_2d(*center);
                let p_s = plane.project_2d(e.evaluate(e.t_start)?);
                let p_e = plane.project_2d(e.evaluate(e.t_end)?);
                min_d = min_d.min(((pt[0] - p_s[0]).powi(2) + (pt[1] - p_s[1]).powi(2)).sqrt());
                min_d = min_d.min(((pt[0] - p_e[0]).powi(2) + (pt[1] - p_e[1]).powi(2)).sqrt());

                let y_axis = cross3(*axis, *ref_dir);
                let rel3 = sub3(p3, *center);
                let xc = dot3(rel3, *ref_dir);
                let yc = dot3(rel3, y_axis);
                if xc * xc + yc * yc > 1e-24 {
                    let theta = yc.atan2(xc);
                    for shift in -2..=2 {
                        let cand = theta + (shift as f64) * 2.0 * PI;
                        if cand >= e.t_start && cand <= e.t_end {
                            let d_c = (((pt[0] - c2[0]).powi(2) + (pt[1] - c2[1]).powi(2)).sqrt()
                                - *radius)
                                .abs();
                            min_d = min_d.min(d_c);
                        }
                    }
                }
            }
            CurveGeom::Nurbs(_) => {
                let steps = 64usize;
                let mut prev = plane.project_2d(e.evaluate(e.t_start)?);
                for i in 1..=steps {
                    let frac = (i as f64) / (steps as f64);
                    let t = e.t_start + frac * (e.t_end - e.t_start);
                    let cur = plane.project_2d(e.evaluate(t)?);
                    min_d = min_d.min(point_to_segment_dist_2d(pt, prev, cur));
                    prev = cur;
                }
            }
        }
    }
    Ok(min_d)
}

fn segment_intersects_polygon(a: [f64; 2], b: [f64; 2], poly: &[[f64; 2]]) -> bool {
    let n = poly.len();
    for i in 0..n {
        if segments_intersect_2d(a, b, poly[i], poly[(i + 1) % n]) {
            return true;
        }
    }
    false
}

fn discretize_face_loop_2d(
    lp: &EdgeLoop,
    plane: &SketchPlaneFrame,
    emap: &BTreeMap<EdgeId, &Edge>,
    vmap: &BTreeMap<VertexId, &Vertex>,
) -> Result<Vec<[f64; 2]>, CadError> {
    let mut pts = Vec::new();
    for oe in &lp.edges {
        let e = emap.get(&oe.edge_id).ok_or_else(|| {
            CadError::topology(format!("missing edge {:?}", oe.edge_id))
        })?;
        match &e.curve {
            CurveGeom::Line { .. } => {
                let vid = if oe.forward { e.start } else { e.end };
                let v = vmap.get(&vid).ok_or_else(|| {
                    CadError::topology(format!("missing vertex {:?}", vid))
                })?;
                pts.push(plane.project_2d(v.point));
            }
            _ => {
                let steps = 32usize;
                for i in 0..steps {
                    let frac = (i as f64) / (steps as f64);
                    let t = if oe.forward {
                        e.t_start + frac * (e.t_end - e.t_start)
                    } else {
                        e.t_end - frac * (e.t_end - e.t_start)
                    };
                    pts.push(plane.project_2d(e.evaluate(t)?));
                }
            }
        }
    }
    Ok(pts)
}

fn build_revolve_360(
    rz_pts: &[[f64; 2]],
    feature_id: u64,
    config: &BrepConfig,
) -> Result<Solid, CadError> {
    let n = rz_pts.len();

    // Check segment types: we support axial (Cylinder), radial (Plane), or on-axis (skipped)
    let mut z_min = f64::INFINITY;
    let mut z_max = f64::NEG_INFINITY;
    for &p in rz_pts {
        if p[1] < z_min {
            z_min = p[1];
        }
        if p[1] > z_max {
            z_max = p[1];
        }
    }

    let mut vertices: Vec<Vertex> = Vec::new();
    let mut edges: Vec<Edge> = Vec::new();
    let mut faces: Vec<Face> = Vec::new();

    // Map each profile point with r > 0 to a pair of 3D vertices (at theta=0 and theta=PI)
    // and two semicircle edges (0->PI and PI->2*PI).
    #[derive(Clone, Copy)]
    struct RingData {
        v0: VertexId,
        vpi: VertexId,
        e_top_semi: EdgeId, // 0 -> PI
        e_bot_semi: EdgeId, // PI -> 2*PI
    }
    let mut rings: BTreeMap<usize, RingData> = BTreeMap::new();
    let mut next_vid = 1u64;
    let mut next_eid = 1u64;

    for (idx, &[r, z]) in rz_pts.iter().enumerate() {
        if r == 0.0 {
            continue;
        }
        let p0 = [r, 0.0, z];
        let ppi = [-r, 0.0, z];
        let _ = check_vec3_bounded(p0, config.coord_abs_max_mm, "revolve.vertex")?;
        let _ = check_vec3_bounded(ppi, config.coord_abs_max_mm, "revolve.vertex")?;

        let v0 = VertexId(next_vid);
        next_vid += 1;
        let vpi = VertexId(next_vid);
        next_vid += 1;
        vertices.push(Vertex { id: v0, point: p0 });
        vertices.push(Vertex { id: vpi, point: ppi });

        let e_top = EdgeId(next_eid);
        next_eid += 1;
        let e_bot = EdgeId(next_eid);
        next_eid += 1;

        let circle = CurveGeom::Circle {
            center: [0.0, 0.0, z],
            axis: [0.0, 0.0, 1.0],
            ref_dir: [1.0, 0.0, 0.0],
            radius: r,
        };
        edges.push(Edge {
            id: e_top,
            start: v0,
            end: vpi,
            curve: circle.clone(),
            t_start: 0.0,
            t_end: PI,
            tag: None,
        });
        edges.push(Edge {
            id: e_bot,
            start: vpi,
            end: v0,
            curve: circle,
            t_start: PI,
            t_end: 2.0 * PI,
            tag: None,
        });

        rings.insert(
            idx,
            RingData {
                v0,
                vpi,
                e_top_semi: e_top,
                e_bot_semi: e_bot,
            },
        );
    }

    let ccw_circle_loop = |ring: RingData| EdgeLoop {
        edges: vec![
            OrientedEdge {
                edge_id: ring.e_top_semi,
                forward: true,
            },
            OrientedEdge {
                edge_id: ring.e_bot_semi,
                forward: true,
            },
        ],
    };
    let cw_circle_loop = |ring: RingData| EdgeLoop {
        edges: vec![
            OrientedEdge {
                edge_id: ring.e_bot_semi,
                forward: false,
            },
            OrientedEdge {
                edge_id: ring.e_top_semi,
                forward: false,
            },
        ],
    };

    let mut next_fid = 1u64;
    let mut cyl_idx = 0u32;
    let mut step_idx = 0u32;

    // Identify which radial segments correspond to CapStart (bottom z_min) and CapEnd (top z_max)
    let mut cap_start_seg: Option<usize> = None;
    let mut cap_end_seg: Option<usize> = None;
    for i in 0..n {
        let j = (i + 1) % n;
        let [r0, z0] = rz_pts[i];
        let [r1, z1] = rz_pts[j];
        if (z0 - z1).abs() <= 1e-12 && (r0 - r1).abs() > 1e-12 {
            if (z0 - z_min).abs() <= 1e-12 && cap_start_seg.is_none() {
                cap_start_seg = Some(i);
            }
            if (z0 - z_max).abs() <= 1e-12 && cap_end_seg.is_none() {
                cap_end_seg = Some(i);
            }
        }
    }

    for i in 0..n {
        let j = (i + 1) % n;
        let [r0, z0] = rz_pts[i];
        let [r1, z1] = rz_pts[j];

        if r0 == 0.0 && r1 == 0.0 {
            continue;
        }

        if (r0 - r1).abs() <= 1e-12 {
            // Axial segment -> Cylinder (2 half-cylinders)
            let r = r0;
            let ring0 = rings[&i];
            let ring1 = rings[&j];
            let dz = z1 - z0;
            if dz.abs() < config.length_min_mm {
                return Err(CadError::invalid_input(
                    "revolve.segment",
                    "axial segment shorter than length_min_mm",
                ));
            }
            let same_sense = dz > 0.0; // CCW profile has +z on outer wall, -z on inner bore
            let dir_z = if dz > 0.0 {
                [0.0, 0.0, 1.0]
            } else {
                [0.0, 0.0, -1.0]
            };

            let e_seam0 = EdgeId(next_eid);
            next_eid += 1;
            let e_seampi = EdgeId(next_eid);
            next_eid += 1;

            edges.push(Edge {
                id: e_seam0,
                start: ring0.v0,
                end: ring1.v0,
                curve: CurveGeom::Line {
                    origin: [r, 0.0, z0],
                    dir: dir_z,
                },
                t_start: 0.0,
                t_end: dz.abs(),
                tag: Some(SemanticTag {
                    feature_id,
                    role: TopoRole::RevolveOuter(cyl_idx),
                    local_id: 0,
                }),
            });
            edges.push(Edge {
                id: e_seampi,
                start: ring0.vpi,
                end: ring1.vpi,
                curve: CurveGeom::Line {
                    origin: [-r, 0.0, z0],
                    dir: dir_z,
                },
                t_start: 0.0,
                t_end: dz.abs(),
                tag: Some(SemanticTag {
                    feature_id,
                    role: TopoRole::RevolveOuter(cyl_idx),
                    local_id: 1,
                }),
            });

            let surf = SurfaceGeom::Cylinder {
                origin: [0.0, 0.0, 0.0],
                axis: [0.0, 0.0, 1.0],
                ref_dir: [1.0, 0.0, 0.0],
                radius: r,
            };

            // Half 0: [0, PI]
            let fid0 = FaceId(next_fid);
            next_fid += 1;
            faces.push(Face {
                id: fid0,
                surface: surf.clone(),
                same_sense,
                outer_loop: EdgeLoop {
                    edges: vec![
                        OrientedEdge {
                            edge_id: ring0.e_top_semi,
                            forward: true,
                        },
                        OrientedEdge {
                            edge_id: e_seampi,
                            forward: true,
                        },
                        OrientedEdge {
                            edge_id: ring1.e_top_semi,
                            forward: false,
                        },
                        OrientedEdge {
                            edge_id: e_seam0,
                            forward: false,
                        },
                    ],
                },
                inner_loops: Vec::new(),
                tag: Some(SemanticTag {
                    feature_id,
                    role: TopoRole::RevolveOuter(cyl_idx),
                    local_id: 0,
                }),
            });

            // Half 1: [PI, 2*PI]
            let fid1 = FaceId(next_fid);
            next_fid += 1;
            faces.push(Face {
                id: fid1,
                surface: surf,
                same_sense,
                outer_loop: EdgeLoop {
                    edges: vec![
                        OrientedEdge {
                            edge_id: ring0.e_bot_semi,
                            forward: true,
                        },
                        OrientedEdge {
                            edge_id: e_seam0,
                            forward: true,
                        },
                        OrientedEdge {
                            edge_id: ring1.e_bot_semi,
                            forward: false,
                        },
                        OrientedEdge {
                            edge_id: e_seampi,
                            forward: false,
                        },
                    ],
                },
                inner_loops: Vec::new(),
                tag: Some(SemanticTag {
                    feature_id,
                    role: TopoRole::RevolveOuter(cyl_idx),
                    local_id: 1,
                }),
            });

            cyl_idx += 1;
        } else if (z0 - z1).abs() <= 1e-12 {
            // Radial segment -> planar disk or annular shoulder
            // In CCW (r, z): outward normal is +Z iff r1 < r0, and -Z iff r1 > r0.
            let dr = r1 - r0;
            if dr.abs() < config.length_min_mm {
                return Err(CadError::invalid_input(
                    "revolve.segment",
                    "radial segment shorter than length_min_mm",
                ));
            }
            let normal_z = if dr < 0.0 { 1.0 } else { -1.0 };
            let (outer_loop, inner_loops) = if normal_z > 0.0 {
                // +Z face: outer edge is r0 (CCW around +Z), inner hole (if r1 > 0) is r1 (CW around +Z)
                let ol = ccw_circle_loop(rings[&i]);
                let il = if r1 > 0.0 {
                    vec![cw_circle_loop(rings[&j])]
                } else {
                    Vec::new()
                };
                (ol, il)
            } else {
                // -Z face: outer edge is r1 (CW around +Z = CCW around -Z), inner hole (if r0 > 0) is r0 (CCW around +Z)
                let ol = cw_circle_loop(rings[&j]);
                let il = if r0 > 0.0 {
                    vec![ccw_circle_loop(rings[&i])]
                } else {
                    Vec::new()
                };
                (ol, il)
            };

            let role = if cap_start_seg == Some(i) {
                TopoRole::CapStart
            } else if cap_end_seg == Some(i) {
                TopoRole::CapEnd
            } else {
                let r = TopoRole::RevolveStep(step_idx);
                step_idx += 1;
                r
            };

            let fid = FaceId(next_fid);
            next_fid += 1;
            faces.push(Face {
                id: fid,
                surface: SurfaceGeom::Plane {
                    origin: [0.0, 0.0, z0],
                    normal: [0.0, 0.0, normal_z],
                    ref_dir: [1.0, 0.0, 0.0],
                },
                same_sense: true,
                outer_loop,
                inner_loops,
                tag: Some(SemanticTag {
                    feature_id,
                    role,
                    local_id: 0,
                }),
            });
        } else {
            return Err(CadError::invalid_input(
                "revolve.segment",
                "slanted conical segments in 360-degree revolve are unsupported; use axial/radial segments",
            ));
        }
    }

    Solid::from_parts(allocate_solid_id(), 1, vertices, edges, faces, config)
}

fn build_revolve_partial(
    rz_pts: &[[f64; 2]],
    angle_deg: f64,
    feature_id: u64,
    config: &BrepConfig,
) -> Result<Solid, CadError> {
    let angle_rad = angle_deg.to_radians();
    let n = rz_pts.len();
    let mut vertices = Vec::new();
    let mut edges = Vec::new();
    let mut faces = Vec::new();

    let mut next_vid = 1u64;
    let mut next_eid = 1u64;
    let mut next_fid = 1u64;

    // For each vertex i: if r == 0, single vertex on axis; else two vertices (theta=0 and theta=angle_rad)
    let mut v_start: Vec<VertexId> = Vec::with_capacity(n);
    let mut v_end: Vec<VertexId> = Vec::with_capacity(n);
    let mut arc_eid: Vec<Option<EdgeId>> = vec![None; n];

    for (i, &[r, z]) in rz_pts.iter().enumerate() {
        if r == 0.0 {
            let vid = VertexId(next_vid);
            next_vid += 1;
            let pt = [0.0, 0.0, z];
            let _ = check_vec3_bounded(pt, config.coord_abs_max_mm, "revolve.axis_vertex")?;
            vertices.push(Vertex { id: vid, point: pt });
            v_start.push(vid);
            v_end.push(vid);
        } else {
            let p0 = [r, 0.0, z];
            let p1 = [r * angle_rad.cos(), r * angle_rad.sin(), z];
            let _ = check_vec3_bounded(p0, config.coord_abs_max_mm, "revolve.vertex0")?;
            let _ = check_vec3_bounded(p1, config.coord_abs_max_mm, "revolve.vertex1")?;
            let v0 = VertexId(next_vid);
            next_vid += 1;
            let v1 = VertexId(next_vid);
            next_vid += 1;
            vertices.push(Vertex { id: v0, point: p0 });
            vertices.push(Vertex { id: v1, point: p1 });
            v_start.push(v0);
            v_end.push(v1);

            let ae = EdgeId(next_eid);
            next_eid += 1;
            edges.push(Edge {
                id: ae,
                start: v0,
                end: v1,
                curve: CurveGeom::Circle {
                    center: [0.0, 0.0, z],
                    axis: [0.0, 0.0, 1.0],
                    ref_dir: [1.0, 0.0, 0.0],
                    radius: r,
                },
                t_start: 0.0,
                t_end: angle_rad,
                tag: None,
            });
            arc_eid[i] = Some(ae);
        }
    }

    // Meridian edges at theta=0 and theta=angle_rad
    let mut mer0_eid: Vec<Option<EdgeId>> = vec![None; n];
    let mut mer1_eid: Vec<Option<EdgeId>> = vec![None; n];
    for i in 0..n {
        let j = (i + 1) % n;
        if v_start[i] != v_start[j] {
            let p0 = vertices.iter().find(|v| v.id == v_start[i]).unwrap().point;
            let p1 = vertices.iter().find(|v| v.id == v_start[j]).unwrap().point;
            let len = dist3(p0, p1);
            let dir = normalize3(sub3(p1, p0), "revolve.mer0")?;
            let eid = EdgeId(next_eid);
            next_eid += 1;
            edges.push(Edge {
                id: eid,
                start: v_start[i],
                end: v_start[j],
                curve: CurveGeom::Line { origin: p0, dir },
                t_start: 0.0,
                t_end: len,
                tag: None,
            });
            mer0_eid[i] = Some(eid);
        }
        if v_end[i] != v_end[j] {
            let p0 = vertices.iter().find(|v| v.id == v_end[i]).unwrap().point;
            let p1 = vertices.iter().find(|v| v.id == v_end[j]).unwrap().point;
            let len = dist3(p0, p1);
            let dir = normalize3(sub3(p1, p0), "revolve.mer1")?;
            let eid = EdgeId(next_eid);
            next_eid += 1;
            edges.push(Edge {
                id: eid,
                start: v_end[i],
                end: v_end[j],
                curve: CurveGeom::Line { origin: p0, dir },
                t_start: 0.0,
                t_end: len,
                tag: None,
            });
            mer1_eid[i] = Some(eid);
        }
    }

    // CapStart at theta=0 (normal = [0, -1, 0]) -> loop reversed wrt CCW (r, z)!
    let cap0_edges: Vec<OrientedEdge> = (0..n)
        .rev()
        .filter_map(|i| {
            mer0_eid[i].map(|eid| OrientedEdge {
                edge_id: eid,
                forward: false,
            })
        })
        .collect();
    faces.push(Face {
        id: FaceId(next_fid),
        surface: SurfaceGeom::Plane {
            origin: [0.0, 0.0, 0.0],
            normal: [0.0, -1.0, 0.0],
            ref_dir: [1.0, 0.0, 0.0],
        },
        same_sense: true,
        outer_loop: EdgeLoop { edges: cap0_edges },
        inner_loops: Vec::new(),
        tag: Some(SemanticTag {
            feature_id,
            role: TopoRole::CapStart,
            local_id: 0,
        }),
    });
    next_fid += 1;

    // CapEnd at theta=angle_rad (normal = [-sin(a), cos(a), 0]) -> loop forward wrt CCW (r, z)!
    let cap1_edges: Vec<OrientedEdge> = (0..n)
        .filter_map(|i| {
            mer1_eid[i].map(|eid| OrientedEdge {
                edge_id: eid,
                forward: true,
            })
        })
        .collect();
    faces.push(Face {
        id: FaceId(next_fid),
        surface: SurfaceGeom::Plane {
            origin: [0.0, 0.0, 0.0],
            normal: [-angle_rad.sin(), angle_rad.cos(), 0.0],
            ref_dir: [angle_rad.cos(), angle_rad.sin(), 0.0],
        },
        same_sense: true,
        outer_loop: EdgeLoop { edges: cap1_edges },
        inner_loops: Vec::new(),
        tag: Some(SemanticTag {
            feature_id,
            role: TopoRole::CapEnd,
            local_id: 0,
        }),
    });
    next_fid += 1;

    // Swept faces for each segment i -> j
    let mut cyl_idx = 0u32;
    let mut step_idx = 0u32;
    for i in 0..n {
        let j = (i + 1) % n;
        let [r0, z0] = rz_pts[i];
        let [r1, z1] = rz_pts[j];
        if r0 == 0.0 && r1 == 0.0 {
            continue;
        }
        let mut loop_edges = Vec::new();
        if let Some(ae) = arc_eid[i] {
            loop_edges.push(OrientedEdge {
                edge_id: ae,
                forward: true,
            });
        }
        if let Some(me) = mer1_eid[i] {
            loop_edges.push(OrientedEdge {
                edge_id: me,
                forward: false,
            });
        }
        if let Some(ae) = arc_eid[j] {
            loop_edges.push(OrientedEdge {
                edge_id: ae,
                forward: false,
            });
        }
        if let Some(me) = mer0_eid[i] {
            loop_edges.push(OrientedEdge {
                edge_id: me,
                forward: true,
            });
        }

        if (r0 - r1).abs() <= 1e-12 {
            let same_sense = z1 > z0;
            faces.push(Face {
                id: FaceId(next_fid),
                surface: SurfaceGeom::Cylinder {
                    origin: [0.0, 0.0, 0.0],
                    axis: [0.0, 0.0, 1.0],
                    ref_dir: [1.0, 0.0, 0.0],
                    radius: r0,
                },
                same_sense,
                outer_loop: EdgeLoop { edges: loop_edges },
                inner_loops: Vec::new(),
                tag: Some(SemanticTag {
                    feature_id,
                    role: TopoRole::RevolveOuter(cyl_idx),
                    local_id: 0,
                }),
            });
            cyl_idx += 1;
            next_fid += 1;
        } else if (z0 - z1).abs() <= 1e-12 {
            let normal_z = if r1 < r0 { 1.0 } else { -1.0 };
            faces.push(Face {
                id: FaceId(next_fid),
                surface: SurfaceGeom::Plane {
                    origin: [0.0, 0.0, z0],
                    normal: [0.0, 0.0, normal_z],
                    ref_dir: [1.0, 0.0, 0.0],
                },
                same_sense: true,
                outer_loop: EdgeLoop { edges: loop_edges },
                inner_loops: Vec::new(),
                tag: Some(SemanticTag {
                    feature_id,
                    role: TopoRole::RevolveStep(step_idx),
                    local_id: 0,
                }),
            });
            step_idx += 1;
            next_fid += 1;
        } else {
            return Err(CadError::invalid_input(
                "revolve.segment",
                "slanted conical segments in partial revolve are unsupported; use axial/radial segments",
            ));
        }
    }

    Solid::from_parts(allocate_solid_id(), 1, vertices, edges, faces, config)
}

pub(crate) fn plane_with_normal(origin: Vec3, normal: Vec3) -> Result<SurfaceGeom, CadError> {
    let n = normalize3(normal, "plane.normal")?;
    let ref_dir = default_ortho_ref(n);
    Ok(SurfaceGeom::Plane {
        origin,
        normal: n,
        ref_dir,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn test_config() -> BrepConfig {
        let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        BrepConfig::load_from_crate_dir(&crate_dir).unwrap()
    }

    #[test]
    fn box_and_nurbs_sector_exact_mass_properties_and_bounds() {
        let cfg = test_config();
        let b = Solid::box_mm(20.0, 30.0, 40.0, &cfg).unwrap();
        let mp = b.mass_properties().unwrap();
        assert!((mp.volume_mm3 - 24_000.0).abs() < 1e-10);
        assert!((mp.surface_area_mm2 - 5_200.0).abs() < 1e-10);
        assert!(dist3(mp.centroid_mm, [10.0, 15.0, 20.0]) < 1e-12);

        let sector = Solid::make_nurbs_sector_solid(10.0, 20.0, &cfg).unwrap();
        let smp = sector.mass_properties().unwrap();
        let exp_vol = 0.25 * PI * 100.0 * 20.0;
        let exp_area = 2.0 * (0.25 * PI * 100.0) + 2.0 * (10.0 * 20.0) + 0.5 * PI * 10.0 * 20.0;
        assert!((smp.volume_mm3 - exp_vol).abs() < 1e-9);
        assert!((smp.surface_area_mm2 - exp_area).abs() < 1e-9);
        let sb = sector.bounds().unwrap();
        assert!(dist3(sb.min, [0.0, 0.0, 0.0]) < 1e-12);
        assert!(dist3(sb.max, [10.0, 10.0, 20.0]) < 1e-12);
    }

    #[test]
    fn revolve_stepped_hub_and_attach_boss_validate_cleanly() {
        let cfg = test_config();
        // Stepped hub: R1=30, H1=10, R2=20, H2=12
        let profile = vec![
            [0.0, 0.0],
            [30.0, 0.0],
            [30.0, 10.0],
            [20.0, 10.0],
            [20.0, 22.0],
            [0.0, 22.0],
        ];
        let hub = Solid::revolve_profile_rz(&profile, [0.0, 0.0], [0.0, 1.0], 360.0, 2, &cfg)
            .unwrap();
        let hmp = hub.mass_properties().unwrap();
        let exp_v = PI * (900.0 * 10.0 + 400.0 * 12.0);
        let exp_a = 2.0 * PI * 900.0 + 2.0 * PI * 30.0 * 10.0 + 2.0 * PI * 20.0 * 12.0;
        assert!((hmp.volume_mm3 - exp_v).abs() < 1e-8);
        assert!((hmp.surface_area_mm2 - exp_a).abs() < 1e-8);

        let top_cap = hub
            .select_face(&FacePredicate::SemanticTagMatch {
                feature_id: 2,
                role: TopoRole::CapEnd,
                local_id: 0,
            })
            .unwrap();
        let boss_prof = vec![[-7.0, -6.0], [7.0, -6.0], [7.0, 6.0], [-7.0, 6.0]];
        let with_boss = Solid::attach_extrude_boss(&hub, top_cap, &boss_prof, 10.0, 4, &cfg)
            .unwrap();
        let bmp = with_boss.mass_properties().unwrap();
        assert!((bmp.volume_mm3 - (exp_v + 14.0 * 12.0 * 10.0)).abs() < 1e-8);

        // Overflowing boss must fail cleanly without mutating hub
        let bad_boss = vec![[-25.0, -6.0], [25.0, -6.0], [25.0, 6.0], [-25.0, 6.0]];
        assert!(Solid::attach_extrude_boss(&hub, top_cap, &bad_boss, 10.0, 5, &cfg).is_err());
    }

    #[test]
    fn single_face_same_sense_flip_is_rejected_for_plane_cylinder_and_nurbs() {
        let cfg = test_config();
        let box_s = Solid::box_mm(20.0, 30.0, 40.0, &cfg).unwrap();
        let mut faces_box = box_s.faces().to_vec();
        faces_box[0].same_sense = !faces_box[0].same_sense;
        assert!(matches!(
            Solid::from_parts(
                SolidId(501),
                1,
                box_s.vertices().to_vec(),
                box_s.edges().to_vec(),
                faces_box,
                &cfg,
            ),
            Err(CadError::TopologyError { .. })
        ));

        let cyl = Solid::revolve_profile_rz(
            &[[0.0, 0.0], [10.0, 0.0], [10.0, 20.0], [0.0, 20.0]],
            [0.0, 0.0],
            [0.0, 1.0],
            360.0,
            1,
            &cfg,
        )
        .unwrap();
        let mut faces_cyl = cyl.faces().to_vec();
        let cyl_f = faces_cyl
            .iter_mut()
            .find(|f| matches!(f.surface, SurfaceGeom::Cylinder { .. }))
            .unwrap();
        cyl_f.same_sense = !cyl_f.same_sense;
        assert!(matches!(
            Solid::from_parts(
                SolidId(502),
                1,
                cyl.vertices().to_vec(),
                cyl.edges().to_vec(),
                faces_cyl,
                &cfg,
            ),
            Err(CadError::TopologyError { .. })
        ));

        let sector = Solid::make_nurbs_sector_solid(10.0, 20.0, &cfg).unwrap();
        let mut faces_nurbs = sector.faces().to_vec();
        let nf = faces_nurbs
            .iter_mut()
            .find(|f| matches!(f.surface, SurfaceGeom::Nurbs(_)))
            .unwrap();
        nf.same_sense = !nf.same_sense;
        assert!(matches!(
            Solid::from_parts(
                SolidId(503),
                1,
                sector.vertices().to_vec(),
                sector.edges().to_vec(),
                faces_nurbs,
                &cfg,
            ),
            Err(CadError::TopologyError { .. })
        ));
    }

    #[test]
    fn attach_extrude_boss_on_annular_revolve_shoulder_and_reject_hole_crossing() {
        let cfg = test_config();
        // Annular tube: inner R_in=10, outer R_out=30, height H=10
        let tube = Solid::revolve_profile_rz(
            &[[10.0, 0.0], [30.0, 0.0], [30.0, 10.0], [10.0, 10.0]],
            [0.0, 0.0],
            [0.0, 1.0],
            360.0,
            1,
            &cfg,
        )
        .unwrap();
        let top_annulus = tube
            .select_face(&FacePredicate::SemanticTagMatch {
                feature_id: 1,
                role: TopoRole::CapEnd,
                local_id: 0,
            })
            .unwrap();

        // Valid boss on the annular ring at x in [14, 22], y in [-4, 4] (all points 14 <= r <= sqrt(22^2+16) < 30)
        let bossed = Solid::attach_extrude_boss(
            &tube,
            top_annulus,
            &[[14.0, -4.0], [22.0, -4.0], [22.0, 4.0], [14.0, 4.0]],
            5.0,
            2,
            &cfg,
        )
        .unwrap();
        let exp_vol = PI * (900.0 - 100.0) * 10.0 + 8.0 * 8.0 * 5.0;
        assert!((bossed.mass_properties().unwrap().volume_mm3 - exp_vol).abs() < 1e-8);

        // Invalid boss whose vertices are outside hole (r > 10) but segment crosses the hole!
        assert!(
            Solid::attach_extrude_boss(
                &tube,
                top_annulus,
                &[[-15.0, -5.0], [15.0, -5.0], [15.0, 5.0], [-15.0, 5.0]],
                5.0,
                3,
                &cfg,
            )
            .is_err()
        );
    }
}
