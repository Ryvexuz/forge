use std::collections::BTreeMap;

use rigid_body::{Quat, Vec3};
use scene::character::ColliderPrimitive;

use crate::math::{
    TriFeature, closest_point_triangle, closest_points_segment_segment, v3_from_f32, v3_from_f64,
};
use crate::spatial_hash::AabbSpatialHash;

#[derive(Debug, Clone)]
pub struct TriColliderMesh {
    pub verts: Vec<Vec3>,
    pub tris: Vec<[u32; 3]>,
    pub face_normals: Vec<Vec3>,
    pub vert_normals: Vec<Vec3>,
    pub edge_normals: Vec<[Vec3; 3]>,
    pub edge_is_boundary: Vec<[bool; 3]>,
    pub vert_is_boundary: Vec<bool>,
    pub tri_aabbs: Vec<(Vec3, Vec3)>,
    pub tri_hash: AabbSpatialHash,
    pub coarse_tri_hash: AabbSpatialHash,
    coarse_cell_size: f64,
    coarse_ready: bool,
    pub aabb_min: Vec3,
    pub aabb_max: Vec3,
    pub edges: Vec<[u32; 2]>,
    pub edge_normals_list: Vec<Vec3>,
    pub edge_is_boundary_list: Vec<bool>,
    pub edge_aabbs: Vec<(Vec3, Vec3)>,
    pub edge_hash: AabbSpatialHash,
    cell_size: f64,
    tri_edge_ids: Vec<[usize; 3]>,
    edge_adj_tris: Vec<Vec<usize>>,
    tri_angles_scratch: Vec<[f64; 3]>,
}

#[derive(Debug, Clone, Copy)]
pub struct MeshQueryHit {
    pub closest_point: Vec3,
    pub normal: Vec3,
    pub signed_distance: f64,
    pub distance: f64,
    pub is_boundary: bool,
    pub off_open_rim: bool,
}

#[inline]
fn canon_edge(a: u32, b: u32) -> (u32, u32) {
    if a < b { (a, b) } else { (b, a) }
}

impl TriColliderMesh {
    pub fn from_parts<'a, I>(parts: I, cell_size: f64) -> Self
    where
        I: IntoIterator<Item = (&'a [Vec3], &'a [[u32; 3]])>,
    {
        let mut verts = Vec::new();
        let mut tris = Vec::new();

        for (p_slice, t_slice) in parts {
            let base = verts.len() as u32;
            verts.extend_from_slice(p_slice);
            for &[a, b, c] in t_slice {
                tris.push([base + a, base + b, base + c]);
            }
        }

        let num_v = verts.len();
        let num_t = tris.len();

        let mut edge_to_id: BTreeMap<(u32, u32), usize> = BTreeMap::new();
        let mut edges = Vec::new();
        let mut edge_adj_tris: Vec<Vec<usize>> = Vec::new();
        let mut tri_edge_ids = vec![[0usize; 3]; num_t];

        for (ti, &[ia, ib, ic]) in tris.iter().enumerate() {
            for (k, (u, v)) in [(ia, ib), (ib, ic), (ic, ia)].into_iter().enumerate() {
                let key = canon_edge(u, v);
                let eid = if let Some(&id) = edge_to_id.get(&key) {
                    id
                } else {
                    let id = edges.len();
                    edge_to_id.insert(key, id);
                    edges.push([key.0, key.1]);
                    edge_adj_tris.push(Vec::with_capacity(2));
                    id
                };
                tri_edge_ids[ti][k] = eid;
                edge_adj_tris[eid].push(ti);
            }
        }

        let mut vert_is_boundary = vec![false; num_v];
        let mut edge_is_boundary_list = Vec::with_capacity(edges.len());
        for (eid, adj) in edge_adj_tris.iter().enumerate() {
            let is_b = adj.len() == 1;
            edge_is_boundary_list.push(is_b);
            if is_b {
                let [u, v] = edges[eid];
                vert_is_boundary[u as usize] = true;
                vert_is_boundary[v as usize] = true;
            }
        }

        let mut edge_is_boundary = vec![[false; 3]; num_t];
        for ti in 0..num_t {
            for k in 0..3 {
                edge_is_boundary[ti][k] = edge_is_boundary_list[tri_edge_ids[ti][k]];
            }
        }

        let cell = cell_size.max(0.006);
        let mut mesh = Self {
            verts,
            tris,
            face_normals: vec![Vec3::ZERO; num_t],
            vert_normals: vec![Vec3::ZERO; num_v],
            edge_normals: vec![[Vec3::ZERO; 3]; num_t],
            edge_is_boundary,
            vert_is_boundary,
            tri_aabbs: vec![(Vec3::ZERO, Vec3::ZERO); num_t],
            tri_hash: AabbSpatialHash::build(&[], cell),
            coarse_tri_hash: AabbSpatialHash::build(&[], (cell * 4.0).clamp(0.045, 0.055)),
            coarse_cell_size: (cell * 4.0).clamp(0.045, 0.055),
            coarse_ready: false,
            aabb_min: Vec3::ZERO,
            aabb_max: Vec3::ZERO,
            edges,
            edge_normals_list: vec![Vec3::ZERO; edge_adj_tris.len()],
            edge_is_boundary_list,
            edge_aabbs: vec![(Vec3::ZERO, Vec3::ZERO); edge_adj_tris.len()],
            edge_hash: AabbSpatialHash::build(&[], cell),
            cell_size: cell,
            tri_edge_ids,
            edge_adj_tris,
            tri_angles_scratch: vec![[0.0; 3]; num_t],
        };
        mesh.recompute_geometry(1);
        mesh
    }

    pub fn update_parts<'a, I>(&mut self, parts: I)
    where
        I: IntoIterator<Item = &'a [Vec3]>,
    {
        self.update_parts_with_threads(parts, 1);
    }

    pub fn update_parts_with_threads<'a, I>(&mut self, parts: I, threads: usize)
    where
        I: IntoIterator<Item = &'a [Vec3]>,
    {
        let mut offset = 0usize;
        for slice in parts {
            let end = offset + slice.len();
            self.verts[offset..end].copy_from_slice(slice);
            offset = end;
        }
        self.recompute_geometry(threads);
    }

    fn recompute_geometry(&mut self, threads: usize) {
        let num_t = self.tris.len();
        let verts = &self.verts;
        let tris = &self.tris;

        let compute_tri_chunk = |t_slice: &[[u32; 3]],
                                 aabbs_out: &mut [(Vec3, Vec3)],
                                 fn_out: &mut [Vec3],
                                 ang_out: &mut [[f64; 3]]| {
            for (i, &[ia, ib, ic]) in t_slice.iter().enumerate() {
                let a = verts[ia as usize];
                let b = verts[ib as usize];
                let c = verts[ic as usize];
                aabbs_out[i] = (a.min(b).min(c), a.max(b).max(c));

                let cross = (b - a).cross(c - a);
                let area2 = cross.norm();
                if area2 > 1e-18 && area2.is_finite() {
                    fn_out[i] = cross * (1.0 / area2);
                    let pts = [a, b, c];
                    let mut angles = [0.0_f64; 3];
                    for k in 0..3 {
                        let p0 = pts[k];
                        let e1 = (pts[(k + 1) % 3] - p0).normalized_or_zero();
                        let e2 = (pts[(k + 2) % 3] - p0).normalized_or_zero();
                        let angle = e1.dot(e2).clamp(-1.0, 1.0).acos();
                        if angle.is_finite() && angle > 0.0 {
                            angles[k] = angle;
                        }
                    }
                    ang_out[i] = angles;
                } else {
                    fn_out[i] = Vec3::ZERO;
                    ang_out[i] = [0.0; 3];
                }
            }
        };

        if num_t >= 4096 && threads > 1 {
            let t = threads.min(8);
            let chunk = num_t.div_ceil(t);
            std::thread::scope(|scope| {
                let mut rem_aabb = self.tri_aabbs.as_mut_slice();
                let mut rem_fn = self.face_normals.as_mut_slice();
                let mut rem_ang = self.tri_angles_scratch.as_mut_slice();
                let mut off = 0usize;
                while off < num_t {
                    let take = chunk.min(num_t - off);
                    let t_slice = &tris[off..off + take];
                    let (a_h, a_t) = rem_aabb.split_at_mut(take);
                    let (f_h, f_t) = rem_fn.split_at_mut(take);
                    let (g_h, g_t) = rem_ang.split_at_mut(take);
                    rem_aabb = a_t;
                    rem_fn = f_t;
                    rem_ang = g_t;
                    off += take;
                    scope.spawn(move || compute_tri_chunk(t_slice, a_h, f_h, g_h));
                }
            });
        } else {
            compute_tri_chunk(
                tris,
                &mut self.tri_aabbs,
                &mut self.face_normals,
                &mut self.tri_angles_scratch,
            );
        }

        // Deterministic sequential vertex-normal scatter for bit-identical accumulation
        self.vert_normals.fill(Vec3::ZERO);
        for (ti, &[ia, ib, ic]) in self.tris.iter().enumerate() {
            let n = self.face_normals[ti];
            if n.norm_sq() > 0.0 {
                let angs = self.tri_angles_scratch[ti];
                self.vert_normals[ia as usize] += n * angs[0];
                self.vert_normals[ib as usize] += n * angs[1];
                self.vert_normals[ic as usize] += n * angs[2];
            }
        }

        for vn in &mut self.vert_normals {
            *vn = vn.normalized_or_zero();
        }

        let num_e = self.edges.len();
        let face_normals = &self.face_normals;
        let edges = &self.edges;
        let edge_adj_tris = &self.edge_adj_tris;

        let compute_edge_chunk = |e_slice: &[[u32; 2]],
                                  adj_slice: &[Vec<usize>],
                                  en_out: &mut [Vec3],
                                  ea_out: &mut [(Vec3, Vec3)]| {
            for (i, adj) in adj_slice.iter().enumerate() {
                let mut sum = Vec3::ZERO;
                for &ti in adj {
                    sum += face_normals[ti];
                }
                en_out[i] = sum.normalized_or_zero();
                let [u, v] = e_slice[i];
                let pu = verts[u as usize];
                let pv = verts[v as usize];
                ea_out[i] = (pu.min(pv), pu.max(pv));
            }
        };

        if num_e >= 4096 && threads > 1 {
            let t = threads.min(8);
            let chunk = num_e.div_ceil(t);
            std::thread::scope(|scope| {
                let mut rem_en = self.edge_normals_list.as_mut_slice();
                let mut rem_ea = self.edge_aabbs.as_mut_slice();
                let mut off = 0usize;
                while off < num_e {
                    let take = chunk.min(num_e - off);
                    let e_s = &edges[off..off + take];
                    let adj_s = &edge_adj_tris[off..off + take];
                    let (en_h, en_t) = rem_en.split_at_mut(take);
                    let (ea_h, ea_t) = rem_ea.split_at_mut(take);
                    rem_en = en_t;
                    rem_ea = ea_t;
                    off += take;
                    scope.spawn(move || compute_edge_chunk(e_s, adj_s, en_h, ea_h));
                }
            });
        } else {
            compute_edge_chunk(
                edges,
                edge_adj_tris,
                &mut self.edge_normals_list,
                &mut self.edge_aabbs,
            );
        }

        for ti in 0..num_t {
            let fn_t = self.face_normals[ti];
            for k in 0..3 {
                let en = self.edge_normals_list[self.tri_edge_ids[ti][k]];
                self.edge_normals[ti][k] = if en.norm_sq() > 1e-12 { en } else { fn_t };
            }
        }

        self.tri_hash.rebuild(&self.tri_aabbs, self.cell_size, threads);
        self.edge_hash.rebuild(&self.edge_aabbs, self.cell_size, threads);
        self.coarse_ready = false;
        if self.verts.is_empty() {
            self.aabb_min = Vec3::ZERO;
            self.aabb_max = Vec3::ZERO;
        } else {
            let mut bmin = self.verts[0];
            let mut bmax = self.verts[0];
            for &v in &self.verts[1..] {
                bmin = bmin.min(v);
                bmax = bmax.max(v);
            }
            self.aabb_min = bmin;
            self.aabb_max = bmax;
        }
    }

    pub fn rebuild_coarse(&mut self, threads: usize) {
        if !self.coarse_ready && !self.tri_aabbs.is_empty() {
            self.coarse_tri_hash
                .rebuild(&self.tri_aabbs, self.coarse_cell_size, threads);
            self.coarse_ready = true;
        }
    }

    pub fn from_submesh_f32(positions: &[[f32; 3]], indices: &[[u32; 3]], cell_size: f64) -> Self {
        let verts: Vec<Vec3> = positions.iter().map(|&p| v3_from_f32(p)).collect();
        Self::from_parts([(verts.as_slice(), indices)], cell_size)
    }

    pub fn query_point(
        &self,
        p: Vec3,
        search_radius: f64,
        stamp: &mut [u32],
        stamp_id: u32,
        candidates: &mut Vec<u32>,
    ) -> Option<MeshQueryHit> {
        if self.tris.is_empty()
            || p.x + search_radius < self.aabb_min.x
            || p.x - search_radius > self.aabb_max.x
            || p.y + search_radius < self.aabb_min.y
            || p.y - search_radius > self.aabb_max.y
            || p.z + search_radius < self.aabb_min.z
            || p.z - search_radius > self.aabb_max.z
        {
            return None;
        }
        let mut best_tri = usize::MAX;
        let mut best_q = Vec3::ZERO;
        let mut best_feat = TriFeature::Face;
        let mut best_sdist = 0.0_f64;
        let mut best_d2 = search_radius * search_radius;

        let scan_candidates = |cands: &[u32],
                               best_d2: &mut f64,
                               best_tri: &mut usize,
                               best_q: &mut Vec3,
                               best_feat: &mut TriFeature,
                               best_sdist: &mut f64| {
            for &ti_u32 in cands.iter() {
                let ti = ti_u32 as usize;
                let fn_t = self.face_normals[ti];
                if fn_t.norm_sq() <= 1e-12 {
                    continue;
                }
                let (bmin, bmax) = self.tri_aabbs[ti];
                let dx = (bmin.x - p.x).max(0.0).max(p.x - bmax.x);
                let dy = (bmin.y - p.y).max(0.0).max(p.y - bmax.y);
                let dz = (bmin.z - p.z).max(0.0).max(p.z - bmax.z);
                if dx * dx + dy * dy + dz * dz > *best_d2 + 1e-18 {
                    continue;
                }

                let [ia, ib, ic] = self.tris[ti];
                let (q, _, feat) = closest_point_triangle(
                    p,
                    self.verts[ia as usize],
                    self.verts[ib as usize],
                    self.verts[ic as usize],
                );
                let diff = p - q;
                let d2 = diff.norm_sq();
                if d2 > *best_d2 + 1e-18 {
                    continue;
                }
                let n_p = self.feature_normal(ti, feat);
                let sdist = diff.dot(n_p);

                if d2 + 1e-14 < *best_d2
                    || (*best_tri != usize::MAX && d2 <= *best_d2 + 1e-14 && sdist > *best_sdist)
                {
                    *best_d2 = d2;
                    *best_tri = ti;
                    *best_q = q;
                    *best_feat = feat;
                    *best_sdist = sdist;
                }
            }
        };

        // Fast exact hierarchical box check: if a triangle lies within `fast_r` (d2 <= fast_r^2),
        // no triangle outside `[p - fast_r, p + fast_r]` can be closer, avoiding coarse cell scans.
        let fast_r = self.cell_size.max(0.012);
        if search_radius > fast_r * 1.5 {
            let rf = Vec3::splat(fast_r);
            self.tri_hash
                .query_aabb(p - rf, p + rf, stamp, stamp_id, candidates);
            let mut fast_d2 = fast_r * fast_r;
            scan_candidates(
                candidates,
                &mut fast_d2,
                &mut best_tri,
                &mut best_q,
                &mut best_feat,
                &mut best_sdist,
            );
            if best_tri != usize::MAX {
                best_d2 = fast_d2;
            } else if search_radius > fast_r * 2.5 {
                for &ti_u32 in candidates.iter() {
                    stamp[ti_u32 as usize] = 0;
                }
                let mid_r = (search_radius * 0.55).max(fast_r * 1.6);
                let rm = Vec3::splat(mid_r);
                self.tri_hash
                    .query_aabb(p - rm, p + rm, stamp, stamp_id, candidates);
                let mut mid_d2 = mid_r * mid_r;
                scan_candidates(
                    candidates,
                    &mut mid_d2,
                    &mut best_tri,
                    &mut best_q,
                    &mut best_feat,
                    &mut best_sdist,
                );
                if best_tri != usize::MAX {
                    best_d2 = mid_d2;
                }
            }
        }
        if best_tri == usize::MAX {
            if search_radius > fast_r * 1.5 {
                for &ti_u32 in candidates.iter() {
                    stamp[ti_u32 as usize] = 0;
                }
            }
            let r = Vec3::splat(search_radius);
            if search_radius > fast_r * 1.5 && self.coarse_ready {
                self.coarse_tri_hash
                    .query_aabb(p - r, p + r, stamp, stamp_id, candidates);
            } else {
                self.tri_hash
                    .query_aabb(p - r, p + r, stamp, stamp_id, candidates);
            }
            scan_candidates(
                candidates,
                &mut best_d2,
                &mut best_tri,
                &mut best_q,
                &mut best_feat,
                &mut best_sdist,
            );
        }

        if best_tri == usize::MAX {
            return None;
        }

        let n = self.feature_normal(best_tri, best_feat);
        if n.norm_sq() <= 1e-12 {
            return None;
        }
        let diff = p - best_q;
        let sdist = diff.dot(n);
        let dist = best_d2.sqrt();

        let is_boundary = match best_feat {
            TriFeature::Face => false,
            TriFeature::Edge(e) => self.edge_is_boundary[best_tri][e],
            TriFeature::Vertex(k) => self.vert_is_boundary[self.tris[best_tri][k] as usize],
        };

        let tangential = diff - n * sdist;
        let off_open_rim = is_boundary && tangential.norm() > 0.0015;

        Some(MeshQueryHit {
            closest_point: best_q,
            normal: n,
            signed_distance: sdist,
            distance: dist,
            is_boundary,
            off_open_rim,
        })
    }

    #[inline]
    fn feature_normal(&self, ti: usize, feat: TriFeature) -> Vec3 {
        let fn_t = self.face_normals[ti];
        let raw = match feat {
            TriFeature::Face => fn_t,
            TriFeature::Edge(e) => self.edge_normals[ti][e],
            TriFeature::Vertex(k) => self.vert_normals[self.tris[ti][k] as usize],
        };
        if raw.norm_sq() > 1e-12 { raw } else { fn_t }
    }
}

/// Resolves penetration of a single point `p` against `mesh` if `signed_distance < margin`.
/// Returns `true` if `p` was moved.
#[allow(clippy::too_many_arguments)]
pub fn resolve_point_mesh_collision(
    p: &mut Vec3,
    mesh: &TriColliderMesh,
    margin: f64,
    search_radius: f64,
    ignore_open_rim: bool,
    stamp: &mut [u32],
    stamp_id: &mut u32,
    candidates: &mut Vec<u32>,
) -> bool {
    *stamp_id = stamp_id.wrapping_add(1).max(1);
    if *stamp_id == 1 {
        stamp.fill(0);
    }
    let Some(hit) = mesh.query_point(*p, search_radius, stamp, *stamp_id, candidates) else {
        return false;
    };
    if ignore_open_rim && hit.off_open_rim {
        return false;
    }
    if hit.signed_distance < margin && hit.signed_distance > -search_radius {
        *p = hit.closest_point + hit.normal * margin;
        return true;
    }
    false
}

/// Iterative multi-face point projection for concave folds and deep overlap rescue.
#[allow(clippy::too_many_arguments)]
pub fn resolve_point_mesh_collision_iter(
    p: &mut Vec3,
    mesh: &TriColliderMesh,
    margin: f64,
    search_radius: f64,
    ignore_open_rim: bool,
    max_iters: usize,
    stamp: &mut [u32],
    stamp_id: &mut u32,
    candidates: &mut Vec<u32>,
) -> bool {
    let mut moved = false;
    for _ in 0..max_iters {
        *stamp_id = stamp_id.wrapping_add(1).max(1);
        if *stamp_id == 1 {
            stamp.fill(0);
        }
        let Some(hit) = mesh.query_point(*p, search_radius, stamp, *stamp_id, candidates) else {
            break;
        };
        if ignore_open_rim && hit.off_open_rim {
            break;
        }
        if hit.signed_distance < margin && hit.signed_distance > -search_radius {
            let target = hit.closest_point + hit.normal * margin;
            if (*p - target).norm_sq() <= 1e-18 {
                break;
            }
            *p = target;
            moved = true;
        } else {
            break;
        }
    }
    moved
}

/// Resolves edge-edge penetration between dynamic segment `(p0, p1)` (with inverse masses `w0, w1`)
/// and nearby edges of `mesh`, pushing the closest dynamic point out to `margin`.
#[allow(clippy::too_many_arguments)]
pub fn resolve_edge_mesh_collision(
    p0: &mut Vec3,
    p1: &mut Vec3,
    w0: f64,
    w1: f64,
    mesh: &TriColliderMesh,
    margin: f64,
    search_radius: f64,
    ignore_open_rim: bool,
    stamp: &mut [u32],
    stamp_id: &mut u32,
    candidates: &mut Vec<u32>,
) {
    if (w0 <= 0.0 && w1 <= 0.0) || mesh.edges.is_empty() {
        return;
    }
    let r = Vec3::splat(search_radius);
    let qmin = p0.min(*p1) - r;
    let qmax = p0.max(*p1) + r;
    if qmax.x < mesh.aabb_min.x
        || qmin.x > mesh.aabb_max.x
        || qmax.y < mesh.aabb_min.y
        || qmin.y > mesh.aabb_max.y
        || qmax.z < mesh.aabb_min.z
        || qmin.z > mesh.aabb_max.z
    {
        return;
    }
    *stamp_id = stamp_id.wrapping_add(1).max(1);
    if *stamp_id == 1 {
        stamp.fill(0);
    }
    // Walk genuinely long segments in <= 6 cm AABB chunks so diagonal segments never query giant empty air boxes
    let seg_len = (*p1 - *p0).norm();
    if seg_len > 0.12 {
        let chunks = ((seg_len / 0.06).ceil() as usize).clamp(2, 16);
        let a0 = *p0;
        let d = *p1 - a0;
        candidates.clear();
        for c in 0..chunks {
            let t0 = (c as f64) / (chunks as f64);
            let t1 = ((c + 1) as f64) / (chunks as f64);
            let ca = a0 + d * t0;
            let cb = a0 + d * t1;
            let smin = ca.min(cb) - r;
            let smax = ca.max(cb) + r;
            mesh.edge_hash
                .query_aabb_append(smin, smax, stamp, *stamp_id, candidates);
        }
    } else {
        mesh.edge_hash
            .query_aabb(qmin, qmax, stamp, *stamp_id, candidates);
    }

    for &ei_u32 in candidates.iter() {
        let ei = ei_u32 as usize;
        if ignore_open_rim && mesh.edge_is_boundary_list[ei] {
            continue;
        }
        let (ebmin, ebmax) = mesh.edge_aabbs[ei];
        if ebmax.x < qmin.x
            || ebmin.x > qmax.x
            || ebmax.y < qmin.y
            || ebmin.y > qmax.y
            || ebmax.z < qmin.z
            || ebmin.z > qmax.z
        {
            continue;
        }
        let n_edge = mesh.edge_normals_list[ei];
        if n_edge.norm_sq() <= 1e-12 {
            continue;
        }
        let [sa, sb] = mesh.edges[ei];
        let a = mesh.verts[sa as usize];
        let b = mesh.verts[sb as usize];

        let (s, t, c_dyn, c_col) = closest_points_segment_segment(*p0, *p1, a, b);
        if t <= 0.02 || t >= 0.98 {
            continue;
        }
        let diff = c_dyn - c_col;
        let d2 = diff.norm_sq();
        if d2 > search_radius * search_radius {
            continue;
        }
        let sdist = diff.dot(n_edge);
        if sdist < margin && sdist > -0.025 {
            let lat = (diff - n_edge * sdist).norm();
            if lat <= margin * 2.5 + 0.003 {
                let corr = n_edge * (margin - sdist);
                let b0 = 1.0 - s;
                let b1 = s;
                let denom = w0 * b0 * b0 + w1 * b1 * b1;
                if denom > 1e-18 {
                    let s0 = (w0 * b0 / denom).min(1.5);
                    let s1 = (w1 * b1 / denom).min(1.5);
                    *p0 += corr * s0;
                    *p1 += corr * s1;
                }
            }
        }
    }
}

/// Pushes a point `p` strictly outside all character `ColliderPrimitive` capsules/ellipsoids.
pub fn resolve_point_primitives(
    p: &mut Vec3,
    colliders: &[ColliderPrimitive],
    bone_poses: &[(Vec3, Quat)],
    margin: f64,
) {
    for col in colliders {
        match col {
            ColliderPrimitive::Capsule {
                bone,
                a,
                b,
                radius_a,
                radius_b,
            } => {
                let (bp, br) = bone_poses[*bone];
                let wa = bp + br.rotate_vec3(v3_from_f64(*a));
                let wb = bp + br.rotate_vec3(v3_from_f64(*b));
                let ab = wb - wa;
                let ab2 = ab.norm_sq();
                let t = if ab2 > 1e-16 {
                    ((*p - wa).dot(ab) / ab2).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let c = wa + ab * t;
                let r = radius_a + t * (radius_b - radius_a) + margin;
                let diff = *p - c;
                let d2 = diff.norm_sq();
                if d2 < r * r {
                    let d = d2.sqrt();
                    let dir = if d > 1e-12 {
                        diff * (1.0 / d)
                    } else {
                        Vec3::Z
                    };
                    *p = c + dir * r;
                }
            }
            ColliderPrimitive::Ellipsoid {
                bone,
                center,
                axes,
                radii,
            } => {
                let (bp, br) = bone_poses[*bone];
                let wc = bp + br.rotate_vec3(v3_from_f64(*center));
                let ax0 = br.rotate_vec3(v3_from_f64(axes[0])).normalized_or_zero();
                let ax1 = br.rotate_vec3(v3_from_f64(axes[1])).normalized_or_zero();
                let ax2 = br.rotate_vec3(v3_from_f64(axes[2])).normalized_or_zero();
                let d = *p - wc;
                let lx = d.dot(ax0);
                let ly = d.dot(ax1);
                let lz = d.dot(ax2);
                let rx = radii[0] + margin;
                let ry = radii[1] + margin;
                let rz = radii[2] + margin;
                let q = Vec3::new(lx / rx, ly / ry, lz / rz);
                let qn = q.norm();
                if qn < 1.0 {
                    let q_unit = if qn > 1e-12 {
                        q * (1.0 / qn)
                    } else {
                        Vec3::Z
                    };
                    let surf_local = Vec3::new(q_unit.x * rx, q_unit.y * ry, q_unit.z * rz);
                    *p = wc + ax0 * surf_local.x + ax1 * surf_local.y + ax2 * surf_local.z;
                }
            }
        }
    }
}

/// Measures maximum penetration depth (> 0) of a triangle mesh's vertices and edge samples
/// against `collider` (`signed_distance < 0`).
pub fn measure_mesh_penetration(
    positions: &[Vec3],
    pin_weights: &[f32],
    edges: &[[u32; 2]],
    collider: &TriColliderMesh,
    ignore_open_rim: bool,
    search_radius: f64,
) -> f64 {
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(1, 8);
    measure_mesh_penetration_with_threads(
        positions,
        pin_weights,
        edges,
        collider,
        ignore_open_rim,
        search_radius,
        threads,
    )
}

pub fn measure_mesh_penetration_with_threads(
    positions: &[Vec3],
    pin_weights: &[f32],
    edges: &[[u32; 2]],
    collider: &TriColliderMesh,
    ignore_open_rim: bool,
    search_radius: f64,
    threads: usize,
) -> f64 {
    if collider.tris.is_empty() {
        return 0.0;
    }

    let check_verts = |v_start: usize, v_end: usize| -> f64 {
        let mut stamp = vec![0u32; collider.tris.len()];
        let mut stamp_id = 0u32;
        let mut candidates = Vec::with_capacity(64);
        let mut max_pen = 0.0_f64;
        for (vi, &pos) in positions.iter().enumerate().take(v_end).skip(v_start) {
            if pin_weights.get(vi).copied().unwrap_or(0.0) >= 0.999 {
                continue;
            }
            stamp_id = stamp_id.wrapping_add(1).max(1);
            if stamp_id == 1 {
                stamp.fill(0);
            }
            if let Some(hit) = collider.query_point(
                pos,
                search_radius,
                &mut stamp,
                stamp_id,
                &mut candidates,
            ) {
                if ignore_open_rim && hit.off_open_rim {
                    continue;
                }
                if hit.signed_distance < 0.0 && hit.signed_distance > -search_radius {
                    max_pen = max_pen.max(-hit.signed_distance);
                }
            }
        }
        max_pen
    };

    let check_edges = |edge_slice: &[[u32; 2]]| -> f64 {
        let mut stamp = vec![0u32; collider.tris.len()];
        let mut stamp_id = 0u32;
        let mut candidates = Vec::with_capacity(64);
        let mut max_pen = 0.0_f64;
        for &[ia, ib] in edge_slice {
            let w0 = pin_weights.get(ia as usize).copied().unwrap_or(0.0);
            let w1 = pin_weights.get(ib as usize).copied().unwrap_or(0.0);
            if w0 >= 0.999 && w1 >= 0.999 {
                continue;
            }
            let a = positions[ia as usize];
            let b = positions[ib as usize];
            for s in [0.25, 0.5, 0.75] {
                let p = a + (b - a) * s;
                stamp_id = stamp_id.wrapping_add(1).max(1);
                if stamp_id == 1 {
                    stamp.fill(0);
                }
                if let Some(hit) = collider.query_point(
                    p,
                    search_radius,
                    &mut stamp,
                    stamp_id,
                    &mut candidates,
                ) {
                    if ignore_open_rim && hit.off_open_rim {
                        continue;
                    }
                    if hit.signed_distance < 0.0 && hit.signed_distance > -search_radius {
                        max_pen = max_pen.max(-hit.signed_distance);
                    }
                }
            }
        }
        max_pen
    };

    if (positions.len() >= 1024 || edges.len() >= 1024) && threads > 1 {
        let t = threads.clamp(1, 8);
        std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(t * 2);
            let v_chunk = positions.len().div_ceil(t).max(1);
            let mut v_off = 0usize;
            while v_off < positions.len() {
                let v_end = (v_off + v_chunk).min(positions.len());
                handles.push(scope.spawn(move || check_verts(v_off, v_end)));
                v_off = v_end;
            }
            let e_chunk = edges.len().div_ceil(t).max(1);
            for es in edges.chunks(e_chunk) {
                handles.push(scope.spawn(move || check_edges(es)));
            }
            let mut max_pen = 0.0_f64;
            for h in handles {
                if let Ok(v) = h.join() {
                    max_pen = max_pen.max(v);
                }
            }
            max_pen
        })
    } else {
        check_verts(0, positions.len()).max(check_edges(edges))
    }
}
