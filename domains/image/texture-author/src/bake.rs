//! High-to-low tangent-space normal baker, Voronoi-bounded island dilation, and auxiliary maps.

use std::fmt;

use crate::mesh_paint::{MeshSurface, PaintError, TexelSample, Vec3};

#[derive(Debug, Clone, PartialEq)]
pub struct BakeResult {
    pub width: usize,
    pub height: usize,
    pub hit_mask: Vec<bool>,
    pub island_ids: Vec<u32>,
    pub material_ids: Vec<u32>,
    pub tangent_normals: Vec<[f32; 3]>,
    pub tangent_normals_rgba8: Vec<[u8; 4]>,
    pub curvature: Vec<f32>,
    pub ao: Vec<f32>,
    pub thickness: Vec<f32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BakeError {
    Paint(PaintError),
    InvalidParam(&'static str),
    UnmatchedLowTexels,
    OpenThicknessSurface,
}

impl fmt::Display for BakeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Paint(e) => write!(f, "{e}"),
            Self::InvalidParam(m) => write!(f, "invalid bake parameter: {m}"),
            Self::UnmatchedLowTexels => write!(f, "low-poly texel found no high-poly cage hit"),
            Self::OpenThicknessSurface => write!(f, "thickness ray found no opposing backface hit"),
        }
    }
}

impl std::error::Error for BakeError {}

impl From<PaintError> for BakeError {
    fn from(v: PaintError) -> Self {
        Self::Paint(v)
    }
}

#[derive(Debug, Clone, Copy)]
struct RayHit {
    tri_idx: usize,
    pos: Vec3,
    normal: Vec3,
}

#[derive(Debug, Clone, Copy)]
pub struct BakeOptions {
    pub width: usize,
    pub height: usize,
    pub max_dim: usize,
    pub padding_px: usize,
    pub cage_distance: f64,
    pub ao_samples: usize,
    pub ao_radius: f64,
    pub compute_curvature: bool,
    pub compute_ao: bool,
    pub compute_thickness: bool,
    pub curvature_step: f64,
}

/// Bakes high-poly geometry attributes onto low-poly UV grid with Voronoi-bounded padding.
pub fn bake_high_to_low(
    low_poly: &MeshSurface,
    high_poly: &MeshSurface,
    opts: &BakeOptions,
) -> Result<BakeResult, BakeError> {
    if !opts.cage_distance.is_finite() || opts.cage_distance <= 0.0 {
        return Err(BakeError::InvalidParam("cage_distance"));
    }
    if opts.ao_samples == 0 || !opts.ao_radius.is_finite() || opts.ao_radius <= 0.0 {
        return Err(BakeError::InvalidParam("ao"));
    }
    low_poly.validate()?;
    high_poly.validate()?;

    let low_samples = low_poly.rasterize_uv_samples(opts.width, opts.height, opts.max_dim)?;
    let n = opts.width * opts.height;

    let mut hit_mask = vec![false; n];
    let mut island_ids = vec![0_u32; n];
    let mut material_ids = vec![0_u32; n];
    let mut tangent_normals = vec![[0.0_f32, 0.0, 1.0]; n];
    let mut curvature = vec![0.0_f32; n];
    let mut ao = vec![1.0_f32; n];
    let mut thickness = vec![0.0_f32; n];

    let dirs = cosine_hemisphere_dirs(opts.ao_samples);

    for (idx, maybe_low) in low_samples.iter().enumerate() {
        let Some(low) = maybe_low else {
            continue;
        };
        let hit = trace_cage_ray(high_poly, low.world_pos, low.normal, opts.cage_distance)
            .ok_or(BakeError::UnmatchedLowTexels)?;

        hit_mask[idx] = true;
        island_ids[idx] = low.island_id;
        material_ids[idx] = high_poly.triangles[hit.tri_idx].material_id;

        // Project high-poly normal into low-poly tangent basis (T, B, N).
        let nx = hit.normal.dot(low.tangent) as f32;
        let ny = hit.normal.dot(low.bitangent) as f32;
        let nz = hit.normal.dot(low.normal) as f32;
        let len = (nx * nx + ny * ny + nz * nz).sqrt().max(1e-7);
        tangent_normals[idx] = [nx / len, ny / len, nz / len];

        if opts.compute_curvature {
            curvature[idx] = sample_mean_curvature(high_poly, hit.pos, hit.normal, opts.curvature_step, opts.cage_distance);
        }
        if opts.compute_ao {
            ao[idx] = sample_cosine_ao(high_poly, hit.pos, hit.normal, &dirs, opts.ao_radius);
        }
        if opts.compute_thickness {
            thickness[idx] = sample_thickness(high_poly, hit.pos, hit.normal, opts.ao_radius * 4.0)
                .ok_or(BakeError::OpenThicknessSurface)?;
        }
    }

    // Apply Voronoi-bounded UV island padding (zero cross-island bleed).
    dilate_bake_padding(
        opts.width,
        opts.height,
        opts.padding_px,
        &mut island_ids,
        &mut material_ids,
        &mut tangent_normals,
        &mut curvature,
        &mut ao,
        &mut thickness,
    );

    let tangent_normals_rgba8 = tangent_normals
        .iter()
        .enumerate()
        .map(|(i, nvec)| {
            if island_ids[i] == 0 {
                [128, 128, 255, 0]
            } else {
                [
                    ((nvec[0] * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8,
                    ((nvec[1] * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8,
                    ((nvec[2] * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8,
                    255,
                ]
            }
        })
        .collect();

    Ok(BakeResult {
        width: opts.width,
        height: opts.height,
        hit_mask,
        island_ids,
        material_ids,
        tangent_normals,
        tangent_normals_rgba8,
        curvature,
        ao,
        thickness,
    })
}

#[allow(clippy::too_many_arguments)]
fn dilate_bake_padding(
    width: usize,
    height: usize,
    padding_px: usize,
    island_ids: &mut [u32],
    material_ids: &mut [u32],
    tangent_normals: &mut [[f32; 3]],
    curvature: &mut [f32],
    ao: &mut [f32],
    thickness: &mut [f32],
) {
    let mut dist = vec![u32::MAX; width * height];
    for (i, d) in dist.iter_mut().enumerate() {
        if island_ids[i] != 0 {
            *d = 0;
        }
    }

    let dirs: [(isize, isize); 4] = [(-1, 0), (1, 0), (0, -1), (0, 1)];
    for step in 1..=(padding_px as u32) {
        let prev_islands = island_ids.to_vec();
        let prev_mats = material_ids.to_vec();
        let prev_norms = tangent_normals.to_vec();
        let prev_curv = curvature.to_vec();
        let prev_ao = ao.to_vec();
        let prev_thick = thickness.to_vec();

        for py in 0..height {
            for px in 0..width {
                let idx = py * width + px;
                if prev_islands[idx] != 0 {
                    continue;
                }
                // Pick unique nearest filled neighbor strictly belonging to one island (never mix islands).
                let mut candidate_idx = None;
                for (dx, dy) in dirs {
                    let nx = px as isize + dx;
                    let ny = py as isize + dy;
                    if nx >= 0 && nx < width as isize && ny >= 0 && ny < height as isize {
                        let nidx = (ny as usize) * width + (nx as usize);
                        if prev_islands[nidx] != 0 {
                            candidate_idx = Some(nidx);
                            break;
                        }
                    }
                }
                if let Some(src) = candidate_idx {
                    dist[idx] = step;
                    island_ids[idx] = prev_islands[src];
                    material_ids[idx] = prev_mats[src];
                    tangent_normals[idx] = prev_norms[src];
                    curvature[idx] = prev_curv[src];
                    ao[idx] = prev_ao[src];
                    thickness[idx] = prev_thick[src];
                }
            }
        }
    }
}

fn trace_cage_ray(
    high: &MeshSurface,
    low_pos: Vec3,
    low_normal: Vec3,
    cage_dist: f64,
) -> Option<RayHit> {
    let origin = low_pos.add(low_normal.scale(cage_dist));
    let dir = low_normal.scale(-1.0);
    let max_t = 2.0 * cage_dist;
    let mut best_signed_dist = f64::INFINITY;
    let mut best: Option<RayHit> = None;

    for (ti, tri) in high.triangles.iter().enumerate() {
        let v0 = high.vertices[tri.indices[0]];
        let v1 = high.vertices[tri.indices[1]];
        let v2 = high.vertices[tri.indices[2]];
        if let Some((t, bary)) = ray_triangle(origin, dir, v0.pos, v1.pos, v2.pos, max_t) {
            let signed_dist = (t - cage_dist).abs();
            if signed_dist < best_signed_dist {
                best_signed_dist = signed_dist;
                let n = v0
                    .normal
                    .scale(bary[0])
                    .add(v1.normal.scale(bary[1]))
                    .add(v2.normal.scale(bary[2]))
                    .normalized()?;
                let pos = origin.add(dir.scale(t));
                best = Some(RayHit {
                    tri_idx: ti,
                    pos,
                    normal: n,
                });
            }
        }
    }
    if best.is_some() {
        return best;
    }

    // Closest-point fallback within cage distance
    let mut best_d2 = cage_dist * cage_dist;
    for (ti, tri) in high.triangles.iter().enumerate() {
        let v0 = high.vertices[tri.indices[0]];
        let v1 = high.vertices[tri.indices[1]];
        let v2 = high.vertices[tri.indices[2]];
        let (pt, bary) = closest_point_on_triangle(low_pos, v0.pos, v1.pos, v2.pos);
        let d2 = pt.sub(low_pos).length_sq();
        if d2 <= best_d2 {
            best_d2 = d2;
            let n = v0
                .normal
                .scale(bary[0])
                .add(v1.normal.scale(bary[1]))
                .add(v2.normal.scale(bary[2]))
                .normalized()?;
            best = Some(RayHit {
                tri_idx: ti,
                pos: pt,
                normal: n,
            });
        }
    }
    best
}

fn sample_mean_curvature(
    high: &MeshSurface,
    pos: Vec3,
    normal: Vec3,
    step: f64,
    cage_dist: f64,
) -> f32 {
    let any = if normal.x.abs() < 0.8 {
        Vec3::new(1.0, 0.0, 0.0)
    } else {
        Vec3::new(0.0, 1.0, 0.0)
    };
    let e1 = normal.cross(any).normalized().unwrap_or(Vec3::new(1.0, 0.0, 0.0));
    let e2 = normal.cross(e1).normalized().unwrap_or(Vec3::new(0.0, 1.0, 0.0));

    let sample_at = |offset: Vec3| -> Option<Vec3> {
        let probe = pos.add(offset);
        trace_cage_ray(high, probe, normal, cage_dist).map(|h| h.normal)
    };

    let (Some(np1), Some(nm1), Some(np2), Some(nm2)) = (
        sample_at(e1.scale(step)),
        sample_at(e1.scale(-step)),
        sample_at(e2.scale(step)),
        sample_at(e2.scale(-step)),
    ) else {
        return 0.0;
    };

    let d1 = np1.sub(nm1).dot(e1) / (2.0 * step);
    let d2 = np2.sub(nm2).dot(e2) / (2.0 * step);
    (0.5 * (d1 + d2)) as f32
}

fn sample_cosine_ao(
    high: &MeshSurface,
    pos: Vec3,
    normal: Vec3,
    local_dirs: &[[f64; 3]],
    radius: f64,
) -> f32 {
    let any = if normal.x.abs() < 0.8 {
        Vec3::new(1.0, 0.0, 0.0)
    } else {
        Vec3::new(0.0, 1.0, 0.0)
    };
    let t = normal.cross(any).normalized().unwrap_or(Vec3::new(1.0, 0.0, 0.0));
    let b = normal.cross(t);
    let origin = pos.add(normal.scale(1e-4));

    let mut unoccluded = 0_usize;
    for d in local_dirs {
        let dir = t.scale(d[0]).add(b.scale(d[1])).add(normal.scale(d[2]));
        if !any_hit(high, origin, dir, radius) {
            unoccluded += 1;
        }
    }
    unoccluded as f32 / local_dirs.len() as f32
}

fn sample_thickness(high: &MeshSurface, pos: Vec3, normal: Vec3, max_dist: f64) -> Option<f32> {
    let origin = pos.sub(normal.scale(1e-4));
    let dir = normal.scale(-1.0);
    let mut best_t: Option<f64> = None;

    for tri in &high.triangles {
        let v0 = high.vertices[tri.indices[0]];
        let v1 = high.vertices[tri.indices[1]];
        let v2 = high.vertices[tri.indices[2]];
        if let Some((t, bary)) = ray_triangle_two_sided(origin, dir, v0.pos, v1.pos, v2.pos, max_dist) {
            if t <= 1e-4 {
                continue;
            }
            let hit_n = v0
                .normal
                .scale(bary[0])
                .add(v1.normal.scale(bary[1]))
                .add(v2.normal.scale(bary[2]));
            // Opposite wall of closed volume has normal aligned with inward ray (`dot(dir) > 0`)
            if hit_n.dot(dir) > 0.0 {
                best_t = Some(best_t.map_or(t, |cur| cur.min(t)));
            }
        }
    }
    best_t.map(|v| (v + 1e-4) as f32)
}

fn any_hit(high: &MeshSurface, origin: Vec3, dir: Vec3, max_t: f64) -> bool {
    for tri in &high.triangles {
        let v0 = high.vertices[tri.indices[0]].pos;
        let v1 = high.vertices[tri.indices[1]].pos;
        let v2 = high.vertices[tri.indices[2]].pos;
        if let Some((t, _)) = ray_triangle_two_sided(origin, dir, v0, v1, v2, max_t)
            && t > 1e-4
        {
            return true;
        }
    }
    false
}

fn cosine_hemisphere_dirs(count: usize) -> Vec<[f64; 3]> {
    let mut out = Vec::with_capacity(count);
    let golden = std::f64::consts::PI * (3.0 - 5.0_f64.sqrt());
    for i in 0..count {
        let u1 = (i as f64 + 0.5) / count as f64;
        let r = u1.sqrt();
        let phi = (i as f64) * golden;
        let x = r * phi.cos();
        let y = r * phi.sin();
        let z = (1.0 - u1).max(0.0).sqrt();
        out.push([x, y, z]);
    }
    out
}

fn ray_triangle(
    orig: Vec3,
    dir: Vec3,
    v0: Vec3,
    v1: Vec3,
    v2: Vec3,
    max_t: f64,
) -> Option<(f64, [f64; 3])> {
    ray_triangle_two_sided(orig, dir, v0, v1, v2, max_t)
}

fn ray_triangle_two_sided(
    orig: Vec3,
    dir: Vec3,
    v0: Vec3,
    v1: Vec3,
    v2: Vec3,
    max_t: f64,
) -> Option<(f64, [f64; 3])> {
    let e1 = v1.sub(v0);
    let e2 = v2.sub(v0);
    let h = dir.cross(e2);
    let a = e1.dot(h);
    if a.abs() <= 1e-12 {
        return None;
    }
    let f = 1.0 / a;
    let s = orig.sub(v0);
    let u = f * s.dot(h);
    if !(-1e-6..=1.0 + 1e-6).contains(&u) {
        return None;
    }
    let q = s.cross(e1);
    let v = f * dir.dot(q);
    if v < -1e-6 || u + v > 1.0 + 1e-6 {
        return None;
    }
    let t = f * e2.dot(q);
    if (0.0..=max_t).contains(&t) {
        let w = (1.0 - u - v).max(0.0);
        let u = u.clamp(0.0, 1.0);
        let v = v.clamp(0.0, 1.0);
        let sum = (w + u + v).max(1e-12);
        Some((t, [w / sum, u / sum, v / sum]))
    } else {
        None
    }
}

fn closest_point_on_triangle(p: Vec3, a: Vec3, b: Vec3, c: Vec3) -> (Vec3, [f64; 3]) {
    let ab = b.sub(a);
    let ac = c.sub(a);
    let ap = p.sub(a);
    let d1 = ab.dot(ap);
    let d2 = ac.dot(ap);
    if d1 <= 0.0 && d2 <= 0.0 {
        return (a, [1.0, 0.0, 0.0]);
    }
    let bp = p.sub(b);
    let d3 = ab.dot(bp);
    let d4 = ac.dot(bp);
    if d3 >= 0.0 && d4 <= d3 {
        return (b, [0.0, 1.0, 0.0]);
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        let v = d1 / (d1 - d3);
        return (a.add(ab.scale(v)), [1.0 - v, v, 0.0]);
    }
    let cp = p.sub(c);
    let d5 = ab.dot(cp);
    let d6 = ac.dot(cp);
    if d6 >= 0.0 && d5 <= d6 {
        return (c, [0.0, 0.0, 1.0]);
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        let w = d2 / (d2 - d6);
        return (a.add(ac.scale(w)), [1.0 - w, 0.0, w]);
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        let w = (d4 - d3) / ((d4 - d3) + (d5 - d6));
        return (b.add(c.sub(b).scale(w)), [0.0, 1.0 - w, w]);
    }
    let denom = 1.0 / (va + vb + vc);
    let v = vb * denom;
    let w = vc * denom;
    let u = 1.0 - v - w;
    (a.add(ab.scale(v)).add(ac.scale(w)), [u, v, w])
}

/// Evaluates world-space normal reconstruction angular error (degrees) from quantized/float tangent normals.
#[must_use]
pub fn tangent_normal_error_deg(sample: &TexelSample, ts: [f32; 3], ref_world_normal: Vec3) -> f64 {
    let recon = sample
        .tangent
        .scale(f64::from(ts[0]))
        .add(sample.bitangent.scale(f64::from(ts[1])))
        .add(sample.normal.scale(f64::from(ts[2])))
        .normalized()
        .unwrap_or(sample.normal);
    let r = ref_world_normal.normalized().unwrap_or(sample.normal);
    recon.dot(r).clamp(-1.0, 1.0).acos().to_degrees()
}
