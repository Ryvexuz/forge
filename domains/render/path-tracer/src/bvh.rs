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

#[derive(Debug, Clone, Copy)]
struct FastTri {
    v0: Vec3,
    e1: Vec3,
    e2: Vec3,
    orig_idx: u32,
}

#[derive(Debug, Clone, Copy)]
struct BvhNode {
    bounds: Aabb,
    right_or_start: u32,
    count: u32,
}

#[derive(Debug, Clone, Copy)]
struct PrimInfo {
    bounds: Aabb,
    centroid: Vec3,
    idx: u32,
}

#[derive(Debug, Clone, Copy)]
struct SahBin {
    bounds: Aabb,
    count: u32,
}

impl Default for SahBin {
    fn default() -> Self {
        Self {
            bounds: Aabb::EMPTY,
            count: 0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Bvh {
    triangles: Vec<Triangle>,
    leaf_tris: Vec<FastTri>,
    nodes: Vec<BvhNode>,
}

const LEAF_CAP: usize = 4;
const SAH_BINS: usize = 12;
const MAX_DEPTH: usize = 60;

#[inline(always)]
fn intersect_fast_tri(tri: &FastTri, ray: &Ray, t_max: f64) -> Option<(f64, f64, f64)> {
    let pvec = ray.dir.cross(tri.e2);
    let det = tri.e1.dot(pvec);
    if det.abs() < 1e-14 {
        return None;
    }
    let inv_det = 1.0 / det;
    let tvec = ray.origin - tri.v0;
    let u = tvec.dot(pvec) * inv_det;
    let eps = -1e-11;
    if u < eps || u > 1.0 - eps {
        return None;
    }
    let qvec = tvec.cross(tri.e1);
    let v = ray.dir.dot(qvec) * inv_det;
    if v < eps || u + v > 1.0 - eps {
        return None;
    }
    let t = tri.e2.dot(qvec) * inv_det;
    if t < ray.t_min || t > t_max || !t.is_finite() {
        return None;
    }
    Some((t, u, v))
}

#[inline]
fn finalize_hit(tri: &Triangle, tri_idx: usize, ray: &Ray, t: f64, u: f64, v: f64) -> Option<Hit> {
    let e1 = tri.v[1] - tri.v[0];
    let e2 = tri.v[2] - tri.v[0];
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

impl Bvh {
    pub fn build(triangles: Vec<Triangle>, max_triangles: usize, coord_abs_max: f64) -> Result<Self, BvhError> {
        if triangles.is_empty() {
            return Err(BvhError::EmptyGeometry);
        }
        if triangles.len() > max_triangles || u32::try_from(triangles.len()).is_err() {
            return Err(BvhError::TriangleCapExceeded);
        }
        let mut prims = Vec::with_capacity(triangles.len());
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
            let bounds = tri.bounds();
            prims.push(PrimInfo {
                bounds,
                centroid: bounds.centroid(),
                idx: i as u32,
            });
        }
        let mut nodes = Vec::with_capacity(triangles.len() * 2);
        Self::build_node(&mut prims, 0, triangles.len(), 0, &mut nodes);
        let leaf_tris: Vec<FastTri> = prims
            .into_iter()
            .map(|p| {
                let tri = &triangles[p.idx as usize];
                FastTri {
                    v0: tri.v[0],
                    e1: tri.v[1] - tri.v[0],
                    e2: tri.v[2] - tri.v[0],
                    orig_idx: p.idx,
                }
            })
            .collect();
        Ok(Self {
            triangles,
            leaf_tris,
            nodes,
        })
    }

    fn build_node(
        prims: &mut [PrimInfo],
        start: usize,
        end: usize,
        depth: usize,
        nodes: &mut Vec<BvhNode>,
    ) -> usize {
        let mut bounds = Aabb::EMPTY;
        let mut cent_bounds = Aabb::EMPTY;
        for p in &prims[start..end] {
            bounds = bounds.union(p.bounds);
            cent_bounds.expand_point(p.centroid);
        }
        let count = end - start;
        let node_idx = nodes.len();
        if count <= LEAF_CAP || depth >= MAX_DEPTH {
            nodes.push(BvhNode {
                bounds,
                right_or_start: start as u32,
                count: count as u32,
            });
            return node_idx;
        }
        let axis = cent_bounds.longest_axis();
        let c_min = cent_bounds.min.get(axis);
        let c_max = cent_bounds.max.get(axis);
        let extent = c_max - c_min;

        let mid = if extent > 1e-12 && count > LEAF_CAP * 2 {
            let scale = (SAH_BINS as f64) / extent;
            let mut bins = [SahBin::default(); SAH_BINS];
            for p in &prims[start..end] {
                let b = (((p.centroid.get(axis) - c_min) * scale).floor() as usize).min(SAH_BINS - 1);
                bins[b].count += 1;
                bins[b].bounds = bins[b].bounds.union(p.bounds);
            }
            let mut left_area = [0.0_f64; SAH_BINS - 1];
            let mut left_count = [0_u32; SAH_BINS - 1];
            let mut lb = Aabb::EMPTY;
            let mut lc = 0_u32;
            for i in 0..(SAH_BINS - 1) {
                lb = lb.union(bins[i].bounds);
                lc += bins[i].count;
                left_area[i] = lb.surface_area();
                left_count[i] = lc;
            }
            let mut rb = Aabb::EMPTY;
            let mut rc = 0_u32;
            let mut best_cost = f64::INFINITY;
            let mut best_split = 0_usize;
            for i in (1..SAH_BINS).rev() {
                rb = rb.union(bins[i].bounds);
                rc += bins[i].count;
                let lcnt = left_count[i - 1];
                if lcnt == 0 || rc == 0 {
                    continue;
                }
                let cost = left_area[i - 1] * f64::from(lcnt) + rb.surface_area() * f64::from(rc);
                if cost < best_cost {
                    best_cost = cost;
                    best_split = i;
                }
            }
            if best_split > 0 {
                let slice = &mut prims[start..end];
                let mut i = 0_usize;
                let mut j = slice.len();
                while i < j {
                    let b = (((slice[i].centroid.get(axis) - c_min) * scale).floor() as usize)
                        .min(SAH_BINS - 1);
                    if b < best_split {
                        i += 1;
                    } else {
                        j -= 1;
                        slice.swap(i, j);
                    }
                }
                if i == 0 || i == count {
                    start + count / 2
                } else {
                    start + i
                }
            } else {
                start + count / 2
            }
        } else {
            let mid_local = count / 2;
            prims[start..end].select_nth_unstable_by(mid_local, |a, b| {
                a.centroid
                    .get(axis)
                    .total_cmp(&b.centroid.get(axis))
                    .then_with(|| a.idx.cmp(&b.idx))
            });
            start + mid_local
        };

        nodes.push(BvhNode {
            bounds,
            right_or_start: 0,
            count: 0,
        });
        let _left = Self::build_node(prims, start, mid, depth + 1, nodes);
        let right = Self::build_node(prims, mid, end, depth + 1, nodes);
        nodes[node_idx].right_or_start = right as u32;
        node_idx
    }

    #[must_use]
    pub fn triangles(&self) -> &[Triangle] {
        &self.triangles
    }

    #[must_use]
    pub fn intersect(&self, ray: &Ray) -> Option<Hit> {
        let inv_dir = Vec3::new(1.0 / ray.dir.x, 1.0 / ray.dir.y, 1.0 / ray.dir.z);
        let all_finite = inv_dir.x.is_finite() && inv_dir.y.is_finite() && inv_dir.z.is_finite();
        let hit_box = |b: &Aabb, t_max: f64| -> Option<f64> {
            if all_finite {
                b.hit_finite(ray.origin, inv_dir, ray.t_min, t_max)
            } else {
                b.hit(ray.origin, inv_dir, ray.t_min, t_max)
            }
        };

        let mut t_max = ray.t_max;
        hit_box(&self.nodes[0].bounds, t_max)?;

        let mut best: Option<(f64, f64, f64, usize)> = None;
        let mut stack = [(0_u32, 0.0_f64); 96];
        let mut sp = 0_usize;
        let mut cur = 0_usize;

        loop {
            let node = &self.nodes[cur];
            if node.count > 0 {
                let start = node.right_or_start as usize;
                let end = start + node.count as usize;
                for ft in &self.leaf_tris[start..end] {
                    if let Some((t, u, v)) = intersect_fast_tri(ft, ray, t_max) {
                        let tri_idx = ft.orig_idx as usize;
                        let replace = match best {
                            None => true,
                            Some((prev_t, _, _, prev_idx)) => {
                                t < prev_t - 1e-12
                                    || ((t - prev_t).abs() <= 1e-12 && tri_idx < prev_idx)
                            }
                        };
                        if replace {
                            t_max = t + 1e-12;
                            best = Some((t, u, v, tri_idx));
                        }
                    }
                }
            } else {
                let left = cur + 1;
                let right = node.right_or_start as usize;
                let tl = hit_box(&self.nodes[left].bounds, t_max);
                let tr = hit_box(&self.nodes[right].bounds, t_max);
                match (tl, tr) {
                    (Some(dl), Some(dr)) => {
                        if dl <= dr {
                            if sp < stack.len() {
                                stack[sp] = (right as u32, dr);
                                sp += 1;
                            }
                            cur = left;
                            continue;
                        }
                        if sp < stack.len() {
                            stack[sp] = (left as u32, dl);
                            sp += 1;
                        }
                        cur = right;
                        continue;
                    }
                    (Some(_), None) => {
                        cur = left;
                        continue;
                    }
                    (None, Some(_)) => {
                        cur = right;
                        continue;
                    }
                    (None, None) => {}
                }
            }

            loop {
                if sp == 0 {
                    let (t, u, v, tri_idx) = best?;
                    return finalize_hit(&self.triangles[tri_idx], tri_idx, ray, t, u, v);
                }
                sp -= 1;
                let (next_idx, next_t) = stack[sp];
                if next_t <= t_max {
                    cur = next_idx as usize;
                    break;
                }
            }
        }
    }

    /// Returns `true` as soon as any triangle intersects `ray` within `[ray.t_min, ray.t_max]`.
    #[must_use]
    pub fn any_hit(&self, ray: &Ray) -> bool {
        let inv_dir = Vec3::new(1.0 / ray.dir.x, 1.0 / ray.dir.y, 1.0 / ray.dir.z);
        let all_finite = inv_dir.x.is_finite() && inv_dir.y.is_finite() && inv_dir.z.is_finite();
        let hit_box = |b: &Aabb| -> Option<f64> {
            if all_finite {
                b.hit_finite(ray.origin, inv_dir, ray.t_min, ray.t_max)
            } else {
                b.hit(ray.origin, inv_dir, ray.t_min, ray.t_max)
            }
        };

        if hit_box(&self.nodes[0].bounds).is_none() {
            return false;
        }

        let mut stack = [0_u32; 96];
        let mut sp = 0_usize;
        let mut cur = 0_usize;

        loop {
            let node = &self.nodes[cur];
            if node.count > 0 {
                let start = node.right_or_start as usize;
                let end = start + node.count as usize;
                for ft in &self.leaf_tris[start..end] {
                    if intersect_fast_tri(ft, ray, ray.t_max).is_some() {
                        return true;
                    }
                }
            } else {
                let left = cur + 1;
                let right = node.right_or_start as usize;
                let tl = hit_box(&self.nodes[left].bounds);
                let tr = hit_box(&self.nodes[right].bounds);
                match (tl, tr) {
                    (Some(dl), Some(dr)) => {
                        if dl <= dr {
                            if sp < stack.len() {
                                stack[sp] = right as u32;
                                sp += 1;
                            }
                            cur = left;
                            continue;
                        }
                        if sp < stack.len() {
                            stack[sp] = left as u32;
                            sp += 1;
                        }
                        cur = right;
                        continue;
                    }
                    (Some(_), None) => {
                        cur = left;
                        continue;
                    }
                    (None, Some(_)) => {
                        cur = right;
                        continue;
                    }
                    (None, None) => {}
                }
            }

            if sp == 0 {
                return false;
            }
            sp -= 1;
            cur = stack[sp] as usize;
        }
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
