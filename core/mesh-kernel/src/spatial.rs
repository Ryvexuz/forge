//! Accelerated 3D mesh spatial queries backed by `parry3d::shape::TriMesh` and
//! `parry3d::partitioning::Bvh` (4-wide SIMD BVH, point projection, raycast, GJK/EPA).

use crate::halfedge::Mesh;
use crate::vec3::Vec3;
use parry3d::bounding_volume::Aabb;
use parry3d::math::{Pose, Vector};
use parry3d::partitioning::Bvh;
use parry3d::query::details::closest_points_support_map_support_map_with_params;
use parry3d::query::epa::EPA;
use parry3d::query::gjk::{GJKResult, VoronoiSimplex};
use parry3d::query::{
    PointQuery, PointQueryWithLocation, Ray, RayCast, RayCullingMode, contact,
};
use parry3d::shape::{Ball, ConvexPolyhedron, Cuboid, TriMesh, TriMeshFlags};
use std::fmt;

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

#[inline]
fn to_parry_vec(v: Vec3) -> Vector {
    Vector::new(v.x as f32, v.y as f32, v.z as f32)
}

#[inline]
fn from_parry_vec(v: Vector) -> Vec3 {
    Vec3::new(f64::from(v.x), f64::from(v.y), f64::from(v.z))
}

/// Shared BVH-accelerated spatial query structure wrapping `parry3d::shape::TriMesh`.
#[derive(Clone)]
pub struct SpatialMeshQuery {
    trimesh: TriMesh,
}

impl SpatialMeshQuery {
    /// Builds a `SpatialMeshQuery` from a `mesh_kernel::halfedge::Mesh`.
    pub fn from_mesh(mesh: &Mesh) -> Result<Self, SpatialQueryError> {
        Self::from_mesh_with_oriented(mesh, false)
    }

    /// Builds an oriented `SpatialMeshQuery` with pseudo-normals enabled for solid inside/outside tests.
    pub fn from_mesh_oriented(mesh: &Mesh) -> Result<Self, SpatialQueryError> {
        Self::from_mesh_with_oriented(mesh, true)
    }

    fn from_mesh_with_oriented(mesh: &Mesh, oriented: bool) -> Result<Self, SpatialQueryError> {
        if mesh.faces.is_empty() {
            return Err(SpatialQueryError::EmptyMesh);
        }
        let (vertices, triangles) = mesh.to_triangles();
        Self::from_triangles_f64(&vertices, &triangles, oriented)
    }

    /// Builds a `SpatialMeshQuery` from `f64` vertices and triangle indices.
    pub fn from_triangles_f64(
        vertices: &[Vec3],
        triangles: &[[usize; 3]],
        oriented: bool,
    ) -> Result<Self, SpatialQueryError> {
        if triangles.is_empty() {
            return Err(SpatialQueryError::EmptyMesh);
        }
        let mut p_verts = Vec::with_capacity(vertices.len());
        for v in vertices {
            if !v.x.is_finite() || !v.y.is_finite() || !v.z.is_finite() {
                return Err(SpatialQueryError::NonFiniteCoordinate);
            }
            let pv = to_parry_vec(*v);
            if !pv.is_finite() {
                return Err(SpatialQueryError::NonFiniteCoordinate);
            }
            p_verts.push(pv);
        }
        let mut p_tris = Vec::with_capacity(triangles.len());
        for &[a, b, c] in triangles {
            if a >= p_verts.len() || b >= p_verts.len() || c >= p_verts.len() {
                return Err(SpatialQueryError::InvalidIndex);
            }
            p_tris.push([a as u32, b as u32, c as u32]);
        }
        Self::build_trimesh(p_verts, p_tris, oriented)
    }

    /// Builds a `SpatialMeshQuery` from `f32` positions and `u32` triangle indices.
    pub fn from_triangles_f32(
        vertices: &[[f32; 3]],
        triangles: &[[u32; 3]],
        oriented: bool,
    ) -> Result<Self, SpatialQueryError> {
        if triangles.is_empty() {
            return Err(SpatialQueryError::EmptyMesh);
        }
        let mut p_verts = Vec::with_capacity(vertices.len());
        for &[x, y, z] in vertices {
            if !x.is_finite() || !y.is_finite() || !z.is_finite() {
                return Err(SpatialQueryError::NonFiniteCoordinate);
            }
            p_verts.push(Vector::new(x, y, z));
        }
        for &[a, b, c] in triangles {
            if a as usize >= p_verts.len()
                || b as usize >= p_verts.len()
                || c as usize >= p_verts.len()
            {
                return Err(SpatialQueryError::InvalidIndex);
            }
        }
        Self::build_trimesh(p_verts, triangles.to_vec(), oriented)
    }

    fn build_trimesh(
        vertices: Vec<Vector>,
        indices: Vec<[u32; 3]>,
        oriented: bool,
    ) -> Result<Self, SpatialQueryError> {
        let flags = if oriented {
            TriMeshFlags::ORIENTED
        } else {
            TriMeshFlags::empty()
        };
        let trimesh = TriMesh::with_flags(vertices, indices, flags)
            .map_err(|_| SpatialQueryError::TopologyError)?;
        Ok(Self { trimesh })
    }

    #[inline]
    pub fn trimesh(&self) -> &TriMesh {
        &self.trimesh
    }

    #[inline]
    pub fn bvh(&self) -> &Bvh {
        self.trimesh.bvh()
    }

    #[inline]
    pub fn triangle_count(&self) -> usize {
        self.trimesh.num_triangles()
    }

    #[inline]
    pub fn vertex_count(&self) -> usize {
        self.trimesh.vertices().len()
    }

    #[inline]
    pub fn aabb(&self) -> (Vec3, Vec3) {
        let aabb = self.trimesh.local_aabb();
        (from_parry_vec(aabb.mins), from_parry_vec(aabb.maxs))
    }

    /// Closest point projection onto the triangle mesh using `parry3d`'s BVH.
    pub fn project_point(&self, point: Vec3, solid: bool) -> PointProjectionHit {
        let pt = to_parry_vec(point);
        let (proj, (tri_id, _)) = self
            .trimesh
            .project_local_point_and_get_location(pt, solid);
        let closest = from_parry_vec(proj.point);
        PointProjectionHit {
            point: closest,
            distance: (point - closest).length(),
            is_inside: proj.is_inside,
            triangle_id: tri_id,
        }
    }

    /// Closest point projection within `max_dist`.
    pub fn project_point_with_max_dist(
        &self,
        point: Vec3,
        solid: bool,
        max_dist: f64,
    ) -> Option<PointProjectionHit> {
        if !max_dist.is_finite() || max_dist < 0.0 {
            return None;
        }
        let pt = to_parry_vec(point);
        let (proj, (tri_id, _)) = self
            .trimesh
            .project_local_point_and_get_location_with_max_dist(pt, solid, max_dist as f32)?;
        let closest = from_parry_vec(proj.point);
        Some(PointProjectionHit {
            point: closest,
            distance: (point - closest).length(),
            is_inside: proj.is_inside,
            triangle_id: tri_id,
        })
    }

    /// Signed (if oriented and `!solid`) or unsigned distance from `point` to the mesh.
    #[inline]
    pub fn distance_to_point(&self, point: Vec3, solid: bool) -> f64 {
        let hit = self.project_point(point, solid);
        if solid || !hit.is_inside {
            hit.distance
        } else {
            -hit.distance
        }
    }

    /// Containment test (`TriMesh` must be built oriented for solid interior checks).
    #[inline]
    pub fn contains_point(&self, point: Vec3) -> bool {
        self.trimesh.contains_local_point(to_parry_vec(point))
    }

    /// BVH-accelerated raycast against the triangle mesh.
    pub fn cast_ray(
        &self,
        origin: Vec3,
        dir: Vec3,
        max_toi: f64,
        solid: bool,
        culling: RayCulling,
    ) -> Option<RayIntersectionHit> {
        if !origin.x.is_finite()
            || !origin.y.is_finite()
            || !origin.z.is_finite()
            || !dir.x.is_finite()
            || !dir.y.is_finite()
            || !dir.z.is_finite()
            || max_toi < 0.0
        {
            return None;
        }
        let p_origin = to_parry_vec(origin);
        let p_dir = to_parry_vec(dir);
        if p_dir.length_squared() <= 1e-24 {
            return None;
        }
        let ray = Ray::new(p_origin, p_dir);
        let max_t = if max_toi.is_finite() {
            max_toi as f32
        } else {
            f32::MAX
        };
        let hit = match culling {
            RayCulling::TwoSided => {
                self.trimesh
                    .cast_local_ray_and_get_normal(&ray, max_t, solid)?
            }
            RayCulling::IgnoreBackfaces => self.trimesh.cast_local_ray_with_culling(
                &ray,
                max_t,
                RayCullingMode::IgnoreBackfaces,
            )?,
            RayCulling::IgnoreFrontfaces => self.trimesh.cast_local_ray_with_culling(
                &ray,
                max_t,
                RayCullingMode::IgnoreFrontfaces,
            )?,
        };
        let toi = f64::from(hit.time_of_impact);
        Some(RayIntersectionHit {
            time_of_impact: toi,
            point: origin + dir * toi,
            normal: from_parry_vec(hit.normal),
            triangle_id: hit.subshape,
        })
    }

    /// Returns all triangle IDs whose AABBs overlap `[min, max]`.
    pub fn intersect_aabb(&self, min: Vec3, max: Vec3) -> Vec<u32> {
        let aabb = Aabb::new(to_parry_vec(min), to_parry_vec(max));
        self.trimesh.bvh().intersect_aabb(&aabb).collect()
    }

    /// Returns all triangle IDs whose AABBs overlap the given sphere.
    pub fn intersect_sphere_aabb(&self, center: Vec3, radius: f64) -> Vec<u32> {
        let r = radius.max(0.0);
        let ext = Vec3::new(r, r, r);
        self.intersect_aabb(center - ext, center + ext)
    }

    /// Returns sorted overlapping triangle-AABB candidate pairs between `self` and `other`
    /// using `parry3d::partitioning::Bvh`.
    pub fn bvh_overlap_pairs(&self, other: &Self) -> Vec<(u32, u32)> {
        let mut pairs = Vec::new();
        let other_bvh = other.trimesh.bvh();
        for (idx_a, tri_a) in self.trimesh.indices().iter().enumerate() {
            let verts = self.trimesh.vertices();
            let va = verts[tri_a[0] as usize];
            let vb = verts[tri_a[1] as usize];
            let vc = verts[tri_a[2] as usize];
            let mins = va.min(vb).min(vc);
            let maxs = va.max(vb).max(vc);
            let aabb = Aabb::new(mins, maxs);
            for idx_b in other_bvh.intersect_aabb(&aabb) {
                pairs.push((idx_a as u32, idx_b));
            }
        }
        pairs.sort_unstable();
        pairs.dedup();
        pairs
    }

    /// Contact / penetration query against a sphere using `parry3d::query::contact`.
    pub fn contact_with_sphere(
        &self,
        center: Vec3,
        radius: f64,
        prediction: f64,
    ) -> Option<ContactHit> {
        let ball = Ball::new(radius.max(0.0) as f32);
        let pose = Pose::translation(center.x as f32, center.y as f32, center.z as f32);
        let c = contact(
            &Pose::IDENTITY,
            &self.trimesh,
            &pose,
            &ball,
            prediction.max(0.0) as f32,
        )
        .ok()??;
        Some(ContactHit {
            point_on_first: from_parry_vec(c.point1),
            point_on_second: from_parry_vec(c.point2),
            normal_from_first: from_parry_vec(c.normal1),
            penetration_depth: -f64::from(c.dist),
            triangle_id: None,
        })
    }

    /// Contact / penetration query against an axis-aligned box using `parry3d::query::contact`.
    pub fn contact_with_box(
        &self,
        center: Vec3,
        half_extents: Vec3,
        prediction: f64,
    ) -> Option<ContactHit> {
        let cuboid = Cuboid::new(to_parry_vec(half_extents));
        let pose = Pose::translation(center.x as f32, center.y as f32, center.z as f32);
        let c = contact(
            &Pose::IDENTITY,
            &self.trimesh,
            &pose,
            &cuboid,
            prediction.max(0.0) as f32,
        )
        .ok()??;
        Some(ContactHit {
            point_on_first: from_parry_vec(c.point1),
            point_on_second: from_parry_vec(c.point2),
            normal_from_first: from_parry_vec(c.normal1),
            penetration_depth: -f64::from(c.dist),
            triangle_id: None,
        })
    }

    /// GJK/EPA contact / penetration query against a convex point cloud.
    pub fn contact_with_convex_points(
        &self,
        convex_points: &[Vec3],
        prediction: f64,
    ) -> Option<ContactHit> {
        let pts: Vec<Vector> = convex_points.iter().copied().map(to_parry_vec).collect();
        let poly = ConvexPolyhedron::from_convex_hull(&pts)?;
        let c = contact(
            &Pose::IDENTITY,
            &self.trimesh,
            &Pose::IDENTITY,
            &poly,
            prediction.max(0.0) as f32,
        )
        .ok()??;
        Some(ContactHit {
            point_on_first: from_parry_vec(c.point1),
            point_on_second: from_parry_vec(c.point2),
            normal_from_first: from_parry_vec(c.normal1),
            penetration_depth: -f64::from(c.dist),
            triangle_id: None,
        })
    }
}

fn hull_centroid(pts: &[Vector]) -> Vector {
    if pts.is_empty() {
        return Vector::ZERO;
    }
    let sum: Vector = pts.iter().copied().sum();
    sum / (pts.len() as f32)
}

/// Computes GJK closest points and separation distance between two convex hulls.
/// Returns `Ok(None)` if the convex hulls intersect (penetrate); use [`gjk_epa_contact_convex_hulls`]
/// for penetration depth and contact normal.
pub fn gjk_distance_convex_hulls(
    a: &[Vec3],
    b: &[Vec3],
) -> Result<Option<(f64, Vec3, Vec3)>, SpatialQueryError> {
    let pa: Vec<Vector> = a.iter().copied().map(to_parry_vec).collect();
    let pb: Vec<Vector> = b.iter().copied().map(to_parry_vec).collect();
    let init_dir = (hull_centroid(&pa) - hull_centroid(&pb)).try_normalize();
    let hull_a = ConvexPolyhedron::from_convex_hull(&pa).ok_or(SpatialQueryError::TopologyError)?;
    let hull_b = ConvexPolyhedron::from_convex_hull(&pb).ok_or(SpatialQueryError::TopologyError)?;

    let mut simplex = VoronoiSimplex::new();
    match closest_points_support_map_support_map_with_params(
        &Pose::IDENTITY,
        &hull_a,
        &hull_b,
        f32::MAX,
        &mut simplex,
        init_dir,
    ) {
        GJKResult::ClosestPoints(p1, p2, _) => {
            let v1 = from_parry_vec(p1);
            let v2 = from_parry_vec(p2);
            Ok(Some(((v2 - v1).length(), v1, v2)))
        }
        GJKResult::Intersection => Ok(None),
        GJKResult::Proximity(_) | GJKResult::NoIntersection(_) => Ok(None),
    }
}

/// Computes GJK + EPA distance or penetration contact between two convex hulls.
pub fn gjk_epa_contact_convex_hulls(
    a: &[Vec3],
    b: &[Vec3],
) -> Result<ContactHit, SpatialQueryError> {
    let pa: Vec<Vector> = a.iter().copied().map(to_parry_vec).collect();
    let pb: Vec<Vector> = b.iter().copied().map(to_parry_vec).collect();
    let init_dir = (hull_centroid(&pa) - hull_centroid(&pb)).try_normalize();
    let hull_a = ConvexPolyhedron::from_convex_hull(&pa).ok_or(SpatialQueryError::TopologyError)?;
    let hull_b = ConvexPolyhedron::from_convex_hull(&pb).ok_or(SpatialQueryError::TopologyError)?;

    let mut simplex = VoronoiSimplex::new();
    match closest_points_support_map_support_map_with_params(
        &Pose::IDENTITY,
        &hull_a,
        &hull_b,
        f32::MAX,
        &mut simplex,
        init_dir,
    ) {
        GJKResult::ClosestPoints(p1, p2, dir) => {
            let v1 = from_parry_vec(p1);
            let v2 = from_parry_vec(p2);
            let dist = (v2 - v1).length();
            Ok(ContactHit {
                point_on_first: v1,
                point_on_second: v2,
                normal_from_first: from_parry_vec(dir),
                penetration_depth: -dist,
                triangle_id: None,
            })
        }
        GJKResult::Intersection => {
            let mut epa = EPA::new();
            let (p1, p2, normal) = epa
                .closest_points(&Pose::IDENTITY, &hull_a, &hull_b, &simplex)
                .ok_or(SpatialQueryError::TopologyError)?;
            let v1 = from_parry_vec(p1);
            let v2 = from_parry_vec(p2);
            let n = from_parry_vec(normal).normalized();
            let depth = (v1 - v2).dot(n).abs();
            Ok(ContactHit {
                point_on_first: v1,
                point_on_second: v2,
                normal_from_first: n,
                penetration_depth: depth,
                triangle_id: None,
            })
        }
        GJKResult::Proximity(dir) | GJKResult::NoIntersection(dir) => Ok(ContactHit {
            point_on_first: Vec3::default(),
            point_on_second: Vec3::default(),
            normal_from_first: from_parry_vec(dir),
            penetration_depth: 0.0,
            triangle_id: None,
        }),
    }
}

/// Selects which implementation answers [`MeshSpatialBackend`] queries.
///
/// `Parry` is the default and is exactly the pre-existing [`SpatialMeshQuery`]
/// (`parry3d::shape::TriMesh`) path. `FoundationBvh` is the Broadsword-owned
/// [`crate::spatial_bvh::FoundationBvhSpatialBackend`] built on
/// `foundation::bvh::DBvh`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SpatialBackendKind {
    #[default]
    Parry,
    FoundationBvh,
}

impl SpatialBackendKind {
    /// Builds a backend of this kind from a half-edge mesh.
    pub fn build_from_mesh(
        self,
        mesh: &Mesh,
        oriented: bool,
    ) -> Result<Box<dyn MeshSpatialBackend>, SpatialQueryError> {
        Ok(match self {
            Self::Parry => Box::new(SpatialMeshQuery::from_mesh_with_oriented(mesh, oriented)?),
            Self::FoundationBvh => Box::new(
                crate::spatial_bvh::FoundationBvhSpatialBackend::from_mesh_with_oriented(
                    mesh, oriented,
                )?,
            ),
        })
    }

    /// Builds a backend of this kind from `f64` vertices and triangle indices.
    pub fn build_from_triangles_f64(
        self,
        vertices: &[Vec3],
        triangles: &[[usize; 3]],
        oriented: bool,
    ) -> Result<Box<dyn MeshSpatialBackend>, SpatialQueryError> {
        Ok(match self {
            Self::Parry => Box::new(SpatialMeshQuery::from_triangles_f64(
                vertices, triangles, oriented,
            )?),
            Self::FoundationBvh => Box::new(
                crate::spatial_bvh::FoundationBvhSpatialBackend::from_triangles_f64(
                    vertices, triangles, oriented,
                )?,
            ),
        })
    }

    /// Builds a backend of this kind from `f32` positions and `u32` triangle indices.
    pub fn build_from_triangles_f32(
        self,
        vertices: &[[f32; 3]],
        triangles: &[[u32; 3]],
        oriented: bool,
    ) -> Result<Box<dyn MeshSpatialBackend>, SpatialQueryError> {
        Ok(match self {
            Self::Parry => Box::new(SpatialMeshQuery::from_triangles_f32(
                vertices, triangles, oriented,
            )?),
            Self::FoundationBvh => Box::new(
                crate::spatial_bvh::FoundationBvhSpatialBackend::from_triangles_f32(
                    vertices, triangles, oriented,
                )?,
            ),
        })
    }
}

/// Broadsword-owned triangle-mesh spatial query interface.
///
/// Callers that only need closest-point, containment, raycast and AABB-overlap
/// queries should depend on this trait rather than on a concrete backend, so the
/// third-party `parry3d` implementation can be swapped for
/// [`crate::spatial_bvh::FoundationBvhSpatialBackend`] without touching them.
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
    /// Which implementation this is.
    fn kind(&self) -> SpatialBackendKind;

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

/// The `parry3d`-backed [`MeshSpatialBackend`] (the default, [`SpatialBackendKind::Parry`]).
pub type ParrySpatialBackend = SpatialMeshQuery;

impl MeshSpatialBackend for SpatialMeshQuery {
    fn kind(&self) -> SpatialBackendKind {
        SpatialBackendKind::Parry
    }

    fn triangle_count(&self) -> usize {
        SpatialMeshQuery::triangle_count(self)
    }

    fn project_point(&self, point: Vec3, solid: bool) -> PointProjectionHit {
        SpatialMeshQuery::project_point(self, point, solid)
    }

    fn project_point_with_max_dist(
        &self,
        point: Vec3,
        solid: bool,
        max_dist: f64,
    ) -> Option<PointProjectionHit> {
        SpatialMeshQuery::project_point_with_max_dist(self, point, solid, max_dist)
    }

    fn distance_to_point(&self, point: Vec3, solid: bool) -> f64 {
        SpatialMeshQuery::distance_to_point(self, point, solid)
    }

    fn contains_point(&self, point: Vec3) -> bool {
        SpatialMeshQuery::contains_point(self, point)
    }

    fn cast_ray(
        &self,
        origin: Vec3,
        dir: Vec3,
        max_toi: f64,
        solid: bool,
        culling: RayCulling,
    ) -> Option<RayIntersectionHit> {
        SpatialMeshQuery::cast_ray(self, origin, dir, max_toi, solid, culling)
    }

    fn query_aabb(&self, min: Vec3, max: Vec3) -> Vec<u32> {
        let mut ids = self.intersect_aabb(min, max);
        ids.sort_unstable();
        ids.dedup();
        ids
    }
}
