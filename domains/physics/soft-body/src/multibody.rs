use rigid_body::body::{BodyDesc, BodyId, BodyKindSpec, Shape};
use rigid_body::joints::JointKind;
use rigid_body::settings::Rigid31Settings;
use rigid_body::step::World;
use rigid_body::{Quat, Vec3};
use scene::character::{PoseSpec, SkeletonAsset};

use crate::config::SoftBodyError;
use crate::math::{
    compute_target_world_poses, normalize_quat_or_identity, quat_from_axis_angle, quat_from_xyzw,
    quat_to_axis_angle, quat_to_xyzw, swing_twist_clamp, topological_bone_order, v3_from_f64,
    v3_to_f64,
};

pub fn default_rigid_settings() -> Rigid31Settings {
    Rigid31Settings {
        rigid31_box_count: 1000,
        rigid31_step_seconds: 1.0 / 120.0,
        rigid31_settle_steps: 2400,
        rigid31_observe_steps: 4800,
        rigid31_max_penetration_edges: 0.01,
        rigid31_max_centre_drift_edges: 0.05,
        rigid31_max_linear_speed: 0.01,
        rigid31_max_angular_speed: 0.01,
        rigid31_numeric_relative_tolerance: 1e-10,
        rigid31_numeric_absolute_tolerance: 1e-12,
        rigid31_fixture_dir: "tests/fixtures".to_string(),
        rigid31_artifact_subdir: "node32-soft-body".to_string(),
        rigid31_max_root_search_levels: 12,
        rigid31_max_bodies: 4096,
        rigid31_max_pairs: 65536,
        rigid31_max_joints: 2048,
        rigid31_max_steps: 2_000_000,
        rigid31_max_input_bytes: 67_108_864,
        rigid31_max_output_bytes: 2_147_483_648,
        rigid31_max_gjk_iterations: 64,
        rigid31_max_epa_iterations: 64,
        rigid31_max_epa_faces: 512,
        rigid31_solver_velocity_iterations: 24,
        rigid31_solver_position_iterations: 8,
        rigid31_probe_timeout_seconds: 60,
        rigid31_mass_min: 1e-6,
        rigid31_mass_max: 1e9,
        rigid31_inertia_min: 1e-15,
        rigid31_inertia_max: 1e18,
        rigid31_extent_min: 1e-4,
        rigid31_extent_max: 1e4,
        rigid31_coord_abs_max: 1e6,
        rigid31_vel_abs_max: 1e4,
        rigid31_ang_vel_abs_max: 1e4,
        rigid31_dt_min: 1e-6,
        rigid31_dt_max: 0.1,
        rigid31_gravity_abs_max: 1e3,
        rigid31_restitution_min: 0.0,
        rigid31_restitution_max: 1.0,
        rigid31_friction_min: 0.0,
        rigid31_friction_max: 10.0,
    }
}

pub struct ArticulatedSkeleton {
    pub world: World,
    pub skeleton: SkeletonAsset,
    pub topo_order: Vec<usize>,
    pub bone_bodies: Vec<BodyId>,
    pub com_offsets_local: Vec<Vec3>,
    pub target_local_pos: Vec<Vec3>,
    pub target_local_rot: Vec<Quat>,
    pub target_world: Vec<(Vec3, Quat)>,
    pub bone_masses: Vec<f64>,
    pub subtree_masses: Vec<f64>,
    pub subtree_scale: Vec<f64>,
    pub grav_stab_kp: Vec<f64>,
    pub bone_inv_inertias_scalar: Vec<f64>,
    pub root_anchor_pos: Vec3,
}

impl ArticulatedSkeleton {
    pub fn new(
        skeleton: &SkeletonAsset,
        pose: &PoseSpec,
        gravity: Vec3,
    ) -> Result<Self, SoftBodyError> {
        let settings = default_rigid_settings();
        if !pose.root_pos.iter().all(|v| v.is_finite())
            || !pose.root_rot.iter().all(|v| v.is_finite())
        {
            return Err(SoftBodyError::NonFiniteState(
                "pose root transform contains non-finite values",
            ));
        }
        for bone in &skeleton.bones {
            if !bone.mass_kg.is_finite() || bone.mass_kg <= 0.0 {
                return Err(SoftBodyError::InvalidConfig(
                    "bone mass_kg must be finite and > 0",
                ));
            }
            if !bone.length.is_finite() || bone.length < 0.0 {
                return Err(SoftBodyError::InvalidConfig(
                    "bone length must be finite and >= 0",
                ));
            }
            if !bone.rest_local_pos.iter().all(|v| v.is_finite()) {
                return Err(SoftBodyError::NonFiniteState(
                    "bone rest_local_pos contains non-finite values",
                ));
            }
        }
        // Sub-millimeter (0.15 mm) articulated bone proxies require f64 BuiltinPgs precision
        // rather than Rapier3d's f32 solver tolerances.
        let mut world = World::new_determinism_oracle(settings.clone(), gravity)?;
        let n = skeleton.bones.len();
        let topo_order = topological_bone_order(skeleton);
        let raw_target_world = compute_target_world_poses(skeleton, pose);

        // Compute per-bone target local transforms
        let mut target_local_pos = Vec::with_capacity(n);
        let mut target_local_rot = Vec::with_capacity(n);
        for bone in &skeleton.bones {
            target_local_pos.push(v3_from_f64(bone.rest_local_pos));
            target_local_rot.push(quat_from_xyzw(bone.rest_local_rot));
        }
        for bt in &pose.bone_targets {
            if bt.bone_index < n {
                let bone = &skeleton.bones[bt.bone_index];
                target_local_pos[bt.bone_index] =
                    v3_from_f64(bone.rest_local_pos) + v3_from_f64(bt.local_pos_offset);
                target_local_rot[bt.bone_index] = quat_from_xyzw(bt.local_rot);
            }
        }

        // Enforce joint limits on initial world pose so initial state is limit-valid
        let mut target_world = raw_target_world;
        let root_pos = v3_from_f64(pose.root_pos);
        let root_rot = quat_from_xyzw(pose.root_rot);
        for &idx in &topo_order {
            let bone = &skeleton.bones[idx];
            match bone.parent {
                None => {
                    target_world[idx] = (
                        root_pos + root_rot.rotate_vec3(target_local_pos[idx]),
                        normalize_quat_or_identity(root_rot * target_local_rot[idx]),
                    );
                }
                Some(p) => {
                    let (pp, pr) = target_world[p];
                    let clamped = swing_twist_clamp(bone, target_local_rot[idx]);
                    target_local_rot[idx] = clamped.clamped_local_rot;
                    target_world[idx] = (
                        pp + pr.rotate_vec3(target_local_pos[idx]),
                        normalize_quat_or_identity(pr * target_local_rot[idx]),
                    );
                }
            }
        }

        let mut bone_bodies = Vec::with_capacity(n);
        let mut com_offsets_local = Vec::with_capacity(n);
        let mut bone_masses = Vec::with_capacity(n);
        let mut bone_inertias_scalar = Vec::with_capacity(n);
        let mut bone_inv_inertias_scalar = Vec::with_capacity(n);

        // Precompute children list to infer physical bone segment directions for COM placement
        let mut children: Vec<Vec<usize>> = vec![Vec::new(); n];
        for (i, bone) in skeleton.bones.iter().enumerate() {
            if let Some(p) = bone.parent {
                children[p].push(i);
            }
        }

        // Compute distinct COM offsets along each bone's physical segment direction so small proxy
        // boxes never overlap adjacent bone boxes in broadphase.
        for (i, bone) in skeleton.bones.iter().enumerate() {
            let len = bone.length.max(0.04);
            let dir_vec = if !children[i].is_empty() {
                let mut sum = Vec3::ZERO;
                for &c in &children[i] {
                    sum += v3_from_f64(skeleton.bones[c].rest_local_pos);
                }
                sum.try_normalized(1e-4).unwrap_or(Vec3::Y)
            } else if v3_from_f64(bone.rest_local_pos).y < -0.01 {
                Vec3::new(0.0, -1.0, 0.0)
            } else {
                Vec3::Y
            };
            let dir = dir_vec * (0.5 * len);
            // Ensure tiny deterministic separation for zero-length sibling bones along Y (avoid lateral X tilt)
            let com_off = if bone.length < 0.01 {
                dir + Vec3::new(0.0, 0.002 * ((i % 5) as f64 + 1.0), 0.0)
            } else {
                dir
            };
            com_offsets_local.push(com_off);

            let mass = bone.mass_kg.max(0.1);
            let r = (0.12 * len).clamp(0.02, 0.08);
            let ix = (mass * (3.0 * r * r + len * len) / 12.0).max(1e-5);
            let iy = (0.5 * mass * r * r).max(1e-5);
            let inertia = Vec3::new(ix, iy, ix);
            bone_masses.push(mass);
            bone_inertias_scalar.push(ix);
            bone_inv_inertias_scalar.push(1.0 / ix);

            let (piv_w, rot_w) = target_world[i];
            let com_w = piv_w + rot_w.rotate_vec3(com_off);

            let mut desc = BodyDesc {
                kind: BodyKindSpec::Dynamic {
                    mass,
                    inertia_local: Some(inertia),
                },
                shape: Shape::Box {
                    half_extents: Vec3::splat(1.5e-4),
                },
                position: com_w,
                orientation: rot_w,
                linear_velocity: Vec3::ZERO,
                angular_velocity: Vec3::ZERO,
                restitution: 0.0,
                friction: 0.5,
                active: true,
            };
            desc.active = true;
            let bid = world.add_body(&desc)?;
            bone_bodies.push(bid);
        }

        // Static root anchor in World
        let root_anchor_pos = if n > 0 {
            target_world[topo_order[0]].0 - Vec3::new(0.0, 0.05, 0.0)
        } else {
            root_pos
        };
        let anchor_id = world.add_body(&BodyDesc::static_box(
            Vec3::splat(1.5e-4),
            root_anchor_pos,
        ))?;

        // Parent-child joints in rigid_body::World
        for &idx in &topo_order {
            let bone = &skeleton.bones[idx];
            match bone.parent {
                None => {
                    let piv_local_a = target_world[idx].0 - root_anchor_pos;
                    world.add_joint(JointKind::Distance {
                        body_a: anchor_id,
                        body_b: bone_bodies[idx],
                        local_anchor_a: piv_local_a,
                        local_anchor_b: -com_offsets_local[idx],
                        target_distance: 0.0,
                    })?;
                }
                Some(p) => {
                    let is_pure_hinge = bone.hinge_axis.is_some()
                        && bone.swing_limit_rad[0] <= 1e-6
                        && bone.swing_limit_rad[1] <= 1e-6;
                    if is_pure_hinge {
                        let ax_b = bone
                            .hinge_axis
                            .map(v3_from_f64)
                            .and_then(|v| v.try_normalized(1e-12))
                            .unwrap_or(Vec3::X);
                        let ax_a = target_local_rot[idx].rotate_vec3(ax_b);
                        world.add_joint(JointKind::Hinge {
                            body_a: bone_bodies[p],
                            body_b: bone_bodies[idx],
                            local_anchor_a: target_local_pos[idx] - com_offsets_local[p],
                            local_anchor_b: -com_offsets_local[idx],
                            local_axis_a: ax_a,
                            local_axis_b: ax_b,
                        })?;
                    } else {
                        world.add_joint(JointKind::Distance {
                            body_a: bone_bodies[p],
                            body_b: bone_bodies[idx],
                            local_anchor_a: target_local_pos[idx] - com_offsets_local[p],
                            local_anchor_b: -com_offsets_local[idx],
                            target_distance: 0.0,
                        })?;
                    }
                }
            }
        }

        // Bottom-up Steiner subtree mass, COM & rotational inertia so spine/shoulder/neck PD servos
        // and gravitational feedforward counteract inverted-pendulum and cantilevered limb torque
        let mut subtree_masses = bone_masses.clone();
        let mut subtree_inertias = bone_inertias_scalar.clone();
        let mut subtree_com_w: Vec<Vec3> = (0..n)
            .map(|i| target_world[i].0 + target_world[i].1.rotate_vec3(com_offsets_local[i]))
            .collect();
        for &i in topo_order.iter().rev() {
            if let Some(p) = skeleton.bones[i].parent {
                let d = target_local_pos[i] + target_local_rot[i].rotate_vec3(com_offsets_local[i])
                    - com_offsets_local[p];
                let r2 = d.norm_sq();
                let m_p = subtree_masses[p];
                let m_c = subtree_masses[i];
                let m_tot = m_p + m_c;
                if m_tot > 1e-12 {
                    subtree_com_w[p] = (subtree_com_w[p] * m_p + subtree_com_w[i] * m_c) / m_tot;
                }
                subtree_masses[p] = m_tot;
                subtree_inertias[p] += subtree_inertias[i] + m_c * r2;
            }
        }
        let g_mag = gravity.norm();
        let subtree_scale: Vec<f64> = (0..n)
            .map(|i| (subtree_inertias[i] / bone_inertias_scalar[i].max(1e-8)).clamp(1.0, 500.0))
            .collect();
        let grav_stab_kp: Vec<f64> = (0..n)
            .map(|i| {
                let lever = (subtree_com_w[i] - target_world[i].0).norm().max(0.04);
                12.0 * subtree_masses[i] * g_mag * lever / bone_inertias_scalar[i].max(1e-8)
            })
            .collect();

        Ok(Self {
            world,
            skeleton: skeleton.clone(),
            topo_order,
            bone_bodies,
            com_offsets_local,
            target_local_pos,
            target_local_rot,
            target_world,
            bone_masses,
            subtree_masses,
            subtree_scale,
            grav_stab_kp,
            bone_inv_inertias_scalar,
            root_anchor_pos,
        })
    }

    pub fn step(
        &mut self,
        dt: f64,
        kp: f64,
        kd: f64,
        damping: f64,
    ) -> Result<(), SoftBodyError> {
        self.step_with_options(dt, kp, kd, damping, 4, true)
    }

    pub fn step_with_options(
        &mut self,
        dt: f64,
        kp: f64,
        kd: f64,
        damping: f64,
        joint_xpbd_iters: usize,
        enable_final_joint_clamp: bool,
    ) -> Result<(), SoftBodyError> {
        if !dt.is_finite() || dt <= 0.0 {
            return Err(SoftBodyError::InvalidConfig("step dt must be finite and > 0"));
        }
        if !kp.is_finite()
            || kp < 0.0
            || !kd.is_finite()
            || kd < 0.0
            || !damping.is_finite()
            || damping <= 0.0
            || damping > 1.0
        {
            return Err(SoftBodyError::InvalidConfig(
                "PD/damping parameters must be finite and valid",
            ));
        }
        if self.skeleton.bones.is_empty() {
            return Ok(());
        }

        let n = self.skeleton.bones.len();

        // Snapshot current orientations and angular velocities for PD spring calculation
        let mut cur_rot = vec![Quat::IDENTITY; n];
        let mut cur_pos = vec![Vec3::ZERO; n];
        let mut cur_vel = vec![Vec3::ZERO; n];
        let mut cur_ang = vec![Vec3::ZERO; n];
        let mut inertia_local = vec![Vec3::ONE; n];
        for i in 0..n {
            let b = self.world.arena.get(self.bone_bodies[i])?;
            cur_pos[i] = b.position;
            cur_rot[i] = b.orientation;
            cur_vel[i] = b.linear_velocity;
            cur_ang[i] = b.angular_velocity;
            inertia_local[i] = b.kind.inertia_local();
        }

        // Bottom-up instantaneous subtree COM for exact gravitational feedforward compensation
        let mut subtree_com_cur = cur_pos.clone();
        let mut sub_m_acc = self.bone_masses.clone();
        for &i in self.topo_order.iter().rev() {
            if let Some(p) = self.skeleton.bones[i].parent {
                let m_p = sub_m_acc[p];
                let m_c = self.subtree_masses[i];
                let m_tot = m_p + m_c;
                if m_tot > 1e-12 {
                    subtree_com_cur[p] =
                        (subtree_com_cur[p] * m_p + subtree_com_cur[i] * m_c) / m_tot;
                }
                sub_m_acc[p] = m_tot;
            }
        }

        let apply_world_torque_dt = |idx: usize, tau_dt: Vec3| -> Vec3 {
            let il = inertia_local[idx];
            let local = cur_rot[idx].inv_rotate_vec3(tau_dt);
            let scaled = Vec3::new(
                local.x / il.x.max(1e-8),
                local.y / il.y.max(1e-8),
                local.z / il.z.max(1e-8),
            );
            cur_rot[idx].rotate_vec3(scaled)
        };

        // Apply unconditionally stable implicit PD pose-holding springs + physiological
        // anti-gravity feedforward torque (leaves ~12% static weight sag for ~1-2 deg settle,
        // and vanishes identically when gravity == 0).
        let mut delta_ang = vec![Vec3::ZERO; n];
        let mut delta_vel = vec![Vec3::ZERO; n];

        for &i in &self.topo_order {
            let bone = &self.skeleton.bones[i];
            let scale = self.subtree_scale[i];
            let gstab = self.grav_stab_kp[i];
            let piv_cur = cur_pos[i] - cur_rot[i].rotate_vec3(self.com_offsets_local[i]);
            let tau_grav =
                (subtree_com_cur[i] - piv_cur).cross(self.world.gravity * self.subtree_masses[i]);
            let tau_ff_dt = -0.88 * tau_grav * dt;

            match bone.parent {
                None => {
                    let kp_r = kp * scale * 2.0 + gstab;
                    let kd_r = (2.4 * kp_r.sqrt()).max(kd * 1.5);
                    let denom_r = 1.0 + kd_r * dt + kp_r * dt * dt;

                    let (piv_tgt, rot_tgt) = self.target_world[i];
                    let dv = ((piv_tgt - piv_cur) * (kp_r * dt)
                        - cur_vel[i] * (kd_r * dt + kp_r * dt * dt))
                        / denom_r;
                    delta_vel[i] += dv;

                    let q_err = rot_tgt * cur_rot[i].conjugate();
                    let (ax, ang) = quat_to_axis_angle(q_err);
                    let dw = (ax * (ang * kp_r * dt)
                        - cur_ang[i] * (kd_r * dt + kp_r * dt * dt))
                        / denom_r;
                    delta_ang[i] += dw + apply_world_torque_dt(i, tau_ff_dt);
                }
                Some(p) => {
                    let kp_i = kp * scale + gstab;
                    let kd_i = (2.4 * kp_i.sqrt()).max(kd);
                    let denom_i = 1.0 + kd_i * dt + kp_i * dt * dt;

                    let q_tgt = normalize_quat_or_identity(cur_rot[p] * self.target_local_rot[i]);
                    let q_err = q_tgt * cur_rot[i].conjugate();
                    let (ax, ang) = quat_to_axis_angle(q_err);
                    let rel_w = cur_ang[i] - cur_ang[p];
                    let dw_c = (ax * (ang * kp_i * dt)
                        - rel_w * (kd_i * dt + kp_i * dt * dt))
                        / denom_i;
                    delta_ang[i] += dw_c + apply_world_torque_dt(i, tau_ff_dt);
                    delta_ang[p] -= apply_world_torque_dt(p, tau_ff_dt);
                }
            }
        }

        let vel_lim = self.world.settings.rigid31_vel_abs_max * 0.5;
        let ang_lim = self.world.settings.rigid31_ang_vel_abs_max * 0.5;
        for i in 0..n {
            let b = self.world.arena.get_mut(self.bone_bodies[i])?;
            let next_v = b.linear_velocity + delta_vel[i];
            let next_w = b.angular_velocity + delta_ang[i];
            b.linear_velocity = Vec3::new(
                next_v.x.clamp(-vel_lim, vel_lim),
                next_v.y.clamp(-vel_lim, vel_lim),
                next_v.z.clamp(-vel_lim, vel_lim),
            );
            b.angular_velocity = Vec3::new(
                next_w.x.clamp(-ang_lim, ang_lim),
                next_w.y.clamp(-ang_lim, ang_lim),
                next_w.z.clamp(-ang_lim, ang_lim),
            );
        }

        // Clear warm impulses on zero-distance ball-socket Distance joints so axis flips at dist~0
        // never reverse cached impulses.
        let mut saved_warm = self.world.joints.snapshot_warm_impulses();
        for (idx, j) in self.world.joints.iter().enumerate() {
            if matches!(j.kind, JointKind::Distance { target_distance, .. } if target_distance <= 1e-12) {
                saved_warm[idx] = [0.0; 5];
            }
        }
        self.world.joints.restore_warm_impulses(&saved_warm);

        // Advance rigid_body::World (gravity, joint constraints, integration)
        self.world.step(dt)?;

        // XPBD ball-socket pivot & swing-twist / hinge angular limit projection
        let mut pos = vec![Vec3::ZERO; n];
        let mut rot = vec![Quat::IDENTITY; n];
        for i in 0..n {
            let b = self.world.arena.get(self.bone_bodies[i])?;
            pos[i] = b.position;
            rot[i] = b.orientation;
        }

        let iters = joint_xpbd_iters.max(1);
        for iter in 0..iters {
            let final_pass = enable_final_joint_clamp && (iter + 1 == iters);
            for &i in &self.topo_order {
                let bone = &self.skeleton.bones[i];
                match bone.parent {
                    None => {
                        let (piv_tgt, _) = self.target_world[i];
                        let piv_cur = pos[i] - rot[i].rotate_vec3(self.com_offsets_local[i]);
                        let err = piv_tgt - piv_cur;
                        pos[i] += err;
                    }
                    Some(p) => {
                        // 1. Swing-twist / hinge angular limit enforcement
                        let q_local = normalize_quat_or_identity(rot[p].conjugate() * rot[i]);
                        let res = swing_twist_clamp(bone, q_local);
                        if res.violation_rad > 1e-9 {
                            let q_c_target =
                                normalize_quat_or_identity(rot[p] * res.clamped_local_rot);
                            let dq = q_c_target * rot[i].conjugate();
                            let (ax, theta) = quat_to_axis_angle(dq);
                            if theta > 1e-12 {
                                if final_pass {
                                    rot[i] = q_c_target;
                                } else {
                                    let wp = self.bone_inv_inertias_scalar[p] * 0.25;
                                    let wc = self.bone_inv_inertias_scalar[i];
                                    let w_sum = (wp + wc).max(1e-12);
                                    let dq_c = quat_from_axis_angle(ax, theta * (wc / w_sum));
                                    let dq_p = quat_from_axis_angle(ax, -theta * (wp / w_sum));
                                    rot[i] = normalize_quat_or_identity(dq_c * rot[i]);
                                    rot[p] = normalize_quat_or_identity(dq_p * rot[p]);
                                }
                            }
                        }

                        // 2. Ball-socket pivot attachment (pos[p] is parent COM, so subtract com_offsets_local[p])
                        let piv_parent_base =
                            pos[p] - rot[p].rotate_vec3(self.com_offsets_local[p]);
                        let piv_p =
                            piv_parent_base + rot[p].rotate_vec3(self.target_local_pos[i]);
                        let piv_c = pos[i] - rot[i].rotate_vec3(self.com_offsets_local[i]);
                        let err = piv_p - piv_c;
                        pos[i] += err;
                    }
                }
            }
        }

        // True XPBD velocity update from total substep displacement (relative to cur_pos/cur_rot before step)
        let inv_dt = 1.0 / dt;
        let mut next_states = Vec::with_capacity(n);
        for i in 0..n {
            let lin_v = (pos[i] - cur_pos[i]) * inv_dt * damping;
            let dq = rot[i] * cur_rot[i].conjugate();
            let (ax, theta) = quat_to_axis_angle(dq);
            let ang_v = ax * (theta * inv_dt) * damping;
            let norm_q = normalize_quat_or_identity(rot[i]);
            if !pos[i].is_finite()
                || !lin_v.is_finite()
                || !ang_v.is_finite()
                || !norm_q.w.is_finite()
                || !norm_q.x.is_finite()
                || !norm_q.y.is_finite()
                || !norm_q.z.is_finite()
            {
                return Err(SoftBodyError::NonFiniteState(
                    "multibody substep produced non-finite bone pose or velocity",
                ));
            }
            next_states.push((pos[i], norm_q, lin_v, ang_v));
        }
        for (i, (p, q, lin_v, ang_v)) in next_states.into_iter().enumerate() {
            let b = self.world.arena.get_mut(self.bone_bodies[i])?;
            b.position = p;
            b.orientation = q;
            b.linear_velocity = Vec3::new(
                lin_v.x.clamp(-vel_lim, vel_lim),
                lin_v.y.clamp(-vel_lim, vel_lim),
                lin_v.z.clamp(-vel_lim, vel_lim),
            );
            b.angular_velocity = Vec3::new(
                ang_v.x.clamp(-ang_lim, ang_lim),
                ang_v.y.clamp(-ang_lim, ang_lim),
                ang_v.z.clamp(-ang_lim, ang_lim),
            );
        }

        Ok(())
    }

    pub fn current_world_poses(&self) -> Vec<(Vec3, Quat)> {
        let n = self.skeleton.bones.len();
        let mut poses = Vec::with_capacity(n);
        for i in 0..n {
            let b = self.world.arena.get(self.bone_bodies[i]).unwrap();
            let piv = b.position - b.orientation.rotate_vec3(self.com_offsets_local[i]);
            poses.push((piv, b.orientation));
        }
        poses
    }

    pub fn current_world_poses_xyzw(&self) -> Vec<([f64; 3], [f64; 4])> {
        self.current_world_poses()
            .into_iter()
            .map(|(p, r)| (v3_to_f64(p), quat_to_xyzw(r)))
            .collect()
    }

    pub fn kinetic_energy(&self) -> f64 {
        let mut ke = 0.0;
        for i in 0..self.skeleton.bones.len() {
            if let Ok(b) = self.world.arena.get(self.bone_bodies[i]) {
                let m = self.bone_masses[i];
                let inertia = b.kind.inertia_local();
                let w_local = b.orientation.inv_rotate_vec3(b.angular_velocity);
                let rot_e = 0.5
                    * (inertia.x * w_local.x * w_local.x
                        + inertia.y * w_local.y * w_local.y
                        + inertia.z * w_local.z * w_local.z);
                ke += 0.5 * m * b.linear_velocity.norm_sq() + rot_e;
            }
        }
        ke
    }

    pub fn max_joint_limit_violation_rad(&self) -> f64 {
        let poses = self.current_world_poses();
        compute_max_joint_limit_violation(&self.skeleton, &poses)
    }
}

pub fn compute_max_joint_limit_violation(
    skeleton: &SkeletonAsset,
    world_poses: &[(Vec3, Quat)],
) -> f64 {
    let mut max_viol = 0.0_f64;
    for (i, bone) in skeleton.bones.iter().enumerate() {
        if let Some(p) = bone.parent {
            let q_local =
                normalize_quat_or_identity(world_poses[p].1.conjugate() * world_poses[i].1);
            let res = swing_twist_clamp(bone, q_local);
            max_viol = max_viol.max(res.violation_rad);
        }
    }
    max_viol
}
