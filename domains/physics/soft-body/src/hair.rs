use rigid_body::{Quat, Vec3};
use scene::character::{HairDrapeMode, HairStrandSet, SkeletonAsset};

use crate::collision::{
    TriColliderMesh, resolve_edge_mesh_collision, resolve_point_mesh_collision,
    resolve_point_mesh_collision_iter,
};
use crate::config::SoftBodyConfig;
use crate::math::v3_from_f32;
use crate::spatial_hash::PointSpatialHash;

#[derive(Debug, Clone)]
pub struct SimStrand {
    pub rest_points: Vec<Vec3>,
    pub points: Vec<Vec3>,
    pub prev_points: Vec<Vec3>,
    pub velocities: Vec<Vec3>,
    pub prev_raw_vels: Vec<Vec3>,
    pub prev_in_contact: Vec<bool>,
    pub radii: Vec<f64>,
    pub pin_weights: Vec<f32>,
    pub inv_masses: Vec<f64>,
    pub target_points: Vec<Vec3>,
    pub seg_lengths: Vec<f64>,
    pub bend_lengths: Vec<f64>,
    pub root_local: Vec3,
    pub braid_group: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct HairState {
    pub head_bone: Option<usize>,
    pub head_rest_pos: Vec3,
    pub head_rest_rot: Quat,
    pub strands: Vec<SimStrand>,
    repel_flat_pts: Vec<Vec3>,
    repel_flat_meta: Vec<(usize, usize)>,
    repel_inv_masses: Vec<f64>,
    repel_radii: Vec<f64>,
    repel_deltas: Vec<Vec3>,
    repel_strand_ranges: Vec<(usize, usize)>,
    repel_hash: PointSpatialHash,
}

pub fn find_head_bone(
    skeleton: &SkeletonAsset,
    rest_poses: &[(Vec3, Quat)],
    hair: &HairStrandSet,
) -> Option<usize> {
    if skeleton.bones.is_empty() {
        return None;
    }
    if let Some(idx) = skeleton
        .bones
        .iter()
        .position(|b| b.name.eq_ignore_ascii_case("head"))
    {
        return Some(idx);
    }
    if let Some(idx) = skeleton
        .bones
        .iter()
        .position(|b| b.name.to_ascii_lowercase().contains("head"))
    {
        return Some(idx);
    }
    // Fallback: bone closest to centroid of hair roots
    if hair.strands.is_empty() {
        return Some(skeleton.bones.len() - 1);
    }
    let mut sum = Vec3::ZERO;
    for s in &hair.strands {
        sum += v3_from_f32(s.points[0]);
    }
    let centroid = sum * (1.0 / hair.strands.len() as f64);
    rest_poses
        .iter()
        .enumerate()
        .min_by(|(_, (pa, _)), (_, (pb, _))| {
            (*pa - centroid)
                .norm_sq()
                .total_cmp(&(*pb - centroid).norm_sq())
        })
        .map(|(i, _)| i)
}

impl HairState {
    pub fn new(
        hair: &HairStrandSet,
        skeleton: &SkeletonAsset,
        rest_poses: &[(Vec3, Quat)],
        initial_poses: &[(Vec3, Quat)],
    ) -> Self {
        let head_bone = find_head_bone(skeleton, rest_poses, hair);
        let (head_rest_pos, head_rest_rot) = head_bone
            .map(|b| rest_poses[b])
            .unwrap_or((Vec3::ZERO, Quat::IDENTITY));
        let (head_curr_pos, head_curr_rot) = head_bone
            .map(|b| initial_poses[b])
            .unwrap_or((Vec3::ZERO, Quat::IDENTITY));

        let mut strands = Vec::with_capacity(hair.strands.len());
        for s in &hair.strands {
            let m = s.points.len();
            let rest_points: Vec<Vec3> = s.points.iter().map(|&p| v3_from_f32(p)).collect();
            let radii: Vec<f64> = s.radii.iter().map(|&r| f64::from(r)).collect();

            let mut target_points = Vec::with_capacity(m);
            let mut inv_masses = Vec::with_capacity(m);
            for i in 0..m {
                let local = head_rest_rot.inv_rotate_vec3(rest_points[i] - head_rest_pos);
                let posed = head_curr_pos + head_curr_rot.rotate_vec3(local);
                target_points.push(posed);
                if s.pin_weights[i] >= 0.999 {
                    inv_masses.push(0.0);
                } else {
                    // Light hair point mass ~0.002 kg -> inv_mass = 500
                    inv_masses.push(500.0);
                }
            }

            let mut seg_lengths = Vec::with_capacity(m.saturating_sub(1));
            for i in 0..m.saturating_sub(1) {
                seg_lengths.push((rest_points[i + 1] - rest_points[i]).norm().max(1e-6));
            }
            let mut bend_lengths = Vec::with_capacity(m.saturating_sub(2));
            for i in 0..m.saturating_sub(2) {
                bend_lengths.push((rest_points[i + 2] - rest_points[i]).norm().max(1e-6));
            }

            let root_local = head_rest_rot.inv_rotate_vec3(rest_points[0] - head_rest_pos);

            strands.push(SimStrand {
                rest_points,
                points: target_points.clone(),
                prev_points: target_points.clone(),
                velocities: vec![Vec3::ZERO; m],
                prev_raw_vels: vec![Vec3::ZERO; m],
                prev_in_contact: vec![false; m],
                radii,
                pin_weights: s.pin_weights.clone(),
                inv_masses,
                target_points,
                seg_lengths,
                bend_lengths,
                root_local,
                braid_group: s.braid_group,
            });
        }

        Self {
            head_bone,
            head_rest_pos,
            head_rest_rot,
            strands,
            repel_flat_pts: Vec::new(),
            repel_flat_meta: Vec::new(),
            repel_inv_masses: Vec::new(),
            repel_radii: Vec::new(),
            repel_deltas: Vec::new(),
            repel_strand_ranges: Vec::new(),
            repel_hash: PointSpatialHash::build(&[], 0.004),
        }
    }

    pub fn update_targets(&mut self, bone_poses: &[(Vec3, Quat)]) {
        self.update_targets_with_threads(bone_poses, 1);
    }

    pub fn update_targets_with_threads(&mut self, bone_poses: &[(Vec3, Quat)], threads: usize) {
        let (head_curr_pos, head_curr_rot) = self
            .head_bone
            .and_then(|b| bone_poses.get(b).copied())
            .unwrap_or((Vec3::ZERO, Quat::IDENTITY));
        let head_rest_pos = self.head_rest_pos;
        let head_rest_rot = self.head_rest_rot;

        let update_slice = |slice: &mut [SimStrand]| {
            for s in slice {
                for (i, &rp) in s.rest_points.iter().enumerate() {
                    let local = head_rest_rot.inv_rotate_vec3(rp - head_rest_pos);
                    s.target_points[i] = head_curr_pos + head_curr_rot.rotate_vec3(local);
                }
            }
        };

        if self.strands.len() >= 128 && threads > 1 {
            let t = threads.min(8);
            let chunk = self.strands.len().div_ceil(t);
            std::thread::scope(|scope| {
                for ch in self.strands.chunks_mut(chunk.max(1)) {
                    scope.spawn(|| update_slice(ch));
                }
            });
        } else {
            update_slice(&mut self.strands);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn substep(
        &mut self,
        dt_sub: f64,
        gravity: Vec3,
        drape_mode: HairDrapeMode,
        drape_bias_weight: f64,
        bone_poses: &[(Vec3, Quat)],
        cfg: &SoftBodyConfig,
        skin_collider: &TriColliderMesh,
        cloth_collider: Option<&TriColliderMesh>,
        full_edge_collisions: bool,
    ) {
        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(1, 8);
        self.substep_with_threads(
            dt_sub,
            gravity,
            drape_mode,
            drape_bias_weight,
            bone_poses,
            cfg,
            skin_collider,
            cloth_collider,
            full_edge_collisions,
            threads,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn substep_with_threads(
        &mut self,
        dt_sub: f64,
        gravity: Vec3,
        drape_mode: HairDrapeMode,
        drape_bias_weight: f64,
        bone_poses: &[(Vec3, Quat)],
        cfg: &SoftBodyConfig,
        skin_collider: &TriColliderMesh,
        cloth_collider: Option<&TriColliderMesh>,
        full_edge_collisions: bool,
        threads: usize,
    ) {
        self.substep_with_options(
            dt_sub,
            gravity,
            drape_mode,
            drape_bias_weight,
            bone_poses,
            cfg,
            skin_collider,
            cloth_collider,
            true,
            full_edge_collisions,
            threads,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn substep_with_options(
        &mut self,
        dt_sub: f64,
        gravity: Vec3,
        drape_mode: HairDrapeMode,
        drape_bias_weight: f64,
        bone_poses: &[(Vec3, Quat)],
        cfg: &SoftBodyConfig,
        skin_collider: &TriColliderMesh,
        cloth_collider: Option<&TriColliderMesh>,
        run_point_collisions: bool,
        full_edge_collisions: bool,
        threads: usize,
    ) {
        if self.strands.is_empty() {
            return;
        }

        let (_, head_curr_rot) = self
            .head_bone
            .and_then(|b| bone_poses.get(b).copied())
            .unwrap_or((Vec3::ZERO, Quat::IDENTITY));

        let char_right = head_curr_rot.rotate_vec3(Vec3::X);
        let head_up = head_curr_rot.rotate_vec3(Vec3::Y);
        let char_fwd = head_curr_rot.rotate_vec3(Vec3::Z);

        let inv_dt2 = 1.0 / (dt_sub * dt_sub);
        let alpha_bend = cfg.hair_bend_compliance * inv_dt2;
        let sub_damp = cfg.velocity_damping.powf(1.0 / (cfg.substeps as f64));
        let inv_dt = 1.0 / dt_sub;
        let dense_hair = self.strands.len() > 512;
        let substep_search_r = if dense_hair { 0.006 } else { 0.012 };

        // 1 + 2. Prediction + XPBD + deformed-mesh collision projection in parallel chunks
        let solve_chunk = |strands_slice: &mut [SimStrand]| {
            let max_tris = skin_collider
                .tris
                .len()
                .max(skin_collider.edges.len())
                .max(cloth_collider.map_or(0, |c| c.tris.len().max(c.edges.len())))
                .max(1);
            let mut stamp = vec![0u32; max_tris];
            let mut stamp_id = 0u32;
            let mut candidates = Vec::with_capacity(64);
            let mut before_pts = Vec::with_capacity(32);
            let mut before_iter2 = Vec::with_capacity(32);
            let mut prev_vels = Vec::with_capacity(32);
            let mut col_disp = Vec::with_capacity(32);

            for s in strands_slice.iter_mut() {
                let m = s.points.len();
                if m < 2 {
                    continue;
                }
                prev_vels.resize(m, Vec3::ZERO);
                prev_vels.copy_from_slice(&s.velocities);
                col_disp.resize(m, Vec3::ZERO);
                col_disp.fill(Vec3::ZERO);
                before_iter2.resize(m, Vec3::ZERO);

                let is_side_or_braid = s.braid_group.is_some() || s.root_local.x.abs() > 0.03;
                let drape_acc = if drape_bias_weight > 0.0 && s.braid_group.is_none() {
                    let lx = s.root_local.x;
                    let lz = s.root_local.z;
                    let side_sign = if lx >= 0.0 { 1.0 } else { -1.0 };
                    let dir = match drape_mode {
                        HairDrapeMode::ForwardOverClavicles => {
                            if lz > -0.02 || lx.abs() > 0.03 {
                                char_fwd * 2.2 + char_right * (0.45 * side_sign) - head_up * 0.65
                            } else {
                                -char_fwd * 1.2 + char_right * (0.25 * side_sign) - head_up * 0.4
                            }
                        }
                        HairDrapeMode::LeftProfileSweep => {
                            -char_fwd * 1.8 - char_right * 0.45 - head_up * 0.4
                        }
                        HairDrapeMode::BehindShoulders => {
                            -char_fwd * 2.2 + char_right * (0.25 * side_sign) - head_up * 0.4
                        }
                        HairDrapeMode::ThreeQuarterSweep => {
                            if lx > 0.015 || lz > 0.01 {
                                char_fwd * 2.0 + char_right * 0.55 - head_up * 0.5
                            } else {
                                -char_fwd * 1.8 - char_right * 0.30 - head_up * 0.4
                            }
                        }
                    };
                    dir * (drape_bias_weight * 4.0)
                } else {
                    Vec3::ZERO
                };

                for i in 0..m {
                    s.prev_points[i] = s.points[i];
                    if s.inv_masses[i] == 0.0 {
                        s.points[i] = s.target_points[i];
                        s.velocities[i] = Vec3::ZERO;
                    } else {
                        let frac = (i as f64) / ((m - 1) as f64);
                        s.velocities[i] += (gravity + drape_acc * frac) * dt_sub;
                        s.points[i] += s.velocities[i] * dt_sub;
                    }
                }

                let n_iters = cfg.xpbd_constraint_iters.max(1);
                for iter in 0..n_iters {
                    let last_iter = iter + 1 == n_iters;
                    // Pin tethers
                    for i in 0..m {
                        let wi = s.inv_masses[i];
                        if wi == 0.0 {
                            continue;
                        }
                        let pin = f64::from(s.pin_weights[i]);
                        if pin > 1e-6 {
                            let k = cfg.hair_pin_stiffness * (pin / (1.0 - pin).max(1e-3));
                            let alpha_pin = 1.0 / (k.max(1e-6) * dt_sub * dt_sub);
                            let diff = s.points[i] - s.target_points[i];
                            let dist = diff.norm();
                            if dist > 1e-12 {
                                let dl = -dist / (wi + alpha_pin);
                                s.points[i] += diff * (dl * wi / dist);
                            }
                        }
                    }

                    // 2-hop bending distance (preserves S-wave curls)
                    for i in 0..s.bend_lengths.len() {
                        let a = i;
                        let b = i + 2;
                        let wa = s.inv_masses[a];
                        let wb = s.inv_masses[b];
                        let w_sum = wa + wb;
                        if w_sum <= 0.0 {
                            continue;
                        }
                        let diff = s.points[b] - s.points[a];
                        let len = diff.norm();
                        if len <= 1e-12 {
                            continue;
                        }
                        let dl = -(len - s.bend_lengths[i]) / (w_sum + alpha_bend);
                        let corr = diff * (dl / len);
                        if wa > 0.0 {
                            s.points[a] -= corr * wa;
                        }
                        if wb > 0.0 {
                            s.points[b] += corr * wb;
                        }
                    }

                    // Forward + backward inextensible segment sweep
                    for i in 0..s.seg_lengths.len() {
                        let wa = s.inv_masses[i];
                        let wb = s.inv_masses[i + 1];
                        let w_sum = wa + wb;
                        if w_sum <= 0.0 {
                            continue;
                        }
                        let diff = s.points[i + 1] - s.points[i];
                        let len = diff.norm();
                        if len <= 1e-12 {
                            continue;
                        }
                        let corr = diff * ((len - s.seg_lengths[i]) / (len * w_sum));
                        if wa > 0.0 {
                            s.points[i] += corr * wa;
                        }
                        if wb > 0.0 {
                            s.points[i + 1] -= corr * wb;
                        }
                    }
                    for i in (0..s.seg_lengths.len()).rev() {
                        let wa = s.inv_masses[i];
                        let wb = s.inv_masses[i + 1];
                        let w_sum = wa + wb;
                        if w_sum <= 0.0 {
                            continue;
                        }
                        let diff = s.points[i + 1] - s.points[i];
                        let len = diff.norm();
                        if len <= 1e-12 {
                            continue;
                        }
                        let corr = diff * ((len - s.seg_lengths[i]) / (len * w_sum));
                        if wa > 0.0 {
                            s.points[i] += corr * wa;
                        }
                        if wb > 0.0 {
                            s.points[i + 1] -= corr * wb;
                        }
                    }

                    before_pts.resize(m, Vec3::ZERO);
                    before_pts.copy_from_slice(&s.points);
                    if last_iter {
                        before_iter2.copy_from_slice(&s.points);
                    }
                    if dense_hair {
                        if last_iter && full_edge_collisions {
                            Self::project_strand_collisions_with_samples(
                                s,
                                cfg.hair_margin_m,
                                skin_collider,
                                cloth_collider,
                                0.010,
                                &[0.5],
                                &mut stamp,
                                &mut stamp_id,
                                &mut candidates,
                            );
                        }
                    } else if full_edge_collisions && last_iter {
                        Self::project_strand_collisions_with_samples(
                            s,
                            cfg.hair_margin_m,
                            skin_collider,
                            cloth_collider,
                            substep_search_r,
                            &[0.5],
                            &mut stamp,
                            &mut stamp_id,
                            &mut candidates,
                        );
                    } else {
                        Self::project_strand_vertex_collisions_with_r(
                            s,
                            cfg.hair_margin_m,
                            skin_collider,
                            cloth_collider,
                            substep_search_r,
                            &mut stamp,
                            &mut stamp_id,
                            &mut candidates,
                        );
                    }
                    for i in 0..m {
                        col_disp[i] += s.points[i] - before_pts[i];
                    }
                    if last_iter {
                        for i in 0..s.seg_lengths.len() {
                            let wa = s.inv_masses[i];
                            let wb = s.inv_masses[i + 1];
                            let w_sum = wa + wb;
                            if w_sum > 0.0 {
                                let diff = s.points[i + 1] - s.points[i];
                                let len = diff.norm();
                                if len > 1e-12 {
                                    let corr = diff * ((len - s.seg_lengths[i]) / (len * w_sum));
                                    if wa > 0.0 {
                                        s.points[i] += corr * wa;
                                    }
                                    if wb > 0.0 {
                                        s.points[i + 1] -= corr * wb;
                                    }
                                }
                            }
                        }
                        for i in (0..s.seg_lengths.len()).rev() {
                            let wa = s.inv_masses[i];
                            let wb = s.inv_masses[i + 1];
                            let w_sum = wa + wb;
                            if w_sum > 0.0 {
                                let diff = s.points[i + 1] - s.points[i];
                                let len = diff.norm();
                                if len > 1e-12 {
                                    let corr = diff * ((len - s.seg_lengths[i]) / (len * w_sum));
                                    if wa > 0.0 {
                                        s.points[i] += corr * wa;
                                    }
                                    if wb > 0.0 {
                                        s.points[i + 1] -= corr * wb;
                                    }
                                }
                            }
                        }
                        before_pts.copy_from_slice(&s.points);
                        if dense_hair {
                            if run_point_collisions || full_edge_collisions {
                                Self::project_strand_points_only(
                                    s,
                                    cfg.hair_margin_m,
                                    skin_collider,
                                    cloth_collider,
                                    substep_search_r,
                                    &mut stamp,
                                    &mut stamp_id,
                                    &mut candidates,
                                );
                            }
                        } else {
                            Self::project_strand_vertex_collisions_with_r(
                                s,
                                cfg.hair_margin_m,
                                skin_collider,
                                cloth_collider,
                                substep_search_r,
                                &mut stamp,
                                &mut stamp_id,
                                &mut candidates,
                            );
                        }
                        for i in 0..m {
                            col_disp[i] += s.points[i] - before_pts[i];
                        }
                    }
                }
                // Safe per-substep displacement clamp for smooth settling + contact damping
                for i in 0..m {
                    if s.inv_masses[i] > 0.0 {
                        if col_disp[i].norm_sq() <= 1e-18 {
                            let d = s.points[i] - s.prev_points[i];
                            let dn = d.norm();
                            if dn > 0.015 {
                                s.points[i] = s.prev_points[i] + d * (0.015 / dn);
                            }
                        }
                        let disp = if col_disp[i].norm_sq() > 1e-18 {
                            col_disp[i]
                        } else {
                            s.points[i] - before_iter2[i]
                        };
                        let d_sq = disp.norm_sq();
                        if d_sq > 1e-18 {
                            let d = d_sq.sqrt();
                            let n = disp * (1.0 / d);
                            let d_lat = disp - head_up * disp.dot(head_up);
                            let dl_norm = d_lat.norm();
                            // Smooth lateral clamp on side-braid/tendril substep pushouts prevents spiky horizontal ear tufts
                            if is_side_or_braid && dl_norm > 0.004 && col_disp[i].norm_sq() > 1e-18 {
                                let clamped_lat = d_lat * (0.004 / dl_norm);
                                s.points[i] += clamped_lat - d_lat;
                            }
                            let u = s.points[i] - s.prev_points[i];
                            let u_tan = u - n * u.dot(n);
                            let ut_norm = u_tan.norm();
                            let thresh = 1.1 * (d + 1.5e-4);
                            let mut damped_tan = if ut_norm <= thresh {
                                Vec3::ZERO
                            } else {
                                u_tan * ((ut_norm - thresh) / ut_norm * 0.05)
                            };
                            if is_side_or_braid && dl_norm > 1e-6 {
                                let dt_lat = damped_tan - head_up * damped_tan.dot(head_up);
                                damped_tan -= dt_lat * 0.75;
                            }
                            s.prev_points[i] = s.points[i] - damped_tan;
                        }
                    }
                }
                // Record per-point contact + previous velocity
                for i in 0..m {
                    let in_c = col_disp[i].norm_sq() > 1e-18;
                    if s.inv_masses[i] == 0.0 {
                        s.prev_in_contact[i] = false;
                        s.prev_raw_vels[i] = Vec3::ZERO;
                    } else {
                        let raw_v = (s.points[i] - s.prev_points[i]) * inv_dt;
                        let mut v = raw_v * sub_damp;
                        if s.prev_in_contact[i] && !in_c {
                            v *= 0.1;
                        }
                        if in_c {
                            let c_lat = (col_disp[i] - head_up * col_disp[i].dot(head_up)).norm();
                            if c_lat > 1e-6 {
                                let v_lat = v - head_up * v.dot(head_up);
                                v -= v_lat * (if is_side_or_braid { 0.75 } else { 0.45 });
                            }
                        }
                        let pr = s.prev_raw_vels[i];
                        if v.x * prev_vels[i].x < -1e-12 || v.x * pr.x < -1e-12 {
                            v.x *= 0.05;
                        }
                        if v.y * prev_vels[i].y < -1e-12 || v.y * pr.y < -1e-12 {
                            v.y *= 0.05;
                        }
                        if v.z * prev_vels[i].z < -1e-12 || v.z * pr.z < -1e-12 {
                            v.z *= 0.05;
                        }
                        s.velocities[i] = v;
                        s.prev_in_contact[i] = in_c;
                        s.prev_raw_vels[i] = raw_v;
                    }
                }
            }
        };

        if self.strands.len() >= 128 && threads > 1 {
            let t = threads.clamp(1, 8);
            let chunk_size = self.strands.len().div_ceil(t);
            std::thread::scope(|scope| {
                for chunk in self.strands.chunks_mut(chunk_size.max(1)) {
                    scope.spawn(|| solve_chunk(chunk));
                }
            });
        } else {
            solve_chunk(&mut self.strands);
        }

        // 3. Deterministic hair-hair self-repulsion + 4. Velocity update & Kelvin-Voigt in parallel
        self.resolve_self_repulsion(cfg.hair_self_repel_margin_m, threads);

        let flat_meta = &self.repel_flat_meta;
        let repel_deltas = &self.repel_deltas;
        let strand_ranges = &self.repel_strand_ranges;
        let finish_chunk = |strands_slice: &mut [SimStrand], ranges_slice: &[(usize, usize)]| {
            let mut before_pts = Vec::with_capacity(32);
            for (local_si, s) in strands_slice.iter_mut().enumerate() {
                let (r_start, r_end) = ranges_slice[local_si];
                let moved = repel_deltas[r_start..r_end]
                    .iter()
                    .any(|d| d.norm_sq() > 1e-18);
                if moved {
                    let m = s.points.len();
                    before_pts.resize(m, Vec3::ZERO);
                    before_pts.copy_from_slice(&s.points);
                    let is_side_or_braid = s.braid_group.is_some() || s.root_local.x.abs() > 0.03;
                    let lat_cap = if is_side_or_braid { 0.002 } else { 0.0035 };
                    for fi in r_start..r_end {
                        let (_, pi) = flat_meta[fi];
                        let mut delta = repel_deltas[fi];
                        let d_lat = delta - head_up * delta.dot(head_up);
                        let dl_n = d_lat.norm();
                        if dl_n > lat_cap {
                            delta += d_lat * (lat_cap / dl_n - 1.0);
                        }
                        if is_side_or_braid && dl_n > 1e-6 {
                            delta -= head_up * (0.20 * dl_n.min(lat_cap));
                        }
                        s.points[pi] += delta;
                    }
                    for i in 0..s.seg_lengths.len() {
                        let wa = s.inv_masses[i];
                        let wb = s.inv_masses[i + 1];
                        let w_sum = wa + wb;
                        if w_sum <= 0.0 {
                            continue;
                        }
                        let diff = s.points[i + 1] - s.points[i];
                        let len = diff.norm();
                        if len > 1e-12 {
                            let corr = diff * ((len - s.seg_lengths[i]) / (len * w_sum));
                            if wa > 0.0 {
                                s.points[i] += corr * wa;
                            }
                            if wb > 0.0 {
                                s.points[i + 1] -= corr * wb;
                            }
                        }
                    }
                    for i in 0..m {
                        if s.inv_masses[i] > 0.0 {
                            let disp = s.points[i] - before_pts[i];
                            let d_sq = disp.norm_sq();
                            if d_sq > 1e-18 {
                                let d = d_sq.sqrt();
                                let n = disp * (1.0 / d);
                                let u = s.points[i] - s.prev_points[i];
                                let u_tan = u - n * u.dot(n);
                                let ut_norm = u_tan.norm();
                                let thresh = 1.1 * (d + 1.5e-4);
                                let damped_tan = if ut_norm <= thresh {
                                    Vec3::ZERO
                                } else {
                                    u_tan * ((ut_norm - thresh) / ut_norm * 0.05)
                                };
                                s.prev_points[i] = s.points[i] - damped_tan;
                            }
                        }
                    }
                    // Update velocities after self-repulsion modification (damp horizontal flare)
                    for i in 0..m {
                        if s.inv_masses[i] == 0.0 {
                            s.velocities[i] = Vec3::ZERO;
                        } else {
                            let raw_v = (s.points[i] - s.prev_points[i]) * inv_dt;
                            let mut v = raw_v * sub_damp;
                            let v_lat = v - head_up * v.dot(head_up);
                            v -= v_lat * (if is_side_or_braid { 0.65 } else { 0.30 });
                            let pr = s.prev_raw_vels[i];
                            if v.x * pr.x < -1e-12 {
                                v.x *= 0.05;
                            }
                            if v.y * pr.y < -1e-12 {
                                v.y *= 0.05;
                            }
                            if v.z * pr.z < -1e-12 {
                                v.z *= 0.05;
                            }
                            s.velocities[i] = v;
                            s.prev_raw_vels[i] = raw_v;
                        }
                    }
                }

                for i in 0..s.points.len() {
                    if s.inv_masses[i] == 0.0 {
                        s.velocities[i] = Vec3::ZERO;
                    } else {
                        let mut v = s.velocities[i];
                        if v.norm_sq() < 1e-12 {
                            v = Vec3::ZERO;
                        }
                        let spd = v.norm();
                        if spd > 4.0 {
                            v *= 4.0 / spd;
                        }
                        s.velocities[i] = v;
                    }
                }
                for _ in 0..6 {
                    for i in 0..s.seg_lengths.len() {
                        let wa = if s.prev_in_contact[i] && s.velocities[i].norm_sq() <= 1e-12 {
                            0.0
                        } else {
                            s.inv_masses[i]
                        };
                        let wb =
                            if s.prev_in_contact[i + 1] && s.velocities[i + 1].norm_sq() <= 1e-12 {
                                0.0
                            } else {
                                s.inv_masses[i + 1]
                            };
                        let w_sum = wa + wb;
                        if w_sum <= 0.0 {
                            continue;
                        }
                        let e_dir = (s.points[i + 1] - s.points[i]).normalized_or_zero();
                        let dv = s.velocities[i + 1] - s.velocities[i];
                        let dv_axial = e_dir * dv.dot(e_dir);
                        let damp_imp = dv_axial * 0.48 + (dv - dv_axial) * 0.30;
                        if wa > 0.0 {
                            s.velocities[i] += damp_imp * (wa / w_sum);
                        }
                        if wb > 0.0 {
                            s.velocities[i + 1] -= damp_imp * (wb / w_sum);
                        }
                    }
                }
            }
        };

        if self.strands.len() >= 128 && threads > 1 && strand_ranges.len() == self.strands.len() {
            let t = threads.clamp(1, 8);
            let chunk_size = self.strands.len().div_ceil(t);
            std::thread::scope(|scope| {
                for (sc, rc) in self
                    .strands
                    .chunks_mut(chunk_size.max(1))
                    .zip(strand_ranges.chunks(chunk_size.max(1)))
                {
                    scope.spawn(|| finish_chunk(sc, rc));
                }
            });
        } else if strand_ranges.len() == self.strands.len() {
            finish_chunk(&mut self.strands, strand_ranges);
        } else {
            let empty_ranges = vec![(0usize, 0usize); self.strands.len()];
            finish_chunk(&mut self.strands, &empty_ranges);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn project_strand_points_only(
        s: &mut SimStrand,
        hair_margin: f64,
        skin_collider: &TriColliderMesh,
        cloth_collider: Option<&TriColliderMesh>,
        search_r: f64,
        stamp: &mut [u32],
        stamp_id: &mut u32,
        candidates: &mut Vec<u32>,
    ) {
        let m = s.points.len();
        if let Some(cloth) = cloth_collider
            && !cloth.tris.is_empty()
        {
            for i in 0..m {
                if s.inv_masses[i] > 0.0 {
                    let margin = hair_margin + s.radii[i];
                    resolve_point_mesh_collision(
                        &mut s.points[i],
                        cloth,
                        margin,
                        search_r,
                        true,
                        stamp,
                        stamp_id,
                        candidates,
                    );
                }
            }
        }
        if !skin_collider.tris.is_empty() {
            for i in 0..m {
                if s.inv_masses[i] > 0.0 {
                    let margin = hair_margin + s.radii[i];
                    resolve_point_mesh_collision(
                        &mut s.points[i],
                        skin_collider,
                        margin,
                        search_r,
                        false,
                        stamp,
                        stamp_id,
                        candidates,
                    );
                }
            }
        }
    }

    pub fn project_strand_vertex_collisions(
        s: &mut SimStrand,
        hair_margin: f64,
        skin_collider: &TriColliderMesh,
        cloth_collider: Option<&TriColliderMesh>,
        stamp: &mut [u32],
        stamp_id: &mut u32,
        candidates: &mut Vec<u32>,
    ) {
        Self::project_strand_vertex_collisions_with_r(
            s,
            hair_margin,
            skin_collider,
            cloth_collider,
            0.025,
            stamp,
            stamp_id,
            candidates,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn project_strand_vertex_collisions_with_r(
        s: &mut SimStrand,
        hair_margin: f64,
        skin_collider: &TriColliderMesh,
        cloth_collider: Option<&TriColliderMesh>,
        search_r: f64,
        stamp: &mut [u32],
        stamp_id: &mut u32,
        candidates: &mut Vec<u32>,
    ) {
        Self::project_strand_vertex_collisions_with_samples(
            s,
            hair_margin,
            skin_collider,
            cloth_collider,
            search_r,
            &[0.5],
            stamp,
            stamp_id,
            candidates,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn project_strand_vertex_collisions_with_samples(
        s: &mut SimStrand,
        hair_margin: f64,
        skin_collider: &TriColliderMesh,
        cloth_collider: Option<&TriColliderMesh>,
        search_r: f64,
        sub_samples: &[f64],
        stamp: &mut [u32],
        stamp_id: &mut u32,
        candidates: &mut Vec<u32>,
    ) {
        let m = s.points.len();
        let max_scale = if sub_samples.len() > 1 { 4.0 } else { 1.0 };
        let passes = if sub_samples.len() > 1 { 16 } else { 1 };
        for _ in 0..passes {
            let mut moved = false;
            if let Some(cloth) = cloth_collider
                && !cloth.tris.is_empty()
            {
                if passes > 1 {
                    for i in 0..m {
                        if s.inv_masses[i] > 0.0 {
                            let margin = hair_margin + s.radii[i];
                            if resolve_point_mesh_collision_iter(
                                &mut s.points[i],
                                cloth,
                                margin,
                                search_r,
                                true,
                                4,
                                stamp,
                                stamp_id,
                                candidates,
                            ) {
                                moved = true;
                            }
                        }
                    }
                }
                for i in 0..m.saturating_sub(1) {
                    let wa = s.inv_masses[i];
                    let wb = s.inv_masses[i + 1];
                    if wa == 0.0 && wb == 0.0 {
                        continue;
                    }
                    let seg_r = 0.5 * (s.radii[i] + s.radii[i + 1]);
                    let margin = hair_margin + seg_r;
                    let mut pa = s.points[i];
                    let mut pb = s.points[i + 1];
                    for &t in sub_samples {
                        let mut mid = pa + (pb - pa) * t;
                        if resolve_point_mesh_collision_iter(
                            &mut mid,
                            cloth,
                            margin,
                            search_r,
                            true,
                            if passes > 1 { 3 } else { 1 },
                            stamp,
                            stamp_id,
                            candidates,
                        ) {
                            let b0 = 1.0 - t;
                            let b1 = t;
                            let denom = wa * b0 * b0 + wb * b1 * b1;
                            if denom > 1e-18 {
                                let corr = mid - (pa + (pb - pa) * t);
                                pa += corr * (wa * b0 / denom).min(max_scale);
                                pb += corr * (wb * b1 / denom).min(max_scale);
                                moved = true;
                            }
                        }
                    }
                    s.points[i] = pa;
                    s.points[i + 1] = pb;
                }
                if passes == 1 {
                    for i in 0..m {
                        if s.inv_masses[i] > 0.0 {
                            let margin = hair_margin + s.radii[i];
                            if resolve_point_mesh_collision(
                                &mut s.points[i],
                                cloth,
                                margin,
                                search_r,
                                true,
                                stamp,
                                stamp_id,
                                candidates,
                            ) {
                                moved = true;
                            }
                        }
                    }
                }
            }
            if !skin_collider.tris.is_empty() {
                if passes > 1 {
                    for i in 0..m {
                        if s.inv_masses[i] > 0.0 {
                            let margin = hair_margin + s.radii[i];
                            if resolve_point_mesh_collision_iter(
                                &mut s.points[i],
                                skin_collider,
                                margin,
                                search_r,
                                false,
                                4,
                                stamp,
                                stamp_id,
                                candidates,
                            ) {
                                moved = true;
                            }
                        }
                    }
                }
                for i in 0..m.saturating_sub(1) {
                    let wa = s.inv_masses[i];
                    let wb = s.inv_masses[i + 1];
                    if wa == 0.0 && wb == 0.0 {
                        continue;
                    }
                    let seg_r = 0.5 * (s.radii[i] + s.radii[i + 1]);
                    let margin = hair_margin + seg_r;
                    let mut pa = s.points[i];
                    let mut pb = s.points[i + 1];
                    for &t in sub_samples {
                        let mut mid = pa + (pb - pa) * t;
                        if resolve_point_mesh_collision_iter(
                            &mut mid,
                            skin_collider,
                            margin,
                            search_r,
                            false,
                            if passes > 1 { 3 } else { 1 },
                            stamp,
                            stamp_id,
                            candidates,
                        ) {
                            let b0 = 1.0 - t;
                            let b1 = t;
                            let denom = wa * b0 * b0 + wb * b1 * b1;
                            if denom > 1e-18 {
                                let corr = mid - (pa + (pb - pa) * t);
                                pa += corr * (wa * b0 / denom).min(max_scale);
                                pb += corr * (wb * b1 / denom).min(max_scale);
                                moved = true;
                            }
                        }
                    }
                    s.points[i] = pa;
                    s.points[i + 1] = pb;
                }
                if passes == 1 {
                    for i in 0..m {
                        if s.inv_masses[i] > 0.0 {
                            let margin = hair_margin + s.radii[i];
                            if resolve_point_mesh_collision(
                                &mut s.points[i],
                                skin_collider,
                                margin,
                                search_r,
                                false,
                                stamp,
                                stamp_id,
                                candidates,
                            ) {
                                moved = true;
                            }
                        }
                    }
                }
            }
            if !moved {
                break;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn project_strand_collisions(
        s: &mut SimStrand,
        hair_margin: f64,
        skin_collider: &TriColliderMesh,
        cloth_collider: Option<&TriColliderMesh>,
        search_r: f64,
        stamp: &mut [u32],
        stamp_id: &mut u32,
        candidates: &mut Vec<u32>,
    ) {
        Self::project_strand_collisions_with_samples(
            s,
            hair_margin,
            skin_collider,
            cloth_collider,
            search_r,
            &[0.25, 0.5, 0.75],
            stamp,
            stamp_id,
            candidates,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn project_strand_collisions_with_samples(
        s: &mut SimStrand,
        hair_margin: f64,
        skin_collider: &TriColliderMesh,
        cloth_collider: Option<&TriColliderMesh>,
        search_r: f64,
        sub_samples: &[f64],
        stamp: &mut [u32],
        stamp_id: &mut u32,
        candidates: &mut Vec<u32>,
    ) {
        let m = s.points.len();

        let collide_against = |s: &mut SimStrand,
                               mesh: &TriColliderMesh,
                               ignore_rim: bool,
                               stamp: &mut [u32],
                               stamp_id: &mut u32,
                               candidates: &mut Vec<u32>| {
            if mesh.tris.is_empty() {
                return;
            }
            for i in 0..m {
                if s.inv_masses[i] > 0.0 {
                    let margin = hair_margin + s.radii[i];
                    resolve_point_mesh_collision(
                        &mut s.points[i],
                        mesh,
                        margin,
                        search_r,
                        ignore_rim,
                        stamp,
                        stamp_id,
                        candidates,
                    );
                }
            }
            for i in 0..m.saturating_sub(1) {
                let wa = s.inv_masses[i];
                let wb = s.inv_masses[i + 1];
                if wa == 0.0 && wb == 0.0 {
                    continue;
                }
                let seg_r = 0.5 * (s.radii[i] + s.radii[i + 1]);
                let margin = hair_margin + seg_r;
                let mut pa = s.points[i];
                let mut pb = s.points[i + 1];

                resolve_edge_mesh_collision(
                    &mut pa,
                    &mut pb,
                    wa,
                    wb,
                    mesh,
                    margin,
                    search_r,
                    ignore_rim,
                    stamp,
                    stamp_id,
                    candidates,
                );

                for &t in sub_samples {
                    let mut mid = pa + (pb - pa) * t;
                    if resolve_point_mesh_collision(
                        &mut mid,
                        mesh,
                        margin,
                        search_r,
                        ignore_rim,
                        stamp,
                        stamp_id,
                        candidates,
                    ) {
                        let b0 = 1.0 - t;
                        let b1 = t;
                        let denom = wa * b0 * b0 + wb * b1 * b1;
                        if denom > 1e-18 {
                            let corr = mid - (pa + (pb - pa) * t);
                            let sa = (wa * b0 / denom).min(1.0);
                            let sb = (wb * b1 / denom).min(1.0);
                            pa += corr * sa;
                            pb += corr * sb;
                        }
                    }
                }
                s.points[i] = pa;
                s.points[i + 1] = pb;
            }
        };

        if let Some(cloth) = cloth_collider {
            collide_against(s, cloth, true, stamp, stamp_id, candidates);
        }
        collide_against(s, skin_collider, false, stamp, stamp_id, candidates);
    }

    #[allow(clippy::too_many_arguments)]
    fn project_strand_skin_strict(
        s: &mut SimStrand,
        hair_margin: f64,
        skin_collider: &TriColliderMesh,
        search_r: f64,
        stamp: &mut [u32],
        stamp_id: &mut u32,
        candidates: &mut Vec<u32>,
    ) {
        if skin_collider.tris.is_empty() {
            return;
        }
        let m = s.points.len();
        let seg_count = m.saturating_sub(1);
        for pass in 0..20 {
            let mut moved = false;
            for i in 0..m {
                if s.inv_masses[i] > 0.0 {
                    let margin = hair_margin + s.radii[i];
                    if resolve_point_mesh_collision_iter(
                        &mut s.points[i],
                        skin_collider,
                        margin,
                        search_r,
                        false,
                        4,
                        stamp,
                        stamp_id,
                        candidates,
                    ) {
                        moved = true;
                    }
                }
            }
            for i in 0..seg_count {
                let wa = s.inv_masses[i];
                let wb = s.inv_masses[i + 1];
                if wa == 0.0 && wb == 0.0 {
                    continue;
                }
                let seg_r = 0.5 * (s.radii[i] + s.radii[i + 1]);
                let margin = hair_margin + seg_r;
                let mut pa = s.points[i];
                let mut pb = s.points[i + 1];
                for &t in &[0.25_f64, 0.5, 0.75] {
                    let mid = pa + (pb - pa) * t;
                    *stamp_id = stamp_id.wrapping_add(1).max(1);
                    if *stamp_id == 1 {
                        stamp.fill(0);
                    }
                    if let Some(hit) =
                        skin_collider.query_point(mid, search_r, stamp, *stamp_id, candidates)
                        && hit.signed_distance < margin - 1e-8
                        && hit.signed_distance > -search_r
                    {
                        if pass < 8 {
                            let target = hit.closest_point + hit.normal * margin;
                            let b0 = 1.0 - t;
                            let b1 = t;
                            let denom = wa * b0 * b0 + wb * b1 * b1;
                            if denom > 1e-18 {
                                let corr = target - mid;
                                pa += corr * (wa * b0 / denom).min(4.0);
                                pb += corr * (wb * b1 / denom).min(4.0);
                                moved = true;
                            }
                        } else {
                            let push = hit.normal * (margin - hit.signed_distance);
                            if wa > 0.0 && wb > 0.0 {
                                pa += push;
                                pb += push;
                            } else if wa > 0.0 {
                                pa += push * (1.0 / (1.0 - t).max(0.25));
                            } else {
                                pb += push * (1.0 / t.max(0.25));
                            }
                            moved = true;
                        }
                    }
                }
                s.points[i] = pa;
                s.points[i + 1] = pb;
            }
            if !moved {
                return;
            }
        }

        // Inductive root-to-tip rigid-tail rescue: ONLY runs if pass 19 still moved.
        // Preserves s.points[0..=i] invariant at each step i while clearing point i+1 and
        // chord samples [0.25, 0.5, 0.75] rigidly across tight ear/armpit creases.
        let strict_extra = hair_margin.clamp(0.00005, 0.00025);
        if m > 0 && s.inv_masses[0] > 0.0 {
            let req0 = s.radii[0] + strict_extra;
            *stamp_id = stamp_id.wrapping_add(1).max(1);
            if *stamp_id == 1 {
                stamp.fill(0);
            }
            if let Some(hit) =
                skin_collider.query_point(s.points[0], search_r, stamp, *stamp_id, candidates)
                && hit.signed_distance < s.radii[0] + 1e-6
                && hit.signed_distance > -search_r
            {
                let delta = hit.normal * (req0 - hit.signed_distance);
                for k in 0..m {
                    if s.inv_masses[k] > 0.0 {
                        s.points[k] += delta;
                    }
                }
            }
        }
        for i in 0..seg_count {
            let wa = s.inv_masses[i];
            let wb = s.inv_masses[i + 1];
            if wa == 0.0 && wb == 0.0 {
                continue;
            }
            let seg_r = 0.5 * (s.radii[i] + s.radii[i + 1]);
            for _sub in 0..20 {
                if wb > 0.0 {
                    let req_b = s.radii[i + 1] + strict_extra;
                    *stamp_id = stamp_id.wrapping_add(1).max(1);
                    if *stamp_id == 1 {
                        stamp.fill(0);
                    }
                    if let Some(hit) = skin_collider.query_point(
                        s.points[i + 1],
                        search_r,
                        stamp,
                        *stamp_id,
                        candidates,
                    ) && hit.signed_distance < s.radii[i + 1] + 1e-6
                        && hit.signed_distance > -search_r
                    {
                        let delta = hit.normal * (req_b - hit.signed_distance);
                        for k in (i + 1)..m {
                            if s.inv_masses[k] > 0.0 {
                                s.points[k] += delta;
                            }
                        }
                        continue;
                    }
                }
                let pa = s.points[i];
                let pb = s.points[i + 1];
                let mut bad_hit = None;
                for &t in &[0.25_f64, 0.5, 0.75] {
                    let mid = pa + (pb - pa) * t;
                    *stamp_id = stamp_id.wrapping_add(1).max(1);
                    if *stamp_id == 1 {
                        stamp.fill(0);
                    }
                    if let Some(hit) =
                        skin_collider.query_point(mid, search_r, stamp, *stamp_id, candidates)
                        && hit.signed_distance < seg_r + 1e-6
                        && hit.signed_distance > -search_r
                    {
                        bad_hit = Some((t, hit));
                        break;
                    }
                }
                let Some((t, hit)) = bad_hit else {
                    break;
                };
                if wb > 0.0 {
                    let delta = if _sub < 4 || wa == 0.0 {
                        hit.normal * ((seg_r + strict_extra - hit.signed_distance) / t.max(0.25))
                    } else {
                        (pa - pb) * 0.50 + hit.normal * strict_extra
                    };
                    for k in (i + 1)..m {
                        if s.inv_masses[k] > 0.0 {
                            s.points[k] += delta;
                        }
                    }
                } else if wa > 0.0 {
                    s.points[i] += hit.normal
                        * ((seg_r + strict_extra - hit.signed_distance) / (1.0 - t).max(0.25));
                }
            }
        }
    }

    pub fn project_all_collisions(
        &mut self,
        hair_margin: f64,
        skin_collider: &TriColliderMesh,
        cloth_collider: Option<&TriColliderMesh>,
        search_r: f64,
    ) {
        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(1, 8);
        self.project_all_collisions_with_threads(
            hair_margin,
            skin_collider,
            cloth_collider,
            search_r,
            threads,
        );
    }

    pub fn project_all_collisions_with_threads(
        &mut self,
        hair_margin: f64,
        skin_collider: &TriColliderMesh,
        cloth_collider: Option<&TriColliderMesh>,
        search_r: f64,
        threads: usize,
    ) {
        if self.strands.is_empty() {
            return;
        }
        let max_tris = skin_collider
            .tris
            .len()
            .max(skin_collider.edges.len())
            .max(cloth_collider.map_or(0, |c| c.tris.len().max(c.edges.len())))
            .max(1);

        let dense = self.strands.len() > 512;
        let run_slice = |slice: &mut [SimStrand]| {
            let mut stamp = vec![0u32; max_tris];
            let mut stamp_id = 0u32;
            let mut candidates = Vec::with_capacity(64);
            let mut before_pts = Vec::with_capacity(32);
            for s in slice.iter_mut() {
                before_pts.resize(s.points.len(), Vec3::ZERO);
                before_pts.copy_from_slice(&s.points);
                if dense {
                    Self::project_strand_collisions_with_samples(
                        s,
                        hair_margin,
                        skin_collider,
                        cloth_collider,
                        search_r.min(0.014),
                        &[0.5],
                        &mut stamp,
                        &mut stamp_id,
                        &mut candidates,
                    );
                    if cloth_collider.is_some() {
                        Self::project_strand_vertex_collisions_with_samples(
                            s,
                            hair_margin,
                            skin_collider,
                            cloth_collider,
                            search_r,
                            &[0.25, 0.5, 0.75],
                            &mut stamp,
                            &mut stamp_id,
                            &mut candidates,
                        );
                    }
                    Self::project_strand_skin_strict(
                        s,
                        hair_margin,
                        skin_collider,
                        search_r,
                        &mut stamp,
                        &mut stamp_id,
                        &mut candidates,
                    );
                } else {
                    Self::project_strand_collisions(
                        s,
                        hair_margin,
                        skin_collider,
                        cloth_collider,
                        search_r,
                        &mut stamp,
                        &mut stamp_id,
                        &mut candidates,
                    );
                    Self::project_strand_vertex_collisions_with_samples(
                        s,
                        hair_margin,
                        skin_collider,
                        cloth_collider,
                        search_r,
                        &[0.25, 0.5, 0.75],
                        &mut stamp,
                        &mut stamp_id,
                        &mut candidates,
                    );
                    Self::project_strand_skin_strict(
                        s,
                        hair_margin,
                        skin_collider,
                        search_r,
                        &mut stamp,
                        &mut stamp_id,
                        &mut candidates,
                    );
                }
                for i in 0..s.points.len() {
                    if s.inv_masses[i] > 0.0 {
                        let disp = s.points[i] - before_pts[i];
                        let d_sq = disp.norm_sq();
                        if d_sq > 1e-18 {
                            let n = disp * (1.0 / d_sq.sqrt());
                            let vn = s.velocities[i].dot(n);
                            if vn < 0.0 {
                                s.velocities[i] -= n * vn;
                            }
                            s.velocities[i] *= 0.5;
                        }
                    }
                }
            }
        };

        if self.strands.len() >= 128 && threads > 1 {
            let t = threads.clamp(1, 8);
            let chunk_size = self.strands.len().div_ceil(t);
            std::thread::scope(|scope| {
                for chunk in self.strands.chunks_mut(chunk_size.max(1)) {
                    scope.spawn(|| run_slice(chunk));
                }
            });
        } else {
            run_slice(&mut self.strands);
        }
    }

    fn resolve_self_repulsion(&mut self, repel_margin: f64, threads: usize) {
        if repel_margin <= 0.0 || self.strands.is_empty() {
            self.repel_strand_ranges.clear();
            self.repel_deltas.clear();
            return;
        }
        self.repel_flat_pts.clear();
        self.repel_flat_meta.clear();
        self.repel_inv_masses.clear();
        self.repel_radii.clear();
        self.repel_strand_ranges.clear();

        let mut max_r = 0.0_f64;
        for (si, s) in self.strands.iter().enumerate() {
            let start = self.repel_flat_pts.len();
            for (pi, &p) in s.points.iter().enumerate() {
                let wi = s.inv_masses[pi];
                if wi <= 0.0 {
                    continue;
                }
                self.repel_flat_pts.push(p);
                self.repel_flat_meta.push((si, pi));
                self.repel_inv_masses.push(wi);
                let r = s.radii[pi];
                self.repel_radii.push(r);
                max_r = max_r.max(r);
            }
            self.repel_strand_ranges.push((start, self.repel_flat_pts.len()));
        }

        let num_pts = self.repel_flat_pts.len();
        self.repel_deltas.resize(num_pts, Vec3::ZERO);
        if num_pts < 2 {
            self.repel_deltas.fill(Vec3::ZERO);
            return;
        }

        let query_r = (2.0 * max_r + repel_margin).max(0.002);
        self.repel_hash.rebuild(&self.repel_flat_pts, query_r * 1.5);

        let flat_pts = &self.repel_flat_pts;
        let flat_meta = &self.repel_flat_meta;
        let inv_masses = &self.repel_inv_masses;
        let radii = &self.repel_radii;
        let hash = &self.repel_hash;

        let eval_range = |start: usize, out_deltas: &mut [Vec3]| {
            let mut candidates = Vec::with_capacity(64);
            for (local_i, delta_out) in out_deltas.iter_mut().enumerate() {
                let idx_a = start + local_i;
                let (sa, pa) = flat_meta[idx_a];
                let wa = inv_masses[idx_a];
                let p_a = flat_pts[idx_a];
                let r_a = radii[idx_a];
                hash.query_radius(p_a, query_r, &mut candidates);
                let mut acc = Vec3::ZERO;
                for &idx_b_u32 in &candidates {
                    let idx_b = idx_b_u32 as usize;
                    if idx_b == idx_a {
                        continue;
                    }
                    let (sb, pb) = flat_meta[idx_b];
                    if sa == sb && pa.abs_diff(pb) <= 2 {
                        continue;
                    }
                    let min_d = r_a + radii[idx_b] + repel_margin;
                    let diff = flat_pts[idx_b] - p_a;
                    let d2 = diff.norm_sq();
                    if d2 < min_d * min_d && d2 > 1e-16 {
                        let d = d2.sqrt();
                        let wb = inv_masses[idx_b];
                        let w_sum = wa + wb;
                        let corr = diff * (0.25 * (min_d - d) / d);
                        acc -= corr * (2.0 * wa / w_sum);
                    }
                }
                *delta_out = acc;
            }
        };

        if num_pts >= 512 && threads > 1 {
            let t = threads.clamp(1, 8);
            let chunk = num_pts.div_ceil(t);
            std::thread::scope(|scope| {
                let mut rem = self.repel_deltas.as_mut_slice();
                let mut off = 0usize;
                while off < num_pts {
                    let take = chunk.min(num_pts - off);
                    let (head, tail) = rem.split_at_mut(take);
                    rem = tail;
                    let s = off;
                    off += take;
                    scope.spawn(move || eval_range(s, head));
                }
            });
        } else {
            eval_range(0, &mut self.repel_deltas);
        }
    }

    pub fn measure_skin_penetration(&self, skin_collider: &TriColliderMesh) -> f64 {
        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(1, 8);
        self.measure_skin_penetration_with_threads(skin_collider, threads)
    }

    pub fn measure_skin_penetration_with_threads(
        &self,
        skin_collider: &TriColliderMesh,
        threads: usize,
    ) -> f64 {
        self.measure_skin_penetration_with_r(skin_collider, 0.045, threads)
    }

    pub fn measure_skin_penetration_with_r(
        &self,
        skin_collider: &TriColliderMesh,
        search_r: f64,
        threads: usize,
    ) -> f64 {
        if skin_collider.tris.is_empty() || self.strands.is_empty() {
            return 0.0;
        }

        let measure_slice = |slice: &[SimStrand]| -> f64 {
            let mut stamp = vec![0u32; skin_collider.tris.len()];
            let mut stamp_id = 0u32;
            let mut candidates = Vec::with_capacity(64);
            let mut max_pen = 0.0_f64;

            for s in slice {
                let m = s.points.len();
                for i in 0..m {
                    if s.inv_masses[i] == 0.0 {
                        continue;
                    }
                    stamp_id = stamp_id.wrapping_add(1).max(1);
                    if stamp_id == 1 {
                        stamp.fill(0);
                    }
                    if let Some(hit) = skin_collider.query_point(
                        s.points[i],
                        search_r,
                        &mut stamp,
                        stamp_id,
                        &mut candidates,
                    ) && hit.signed_distance < s.radii[i]
                        && hit.signed_distance > -search_r
                    {
                        let pen = s.radii[i] - hit.signed_distance;
                        if pen > max_pen && std::env::var_os("SB_DIAG").is_some() && pen > 1e-6 {
                            eprintln!("DIAG PT m={} i={} im={:.1} r={:.5} sd={:.6} pen={:.6}", m, i, s.inv_masses[i], s.radii[i], hit.signed_distance, pen);
                        }
                        max_pen = max_pen.max(pen);
                    }
                }
                for i in 0..m.saturating_sub(1) {
                    if s.inv_masses[i] == 0.0 && s.inv_masses[i + 1] == 0.0 {
                        continue;
                    }
                    let seg_r = 0.5 * (s.radii[i] + s.radii[i + 1]);
                    let a = s.points[i];
                    let b = s.points[i + 1];
                    for t in [0.25, 0.5, 0.75] {
                        let p = a + (b - a) * t;
                        stamp_id = stamp_id.wrapping_add(1).max(1);
                        if stamp_id == 1 {
                            stamp.fill(0);
                        }
                        if let Some(hit) = skin_collider.query_point(
                            p,
                            search_r,
                            &mut stamp,
                            stamp_id,
                            &mut candidates,
                        ) && hit.signed_distance < seg_r
                            && hit.signed_distance > -search_r
                        {
                            let pen = seg_r - hit.signed_distance;
                            if pen > max_pen && std::env::var_os("SB_DIAG").is_some() && pen > 1e-6 {
                                eprintln!("DIAG SEG m={} i={} t={:.2} im=({:.1},{:.1}) seg_r={:.5} sd={:.6} pen={:.6} p=({:.4},{:.4},{:.4})",
                                    m, i, t, s.inv_masses[i], s.inv_masses[i+1], seg_r, hit.signed_distance, pen, p.x, p.y, p.z);
                            }
                            max_pen = max_pen.max(pen);
                        }
                    }
                }
            }
            max_pen
        };

        if self.strands.len() >= 128 && threads > 1 {
            let t = threads.clamp(1, 8);
            let chunk = self.strands.len().div_ceil(t);
            std::thread::scope(|scope| {
                let mut handles = Vec::with_capacity(t);
                for sc in self.strands.chunks(chunk.max(1)) {
                    handles.push(scope.spawn(move || measure_slice(sc)));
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
            measure_slice(&self.strands)
        }
    }

    pub fn kinetic_energy(&self) -> f64 {
        let mut ke = 0.0;
        for s in &self.strands {
            for i in 0..s.points.len() {
                let wi = s.inv_masses[i];
                if wi > 0.0 {
                    let m = 1.0 / wi;
                    ke += 0.5 * m * s.velocities[i].norm_sq();
                }
            }
        }
        ke
    }

    pub fn max_speed(&self) -> f64 {
        let mut max_s = 0.0_f64;
        for s in &self.strands {
            for i in 0..s.points.len() {
                if s.inv_masses[i] > 0.0 {
                    max_s = max_s.max(s.velocities[i].norm());
                }
            }
        }
        max_s
    }
}
