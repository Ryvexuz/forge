//! Broadsword-owned [`MeshSpatialBackend`] over `foundation::bvh::DBvh`.
//!
//! [`FoundationBvhSpatialBackend`] answers the same triangle-mesh queries as the
//! `parry3d`-backed [`crate::spatial::SpatialMeshQuery`] in `f64`, with no third-party
//! code: closest-point projection, angle-weighted pseudo-normal inside/outside
//! classification for oriented meshes, culled raycasts and AABB overlap queries.
//!
//! All BVH traversal goes through `DBvh::query_aabb`, which uses a growable stack:
//! * Point projection is branch-and-bound over growing cubes around the query
//!   point. Once a candidate at distance `d <= r` is found inside a cube of
//!   half-size `r`, every triangle closer than `d` must overlap that cube, so the
//!   result is exact.
//! * Raycasts march the ray (clipped to the mesh bounds) in segments in
//!   increasing `t`. Every triangle that the ray hits inside a segment overlaps
//!   that segment's box, so the first segment that holds the best hit ends the
//!   search with the exact closest hit under the requested culling.

use crate::halfedge::Mesh;
use crate::spatial::{
    MeshSpatialBackend, PointProjectionHit, RayCulling, RayIntersectionHit, SpatialBackendKind,
    SpatialQueryError,
};
use crate::vec3::Vec3;
use foundation::aabb::DAabb3;
use foundation::bvh::DBvh;
use foundation::intersect::{
    DRay, DTriangle, TriFeature, dclosest_point_on_segment, dclosest_point_triangle_with_feature,
    dray_triangle,
};
use foundation::vec::DVec3;
use std::collections::{HashMap, HashSet};

/// Outward pseudo-normals used to classify points against an oriented mesh.
#[derive(Clone, Debug)]
struct PseudoNormals {
    /// Angle-weighted sums of incident unit face normals, per vertex.
    vertices: Vec<Vec3>,
    /// Sums of incident unit face normals, per triangle edge `[ab, bc, ca]`.
    edges: Vec<[Vec3; 3]>,
}

/// `foundation::bvh::DBvh`-backed triangle-mesh spatial queries.
#[derive(Clone)]
pub struct FoundationBvhSpatialBackend {
    vertices: Vec<Vec3>,
    indices: Vec<[u32; 3]>,
    bvh: std::sync::Arc<DBvh>,
    bounds: DAabb3,
    /// Initial search radius / ray-march step, about the size of a few triangles.
    cell: f64,
    pseudo_normals: Option<PseudoNormals>,
}

impl std::fmt::Debug for FoundationBvhSpatialBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FoundationBvhSpatialBackend")
            .field("vertices", &self.vertices.len())
            .field("triangles", &self.indices.len())
            .field("oriented", &self.pseudo_normals.is_some())
            .finish()
    }
}

/// On-surface tolerance, identical to `parry3d`'s `relative_eq!` with `f32::EPSILON`.
fn relative_eq(a: f64, b: f64) -> bool {
    let eps = f64::from(f32::EPSILON);
    let diff = (a - b).abs();
    diff <= eps || diff <= a.abs().max(b.abs()) * eps
}

fn relative_eq_vec(a: Vec3, b: Vec3) -> bool {
    relative_eq(a.x, b.x) && relative_eq(a.y, b.y) && relative_eq(a.z, b.z)
}

fn angle_between(u: Vec3, v: Vec3) -> f64 {
    u.cross(v).length().atan2(u.dot(v))
}

/// Closest-point feature in `parry3d` edge numbering: edge 0 = ab, 1 = bc, 2 = ca.
#[derive(Clone, Copy, Debug)]
enum Feature {
    Vertex(usize),
    Edge(usize),
    Face,
}

#[derive(Clone, Copy, Debug)]
struct Nearest {
    triangle: u32,
    point: Vec3,
    distance: f64,
    feature: Feature,
}

impl FoundationBvhSpatialBackend {
    /// Builds the backend from a `mesh_kernel::halfedge::Mesh` (non-oriented).
    pub fn from_mesh(mesh: &Mesh) -> Result<Self, SpatialQueryError> {
        Self::from_mesh_with_oriented(mesh, false)
    }

    /// Builds an oriented backend with pseudo-normals for solid inside/outside tests.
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

    /// Builds the backend from `f64` vertices and triangle indices.
    ///
    /// Validation order and errors match [`crate::spatial::SpatialMeshQuery::from_triangles_f64`]:
    /// `EmptyMesh`, then `NonFiniteCoordinate`, then `InvalidIndex`. Unlike the `f32`
    /// `parry3d` path, finite coordinates beyond the `f32` range are kept exactly.
    pub fn from_triangles_f64(
        vertices: &[Vec3],
        triangles: &[[usize; 3]],
        oriented: bool,
    ) -> Result<Self, SpatialQueryError> {
        if triangles.is_empty() {
            return Err(SpatialQueryError::EmptyMesh);
        }
        if vertices
            .iter()
            .any(|v| !v.x.is_finite() || !v.y.is_finite() || !v.z.is_finite())
        {
            return Err(SpatialQueryError::NonFiniteCoordinate);
        }
        let mut indices = Vec::with_capacity(triangles.len());
        for &[a, b, c] in triangles {
            if a >= vertices.len() || b >= vertices.len() || c >= vertices.len() {
                return Err(SpatialQueryError::InvalidIndex);
            }
            let id = |i: usize| u32::try_from(i).map_err(|_| SpatialQueryError::InvalidIndex);
            indices.push([id(a)?, id(b)?, id(c)?]);
        }
        Ok(Self::build(vertices.to_vec(), indices, oriented))
    }

    /// Builds the backend from `f32` positions and `u32` triangle indices.
    pub fn from_triangles_f32(
        vertices: &[[f32; 3]],
        triangles: &[[u32; 3]],
        oriented: bool,
    ) -> Result<Self, SpatialQueryError> {
        if triangles.is_empty() {
            return Err(SpatialQueryError::EmptyMesh);
        }
        let mut verts = Vec::with_capacity(vertices.len());
        for &[x, y, z] in vertices {
            if !x.is_finite() || !y.is_finite() || !z.is_finite() {
                return Err(SpatialQueryError::NonFiniteCoordinate);
            }
            verts.push(Vec3::new(f64::from(x), f64::from(y), f64::from(z)));
        }
        for tri in triangles {
            if tri.iter().any(|&i| i as usize >= verts.len()) {
                return Err(SpatialQueryError::InvalidIndex);
            }
        }
        Ok(Self::build(verts, triangles.to_vec(), oriented))
    }

    fn build(vertices: Vec<Vec3>, indices: Vec<[u32; 3]>, oriented: bool) -> Self {
        let triangles: Vec<DTriangle> = indices
            .iter()
            .map(|&[a, b, c]| DTriangle {
                a: vertices[a as usize].to_dvec3(),
                b: vertices[b as usize].to_dvec3(),
                c: vertices[c as usize].to_dvec3(),
            })
            .collect();
        // `DBvh::build` keeps the input order, so its `tri_index` is our triangle ID.
        let bvh = DBvh::build(triangles);
        let bounds = bvh.bounds().unwrap_or(DAabb3::EMPTY);
        let size = bounds.size();
        let diag = Vec3::from_dvec3(size).length();
        let cell = if diag.is_finite() && diag > 0.0 {
            2.0 * diag / (indices.len() as f64).cbrt()
        } else {
            1.0
        };
        let pseudo_normals = oriented.then(|| compute_pseudo_normals(&vertices, &indices));
        Self {
            vertices,
            indices,
            bvh: std::sync::Arc::new(bvh),
            bounds,
            cell,
            pseudo_normals,
        }
    }

    /// The underlying `foundation` BVH.
    ///
    /// Every query of this backend traverses it through `DBvh::query_aabb`, whose stack
    /// grows. `DBvh::closest_hit` / `DBvh::any_hit` use a fixed 64-entry stack: avoid
    /// calling them directly on degenerate (very deep, > 64 level) trees.
    #[inline]
    pub fn bvh(&self) -> &DBvh {
        &self.bvh
    }

    /// Whether pseudo-normals (solid inside/outside classification) are available.
    #[inline]
    pub fn is_oriented(&self) -> bool {
        self.pseudo_normals.is_some()
    }

    #[inline]
    pub fn vertex_count(&self) -> usize {
        self.vertices.len()
    }

    /// Mesh bounds as `(min, max)`.
    #[inline]
    pub fn aabb(&self) -> (Vec3, Vec3) {
        (
            Vec3::from_dvec3(self.bounds.min),
            Vec3::from_dvec3(self.bounds.max),
        )
    }

    fn corners(&self, tri: u32) -> [Vec3; 3] {
        let [a, b, c] = self.indices[tri as usize];
        [
            self.vertices[a as usize],
            self.vertices[b as usize],
            self.vertices[c as usize],
        ]
    }

    fn candidates(&self, query: DAabb3, out: &mut Vec<usize>) {
        self.bvh.query_aabb(query, out);
        out.sort_unstable();
    }

    fn project_on_triangle(&self, tri: u32, p: Vec3) -> (Vec3, Feature) {
        let [a, b, c] = self.corners(tri);
        let cross = (b - a).cross(c - a);
        // `dclosest_point_triangle_with_feature` collapses the face projection to vertex
        // `a` when `|ab x ac|^2 <= 1e-24`, an absolute threshold. Below it, rescale tiny
        // but well-shaped triangles by an exact power of two; only triangles degenerate
        // relative to their own size (collinear or slivers) fall back to an edge.
        if cross.dot(cross) <= 1e-24 {
            let longest = (b - a).length().max((c - b).length()).max((a - c).length());
            if longest > 0.0 {
                let scale = (-longest.log2().floor()).exp2();
                let (sb, sc, sp) = ((b - a) * scale, (c - a) * scale, (p - a) * scale);
                let sx = sb.cross(sc);
                if sx.dot(sx) > 1e-24 && sp.x.is_finite() && sp.y.is_finite() && sp.z.is_finite() {
                    let (q, _, feature) = dclosest_point_triangle_with_feature(
                        sp.to_dvec3(),
                        DVec3::ZERO,
                        sb.to_dvec3(),
                        sc.to_dvec3(),
                    );
                    return (
                        a + Vec3::from_dvec3(q) * (1.0 / scale),
                        map_feature(feature),
                    );
                }
            }
            // Degenerate (collinear or sliver) triangle: project on its longest edge.
            let edges = [(a, b, 0, 0, 1), (b, c, 1, 1, 2), (c, a, 2, 2, 0)];
            let (s, e, eid, va, vb) = edges
                .into_iter()
                .max_by(|x, y| (x.1 - x.0).length().total_cmp(&(y.1 - y.0).length()))
                .unwrap_or((a, b, 0, 0, 1));
            let q = Vec3::from_dvec3(dclosest_point_on_segment(
                p.to_dvec3(),
                s.to_dvec3(),
                e.to_dvec3(),
            ));
            let feature = if q == s {
                Feature::Vertex(va)
            } else if q == e {
                Feature::Vertex(vb)
            } else {
                Feature::Edge(eid)
            };
            return (q, feature);
        }
        let (q, _, feature) = dclosest_point_triangle_with_feature(
            p.to_dvec3(),
            a.to_dvec3(),
            b.to_dvec3(),
            c.to_dvec3(),
        );
        (Vec3::from_dvec3(q), map_feature(feature))
    }

    /// Exact nearest triangle to `p` strictly closer than `max_dist`.
    /// `None` for an empty mesh or a non-finite query point (no finite distance exists).
    fn nearest(&self, p: Vec3, max_dist: f64) -> Option<Nearest> {
        if self.indices.is_empty() || !(p.x.is_finite() && p.y.is_finite() && p.z.is_finite()) {
            return None;
        }
        let to_bounds =
            Vec3::from_dvec3(p.to_dvec3() - closest_on_box(p.to_dvec3(), self.bounds)).length();
        let mut radius = (to_bounds + self.cell).max(f64::MIN_POSITIVE);
        let mut out = Vec::new();
        loop {
            if radius >= max_dist {
                radius = max_dist;
            }
            let half = DVec3::new(radius, radius, radius);
            let pd = p.to_dvec3();
            self.candidates(DAabb3::new(pd - half, pd + half), &mut out);
            let mut best: Option<Nearest> = None;
            for &tri in &out {
                let tri = tri as u32;
                let (point, feature) = self.project_on_triangle(tri, p);
                let distance = (p - point).length();
                if best.is_none_or(|b| distance < b.distance) {
                    best = Some(Nearest {
                        triangle: tri,
                        point,
                        distance,
                        feature,
                    });
                }
            }
            match best {
                // Every triangle closer than `d <= radius` overlaps the queried cube.
                Some(b) if b.distance <= radius => {
                    return (b.distance < max_dist).then_some(b);
                }
                // A candidate exists but further than the cube: one more exact pass.
                Some(b) if b.distance < max_dist => radius = b.distance,
                _ if radius >= max_dist => return None,
                _ => {
                    radius *= 2.0;
                    if !radius.is_finite() {
                        return self.nearest_brute_force(p, max_dist);
                    }
                }
            }
        }
    }

    fn nearest_brute_force(&self, p: Vec3, max_dist: f64) -> Option<Nearest> {
        let mut best: Option<Nearest> = None;
        for tri in 0..self.indices.len() as u32 {
            let (point, feature) = self.project_on_triangle(tri, p);
            let distance = (p - point).length();
            // An overflowing (non-finite) distance is never a valid nearest triangle.
            if distance.is_finite() && best.is_none_or(|b| distance < b.distance) {
                best = Some(Nearest {
                    triangle: tri,
                    point,
                    distance,
                    feature,
                });
            }
        }
        best.filter(|b| b.distance < max_dist)
    }

    fn classify(&self, p: Vec3, nearest: &Nearest) -> bool {
        let Some(pn) = &self.pseudo_normals else {
            return relative_eq_vec(nearest.point, p);
        };
        let normal = match nearest.feature {
            Feature::Face => {
                let [a, b, c] = self.corners(nearest.triangle);
                (b - a).cross(c - a)
            }
            Feature::Edge(i) => pn.edges[nearest.triangle as usize][i],
            Feature::Vertex(i) => pn.vertices[self.indices[nearest.triangle as usize][i] as usize],
        };
        (p - nearest.point).dot(normal) <= 0.0
    }

    fn to_hit(&self, p: Vec3, nearest: Nearest) -> PointProjectionHit {
        PointProjectionHit {
            point: nearest.point,
            distance: nearest.distance,
            is_inside: self.classify(p, &nearest),
            triangle_id: nearest.triangle,
        }
    }

    fn ray_triangle(&self, tri: u32, ray: DRay, culling: RayCulling) -> Option<f64> {
        let [a, b, c] = self.corners(tri);
        let n = (b - a).cross(c - a);
        let facing = n.to_dvec3().dot(ray.dir);
        let keep = match culling {
            RayCulling::TwoSided => true,
            RayCulling::IgnoreBackfaces => facing < 0.0,
            RayCulling::IgnoreFrontfaces => facing > 0.0,
        };
        if !keep {
            return None;
        }
        let t = dray_triangle(
            ray,
            DTriangle {
                a: a.to_dvec3(),
                b: b.to_dvec3(),
                c: c.to_dvec3(),
            },
        )?
        .0;
        Some(t)
    }

    /// Clips the ray to the (slightly padded) mesh bounds, returning `[t0, t1]`.
    fn clip_to_bounds(&self, ray: DRay, max_t: f64) -> Option<(f64, f64, f64)> {
        let size = Vec3::from_dvec3(self.bounds.size()).length();
        let pad = (size * 1e-9).max(1e-12);
        let min = self.bounds.min.to_array();
        let max = self.bounds.max.to_array();
        let o = ray.origin.to_array();
        let d = ray.dir.to_array();
        let (mut t0, mut t1) = (0.0_f64, max_t);
        for axis in 0..3 {
            let (lo, hi) = (min[axis] - pad, max[axis] + pad);
            if d[axis] == 0.0 {
                if o[axis] < lo || o[axis] > hi {
                    return None;
                }
            } else {
                let inv = 1.0 / d[axis];
                let (mut ta, mut tb) = ((lo - o[axis]) * inv, (hi - o[axis]) * inv);
                if ta > tb {
                    std::mem::swap(&mut ta, &mut tb);
                }
                t0 = t0.max(ta);
                t1 = t1.min(tb);
                if t0 > t1 {
                    return None;
                }
            }
        }
        Some((t0, t1, pad))
    }

    fn march_ray(&self, ray: DRay, max_t: f64, culling: RayCulling) -> Option<(u32, f64)> {
        let (t0, t1, pad) = self.clip_to_bounds(ray, max_t)?;
        let dir_len = Vec3::from_dvec3(ray.dir).length();
        let step = (self.cell / dir_len).max((t1 - t0) / 4096.0);
        let mut tested: HashSet<usize> = HashSet::new();
        let mut best: Option<(u32, f64)> = None;
        let mut out = Vec::new();
        let mut s = t0;
        loop {
            // Strict forward progress: far from the origin `s + step` can round back to `s`
            // (step below half an ulp of `s`); then cover the rest of the ray in one segment.
            let next = s + step;
            let e = if step.is_finite() && next > s && next < t1 {
                next
            } else {
                t1
            };
            let (ps, pe) = (ray.at(s), ray.at(e));
            let padv = DVec3::new(pad, pad, pad);
            self.candidates(DAabb3::new(ps.min(pe) - padv, ps.max(pe) + padv), &mut out);
            for &tri in &out {
                if !tested.insert(tri) {
                    continue;
                }
                if let Some(t) = self.ray_triangle(tri as u32, ray, culling)
                    && t < max_t
                    && best.is_none_or(|(_, bt)| t < bt)
                {
                    best = Some((tri as u32, t));
                }
            }
            if let Some((_, bt)) = best
                && bt <= e
            {
                return best;
            }
            if e >= t1 {
                return best;
            }
            s = e;
        }
    }
}

/// `foundation` and `parry3d` both number edges ab = 0, bc = 1, ca = 2.
fn map_feature(feature: TriFeature) -> Feature {
    match feature {
        TriFeature::Vertex(i) => Feature::Vertex(i),
        TriFeature::Edge(i) => Feature::Edge(i),
        TriFeature::Face => Feature::Face,
    }
}

fn closest_on_box(p: DVec3, b: DAabb3) -> DVec3 {
    if b.is_empty() {
        return p;
    }
    p.max(b.min).min(b.max)
}

fn compute_pseudo_normals(vertices: &[Vec3], indices: &[[u32; 3]]) -> PseudoNormals {
    let mut vertex_normals = vec![Vec3::default(); vertices.len()];
    let mut edge_sums: HashMap<(u32, u32), Vec3> = HashMap::new();
    let sorted = |a: u32, b: u32| (a.min(b), a.max(b));
    for idx in indices {
        let [a, b, c] = idx.map(|i| vertices[i as usize]);
        let scaled = (b - a).cross(c - a);
        let len = scaled.length();
        if !(len.is_finite() && len > 0.0) {
            continue;
        }
        let n = scaled * (1.0 / len);
        let angles = [
            angle_between(b - a, c - a),
            angle_between(a - b, c - b),
            angle_between(b - c, a - c),
        ];
        for k in 0..3 {
            let v = idx[k] as usize;
            vertex_normals[v] = vertex_normals[v] + n * angles[k];
        }
        for (u, v) in [(idx[0], idx[1]), (idx[1], idx[2]), (idx[2], idx[0])] {
            let entry = edge_sums.entry(sorted(u, v)).or_default();
            *entry = *entry + n;
        }
    }
    let edges = indices
        .iter()
        .map(|idx| {
            [(idx[0], idx[1]), (idx[1], idx[2]), (idx[2], idx[0])]
                .map(|(u, v)| edge_sums.get(&sorted(u, v)).copied().unwrap_or_default())
        })
        .collect();
    PseudoNormals {
        vertices: vertex_normals,
        edges,
    }
}

impl MeshSpatialBackend for FoundationBvhSpatialBackend {
    fn kind(&self) -> SpatialBackendKind {
        SpatialBackendKind::FoundationBvh
    }

    fn triangle_count(&self) -> usize {
        self.indices.len()
    }

    fn project_point(&self, point: Vec3, _solid: bool) -> PointProjectionHit {
        match self.nearest(point, f64::INFINITY) {
            Some(n) => self.to_hit(point, n),
            // Non-finite query point (no finite distance exists) or empty mesh.
            None => PointProjectionHit {
                point,
                distance: f64::NAN,
                is_inside: false,
                triangle_id: 0,
            },
        }
    }

    fn project_point_with_max_dist(
        &self,
        point: Vec3,
        _solid: bool,
        max_dist: f64,
    ) -> Option<PointProjectionHit> {
        if !max_dist.is_finite() || max_dist < 0.0 {
            return None;
        }
        let n = self.nearest(point, max_dist)?;
        Some(self.to_hit(point, n))
    }

    fn contains_point(&self, point: Vec3) -> bool {
        self.nearest(point, f64::INFINITY)
            .is_some_and(|n| self.classify(point, &n))
    }

    fn cast_ray(
        &self,
        origin: Vec3,
        dir: Vec3,
        max_toi: f64,
        _solid: bool,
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
        if dir.dot(dir) <= 1e-24 {
            return None;
        }
        let max_t = if max_toi.is_finite() {
            max_toi
        } else {
            f64::INFINITY
        };
        let ray = DRay::new(origin.to_dvec3(), dir.to_dvec3());
        let (tri, toi) = self.march_ray(ray, max_t, culling)?;
        let [a, b, c] = self.corners(tri);
        let n = (b - a).cross(c - a).normalized();
        // Like `parry3d`, report the normal on the ray origin's side of the triangle.
        let normal = if (origin - a).dot(n) < 0.0 { -n } else { n };
        Some(RayIntersectionHit {
            time_of_impact: toi,
            point: origin + dir * toi,
            normal,
            triangle_id: tri,
        })
    }

    fn query_aabb(&self, min: Vec3, max: Vec3) -> Vec<u32> {
        let mut out = Vec::new();
        self.candidates(DAabb3::new(min.to_dvec3(), max.to_dvec3()), &mut out);
        out.dedup();
        out.into_iter().map(|i| i as u32).collect()
    }
}
