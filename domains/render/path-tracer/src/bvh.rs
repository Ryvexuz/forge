//! Bounded BVH construction and Möller–Trumbore ray-triangle intersection + brute-force oracle.

use std::fmt;

use crate::math::{Aabb, Ray, Vec3, Vec3Ext};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Triangle {
    pub v: [Vec3; 3],
    pub n: [Vec3; 3],
    pub material_id: u32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hit {
    pub t: f64,
    pub pos: Vec3,
    pub geom_normal: Vec3,
    pub shading_normal: Vec3,
    pub material_id: u32,
    pub tri_idx: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BvhError {
    EmptyGeometry,
    TriangleCapExceeded,
    NonFiniteVertex,
    OutOfBandCoordinate,
    DegenerateTriangle(usize),
}

impl fmt::Display for BvhError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyGeometry => write!(f, "scene contains zero triangles"),
            Self::TriangleCapExceeded => write!(f, "triangle count exceeds configured max_triangles"),
            Self::NonFiniteVertex => write!(f, "triangle vertex or normal is NaN/Inf"),
            Self::OutOfBandCoordinate => write!(f, "triangle coordinate exceeds coord_abs_max"),
            Self::DegenerateTriangle(i) => write!(f, "degenerate zero-area triangle at index {i}"),
        }
    }
}

impl std::error::Error for BvhError {}

impl Triangle {
    pub fn from_vertices_flat(
        v0: Vec3,
        v1: Vec3,
        v2: Vec3,
        material_id: u32,
        coord_abs_max: f64,
    ) -> Result<Self, BvhError> {
        for v in [v0, v1, v2] {
            if !v.is_finite() {
                return Err(BvhError::NonFiniteVertex);
            }
            if v.x.abs() > coord_abs_max || v.y.abs() > coord_abs_max || v.z.abs() > coord_abs_max {
                return Err(BvhError::OutOfBandCoordinate);
            }
        }
        let gn = (v1 - v0).cross(v2 - v0).normalize_checked().ok_or(BvhError::DegenerateTriangle(0))?;
        Ok(Self {
            v: [v0, v1, v2],
            n: [gn, gn, gn],
            material_id,
        })
    }

    #[must_use]
    pub fn bounds(&self) -> Aabb {
        let mut b = Aabb::EMPTY;
        b.expand_point(self.v[0]);
        b.expand_point(self.v[1]);
        b.expand_point(self.v[2]);
        b
    }

    #[must_use]
    pub fn area(&self) -> f64 {
        0.5 * (self.v[1] - self.v[0]).cross(self.v[2] - self.v[0]).length()
    }
}

#[inline]
#[must_use]
pub fn intersect_triangle(tri: &Triangle, tri_idx: usize, ray: &Ray, t_max: f64) -> Option<Hit> {
    let e1 = tri.v[1] - tri.v[0];
    let e2 = tri.v[2] - tri.v[0];
    let pvec = ray.dir.cross(e2);
    let det = e1.dot(pvec);
    // Double-sided water-tight threshold; handles grazing angles down to |det| > 1e-14.
    if det.abs() < 1e-14 {
        return None;
    }
    let inv_det = 1.0 / det;
    let tvec = ray.origin - tri.v[0];
    let u = tvec.dot(pvec) * inv_det;
    let eps = -1e-11;
    if u < eps || u > 1.0 - eps {
        return None;
    }
    let qvec = tvec.cross(e1);
    let v = ray.dir.dot(qvec) * inv_det;
    if v < eps || u + v > 1.0 - eps {
        return None;
    }
    let t = e2.dot(qvec) * inv_det;
    if t < ray.t_min || t > t_max || !t.is_finite() {
        return None;
    }
    let u_clamped = u.clamp(0.0, 1.0);
    let v_clamped = v.clamp(0.0, 1.0 - u_clamped);
    let w = (1.0 - u_clamped - v_clamped).max(0.0);
    let mut gn = e1.cross(e2).normalize_checked()?;
    let mut sn = (tri.n[0] * w + tri.n[1] * u_clamped + tri.n[2] * v_clamped)
        .normalize_checked()
        .unwrap_or(gn);
    if gn.dot(ray.dir) > 0.0 {
        gn = -gn;
    }
    if sn.dot(gn) < 0.0 {
        sn = -sn;
    }
    Some(Hit {
        t,
        pos: ray.at(t),
        geom_normal: gn,
        shading_normal: sn,
        material_id: tri.material_id,
        tri_idx,
    })
}

#[derive(Debug, Clone)]
enum BvhKind {
    Leaf { start: usize, count: usize },
    Interior { left: usize, right: usize },
}

#[derive(Debug, Clone)]
struct BvhNode {
    bounds: Aabb,
    kind: BvhKind,
}

#[derive(Debug, Clone)]
pub struct Bvh {
    triangles: Vec<Triangle>,
    indices: Vec<usize>,
    nodes: Vec<BvhNode>,
}

const LEAF_CAP: usize = 4;

impl Bvh {
    pub fn build(triangles: Vec<Triangle>, max_triangles: usize, coord_abs_max: f64) -> Result<Self, BvhError> {
        if triangles.is_empty() {
            return Err(BvhError::EmptyGeometry);
        }
        if triangles.len() > max_triangles {
            return Err(BvhError::TriangleCapExceeded);
        }
        for (i, tri) in triangles.iter().enumerate() {
            for p in tri.v {
                if !p.is_finite() {
                    return Err(BvhError::NonFiniteVertex);
                }
                if p.x.abs() > coord_abs_max || p.y.abs() > coord_abs_max || p.z.abs() > coord_abs_max {
                    return Err(BvhError::OutOfBandCoordinate);
                }
            }
            for n in tri.n {
                if !n.is_finite() || n.length_sq() < 1e-24 {
                    return Err(BvhError::NonFiniteVertex);
                }
            }
            if tri.area() <= 1e-20 {
                return Err(BvhError::DegenerateTriangle(i));
            }
        }
        let mut indices: Vec<usize> = (0..triangles.len()).collect();
        let mut nodes = Vec::with_capacity(triangles.len() * 2);
        Self::build_node(&triangles, &mut indices, 0, triangles.len(), &mut nodes);
        Ok(Self {
            triangles,
            indices,
            nodes,
        })
    }

    fn build_node(
        triangles: &[Triangle],
        indices: &mut [usize],
        start: usize,
        end: usize,
        nodes: &mut Vec<BvhNode>,
    ) -> usize {
        let mut bounds = Aabb::EMPTY;
        let mut cent_bounds = Aabb::EMPTY;
        for &idx in &indices[start..end] {
            let b = triangles[idx].bounds();
            bounds = bounds.union(b);
            cent_bounds.expand_point(b.centroid());
        }
        let count = end - start;
        let node_idx = nodes.len();
        if count <= LEAF_CAP {
            nodes.push(BvhNode {
                bounds,
                kind: BvhKind::Leaf { start, count },
            });
            return node_idx;
        }
        let axis = cent_bounds.longest_axis();
        let mid_slice = &mut indices[start..end];
        let mid_local = count / 2;
        mid_slice.select_nth_unstable_by(mid_local, |&a, &b| {
            let ca = triangles[a].bounds().centroid().get(axis);
            let cb = triangles[b].bounds().centroid().get(axis);
            ca.total_cmp(&cb).then_with(|| a.cmp(&b))
        });
        nodes.push(BvhNode {
            bounds,
            kind: BvhKind::Leaf { start: 0, count: 0 },
        });
        let left = Self::build_node(triangles, indices, start, start + mid_local, nodes);
        let right = Self::build_node(triangles, indices, start + mid_local, end, nodes);
        nodes[node_idx].kind = BvhKind::Interior { left, right };
        node_idx
    }

    #[must_use]
    pub fn triangles(&self) -> &[Triangle] {
        &self.triangles
    }

    #[must_use]
    pub fn intersect(&self, ray: &Ray) -> Option<Hit> {
        let inv_dir = Vec3::new(1.0 / ray.dir.x, 1.0 / ray.dir.y, 1.0 / ray.dir.z);
        let mut best: Option<Hit> = None;
        let mut t_max = ray.t_max;
        let mut stack = [0_usize; 96];
        let mut sp = 0_usize;
        self.nodes[0].bounds.hit(ray.origin, inv_dir, ray.t_min, t_max)?;
        stack[sp] = 0;
        sp += 1;

        while sp > 0 {
            sp -= 1;
            let node = &self.nodes[stack[sp]];
            if node.bounds.hit(ray.origin, inv_dir, ray.t_min, t_max).is_none() {
                continue;
            }
            match node.kind {
                BvhKind::Leaf { start, count } => {
                    for &tri_idx in &self.indices[start..start + count] {
                        if let Some(hit) = intersect_triangle(&self.triangles[tri_idx], tri_idx, ray, t_max) {
                            let replace = match best {
                                None => true,
                                Some(prev) => {
                                    hit.t < prev.t - 1e-12
                                        || ((hit.t - prev.t).abs() <= 1e-12 && hit.tri_idx < prev.tri_idx)
                                }
                            };
                            if replace {
                                t_max = hit.t + 1e-12;
                                best = Some(hit);
                            }
                        }
                    }
                }
                BvhKind::Interior { left, right } => {
                    let tl = self.nodes[left].bounds.hit(ray.origin, inv_dir, ray.t_min, t_max);
                    let tr = self.nodes[right].bounds.hit(ray.origin, inv_dir, ray.t_min, t_max);
                    match (tl, tr) {
                        (Some(dl), Some(dr)) => {
                            if dl <= dr {
                                if sp + 2 < stack.len() {
                                    stack[sp] = right;
                                    stack[sp + 1] = left;
                                    sp += 2;
                                }
                            } else if sp + 2 < stack.len() {
                                stack[sp] = left;
                                stack[sp + 1] = right;
                                sp += 2;
                            }
                        }
                        (Some(_), None) => {
                            if sp < stack.len() {
                                stack[sp] = left;
                                sp += 1;
                            }
                        }
                        (None, Some(_)) => {
                            if sp < stack.len() {
                                stack[sp] = right;
                                sp += 1;
                            }
                        }
                        (None, None) => {}
                    }
                }
            }
        }
        best
    }
}

/// Independent brute-force linear primitive scan oracle.
#[must_use]
pub fn intersect_bruteforce(triangles: &[Triangle], ray: &Ray) -> Option<Hit> {
    let mut best: Option<Hit> = None;
    let mut t_max = ray.t_max;
    for (tri_idx, tri) in triangles.iter().enumerate() {
        if let Some(hit) = intersect_triangle(tri, tri_idx, ray, t_max) {
            let replace = match best {
                None => true,
                Some(prev) => {
                    hit.t < prev.t - 1e-12
                        || ((hit.t - prev.t).abs() <= 1e-12 && hit.tri_idx < prev.tri_idx)
                }
            };
            if replace {
                t_max = hit.t + 1e-12;
                best = Some(hit);
            }
        }
    }
    best
}
