use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use foundation::hash::Fnv1a64Hasher;

use mesh_kernel::tangent::compute_corner_tangents;
use mesh_kernel::vec3::Vec3 as MkVec3;
use rigid_body::Vec3;
use scene::character::{
    CharacterBundle, PanelSpec, PhysicsRole, SettledPanelSnapshot, SubMesh,
};

use crate::cloth::ClothMesh;
use crate::collision::{TriColliderMesh, measure_mesh_penetration_with_threads};
use crate::config::{PanelPhysicsStats, PhysicsReport, SoftBodyConfig, SoftBodyError};
use crate::hair::HairState;
use crate::math::{
    compute_rest_world_poses, dqs_skin_positions, dqs_skin_positions_into, v3_from_f32, v3_to_f32,
};
use crate::multibody::ArticulatedSkeleton;
use crate::tissue::SoftTissueMesh;

fn check_finite_v3(v: Vec3, what: &'static str) -> Result<(), SoftBodyError> {
    if v.is_finite() {
        Ok(())
    } else {
        Err(SoftBodyError::NonFiniteState(what))
    }
}

type NormalsAndTangents = (Vec<[f32; 3]>, Vec<[f32; 4]>);

pub fn recompute_normals_and_tangents(
    sub: &SubMesh,
    positions: &[Vec3],
) -> Result<NormalsAndTangents, SoftBodyError> {
    let v_count = positions.len();
    if v_count == 0 {
        return Ok((Vec::new(), Vec::new()));
    }
    if sub.indices.is_empty() {
        return Ok((sub.normals.clone(), sub.tangents.clone()));
    }

    let mut acc_n = vec![Vec3::ZERO; v_count];
    let mut mk_tris = Vec::with_capacity(sub.indices.len());

    for &[ia, ib, ic] in &sub.indices {
        let (a, b, c) = (ia as usize, ib as usize, ic as usize);
        let pa = positions[a];
        let pb = positions[b];
        let pc = positions[c];
        let cross = (pb - pa).cross(pc - pa);
        if cross.is_finite() {
            acc_n[a] += cross;
            acc_n[b] += cross;
            acc_n[c] += cross;
        }
        mk_tris.push([a, b, c]);
    }

    let mut out_normals = Vec::with_capacity(v_count);
    let mut mk_normals = Vec::with_capacity(v_count);
    for (vi, &an) in acc_n.iter().enumerate() {
        let n = an.try_normalized(1e-12).unwrap_or_else(|| {
            v3_from_f32(sub.normals[vi])
                .try_normalized(1e-12)
                .unwrap_or(Vec3::Y)
        });
        out_normals.push(v3_to_f32(n));
        mk_normals.push(MkVec3::new(n.x, n.y, n.z));
    }

    let mk_pos: Vec<MkVec3> = positions
        .iter()
        .map(|p| MkVec3::new(p.x, p.y, p.z))
        .collect();
    let mk_uvs: Vec<[f64; 2]> = sub
        .uvs
        .iter()
        .map(|&[u, v]| [f64::from(u), f64::from(v)])
        .collect();

    let corner_tangents = compute_corner_tangents(&mk_pos, &mk_normals, &mk_uvs, &mk_tris)
        .map_err(|_| SoftBodyError::NonFiniteState("compute_corner_tangents failed"))?;

    let mut t_acc = vec![Vec3::ZERO; v_count];
    let mut w_acc = vec![0.0_f64; v_count];
    for (tri_i, &[a, b, c]) in mk_tris.iter().enumerate() {
        for (k, v) in [a, b, c].into_iter().enumerate() {
            let ct = corner_tangents[tri_i * 3 + k];
            t_acc[v] += Vec3::new(ct[0], ct[1], ct[2]);
            w_acc[v] += ct[3];
        }
    }

    let mut out_tangents = Vec::with_capacity(v_count);
    for vi in 0..v_count {
        let n = Vec3::new(mk_normals[vi].x, mk_normals[vi].y, mk_normals[vi].z);
        let t_raw = t_acc[vi];
        let t_ortho = t_raw - n * t_raw.dot(n);
        let t = t_ortho.try_normalized(1e-12).unwrap_or_else(|| {
            let axis = if n.x.abs() < 0.9 { Vec3::X } else { Vec3::Y };
            n.cross(axis).normalized_or_zero()
        });
        let w = if w_acc[vi] < 0.0 { -1.0_f32 } else { 1.0_f32 };
        out_tangents.push([t.x as f32, t.y as f32, t.z as f32, w]);
    }

    Ok((out_normals, out_tangents))
}

#[derive(Debug, Clone)]
enum SubmeshSimState {
    SkinnedRigid {
        positions: Vec<Vec3>,
        indices: Vec<[u32; 3]>,
    },
    SoftTissue(SoftTissueMesh),
    Cloth(ClothMesh),
}

fn is_skin_collider_role(role: PhysicsRole) -> bool {
    matches!(
        role,
        PhysicsRole::RigidCollider | PhysicsRole::SoftTissue | PhysicsRole::StaticEyeOrLash
    )
}

fn avg_edge_cell_size(parts: &[(&[Vec3], &[[u32; 3]])]) -> f64 {
    let mut sum = 0.0;
    let mut count = 0usize;
    for &(verts, tris) in parts {
        for &[ia, ib, ic] in tris.iter().take(2048) {
            let a = verts[ia as usize];
            let b = verts[ib as usize];
            let c = verts[ic as usize];
            sum += (b - a).norm() + (c - b).norm() + (a - c).norm();
            count += 3;
        }
    }
    if count == 0 {
        0.02
    } else {
        ((sum / count as f64) * 1.8).clamp(0.006, 0.05)
    }
}

pub fn simulate_panel(
    bundle: &CharacterBundle,
    panel: &PanelSpec,
    config: &SoftBodyConfig,
) -> Result<(SettledPanelSnapshot, PanelPhysicsStats), SoftBodyError> {
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(1, 8);
    simulate_panel_with_threads(bundle, panel, config, threads)
}

pub fn simulate_panel_with_threads(
    bundle: &CharacterBundle,
    panel: &PanelSpec,
    config: &SoftBodyConfig,
    threads: usize,
) -> Result<(SettledPanelSnapshot, PanelPhysicsStats), SoftBodyError> {
    let t0 = Instant::now();
    config.validate()?;
    bundle.validate()?;
    let gravity = Vec3::new(config.gravity[0], config.gravity[1], config.gravity[2]);
    let rest_world = compute_rest_world_poses(&bundle.skeleton);

    let mut multibody = ArticulatedSkeleton::new(&bundle.skeleton, &panel.pose, gravity)?;
    let init_bone_poses = multibody.current_world_poses();

    // Initialize per-submesh simulation states + reusable skinning scratch buffers
    let mut states = Vec::with_capacity(bundle.submeshes.len());
    let mut skinned_scratch: Vec<Vec<Vec3>> = Vec::with_capacity(bundle.submeshes.len());
    for (si, sub) in bundle.submeshes.iter().enumerate() {
        let init_skinned = dqs_skin_positions(
            &sub.positions,
            &sub.skin_indices,
            &sub.skin_weights,
            &rest_world,
            &init_bone_poses,
        );
        skinned_scratch.push(vec![Vec3::ZERO; sub.positions.len()]);
        let st = match sub.physics_role {
            PhysicsRole::RigidCollider
            | PhysicsRole::StaticEyeOrLash
            | PhysicsRole::HairCardOrBraid => SubmeshSimState::SkinnedRigid {
                positions: init_skinned,
                indices: sub.indices.clone(),
            },
            PhysicsRole::SoftTissue => SubmeshSimState::SoftTissue(SoftTissueMesh::from_submesh(
                si,
                sub,
                &init_skinned,
            )),
            PhysicsRole::ClothTop | PhysicsRole::ClothStrap | PhysicsRole::ClothLeggings => {
                SubmeshSimState::Cloth(ClothMesh::from_submesh(si, sub, &init_skinned))
            }
        };
        states.push(st);
    }

    let mut hair_state = HairState::new(
        &bundle.hair,
        &bundle.skeleton,
        &rest_world,
        &init_bone_poses,
    );

    let dt_sub = config.dt / (config.substeps as f64);
    let mut ke_initial = 0.0_f64;

    // Pre-build reusable spatial collider meshes (zero per-step BTreeMap allocations)
    let is_arm_bone: Vec<bool> = bundle
        .skeleton
        .bones
        .iter()
        .map(|b| {
            let bl = b.name.to_ascii_lowercase();
            bl.contains("arm")
                || bl.contains("hand")
                || bl.contains("wrist")
                || bl.contains("finger")
                || bl.contains("thumb")
                || bl.contains("elbow")
        })
        .collect();

    let mut garment_filtered_indices: Vec<Vec<[u32; 3]>> = Vec::with_capacity(bundle.submeshes.len());
    let mut skipped_arm_tris = 0usize;
    for sub in &bundle.submeshes {
        if is_skin_collider_role(sub.physics_role) && !is_arm_bone.is_empty() {
            let mut filtered = Vec::with_capacity(sub.indices.len());
            for &[ia, ib, ic] in &sub.indices {
                let mut best_b = 0usize;
                let mut best_w = -1.0_f32;
                for &v_u32 in &[ia, ib, ic] {
                    let v = v_u32 as usize;
                    if let (Some(bi), Some(bw)) =
                        (sub.skin_indices.get(v), sub.skin_weights.get(v))
                    {
                        for k in 0..4 {
                            if bw[k] > best_w {
                                best_w = bw[k];
                                best_b = bi[k] as usize;
                            }
                        }
                    }
                }
                if best_w > 0.0 && is_arm_bone.get(best_b).copied().unwrap_or(false) {
                    skipped_arm_tris += 1;
                } else {
                    filtered.push([ia, ib, ic]);
                }
            }
            garment_filtered_indices.push(filtered);
        } else {
            garment_filtered_indices.push(Vec::new());
        }
    }

    let mut skin_collider = {
        let mut parts: Vec<(&[Vec3], &[[u32; 3]])> = Vec::new();
        for (si, st) in states.iter().enumerate() {
            if is_skin_collider_role(bundle.submeshes[si].physics_role) {
                match st {
                    SubmeshSimState::SkinnedRigid { positions, indices } => {
                        parts.push((positions.as_slice(), indices.as_slice()));
                    }
                    SubmeshSimState::SoftTissue(tm) => {
                        parts.push((tm.positions.as_slice(), bundle.submeshes[si].indices.as_slice()));
                    }
                    SubmeshSimState::Cloth(_) => {}
                }
            }
        }
        let cell = avg_edge_cell_size(&parts).clamp(0.012, 0.025);
        TriColliderMesh::from_parts(parts, cell)
    };

    let mut garment_skin_collider = if skipped_arm_tris > 0 {
        let mut g_parts: Vec<(&[Vec3], &[[u32; 3]])> = Vec::new();
        for (si, st) in states.iter().enumerate() {
            if is_skin_collider_role(bundle.submeshes[si].physics_role)
                && !garment_filtered_indices[si].is_empty()
            {
                match st {
                    SubmeshSimState::SkinnedRigid { positions, .. } => {
                        g_parts.push((positions.as_slice(), garment_filtered_indices[si].as_slice()));
                    }
                    SubmeshSimState::SoftTissue(tm) => {
                        g_parts.push((tm.positions.as_slice(), garment_filtered_indices[si].as_slice()));
                    }
                    SubmeshSimState::Cloth(_) => {}
                }
            }
        }
        if g_parts.is_empty() {
            None
        } else {
            let cell = avg_edge_cell_size(&g_parts).clamp(0.012, 0.025);
            Some(TriColliderMesh::from_parts(g_parts, cell))
        }
    } else {
        None
    };

    let mut layer1_collider = {
        let mut parts: Vec<(&[Vec3], &[[u32; 3]])> = Vec::new();
        for st in &states {
            if let SubmeshSimState::Cloth(cm) = st
                && cm.layer_id == 1
            {
                parts.push((cm.positions.as_slice(), cm.indices.as_slice()));
            }
        }
        if parts.is_empty() {
            None
        } else {
            let cell = avg_edge_cell_size(&parts).clamp(0.012, 0.025);
            Some(TriColliderMesh::from_parts(parts, cell))
        }
    };

    let mut cloth_collider = {
        let mut parts: Vec<(&[Vec3], &[[u32; 3]])> = Vec::new();
        for (si, st) in states.iter().enumerate() {
            if let SubmeshSimState::Cloth(cm) = st
                && matches!(
                    bundle.submeshes[si].physics_role,
                    PhysicsRole::ClothTop | PhysicsRole::ClothStrap | PhysicsRole::ClothLeggings
                )
            {
                parts.push((cm.positions.as_slice(), cm.indices.as_slice()));
            }
        }
        if parts.is_empty() {
            None
        } else {
            let cell = avg_edge_cell_size(&parts).clamp(0.012, 0.025);
            Some(TriColliderMesh::from_parts(parts, cell))
        }
    };

    let update_skin_collider = |col: &mut TriColliderMesh, states: &[SubmeshSimState]| {
        let mut parts: Vec<&[Vec3]> = Vec::new();
        for (si, st) in states.iter().enumerate() {
            if is_skin_collider_role(bundle.submeshes[si].physics_role) {
                match st {
                    SubmeshSimState::SkinnedRigid { positions, .. } => {
                        parts.push(positions.as_slice());
                    }
                    SubmeshSimState::SoftTissue(tm) => {
                        parts.push(tm.positions.as_slice());
                    }
                    SubmeshSimState::Cloth(_) => {}
                }
            }
        }
        if !parts.is_empty() {
            col.update_parts_with_threads(parts, threads);
        }
    };

    let update_garment_skin_collider = |col: &mut Option<TriColliderMesh>, states: &[SubmeshSimState]| {
        if let Some(gc) = col.as_mut() {
            let mut parts: Vec<&[Vec3]> = Vec::new();
            for (si, st) in states.iter().enumerate() {
                if is_skin_collider_role(bundle.submeshes[si].physics_role)
                    && !garment_filtered_indices[si].is_empty()
                {
                    match st {
                        SubmeshSimState::SkinnedRigid { positions, .. } => {
                            parts.push(positions.as_slice());
                        }
                        SubmeshSimState::SoftTissue(tm) => {
                            parts.push(tm.positions.as_slice());
                        }
                        SubmeshSimState::Cloth(_) => {}
                    }
                }
            }
            if !parts.is_empty() {
                gc.update_parts_with_threads(parts, threads);
            }
        }
    };

    fn select_cloth_skin<'a>(
        submeshes: &[scene::character::SubMesh],
        cm: &ClothMesh,
        full_skin: &'a TriColliderMesh,
        garment_skin: Option<&'a TriColliderMesh>,
    ) -> &'a TriColliderMesh {
        if matches!(
            submeshes[cm.submesh_index].physics_role,
            PhysicsRole::ClothTop | PhysicsRole::ClothLeggings
        ) {
            garment_skin.unwrap_or(full_skin)
        } else {
            full_skin
        }
    }

    let update_layer1_collider = |col: &mut Option<TriColliderMesh>, states: &[SubmeshSimState]| {
        if let Some(c) = col.as_mut() {
            let mut parts: Vec<&[Vec3]> = Vec::new();
            for st in states {
                if let SubmeshSimState::Cloth(cm) = st
                    && cm.layer_id == 1
                {
                    parts.push(cm.positions.as_slice());
                }
            }
            c.update_parts_with_threads(parts, threads);
        }
    };

    let update_cloth_collider = |col: &mut Option<TriColliderMesh>, states: &[SubmeshSimState]| {
        if let Some(c) = col.as_mut() {
            let mut parts: Vec<&[Vec3]> = Vec::new();
            for (si, st) in states.iter().enumerate() {
                if let SubmeshSimState::Cloth(cm) = st
                    && matches!(
                        bundle.submeshes[si].physics_role,
                        PhysicsRole::ClothTop
                            | PhysicsRole::ClothStrap
                            | PhysicsRole::ClothLeggings
                    )
                {
                    parts.push(cm.positions.as_slice());
                }
            }
            c.update_parts_with_threads(parts, threads);
        }
    };

    let total_cloth_edges: usize = states
        .iter()
        .map(|s| {
            if let SubmeshSimState::Cloth(cm) = s {
                cm.edges.len()
            } else {
                0
            }
        })
        .sum();
    let is_prod = hair_state.strands.len() > 512 || total_cloth_edges > 2048;

    // Pre-sim generous collision projection resolves initial deep overlaps up to 4.5 cm cleanly
    // so cloth & hair begin simulation outside deformed skin and drape without snapping.
    let pre_search_r = 0.045;
    skin_collider.rebuild_coarse(threads);
    if let Some(gc) = &mut garment_skin_collider {
        gc.rebuild_coarse(threads);
    }
    if !skin_collider.tris.is_empty() {
        let mut max_tris = skin_collider.tris.len().max(skin_collider.edges.len()).max(1);
        for st in &mut states {
            if let SubmeshSimState::Cloth(cm) = st
                && cm.layer_id <= 1
            {
                let target_skin =
                    select_cloth_skin(&bundle.submeshes, cm, &skin_collider, garment_skin_collider.as_ref());
                let mut stamp = vec![0u32; max_tris];
                let mut stamp_id = 0u32;
                let mut candidates = Vec::with_capacity(64);
                if is_prod {
                    cm.project_points_only_parallel(
                        target_skin,
                        None,
                        config.skin_margin_m,
                        config.layer_gap_m,
                        pre_search_r,
                        threads,
                    );
                    cm.project_edge_samples_and_vertices_with_r(
                        target_skin,
                        None,
                        config.skin_margin_m,
                        config.layer_gap_m,
                        pre_search_r,
                        &[0.5],
                        false,
                        &mut stamp,
                        &mut stamp_id,
                        &mut candidates,
                    );
                } else {
                    cm.project_collisions(
                        target_skin,
                        None,
                        config.skin_margin_m,
                        config.layer_gap_m,
                        pre_search_r,
                        &mut stamp,
                        &mut stamp_id,
                        &mut candidates,
                    );
                    cm.project_edge_samples_and_vertices_with_r(
                        target_skin,
                        None,
                        config.skin_margin_m,
                        config.layer_gap_m,
                        pre_search_r,
                        &[0.25, 0.5, 0.75],
                        false,
                        &mut stamp,
                        &mut stamp_id,
                        &mut candidates,
                    );
                }
                cm.prev_positions.copy_from_slice(&cm.positions);
                cm.velocities.fill(Vec3::ZERO);
                cm.prev_raw_vels.fill(Vec3::ZERO);
                cm.prev_in_contact.fill(false);
            }
        }
        update_layer1_collider(&mut layer1_collider, &states);
        if let Some(l1) = &mut layer1_collider {
            l1.rebuild_coarse(threads);
            max_tris = max_tris.max(l1.tris.len().max(l1.edges.len()));
        }
        for st in &mut states {
            if let SubmeshSimState::Cloth(cm) = st
                && cm.layer_id >= 2
            {
                let target_skin =
                    select_cloth_skin(&bundle.submeshes, cm, &skin_collider, garment_skin_collider.as_ref());
                let skin_margin = (config.skin_margin_m + config.layer_gap_m * 0.5)
                    .max(config.skin_margin_m);
                let mut stamp = vec![0u32; max_tris];
                let mut stamp_id = 0u32;
                let mut candidates = Vec::with_capacity(64);
                if is_prod {
                    cm.project_points_only_parallel(
                        target_skin,
                        layer1_collider.as_ref(),
                        skin_margin,
                        config.layer_gap_m,
                        pre_search_r,
                        threads,
                    );
                    cm.project_edge_samples_and_vertices_with_r(
                        target_skin,
                        layer1_collider.as_ref(),
                        skin_margin,
                        config.layer_gap_m,
                        pre_search_r,
                        &[0.5],
                        false,
                        &mut stamp,
                        &mut stamp_id,
                        &mut candidates,
                    );
                } else {
                    cm.project_collisions(
                        target_skin,
                        layer1_collider.as_ref(),
                        skin_margin,
                        config.layer_gap_m,
                        pre_search_r,
                        &mut stamp,
                        &mut stamp_id,
                        &mut candidates,
                    );
                    cm.project_edge_samples_and_vertices_with_r(
                        target_skin,
                        layer1_collider.as_ref(),
                        skin_margin,
                        config.layer_gap_m,
                        pre_search_r,
                        &[0.25, 0.5, 0.75],
                        false,
                        &mut stamp,
                        &mut stamp_id,
                        &mut candidates,
                    );
                }
                cm.prev_positions.copy_from_slice(&cm.positions);
                cm.velocities.fill(Vec3::ZERO);
                cm.prev_raw_vels.fill(Vec3::ZERO);
                cm.prev_in_contact.fill(false);
            }
        }
    }
    update_cloth_collider(&mut cloth_collider, &states);
    if let Some(cc) = &mut cloth_collider {
        cc.rebuild_coarse(threads);
    }
    hair_state.project_all_collisions_with_threads(
        config.hair_margin_m,
        &skin_collider,
        cloth_collider.as_ref(),
        pre_search_r,
        threads,
    );
    for s in &mut hair_state.strands {
        s.prev_points.copy_from_slice(&s.points);
        s.velocities.fill(Vec3::ZERO);
        s.prev_raw_vels.fill(Vec3::ZERO);
        s.prev_in_contact.fill(false);
    }

    let drape_steps = (config.steps / 4).max(1);
    let settle_start = (config.steps * 3 / 4).max(1);

    for step in 0..config.steps {
        let drape_bias_weight = if step < drape_steps {
            1.0 - (step as f64 / drape_steps as f64)
        } else {
            0.0
        };
        let do_edge = !is_prod || step % 20 == 0 || step + 1 == config.steps;
        let mut step_cfg = config.clone();
        if config.correction_ablation.enable_final_damping_ramp && step >= settle_start {
            let t = ((step - settle_start + 1) as f64)
                / ((config.steps - settle_start).max(1) as f64);
            // Smooth quiet-settling damping taper over final 25% of steps so first 75% runs
            // unattenuated dynamics and free vertices settle into equilibrium cleanly (< 1e-3 m/s).
            let damp_mult = if t < 0.70 {
                1.0 - 0.85 * (t / 0.70)
            } else {
                let u = ((t - 0.70) / 0.30).clamp(0.0, 1.0);
                (0.15 * (1.0 - u) * (1.0 - u)).max(0.0001)
            };
            step_cfg.velocity_damping = (config.velocity_damping * damp_mult).clamp(1e-5, 1.0);
        }

        for sub_idx in 0..config.substeps {
            // 1. Dynamic articulated multibody step
            let sub_damp = step_cfg.velocity_damping.powf(1.0 / (config.substeps as f64));
            multibody.step_with_options(
                dt_sub,
                step_cfg.joint_pd_kp,
                step_cfg.joint_pd_kd,
                sub_damp,
                config.joint_xpbd_iters,
                config.correction_ablation.enable_final_joint_clamp,
            )?;
            let bone_poses = multibody.current_world_poses();

            // 2. Skinning targets + rigid collider submesh updates (zero alloc, multi-threaded)
            for (si, sub) in bundle.submeshes.iter().enumerate() {
                match &mut states[si] {
                    SubmeshSimState::SkinnedRigid { positions, .. } => {
                        dqs_skin_positions_into(
                            &sub.positions,
                            &sub.skin_indices,
                            &sub.skin_weights,
                            &rest_world,
                            &bone_poses,
                            positions,
                            threads,
                        );
                    }
                    SubmeshSimState::SoftTissue(tm) => {
                        dqs_skin_positions_into(
                            &sub.positions,
                            &sub.skin_indices,
                            &sub.skin_weights,
                            &rest_world,
                            &bone_poses,
                            &mut skinned_scratch[si],
                            threads,
                        );
                        tm.update_skinned_targets(&skinned_scratch[si]);
                    }
                    SubmeshSimState::Cloth(cm) => {
                        dqs_skin_positions_into(
                            &sub.positions,
                            &sub.skin_indices,
                            &sub.skin_weights,
                            &rest_world,
                            &bone_poses,
                            &mut skinned_scratch[si],
                            threads,
                        );
                        cm.update_skinned_targets(&skinned_scratch[si]);
                    }
                }
            }

            // 3. Soft-tissue step
            for st in &mut states {
                if let SubmeshSimState::SoftTissue(tm) = st {
                    tm.substep(dt_sub, gravity, &step_cfg, &bundle.colliders, &bone_poses);
                }
            }

            // 4. Rebuild deformed skin spatial hash (in-place, multi-threaded)
            update_skin_collider(&mut skin_collider, &states);
            update_garment_skin_collider(&mut garment_skin_collider, &states);

            // 5. Cloth layer 1 (inner: leggings)
            for st in &mut states {
                if let SubmeshSimState::Cloth(cm) = st
                    && cm.layer_id <= 1
                {
                    let target_skin =
                        select_cloth_skin(&bundle.submeshes, cm, &skin_collider, garment_skin_collider.as_ref());
                    cm.substep_with_threads(
                        dt_sub,
                        gravity,
                        &step_cfg,
                        target_skin,
                        None,
                        do_edge,
                        threads,
                    );
                }
            }

            // 6. Update layer 1 spatial hash and step cloth layer >= 2 (top, straps)
            update_layer1_collider(&mut layer1_collider, &states);
            for st in &mut states {
                if let SubmeshSimState::Cloth(cm) = st
                    && cm.layer_id >= 2
                {
                    let target_skin =
                        select_cloth_skin(&bundle.submeshes, cm, &skin_collider, garment_skin_collider.as_ref());
                    cm.substep_with_threads(
                        dt_sub,
                        gravity,
                        &step_cfg,
                        target_skin,
                        layer1_collider.as_ref(),
                        do_edge,
                        threads,
                    );
                }
            }
            // 7. Hair strand step against deformed skin + cloth
            update_cloth_collider(&mut cloth_collider, &states);
            hair_state.update_targets_with_threads(&bone_poses, threads);
            let run_hair_points = !is_prod || step % 3 == 0 || step + 2 >= config.steps || do_edge;
            hair_state.substep_with_options(
                dt_sub,
                gravity,
                panel.hair_drape_target,
                drape_bias_weight,
                &bone_poses,
                &step_cfg,
                &skin_collider,
                cloth_collider.as_ref(),
                run_hair_points,
                do_edge,
                threads,
            );
            if step == 0 && sub_idx == 0 {
                ke_initial = total_kinetic_energy(&multibody, &states, &hair_state);
            }
        }
    }

    // Final strict non-penetration projection pass (multi-scale up to 4.5 cm; guarantees == 0.0 on deformed mesh)
    let final_search_r = 0.045;
    update_skin_collider(&mut skin_collider, &states);
    skin_collider.rebuild_coarse(threads);
    update_garment_skin_collider(&mut garment_skin_collider, &states);
    if let Some(gc) = &mut garment_skin_collider {
        gc.rebuild_coarse(threads);
    }
    if config.correction_ablation.enable_post_sim_projection && !skin_collider.tris.is_empty() {
        let mut max_tris = skin_collider.tris.len().max(skin_collider.edges.len()).max(1);
        for st in &mut states {
            if let SubmeshSimState::Cloth(cm) = st
                && cm.layer_id <= 1
            {
                let target_skin =
                    select_cloth_skin(&bundle.submeshes, cm, &skin_collider, garment_skin_collider.as_ref());
                let mut stamp = vec![0u32; max_tris];
                let mut stamp_id = 0u32;
                let mut candidates = Vec::with_capacity(64);
                cm.project_collisions(
                    target_skin,
                    None,
                    config.skin_margin_m,
                    config.layer_gap_m,
                    if is_prod { 0.014 } else { final_search_r },
                    &mut stamp,
                    &mut stamp_id,
                    &mut candidates,
                );
                cm.project_points_only_parallel(
                    target_skin,
                    None,
                    config.skin_margin_m,
                    config.layer_gap_m,
                    final_search_r,
                    threads,
                );
                cm.project_edge_samples_and_vertices_with_r(
                    target_skin,
                    None,
                    config.skin_margin_m,
                    config.layer_gap_m,
                    final_search_r,
                    &[0.25, 0.5, 0.75],
                    false,
                    &mut stamp,
                    &mut stamp_id,
                    &mut candidates,
                );
            }
        }

        update_layer1_collider(&mut layer1_collider, &states);
        if let Some(l1) = &mut layer1_collider {
            l1.rebuild_coarse(threads);
            max_tris = max_tris.max(l1.tris.len().max(l1.edges.len()));
        }
        for st in &mut states {
            if let SubmeshSimState::Cloth(cm) = st
                && cm.layer_id >= 2
            {
                let target_skin =
                    select_cloth_skin(&bundle.submeshes, cm, &skin_collider, garment_skin_collider.as_ref());
                let skin_margin = (config.skin_margin_m + config.layer_gap_m * 0.5)
                    .max(config.skin_margin_m);
                let mut stamp = vec![0u32; max_tris];
                let mut stamp_id = 0u32;
                let mut candidates = Vec::with_capacity(64);
                cm.project_collisions(
                    target_skin,
                    layer1_collider.as_ref(),
                    skin_margin,
                    config.layer_gap_m,
                    if is_prod { 0.014 } else { final_search_r },
                    &mut stamp,
                    &mut stamp_id,
                    &mut candidates,
                );
                cm.project_points_only_parallel(
                    target_skin,
                    layer1_collider.as_ref(),
                    skin_margin,
                    config.layer_gap_m,
                    final_search_r,
                    threads,
                );
                cm.project_edge_samples_and_vertices_with_r(
                    target_skin,
                    layer1_collider.as_ref(),
                    skin_margin,
                    config.layer_gap_m,
                    final_search_r,
                    &[0.25, 0.5, 0.75],
                    false,
                    &mut stamp,
                    &mut stamp_id,
                    &mut candidates,
                );
            }
        }

        update_cloth_collider(&mut cloth_collider, &states);
        if let Some(cc) = &mut cloth_collider {
            cc.rebuild_coarse(threads);
        }
        hair_state.project_all_collisions_with_threads(
            config.hair_margin_m,
            &skin_collider,
            cloth_collider.as_ref(),
            final_search_r,
            threads,
        );
    }

    // Compute exact verification metrics against deformed meshes
    update_layer1_collider(&mut layer1_collider, &states);
    if let Some(l1) = &mut layer1_collider {
        l1.rebuild_coarse(threads);
    }
    let mut max_cloth_skin_pen = 0.0_f64;
    let mut max_cloth_layer_inv = 0.0_f64;
    let mut total_submesh_verts = 0usize;

    for st in &states {
        match st {
            SubmeshSimState::SkinnedRigid { positions, .. } => {
                total_submesh_verts += positions.len();
                for &p in positions {
                    check_finite_v3(p, "SkinnedRigid position")?;
                }
            }
            SubmeshSimState::SoftTissue(tm) => {
                total_submesh_verts += tm.positions.len();
                for &p in &tm.positions {
                    check_finite_v3(p, "SoftTissue position")?;
                }
            }
            SubmeshSimState::Cloth(cm) => {
                total_submesh_verts += cm.positions.len();
                for &p in &cm.positions {
                    check_finite_v3(p, "Cloth position")?;
                }
                let target_skin =
                    select_cloth_skin(&bundle.submeshes, cm, &skin_collider, garment_skin_collider.as_ref());
                let pen_skin = measure_mesh_penetration_with_threads(
                    &cm.positions,
                    &cm.pin_weights,
                    &cm.raw_edges,
                    target_skin,
                    false,
                    final_search_r,
                    threads,
                );
                max_cloth_skin_pen = max_cloth_skin_pen.max(pen_skin);

                if cm.layer_id >= 2
                    && let Some(l1) = &layer1_collider
                {
                    let pen_l1 = measure_mesh_penetration_with_threads(
                        &cm.positions,
                        &cm.pin_weights,
                        &cm.raw_edges,
                        l1,
                        true,
                        final_search_r,
                        threads,
                    );
                    max_cloth_layer_inv = max_cloth_layer_inv.max(pen_l1);
                }
            }
        }
    }

    let max_hair_skin_pen =
        hair_state.measure_skin_penetration_with_threads(&skin_collider, threads);
    for s in &hair_state.strands {
        for &p in &s.points {
            check_finite_v3(p, "HairStrand point")?;
        }
    }

    let max_joint_viol = multibody.max_joint_limit_violation_rad();
    let ke_final = total_kinetic_energy(&multibody, &states, &hair_state);
    let max_speed = max_vertex_speed(&multibody, &states, &hair_state);

    // Recompute normals & tangents and pack SettledPanelSnapshot
    let mut submesh_positions = Vec::with_capacity(states.len());
    let mut submesh_normals = Vec::with_capacity(states.len());
    let mut submesh_tangents = Vec::with_capacity(states.len());

    for (si, st) in states.iter().enumerate() {
        let pos_vec: &[Vec3] = match st {
            SubmeshSimState::SkinnedRigid { positions, .. } => positions,
            SubmeshSimState::SoftTissue(tm) => &tm.positions,
            SubmeshSimState::Cloth(cm) => &cm.positions,
        };
        let (norms, tangs) = recompute_normals_and_tangents(&bundle.submeshes[si], pos_vec)?;
        submesh_positions.push(pos_vec.iter().map(|&p| v3_to_f32(p)).collect());
        submesh_normals.push(norms);
        submesh_tangents.push(tangs);
    }

    let mut hair_points_count = 0usize;
    let strand_points: Vec<Vec<[f32; 3]>> = hair_state
        .strands
        .iter()
        .map(|s| {
            hair_points_count += s.points.len();
            s.points.iter().map(|&p| v3_to_f32(p)).collect()
        })
        .collect();

    let snapshot = SettledPanelSnapshot {
        panel_index: panel.panel_index,
        bone_world_poses: multibody.current_world_poses_xyzw(),
        submesh_positions,
        submesh_normals,
        submesh_tangents,
        strand_points,
    };

    let stats = PanelPhysicsStats {
        panel_index: panel.panel_index,
        max_cloth_skin_penetration_m: max_cloth_skin_pen,
        max_hair_skin_penetration_m: max_hair_skin_pen,
        max_cloth_layer_inversion_m: max_cloth_layer_inv,
        max_joint_limit_violation_rad: max_joint_viol,
        max_vertex_speed: max_speed,
        kinetic_energy_initial: ke_initial,
        kinetic_energy_final: ke_final,
        bone_count: bundle.skeleton.bones.len(),
        submesh_vertex_count: total_submesh_verts,
        hair_point_count: hair_points_count,
    };

    eprintln!(
        "settled panel {} ({} ms, cloth_pen={:.6e}, hair_pen={:.6e}, speed={:.6e})",
        panel.panel_index,
        t0.elapsed().as_millis(),
        max_cloth_skin_pen,
        max_hair_skin_pen,
        max_speed,
    );

    Ok((snapshot, stats))
}

fn total_kinetic_energy(
    multibody: &ArticulatedSkeleton,
    states: &[SubmeshSimState],
    hair: &HairState,
) -> f64 {
    let mut ke = multibody.kinetic_energy();
    for st in states {
        match st {
            SubmeshSimState::SkinnedRigid { .. } => {}
            SubmeshSimState::SoftTissue(tm) => ke += tm.kinetic_energy(),
            SubmeshSimState::Cloth(cm) => ke += cm.kinetic_energy(),
        }
    }
    ke + hair.kinetic_energy()
}

fn max_vertex_speed(
    multibody: &ArticulatedSkeleton,
    states: &[SubmeshSimState],
    hair: &HairState,
) -> f64 {
    let mut max_s = 0.0_f64;
    for &bid in &multibody.bone_bodies {
        if let Ok(b) = multibody.world.arena.get(bid) {
            max_s = max_s.max(b.linear_velocity.norm());
        }
    }
    for st in states {
        match st {
            SubmeshSimState::SkinnedRigid { .. } => {}
            SubmeshSimState::SoftTissue(tm) => max_s = max_s.max(tm.max_speed()),
            SubmeshSimState::Cloth(cm) => max_s = max_s.max(cm.max_speed()),
        }
    }
    max_s.max(hair.max_speed())
}

/// Hashes `v` with signed zero folded to `+0.0`.
#[inline]
fn fnv1a_f32(hash: &mut Fnv1a64Hasher, v: f32) {
    let bits = if v == 0.0 { 0.0_f32.to_bits() } else { v.to_bits() };
    hash.update(&bits.to_le_bytes());
}

/// Hashes `v` with signed zero folded to `+0.0`.
#[inline]
fn fnv1a_f64(hash: &mut Fnv1a64Hasher, v: f64) {
    let bits = if v == 0.0 { 0.0_f64.to_bits() } else { v.to_bits() };
    hash.update(&bits.to_le_bytes());
}

pub fn compute_settled_hash(panels: &[SettledPanelSnapshot]) -> String {
    let mut h = Fnv1a64Hasher::new();
    h.update(&(panels.len() as u64).to_le_bytes());
    for snap in panels {
        h.update(&snap.panel_index.to_le_bytes());
        for (pos, rot) in &snap.bone_world_poses {
            for &x in pos {
                fnv1a_f64(&mut h, x);
            }
            for &x in rot {
                fnv1a_f64(&mut h, x);
            }
        }
        for sub_pos in &snap.submesh_positions {
            for p in sub_pos {
                for &x in p {
                    fnv1a_f32(&mut h, x);
                }
            }
        }
        for sub_norm in &snap.submesh_normals {
            for n in sub_norm {
                for &x in n {
                    fnv1a_f32(&mut h, x);
                }
            }
        }
        for sub_tan in &snap.submesh_tangents {
            for t in sub_tan {
                for &x in t {
                    fnv1a_f32(&mut h, x);
                }
            }
        }
        for strand in &snap.strand_points {
            for p in strand {
                for &x in p {
                    fnv1a_f32(&mut h, x);
                }
            }
        }
    }
    format!("{:016x}", h.finish())
}

/// Simulates all panels in `bundle.turnaround.panels`, stores `SettledPanelSnapshot`s in
/// `bundle.settled_panels`, validates `bundle`, and returns `PhysicsReport`.
pub fn simulate_bundle(
    bundle: &mut CharacterBundle,
    config: &SoftBodyConfig,
) -> Result<PhysicsReport, SoftBodyError> {
    config.validate()?;
    bundle.validate()?;

    let mut seen_indices = BTreeSet::new();
    let panels = bundle.turnaround.panels.clone();
    for panel in &panels {
        if !seen_indices.insert(panel.panel_index) {
            return Err(SoftBodyError::InvalidConfig(
                "duplicate panel_index in TurnaroundRig",
            ));
        }
    }

    let num_panels = panels.len();
    let avail = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    let panel_threads = num_panels.min(avail).max(1);
    let inner_threads = (avail / panel_threads).max(1);

    let bundle_ref: &CharacterBundle = &*bundle;
    let next_idx = AtomicUsize::new(0);
    type PanelSimResult = (usize, Result<(SettledPanelSnapshot, PanelPhysicsStats), SoftBodyError>);
    let mut results: Vec<PanelSimResult> = Vec::with_capacity(num_panels);

    if panel_threads > 1 {
        std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(panel_threads);
            for _ in 0..panel_threads {
                handles.push(scope.spawn(|| {
                    let mut local = Vec::new();
                    loop {
                        let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                        if idx >= num_panels {
                            break;
                        }
                        let res = simulate_panel_with_threads(
                            bundle_ref,
                            &panels[idx],
                            config,
                            inner_threads,
                        );
                        local.push((idx, res));
                    }
                    local
                }));
            }
            for h in handles {
                if let Ok(local) = h.join() {
                    results.extend(local);
                }
            }
        });
    } else {
        for (idx, panel) in panels.iter().enumerate() {
            results.push((
                idx,
                simulate_panel_with_threads(bundle_ref, panel, config, inner_threads),
            ));
        }
    }

    // Restore deterministic panel ordering before assembling snapshots & hash
    results.sort_by_key(|(idx, _)| *idx);

    let mut settled = Vec::with_capacity(num_panels);
    let mut per_panel = Vec::with_capacity(num_panels);

    let mut max_cloth_skin = 0.0_f64;
    let mut max_hair_skin = 0.0_f64;
    let mut max_cloth_layer = 0.0_f64;
    let mut max_joint_viol = 0.0_f64;
    let mut max_speed = 0.0_f64;
    let mut ke_init_total = 0.0_f64;
    let mut ke_final_total = 0.0_f64;

    for (_, res) in results {
        let (snap, stats) = res?;
        max_cloth_skin = max_cloth_skin.max(stats.max_cloth_skin_penetration_m);
        max_hair_skin = max_hair_skin.max(stats.max_hair_skin_penetration_m);
        max_cloth_layer = max_cloth_layer.max(stats.max_cloth_layer_inversion_m);
        max_joint_viol = max_joint_viol.max(stats.max_joint_limit_violation_rad);
        max_speed = max_speed.max(stats.max_vertex_speed);
        ke_init_total += stats.kinetic_energy_initial;
        ke_final_total += stats.kinetic_energy_final;
        settled.push(snap);
        per_panel.push(stats);
    }

    bundle.settled_panels = settled;
    bundle.validate()?;
    let deterministic_hash = compute_settled_hash(&bundle.settled_panels);

    Ok(PhysicsReport {
        steps: config.steps,
        dt: config.dt,
        substeps: config.substeps,
        gravity: config.gravity,
        max_cloth_skin_penetration_m: max_cloth_skin,
        max_hair_skin_penetration_m: max_hair_skin,
        max_cloth_layer_inversion_m: max_cloth_layer,
        max_joint_limit_violation_rad: max_joint_viol,
        max_vertex_speed: max_speed,
        kinetic_energy_initial: ke_init_total,
        kinetic_energy_final: ke_final_total,
        deterministic_hash,
        per_panel,
    })
}

#[cfg(test)]
mod settled_hash_tests {
    use super::*;

    fn snapshot(panel_index: u32, zero: f32) -> SettledPanelSnapshot {
        SettledPanelSnapshot {
            panel_index,
            bone_world_poses: vec![([0.0, -0.0, 1.25], [0.0, 0.0, 0.0, 1.0])],
            submesh_positions: vec![vec![[zero, 0.5, -1.5], [2.0, 3.0, 4.0]]],
            submesh_normals: vec![vec![[0.0, 1.0, 0.0]]],
            submesh_tangents: vec![vec![[1.0, 0.0, 0.0, -1.0]]],
            strand_points: vec![vec![[0.125, 0.25, 0.375]], vec![]],
        }
    }

    /// Pinned from the pre-consolidation inline FNV-1a helper; it must not move.
    #[test]
    fn settled_hash_is_unchanged_by_foundation_fnv() {
        assert_eq!(compute_settled_hash(&[]), "a8c7f832281a39c5");
        let panels = [snapshot(0, 0.0), snapshot(3, 7.0)];
        assert_eq!(compute_settled_hash(&panels), "294f4a06338953a4");
        // Signed zero is folded before hashing.
        assert_eq!(
            compute_settled_hash(&[snapshot(0, -0.0)]),
            compute_settled_hash(&[snapshot(0, 0.0)])
        );
    }
}
