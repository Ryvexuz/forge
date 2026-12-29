use std::collections::{BTreeMap, BTreeSet};

use rigid_body::Vec3;
use scene::character::SubMesh;

use crate::collision::{
    TriColliderMesh, resolve_edge_mesh_collision, resolve_point_mesh_collision,
    resolve_point_mesh_collision_iter,
};
use crate::config::SoftBodyConfig;
use crate::math::v3_from_f32;

#[derive(Debug, Clone)]
pub struct ClothEdge {
    pub a: usize,
    pub b: usize,
    pub rest_len: f64,
    pub is_seam: bool,
}

#[derive(Debug, Clone)]
pub struct ClothBend {
    pub v0: usize,
    pub v1: usize,
    pub v2: usize,
    pub v3: usize,
    pub rest_angle: f64,
}

#[derive(Debug, Clone)]
pub struct ClothMesh {
    pub submesh_index: usize,
    pub layer_id: u8,
    pub positions: Vec<Vec3>,
    pub prev_positions: Vec<Vec3>,
    pub velocities: Vec<Vec3>,
    pub inv_masses: Vec<f64>,
    pub pin_weights: Vec<f32>,
    pub skinned_targets: Vec<Vec3>,
    pub indices: Vec<[u32; 3]>,
    pub edges: Vec<ClothEdge>,
    pub raw_edges: Vec<[u32; 2]>,
    pub bends: Vec<ClothBend>,
    pub prev_in_contact: Vec<bool>,
    pub prev_raw_vels: Vec<Vec3>,
    stamp_scratch: Vec<u32>,
    candidates_scratch: Vec<u32>,
    before_col_scratch: Vec<Vec3>,
    col_disp_scratch: Vec<Vec3>,
    prev_vels_scratch: Vec<Vec3>,
    pinned_verts: Vec<usize>,
    kv_edge_dirs_scratch: Vec<Vec3>,
    moved_verts_scratch: Vec<bool>,
    next_moved_verts_scratch: Vec<bool>,
}

#[inline]
fn signed_dihedral(p0: Vec3, p1: Vec3, p2: Vec3, p3: Vec3) -> Option<f64> {
    let e = p1 - p0;
    let e_len = e.norm();
    if e_len <= 1e-12 {
        return None;
    }
    let eu = e * (1.0 / e_len);
    let n1 = e.cross(p2 - p0).normalized_or_zero();
    let n2 = (p3 - p0).cross(e).normalized_or_zero();
    if n1.norm_sq() <= 1e-12 || n2.norm_sq() <= 1e-12 {
        return None;
    }
    let sin_phi = n1.cross(n2).dot(eu);
    let cos_phi = n1.dot(n2).clamp(-1.0, 1.0);
    Some(sin_phi.atan2(cos_phi))
}

impl ClothMesh {
    pub fn from_submesh(
        submesh_index: usize,
        sub: &SubMesh,
        initial_skinned: &[Vec3],
    ) -> Self {
        let n = sub.positions.len();
        let rest_pos: Vec<Vec3> = sub.positions.iter().map(|&p| v3_from_f32(p)).collect();

        let mut inv_masses = Vec::with_capacity(n);
        for &pin in &sub.pin_weights {
            if pin >= 0.999 {
                inv_masses.push(0.0);
            } else {
                // Cloth vertex effective mass ~0.01 kg -> inv_mass = 100.0
                inv_masses.push(100.0);
            }
        }

        let mut seam_set: BTreeSet<(usize, usize)> = BTreeSet::new();
        for &[a, b] in &sub.seam_edges {
            let ua = a as usize;
            let ub = b as usize;
            seam_set.insert(if ua < ub { (ua, ub) } else { (ub, ua) });
        }

        // Map directed edge (u, v) -> opposite vertex w for dihedral bending
        let mut dir_edge_opp: BTreeMap<(usize, usize), usize> = BTreeMap::new();
        let mut unique_edges: BTreeSet<(usize, usize)> = BTreeSet::new();

        for &[ia, ib, ic] in &sub.indices {
            let (a, b, c) = (ia as usize, ib as usize, ic as usize);
            for (u, v, w) in [(a, b, c), (b, c, a), (c, a, b)] {
                dir_edge_opp.insert((u, v), w);
                unique_edges.insert(if u < v { (u, v) } else { (v, u) });
            }
        }
        for &(a, b) in &seam_set {
            unique_edges.insert((a, b));
        }

        let mut edges = Vec::with_capacity(unique_edges.len());
        let mut raw_edges = Vec::with_capacity(unique_edges.len());
        for &(a, b) in &unique_edges {
            let rest_len = (rest_pos[b] - rest_pos[a]).norm();
            if rest_len > 1e-9 {
                let is_seam = seam_set.contains(&(a, b));
                edges.push(ClothEdge {
                    a,
                    b,
                    rest_len,
                    is_seam,
                });
                raw_edges.push([a as u32, b as u32]);
            }
        }

        let mut bends = Vec::new();
        for &(u, v) in &unique_edges {
            if let (Some(&v2), Some(&v3)) = (dir_edge_opp.get(&(u, v)), dir_edge_opp.get(&(v, u)))
                && v2 != v3
                && let Some(ang) =
                    signed_dihedral(rest_pos[u], rest_pos[v], rest_pos[v2], rest_pos[v3])
            {
                bends.push(ClothBend {
                    v0: u,
                    v1: v,
                    v2,
                    v3,
                    rest_angle: ang,
                });
            }
        }

        let pinned_verts: Vec<usize> = (0..n)
            .filter(|&i| inv_masses[i] > 0.0 && f64::from(sub.pin_weights[i]) > 1e-6)
            .collect();
        let num_edges = edges.len();

        Self {
            submesh_index,
            layer_id: sub.layer_id,
            positions: initial_skinned.to_vec(),
            prev_positions: initial_skinned.to_vec(),
            velocities: vec![Vec3::ZERO; n],
            inv_masses,
            pin_weights: sub.pin_weights.clone(),
            skinned_targets: initial_skinned.to_vec(),
            indices: sub.indices.clone(),
            edges,
            raw_edges,
            bends,
            prev_in_contact: vec![false; n],
            prev_raw_vels: vec![Vec3::ZERO; n],
            stamp_scratch: Vec::new(),
            candidates_scratch: Vec::with_capacity(64),
            before_col_scratch: vec![Vec3::ZERO; n],
            col_disp_scratch: vec![Vec3::ZERO; n],
            prev_vels_scratch: vec![Vec3::ZERO; n],
            pinned_verts,
            kv_edge_dirs_scratch: vec![Vec3::ZERO; num_edges],
            moved_verts_scratch: vec![false; n],
            next_moved_verts_scratch: vec![false; n],
        }
    }

    pub fn update_skinned_targets(&mut self, targets: &[Vec3]) {
        self.skinned_targets.copy_from_slice(targets);
    }

    pub fn substep(
        &mut self,
        dt_sub: f64,
        gravity: Vec3,
        cfg: &SoftBodyConfig,
        skin_collider: &TriColliderMesh,
        inner_layer_collider: Option<&TriColliderMesh>,
        full_edge_collisions: bool,
    ) {
        self.substep_with_threads(
            dt_sub,
            gravity,
            cfg,
            skin_collider,
            inner_layer_collider,
            full_edge_collisions,
            1,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn substep_with_threads(
        &mut self,
        dt_sub: f64,
        gravity: Vec3,
        cfg: &SoftBodyConfig,
        skin_collider: &TriColliderMesh,
        inner_layer_collider: Option<&TriColliderMesh>,
        full_edge_collisions: bool,
        threads: usize,
    ) {
        let n = self.positions.len();
        if n == 0 {
            return;
        }

        // 1. Predict (capture start-of-substep velocity for Nyquist reversal damping)
        let mut prev_vels = std::mem::take(&mut self.prev_vels_scratch);
        prev_vels.resize(n, Vec3::ZERO);
        prev_vels.copy_from_slice(&self.velocities);
        for i in 0..n {
            self.prev_positions[i] = self.positions[i];
            if self.inv_masses[i] == 0.0 {
                self.positions[i] = self.skinned_targets[i];
                self.velocities[i] = Vec3::ZERO;
            } else {
                self.velocities[i] += gravity * dt_sub;
                self.positions[i] += self.velocities[i] * dt_sub;
            }
        }

        let inv_dt2 = 1.0 / (dt_sub * dt_sub);
        let alpha_stretch = cfg.cloth_stretch_compliance * inv_dt2;
        let alpha_seam = cfg.cloth_seam_compliance * inv_dt2;
        let alpha_bend = cfg.cloth_bend_compliance * inv_dt2;

        // Skin margin is larger for outer layer 2 when over skin so straps/bodice sit cleanly outside
        let skin_margin = if self.layer_id >= 2 {
            (cfg.skin_margin_m + cfg.layer_gap_m * 0.5).max(cfg.skin_margin_m)
        } else {
            cfg.skin_margin_m
        };

        let max_tris = skin_collider
            .tris
            .len()
            .max(skin_collider.edges.len())
            .max(inner_layer_collider.map_or(0, |m| m.tris.len().max(m.edges.len())))
            .max(1);
        let mut stamp = std::mem::take(&mut self.stamp_scratch);
        stamp.resize(max_tris, 0);
        stamp.fill(0);
        let mut stamp_id = 0u32;
        let mut candidates = std::mem::take(&mut self.candidates_scratch);
        let mut before_col = std::mem::take(&mut self.before_col_scratch);
        before_col.resize(n, Vec3::ZERO);

        // 2. XPBD stretch + seam + dihedral bending + collision iterations
        let mut col_disp = std::mem::take(&mut self.col_disp_scratch);
        col_disp.resize(n, Vec3::ZERO);
        col_disp.fill(Vec3::ZERO);
        let n_iters = cfg.xpbd_constraint_iters.max(1);
        for iter in 0..n_iters {
            // Pin tethers for partially pinned vertices
            for &i in &self.pinned_verts {
                let w_i = self.inv_masses[i];
                if w_i == 0.0 {
                    continue;
                }
                let pin = f64::from(self.pin_weights[i]);
                let k = cfg.cloth_pin_stiffness * (pin / (1.0 - pin).max(1e-3));
                let alpha_pin = inv_dt2 / k.max(1e-6);
                let diff = self.positions[i] - self.skinned_targets[i];
                let dist2 = diff.norm_sq();
                if dist2 > 1e-24 {
                    let dl_over_dist = -1.0 / (w_i + alpha_pin);
                    self.positions[i] += diff * (dl_over_dist * w_i);
                }
            }

            // Distance stretch (with high stiffness on seam_edges)
            for edge in &self.edges {
                let wa = self.inv_masses[edge.a];
                let wb = self.inv_masses[edge.b];
                let w_sum = wa + wb;
                if w_sum <= 0.0 {
                    continue;
                }
                let diff = self.positions[edge.b] - self.positions[edge.a];
                let len = diff.norm();
                if len <= 1e-12 {
                    continue;
                }
                let alpha = if edge.is_seam {
                    alpha_seam
                } else {
                    alpha_stretch
                };
                let c = len - edge.rest_len;
                let n_ab = diff * (1.0 / len);
                let rel_disp = (self.positions[edge.b] - self.prev_positions[edge.b])
                    - (self.positions[edge.a] - self.prev_positions[edge.a]);
                let gamma_s = 0.02;
                let c_dot_dt = n_ab.dot(rel_disp);
                let dl = (-c - gamma_s * c_dot_dt) / ((1.0 + gamma_s) * w_sum + alpha);
                let corr = n_ab * dl;
                if wa > 0.0 {
                    self.positions[edge.a] -= corr * wa;
                }
                if wb > 0.0 {
                    self.positions[edge.b] += corr * wb;
                }
            }

            // Isometric signed dihedral bending (with geometric step clamp to prevent
            // nonlinear atan2 cascade blowups on thin/sliver triangles)
            for bend in &self.bends {
                let w0 = self.inv_masses[bend.v0];
                let w1 = self.inv_masses[bend.v1];
                let w2 = self.inv_masses[bend.v2];
                let w3 = self.inv_masses[bend.v3];
                if w0 == 0.0 && w1 == 0.0 && w2 == 0.0 && w3 == 0.0 {
                    continue;
                }
                let p0 = self.positions[bend.v0];
                let p1 = self.positions[bend.v1];
                let p2 = self.positions[bend.v2];
                let p3 = self.positions[bend.v3];

                let e = p1 - p0;
                let e_len = e.norm();
                if e_len <= 1e-12 {
                    continue;
                }
                let eu = e * (1.0 / e_len);
                let c1 = e.cross(p2 - p0);
                let c2 = (p3 - p0).cross(e);
                let a1 = c1.norm();
                let a2 = c2.norm();
                if a1 <= 1e-12 || a2 <= 1e-12 {
                    continue;
                }
                let n1 = c1 * (1.0 / a1);
                let n2 = c2 * (1.0 / a2);

                let sin_phi = n1.cross(n2).dot(eu);
                let cos_phi = n1.dot(n2).clamp(-1.0, 1.0);
                let phi = sin_phi.atan2(cos_phi);
                let mut diff_ang = phi - bend.rest_angle;
                if diff_ang > std::f64::consts::PI {
                    diff_ang -= 2.0 * std::f64::consts::PI;
                } else if diff_ang < -std::f64::consts::PI {
                    diff_ang += 2.0 * std::f64::consts::PI;
                }
                if diff_ang.abs() <= 1e-10 {
                    continue;
                }

                let h1 = a1 / e_len;
                let h2 = a2 / e_len;
                if h1 <= 2e-3 || h2 <= 2e-3 {
                    continue;
                }
                let g2 = -n1 / h1;
                let g3 = -n2 / h2;
                let c2_proj = (p2 - p0).dot(eu) / e_len;
                let d2_proj = 1.0 - c2_proj;
                let c3_proj = (p3 - p0).dot(eu) / e_len;
                let d3_proj = 1.0 - c3_proj;
                let g0 = -(g2 * d2_proj + g3 * d3_proj);
                let g1 = -(g2 * c2_proj + g3 * c3_proj);

                let w_grad = w0 * g0.norm_sq()
                    + w1 * g1.norm_sq()
                    + w2 * g2.norm_sq()
                    + w3 * g3.norm_sq();
                let gamma_b = 0.05;
                let b_dot_dt = g0.dot(p0 - self.prev_positions[bend.v0])
                    + g1.dot(p1 - self.prev_positions[bend.v1])
                    + g2.dot(p2 - self.prev_positions[bend.v2])
                    + g3.dot(p3 - self.prev_positions[bend.v3]);
                let denom = (1.0 + gamma_b) * w_grad + alpha_bend;
                if denom <= 1e-18 {
                    continue;
                }
                let dl = (-diff_ang - gamma_b * b_dot_dt) / denom;
                let mv0 = g0 * (dl * w0);
                let mv1 = g1 * (dl * w1);
                let mv2 = g2 * (dl * w2);
                let mv3 = g3 * (dl * w3);
                let max_mv2 = mv0
                    .norm_sq()
                    .max(mv1.norm_sq())
                    .max(mv2.norm_sq())
                    .max(mv3.norm_sq());
                let max_step = 0.20 * e_len.min(h1).min(h2);
                let scale = if max_mv2 > max_step * max_step && max_mv2 > 1e-24 {
                    max_step / max_mv2.sqrt()
                } else {
                    1.0
                };
                if w0 > 0.0 {
                    self.positions[bend.v0] += mv0 * scale;
                }
                if w1 > 0.0 {
                    self.positions[bend.v1] += mv1 * scale;
                }
                if w2 > 0.0 {
                    self.positions[bend.v2] += mv2 * scale;
                }
                if w3 > 0.0 {
                    self.positions[bend.v3] += mv3 * scale;
                }
            }

            // Guard against extreme XPBD stretch/bend single-substep jumps before collision
            const MAX_JUMP: f64 = 0.015;
            const MAX_JUMP2: f64 = MAX_JUMP * MAX_JUMP;
            for i in 0..n {
                if self.inv_masses[i] > 0.0 {
                    let d = self.positions[i] - self.prev_positions[i];
                    let dn2 = d.norm_sq();
                    if dn2 > MAX_JUMP2 {
                        self.positions[i] = self.prev_positions[i] + d * (MAX_JUMP / dn2.sqrt());
                    }
                }
            }

            // Deformed-mesh + inner-layer collision; accumulate pushout across
            // all iterations so contact Coulomb damping sees contacts resolved on earlier iterations
            let dense_cloth = self.edges.len() > 2048;
            let last_iter = iter + 1 == n_iters;
            if !dense_cloth || iter >= 1 {
                before_col.copy_from_slice(&self.positions);
                let sub_r = if dense_cloth { 0.006 } else { 0.014 };
                if dense_cloth && (!last_iter || !full_edge_collisions) {
                    self.project_points_only_parallel(
                        skin_collider,
                        inner_layer_collider,
                        skin_margin,
                        cfg.layer_gap_m,
                        sub_r,
                        threads,
                    );
                } else if full_edge_collisions && last_iter {
                    self.project_collisions_in_substep(
                        skin_collider,
                        inner_layer_collider,
                        skin_margin,
                        cfg.layer_gap_m,
                        sub_r,
                        false,
                        &mut stamp,
                        &mut stamp_id,
                        &mut candidates,
                    );
                } else {
                    self.project_vertex_collisions_with_r(
                        skin_collider,
                        inner_layer_collider,
                        skin_margin,
                        cfg.layer_gap_m,
                        sub_r,
                        false,
                        &mut stamp,
                        &mut stamp_id,
                        &mut candidates,
                    );
                }
                for i in 0..n {
                    col_disp[i] += self.positions[i] - before_col[i];
                }
            }
        }
        self.stamp_scratch = stamp;
        self.candidates_scratch = candidates;
        self.before_col_scratch = before_col;
        self.damp_prev_positions_from_disp(&col_disp);

        // 3. Velocity update + Rayleigh/Kelvin-Voigt internal edge damping + global damping
        let inv_dt = 1.0 / dt_sub;
        let sub_damp = cfg.velocity_damping.powf(1.0 / (cfg.substeps as f64));
        for i in 0..n {
            let in_contact_now = col_disp[i].norm_sq() > 1e-18;
            if self.inv_masses[i] == 0.0 {
                self.velocities[i] = Vec3::ZERO;
                self.prev_in_contact[i] = false;
                self.prev_raw_vels[i] = Vec3::ZERO;
            } else {
                let raw_v = (self.positions[i] - self.prev_positions[i]) * inv_dt;
                let mut v = raw_v * sub_damp;
                if self.prev_in_contact[i] && !in_contact_now {
                    v *= 0.1;
                }
                let prev_r = self.prev_raw_vels[i];
                // Damp 1-substep (240 Hz Nyquist) per-axis sign-reversal chatter cleanly
                if v.x * prev_vels[i].x < -1e-12 || v.x * prev_r.x < -1e-12 {
                    v.x *= 0.05;
                }
                if v.y * prev_vels[i].y < -1e-12 || v.y * prev_r.y < -1e-12 {
                    v.y *= 0.05;
                }
                if v.z * prev_vels[i].z < -1e-12 || v.z * prev_r.z < -1e-12 {
                    v.z *= 0.05;
                }
                let spd2 = v.norm_sq();
                if spd2 < 1e-12 {
                    v = Vec3::ZERO;
                } else if spd2 > 16.0 {
                    v *= 4.0 / spd2.sqrt();
                }
                self.velocities[i] = v;
                self.prev_in_contact[i] = in_contact_now;
                self.prev_raw_vels[i] = raw_v;
            }
        }
        // Kelvin-Voigt internal edge velocity damping kills high-frequency Nyquist mesh modes
        // while preserving rigid-body motion, gravity sag, and static-friction contact vertices.
        // Precompute unit edge directions once across all 6 passes (positions do not change).
        let mut edge_dirs = std::mem::take(&mut self.kv_edge_dirs_scratch);
        edge_dirs.resize(self.edges.len(), Vec3::ZERO);
        for (dir, edge) in edge_dirs.iter_mut().zip(&self.edges) {
            *dir = (self.positions[edge.b] - self.positions[edge.a]).normalized_or_zero();
        }
        let kv_w = |idx: usize, vels: &[Vec3]| -> f64 {
            if col_disp[idx].norm_sq() > 1e-18 && vels[idx].norm_sq() <= 1e-12 {
                0.0
            } else {
                self.inv_masses[idx]
            }
        };
        for _ in 0..6 {
            for (edge, &e_dir) in self.edges.iter().zip(&edge_dirs) {
                let wa = kv_w(edge.a, &self.velocities);
                let wb = kv_w(edge.b, &self.velocities);
                let w_sum = wa + wb;
                if w_sum <= 0.0 {
                    continue;
                }
                let dv = self.velocities[edge.b] - self.velocities[edge.a];
                let dv_axial = e_dir * dv.dot(e_dir);
                let damp_imp = dv_axial * 0.45 + (dv - dv_axial) * 0.25;
                let inv_w = 1.0 / w_sum;
                if wa > 0.0 {
                    self.velocities[edge.a] += damp_imp * (wa * inv_w);
                }
                if wb > 0.0 {
                    self.velocities[edge.b] -= damp_imp * (wb * inv_w);
                }
            }
        }
        self.kv_edge_dirs_scratch = edge_dirs;
        self.col_disp_scratch = col_disp;
        self.prev_vels_scratch = prev_vels;
    }

    fn damp_prev_positions_from_disp(&mut self, col_disp: &[Vec3]) {
        for i in 0..self.positions.len() {
            if self.inv_masses[i] > 0.0 {
                let disp = col_disp[i];
                let d_sq = disp.norm_sq();
                if d_sq > 1e-18 {
                    let d = d_sq.sqrt();
                    let n = disp * (1.0 / d);
                    let u = self.positions[i] - self.prev_positions[i];
                    let u_tan = u - n * u.dot(n);
                    let ut_norm = u_tan.norm();
                    // Coulomb dry friction cone (mu_s = 0.85) prevents garment creep on curved skin
                    let thresh = 1.2 * (d + 2.0e-4);
                    let damped_tan = if ut_norm <= thresh {
                        Vec3::ZERO
                    } else {
                        u_tan * ((ut_norm - thresh) / ut_norm * 0.05)
                    };
                    self.prev_positions[i] = self.positions[i] - damped_tan;
                }
            }
        }
    }

    fn damp_prev_positions_on_contact(&mut self, before: &[Vec3]) {
        for i in 0..self.positions.len() {
            if self.inv_masses[i] > 0.0 {
                let disp = self.positions[i] - before[i];
                let d_sq = disp.norm_sq();
                if d_sq > 1e-18 {
                    let d = d_sq.sqrt();
                    let n = disp * (1.0 / d);
                    let u = self.positions[i] - self.prev_positions[i];
                    let u_tan = u - n * u.dot(n);
                    let ut_norm = u_tan.norm();
                    let thresh = 1.2 * (d + 2.0e-4);
                    let damped_tan = if ut_norm <= thresh {
                        Vec3::ZERO
                    } else {
                        u_tan * ((ut_norm - thresh) / ut_norm * 0.05)
                    };
                    self.prev_positions[i] = self.positions[i] - damped_tan;
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn project_collisions_in_substep(
        &mut self,
        skin_collider: &TriColliderMesh,
        inner_layer_collider: Option<&TriColliderMesh>,
        skin_margin: f64,
        layer_gap: f64,
        search_r: f64,
        damp_contact: bool,
        stamp: &mut [u32],
        stamp_id: &mut u32,
        candidates: &mut Vec<u32>,
    ) {
        let before = if damp_contact {
            Some(self.positions.clone())
        } else {
            None
        };
        if !skin_collider.tris.is_empty() {
            for edge in &self.edges {
                let wa = self.inv_masses[edge.a];
                let wb = self.inv_masses[edge.b];
                if wa == 0.0 && wb == 0.0 {
                    continue;
                }
                let mut pa = self.positions[edge.a];
                let mut pb = self.positions[edge.b];
                resolve_edge_mesh_collision(
                    &mut pa,
                    &mut pb,
                    wa,
                    wb,
                    skin_collider,
                    skin_margin,
                    search_r,
                    false,
                    stamp,
                    stamp_id,
                    candidates,
                );
                let mut mid = (pa + pb) * 0.5;
                if resolve_point_mesh_collision(
                    &mut mid,
                    skin_collider,
                    skin_margin,
                    search_r,
                    false,
                    stamp,
                    stamp_id,
                    candidates,
                ) {
                    let w_sum = wa + wb;
                    if w_sum > 1e-18 {
                        let corr = mid - (pa + pb) * 0.5;
                        pa += corr * (wa / w_sum).min(1.0);
                        pb += corr * (wb / w_sum).min(1.0);
                    }
                }
                self.positions[edge.a] = pa;
                self.positions[edge.b] = pb;
            }
            for i in 0..self.positions.len() {
                if self.inv_masses[i] > 0.0 {
                    resolve_point_mesh_collision(
                        &mut self.positions[i],
                        skin_collider,
                        skin_margin,
                        search_r,
                        false,
                        stamp,
                        stamp_id,
                        candidates,
                    );
                }
            }
        }
        if let Some(layer1) = inner_layer_collider
            && !layer1.tris.is_empty()
        {
            for edge in &self.edges {
                let wa = self.inv_masses[edge.a];
                let wb = self.inv_masses[edge.b];
                if wa == 0.0 && wb == 0.0 {
                    continue;
                }
                let mut pa = self.positions[edge.a];
                let mut pb = self.positions[edge.b];
                resolve_edge_mesh_collision(
                    &mut pa,
                    &mut pb,
                    wa,
                    wb,
                    layer1,
                    layer_gap,
                    search_r,
                    true,
                    stamp,
                    stamp_id,
                    candidates,
                );
                let mut mid = (pa + pb) * 0.5;
                if resolve_point_mesh_collision(
                    &mut mid,
                    layer1,
                    layer_gap,
                    search_r,
                    true,
                    stamp,
                    stamp_id,
                    candidates,
                ) {
                    let w_sum = wa + wb;
                    if w_sum > 1e-18 {
                        let corr = mid - (pa + pb) * 0.5;
                        pa += corr * (2.0 * wa / w_sum).min(1.0);
                        pb += corr * (2.0 * wb / w_sum).min(1.0);
                    }
                }
                self.positions[edge.a] = pa;
                self.positions[edge.b] = pb;
            }
            for i in 0..self.positions.len() {
                if self.inv_masses[i] > 0.0 {
                    resolve_point_mesh_collision(
                        &mut self.positions[i],
                        layer1,
                        layer_gap,
                        search_r,
                        true,
                        stamp,
                        stamp_id,
                        candidates,
                    );
                }
            }
        }
        if let Some(b) = before {
            self.damp_prev_positions_on_contact(&b);
        }
    }

    pub fn project_points_only_parallel(
        &mut self,
        skin_collider: &TriColliderMesh,
        inner_layer_collider: Option<&TriColliderMesh>,
        skin_margin: f64,
        layer_gap: f64,
        search_r: f64,
        threads: usize,
    ) {
        let n = self.positions.len();
        let max_tris = skin_collider
            .tris
            .len()
            .max(inner_layer_collider.map_or(0, |m| m.tris.len()))
            .max(1);
        let inv_masses = &self.inv_masses;

        let run_range = |start: usize, pos_slice: &mut [Vec3]| {
            let mut stamp = vec![0u32; max_tris];
            let mut stamp_id = 0u32;
            let mut candidates = Vec::with_capacity(64);
            if !skin_collider.tris.is_empty() {
                for (li, p) in pos_slice.iter_mut().enumerate() {
                    if inv_masses[start + li] > 0.0 {
                        resolve_point_mesh_collision(
                            p,
                            skin_collider,
                            skin_margin,
                            search_r,
                            false,
                            &mut stamp,
                            &mut stamp_id,
                            &mut candidates,
                        );
                    }
                }
            }
            if let Some(layer1) = inner_layer_collider
                && !layer1.tris.is_empty()
            {
                for (li, p) in pos_slice.iter_mut().enumerate() {
                    if inv_masses[start + li] > 0.0 {
                        resolve_point_mesh_collision(
                            p,
                            layer1,
                            layer_gap,
                            search_r,
                            true,
                            &mut stamp,
                            &mut stamp_id,
                            &mut candidates,
                        );
                    }
                }
            }
        };

        if n >= 1024 && threads > 1 {
            let t = threads.clamp(1, 8);
            let chunk = n.div_ceil(t);
            threads::scope(|scope| {
                let mut rem = self.positions.as_mut_slice();
                let mut off = 0usize;
                while off < n {
                    let take = chunk.min(n - off);
                    let (h, tail) = rem.split_at_mut(take);
                    rem = tail;
                    let s = off;
                    off += take;
                    scope.spawn(move || run_range(s, h));
                }
            });
        } else {
            run_range(0, &mut self.positions);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn project_vertex_collisions(
        &mut self,
        skin_collider: &TriColliderMesh,
        inner_layer_collider: Option<&TriColliderMesh>,
        skin_margin: f64,
        layer_gap: f64,
        damp_contact: bool,
        stamp: &mut [u32],
        stamp_id: &mut u32,
        candidates: &mut Vec<u32>,
    ) {
        self.project_vertex_collisions_with_r(
            skin_collider,
            inner_layer_collider,
            skin_margin,
            layer_gap,
            0.012,
            damp_contact,
            stamp,
            stamp_id,
            candidates,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn project_vertex_collisions_with_r(
        &mut self,
        skin_collider: &TriColliderMesh,
        inner_layer_collider: Option<&TriColliderMesh>,
        skin_margin: f64,
        layer_gap: f64,
        search_r: f64,
        damp_contact: bool,
        stamp: &mut [u32],
        stamp_id: &mut u32,
        candidates: &mut Vec<u32>,
    ) {
        self.project_edge_samples_and_vertices_with_r(
            skin_collider,
            inner_layer_collider,
            skin_margin,
            layer_gap,
            search_r,
            &[0.5],
            damp_contact,
            stamp,
            stamp_id,
            candidates,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn project_edge_samples_and_vertices_with_r(
        &mut self,
        skin_collider: &TriColliderMesh,
        inner_layer_collider: Option<&TriColliderMesh>,
        skin_margin: f64,
        layer_gap: f64,
        search_r: f64,
        sub_samples: &[f64],
        damp_contact: bool,
        stamp: &mut [u32],
        stamp_id: &mut u32,
        candidates: &mut Vec<u32>,
    ) {
        let before = if damp_contact {
            Some(self.positions.clone())
        } else {
            None
        };
        let n = self.positions.len();
        let max_scale = if sub_samples.len() > 1 { 1.5 } else { 1.0 };
        let passes = if sub_samples.len() > 1 { 16 } else { 1 };
        let mut moved_verts = std::mem::take(&mut self.moved_verts_scratch);
        moved_verts.resize(n, false);
        let mut next_moved_verts = std::mem::take(&mut self.next_moved_verts_scratch);
        next_moved_verts.resize(n, false);

        let run_skin_pass = |positions: &mut [Vec3],
                             moved_verts: &mut Vec<bool>,
                             next_moved_verts: &mut Vec<bool>,
                             edges: &[ClothEdge],
                             inv_masses: &[f64],
                             stamp: &mut [u32],
                             stamp_id: &mut u32,
                             candidates: &mut Vec<u32>,
                             max_passes: usize| {
            moved_verts.fill(false);
            for pass in 0..max_passes {
                next_moved_verts.fill(false);
                if max_passes > 1 {
                    for i in 0..n {
                        if inv_masses[i] > 0.0
                            && (pass == 0 || moved_verts[i])
                            && resolve_point_mesh_collision_iter(
                                &mut positions[i],
                                skin_collider,
                                skin_margin,
                                search_r,
                                false,
                                4,
                                stamp,
                                stamp_id,
                                candidates,
                            )
                        {
                            next_moved_verts[i] = true;
                        }
                    }
                }
                let mut any_edge = false;
                for edge in edges {
                    let (ea, eb) = (edge.a, edge.b);
                    if pass > 0
                        && !moved_verts[ea]
                        && !moved_verts[eb]
                        && !next_moved_verts[ea]
                        && !next_moved_verts[eb]
                    {
                        continue;
                    }
                    let wa = inv_masses[ea];
                    let wb = inv_masses[eb];
                    if wa == 0.0 && wb == 0.0 {
                        continue;
                    }
                    let mut pa = positions[ea];
                    let mut pb = positions[eb];
                    let mut edge_moved = false;
                    for &s in sub_samples {
                        let mut mid = pa + (pb - pa) * s;
                        if pass < 8 && max_passes >= 8 {
                            if resolve_point_mesh_collision_iter(
                                &mut mid,
                                skin_collider,
                                skin_margin,
                                search_r,
                                false,
                                if max_passes > 1 { 3 } else { 1 },
                                stamp,
                                stamp_id,
                                candidates,
                            ) {
                                let b0 = 1.0 - s;
                                let b1 = s;
                                let denom = wa * b0 * b0 + wb * b1 * b1;
                                if denom > 1e-18 {
                                    let corr = mid - (pa + (pb - pa) * s);
                                    let sa = (wa * b0 / denom).min(max_scale);
                                    let sb = (wb * b1 / denom).min(max_scale);
                                    pa += corr * sa;
                                    pb += corr * sb;
                                    edge_moved = true;
                                }
                            }
                        } else {
                            *stamp_id = stamp_id.wrapping_add(1).max(1);
                            if *stamp_id == 1 {
                                stamp.fill(0);
                            }
                            if let Some(hit) = skin_collider.query_point(
                                mid,
                                search_r,
                                stamp,
                                *stamp_id,
                                candidates,
                            ) && hit.signed_distance < skin_margin
                                && hit.signed_distance > -search_r
                            {
                                let push = hit.normal * (skin_margin - hit.signed_distance);
                                if wa > 0.0 && wb > 0.0 {
                                    pa += push;
                                    pb += push;
                                } else if wa > 0.0 {
                                    pa += push * (1.0 / (1.0 - s).max(0.25));
                                } else {
                                    pb += push * (1.0 / s.max(0.25));
                                }
                                edge_moved = true;
                            }
                        }
                    }
                    if edge_moved {
                        positions[ea] = pa;
                        positions[eb] = pb;
                        next_moved_verts[ea] = true;
                        next_moved_verts[eb] = true;
                        any_edge = true;
                    }
                }
                if max_passes == 1 {
                    for i in 0..n {
                        if inv_masses[i] > 0.0 {
                            resolve_point_mesh_collision(
                                &mut positions[i],
                                skin_collider,
                                skin_margin,
                                search_r,
                                false,
                                stamp,
                                stamp_id,
                                candidates,
                            );
                        }
                    }
                } else {
                    if !any_edge {
                        break;
                    }
                    std::mem::swap(moved_verts, next_moved_verts);
                }
            }
            if max_passes > 1 {
                for i in 0..n {
                    if inv_masses[i] > 0.0 {
                        resolve_point_mesh_collision_iter(
                            &mut positions[i],
                            skin_collider,
                            skin_margin,
                            search_r,
                            false,
                            4,
                            stamp,
                            stamp_id,
                            candidates,
                        );
                    }
                }
            }
        };

        if !skin_collider.tris.is_empty() {
            run_skin_pass(
                &mut self.positions,
                &mut moved_verts,
                &mut next_moved_verts,
                &self.edges,
                &self.inv_masses,
                stamp,
                stamp_id,
                candidates,
                passes,
            );
        }
        if let Some(layer1) = inner_layer_collider
            && !layer1.tris.is_empty()
        {
            moved_verts.fill(false);
            for pass in 0..passes {
                next_moved_verts.fill(false);
                if passes > 1 {
                    for i in 0..n {
                        if self.inv_masses[i] > 0.0
                            && (pass == 0 || moved_verts[i])
                            && resolve_point_mesh_collision_iter(
                                &mut self.positions[i],
                                layer1,
                                layer_gap,
                                search_r,
                                true,
                                4,
                                stamp,
                                stamp_id,
                                candidates,
                            )
                        {
                            next_moved_verts[i] = true;
                        }
                    }
                }
                let mut any_edge = false;
                for edge in &self.edges {
                    let (ea, eb) = (edge.a, edge.b);
                    if pass > 0 && !moved_verts[ea] && !moved_verts[eb] && !next_moved_verts[ea] && !next_moved_verts[eb] {
                        continue;
                    }
                    let wa = self.inv_masses[ea];
                    let wb = self.inv_masses[eb];
                    if wa == 0.0 && wb == 0.0 {
                        continue;
                    }
                    let mut pa = self.positions[ea];
                    let mut pb = self.positions[eb];
                    let mut edge_moved = false;
                    for &s in sub_samples {
                        let mut mid = pa + (pb - pa) * s;
                        if pass < 8 {
                            if resolve_point_mesh_collision_iter(
                                &mut mid,
                                layer1,
                                layer_gap,
                                search_r,
                                true,
                                if passes > 1 { 3 } else { 1 },
                                stamp,
                                stamp_id,
                                candidates,
                            ) {
                                let b0 = 1.0 - s;
                                let b1 = s;
                                let denom = wa * b0 * b0 + wb * b1 * b1;
                                if denom > 1e-18 {
                                    let corr = mid - (pa + (pb - pa) * s);
                                    let sa = (wa * b0 / denom).min(max_scale);
                                    let sb = (wb * b1 / denom).min(max_scale);
                                    pa += corr * sa;
                                    pb += corr * sb;
                                    edge_moved = true;
                                }
                            }
                        } else {
                            *stamp_id = stamp_id.wrapping_add(1).max(1);
                            if *stamp_id == 1 {
                                stamp.fill(0);
                            }
                            if let Some(hit) = layer1.query_point(
                                mid,
                                search_r,
                                stamp,
                                *stamp_id,
                                candidates,
                            ) && !hit.off_open_rim
                                && hit.signed_distance < layer_gap
                                && hit.signed_distance > -search_r
                            {
                                let push = hit.normal * (layer_gap - hit.signed_distance);
                                if wa > 0.0 && wb > 0.0 {
                                    pa += push;
                                    pb += push;
                                } else if wa > 0.0 {
                                    pa += push * (1.0 / (1.0 - s).max(0.25));
                                } else {
                                    pb += push * (1.0 / s.max(0.25));
                                }
                                edge_moved = true;
                            }
                        }
                    }
                    if edge_moved {
                        self.positions[ea] = pa;
                        self.positions[eb] = pb;
                        next_moved_verts[ea] = true;
                        next_moved_verts[eb] = true;
                        any_edge = true;
                    }
                }
                if passes == 1 {
                    for i in 0..n {
                        if self.inv_masses[i] > 0.0 {
                            resolve_point_mesh_collision(
                                &mut self.positions[i],
                                layer1,
                                layer_gap,
                                search_r,
                                true,
                                stamp,
                                stamp_id,
                                candidates,
                            );
                        }
                    }
                } else {
                    if !any_edge {
                        break;
                    }
                    std::mem::swap(&mut moved_verts, &mut next_moved_verts);
                }
            }
            if passes > 1 && !skin_collider.tris.is_empty() {
                run_skin_pass(
                    &mut self.positions,
                    &mut moved_verts,
                    &mut next_moved_verts,
                    &self.edges,
                    &self.inv_masses,
                    stamp,
                    stamp_id,
                    candidates,
                    4,
                );
            }
        }
        self.moved_verts_scratch = moved_verts;
        self.next_moved_verts_scratch = next_moved_verts;
        if let Some(b) = before {
            self.damp_prev_positions_on_contact(&b);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn project_collisions(
        &mut self,
        skin_collider: &TriColliderMesh,
        inner_layer_collider: Option<&TriColliderMesh>,
        skin_margin: f64,
        layer_gap: f64,
        search_r: f64,
        stamp: &mut [u32],
        stamp_id: &mut u32,
        candidates: &mut Vec<u32>,
    ) {
        let prev_snapshot = self.positions.clone();
        // A. Skin collision: edge-edge + midpoint sampling, then vertex-triangle
        if !skin_collider.tris.is_empty() {
            for edge in &self.edges {
                let wa = self.inv_masses[edge.a];
                let wb = self.inv_masses[edge.b];
                if wa == 0.0 && wb == 0.0 {
                    continue;
                }
                let mut pa = self.positions[edge.a];
                let mut pb = self.positions[edge.b];

                resolve_edge_mesh_collision(
                    &mut pa,
                    &mut pb,
                    wa,
                    wb,
                    skin_collider,
                    skin_margin,
                    search_r,
                    false,
                    stamp,
                    stamp_id,
                    candidates,
                );

                for s in [0.25, 0.5, 0.75] {
                    let mut mid = pa + (pb - pa) * s;
                    if resolve_point_mesh_collision(
                        &mut mid,
                        skin_collider,
                        skin_margin,
                        search_r,
                        false,
                        stamp,
                        stamp_id,
                        candidates,
                    ) {
                        let b0 = 1.0 - s;
                        let b1 = s;
                        let denom = wa * b0 * b0 + wb * b1 * b1;
                        if denom > 1e-18 {
                            let corr = mid - (pa + (pb - pa) * s);
                            let sa = (wa * b0 / denom).min(1.0);
                            let sb = (wb * b1 / denom).min(1.0);
                            pa += corr * sa;
                            pb += corr * sb;
                        }
                    }
                }
                self.positions[edge.a] = pa;
                self.positions[edge.b] = pb;
            }

            for i in 0..self.positions.len() {
                if self.inv_masses[i] > 0.0 {
                    resolve_point_mesh_collision(
                        &mut self.positions[i],
                        skin_collider,
                        skin_margin,
                        search_r,
                        false,
                        stamp,
                        stamp_id,
                        candidates,
                    );
                }
            }
        }

        // B. Inner cloth layer separation (layer 2 strictly outside layer 1)
        if let Some(layer1) = inner_layer_collider
            && !layer1.tris.is_empty()
        {
            for edge in &self.edges {
                let wa = self.inv_masses[edge.a];
                let wb = self.inv_masses[edge.b];
                if wa == 0.0 && wb == 0.0 {
                    continue;
                }
                let mut pa = self.positions[edge.a];
                let mut pb = self.positions[edge.b];
                resolve_edge_mesh_collision(
                    &mut pa,
                    &mut pb,
                    wa,
                    wb,
                    layer1,
                    layer_gap,
                    search_r,
                    true,
                    stamp,
                    stamp_id,
                    candidates,
                );
                for s in [0.25, 0.5, 0.75] {
                    let mut mid = pa + (pb - pa) * s;
                    if resolve_point_mesh_collision(
                        &mut mid,
                        layer1,
                        layer_gap,
                        search_r,
                        true,
                        stamp,
                        stamp_id,
                        candidates,
                    ) {
                        let b0 = 1.0 - s;
                        let b1 = s;
                        let denom = wa * b0 * b0 + wb * b1 * b1;
                        if denom > 1e-18 {
                            let corr = mid - (pa + (pb - pa) * s);
                            let sa = (wa * b0 / denom).min(1.5);
                            let sb = (wb * b1 / denom).min(1.5);
                            pa += corr * sa;
                            pb += corr * sb;
                        }
                    }
                }
                self.positions[edge.a] = pa;
                self.positions[edge.b] = pb;
            }

            for i in 0..self.positions.len() {
                if self.inv_masses[i] > 0.0 {
                    resolve_point_mesh_collision(
                        &mut self.positions[i],
                        layer1,
                        layer_gap,
                        search_r,
                        true,
                        stamp,
                        stamp_id,
                        candidates,
                    );
                }
            }
        }

        // Remove inward normal velocity component and damp contact vertices adjusted outside substep
        for i in 0..self.positions.len() {
            if self.inv_masses[i] > 0.0 {
                let disp = self.positions[i] - prev_snapshot[i];
                let d_sq = disp.norm_sq();
                if d_sq > 1e-18 {
                    let n = disp * (1.0 / d_sq.sqrt());
                    let vn = self.velocities[i].dot(n);
                    if vn < 0.0 {
                        self.velocities[i] -= n * vn;
                    }
                    self.velocities[i] *= 0.5;
                }
            }
        }
    }

    pub fn kinetic_energy(&self) -> f64 {
        let mut ke = 0.0;
        for i in 0..self.positions.len() {
            let wi = self.inv_masses[i];
            if wi > 0.0 {
                let m = 1.0 / wi;
                ke += 0.5 * m * self.velocities[i].norm_sq();
            }
        }
        ke
    }

    pub fn max_speed(&self) -> f64 {
        let mut max_s = 0.0_f64;
        for i in 0..self.positions.len() {
            if self.inv_masses[i] > 0.0 {
                max_s = max_s.max(self.velocities[i].norm());
            }
        }
        max_s
    }
}
