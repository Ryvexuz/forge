//! Compact `f32`-backed binned SAH BVH (`StudioBvh`) for triangles and tapered hair segments,
//! preserving unflipped outward `raw_normal` alongside ray-facing `geom_normal` on `RichHit`.

use std::fmt;

use crate::hair::{CompactHairSegment, intersect_hair_segment};
use crate::math::{Aabb, Ray, Vec3, Vec3Ext};

const LEAF_CAP: usize = 4;
const SAH_BINS: usize = 12;
const MAX_BVH_DEPTH: usize = 60;
const HAIR_TAG: u32 = 0x8000_0000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StudioBvhError {
    EmptyGeometry,
    NonFiniteVertex,
    OutOfBandCoordinate,
    DegenerateTriangle(usize),
    InvalidHairSegment(usize),
    TooManyPrimitives,
}

impl fmt::Display for StudioBvhError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyGeometry => write!(f, "studio scene contains zero triangles and zero hair segments"),
            Self::NonFiniteVertex => write!(f, "geometry contains NaN or Inf vertex/attribute"),
            Self::OutOfBandCoordinate => write!(f, "geometry coordinate exceeds coord_abs_max"),
            Self::DegenerateTriangle(i) => write!(f, "degenerate zero-area triangle at index {i}"),
            Self::InvalidHairSegment(i) => write!(f, "invalid hair segment at index {i}"),
            Self::TooManyPrimitives => write!(f, "primitive count exceeds 31-bit index limit"),
        }
    }
}

impl std::error::Error for StudioBvhError {}

/// Compact `f32`-backed triangle with per-vertex normals, UVs, tangents, material ID,
/// and `sss_group_id` (`0` = non-SSS, `> 0` = isolated subsurface scattering group).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompactTriangle {
    pub v: [[f32; 3]; 3],
    pub n: [[f32; 3]; 3],
    pub uv: [[f32; 2]; 3],
    pub tangent: [[f32; 4]; 3],
    pub material_id: u32,
    pub sss_group_id: u32,
}

impl CompactTriangle {
    pub fn from_vertices_flat(
        v0: [f32; 3],
        v1: [f32; 3],
        v2: [f32; 3],
        material_id: u32,
        sss_group_id: u32,
    ) -> Result<Self, StudioBvhError> {
        let p0 = Vec3::new(f64::from(v0[0]), f64::from(v0[1]), f64::from(v0[2]));
        let p1 = Vec3::new(f64::from(v1[0]), f64::from(v1[1]), f64::from(v1[2]));
        let p2 = Vec3::new(f64::from(v2[0]), f64::from(v2[1]), f64::from(v2[2]));
        if !p0.is_finite() || !p1.is_finite() || !p2.is_finite() {
            return Err(StudioBvhError::NonFiniteVertex);
        }
        let gn = (p1 - p0)
            .cross(p2 - p0)
            .normalize_checked()
            .ok_or(StudioBvhError::DegenerateTriangle(0))?;
        let n = [gn.x as f32, gn.y as f32, gn.z as f32];
        Ok(Self {
            v: [v0, v1, v2],
            n: [n, n, n],
            uv: [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
            tangent: [[1.0, 0.0, 0.0, 1.0]; 3],
            material_id,
            sss_group_id,
        })
    }

    #[inline]
    #[must_use]
    pub fn bounds32(&self) -> Aabb32 {
        let mut b = Aabb32::EMPTY;
        b.expand_point(self.v[0]);
        b.expand_point(self.v[1]);
        b.expand_point(self.v[2]);
        b
    }

    #[inline]
    #[must_use]
    pub fn area(&self) -> f64 {
        let p0 = Vec3::new(f64::from(self.v[0][0]), f64::from(self.v[0][1]), f64::from(self.v[0][2]));
        let p1 = Vec3::new(f64::from(self.v[1][0]), f64::from(self.v[1][1]), f64::from(self.v[1][2]));
        let p2 = Vec3::new(f64::from(self.v[2][0]), f64::from(self.v[2][1]), f64::from(self.v[2][2]));
        0.5 * (p1 - p0).cross(p2 - p0).length()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RichHitKind {
    Triangle {
        tri_idx: u32,
    },
    Hair {
        seg_idx: u32,
        strand_id: u32,
    },
}

/// Full geometric & surface hit record preserving both unflipped outward `raw_normal`
/// (required for SSS entry/exit and dielectric Fresnel refraction) and ray-facing normals.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RichHit {
    pub t: f64,
    pub pos: Vec3,
    /// Unflipped outward geometric normal (counter-clockwise triangle winding or capsule radial).
    pub raw_normal: Vec3,
    /// Ray-facing geometric normal (`raw_normal.dot(ray.dir) <= 0`).
    pub geom_normal: Vec3,
    /// Unflipped interpolated shading normal aligned to `raw_normal` hemisphere.
    pub raw_shading_normal: Vec3,
    /// Ray-facing interpolated shading normal aligned to `geom_normal` hemisphere.
    pub shading_normal: Vec3,
    pub uv: [f32; 2],
    pub tangent: [f32; 4],
    pub hair_tangent: Vec3,
    pub strand_u: f32,
    pub material_id: u32,
    pub sss_group_id: u32,
    pub front_face: bool,
    pub kind: RichHitKind,
}

#[inline(always)]
fn intersect_compact_triangle_t(
    tri: &CompactTriangle,
    ray: &Ray,
    t_max: f64,
) -> Option<(f64, f64, f64)> {
    let v0 = Vec3::new(f64::from(tri.v[0][0]), f64::from(tri.v[0][1]), f64::from(tri.v[0][2]));
    let v1 = Vec3::new(f64::from(tri.v[1][0]), f64::from(tri.v[1][1]), f64::from(tri.v[1][2]));
    let v2 = Vec3::new(f64::from(tri.v[2][0]), f64::from(tri.v[2][1]), f64::from(tri.v[2][2]));

    let e1 = v1 - v0;
    let e2 = v2 - v0;
    let pvec = ray.dir.cross(e2);
    let det = e1.dot(pvec);
    if det.abs() < 1e-14 {
        return None;
    }
    let inv_det = 1.0 / det;
    let tvec = ray.origin - v0;
    let u = tvec.dot(pvec) * inv_det;
    let eps = -1e-7;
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
    Some((t, u, v))
}

#[inline]
fn finalize_compact_triangle_hit(
    tri: &CompactTriangle,
    tri_idx: u32,
    ray: &Ray,
    t: f64,
    u: f64,
    v: f64,
) -> Option<RichHit> {
    let v0 = Vec3::new(f64::from(tri.v[0][0]), f64::from(tri.v[0][1]), f64::from(tri.v[0][2]));
    let v1 = Vec3::new(f64::from(tri.v[1][0]), f64::from(tri.v[1][1]), f64::from(tri.v[1][2]));
    let v2 = Vec3::new(f64::from(tri.v[2][0]), f64::from(tri.v[2][1]), f64::from(tri.v[2][2]));
    let e1 = v1 - v0;
    let e2 = v2 - v0;

    let u_c = u.clamp(0.0, 1.0);
    let v_c = v.clamp(0.0, 1.0 - u_c);
    let w_c = (1.0 - u_c - v_c).max(0.0);

    let raw_normal = e1.cross(e2).normalize_checked()?;
    let front_face = raw_normal.dot(ray.dir) < 0.0;
    let geom_normal = if front_face { raw_normal } else { -raw_normal };

    let n0 = Vec3::new(f64::from(tri.n[0][0]), f64::from(tri.n[0][1]), f64::from(tri.n[0][2]));
    let n1 = Vec3::new(f64::from(tri.n[1][0]), f64::from(tri.n[1][1]), f64::from(tri.n[1][2]));
    let n2 = Vec3::new(f64::from(tri.n[2][0]), f64::from(tri.n[2][1]), f64::from(tri.n[2][2]));
    let mut raw_sn = (n0 * w_c + n1 * u_c + n2 * v_c)
        .normalize_checked()
        .unwrap_or(raw_normal);
    if raw_sn.dot(raw_normal) < 0.0 {
        raw_sn = -raw_sn;
    }
    let shading_normal = if front_face { raw_sn } else { -raw_sn };

    let uv_u = (tri.uv[0][0] as f64) * w_c + (tri.uv[1][0] as f64) * u_c + (tri.uv[2][0] as f64) * v_c;
    let uv_v = (tri.uv[0][1] as f64) * w_c + (tri.uv[1][1] as f64) * u_c + (tri.uv[2][1] as f64) * v_c;

    let tx = (tri.tangent[0][0] as f64) * w_c
        + (tri.tangent[1][0] as f64) * u_c
        + (tri.tangent[2][0] as f64) * v_c;
    let ty = (tri.tangent[0][1] as f64) * w_c
        + (tri.tangent[1][1] as f64) * u_c
        + (tri.tangent[2][1] as f64) * v_c;
    let tz = (tri.tangent[0][2] as f64) * w_c
        + (tri.tangent[1][2] as f64) * u_c
        + (tri.tangent[2][2] as f64) * v_c;
    let tlen = (tx * tx + ty * ty + tz * tz).sqrt();
    let tangent = if tlen > 1e-12 && tlen.is_finite() {
        let inv = 1.0 / tlen;
        [
            (tx * inv) as f32,
            (ty * inv) as f32,
            (tz * inv) as f32,
            if tri.tangent[0][3] < 0.0 { -1.0 } else { 1.0 },
        ]
    } else {
        [1.0, 0.0, 0.0, 1.0]
    };

    Some(RichHit {
        t,
        pos: ray.at(t),
        raw_normal,
        geom_normal,
        raw_shading_normal: raw_sn,
        shading_normal,
        uv: [uv_u as f32, uv_v as f32],
        tangent,
        hair_tangent: Vec3::ZERO,
        strand_u: 0.0,
        material_id: tri.material_id,
        sss_group_id: tri.sss_group_id,
        front_face,
        kind: RichHitKind::Triangle { tri_idx },
    })
}

#[inline]
#[must_use]
pub fn intersect_compact_triangle(
    tri: &CompactTriangle,
    tri_idx: u32,
    ray: &Ray,
    t_max: f64,
) -> Option<RichHit> {
    let (t, u, v) = intersect_compact_triangle_t(tri, ray, t_max)?;
    finalize_compact_triangle_hit(tri, tri_idx, ray, t, u, v)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Aabb32 {
    pub min: [f32; 3],
    pub max: [f32; 3],
}

impl Aabb32 {
    pub const EMPTY: Self = Self {
        min: [f32::INFINITY; 3],
        max: [f32::NEG_INFINITY; 3],
    };

    #[inline]
    pub fn expand_point(&mut self, p: [f32; 3]) {
        for a in 0..3 {
            if p[a] < self.min[a] {
                self.min[a] = p[a];
            }
            if p[a] > self.max[a] {
                self.max[a] = p[a];
            }
        }
    }

    #[inline]
    #[must_use]
    pub fn union(self, rhs: Self) -> Self {
        Self {
            min: [
                self.min[0].min(rhs.min[0]),
                self.min[1].min(rhs.min[1]),
                self.min[2].min(rhs.min[2]),
            ],
            max: [
                self.max[0].max(rhs.max[0]),
                self.max[1].max(rhs.max[1]),
                self.max[2].max(rhs.max[2]),
            ],
        }
    }

    #[inline]
    #[must_use]
    pub fn centroid(&self) -> [f32; 3] {
        [
            0.5 * (self.min[0] + self.max[0]),
            0.5 * (self.min[1] + self.max[1]),
            0.5 * (self.min[2] + self.max[2]),
        ]
    }

    #[inline]
    #[must_use]
    pub fn surface_area(&self) -> f64 {
        let dx = (f64::from(self.max[0]) - f64::from(self.min[0])).max(0.0);
        let dy = (f64::from(self.max[1]) - f64::from(self.min[1])).max(0.0);
        let dz = (f64::from(self.max[2]) - f64::from(self.min[2])).max(0.0);
        2.0 * (dx * dy + dy * dz + dz * dx)
    }

    #[inline]
    #[must_use]
    pub fn to_aabb64(&self) -> Aabb {
        Aabb {
            min: Vec3::new(f64::from(self.min[0]), f64::from(self.min[1]), f64::from(self.min[2])),
            max: Vec3::new(f64::from(self.max[0]), f64::from(self.max[1]), f64::from(self.max[2])),
        }
    }

    #[inline(always)]
    #[must_use]
    pub fn hit_finite(&self, origin: Vec3, inv_dir: Vec3, t_min: f64, t_max: f64) -> Option<f64> {
        const EPS: f64 = 1e-6;
        let tx0 = (f64::from(self.min[0]) - EPS - origin.x) * inv_dir.x;
        let tx1 = (f64::from(self.max[0]) + EPS - origin.x) * inv_dir.x;
        let t0 = t_min.max(tx0.min(tx1));
        let t1 = t_max.min(tx0.max(tx1));

        let ty0 = (f64::from(self.min[1]) - EPS - origin.y) * inv_dir.y;
        let ty1 = (f64::from(self.max[1]) + EPS - origin.y) * inv_dir.y;
        let t0 = t0.max(ty0.min(ty1));
        let t1 = t1.min(ty0.max(ty1));

        let tz0 = (f64::from(self.min[2]) - EPS - origin.z) * inv_dir.z;
        let tz1 = (f64::from(self.max[2]) + EPS - origin.z) * inv_dir.z;
        let t0 = t0.max(tz0.min(tz1));
        let t1 = t1.min(tz0.max(tz1));

        (t1 >= t0).then_some(t0)
    }

    #[inline]
    #[must_use]
    pub fn hit(&self, origin: Vec3, inv_dir: Vec3, mut t_min: f64, mut t_max: f64) -> Option<f64> {
        if inv_dir.x.is_finite() && inv_dir.y.is_finite() && inv_dir.z.is_finite() {
            return self.hit_finite(origin, inv_dir, t_min, t_max);
        }
        let eps = 1e-6;
        for axis in 0..3 {
            let o = origin.get(axis);
            let inv = inv_dir.get(axis);
            let bmin = f64::from(self.min[axis]) - eps;
            let bmax = f64::from(self.max[axis]) + eps;
            let mut t0 = (bmin - o) * inv;
            let mut t1 = (bmax - o) * inv;
            if inv < 0.0 {
                std::mem::swap(&mut t0, &mut t1);
            }
            if t0.is_nan() || t1.is_nan() {
                if o < bmin || o > bmax {
                    return None;
                }
                continue;
            }
            t_min = t_min.max(t0);
            t_max = t_max.min(t1);
            if t_max < t_min {
                return None;
            }
        }
        Some(t_min)
    }
}

/// 32-byte compact BVH node (`count > 0` = leaf, `count == 0` = interior with `left = idx + 1`, `right = right_or_start`).
#[derive(Debug, Clone, Copy)]
struct BvhNode32 {
    bounds: Aabb32,
    right_or_start: u32,
    count: u32,
}

#[derive(Debug, Clone, Copy)]
struct PrimMeta {
    tagged_idx: u32,
    bounds: Aabb32,
    centroid: [f32; 3],
}

#[derive(Debug, Clone, Copy)]
struct SahBin {
    bounds: Aabb32,
    count: u32,
}

impl Default for SahBin {
    fn default() -> Self {
        Self {
            bounds: Aabb32::EMPTY,
            count: 0,
        }
    }
}

/// Compact `f32`-backed binned SAH BVH accelerating triangles and tapered hair segments.
#[derive(Debug, Clone)]
pub struct StudioBvh {
    triangles: Vec<CompactTriangle>,
    hair_segments: Vec<CompactHairSegment>,
    prim_indices: Vec<u32>,
    nodes: Vec<BvhNode32>,
}

impl StudioBvh {
    pub fn build(
        triangles: Vec<CompactTriangle>,
        hair_segments: Vec<CompactHairSegment>,
        coord_abs_max: f64,
    ) -> Result<Self, StudioBvhError> {
        if triangles.is_empty() && hair_segments.is_empty() {
            return Err(StudioBvhError::EmptyGeometry);
        }
        if triangles.len() > (HAIR_TAG as usize - 1) || hair_segments.len() > (HAIR_TAG as usize - 1) {
            return Err(StudioBvhError::TooManyPrimitives);
        }

        let mut metas = Vec::with_capacity(triangles.len() + hair_segments.len());

        for (i, tri) in triangles.iter().enumerate() {
            for v in tri.v {
                for c in v {
                    if !c.is_finite() {
                        return Err(StudioBvhError::NonFiniteVertex);
                    }
                    if f64::from(c).abs() > coord_abs_max {
                        return Err(StudioBvhError::OutOfBandCoordinate);
                    }
                }
            }
            for n in tri.n {
                let len2 = f64::from(n[0]).powi(2) + f64::from(n[1]).powi(2) + f64::from(n[2]).powi(2);
                if !len2.is_finite() || len2 < 1e-18 {
                    return Err(StudioBvhError::NonFiniteVertex);
                }
            }
            if tri.area() <= 1e-18 {
                return Err(StudioBvhError::DegenerateTriangle(i));
            }
            let bounds = tri.bounds32();
            metas.push(PrimMeta {
                tagged_idx: i as u32,
                bounds,
                centroid: bounds.centroid(),
            });
        }

        for (i, seg) in hair_segments.iter().enumerate() {
            for p in [seg.p0, seg.p1] {
                for c in p {
                    if !c.is_finite() {
                        return Err(StudioBvhError::NonFiniteVertex);
                    }
                    if f64::from(c).abs() > coord_abs_max {
                        return Err(StudioBvhError::OutOfBandCoordinate);
                    }
                }
            }
            if !seg.r0.is_finite() || !seg.r1.is_finite() || seg.r0 < 0.0 || seg.r1 < 0.0 || (seg.r0 == 0.0 && seg.r1 == 0.0) {
                return Err(StudioBvhError::InvalidHairSegment(i));
            }
            let mut b = Aabb32::EMPTY;
            b.expand_point([seg.p0[0] - seg.r0, seg.p0[1] - seg.r0, seg.p0[2] - seg.r0]);
            b.expand_point([seg.p0[0] + seg.r0, seg.p0[1] + seg.r0, seg.p0[2] + seg.r0]);
            b.expand_point([seg.p1[0] - seg.r1, seg.p1[1] - seg.r1, seg.p1[2] - seg.r1]);
            b.expand_point([seg.p1[0] + seg.r1, seg.p1[1] + seg.r1, seg.p1[2] + seg.r1]);
            metas.push(PrimMeta {
                tagged_idx: HAIR_TAG | (i as u32),
                bounds: b,
                centroid: b.centroid(),
            });
        }

        let total_prims = metas.len();
        let mut nodes = Vec::with_capacity(total_prims.saturating_mul(2).max(1));
        Self::build_node(&mut metas, 0, total_prims, 0, &mut nodes);
        let prim_indices = metas.into_iter().map(|m| m.tagged_idx).collect();

        Ok(Self {
            triangles,
            hair_segments,
            prim_indices,
            nodes,
        })
    }

    fn build_node(
        metas: &mut [PrimMeta],
        start: usize,
        end: usize,
        depth: usize,
        nodes: &mut Vec<BvhNode32>,
    ) -> usize {
        let mut bounds = Aabb32::EMPTY;
        let mut cent_bounds = Aabb32::EMPTY;
        for m in &metas[start..end] {
            bounds = bounds.union(m.bounds);
            cent_bounds.expand_point(m.centroid);
        }
        let count = end - start;
        let node_idx = nodes.len();
        if count <= LEAF_CAP || depth >= MAX_BVH_DEPTH {
            nodes.push(BvhNode32 {
                bounds,
                right_or_start: start as u32,
                count: count as u32,
            });
            return node_idx;
        }

        // Binned SAH split search across 3 axes
        let parent_sa = bounds.surface_area().max(1e-18);
        let mut best_cost = f64::INFINITY;
        let mut best_axis = 0_usize;
        let mut best_split_bin = 0_usize;
        let mut found_sah = false;

        for axis in 0..3 {
            let c_min = f64::from(cent_bounds.min[axis]);
            let c_max = f64::from(cent_bounds.max[axis]);
            let extent = c_max - c_min;
            if extent <= 1e-12 {
                continue;
            }
            let scale = (SAH_BINS as f64) / extent;
            let mut bins = [SahBin::default(); SAH_BINS];
            for m in &metas[start..end] {
                let b = (((f64::from(m.centroid[axis]) - c_min) * scale).floor() as usize).min(SAH_BINS - 1);
                bins[b].count += 1;
                bins[b].bounds = bins[b].bounds.union(m.bounds);
            }

            let mut left_area = [0.0_f64; SAH_BINS - 1];
            let mut left_count = [0_u32; SAH_BINS - 1];
            let mut l_b = Aabb32::EMPTY;
            let mut l_c = 0_u32;
            for i in 0..(SAH_BINS - 1) {
                l_b = l_b.union(bins[i].bounds);
                l_c += bins[i].count;
                left_area[i] = l_b.surface_area();
                left_count[i] = l_c;
            }

            let mut r_b = Aabb32::EMPTY;
            let mut r_c = 0_u32;
            for i in (1..SAH_BINS).rev() {
                r_b = r_b.union(bins[i].bounds);
                r_c += bins[i].count;
                let lc = left_count[i - 1];
                if lc == 0 || r_c == 0 {
                    continue;
                }
                let cost = 0.125
                    + (left_area[i - 1] * f64::from(lc) + r_b.surface_area() * f64::from(r_c)) / parent_sa;
                if cost < best_cost {
                    best_cost = cost;
                    best_axis = axis;
                    best_split_bin = i;
                    found_sah = true;
                }
            }
        }

        let mid = if found_sah && best_cost < (count as f64) {
            let c_min = f64::from(cent_bounds.min[best_axis]);
            let extent = (f64::from(cent_bounds.max[best_axis]) - c_min).max(1e-12);
            let scale = (SAH_BINS as f64) / extent;
            let slice = &mut metas[start..end];
            let mut i = 0_usize;
            let mut j = slice.len();
            while i < j {
                let b = (((f64::from(slice[i].centroid[best_axis]) - c_min) * scale).floor() as usize)
                    .min(SAH_BINS - 1);
                if b < best_split_bin {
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
            // Median fallback along longest centroid axis
            let ext = [
                cent_bounds.max[0] - cent_bounds.min[0],
                cent_bounds.max[1] - cent_bounds.min[1],
                cent_bounds.max[2] - cent_bounds.min[2],
            ];
            let axis = if ext[0] >= ext[1] && ext[0] >= ext[2] {
                0
            } else if ext[1] >= ext[2] {
                1
            } else {
                2
            };
            let half = count / 2;
            metas[start..end].select_nth_unstable_by(half, |a, b| {
                a.centroid[axis]
                    .total_cmp(&b.centroid[axis])
                    .then_with(|| a.tagged_idx.cmp(&b.tagged_idx))
            });
            start + half
        };

        nodes.push(BvhNode32 {
            bounds,
            right_or_start: 0,
            count: 0,
        });
        let _left = Self::build_node(metas, start, mid, depth + 1, nodes);
        let right = Self::build_node(metas, mid, end, depth + 1, nodes);
        nodes[node_idx].right_or_start = right as u32;
        node_idx
    }

    #[must_use]
    pub fn triangles(&self) -> &[CompactTriangle] {
        &self.triangles
    }

    #[must_use]
    pub fn hair_segments(&self) -> &[CompactHairSegment] {
        &self.hair_segments
    }

    #[must_use]
    pub fn bounds(&self) -> Aabb {
        self.nodes[0].bounds.to_aabb64()
    }

    /// Total heap memory footprint of triangles, hair segments, index table, and BVH nodes in bytes.
    #[must_use]
    pub fn memory_bytes(&self) -> usize {
        self.triangles.len() * std::mem::size_of::<CompactTriangle>()
            + self.hair_segments.len() * std::mem::size_of::<CompactHairSegment>()
            + self.prim_indices.len() * std::mem::size_of::<u32>()
            + self.nodes.len() * std::mem::size_of::<BvhNode32>()
    }

    #[inline]
    fn intersect_tagged(
        &self,
        tagged: u32,
        ray: &Ray,
        t_max: f64,
        sss_group_filter: Option<u32>,
        exclude_hair_seg: Option<u32>,
    ) -> Option<RichHit> {
        if (tagged & HAIR_TAG) == 0 {
            let tri_idx = tagged;
            let tri = &self.triangles[tri_idx as usize];
            if let Some(gid) = sss_group_filter
                && tri.sss_group_id != gid
            {
                return None;
            }
            intersect_compact_triangle(tri, tri_idx, ray, t_max)
        } else {
            if sss_group_filter.is_some() {
                return None;
            }
            let seg_idx = tagged & !HAIR_TAG;
            if exclude_hair_seg == Some(seg_idx) {
                return None;
            }
            let seg = &self.hair_segments[seg_idx as usize];
            let sh = intersect_hair_segment(seg, ray.origin, ray.dir, ray.t_min, t_max)?;
            let front_face = sh.raw_normal.dot(ray.dir) < 0.0;
            let geom_normal = if front_face { sh.raw_normal } else { -sh.raw_normal };
            Some(RichHit {
                t: sh.t,
                pos: sh.pos,
                raw_normal: sh.raw_normal,
                geom_normal,
                raw_shading_normal: sh.raw_normal,
                shading_normal: geom_normal,
                uv: [sh.strand_u, 0.5],
                tangent: [sh.tangent.x as f32, sh.tangent.y as f32, sh.tangent.z as f32, 1.0],
                hair_tangent: sh.tangent,
                strand_u: sh.strand_u,
                material_id: seg.material_id,
                sss_group_id: 0,
                front_face,
                kind: RichHitKind::Hair {
                    seg_idx,
                    strand_id: seg.strand_id,
                },
            })
        }
    }

    #[inline]
    fn tie_break_better(cand: &RichHit, best: Option<&RichHit>) -> bool {
        let Some(prev) = best else {
            return true;
        };
        if cand.t < prev.t - 1e-9 {
            return true;
        }
        if (cand.t - prev.t).abs() <= 1e-9 {
            let ck = match cand.kind {
                RichHitKind::Triangle { tri_idx } => tri_idx,
                RichHitKind::Hair { seg_idx, .. } => HAIR_TAG | seg_idx,
            };
            let pk = match prev.kind {
                RichHitKind::Triangle { tri_idx } => tri_idx,
                RichHitKind::Hair { seg_idx, .. } => HAIR_TAG | seg_idx,
            };
            return ck < pk;
        }
        false
    }

    #[must_use]
    pub fn intersect(&self, ray: &Ray) -> Option<RichHit> {
        self.intersect_filtered(ray, None, None)
    }

    /// Traces a ray while skipping a specific hair segment (prevents TT/TRT self-intersection on origin strand).
    #[must_use]
    pub fn intersect_excluding_hair(&self, ray: &Ray, exclude_hair_seg: Option<u32>) -> Option<RichHit> {
        self.intersect_filtered(ray, None, exclude_hair_seg)
    }

    /// Traces a ray restricted strictly to triangles matching `sss_group_id` (isolating SSS from internal eyes/mouth/garments).
    #[must_use]
    pub fn intersect_sss_group(&self, ray: &Ray, sss_group_id: u32) -> Option<RichHit> {
        self.intersect_filtered(ray, Some(sss_group_id), None)
    }

    /// Returns `true` as soon as any triangle intersects `ray` within `[ray.t_min, ray.t_max]`.
    /// Intended for shadow rays on scenes with no hair, no alpha cutouts, and no transmissive materials.
    #[must_use]
    pub fn any_hit_opaque(&self, ray: &Ray) -> bool {
        let inv_dir = Vec3::new(1.0 / ray.dir.x, 1.0 / ray.dir.y, 1.0 / ray.dir.z);
        let all_finite = inv_dir.x.is_finite() && inv_dir.y.is_finite() && inv_dir.z.is_finite();
        let hit_box = |b: &Aabb32| -> Option<f64> {
            if all_finite {
                b.hit_finite(ray.origin, inv_dir, ray.t_min, ray.t_max)
            } else {
                b.hit(ray.origin, inv_dir, ray.t_min, ray.t_max)
            }
        };

        if hit_box(&self.nodes[0].bounds).is_none() {
            return false;
        }

        let mut stack = [0_u32; 64];
        let mut sp = 0_usize;
        let mut cur = 0_usize;

        loop {
            let node = &self.nodes[cur];
            if node.count > 0 {
                let start = node.right_or_start as usize;
                let end = start + (node.count as usize);
                for &tagged in &self.prim_indices[start..end] {
                    if (tagged & HAIR_TAG) == 0
                        && intersect_compact_triangle_t(
                            &self.triangles[tagged as usize],
                            ray,
                            ray.t_max,
                        )
                        .is_some()
                    {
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

    fn intersect_filtered(
        &self,
        ray: &Ray,
        sss_group_filter: Option<u32>,
        exclude_hair_seg: Option<u32>,
    ) -> Option<RichHit> {
        enum BestHit {
            None,
            Tri {
                t: f64,
                u: f64,
                v: f64,
                tri_idx: u32,
            },
            Hair(RichHit),
        }

        #[inline(always)]
        fn better(cand_t: f64, cand_key: u32, best: &BestHit) -> bool {
            let (prev_t, prev_key) = match best {
                BestHit::None => return true,
                BestHit::Tri { t, tri_idx, .. } => (*t, *tri_idx),
                BestHit::Hair(h) => {
                    let pk = match h.kind {
                        RichHitKind::Triangle { tri_idx } => tri_idx,
                        RichHitKind::Hair { seg_idx, .. } => HAIR_TAG | seg_idx,
                    };
                    (h.t, pk)
                }
            };
            cand_t < prev_t - 1e-9 || ((cand_t - prev_t).abs() <= 1e-9 && cand_key < prev_key)
        }

        let inv_dir = Vec3::new(1.0 / ray.dir.x, 1.0 / ray.dir.y, 1.0 / ray.dir.z);
        let all_finite = inv_dir.x.is_finite() && inv_dir.y.is_finite() && inv_dir.z.is_finite();
        let hit_box = |b: &Aabb32, t_max: f64| -> Option<f64> {
            if all_finite {
                b.hit_finite(ray.origin, inv_dir, ray.t_min, t_max)
            } else {
                b.hit(ray.origin, inv_dir, ray.t_min, t_max)
            }
        };

        let mut t_max = ray.t_max;
        hit_box(&self.nodes[0].bounds, t_max)?;

        let mut best = BestHit::None;
        let mut stack = [(0_u32, 0.0_f64); 64];
        let mut sp = 0_usize;
        let mut cur = 0_usize;

        loop {
            let node = &self.nodes[cur];
            if node.count > 0 {
                let start = node.right_or_start as usize;
                let end = start + (node.count as usize);
                for &tagged in &self.prim_indices[start..end] {
                    if (tagged & HAIR_TAG) == 0 {
                        let tri_idx = tagged;
                        let tri = &self.triangles[tri_idx as usize];
                        if let Some(gid) = sss_group_filter
                            && tri.sss_group_id != gid
                        {
                            continue;
                        }
                        if let Some((t, u, v)) = intersect_compact_triangle_t(tri, ray, t_max)
                            && better(t, tri_idx, &best)
                        {
                            t_max = t + 1e-9;
                            best = BestHit::Tri { t, u, v, tri_idx };
                        }
                    } else if let Some(hit) = self.intersect_tagged(
                        tagged,
                        ray,
                        t_max,
                        sss_group_filter,
                        exclude_hair_seg,
                    ) && better(hit.t, tagged, &best)
                    {
                        t_max = hit.t + 1e-9;
                        best = BestHit::Hair(hit);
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
                    return match best {
                        BestHit::None => None,
                        BestHit::Tri { t, u, v, tri_idx } => finalize_compact_triangle_hit(
                            &self.triangles[tri_idx as usize],
                            tri_idx,
                            ray,
                            t,
                            u,
                            v,
                        ),
                        BestHit::Hair(h) => Some(h),
                    };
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

    /// Exhaustive brute-force linear scan oracle over all primitives for BVH parity verification.
    #[must_use]
    pub fn intersect_bruteforce(&self, ray: &Ray, sss_group_filter: Option<u32>) -> Option<RichHit> {
        let mut best: Option<RichHit> = None;
        let mut t_max = ray.t_max;
        for i in 0..self.triangles.len() {
            if let Some(hit) = self.intersect_tagged(i as u32, ray, t_max, sss_group_filter, None)
                && Self::tie_break_better(&hit, best.as_ref())
            {
                t_max = hit.t + 1e-9;
                best = Some(hit);
            }
        }
        if sss_group_filter.is_none() {
            for i in 0..self.hair_segments.len() {
                if let Some(hit) = self.intersect_tagged(HAIR_TAG | (i as u32), ray, t_max, None, None)
                    && Self::tie_break_better(&hit, best.as_ref())
                {
                    t_max = hit.t + 1e-9;
                    best = Some(hit);
                }
            }
        }
        best
    }
}
