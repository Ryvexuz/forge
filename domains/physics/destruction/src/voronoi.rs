//! Genuine 3D convex half-space plane clipping Voronoi fracture & exact polyhedral mass/inertia integration.

use std::fmt;

use crate::config::DestructionConfig;
use destruction_kit::convex::{PolygonSoup, clip_soup_halfspace, make_box_soup};

pub use foundation::vec::DVec3 as Vec3;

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
            let normal = e1
                .cross(e2)
                .try_normalize(1e-15)
                .unwrap_or(Vec3::new(0.0, 1.0, 0.0));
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
            m1 += (a + b + c) * det;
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
            let dir = (sj - si)
                .try_normalize(1e-15)
                .ok_or(VoronoiError::DuplicateSeeds)?;
            soup = clip_soup_halfspace(&soup, mid, dir).ok_or(VoronoiError::EmptyCell(i as u32))?;
        }
        cells.push(finalize_cell(i as u32, &soup, density)?);
    }
    Ok(cells)
}
