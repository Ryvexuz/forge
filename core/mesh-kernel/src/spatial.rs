//! Questions to a triangle mesh, answered by our own [`crate::tree`] and [`crate::convex`] with `f64`:
//! the closest point, inside or outside, rays, boxes, pairs of triangles, and contact with a ball, a box
//! or a convex shape.
//!
//! Inside or outside goes by the normal of what is closest, a face, an edge or a corner, where those of an
//! edge and a corner are the sum of the normals around, for corners weighted by the angle: Baerentzen and
//! Aanaes, "Signed Distance Computation Using the Angle Weighted Pseudonormal" (2005).

use crate::convex::{Convex, Cuboid, Meeting, Points, meet};
use crate::halfedge::Mesh;
use crate::tree::{Feature, Nearest, Sides, Tree, power_below, sort_numbers};
use crate::vec3::Vec3;
use std::fmt;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpatialQueryError {
    EmptyMesh,
    NonFiniteCoordinate,
    InvalidIndex,
    InvalidDirection,
    TopologyError,
}

impl fmt::Display for SpatialQueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for SpatialQueryError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RayCulling {
    TwoSided,
    IgnoreBackfaces,
    IgnoreFrontfaces,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointProjectionHit {
    pub point: Vec3,
    pub distance: f64,
    pub is_inside: bool,
    pub triangle_id: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RayIntersectionHit {
    pub time_of_impact: f64,
    pub point: Vec3,
    pub normal: Vec3,
    pub triangle_id: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ContactHit {
    pub point_on_first: Vec3,
    pub point_on_second: Vec3,
    pub normal_from_first: Vec3,
    /// Positive when penetrating, negative when separated (`-distance`).
    pub penetration_depth: f64,
    pub triangle_id: Option<u32>,
}

/// Questions to a triangle mesh.
#[derive(Clone)]
pub struct SpatialMeshQuery {
    mesh: Arc<Triangles>,
}

struct Triangles {
    vertices: Vec<Vec3>,
    indices: Vec<[u32; 3]>,
    tree: Tree,
    around: Option<Around>,
}

/// What is around each corner.
struct Around {
    /// The normals of the triangles there, weighted by their angle.
    normals: Vec<Vec3>,
    /// The triangles at corner `i` are `triangles[starts[i]..starts[i + 1]]`.
    starts: Vec<u32>,
    triangles: Vec<u32>,
}

impl fmt::Debug for SpatialMeshQuery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SpatialMeshQuery")
            .field("vertices", &self.mesh.vertices.len())
            .field("triangles", &self.mesh.indices.len())
            .field("oriented", &self.is_oriented())
            .finish()
    }
}

/// Whether two numbers are the same but for what `f32` rounds off.
fn as_good_as_same(a: f64, b: f64) -> bool {
    let least = f64::from(f32::EPSILON);
    let away = (a - b).abs();
    away <= least || away <= a.abs().max(b.abs()) * least
}

fn finite(v: Vec3) -> bool {
    v.x.is_finite() && v.y.is_finite() && v.z.is_finite()
}

/// The angle whose sine and cosine are as `y` to `x`, where `y` is not below zero. As good as 1e-8 and
/// the same on every computer, which `f64::atan2` is not.
fn angle(y: f64, x: f64) -> f64 {
    let (small, large) = if y < x.abs() {
        (y, x.abs())
    } else {
        (x.abs(), y)
    };
    if large == 0.0 {
        return 0.0;
    }
    let mut t = small / large;
    let mut turn = 0.0;
    if t > 0.414_213_562 {
        t = (t - 1.0) / (t + 1.0);
        turn = std::f64::consts::FRAC_PI_4;
    }
    let s = t * t;
    let mut sum = 0.0;
    for n in (0..9).rev() {
        let part = 1.0 / f64::from(2 * n + 1);
        sum = part - s * sum;
    }
    turn += t * sum;
    if y >= x.abs() {
        turn = std::f64::consts::FRAC_PI_2 - turn;
    }
    if x < 0.0 {
        std::f64::consts::PI - turn
    } else {
        turn
    }
}

impl Around {
    fn new(indices: &[[u32; 3]], count: usize, corners: impl Fn(u32) -> [Vec3; 3]) -> Self {
        let mut starts = vec![0_u32; count + 1];
        for &corner in indices.iter().flatten() {
            starts[corner as usize + 1] += 1;
        }
        for i in 1..starts.len() {
            starts[i] += starts[i - 1];
        }
        let mut free = starts.clone();
        let mut triangles = vec![0_u32; indices.len() * 3];
        let mut normals = vec![Vec3::default(); count];
        for (id, places) in indices.iter().enumerate() {
            for &corner in places {
                let place = &mut free[corner as usize];
                triangles[*place as usize] = id as u32;
                *place += 1;
            }
            let p = corners(id as u32);
            let n = (p[1] - p[0]).cross(p[2] - p[0]);
            let area = n.length();
            if !(area.is_finite() && area > 0.0) {
                continue;
            }
            let n = n * (1.0 / area);
            for k in 0..3 {
                let (u, v) = (p[(k + 1) % 3] - p[k], p[(k + 2) % 3] - p[k]);
                let sum = &mut normals[places[k] as usize];
                // Twice the area is the length of all three cross products.
                *sum = *sum + n * angle(area, u.dot(v));
            }
        }
        Self {
            normals,
            starts,
            triangles,
        }
    }

    /// The sum of the normals on both sides of an edge.
    fn edge(
        &self,
        [a, b]: [u32; 2],
        indices: &[[u32; 3]],
        corners: impl Fn(u32) -> [Vec3; 3],
    ) -> Vec3 {
        let at = |i: u32| {
            let i = i as usize;
            &self.triangles[self.starts[i] as usize..self.starts[i + 1] as usize]
        };
        let (few, other) = if at(a).len() <= at(b).len() {
            (at(a), b)
        } else {
            (at(b), a)
        };
        few.iter()
            .filter(|&&id| indices[id as usize].contains(&other))
            .fold(Vec3::default(), |sum, &id| {
                let [a, b, c] = corners(id);
                sum + (b - a).cross(c - a).normalized()
            })
    }
}

impl SpatialMeshQuery {
    /// From a half-edge mesh, without inside and outside.
    pub fn from_mesh(mesh: &Mesh) -> Result<Self, SpatialQueryError> {
        Self::from_mesh_with_oriented(mesh, false)
    }

    /// From a half-edge mesh whose faces look outwards, so that it has an inside.
    pub fn from_mesh_oriented(mesh: &Mesh) -> Result<Self, SpatialQueryError> {
        Self::from_mesh_with_oriented(mesh, true)
    }

    pub(crate) fn from_mesh_with_oriented(
        mesh: &Mesh,
        oriented: bool,
    ) -> Result<Self, SpatialQueryError> {
        if mesh.faces.is_empty() {
            return Err(SpatialQueryError::EmptyMesh);
        }
        let (vertices, triangles) = mesh.to_triangles();
        Self::from_triangles_f64(&vertices, &triangles, oriented)
    }

    /// From corners and three of them for each triangle. An error for a mesh without triangles, then for
    /// a coordinate that is not finite, then for a corner that is not there.
    pub fn from_triangles_f64(
        vertices: &[Vec3],
        triangles: &[[usize; 3]],
        oriented: bool,
    ) -> Result<Self, SpatialQueryError> {
        let indices = triangles
            .iter()
            .map(|t| t.map(|i| u32::try_from(i).unwrap_or(u32::MAX)))
            .collect();
        Self::build(vertices.to_vec(), indices, oriented)
    }

    /// From `f32` corners and three of them for each triangle, with the same errors.
    pub fn from_triangles_f32(
        vertices: &[[f32; 3]],
        triangles: &[[u32; 3]],
        oriented: bool,
    ) -> Result<Self, SpatialQueryError> {
        let vertices = vertices
            .iter()
            .map(|v| v.map(f64::from))
            .map(|[x, y, z]| Vec3::new(x, y, z))
            .collect();
        Self::build(vertices, triangles.to_vec(), oriented)
    }

    fn build(
        vertices: Vec<Vec3>,
        indices: Vec<[u32; 3]>,
        oriented: bool,
    ) -> Result<Self, SpatialQueryError> {
        if indices.is_empty() {
            return Err(SpatialQueryError::EmptyMesh);
        }
        if !vertices.iter().all(|v| finite(*v)) {
            return Err(SpatialQueryError::NonFiniteCoordinate);
        }
        // The highest bit of a number says in the tree that it is a leaf.
        if indices
            .iter()
            .flatten()
            .any(|&i| i as usize >= vertices.len())
            || indices.len() >= 1 << 31
        {
            return Err(SpatialQueryError::InvalidIndex);
        }
        let tree = Tree::new(indices.len(), &|i| indices[i].map(|i| vertices[i as usize]));
        let around = oriented.then(|| {
            let corners =
                |id: u32| indices[id as usize].map(|i| vertices[i as usize] * tree.scale());
            Around::new(&indices, vertices.len(), corners)
        });
        Ok(Self {
            mesh: Arc::new(Triangles {
                vertices,
                indices,
                tree,
                around,
            }),
        })
    }

    /// Whether it knows inside from outside.
    #[inline]
    pub fn is_oriented(&self) -> bool {
        self.mesh.around.is_some()
    }

    #[inline]
    pub fn triangle_count(&self) -> usize {
        self.mesh.indices.len()
    }

    #[inline]
    pub fn vertex_count(&self) -> usize {
        self.mesh.vertices.len()
    }

    /// The lowest and the highest corner of the box around the mesh.
    #[inline]
    pub fn aabb(&self) -> (Vec3, Vec3) {
        self.mesh.tree.bounds()
    }

    /// In the unit of the tree, in which nothing is too large or too small to be squared.
    fn corners(&self, triangle: u32) -> [Vec3; 3] {
        let (mesh, scale) = (&*self.mesh, self.mesh.tree.scale());
        mesh.indices[triangle as usize].map(|i| mesh.vertices[i as usize] * scale)
    }

    /// Which way the surface looks at the closest point; not one long. Zero without inside and outside.
    fn outward(&self, nearest: &Nearest) -> Vec3 {
        let mesh = &*self.mesh;
        let corners = mesh.indices[nearest.triangle as usize];
        match (&mesh.around, nearest.feature) {
            (Some(around), Feature::Vertex(i)) => around.normals[corners[i] as usize],
            (Some(around), Feature::Edge(i)) => {
                around.edge([corners[i], corners[(i + 1) % 3]], &mesh.indices, |id| {
                    self.corners(id)
                })
            }
            _ => {
                let [a, b, c] = self.corners(nearest.triangle);
                (b - a).cross(c - a)
            }
        }
    }

    fn is_inside(&self, p: Vec3, nearest: &Nearest) -> bool {
        let q = nearest.point;
        if !self.is_oriented() {
            return as_good_as_same(q.x, p.x)
                && as_good_as_same(q.y, p.y)
                && as_good_as_same(q.z, p.z);
        }
        ((p - q) * self.mesh.tree.scale()).dot(self.outward(nearest)) <= 0.0
    }

    fn hit(&self, p: Vec3, nearest: &Nearest) -> PointProjectionHit {
        PointProjectionHit {
            point: nearest.point,
            distance: (p - nearest.point).length(),
            is_inside: self.is_inside(p, nearest),
            triangle_id: nearest.triangle,
        }
    }

    /// The closest point of the mesh. For a place that is not finite that is the place itself, at a
    /// distance that is not a number.
    pub fn project_point(&self, point: Vec3, _solid: bool) -> PointProjectionHit {
        match self.mesh.tree.nearest(point, f64::INFINITY) {
            Some(nearest) => self.hit(point, &nearest),
            None => PointProjectionHit {
                point,
                distance: f64::NAN,
                is_inside: false,
                triangle_id: 0,
            },
        }
    }

    /// The closest point of the mesh if it is nearer than `max_dist`.
    pub fn project_point_with_max_dist(
        &self,
        point: Vec3,
        _solid: bool,
        max_dist: f64,
    ) -> Option<PointProjectionHit> {
        if !max_dist.is_finite() || max_dist < 0.0 {
            return None;
        }
        let nearest = self.mesh.tree.nearest(point, max_dist)?;
        Some(self.hit(point, &nearest))
    }

    /// How far it is to the mesh, less than zero inside unless `solid`.
    pub fn distance_to_point(&self, point: Vec3, solid: bool) -> f64 {
        let hit = self.project_point(point, solid);
        if solid || !hit.is_inside {
            hit.distance
        } else {
            -hit.distance
        }
    }

    /// Whether the place is inside, or on the surface of a mesh that has no inside.
    pub fn contains_point(&self, point: Vec3) -> bool {
        self.mesh
            .tree
            .nearest(point, f64::INFINITY)
            .is_some_and(|nearest| self.is_inside(point, &nearest))
    }

    /// The first triangle that a ray meets before `max_toi`, with the normal on the side it comes from.
    pub fn cast_ray(
        &self,
        origin: Vec3,
        dir: Vec3,
        max_toi: f64,
        _solid: bool,
        culling: RayCulling,
    ) -> Option<RayIntersectionHit> {
        if !finite(origin)
            || !finite(dir)
            || max_toi.is_nan()
            || max_toi < 0.0
            || dir.dot(dir) <= 1e-24
        {
            return None;
        }
        let sides = match culling {
            RayCulling::TwoSided => Sides::Both,
            RayCulling::IgnoreBackfaces => Sides::Front,
            RayCulling::IgnoreFrontfaces => Sides::Back,
        };
        let (triangle_id, time) = self.mesh.tree.ray(origin, dir, max_toi, sides)?;
        let [a, b, c] = self.corners(triangle_id);
        let n = (b - a).cross(c - a).normalized();
        Some(RayIntersectionHit {
            time_of_impact: time,
            point: origin + dir * time,
            normal: if n.dot(dir) > 0.0 { -n } else { n },
            triangle_id,
        })
    }

    /// The triangles whose boxes meet the one from `min` to `max`, by number.
    pub fn intersect_aabb(&self, min: Vec3, max: Vec3) -> Vec<u32> {
        let mut found = Vec::new();
        self.mesh.tree.in_box(min, max, &mut found);
        sort_numbers(&mut found);
        found
    }

    /// The triangles whose boxes meet the box around a ball, by number.
    pub fn intersect_sphere_aabb(&self, center: Vec3, radius: f64) -> Vec<u32> {
        let r = radius.max(0.0);
        let more = Vec3::new(r, r, r);
        self.intersect_aabb(center - more, center + more)
    }

    /// Every pair of a triangle of this mesh and one of the other whose boxes meet, in order.
    pub fn bvh_overlap_pairs(&self, other: &Self) -> Vec<(u32, u32)> {
        self.mesh.tree.pairs(&other.mesh.tree)
    }

    /// Where a ball touches the mesh or is at most `prediction` away.
    pub fn contact_with_sphere(
        &self,
        center: Vec3,
        radius: f64,
        prediction: f64,
    ) -> Option<ContactHit> {
        let (radius, prediction) = (radius.max(0.0), prediction.max(0.0));
        let nearest = self
            .mesh
            .tree
            .nearest(center, (radius + prediction).next_up())?;
        let away = center - nearest.point;
        let distance = away.length();
        let normal = if distance > 0.0 {
            away.normalized()
        } else {
            self.outward(&nearest).normalized()
        };
        Some(ContactHit {
            point_on_first: nearest.point,
            point_on_second: center - normal * radius,
            normal_from_first: normal,
            penetration_depth: radius - distance,
            triangle_id: Some(nearest.triangle),
        })
    }

    /// Where a box touches the mesh or is at most `prediction` away: at the triangle that it is
    /// deepest in, or else the nearest one.
    pub fn contact_with_box(
        &self,
        center: Vec3,
        half_extents: Vec3,
        prediction: f64,
    ) -> Option<ContactHit> {
        if !finite(center) || !finite(half_extents) {
            return None;
        }
        let scale = self.mesh.tree.scale();
        let (centre, half) = (center * scale, half_extents * scale);
        let around = (centre - half, centre + half);
        self.contact(&Cuboid { centre, half }, around, prediction)
    }

    /// The same for what is stretched between some points.
    pub fn contact_with_convex_points(
        &self,
        convex_points: &[Vec3],
        prediction: f64,
    ) -> Option<ContactHit> {
        if !convex_points.iter().all(|p| finite(*p)) {
            return None;
        }
        let points = Points::new(convex_points, self.mesh.tree.scale())?;
        self.contact(&points, points.bounds(), prediction)
    }

    /// `shape` and the box around it are in the unit of the tree.
    fn contact(
        &self,
        shape: &impl Convex,
        (low, high): (Vec3, Vec3),
        prediction: f64,
    ) -> Option<ContactHit> {
        let mut best: Option<(u32, Meeting)> = None;
        let scale = self.mesh.tree.scale();
        let limit = (prediction.max(0.0) * scale).next_up();
        self.mesh
            .tree
            .nearest_to_box(low, high, limit, |id, triangle, limit| {
                // Through the triangle it gets out this soon, so it is no deeper in it.
                let [a, b, c] = triangle;
                let n = (b - a).cross(c - a).normalized();
                let (front, back) = (
                    (shape.farthest(n) - a).dot(n),
                    (a - shape.farthest(-n)).dot(n),
                );
                if -front.min(back) >= limit {
                    return limit;
                }
                match meet(&triangle, shape, limit) {
                    Some(meeting) if meeting.gap < limit => {
                        best = Some((id, meeting));
                        meeting.gap
                    }
                    _ => limit,
                }
            });
        best.map(|(id, meeting)| ContactHit {
            triangle_id: Some(id),
            ..contact_hit(&meeting, 1.0 / scale)
        })
    }
}

fn contact_hit(meeting: &Meeting, unit: f64) -> ContactHit {
    ContactHit {
        point_on_first: meeting.on_a * unit,
        point_on_second: meeting.on_b * unit,
        normal_from_first: meeting.normal,
        penetration_depth: -meeting.gap * unit,
        triangle_id: None,
    }
}

/// The meeting of two hulls and the unit it is in, which is about as long as they are large.
fn two_hulls(a: &[Vec3], b: &[Vec3]) -> Result<(Meeting, f64), SpatialQueryError> {
    if !a.iter().chain(b).all(|p| finite(*p)) {
        return Err(SpatialQueryError::NonFiniteCoordinate);
    }
    let largest = a.iter().chain(b).fold(0.0_f64, |most, p| {
        most.max(p.x.abs()).max(p.y.abs()).max(p.z.abs())
    });
    let unit = if largest > 0.0 {
        power_below(largest).max(f64::MIN_POSITIVE)
    } else {
        1.0
    };
    let (Some(a), Some(b)) = (Points::new(a, 1.0 / unit), Points::new(b, 1.0 / unit)) else {
        return Err(SpatialQueryError::EmptyMesh);
    };
    let meeting = meet(&a, &b, f64::INFINITY).ok_or(SpatialQueryError::TopologyError)?;
    Ok((meeting, unit))
}

/// How far what is stretched between `a` is from what is stretched between `b`, and the closest points of
/// both. `None` if they touch or are in each other: [`gjk_epa_contact_convex_hulls`] says how deep.
pub fn gjk_distance_convex_hulls(
    a: &[Vec3],
    b: &[Vec3],
) -> Result<Option<(f64, Vec3, Vec3)>, SpatialQueryError> {
    let (at, unit) = two_hulls(a, b)?;
    Ok((at.gap > 0.0).then_some((at.gap * unit, at.on_a * unit, at.on_b * unit)))
}

/// How far or how deep, where, and in which direction `b` gets away from `a` soonest.
pub fn gjk_epa_contact_convex_hulls(
    a: &[Vec3],
    b: &[Vec3],
) -> Result<ContactHit, SpatialQueryError> {
    two_hulls(a, b).map(|(meeting, unit)| contact_hit(&meeting, unit))
}

/// What can be asked of a triangle mesh, whoever answers: [`SpatialMeshQuery`], or in tests the slow way
/// and others to compare with.
///
/// Semantics shared by every backend:
/// * `solid` is accepted for API compatibility; triangle meshes have no solid
///   interior in 3D, so it does not change the projected point.
/// * For meshes built `oriented`, `is_inside` / `contains_point` use outward
///   angle-weighted pseudo-normals (face, edge and vertex). Otherwise a point is
///   "inside" only when it lies on the surface.
/// * `project_point_with_max_dist` returns `None` for negative or non-finite
///   `max_dist` and for hits whose distance is not strictly below it.
/// * `cast_ray` returns `None` for non-finite input, negative `max_toi`, or a
///   (near-)zero direction; a non-finite `max_toi` means unbounded. Hits must be
///   strictly closer than `max_toi`. The normal faces the ray origin's side.
pub trait MeshSpatialBackend: Send + Sync {
    /// Number of triangles in the mesh.
    fn triangle_count(&self) -> usize;

    /// Closest point on the mesh to `point`.
    fn project_point(&self, point: Vec3, solid: bool) -> PointProjectionHit;

    /// Closest point on the mesh to `point` if it is strictly within `max_dist`.
    fn project_point_with_max_dist(
        &self,
        point: Vec3,
        solid: bool,
        max_dist: f64,
    ) -> Option<PointProjectionHit>;

    /// Signed (oriented mesh, `!solid`) or unsigned distance from `point` to the mesh.
    fn distance_to_point(&self, point: Vec3, solid: bool) -> f64 {
        let hit = self.project_point(point, solid);
        if solid || !hit.is_inside {
            hit.distance
        } else {
            -hit.distance
        }
    }

    /// Solid containment for oriented meshes, on-surface test otherwise.
    fn contains_point(&self, point: Vec3) -> bool;

    /// Closest ray hit with the given face culling.
    fn cast_ray(
        &self,
        origin: Vec3,
        dir: Vec3,
        max_toi: f64,
        solid: bool,
        culling: RayCulling,
    ) -> Option<RayIntersectionHit>;

    /// Sorted, deduplicated IDs of triangles whose AABBs overlap `[min, max]` (inclusive).
    fn query_aabb(&self, min: Vec3, max: Vec3) -> Vec<u32>;
}

impl MeshSpatialBackend for SpatialMeshQuery {
    fn triangle_count(&self) -> usize {
        Self::triangle_count(self)
    }

    fn project_point(&self, point: Vec3, solid: bool) -> PointProjectionHit {
        Self::project_point(self, point, solid)
    }

    fn project_point_with_max_dist(
        &self,
        point: Vec3,
        solid: bool,
        max_dist: f64,
    ) -> Option<PointProjectionHit> {
        Self::project_point_with_max_dist(self, point, solid, max_dist)
    }

    fn contains_point(&self, point: Vec3) -> bool {
        Self::contains_point(self, point)
    }

    fn cast_ray(
        &self,
        origin: Vec3,
        dir: Vec3,
        max_toi: f64,
        solid: bool,
        culling: RayCulling,
    ) -> Option<RayIntersectionHit> {
        Self::cast_ray(self, origin, dir, max_toi, solid, culling)
    }

    fn query_aabb(&self, min: Vec3, max: Vec3) -> Vec<u32> {
        self.intersect_aabb(min, max)
    }
}
