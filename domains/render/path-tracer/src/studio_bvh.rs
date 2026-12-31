//! Triangles and tapered hair of the Studio path tracer in our [`Tree`], with exact hits in `f64` that
//! keep the unflipped outward `raw_normal` alongside the ray-facing `geom_normal` on `RichHit`.

use std::fmt;

use crate::hair::{CompactHairSegment, intersect_hair_segment};
use crate::math::{Aabb, Ray, Vec3, Vec3Ext};
use crate::tree::{Ask, Found, Tree, Use};
use threads::Pool;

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

/// Where a ray goes through the plane of a triangle, and at which part of it. Nothing if it goes along it.
#[inline(always)]
fn meet_plane(tri: &CompactTriangle, ray: &Ray) -> Option<(f64, f64, f64)> {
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
    let qvec = tvec.cross(e1);
    Some((e2.dot(qvec) * inv_det, tvec.dot(pvec) * inv_det, ray.dir.dot(qvec) * inv_det))
}

#[inline(always)]
fn intersect_compact_triangle_t(
    tri: &CompactTriangle,
    ray: &Ray,
    t_max: f64,
) -> Option<(f64, f64, f64)> {
    let (t, u, v) = meet_plane(tri, ray)?;
    let eps = -1e-7;
    let inside = u >= eps && v >= eps && u + v <= 1.0 - eps;
    (inside && t >= ray.t_min && t <= t_max && t.is_finite()).then_some((t, u, v))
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

/// Triangles and tapered hair segments, and the tree in which rays find them.
#[derive(Debug, Clone)]
pub struct StudioBvh {
    triangles: Vec<CompactTriangle>,
    hair_segments: Vec<CompactHairSegment>,
    tree: Tree,
    bounds: Aabb,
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

        let mut bounds = Aabb::EMPTY;
        let point = |p: [f32; 3]| Vec3::new(f64::from(p[0]), f64::from(p[1]), f64::from(p[2]));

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
            tri.v.into_iter().for_each(|p| bounds.expand_point(point(p)));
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
            for (p, r) in [(seg.p0, seg.r0), (seg.p1, seg.r1)] {
                bounds.expand_point(point(p.map(|v| v - r)));
                bounds.expand_point(point(p.map(|v| v + r)));
            }
        }

        let tree = Tree::of_hair_and_triangles(&hair_segments, triangles.as_slice(), Use::MANY_RAYS, &Pool::shared());
        Ok(Self { triangles, hair_segments, tree, bounds })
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
        self.bounds
    }

    /// Total heap memory footprint of triangles, hair segments, and the tree in bytes.
    #[must_use]
    pub fn memory_bytes(&self) -> usize {
        self.triangles.len() * std::mem::size_of::<CompactTriangle>()
            + self.hair_segments.len() * std::mem::size_of::<CompactHairSegment>()
            + self.tree.memory_bytes()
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
        let mut ask = Exact::new(self, ray, None, None);
        ask.hair = false;
        let (from, dir, least, most) = ask.about();
        self.tree.blocked_of(from, dir, least, most, &mut ask)
    }

    fn intersect_filtered(
        &self,
        ray: &Ray,
        sss_group_filter: Option<u32>,
        exclude_hair_seg: Option<u32>,
    ) -> Option<RichHit> {
        let mut ask = Exact::new(self, ray, sss_group_filter, exclude_hair_seg);
        let (from, dir, least, most) = ask.about();
        self.tree.closest_of(from, dir, least, most, &mut ask);
        let (t, key, u, v) = ask.best?;
        if key & HAIR_TAG != 0 {
            return self.intersect_tagged(key, ray, t, None, None);
        }
        finalize_compact_triangle_hit(&self.triangles[key as usize], key, ray, t, u, v)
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

/// The tree looks in `f32` for what a ray may hit. What it does hit, and where, is worked out here in `f64`.
struct Exact<'a> {
    bvh: &'a StudioBvh,
    ray: &'a Ray,
    group: Option<u32>,
    /// A piece of hair that does not count.
    skip: Option<u32>,
    hair: bool,
    /// How far `f32` may be off along the ray.
    slack: f64,
    /// Where, what (hair with [`HAIR_TAG`]) and at which part of it.
    best: Option<(f64, u32, f64, f64)>,
}

impl<'a> Exact<'a> {
    fn new(bvh: &'a StudioBvh, ray: &'a Ray, group: Option<u32>, skip: Option<u32>) -> Self {
        let from = ray.origin;
        let far = from.x.abs().max(from.y.abs()).max(from.z.abs());
        Self { bvh, ray, group, skip, hair: group.is_none(), slack: 4e-6 * (far + 0.01), best: None }
    }

    /// The ray for the tree, a little longer at both ends.
    fn about(&self) -> ([f32; 3], [f32; 3], f32, f32) {
        let v = |v: Vec3| [v.x as f32, v.y as f32, v.z as f32];
        let least = self.ray.t_min - self.slack;
        (v(self.ray.origin), v(self.ray.dir), least as f32, self.beyond(self.ray.t_max))
    }

    fn beyond(&self, t: f64) -> f32 {
        (t * 1.000_001 + self.slack) as f32
    }

    fn most(&self) -> f64 {
        self.best.map_or(self.ray.t_max, |best| (best.0 + 1e-9).min(self.ray.t_max))
    }

    /// Keeps the nearer hit, and of two at the same place the one with the lower number.
    #[inline(always)]
    fn keep(&mut self, t: f64, key: u32, u: f64, v: f64) -> Option<f32> {
        let better = self.best.is_none_or(|(best, other, ..)| {
            t < best - 1e-9 || ((t - best).abs() <= 1e-9 && key < other)
        });
        better.then(|| {
            self.best = Some((t, key, u, v));
            self.beyond(t)
        })
    }
}

impl Ask for Exact<'_> {
    #[inline(always)]
    fn triangle(&mut self, found: &Found, _best: Option<&Found>) -> Option<f32> {
        let tri = &self.bvh.triangles[found.id as usize];
        if self.group.is_some_and(|group| tri.sss_group_id != group) {
            return None;
        }
        // That the ray goes through it is certain: the tree lets nothing slip between two triangles.
        let (t, u, v) = meet_plane(tri, self.ray)?;
        if t >= self.ray.t_min && t <= self.most() { self.keep(t, found.id, u, v) } else { None }
    }

    #[inline(always)]
    fn hair(&mut self, id: u32, _most: f32) -> Option<f32> {
        if !self.hair || self.skip == Some(id) {
            return None;
        }
        let hair = &self.bvh.hair_segments[id as usize];
        let hit = intersect_hair_segment(hair, self.ray.origin, self.ray.dir, self.ray.t_min, self.most())?;
        self.keep(hit.t, HAIR_TAG | id, 0.0, 0.0)
    }
}
