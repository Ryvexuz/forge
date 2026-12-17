use std::collections::BTreeSet;

use crate::error::AsmError;
use crate::math::{Se3, Vec3, check_finite_f64, check_vec3_finite, dot3, normalize3, scale3, sub3};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PartId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MateId(pub u64);

/// Exact 3D analytic curve or fallback polyline extracted from a B-rep edge in part-local coordinates (mm).
#[derive(Debug, Clone, PartialEq)]
pub enum BrepCurve3D {
    Line {
        start: Vec3,
        end: Vec3,
    },
    Circle {
        center: Vec3,
        axis: Vec3,
        radius: f64,
    },
    /// Circular arc parametrized as
    /// `center + radius * (cos(t) * ref_dir + sin(t) * (axis × ref_dir))`
    /// for `t ∈ [start_angle_rad, end_angle_rad]` with `end_angle_rad > start_angle_rad`.
    Arc {
        center: Vec3,
        axis: Vec3,
        ref_dir: Vec3,
        radius: f64,
        start_angle_rad: f64,
        end_angle_rad: f64,
    },
    Polyline {
        points: Vec<Vec3>,
    },
}

impl BrepCurve3D {
    pub fn validate(&self) -> Result<(), AsmError> {
        match self {
            Self::Line { start, end } => {
                check_vec3_finite(*start, "BrepCurve3D::Line start")?;
                check_vec3_finite(*end, "BrepCurve3D::Line end")?;
                Ok(())
            }
            Self::Circle {
                center,
                axis,
                radius,
            } => {
                check_vec3_finite(*center, "BrepCurve3D::Circle center")?;
                let _ = normalize3(*axis, "BrepCurve3D::Circle axis")?;
                let r = check_finite_f64(*radius, "BrepCurve3D::Circle radius")?;
                if r <= 0.0 {
                    return Err(AsmError::DegenerateGeometry {
                        detail: format!("BrepCurve3D::Circle radius ({r}) must be > 0"),
                    });
                }
                Ok(())
            }
            Self::Arc {
                center,
                axis,
                ref_dir,
                radius,
                start_angle_rad,
                end_angle_rad,
            } => {
                check_vec3_finite(*center, "BrepCurve3D::Arc center")?;
                let axis_u = normalize3(*axis, "BrepCurve3D::Arc axis")?;
                let ref_u = normalize3(*ref_dir, "BrepCurve3D::Arc ref_dir")?;
                if dot3(axis_u, ref_u).abs() > 1e-4 {
                    return Err(AsmError::InvalidInput {
                        context: "BrepCurve3D::Arc".to_string(),
                        detail: "arc ref_dir must be orthogonal to axis".to_string(),
                    });
                }
                let r = check_finite_f64(*radius, "BrepCurve3D::Arc radius")?;
                if r <= 0.0 {
                    return Err(AsmError::DegenerateGeometry {
                        detail: format!("BrepCurve3D::Arc radius ({r}) must be > 0"),
                    });
                }
                let t0 = check_finite_f64(*start_angle_rad, "BrepCurve3D::Arc start_angle_rad")?;
                let t1 = check_finite_f64(*end_angle_rad, "BrepCurve3D::Arc end_angle_rad")?;
                if t1 <= t0 {
                    return Err(AsmError::DegenerateGeometry {
                        detail: format!(
                            "BrepCurve3D::Arc end_angle_rad ({t1}) must be > start_angle_rad ({t0})"
                        ),
                    });
                }
                Ok(())
            }
            Self::Polyline { points } => {
                if points.len() < 2 {
                    return Err(AsmError::DegenerateGeometry {
                        detail: "BrepCurve3D::Polyline requires at least 2 points".to_string(),
                    });
                }
                for (i, &p) in points.iter().enumerate() {
                    check_vec3_finite(p, &format!("BrepCurve3D::Polyline points[{i}]"))?;
                }
                Ok(())
            }
        }
    }
}

/// Optional analytic curved surface descriptor for exact silhouette extraction.
#[derive(Debug, Clone, PartialEq)]
pub enum BrepAnalyticSurface {
    /// Cylindrical surface `P(u, v) = origin + v * axis + radius * (cos(u)*X + sin(u)*Y)`.
    Cylinder {
        face_id: Option<u32>,
        origin: Vec3,
        axis: Vec3,
        radius: f64,
        v_min: f64,
        v_max: f64,
        is_full_revolution: bool,
        is_internal: bool,
    },
    /// Toroidal surface (e.g. boss-to-flange fillet)
    /// `P(u, v) = center + (major_radius + minor_radius * cos(v)) * radial(u) + minor_radius * sin(v) * axis`.
    Torus {
        face_id: Option<u32>,
        center: Vec3,
        axis: Vec3,
        major_radius: f64,
        minor_radius: f64,
        v_min: f64,
        v_max: f64,
        is_full_revolution: bool,
        is_internal: bool,
    },
}

impl BrepAnalyticSurface {
    pub fn face_id(&self) -> Option<u32> {
        match self {
            Self::Cylinder { face_id, .. } | Self::Torus { face_id, .. } => *face_id,
        }
    }

    pub fn validate(&self) -> Result<(), AsmError> {
        match self {
            Self::Cylinder {
                origin,
                axis,
                radius,
                v_min,
                v_max,
                ..
            } => {
                check_vec3_finite(*origin, "BrepAnalyticSurface::Cylinder origin")?;
                let _ = normalize3(*axis, "BrepAnalyticSurface::Cylinder axis")?;
                let r = check_finite_f64(*radius, "BrepAnalyticSurface::Cylinder radius")?;
                let vmin = check_finite_f64(*v_min, "BrepAnalyticSurface::Cylinder v_min")?;
                let vmax = check_finite_f64(*v_max, "BrepAnalyticSurface::Cylinder v_max")?;
                if r <= 0.0 || vmax <= vmin {
                    return Err(AsmError::DegenerateGeometry {
                        detail: format!(
                            "Cylinder surface requires radius > 0 ({r}) and v_max ({vmax}) > v_min ({vmin})"
                        ),
                    });
                }
                Ok(())
            }
            Self::Torus {
                center,
                axis,
                major_radius,
                minor_radius,
                v_min,
                v_max,
                ..
            } => {
                check_vec3_finite(*center, "BrepAnalyticSurface::Torus center")?;
                let _ = normalize3(*axis, "BrepAnalyticSurface::Torus axis")?;
                let r_maj =
                    check_finite_f64(*major_radius, "BrepAnalyticSurface::Torus major_radius")?;
                let r_min =
                    check_finite_f64(*minor_radius, "BrepAnalyticSurface::Torus minor_radius")?;
                let vmin = check_finite_f64(*v_min, "BrepAnalyticSurface::Torus v_min")?;
                let vmax = check_finite_f64(*v_max, "BrepAnalyticSurface::Torus v_max")?;
                if r_maj <= 0.0 || r_min <= 0.0 || vmax <= vmin {
                    return Err(AsmError::DegenerateGeometry {
                        detail: format!(
                            "Torus surface requires positive radii ({r_maj}, {r_min}) and v_max ({vmax}) > v_min ({vmin})"
                        ),
                    });
                }
                Ok(())
            }
        }
    }
}

/// Triangulated general B-rep part geometry with optional exact analytic edges and surfaces.
#[derive(Debug, Clone, PartialEq)]
pub struct BrepMeshData {
    pub vertices: Vec<Vec3>,
    pub triangles: Vec<[u32; 3]>,
    /// Optional per-triangle B-rep face ID (empty or same length as `triangles`).
    pub face_ids: Vec<u32>,
    /// Optional exact 3D B-rep edges for `<1e-5 mm` projected `LINE`/`CIRCLE`/`ARC` output.
    pub analytic_edges: Vec<BrepCurve3D>,
    /// Optional exact curved surfaces (cylinders, tori) for exact silhouette projection.
    pub analytic_surfaces: Vec<BrepAnalyticSurface>,
}

impl BrepMeshData {
    pub fn from_mesh(vertices: Vec<Vec3>, triangles: Vec<[u32; 3]>) -> Result<Self, AsmError> {
        let data = Self {
            vertices,
            triangles,
            face_ids: Vec::new(),
            analytic_edges: Vec::new(),
            analytic_surfaces: Vec::new(),
        };
        data.validate()?;
        Ok(data)
    }

    pub fn validate(&self) -> Result<(), AsmError> {
        if self.vertices.len() < 3 {
            return Err(AsmError::DegenerateGeometry {
                detail: format!(
                    "BrepMesh requires at least 3 vertices, got {}",
                    self.vertices.len()
                ),
            });
        }
        if self.triangles.is_empty() {
            return Err(AsmError::DegenerateGeometry {
                detail: "BrepMesh requires at least 1 triangle".to_string(),
            });
        }
        if !self.face_ids.is_empty() && self.face_ids.len() != self.triangles.len() {
            return Err(AsmError::InvalidInput {
                context: "BrepMeshData::validate".to_string(),
                detail: format!(
                    "face_ids length ({}) must be 0 or match triangles length ({})",
                    self.face_ids.len(),
                    self.triangles.len()
                ),
            });
        }
        for (i, &v) in self.vertices.iter().enumerate() {
            check_vec3_finite(v, &format!("BrepMesh vertex[{i}]"))?;
        }
        let n_verts = self.vertices.len();
        for (ti, &[a, b, c]) in self.triangles.iter().enumerate() {
            let (ia, ib, ic) = (a as usize, b as usize, c as usize);
            if ia >= n_verts || ib >= n_verts || ic >= n_verts {
                return Err(AsmError::InvalidInput {
                    context: "BrepMeshData::validate".to_string(),
                    detail: format!(
                        "triangle[{ti}] index ({a}, {b}, {c}) out of bounds for {n_verts} vertices"
                    ),
                });
            }
            if ia == ib || ib == ic || ic == ia {
                return Err(AsmError::DegenerateGeometry {
                    detail: format!("triangle[{ti}] has duplicate vertex indices ({a}, {b}, {c})"),
                });
            }
        }
        for edge in &self.analytic_edges {
            edge.validate()?;
        }
        for surf in &self.analytic_surfaces {
            surf.validate()?;
        }
        Ok(())
    }

    pub fn bounds(&self) -> (Vec3, Vec3) {
        let mut min = [f64::INFINITY; 3];
        let mut max = [f64::NEG_INFINITY; 3];
        for &v in &self.vertices {
            for i in 0..3 {
                min[i] = min[i].min(v[i]);
                max[i] = max[i].max(v[i]);
            }
        }
        (min, max)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum PartShape {
    Box {
        min: Vec3,
        max: Vec3,
    },
    /// Cylinder whose base circle center in part-local coordinates is `origin`,
    /// extending along `normalize(axis)` to `origin + length * normalize(axis)` (`radius > 0`, `length > 0`).
    Cylinder {
        origin: Vec3,
        axis: Vec3,
        radius: f64,
        length: f64,
    },
    /// General triangulated B-rep solid with optional exact analytic edges and surfaces
    /// for `<1e-5 mm` orthographic projection (`LINE`/`ARC`/`CIRCLE` + `HIDDEN` lines).
    BrepMesh(BrepMeshData),
}

impl PartShape {
    pub fn validate(&self) -> Result<(), AsmError> {
        match self {
            Self::Box { min, max } => {
                let min = check_vec3_finite(*min, "PartShape::Box min")?;
                let max = check_vec3_finite(*max, "PartShape::Box max")?;
                for i in 0..3 {
                    if max[i] <= min[i] {
                        return Err(AsmError::DegenerateGeometry {
                            detail: format!(
                                "Box min[{i}]={} must be < max[{i}]={}",
                                min[i], max[i]
                            ),
                        });
                    }
                }
                Ok(())
            }
            Self::Cylinder {
                origin,
                axis,
                radius,
                length,
            } => {
                check_vec3_finite(*origin, "PartShape::Cylinder origin")?;
                let _ = normalize3(*axis, "PartShape::Cylinder axis")?;
                let r = check_finite_f64(*radius, "PartShape::Cylinder radius")?;
                let l = check_finite_f64(*length, "PartShape::Cylinder length")?;
                if r <= 0.0 || l <= 0.0 {
                    return Err(AsmError::DegenerateGeometry {
                        detail: format!("Cylinder radius ({r}) and length ({l}) must be > 0"),
                    });
                }
                Ok(())
            }
            Self::BrepMesh(mesh) => mesh.validate(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RigidPart {
    pub id: PartId,
    pub name: String,
    pub grounded: bool,
    pub initial_pose: Se3,
    pub shape: PartShape,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LocalDatum {
    pub point: Vec3,
    pub axis: Vec3,            // normalized unit direction
    pub ref_dir: Option<Vec3>, // unit vector orthogonal to axis (for Revolute angle locking)
}

impl LocalDatum {
    pub fn new(point: Vec3, axis: Vec3) -> Result<Self, AsmError> {
        let point = check_vec3_finite(point, "LocalDatum::new point")?;
        let axis = normalize3(axis, "LocalDatum::new axis")?;
        Ok(Self {
            point,
            axis,
            ref_dir: None,
        })
    }

    pub fn with_ref(point: Vec3, axis: Vec3, ref_dir: Vec3) -> Result<Self, AsmError> {
        let point = check_vec3_finite(point, "LocalDatum::with_ref point")?;
        let axis = normalize3(axis, "LocalDatum::with_ref axis")?;
        let ref_u = normalize3(ref_dir, "LocalDatum::with_ref ref_dir")?;
        let dot = dot3(axis, ref_u);
        if dot.abs() > 1e-4 {
            return Err(AsmError::InvalidInput {
                context: "LocalDatum::with_ref".to_string(),
                detail: format!(
                    "ref_dir must be orthogonal to axis (|axis · ref_dir| = {:.3e})",
                    dot.abs()
                ),
            });
        }
        let ref_ortho = normalize3(sub3(ref_u, scale3(axis, dot)), "LocalDatum::with_ref ortho")?;
        Ok(Self {
            point,
            axis,
            ref_dir: Some(ref_ortho),
        })
    }

    pub fn validate(&self) -> Result<(), AsmError> {
        check_vec3_finite(self.point, "LocalDatum point")?;
        let axis_u = normalize3(self.axis, "LocalDatum axis")?;
        if (dot3(self.axis, self.axis).sqrt() - 1.0).abs() > 1e-6 {
            return Err(AsmError::InvalidInput {
                context: "LocalDatum".to_string(),
                detail: "datum axis must be unit length".to_string(),
            });
        }
        if let Some(ref_dir) = self.ref_dir {
            let ref_u = normalize3(ref_dir, "LocalDatum ref_dir")?;
            if (dot3(ref_dir, ref_dir).sqrt() - 1.0).abs() > 1e-6 {
                return Err(AsmError::InvalidInput {
                    context: "LocalDatum".to_string(),
                    detail: "datum ref_dir must be unit length".to_string(),
                });
            }
            let d = dot3(axis_u, ref_u).abs();
            if d > 1e-4 {
                return Err(AsmError::InvalidInput {
                    context: "LocalDatum".to_string(),
                    detail: format!("datum ref_dir not orthogonal to axis (dot={d:.3e})"),
                });
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoincidentAlignment {
    Aligned, // n_a · n_b = +1
    Opposed, // n_a · n_b = -1 (mating faces touching face-to-face)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DistanceMode {
    PointToPoint, // ||p_b - p_a|| = distance (1 scalar eq)
    PlaneOffset,  // (p_b - p_a)·n_a = distance AND n_a || n_b (3 scalar eqs)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MateKind {
    Coincident {
        datum_a: LocalDatum,
        datum_b: LocalDatum,
        alignment: CoincidentAlignment,
    },
    Concentric {
        datum_a: LocalDatum,
        datum_b: LocalDatum,
    },
    Distance {
        datum_a: LocalDatum,
        datum_b: LocalDatum,
        distance_mm: f64,
        mode: DistanceMode,
    },
    Revolute {
        datum_a: LocalDatum,
        datum_b: LocalDatum,
        angle_rad: Option<f64>,
    },
    Slider {
        datum_a: LocalDatum,
        datum_b: LocalDatum,
        offset_mm: Option<f64>,
    },
}

impl MateKind {
    pub fn equation_count(&self) -> usize {
        match self {
            Self::Coincident { .. } => 3,
            Self::Concentric { .. } => 4,
            Self::Distance {
                mode: DistanceMode::PointToPoint,
                ..
            } => 1,
            Self::Distance {
                mode: DistanceMode::PlaneOffset,
                ..
            } => 3,
            Self::Revolute {
                angle_rad: None, ..
            } => 5,
            Self::Revolute {
                angle_rad: Some(_), ..
            } => 6,
            Self::Slider {
                offset_mm: None, ..
            } => 5,
            Self::Slider {
                offset_mm: Some(_), ..
            } => 6,
        }
    }

    pub fn validate(&self) -> Result<(), AsmError> {
        match self {
            Self::Coincident {
                datum_a, datum_b, ..
            }
            | Self::Concentric { datum_a, datum_b } => {
                datum_a.validate()?;
                datum_b.validate()?;
            }
            Self::Distance {
                datum_a,
                datum_b,
                distance_mm,
                mode,
            } => {
                datum_a.validate()?;
                datum_b.validate()?;
                let d = check_finite_f64(*distance_mm, "MateKind::Distance distance_mm")?;
                if *mode == DistanceMode::PointToPoint && d <= 0.0 {
                    return Err(AsmError::InvalidInput {
                        context: "add_mate".to_string(),
                        detail: format!(
                            "DistanceMode::PointToPoint requires distance_mm > 0.0, got {d}"
                        ),
                    });
                }
            }
            Self::Revolute {
                datum_a,
                datum_b,
                angle_rad,
            } => {
                datum_a.validate()?;
                datum_b.validate()?;
                if let Some(theta) = angle_rad {
                    check_finite_f64(*theta, "MateKind::Revolute angle_rad")?;
                    if datum_a.ref_dir.is_none() || datum_b.ref_dir.is_none() {
                        return Err(AsmError::InvalidInput {
                            context: "add_mate".to_string(),
                            detail:
                                "Revolute with angle_rad: Some(_) requires ref_dir on both datums"
                                    .to_string(),
                        });
                    }
                }
            }
            Self::Slider {
                datum_a,
                datum_b,
                offset_mm,
            } => {
                datum_a.validate()?;
                datum_b.validate()?;
                if let Some(s) = offset_mm {
                    check_finite_f64(*s, "MateKind::Slider offset_mm")?;
                }
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Mate {
    pub id: MateId,
    pub part_a: PartId,
    pub part_b: PartId,
    pub kind: MateKind,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Assembly {
    pub parts: Vec<RigidPart>,
    pub mates: Vec<Mate>,
}

impl Assembly {
    pub fn new() -> Self {
        Self {
            parts: Vec::new(),
            mates: Vec::new(),
        }
    }

    pub fn add_part(&mut self, part: RigidPart) -> Result<(), AsmError> {
        if part.name.trim().is_empty() {
            return Err(AsmError::InvalidInput {
                context: "add_part".to_string(),
                detail: "part name must not be empty".to_string(),
            });
        }
        part.initial_pose.validate()?;
        part.shape.validate()?;
        if self.parts.iter().any(|p| p.id == part.id) {
            return Err(AsmError::InvalidInput {
                context: "add_part".to_string(),
                detail: format!("duplicate PartId({})", part.id.0),
            });
        }
        self.parts.push(part);
        Ok(())
    }

    pub fn add_mate(&mut self, mate: Mate) -> Result<(), AsmError> {
        if mate.part_a == mate.part_b {
            return Err(AsmError::InvalidInput {
                context: "add_mate".to_string(),
                detail: format!("self-mate on PartId({}) is forbidden", mate.part_a.0),
            });
        }
        let part_ids: BTreeSet<PartId> = self.parts.iter().map(|p| p.id).collect();
        if !part_ids.contains(&mate.part_a) {
            return Err(AsmError::InvalidInput {
                context: "add_mate".to_string(),
                detail: format!("unknown part_a PartId({})", mate.part_a.0),
            });
        }
        if !part_ids.contains(&mate.part_b) {
            return Err(AsmError::InvalidInput {
                context: "add_mate".to_string(),
                detail: format!("unknown part_b PartId({})", mate.part_b.0),
            });
        }
        if self.mates.iter().any(|m| m.id == mate.id) {
            return Err(AsmError::InvalidInput {
                context: "add_mate".to_string(),
                detail: format!("duplicate MateId({})", mate.id.0),
            });
        }
        mate.kind.validate()?;
        self.mates.push(mate);
        Ok(())
    }
}
