//! Genuine 3D convex half-space plane clipping Voronoi fracture & exact polyhedral mass/inertia integration.

use std::fmt;
use std::ops::{Add, Mul, Sub};

use crate::config::DestructionConfig;

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Vec3 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

impl Vec3 {
    pub const ZERO: Self = Self { x: 0.0, y: 0.0, z: 0.0 };

    #[inline]
    #[must_use]
    pub const fn new(x: f64, y: f64, z: f64) -> Self {
        Self { x, y, z }
    }

    #[inline]
    #[must_use]
    pub fn dot(self, rhs: Self) -> f64 {
        self.x * rhs.x + self.y * rhs.y + self.z * rhs.z
    }

    #[inline]
    #[must_use]
    pub fn cross(self, rhs: Self) -> Self {
        Self {
            x: self.y * rhs.z - self.z * rhs.y,
            y: self.z * rhs.x - self.x * rhs.z,
            z: self.x * rhs.y - self.y * rhs.x,
        }
    }

    #[inline]
    #[must_use]
    pub fn length(self) -> f64 {
        self.dot(self).sqrt()
    }

    #[inline]
    #[must_use]
    pub fn length_sq(self) -> f64 {
        self.dot(self)
    }

    #[inline]
    #[must_use]
    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.z.is_finite()
    }

    #[inline]
    #[must_use]
    pub fn normalize_checked(self) -> Option<Self> {
        let len = self.length();
        if !len.is_finite() || len <= 1e-15 {
            None
        } else {
            Some(self * (1.0 / len))
        }
    }
}

impl Add for Vec3 {
    type Output = Self;
    fn add(self, rhs: Self) -> Self {
        Self::new(self.x + rhs.x, self.y + rhs.y, self.z + rhs.z)
    }
}

impl Sub for Vec3 {
    type Output = Self;
    fn sub(self, rhs: Self) -> Self {
        Self::new(self.x - rhs.x, self.y - rhs.y, self.z - rhs.z)
    }
}

impl Mul<f64> for Vec3 {
    type Output = Self;
    fn mul(self, rhs: f64) -> Self {
        Self::new(self.x * rhs, self.y * rhs, self.z * rhs)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PolyFace {
    pub indices: Vec<usize>,
    pub normal: Vec3,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ConvexCell {
    pub seed_id: u32,
    pub vertices: Vec<Vec3>,
    pub faces: Vec<PolyFace>,
    pub volume: f64,
    pub mass: f64,
    pub com: Vec3,
    /// Symmetric 3x3 inertia tensor in world-aligned centroidal coordinates (`[ixx, iyy, izz, ixy, ixz, iyz]`).
    pub inertia_sym: [f64; 6],
    pub half_extents_local: Vec3,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VoronoiError {
    InvalidBox,
    TooManyOrZeroSeeds,
    DuplicateSeeds,
    SeedOutsideOrNonFinite,
    EmptyCell(u32),
}

impl fmt::Display for VoronoiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidBox => write!(f, "invalid convex wall box dimensions"),
            Self::TooManyOrZeroSeeds => write!(f, "seed count zero or exceeds max_seeds"),
            Self::DuplicateSeeds => write!(f, "duplicate Voronoi seed coordinates"),
            Self::SeedOutsideOrNonFinite => write!(f, "Voronoi seed non-finite or outside domain"),
            Self::EmptyCell(s) => write!(f, "Voronoi cell {s} collapsed to empty"),
        }
    }
}

impl std::error::Error for VoronoiError {}

#[derive(Debug, Clone)]
struct PolygonSoup {
    faces: Vec<Vec<Vec3>>,
}

fn make_box_soup(min: Vec3, max: Vec3) -> PolygonSoup {
    let v = [
        Vec3::new(min.x, min.y, min.z), // 0
        Vec3::new(max.x, min.y, min.z), // 1
        Vec3::new(max.x, max.y, min.z), // 2
        Vec3::new(min.x, max.y, min.z), // 3
        Vec3::new(min.x, min.y, max.z), // 4
        Vec3::new(max.x, min.y, max.z), // 5
        Vec3::new(max.x, max.y, max.z), // 6
        Vec3::new(min.x, max.y, max.z), // 7
    ];
    PolygonSoup {
        faces: vec![
            vec![v[0], v[3], v[2], v[1]], // -Z
            vec![v[4], v[5], v[6], v[7]], // +Z
            vec![v[0], v[4], v[7], v[3]], // -X
            vec![v[1], v[2], v[6], v[5]], // +X
            vec![v[0], v[1], v[5], v[4]], // -Y
            vec![v[3], v[7], v[6], v[2]], // +Y
        ],
    }
}

/// Clips convex `PolygonSoup` to half-space `(p - origin) . n <= 0`, adding planar cap on slice plane.
fn clip_soup_halfspace(soup: &PolygonSoup, plane_pt: Vec3, n: Vec3) -> Option<PolygonSoup> {
    let eps = 1e-11;
    let mut out_faces = Vec::new();
    let mut cap_edges: Vec<(Vec3, Vec3)> = Vec::new();

    for poly in &soup.faces {
        if poly.len() < 3 {
            continue;
        }
        let dists: Vec<f64> = poly.iter().map(|&p| (p - plane_pt).dot(n)).collect();
        let mut clipped = Vec::new();
        for i in 0..poly.len() {
            let j = (i + 1) % poly.len();
            let a = poly[i];
            let b = poly[j];
            let da = dists[i];
            let db = dists[j];
            let in_a = da <= eps;
            let in_b = db <= eps;
            if in_a {
                clipped.push(a);
            }
            if in_a != in_b {
                let denom = da - db;
                let t = if denom.abs() < 1e-15 { 0.5 } else { (da / denom).clamp(0.0, 1.0) };
                let hit = a + (b - a) * t;
                clipped.push(hit);
            }
        }
        // Deduplicate near-identical consecutive polygon vertices
        let mut clean = Vec::with_capacity(clipped.len());
        for p in clipped {
            if clean.last().is_none_or(|prev: &Vec3| (p - *prev).length_sq() > 1e-22) {
                clean.push(p);
            }
        }
        if clean.len() > 2 && (clean[0] - *clean.last().unwrap()).length_sq() <= 1e-22 {
            clean.pop();
        }
        if clean.len() >= 3 {
            // Track directed boundary edges lying right on the clip plane (`|dist| <= 1e-9`) to form cap polygon.
            for i in 0..clean.len() {
                let a = clean[i];
                let b = clean[(i + 1) % clean.len()];
                if (a - plane_pt).dot(n).abs() <= 1e-8 && (b - plane_pt).dot(n).abs() <= 1e-8 {
                    cap_edges.push((b, a)); // Reversed direction closes outward loop with +n normal
                }
            }
            out_faces.push(clean);
        }
    }

    if out_faces.is_empty() {
        return None;
    }

    // Reconstruct ordered cap loop from directed edges on the cut plane if >= 3 edges
    if cap_edges.len() >= 3 {
        let mut used = vec![false; cap_edges.len()];
        let mut cap = vec![cap_edges[0].0, cap_edges[0].1];
        used[0] = true;
        for _ in 1..cap_edges.len() {
            let cur = *cap.last().unwrap();
            let mut best_idx = None;
            let mut best_d = 1e-10_f64;
            for (k, e) in cap_edges.iter().enumerate() {
                if !used[k] {
                    let d = (e.0 - cur).length_sq();
                    if d < best_d {
                        best_d = d;
                        best_idx = Some(k);
                    }
                }
            }
            let Some(k) = best_idx else {
                break;
            };
            used[k] = true;
            if (cap_edges[k].1 - cap[0]).length_sq() <= 1e-10 {
                break;
            }
            cap.push(cap_edges[k].1);
        }
        if cap.len() >= 3 {
            // Ensure outward winding matches plane normal `n`
            let mut fnrm = Vec3::ZERO;
            for i in 1..cap.len() - 1 {
                fnrm = fnrm + (cap[i] - cap[0]).cross(cap[i + 1] - cap[0]);
            }
            if fnrm.dot(n) < 0.0 {
                cap.reverse();
            }
            out_faces.push(cap);
        }
    }

    Some(PolygonSoup { faces: out_faces })
}

fn find_or_push_vertex(vertices: &mut Vec<Vec3>, p: Vec3) -> usize {
    for (i, &q) in vertices.iter().enumerate() {
        if (p - q).length_sq() <= 1e-20 {
            return i;
        }
    }
    vertices.push(p);
    vertices.len() - 1
}

fn finalize_cell(seed_id: u32, soup: &PolygonSoup, density: f64) -> Result<ConvexCell, VoronoiError> {
    let mut vertices: Vec<Vec3> = Vec::new();
    let mut faces: Vec<PolyFace> = Vec::with_capacity(soup.faces.len());

    for poly in &soup.faces {
        if poly.len() < 3 {
            continue;
        }
        let mut idxs = Vec::with_capacity(poly.len());
        for &p in poly {
            let id = find_or_push_vertex(&mut vertices, p);
            if idxs.last().copied() != Some(id) {
                idxs.push(id);
            }
        }
        if idxs.len() > 2 && idxs[0] == *idxs.last().unwrap() {
            idxs.pop();
        }
        if idxs.len() >= 3 {
            let e1 = vertices[idxs[1]] - vertices[idxs[0]];
            let e2 = vertices[idxs[2]] - vertices[idxs[0]];
            let normal = e1.cross(e2).normalize_checked().unwrap_or(Vec3::new(0.0, 1.0, 0.0));
            faces.push(PolyFace { indices: idxs, normal });
        }
    }

    if vertices.is_empty() || faces.is_empty() {
        return Err(VoronoiError::EmptyCell(seed_id));
    }

    // Exact polyhedral divergence-theorem integration relative to reference vertex `p_ref`
    let p_ref = vertices[0];
    let mut vol6 = 0.0_f64;
    let mut m1 = Vec3::ZERO;
    for f in &faces {
        for k in 1..f.indices.len() - 1 {
            let a = vertices[f.indices[0]] - p_ref;
            let b = vertices[f.indices[k]] - p_ref;
            let c = vertices[f.indices[k + 1]] - p_ref;
            let det = a.dot(b.cross(c));
            vol6 += det;
            m1 = m1 + (a + b + c) * det;
        }
    }
    let volume = vol6 / 6.0;
    if volume <= 1e-12 || !volume.is_finite() {
        return Err(VoronoiError::EmptyCell(seed_id));
    }
    let com = p_ref + m1 * (1.0 / (4.0 * vol6));
    let mass = volume * density;

    // Integrate exact tetrahedron inertia around COM (`r = p - com`) using canonical quadratic moments.
    let mut xx = 0.0_f64;
    let mut yy = 0.0_f64;
    let mut zz = 0.0_f64;
    let mut xy = 0.0_f64;
    let mut xz = 0.0_f64;
    let mut yz = 0.0_f64;
    for f in &faces {
        for k in 1..f.indices.len() - 1 {
            let a = vertices[f.indices[0]] - com;
            let b = vertices[f.indices[k]] - com;
            let c = vertices[f.indices[k + 1]] - com;
            let det = a.dot(b.cross(c));
            let vol_tet = det / 6.0;
            let c_tet = (a + b + c) * 0.25;
            // Exact tetrahedral second-moment tensor: (vol / 20) * (sum p_i p_j^T + 16 c c^T) * (or explicit formula)
            let sym_sum = |get: fn(Vec3) -> f64| -> f64 {
                let va = get(a);
                let vb = get(b);
                let vc = get(c);
                let vs = get(c_tet) * 4.0;
                (va * va + vb * vb + vc * vc + vs * vs) / 20.0 * vol_tet
            };
            let cross_sum = |g1: fn(Vec3) -> f64, g2: fn(Vec3) -> f64| -> f64 {
                let s = g1(a) * g2(a)
                    + g1(b) * g2(b)
                    + g1(c) * g2(c)
                    + (g1(a) + g1(b) + g1(c)) * (g2(a) + g2(b) + g2(c));
                (s / 20.0) * vol_tet
            };
            xx += sym_sum(|v| v.x);
            yy += sym_sum(|v| v.y);
            zz += sym_sum(|v| v.z);
            xy += cross_sum(|v| v.x, |v| v.y);
            xz += cross_sum(|v| v.x, |v| v.z);
            yz += cross_sum(|v| v.y, |v| v.z);
        }
    }
    let ixx = density * (yy + zz);
    let iyy = density * (xx + zz);
    let izz = density * (xx + yy);
    let ixy = -density * xy;
    let ixz = -density * xz;
    let iyz = -density * yz;

    let mut min_l = Vec3::new(f64::INFINITY, f64::INFINITY, f64::INFINITY);
    let mut max_l = Vec3::new(f64::NEG_INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    for &v in &vertices {
        let rel = v - com;
        min_l.x = min_l.x.min(rel.x);
        min_l.y = min_l.y.min(rel.y);
        min_l.z = min_l.z.min(rel.z);
        max_l.x = max_l.x.max(rel.x);
        max_l.y = max_l.y.max(rel.y);
        max_l.z = max_l.z.max(rel.z);
    }
    let half_extents_local = Vec3::new(
        max_l.x.abs().max(min_l.x.abs()),
        max_l.y.abs().max(min_l.y.abs()),
        max_l.z.abs().max(min_l.z.abs()),
    );

    Ok(ConvexCell {
        seed_id,
        vertices,
        faces,
        volume,
        mass,
        com,
        inertia_sym: [ixx, iyy, izz, ixy, ixz, iyz],
        half_extents_local,
    })
}

/// Partitions a convex box `[box_min, box_max]` into closed 3D Voronoi convex cells using half-space clipping.
pub fn fracture_box_voronoi(
    box_min: Vec3,
    box_max: Vec3,
    seeds: &[Vec3],
    density: f64,
    cfg: &DestructionConfig,
) -> Result<Vec<ConvexCell>, VoronoiError> {
    if !box_min.is_finite()
        || !box_max.is_finite()
        || box_max.x <= box_min.x
        || box_max.y <= box_min.y
        || box_max.z <= box_min.z
        || !density.is_finite()
        || density <= 0.0
    {
        return Err(VoronoiError::InvalidBox);
    }
    if seeds.is_empty() || seeds.len() > cfg.max_seeds {
        return Err(VoronoiError::TooManyOrZeroSeeds);
    }
    for (i, &s) in seeds.iter().enumerate() {
        if !s.is_finite()
            || s.x.abs() > cfg.coord_abs_max
            || s.y.abs() > cfg.coord_abs_max
            || s.z.abs() > cfg.coord_abs_max
        {
            return Err(VoronoiError::SeedOutsideOrNonFinite);
        }
        for &other in &seeds[i + 1..] {
            if (s - other).length_sq() <= 1e-14 {
                return Err(VoronoiError::DuplicateSeeds);
            }
        }
    }

    let base = make_box_soup(box_min, box_max);
    let mut cells = Vec::with_capacity(seeds.len());
    for (i, &si) in seeds.iter().enumerate() {
        let mut soup = base.clone();
        for (j, &sj) in seeds.iter().enumerate() {
            if i == j {
                continue;
            }
            let mid = (si + sj) * 0.5;
            let dir = (sj - si).normalize_checked().ok_or(VoronoiError::DuplicateSeeds)?;
            soup = clip_soup_halfspace(&soup, mid, dir).ok_or(VoronoiError::EmptyCell(i as u32))?;
        }
        cells.push(finalize_cell(i as u32, &soup, density)?);
    }
    Ok(cells)
}
