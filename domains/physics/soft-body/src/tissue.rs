use std::collections::BTreeMap;

use rigid_body::{Quat, Vec3};
use scene::character::{ColliderPrimitive, SubMesh};

use crate::config::SoftBodyConfig;
use crate::math::{v3_from_f32, v3_from_f64};
use crate::spatial_hash::PointSpatialHash;

#[derive(Debug, Clone, Copy)]
enum WorldCollider {
    Capsule {
        wa: Vec3,
        ab: Vec3,
        inv_ab2: f64,
        r_a: f64,
        dr: f64,
    },
    Ellipsoid {
        wc: Vec3,
        ax0: Vec3,
        ax1: Vec3,
        ax2: Vec3,
        rx: f64,
        ry: f64,
        rz: f64,
        inv_rx: f64,
        inv_ry: f64,
        inv_rz: f64,
    },
}

#[inline]
fn resolve_point_world_colliders(p: &mut Vec3, colliders: &[WorldCollider]) {
    for col in colliders {
        match *col {
            WorldCollider::Capsule {
                wa,
                ab,
                inv_ab2,
                r_a,
                dr,
            } => {
                let t = if inv_ab2 > 0.0 {
                    ((*p - wa).dot(ab) * inv_ab2).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let c = wa + ab * t;
                let r = r_a + t * dr;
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
            WorldCollider::Ellipsoid {
                wc,
                ax0,
                ax1,
                ax2,
                rx,
                ry,
                rz,
                inv_rx,
                inv_ry,
                inv_rz,
            } => {
                let d = *p - wc;
                let qx = d.dot(ax0) * inv_rx;
                let qy = d.dot(ax1) * inv_ry;
                let qz = d.dot(ax2) * inv_rz;
                let q2 = qx * qx + qy * qy + qz * qz;
                if q2 < 1.0 {
                    let qn = q2.sqrt();
                    let (ux, uy, uz) = if qn > 1e-12 {
                        let inv_qn = 1.0 / qn;
                        (qx * inv_qn, qy * inv_qn, qz * inv_qn)
                    } else {
                        (0.0, 0.0, 1.0)
                    };
                    *p = wc + ax0 * (ux * rx) + ax1 * (uy * ry) + ax2 * (uz * rz);
                }
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct SoftTissueMesh {
    pub submesh_index: usize,
    pub positions: Vec<Vec3>,
    pub prev_positions: Vec<Vec3>,
    pub velocities: Vec<Vec3>,
    pub inv_masses: Vec<f64>,
    pub pin_weights: Vec<f32>,
    pub skinned_targets: Vec<Vec3>,
    pub edges: Vec<(usize, usize, f64)>,
    pub tets: Vec<([usize; 4], f64)>,
    pub neighbor_sets: Vec<Vec<usize>>,
    pub self_contact_dist: f64,
    pub active_colliders: Option<Vec<bool>>,
    pinned_verts: Vec<usize>,
    self_contact_hash: PointSpatialHash,
    candidates_scratch: Vec<u32>,
    world_colliders_scratch: Vec<WorldCollider>,
}

#[inline]
fn signed_tet_volume(p0: Vec3, p1: Vec3, p2: Vec3, p3: Vec3) -> f64 {
    (p1 - p0).dot((p2 - p0).cross(p3 - p0)) / 6.0
}

fn point_inside_collider_depth(
    p: Vec3,
    col: &ColliderPrimitive,
    bone_poses: &[(Vec3, Quat)],
) -> f64 {
    match col {
        ColliderPrimitive::Capsule {
            bone,
            a,
            b,
            radius_a,
            radius_b,
        } => {
            if *bone >= bone_poses.len() {
                return -1.0;
            }
            let (bp, br) = bone_poses[*bone];
            let wa = bp + br.rotate_vec3(v3_from_f64(*a));
            let wb = bp + br.rotate_vec3(v3_from_f64(*b));
            let ab = wb - wa;
            let ab2 = ab.norm_sq();
            let t = if ab2 > 1e-16 {
                ((p - wa).dot(ab) / ab2).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let c = wa + ab * t;
            let r = radius_a + t * (radius_b - radius_a);
            r - (p - c).norm()
        }
        ColliderPrimitive::Ellipsoid {
            bone,
            center,
            axes,
            radii,
        } => {
            if *bone >= bone_poses.len() {
                return -1.0;
            }
            let (bp, br) = bone_poses[*bone];
            let wc = bp + br.rotate_vec3(v3_from_f64(*center));
            let ax0 = br.rotate_vec3(v3_from_f64(axes[0])).normalized_or_zero();
            let ax1 = br.rotate_vec3(v3_from_f64(axes[1])).normalized_or_zero();
            let ax2 = br.rotate_vec3(v3_from_f64(axes[2])).normalized_or_zero();
            let d = p - wc;
            let lx = d.dot(ax0);
            let ly = d.dot(ax1);
            let lz = d.dot(ax2);
            let rx = radii[0].max(1e-6);
            let ry = radii[1].max(1e-6);
            let rz = radii[2].max(1e-6);
            let q = Vec3::new(lx / rx, ly / ry, lz / rz);
            let qn = q.norm();
            if qn >= 1.0 {
                return -1.0;
            }
            if qn <= 1e-12 {
                return rx.min(ry).min(rz);
            }
            let r_eff = d.norm() / qn;
            r_eff - d.norm()
        }
    }
}

impl SoftTissueMesh {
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
                // Soft-tissue vertex effective mass ~0.04 kg -> inv_mass = 25.0
                inv_masses.push(25.0);
            }
        }

        // Unique edges from surface triangles and tetrahedral elements
        let mut edge_map: BTreeMap<(usize, usize), f64> = BTreeMap::new();
        let mut neighbors: Vec<Vec<usize>> = vec![Vec::new(); n];
        let mut add_edge = |a: usize, b: usize| {
            let key = if a < b { (a, b) } else { (b, a) };
            if let std::collections::btree_map::Entry::Vacant(e) = edge_map.entry(key) {
                let len = (rest_pos[b] - rest_pos[a]).norm();
                if len > 1e-9 {
                    e.insert(len);
                    neighbors[a].push(b);
                    neighbors[b].push(a);
                }
            }
        };

        for &[ia, ib, ic] in &sub.indices {
            let (a, b, c) = (ia as usize, ib as usize, ic as usize);
            add_edge(a, b);
            add_edge(b, c);
            add_edge(c, a);
        }

        let mut tets = Vec::with_capacity(sub.tet_elements.len());
        for &[ia, ib, ic, id] in &sub.tet_elements {
            let (a, b, c, d) = (ia as usize, ib as usize, ic as usize, id as usize);
            for (u, v) in [(a, b), (a, c), (a, d), (b, c), (b, d), (c, d)] {
                add_edge(u, v);
            }
            let vol = signed_tet_volume(rest_pos[a], rest_pos[b], rest_pos[c], rest_pos[d]);
            if vol.abs() > 1e-12 && vol.is_finite() {
                tets.push(([a, b, c, d], vol));
            }
        }

        let edges: Vec<(usize, usize, f64)> = edge_map
            .into_iter()
            .map(|((a, b), len)| (a, b, len))
            .collect();

        let avg_edge = if edges.is_empty() {
            0.01
        } else {
            edges.iter().map(|e| e.2).sum::<f64>() / edges.len() as f64
        };
        let self_contact_dist = (avg_edge * 0.45).clamp(0.002, 0.007);

        // Expand neighbor_sets to 2-ring so adjacent surface facets don't self-repel
        let mut two_ring = vec![Vec::new(); n];
        for i in 0..n {
            let mut set = Vec::new();
            set.push(i);
            for &nb in &neighbors[i] {
                set.push(nb);
                for &nb2 in &neighbors[nb] {
                    set.push(nb2);
                }
            }
            set.sort_unstable();
            set.dedup();
            two_ring[i] = set;
        }

        let pinned_verts: Vec<usize> = (0..n)
            .filter(|&i| inv_masses[i] > 0.0 && f64::from(sub.pin_weights[i]) > 1e-6)
            .collect();

        Self {
            submesh_index,
            positions: initial_skinned.to_vec(),
            prev_positions: initial_skinned.to_vec(),
            velocities: vec![Vec3::ZERO; n],
            inv_masses,
            pin_weights: sub.pin_weights.clone(),
            skinned_targets: initial_skinned.to_vec(),
            edges,
            tets,
            neighbor_sets: two_ring,
            self_contact_dist,
            active_colliders: None,
            pinned_verts,
            self_contact_hash: PointSpatialHash::build(&[], self_contact_dist * 1.5),
            candidates_scratch: Vec::with_capacity(32),
            world_colliders_scratch: Vec::new(),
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
        colliders: &[ColliderPrimitive],
        bone_poses: &[(Vec3, Quat)],
    ) {
        let n = self.positions.len();
        if n == 0 {
            return;
        }

        // 1. Semi-implicit prediction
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
        let alpha_edge = cfg.tissue_stretch_compliance * inv_dt2;
        let alpha_vol = cfg.tissue_volume_compliance * inv_dt2;
        const MAX_TET_D: f64 = 0.006;
        const MAX_TET_D2: f64 = MAX_TET_D * MAX_TET_D;

        // 2. XPBD distance + tet volume + pin-tether iterations
        for _ in 0..3 {
            // Pin tethers for partially pinned vertices (0 < pin < 0.999)
            for &i in &self.pinned_verts {
                let w_i = self.inv_masses[i];
                if w_i == 0.0 {
                    continue;
                }
                let pin = f64::from(self.pin_weights[i]);
                let k = cfg.tissue_pin_stiffness * (pin / (1.0 - pin).max(1e-3));
                let alpha_pin = inv_dt2 / k.max(1e-6);
                let diff = self.positions[i] - self.skinned_targets[i];
                let dist2 = diff.norm_sq();
                if dist2 > 1e-24 {
                    let dl_over_dist = -1.0 / (w_i + alpha_pin);
                    self.positions[i] += diff * (dl_over_dist * w_i);
                }
            }

            // Structural / shear edges
            for &(a, b, rest_len) in &self.edges {
                let wa = self.inv_masses[a];
                let wb = self.inv_masses[b];
                let w_sum = wa + wb;
                if w_sum <= 0.0 {
                    continue;
                }
                let diff = self.positions[b] - self.positions[a];
                let len = diff.norm();
                if len <= 1e-12 {
                    continue;
                }
                let c = len - rest_len;
                let dl = -c / (w_sum + alpha_edge);
                let corr = diff * (dl / len);
                if wa > 0.0 {
                    self.positions[a] -= corr * wa;
                }
                if wb > 0.0 {
                    self.positions[b] += corr * wb;
                }
            }

            // Tetrahedral volume conservation + strict positive-volume anti-inversion barrier
            for &([i0, i1, i2, i3], rest_vol) in &self.tets {
                let w0 = self.inv_masses[i0];
                let w1 = self.inv_masses[i1];
                let w2 = self.inv_masses[i2];
                let w3 = self.inv_masses[i3];
                if w0 == 0.0 && w1 == 0.0 && w2 == 0.0 && w3 == 0.0 {
                    continue;
                }
                let p0 = self.positions[i0];
                let p1 = self.positions[i1];
                let p2 = self.positions[i2];
                let p3 = self.positions[i3];

                let e1 = p1 - p0;
                let e2 = p2 - p0;
                let e3 = p3 - p0;
                let g1 = e2.cross(e3) * (1.0 / 6.0);
                let g2 = e3.cross(e1) * (1.0 / 6.0);
                let g3 = e1.cross(e2) * (1.0 / 6.0);
                let g0 = -(g1 + g2 + g3);

                let vol = e1.dot(g1);
                let min_vol = 0.25 * rest_vol.abs();
                let is_inverting = vol * rest_vol.signum() < min_vol;
                let alpha_use = if is_inverting { 0.0 } else { alpha_vol };
                let denom = w0 * g0.norm_sq()
                    + w1 * g1.norm_sq()
                    + w2 * g2.norm_sq()
                    + w3 * g3.norm_sq()
                    + alpha_use;
                if denom <= 1e-18 {
                    continue;
                }
                let target_vol = if is_inverting {
                    rest_vol * 0.25
                } else {
                    rest_vol
                };
                let dl = -(vol - target_vol) / denom;
                let d0 = g0 * (dl * w0);
                let d1 = g1 * (dl * w1);
                let d2 = g2 * (dl * w2);
                let d3 = g3 * (dl * w3);
                let max_d2 = d0
                    .norm_sq()
                    .max(d1.norm_sq())
                    .max(d2.norm_sq())
                    .max(d3.norm_sq());
                let scale = if max_d2 > MAX_TET_D2 {
                    MAX_TET_D / max_d2.sqrt()
                } else {
                    1.0
                };

                if w0 > 0.0 {
                    self.positions[i0] += d0 * scale;
                }
                if w1 > 0.0 {
                    self.positions[i1] += d1 * scale;
                }
                if w2 > 0.0 {
                    self.positions[i2] += d2 * scale;
                }
                if w3 > 0.0 {
                    self.positions[i3] += d3 * scale;
                }
            }
        }

        // 3. Filter out internal soft-volume ellipsoids (e.g. bust/glute/pelvis proxies that
        // overlap free SoftTissue vertices at t=0) so only true inner ribcage/spine walls collide.
        if self.active_colliders.is_none() && !colliders.is_empty() && !bone_poses.is_empty() {
            let mut active = vec![true; colliders.len()];
            let free_cnt = self.inv_masses.iter().filter(|&&w| w > 0.0).count();
            if free_cnt > 0 {
                for (ci, col) in colliders.iter().enumerate() {
                    let mut deep_inside_cnt = 0usize;
                    let mut max_init_depth = 0.0_f64;
                    for i in 0..n {
                        if self.inv_masses[i] > 0.0 {
                            let d = point_inside_collider_depth(
                                self.skinned_targets[i],
                                col,
                                bone_poses,
                            );
                            if d > 0.002 {
                                deep_inside_cnt += 1;
                            }
                            if d > max_init_depth {
                                max_init_depth = d;
                            }
                        }
                    }
                    if max_init_depth > 0.004 || deep_inside_cnt * 20 >= free_cnt {
                        active[ci] = false;
                    }
                }
            }
            self.active_colliders = Some(active);
        }

        if let Some(active) = &self.active_colliders
            && !bone_poses.is_empty()
        {
            // Pre-transform active bone colliders into world space once per substep.
            let margin = cfg.skin_margin_m;
            self.world_colliders_scratch.clear();
            for (ci, col) in colliders.iter().enumerate() {
                if !active.get(ci).copied().unwrap_or(false) {
                    continue;
                }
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
                        self.world_colliders_scratch.push(WorldCollider::Capsule {
                            wa,
                            ab,
                            inv_ab2: if ab2 > 1e-16 { 1.0 / ab2 } else { 0.0 },
                            r_a: radius_a + margin,
                            dr: radius_b - radius_a,
                        });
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
                        let rx = radii[0] + margin;
                        let ry = radii[1] + margin;
                        let rz = radii[2] + margin;
                        self.world_colliders_scratch.push(WorldCollider::Ellipsoid {
                            wc,
                            ax0,
                            ax1,
                            ax2,
                            rx,
                            ry,
                            rz,
                            inv_rx: 1.0 / rx,
                            inv_ry: 1.0 / ry,
                            inv_rz: 1.0 / rz,
                        });
                    }
                }
            }
            if !self.world_colliders_scratch.is_empty() {
                for i in 0..n {
                    if self.inv_masses[i] > 0.0 {
                        resolve_point_world_colliders(
                            &mut self.positions[i],
                            &self.world_colliders_scratch,
                        );
                    }
                }
            }
        }

        // 4. Soft-tissue cleavage / self-contact repulsion between non-adjacent surface vertices
        if self.self_contact_dist > 1e-5 {
            self.self_contact_hash
                .rebuild(&self.positions, self.self_contact_dist * 1.5);
            let mut candidates = std::mem::take(&mut self.candidates_scratch);
            let min_d = self.self_contact_dist;
            let min_d2 = min_d * min_d;

            for i in 0..n {
                let wi = self.inv_masses[i];
                if wi == 0.0 {
                    continue;
                }
                self.self_contact_hash
                    .query_radius(self.positions[i], min_d, &mut candidates);
                for &j_u32 in &candidates {
                    let j = j_u32 as usize;
                    if j <= i {
                        continue;
                    }
                    let wj = self.inv_masses[j];
                    if wj == 0.0 {
                        continue;
                    }
                    let diff = self.positions[j] - self.positions[i];
                    let d2 = diff.norm_sq();
                    if d2 >= min_d2 || d2 <= 1e-16 {
                        continue;
                    }
                    if self.neighbor_sets[i].binary_search(&j).is_ok() {
                        continue;
                    }
                    let d = d2.sqrt();
                    let corr = diff * (0.5 * (min_d - d) / d);
                    let w_sum = wi + wj;
                    self.positions[i] -= corr * (2.0 * wi / w_sum);
                    self.positions[j] += corr * (2.0 * wj / w_sum);
                }
            }
            self.candidates_scratch = candidates;
        }

        // Strict positive-volume tet recovery + safe bounds (<= 1.8 cm from skinned target)
        // so soft-tissue triangles never invert or punch through outer garments.
        for &([i0, i1, i2, i3], rest_vol) in &self.tets {
            let w0 = self.inv_masses[i0];
            let w1 = self.inv_masses[i1];
            let w2 = self.inv_masses[i2];
            let w3 = self.inv_masses[i3];
            if w0 == 0.0 && w1 == 0.0 && w2 == 0.0 && w3 == 0.0 {
                continue;
            }
            let p0 = self.positions[i0];
            let p1 = self.positions[i1];
            let p2 = self.positions[i2];
            let p3 = self.positions[i3];
            let e1 = p1 - p0;
            let e2 = p2 - p0;
            let e3 = p3 - p0;
            let g1 = e2.cross(e3) * (1.0 / 6.0);
            let vol = e1.dot(g1);
            let min_vol = 0.20 * rest_vol.abs();
            if vol * rest_vol.signum() < min_vol {
                let g2 = e3.cross(e1) * (1.0 / 6.0);
                let g3 = e1.cross(e2) * (1.0 / 6.0);
                let g0 = -(g1 + g2 + g3);
                let denom = w0 * g0.norm_sq()
                    + w1 * g1.norm_sq()
                    + w2 * g2.norm_sq()
                    + w3 * g3.norm_sq();
                if denom > 1e-18 {
                    let dl = -(vol - rest_vol * 0.25) / denom;
                    if w0 > 0.0 {
                        self.positions[i0] += g0 * (dl * w0);
                    }
                    if w1 > 0.0 {
                        self.positions[i1] += g1 * (dl * w1);
                    }
                    if w2 > 0.0 {
                        self.positions[i2] += g2 * (dl * w2);
                    }
                    if w3 > 0.0 {
                        self.positions[i3] += g3 * (dl * w3);
                    }
                }
            }
        }
        const MAX_SUB_D: f64 = 0.010;
        const MAX_SUB_D2: f64 = MAX_SUB_D * MAX_SUB_D;
        const MAX_TGT_D: f64 = 0.018;
        const MAX_TGT_D2: f64 = MAX_TGT_D * MAX_TGT_D;
        for i in 0..n {
            if self.inv_masses[i] > 0.0 {
                let d_sub = self.positions[i] - self.prev_positions[i];
                let d_sub2 = d_sub.norm_sq();
                if d_sub2 > MAX_SUB_D2 {
                    self.positions[i] = self.prev_positions[i] + d_sub * (MAX_SUB_D / d_sub2.sqrt());
                }
                let d_tgt = self.positions[i] - self.skinned_targets[i];
                let d_tgt2 = d_tgt.norm_sq();
                if d_tgt2 > MAX_TGT_D2 {
                    self.positions[i] = self.skinned_targets[i] + d_tgt * (MAX_TGT_D / d_tgt2.sqrt());
                }
            }
        }

        // 5. Velocity update + viscous damping (clamped)
        let inv_dt = 1.0 / dt_sub;
        let sub_damp = cfg.velocity_damping.powf(1.0 / (cfg.substeps as f64));
        let vel_scale = inv_dt * sub_damp;
        for i in 0..n {
            if self.inv_masses[i] == 0.0 {
                self.velocities[i] = Vec3::ZERO;
            } else {
                let mut v = (self.positions[i] - self.prev_positions[i]) * vel_scale;
                let spd2 = v.norm_sq();
                if spd2 > 64.0 {
                    v *= 8.0 / spd2.sqrt();
                }
                self.velocities[i] = v;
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
