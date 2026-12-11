use crate::settings::Rigid31Settings;
use crate::{Aabb, Mat3, PhysicsError, Quat, Transform, Vec3, validate_finite_f64};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BodyId {
    pub index: u32,
    pub generation: u32,
}

impl BodyId {
    #[inline]
    pub const fn new(index: u32, generation: u32) -> Self {
        Self { index, generation }
    }

    #[inline]
    pub const fn raw(self) -> u64 {
        ((self.generation as u64) << 32) | (self.index as u64)
    }

    #[inline]
    pub const fn from_raw(raw: u64) -> Self {
        Self {
            index: raw as u32,
            generation: (raw >> 32) as u32,
        }
    }
}

impl Ord for BodyId {
    #[inline]
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.raw().cmp(&other.raw())
    }
}

impl PartialOrd for BodyId {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BodyKind {
    Dynamic {
        mass: f64,
        inv_mass: f64,
        inertia_local: Vec3,
        inv_inertia_local: Vec3,
    },
    Static,
}

impl BodyKind {
    #[inline]
    pub fn is_dynamic(self) -> bool {
        matches!(self, Self::Dynamic { .. })
    }

    #[inline]
    pub fn is_static(self) -> bool {
        matches!(self, Self::Static)
    }

    #[inline]
    pub fn mass(self) -> f64 {
        match self {
            Self::Dynamic { mass, .. } => mass,
            Self::Static => 0.0,
        }
    }

    #[inline]
    pub fn inv_mass(self) -> f64 {
        match self {
            Self::Dynamic { inv_mass, .. } => inv_mass,
            Self::Static => 0.0,
        }
    }

    #[inline]
    pub fn inertia_local(self) -> Vec3 {
        match self {
            Self::Dynamic { inertia_local, .. } => inertia_local,
            Self::Static => Vec3::ZERO,
        }
    }

    #[inline]
    pub fn inv_inertia_local(self) -> Vec3 {
        match self {
            Self::Dynamic {
                inv_inertia_local, ..
            } => inv_inertia_local,
            Self::Static => Vec3::ZERO,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BodyKindSpec {
    Static,
    Dynamic {
        mass: f64,
        inertia_local: Option<Vec3>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Shape {
    Box { half_extents: Vec3 },
    Tetrahedron { vertices: [Vec3; 4] },
    ConvexHull { vertices: Vec<Vec3> },
    Plane { normal: Vec3, offset: f64 },
    Sphere { radius: f64 },
    Capsule { half_height: f64, radius: f64 },
    TriMesh { vertices: Vec<Vec3>, indices: Vec<[u32; 3]> },
}

pub trait ConvexSupport {
    fn support_local(&self, dir: Vec3) -> Vec3;
    fn support_world(&self, dir: Vec3) -> Vec3;
}

#[derive(Debug, Clone, Copy)]
pub struct TransformedShape<'a> {
    pub shape: &'a Shape,
    pub transform: Transform,
}

impl<'a> TransformedShape<'a> {
    #[inline]
    pub const fn new(shape: &'a Shape, transform: Transform) -> Self {
        Self { shape, transform }
    }
}

impl ConvexSupport for TransformedShape<'_> {
    #[inline]
    fn support_local(&self, dir: Vec3) -> Vec3 {
        self.shape.support_local(dir)
    }

    #[inline]
    fn support_world(&self, dir: Vec3) -> Vec3 {
        let local_dir = self.transform.inv_transform_dir(dir);
        let local_p = self.shape.support_local(local_dir);
        self.transform.transform_point(local_p)
    }
}

impl Shape {
    #[inline]
    pub fn support_local(&self, dir: Vec3) -> Vec3 {
        match self {
            Self::Box { half_extents } => Vec3::new(
                if dir.x >= 0.0 {
                    half_extents.x
                } else {
                    -half_extents.x
                },
                if dir.y >= 0.0 {
                    half_extents.y
                } else {
                    -half_extents.y
                },
                if dir.z >= 0.0 {
                    half_extents.z
                } else {
                    -half_extents.z
                },
            ),
            Self::Tetrahedron { vertices } => max_dot_vertex(vertices, dir),
            Self::ConvexHull { vertices } => max_dot_vertex(vertices, dir),
            Self::Plane { .. } => Vec3::ZERO,
            Self::Sphere { radius } => {
                dir.try_normalized(1e-18).unwrap_or(Vec3::Y) * *radius
            }
            Self::Capsule {
                half_height,
                radius,
            } => {
                let cap_center = if dir.y >= 0.0 {
                    Vec3::new(0.0, *half_height, 0.0)
                } else {
                    Vec3::new(0.0, -*half_height, 0.0)
                };
                cap_center + dir.try_normalized(1e-18).unwrap_or(Vec3::Y) * *radius
            }
            Self::TriMesh { vertices, .. } => {
                if vertices.is_empty() {
                    Vec3::ZERO
                } else {
                    max_dot_vertex(vertices, dir)
                }
            }
        }
    }

    pub fn compute_default_inertia(&self, mass: f64) -> Result<Vec3, PhysicsError> {
        match self {
            Self::Box { half_extents } => {
                let c = mass / 3.0;
                let hx2 = half_extents.x * half_extents.x;
                let hy2 = half_extents.y * half_extents.y;
                let hz2 = half_extents.z * half_extents.z;
                Ok(Vec3::new(c * (hy2 + hz2), c * (hx2 + hz2), c * (hx2 + hy2)))
            }
            Self::Tetrahedron { vertices } => Ok(aabb_inertia(mass, vertices)),
            Self::ConvexHull { vertices } => Ok(aabb_inertia(mass, vertices)),
            Self::Sphere { radius } => {
                let i = (0.4 * mass * radius * radius).max(1e-15);
                Ok(Vec3::splat(i))
            }
            Self::Capsule {
                half_height,
                radius,
            } => {
                let r2 = radius * radius;
                let h = *half_height;
                let v_cyl = std::f64::consts::PI * r2 * (2.0 * h);
                let v_sph = (4.0 / 3.0) * std::f64::consts::PI * r2 * radius;
                let v_tot = (v_cyl + v_sph).max(1e-18);
                let m_c = mass * (v_cyl / v_tot);
                let m_s = mass - m_c;
                let iy = (0.5 * m_c * r2 + 0.4 * m_s * r2).max(1e-15);
                let ixz = (m_c * (0.25 * r2 + (4.0 * h * h) / 12.0)
                    + m_s * (0.4 * r2 + h * h + 0.75 * radius * h))
                    .max(1e-15);
                Ok(Vec3::new(ixz, iy, ixz))
            }
            Self::TriMesh { .. } => Err(PhysicsError::InvalidBody {
                detail: "static trimesh cannot have dynamic inertia".to_string(),
            }),
            Self::Plane { .. } => Err(PhysicsError::InvalidBody {
                detail: "static plane cannot have dynamic inertia".to_string(),
            }),
        }
    }

    pub fn validate(&self, is_dynamic: bool, settings: &Rigid31Settings) -> Result<Self, PhysicsError> {
        match self {
            Self::Box { half_extents } => {
                let hx = settings.validate_extent(half_extents.x, "half_extents.x")?;
                let hy = settings.validate_extent(half_extents.y, "half_extents.y")?;
                let hz = settings.validate_extent(half_extents.z, "half_extents.z")?;
                Ok(Self::Box {
                    half_extents: Vec3::new(hx, hy, hz),
                })
            }
            Self::Tetrahedron { vertices } => {
                let mut clean = [Vec3::ZERO; 4];
                for (i, &v) in vertices.iter().enumerate() {
                    clean[i] = settings.validate_coord_vec(v, "tetrahedron.vertex")?;
                }
                let vol6 = (clean[1] - clean[0])
                    .dot((clean[2] - clean[0]).cross(clean[3] - clean[0]))
                    .abs();
                if !vol6.is_finite() || vol6 <= 1e-18 {
                    return Err(PhysicsError::InvalidBody {
                        detail: "degenerate zero-volume tetrahedron".to_string(),
                    });
                }
                Ok(Self::Tetrahedron { vertices: clean })
            }
            Self::ConvexHull { vertices } => {
                if vertices.len() < 4 {
                    return Err(PhysicsError::InvalidBody {
                        detail: "convex hull requires at least 4 vertices".to_string(),
                    });
                }
                if vertices.len() > 4096 {
                    return Err(PhysicsError::ResourceLimit {
                        context: "convex hull vertex count exceeds 4096".to_string(),
                    });
                }
                let mut clean = Vec::with_capacity(vertices.len());
                for &v in vertices {
                    clean.push(settings.validate_coord_vec(v, "hull.vertex")?);
                }
                if !hull_has_nonzero_volume(&clean) {
                    return Err(PhysicsError::InvalidBody {
                        detail: "convex hull vertices are coplanar or collinear".to_string(),
                    });
                }
                Ok(Self::ConvexHull { vertices: clean })
            }
            Self::Plane { normal, offset } => {
                if is_dynamic {
                    return Err(PhysicsError::InvalidBody {
                        detail: "Plane shape must be static".to_string(),
                    });
                }
                let nx = validate_finite_f64(normal.x, "plane.normal.x")?;
                let ny = validate_finite_f64(normal.y, "plane.normal.y")?;
                let nz = validate_finite_f64(normal.z, "plane.normal.z")?;
                let unit = Vec3::new(nx, ny, nz)
                    .try_normalized(1e-12)
                    .ok_or_else(|| PhysicsError::InvalidBody {
                        detail: "plane normal must have nonzero norm".to_string(),
                    })?;
                let off = validate_finite_f64(*offset, "plane.offset")?;
                if off.abs() > settings.rigid31_coord_abs_max {
                    return Err(PhysicsError::OutOfBand {
                        field: "plane.offset".to_string(),
                        detail: format!("offset {off} exceeds coord_abs_max"),
                    });
                }
                Ok(Self::Plane {
                    normal: unit,
                    offset: off,
                })
            }
            Self::Sphere { radius } => {
                let r = settings.validate_extent(*radius, "sphere.radius")?;
                Ok(Self::Sphere { radius: r })
            }
            Self::Capsule {
                half_height,
                radius,
            } => {
                let hh = settings.validate_extent(*half_height, "capsule.half_height")?;
                let r = settings.validate_extent(*radius, "capsule.radius")?;
                Ok(Self::Capsule {
                    half_height: hh,
                    radius: r,
                })
            }
            Self::TriMesh { vertices, indices } => {
                if is_dynamic {
                    return Err(PhysicsError::InvalidBody {
                        detail: "TriMesh shape must be static".to_string(),
                    });
                }
                if vertices.len() < 3 || indices.is_empty() {
                    return Err(PhysicsError::InvalidBody {
                        detail: "TriMesh requires at least 3 vertices and 1 triangle".to_string(),
                    });
                }
                if vertices.len() > 65_536 || indices.len() > 131_072 {
                    return Err(PhysicsError::ResourceLimit {
                        context: "TriMesh vertex/triangle count exceeds limit".to_string(),
                    });
                }
                let mut clean_verts = Vec::with_capacity(vertices.len());
                for &v in vertices {
                    clean_verts.push(settings.validate_coord_vec(v, "trimesh.vertex")?);
                }
                let mut has_non_degenerate = false;
                for &[a, b, c] in indices {
                    let (ia, ib, ic) = (a as usize, b as usize, c as usize);
                    if ia >= clean_verts.len() || ib >= clean_verts.len() || ic >= clean_verts.len() {
                        return Err(PhysicsError::InvalidBody {
                            detail: format!("TriMesh index out of bounds: [{a}, {b}, {c}]"),
                        });
                    }
                    let area2 = (clean_verts[ib] - clean_verts[ia])
                        .cross(clean_verts[ic] - clean_verts[ia])
                        .norm_sq();
                    if area2.is_finite() && area2 > 1e-18 {
                        has_non_degenerate = true;
                    }
                }
                if !has_non_degenerate {
                    return Err(PhysicsError::InvalidBody {
                        detail: "TriMesh has no non-degenerate triangle".to_string(),
                    });
                }
                Ok(Self::TriMesh {
                    vertices: clean_verts,
                    indices: indices.clone(),
                })
            }
        }
    }

    pub fn world_aabb(&self, transform: Transform, coord_abs_max: f64) -> Aabb {
        match self {
            Self::Box { half_extents } => {
                let q = transform.orientation;
                if q.x == 0.0 && q.y == 0.0 && q.z == 0.0 {
                    return Aabb::from_center_half_extents(transform.position, *half_extents);
                }
                let axes = q.to_mat3().cols;
                let ex = half_extents.x * axes[0].x.abs()
                    + half_extents.y * axes[1].x.abs()
                    + half_extents.z * axes[2].x.abs();
                let ey = half_extents.x * axes[0].y.abs()
                    + half_extents.y * axes[1].y.abs()
                    + half_extents.z * axes[2].y.abs();
                let ez = half_extents.x * axes[0].z.abs()
                    + half_extents.y * axes[1].z.abs()
                    + half_extents.z * axes[2].z.abs();
                Aabb::from_center_half_extents(transform.position, Vec3::new(ex, ey, ez))
            }
            Self::Tetrahedron { vertices } => vertices_world_aabb(vertices, transform),
            Self::ConvexHull { vertices } => vertices_world_aabb(vertices, transform),
            Self::Plane { normal, offset } => {
                let extent = coord_abs_max + 10.0;
                let mut min = Vec3::splat(-extent);
                let mut max = Vec3::splat(extent);
                // Tighten axis-aligned half-space planes so vertical stacks only overlap base bodies
                let tol = 1.0 - 1e-12;
                if normal.x >= tol {
                    max.x = *offset;
                } else if normal.x <= -tol {
                    min.x = -*offset;
                } else if normal.y >= tol {
                    max.y = *offset;
                } else if normal.y <= -tol {
                    min.y = -*offset;
                } else if normal.z >= tol {
                    max.z = *offset;
                } else if normal.z <= -tol {
                    min.z = -*offset;
                }
                Aabb::new(min, max)
            }
            Self::Sphere { radius } => {
                Aabb::from_center_half_extents(transform.position, Vec3::splat(*radius))
            }
            Self::Capsule {
                half_height,
                radius,
            } => {
                let p0 = transform.transform_point(Vec3::new(0.0, -*half_height, 0.0));
                let p1 = transform.transform_point(Vec3::new(0.0, *half_height, 0.0));
                let r = Vec3::splat(*radius);
                Aabb::new(p0.min(p1) - r, p0.max(p1) + r)
            }
            Self::TriMesh { vertices, .. } => vertices_world_aabb(vertices, transform),
        }
    }
}

fn max_dot_vertex(vertices: &[Vec3], dir: Vec3) -> Vec3 {
    let mut best = vertices[0];
    let mut best_dot = best.dot(dir);
    for &v in &vertices[1..] {
        let d = v.dot(dir);
        if d > best_dot {
            best_dot = d;
            best = v;
        }
    }
    best
}

fn vertices_world_aabb(vertices: &[Vec3], transform: Transform) -> Aabb {
    let first = transform.transform_point(vertices[0]);
    let mut min = first;
    let mut max = first;
    for &v in &vertices[1..] {
        let w = transform.transform_point(v);
        min = min.min(w);
        max = max.max(w);
    }
    Aabb::new(min, max)
}

fn aabb_inertia(mass: f64, vertices: &[Vec3]) -> Vec3 {
    let mut min = vertices[0];
    let mut max = vertices[0];
    for &v in &vertices[1..] {
        min = min.min(v);
        max = max.max(v);
    }
    let h = (max - min) * 0.5;
    let hx = h.x.max(1e-4);
    let hy = h.y.max(1e-4);
    let hz = h.z.max(1e-4);
    let c = mass / 3.0;
    Vec3::new(
        c * (hy * hy + hz * hz),
        c * (hx * hx + hz * hz),
        c * (hx * hx + hy * hy),
    )
}

fn hull_has_nonzero_volume(vertices: &[Vec3]) -> bool {
    let v0 = vertices[0];
    let Some(v1) = vertices.iter().copied().find(|&v| (v - v0).norm_sq() > 1e-18) else {
        return false;
    };
    let e1 = v1 - v0;
    let Some(v2) = vertices
        .iter()
        .copied()
        .find(|&v| e1.cross(v - v0).norm_sq() > 1e-18)
    else {
        return false;
    };
    let n = e1.cross(v2 - v0);
    vertices.iter().any(|&v| n.dot(v - v0).abs() > 1e-18)
}

#[derive(Debug, Clone)]
pub struct BodyDesc {
    pub kind: BodyKindSpec,
    pub shape: Shape,
    pub position: Vec3,
    pub orientation: Quat,
    pub linear_velocity: Vec3,
    pub angular_velocity: Vec3,
    pub restitution: f64,
    pub friction: f64,
    pub active: bool,
}

impl BodyDesc {
    pub fn dynamic_box(mass: f64, half_extents: Vec3, position: Vec3) -> Self {
        Self {
            kind: BodyKindSpec::Dynamic {
                mass,
                inertia_local: None,
            },
            shape: Shape::Box { half_extents },
            position,
            orientation: Quat::IDENTITY,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
            restitution: 0.0,
            friction: 0.5,
            active: true,
        }
    }

    pub fn static_box(half_extents: Vec3, position: Vec3) -> Self {
        Self {
            kind: BodyKindSpec::Static,
            shape: Shape::Box { half_extents },
            position,
            orientation: Quat::IDENTITY,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
            restitution: 0.0,
            friction: 0.5,
            active: true,
        }
    }

    pub fn static_plane(normal: Vec3, offset: f64) -> Self {
        Self {
            kind: BodyKindSpec::Static,
            shape: Shape::Plane { normal, offset },
            position: Vec3::ZERO,
            orientation: Quat::IDENTITY,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
            restitution: 0.0,
            friction: 0.5,
            active: true,
        }
    }

    pub fn dynamic_sphere(mass: f64, radius: f64, position: Vec3) -> Self {
        Self {
            kind: BodyKindSpec::Dynamic {
                mass,
                inertia_local: None,
            },
            shape: Shape::Sphere { radius },
            position,
            orientation: Quat::IDENTITY,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
            restitution: 0.0,
            friction: 0.5,
            active: true,
        }
    }

    pub fn dynamic_capsule(mass: f64, half_height: f64, radius: f64, position: Vec3) -> Self {
        Self {
            kind: BodyKindSpec::Dynamic {
                mass,
                inertia_local: None,
            },
            shape: Shape::Capsule {
                half_height,
                radius,
            },
            position,
            orientation: Quat::IDENTITY,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
            restitution: 0.0,
            friction: 0.5,
            active: true,
        }
    }

    pub fn dynamic_convex_hull(mass: f64, vertices: Vec<Vec3>, position: Vec3) -> Self {
        Self {
            kind: BodyKindSpec::Dynamic {
                mass,
                inertia_local: None,
            },
            shape: Shape::ConvexHull { vertices },
            position,
            orientation: Quat::IDENTITY,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
            restitution: 0.0,
            friction: 0.5,
            active: true,
        }
    }

    pub fn static_trimesh(vertices: Vec<Vec3>, indices: Vec<[u32; 3]>, position: Vec3) -> Self {
        Self {
            kind: BodyKindSpec::Static,
            shape: Shape::TriMesh { vertices, indices },
            position,
            orientation: Quat::IDENTITY,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
            restitution: 0.0,
            friction: 0.5,
            active: true,
        }
    }

    pub fn validate_to_body(
        &self,
        id: BodyId,
        settings: &Rigid31Settings,
    ) -> Result<Body, PhysicsError> {
        let is_dynamic = matches!(self.kind, BodyKindSpec::Dynamic { .. });
        let shape = self.shape.validate(is_dynamic, settings)?;
        let position = settings.validate_coord_vec(self.position, "body.position")?;
        let orientation = self.orientation.try_normalized("body.orientation")?;
        let linear_velocity =
            settings.validate_vel_vec(self.linear_velocity, "body.linear_velocity")?;
        let angular_velocity =
            settings.validate_ang_vel_vec(self.angular_velocity, "body.angular_velocity")?;
        let restitution = settings.validate_restitution(self.restitution)?;
        let friction = settings.validate_friction(self.friction)?;

        let kind = match self.kind {
            BodyKindSpec::Static => BodyKind::Static,
            BodyKindSpec::Dynamic {
                mass,
                inertia_local,
            } => {
                let m = settings.validate_mass(mass)?;
                let inv_mass = 1.0 / m;
                let inertia = match inertia_local {
                    Some(il) => settings.validate_inertia_vec(il)?,
                    None => settings.validate_inertia_vec(shape.compute_default_inertia(m)?)?,
                };
                let inv_inertia = Vec3::new(1.0 / inertia.x, 1.0 / inertia.y, 1.0 / inertia.z);
                if !inv_mass.is_finite() || !inv_inertia.is_finite() {
                    return Err(PhysicsError::NonFinite {
                        context: "body inverse mass/inertia".to_string(),
                    });
                }
                BodyKind::Dynamic {
                    mass: m,
                    inv_mass,
                    inertia_local: inertia,
                    inv_inertia_local: inv_inertia,
                }
            }
        };

        Ok(Body {
            id,
            kind,
            shape,
            position,
            orientation,
            linear_velocity,
            angular_velocity,
            pseudo_linear_velocity: Vec3::ZERO,
            pseudo_angular_velocity: Vec3::ZERO,
            restitution,
            friction,
            active: self.active,
        })
    }
}

#[derive(Debug, Clone)]
pub struct Body {
    pub id: BodyId,
    pub kind: BodyKind,
    pub shape: Shape,
    pub position: Vec3,
    pub orientation: Quat,
    pub linear_velocity: Vec3,
    pub angular_velocity: Vec3,
    pub pseudo_linear_velocity: Vec3,
    pub pseudo_angular_velocity: Vec3,
    pub restitution: f64,
    pub friction: f64,
    pub active: bool,
}

impl Body {
    #[inline]
    pub fn transform(&self) -> Transform {
        Transform::new(self.position, self.orientation)
    }

    #[inline]
    pub fn as_convex(&self) -> Option<TransformedShape<'_>> {
        match self.shape {
            Shape::Plane { .. } | Shape::TriMesh { .. } => None,
            _ => Some(TransformedShape::new(&self.shape, self.transform())),
        }
    }

    #[inline]
    pub fn world_aabb(&self, coord_abs_max: f64) -> Aabb {
        self.shape.world_aabb(self.transform(), coord_abs_max)
    }

    #[inline]
    pub fn world_inv_inertia(&self) -> Mat3 {
        match self.kind {
            BodyKind::Static => Mat3::ZERO,
            BodyKind::Dynamic {
                inv_inertia_local, ..
            } => {
                let r = self.orientation.to_mat3();
                r * Mat3::from_diagonal(inv_inertia_local) * r.transpose()
            }
        }
    }
}

impl ConvexSupport for Body {
    #[inline]
    fn support_local(&self, dir: Vec3) -> Vec3 {
        self.shape.support_local(dir)
    }

    #[inline]
    fn support_world(&self, dir: Vec3) -> Vec3 {
        let local_dir = self.orientation.inv_rotate_vec3(dir);
        let local_p = self.shape.support_local(local_dir);
        self.position + self.orientation.rotate_vec3(local_p)
    }
}

#[derive(Debug, Clone)]
pub struct BodyArena {
    slots: Vec<Option<Body>>,
    generations: Vec<u32>,
    free_list: Vec<u32>,
    live_count: usize,
    max_bodies: usize,
}

impl BodyArena {
    pub fn new(max_bodies: usize) -> Self {
        Self {
            slots: Vec::with_capacity(max_bodies.min(1024)),
            generations: Vec::with_capacity(max_bodies.min(1024)),
            free_list: Vec::new(),
            live_count: 0,
            max_bodies,
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.live_count
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.live_count == 0
    }

    pub fn insert(
        &mut self,
        desc: &BodyDesc,
        settings: &Rigid31Settings,
    ) -> Result<BodyId, PhysicsError> {
        if self.live_count >= self.max_bodies {
            return Err(PhysicsError::ResourceLimit {
                context: format!("body count reached cap {}", self.max_bodies),
            });
        }

        if let Some(&idx) = self.free_list.last() {
            let generation = self.generations[idx as usize];
            let id = BodyId::new(idx, generation);
            let body = desc.validate_to_body(id, settings)?;
            self.free_list.pop();
            self.slots[idx as usize] = Some(body);
            self.live_count += 1;
            Ok(id)
        } else {
            let idx = u32::try_from(self.slots.len()).map_err(|_| PhysicsError::ResourceLimit {
                context: "body slot index overflow".to_string(),
            })?;
            let id = BodyId::new(idx, 1);
            let body = desc.validate_to_body(id, settings)?;
            self.slots.push(Some(body));
            self.generations.push(1);
            self.live_count += 1;
            Ok(id)
        }
    }

    pub fn remove(&mut self, id: BodyId) -> Result<Body, PhysicsError> {
        let idx = id.index as usize;
        if idx >= self.slots.len() || self.generations[idx] != id.generation {
            return Err(PhysicsError::StaleHandle { id: id.raw() });
        }
        let body = self.slots[idx]
            .take()
            .ok_or(PhysicsError::StaleHandle { id: id.raw() })?;
        self.generations[idx] = self.generations[idx].wrapping_add(1).max(1);
        self.free_list.push(id.index);
        self.live_count -= 1;
        Ok(body)
    }

    #[inline]
    pub fn get(&self, id: BodyId) -> Result<&Body, PhysicsError> {
        let idx = id.index as usize;
        if idx >= self.slots.len() || self.generations[idx] != id.generation {
            return Err(PhysicsError::StaleHandle { id: id.raw() });
        }
        self.slots[idx]
            .as_ref()
            .ok_or(PhysicsError::StaleHandle { id: id.raw() })
    }

    #[inline]
    pub fn get_mut(&mut self, id: BodyId) -> Result<&mut Body, PhysicsError> {
        let idx = id.index as usize;
        if idx >= self.slots.len() || self.generations[idx] != id.generation {
            return Err(PhysicsError::StaleHandle { id: id.raw() });
        }
        self.slots[idx]
            .as_mut()
            .ok_or(PhysicsError::StaleHandle { id: id.raw() })
    }

    #[inline]
    pub fn get_slot(&self, index: usize) -> Option<&Body> {
        self.slots.get(index).and_then(|s| s.as_ref())
    }

    #[inline]
    pub fn get_slot_mut(&mut self, index: usize) -> Option<&mut Body> {
        self.slots.get_mut(index).and_then(|s| s.as_mut())
    }

    #[inline]
    pub fn slot_count(&self) -> usize {
        self.slots.len()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Body> {
        self.slots.iter().filter_map(|s| s.as_ref())
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = &mut Body> {
        self.slots.iter_mut().filter_map(|s| s.as_mut())
    }

    pub fn pair_mut(
        &mut self,
        idx_a: usize,
        idx_b: usize,
    ) -> Option<(&mut Body, &mut Body)> {
        if idx_a == idx_b || idx_a >= self.slots.len() || idx_b >= self.slots.len() {
            return None;
        }
        if idx_a < idx_b {
            let (left, right) = self.slots.split_at_mut(idx_b);
            Some((left[idx_a].as_mut()?, right[0].as_mut()?))
        } else {
            let (left, right) = self.slots.split_at_mut(idx_a);
            Some((right[0].as_mut()?, left[idx_b].as_mut()?))
        }
    }
}
