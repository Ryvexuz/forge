//! Time-sampled `UsdSkel` skinning evaluator (Linear Blend Skinning and Dual Quaternion Skinning)
//! operating on [`UsdRenderScene`].
//!
//! # Matrix and Space Conventions
//!
//! Matrices on [`UsdRenderScene`] (`skinning_transforms_f64`, `local_joint_transforms_f64`,
//! `bind_transforms_f64`, and `geom_bind_transform_f64`) use Broadsword's column-vector
//! row-major layout (`v_out = M * v_in`, translation in column 3: `m[0][3]`, `m[1][3]`, `m[2][3]`).
//!
//! Matching Pixar OpenUSD's `UsdSkelSkinPoints`:
//! - Each mesh point is first transformed from mesh local space into skeleton space by
//!   `geom_bind_transform_f64`.
//! - The skeleton-space point is then deformed by the mesh's remapped `skinning_transforms_f64`
//!   (`S(t) * B^-1`) using either Linear Blend Skinning (`classicLinear`) or hemisphere-aligned
//!   Dual Quaternion Skinning (`dualQuaternion`).
//! - [`evaluate_skinned_mesh`] outputs **skeleton-space** positions and normals for skinned meshes
//!   (and **mesh-local** rest positions and normals for unskinned meshes).
//! - [`evaluate_skinned_scene`] converts each skinned mesh's skeleton-space positions back into
//!   **mesh-local** space via `inverse(mesh_prim.world_transform_f64) *
//!   skeleton_prim.world_transform_f64 * p`, so composing with the [`Scene`] node hierarchy yields
//!   world-space deformed positions (`skeleton_prim.world_transform_f64 * p_skel`).

use crate::openusd_bridge::{OpenUsdError, UsdMesh, UsdSkeletonData, UsdSkinnedMeshBinding};
use crate::scene::Scene;
use crate::usd_backend::{
    UsdBackendError, UsdRenderScene, UsdSkelAnimationTrack, UsdSkelTimeSample,
};
use foundation::mat::{DMat3, DMat4};
use foundation::quat::DQuat;
use foundation::vec::DVec3;
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};

/// Skinning algorithm selection for `UsdSkel` evaluation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum UsdSkelMethod {
    /// Linear Blend Skinning (`classicLinear`).
    ClassicLinear,
    /// Dual Quaternion Skinning (`dualQuaternion`).
    DualQuaternion,
    /// Honor each binding's authored `skinning_method` (`"classicLinear"` or `"dualQuaternion"`).
    #[default]
    FromBinding,
}

/// Configuration options for `UsdSkel` skinning evaluation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UsdSkelEvalOptions {
    /// Skinning method override, or [`UsdSkelMethod::FromBinding`] to follow each binding.
    pub method: UsdSkelMethod,
    /// When `true`, normalize non-zero per-component weight sums to `1.0` before skinning.
    /// Defaults to `false`, matching Pixar `UsdSkelSkinPoints`.
    pub normalize_weights: bool,
}

impl Default for UsdSkelEvalOptions {
    fn default() -> Self {
        Self {
            method: UsdSkelMethod::FromBinding,
            normalize_weights: false,
        }
    }
}

/// Deformed geometry and diagnostics returned by [`evaluate_skinned_mesh`].
#[derive(Clone, Debug, PartialEq)]
pub struct SkinnedMeshResult {
    /// Evaluated vertex positions.
    ///
    /// - For skinned meshes (matching an entry in `scene.skinned_bindings`), positions are in
    ///   **skeleton space** (matching Pixar OpenUSD's `UsdSkelSkinPoints`; transform by
    ///   `skeleton_prim.world_transform_f64` to obtain world-space positions).
    /// - For unskinned meshes (no binding), positions are the mesh's **mesh-local** rest points
    ///   (`mesh.points`).
    pub positions: Vec<[f32; 3]>,
    /// Recomputed area-weighted unit vertex normals derived from `positions` and
    /// `triangle_indices`, in the same coordinate space as `positions` (skeleton space for
    /// skinned meshes; mesh-local space for unskinned meshes).
    pub normals: Vec<[f32; 3]>,
    /// Blend shapes declared on the mesh's `UsdSkelBindingAPI` that were not applied because
    /// `UsdRenderScene` does not carry extracted `UsdSkelBlendShape` vertex-offset deltas.
    pub unapplied_blend_shapes: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResolvedMethod {
    ClassicLinear,
    DualQuaternion,
}

/// Evaluate skeletal skinning for a single mesh prim in `scene` at `time_code`.
///
/// # Coordinate Spaces
///
/// - When `mesh_path` has a matching entry in `scene.skinned_bindings`, returned `positions` and
///   `normals` are in **skeleton space** (matching Pixar OpenUSD's `UsdSkelSkinPoints`).
/// - When `mesh_path` refers to an existing mesh in `scene.meshes` without a binding, its
///   **mesh-local** rest-pose positions and recomputed area-weighted normals are returned with an
///   empty `unapplied_blend_shapes` list.
/// - Use [`evaluate_skinned_scene`] when you need all meshes in **mesh-local** space ready for
///   composition with [`Scene::hierarchy`].
///
/// # Errors
///
/// Returns [`UsdBackendError`] if `time_code` is non-finite (`NaN` or infinite), `mesh_path` is
/// missing, the mesh's bound skeleton is missing, a binding's `skinning_method` is unrecognized,
/// `joint_order` names a joint missing from the skeleton, joint indices are out of range,
/// influence/weight counts are mismatched, or mesh topology / transforms are invalid.
pub fn evaluate_skinned_mesh(
    scene: &UsdRenderScene,
    mesh_path: &str,
    time_code: f64,
    options: &UsdSkelEvalOptions,
) -> Result<SkinnedMeshResult, UsdBackendError> {
    validate_time_code(time_code)?;

    let mesh = scene
        .meshes
        .iter()
        .find(|m| m.path == mesh_path)
        .ok_or_else(|| invalid_path(format!("mesh '{mesh_path}' not found in UsdRenderScene")))?;

    validate_mesh_geometry(mesh)?;

    let Some(binding) = scene
        .skinned_bindings
        .iter()
        .find(|b| b.mesh_path == mesh_path)
    else {
        let positions = mesh.points.clone();
        let normals =
            compute_area_weighted_normals(&positions, &mesh.triangle_indices, &mesh.orientation);
        return Ok(SkinnedMeshResult {
            positions,
            normals,
            unapplied_blend_shapes: Vec::new(),
        });
    };

    evaluate_bound_mesh(scene, mesh, binding, time_code, options)
}

/// Convert `scene` into a Broadsword [`Scene`] with all skinned meshes evaluated at `time_code`.
///
/// Unskinned meshes, triangle indices, and scene hierarchy are preserved identically to
/// [`UsdRenderScene::to_scene`], while each skinned mesh's skeleton-space deformed points are
/// converted into **mesh-local** space via
/// `inverse(mesh_prim.world_transform_f64) * skeleton_prim.world_transform_f64 * p`, so that
/// applying the [`Scene`] node's world transform yields the world-space skinned positions.
///
/// # Errors
///
/// Returns [`UsdBackendError`] under the same conditions as [`evaluate_skinned_mesh`] and
/// [`UsdRenderScene::to_scene`], and also fails closed if a skinned mesh's bound skeleton prim is
/// missing from `scene.prims`, if the mesh or skeleton `world_transform_f64` is non-finite, or if
/// the mesh's `world_transform_f64` is singular (non-invertible).
pub fn evaluate_skinned_scene(
    scene: &UsdRenderScene,
    time_code: f64,
    options: &UsdSkelEvalOptions,
) -> Result<Scene, UsdBackendError> {
    validate_time_code(time_code)?;

    let mut out = scene.to_scene()?;
    let mut prim_paths = BTreeMap::new();
    for (idx, prim) in scene.prims.iter().enumerate() {
        prim_paths.insert(prim.path.as_str(), idx);
    }

    let mut mesh_idx = 0usize;
    for usd_mesh in &scene.meshes {
        let Some(&mesh_prim_idx) = prim_paths.get(usd_mesh.path.as_str()) else {
            continue;
        };
        if let Some(binding) = scene
            .skinned_bindings
            .iter()
            .find(|b| b.mesh_path == usd_mesh.path)
        {
            validate_mesh_geometry(usd_mesh)?;
            let evaluated = evaluate_bound_mesh(scene, usd_mesh, binding, time_code, options)?;
            let skel_path = binding.skeleton_path.as_deref().ok_or_else(|| {
                schema_err(format!(
                    "skinned mesh '{}' has no bound skeleton_path",
                    usd_mesh.path
                ))
            })?;
            let skel_prim_idx = prim_paths.get(skel_path).copied().ok_or_else(|| {
                invalid_path(format!(
                    "bound skeleton prim '{skel_path}' for mesh '{}' not found in scene.prims",
                    usd_mesh.path
                ))
            })?;
            let skel_to_mesh_local = compute_skel_to_mesh_local(
                &scene.prims[mesh_prim_idx].world_transform_f64,
                &scene.prims[skel_prim_idx].world_transform_f64,
                &usd_mesh.path,
                skel_path,
            )?;
            out.meshes[mesh_idx].positions =
                transform_positions_f64(&skel_to_mesh_local, &evaluated.positions, &usd_mesh.path)?;
        }
        mesh_idx += 1;
    }

    Ok(out)
}

fn compute_skel_to_mesh_local(
    mesh_world_rows: &[[f64; 4]; 4],
    skel_world_rows: &[[f64; 4]; 4],
    mesh_path: &str,
    skel_path: &str,
) -> Result<[[f64; 4]; 4], UsdBackendError> {
    validate_mat4_finite(
        mesh_world_rows,
        &format!("mesh prim '{mesh_path}' world_transform_f64"),
    )?;
    validate_mat4_finite(
        skel_world_rows,
        &format!("skeleton prim '{skel_path}' world_transform_f64"),
    )?;
    let mesh_world = DMat4::from_rows(*mesh_world_rows);
    let inv_mesh_world = mesh_world.inverse().ok_or_else(|| {
        schema_err(format!(
            "mesh prim '{mesh_path}' world_transform_f64 is singular (non-invertible)"
        ))
    })?;
    let skel_world = DMat4::from_rows(*skel_world_rows);
    let skel_to_mesh_local = (inv_mesh_world * skel_world).to_rows();
    validate_mat4_finite(
        &skel_to_mesh_local,
        &format!("skeleton-to-mesh transform for '{mesh_path}'"),
    )?;
    Ok(skel_to_mesh_local)
}

fn transform_positions_f64(
    m: &[[f64; 4]; 4],
    positions: &[[f32; 3]],
    mesh_path: &str,
) -> Result<Vec<[f32; 3]>, UsdBackendError> {
    let mut out = Vec::with_capacity(positions.len());
    for (vi, &p) in positions.iter().enumerate() {
        let q = transform_point_f64(m, p);
        let q_f32 = [q.x as f32, q.y as f32, q.z as f32];
        if !q_f32[0].is_finite() || !q_f32[1].is_finite() || !q_f32[2].is_finite() {
            return Err(schema_err(format!(
                "mesh '{mesh_path}' vertex {vi} produced non-finite mesh-local position {q_f32:?}"
            )));
        }
        out.push(q_f32);
    }
    Ok(out)
}

fn evaluate_bound_mesh(
    scene: &UsdRenderScene,
    mesh: &UsdMesh,
    binding: &UsdSkinnedMeshBinding,
    time_code: f64,
    options: &UsdSkelEvalOptions,
) -> Result<SkinnedMeshResult, UsdBackendError> {
    validate_mat4_finite(&binding.geom_bind_transform_f64, "geom_bind_transform_f64")?;

    let method = resolve_method(options.method, &binding.skinning_method, &mesh.path)?;

    let skel_path = binding.skeleton_path.as_deref().ok_or_else(|| {
        schema_err(format!(
            "skinned mesh '{}' has no bound skeleton_path",
            mesh.path
        ))
    })?;

    let skeleton = scene
        .skeletons
        .iter()
        .find(|s| s.path == skel_path)
        .ok_or_else(|| {
            invalid_path(format!(
                "bound skeleton '{skel_path}' for mesh '{}' not found in UsdRenderScene",
                mesh.path
            ))
        })?;

    let (source_joint_order, raw_skinning) =
        resolve_skeleton_skinning_transforms(scene, skeleton, time_code)?;

    let effective_skinning = remap_skinning_transforms(
        skeleton,
        source_joint_order,
        &raw_skinning,
        binding.joint_order.as_deref(),
        &mesh.path,
    )?;

    for (idx, mat) in effective_skinning.iter().enumerate() {
        validate_mat4_finite(mat, &format!("skinning_transforms_f64[{idx}]"))?;
    }

    validate_binding_influences(mesh, binding, effective_skinning.len())?;

    let positions = match method {
        ResolvedMethod::ClassicLinear => skin_points_lbs(
            &mesh.points,
            binding,
            &effective_skinning,
            options.normalize_weights,
        ),
        ResolvedMethod::DualQuaternion => skin_points_dqs(
            &mesh.points,
            binding,
            &effective_skinning,
            options.normalize_weights,
        ),
    };

    let normals =
        compute_area_weighted_normals(&positions, &mesh.triangle_indices, &mesh.orientation);

    Ok(SkinnedMeshResult {
        positions,
        normals,
        unapplied_blend_shapes: binding.blend_shapes.clone(),
    })
}

fn validate_time_code(time_code: f64) -> Result<(), UsdBackendError> {
    if !time_code.is_finite() {
        return Err(schema_err(format!("non-finite time_code: {time_code}")));
    }
    Ok(())
}

fn validate_mesh_geometry(mesh: &UsdMesh) -> Result<(), UsdBackendError> {
    for (vi, p) in mesh.points.iter().enumerate() {
        if !p[0].is_finite() || !p[1].is_finite() || !p[2].is_finite() {
            return Err(schema_err(format!(
                "mesh '{}' vertex {vi} has non-finite position {p:?}",
                mesh.path
            )));
        }
    }
    if !mesh.triangle_indices.len().is_multiple_of(3) {
        return Err(topology_err(format!(
            "mesh '{}' triangle_indices length {} is not a multiple of 3",
            mesh.path,
            mesh.triangle_indices.len()
        )));
    }
    let num_points = mesh.points.len();
    for (ci, &idx) in mesh.triangle_indices.iter().enumerate() {
        if (idx as usize) >= num_points {
            return Err(topology_err(format!(
                "mesh '{}' triangle_indices[{ci}] = {idx} out of bounds for {num_points} points",
                mesh.path
            )));
        }
    }
    Ok(())
}

fn resolve_method(
    option: UsdSkelMethod,
    binding_method: &str,
    mesh_path: &str,
) -> Result<ResolvedMethod, UsdBackendError> {
    match option {
        UsdSkelMethod::ClassicLinear => Ok(ResolvedMethod::ClassicLinear),
        UsdSkelMethod::DualQuaternion => Ok(ResolvedMethod::DualQuaternion),
        UsdSkelMethod::FromBinding => match binding_method {
            "" | "classicLinear" => Ok(ResolvedMethod::ClassicLinear),
            "dualQuaternion" => Ok(ResolvedMethod::DualQuaternion),
            other => Err(schema_err(format!(
                "unsupported skinning_method '{other}' on mesh '{mesh_path}'"
            ))),
        },
    }
}

type Mat4F64 = [[f64; 4]; 4];
type ResolvedSkinningTransforms<'a> = (&'a [String], Vec<Mat4F64>);

fn resolve_skeleton_skinning_transforms<'a>(
    scene: &'a UsdRenderScene,
    skeleton: &'a UsdSkeletonData,
    time_code: f64,
) -> Result<ResolvedSkinningTransforms<'a>, UsdBackendError> {
    if let Some(track) = scene
        .skel_tracks
        .iter()
        .find(|t| t.skeleton_path == skeleton.path)
        && !track.time_samples.is_empty()
    {
        let transforms = sample_track_skinning_transforms(skeleton, track, time_code)?;
        let order = if !track.joint_order.is_empty() {
            track.joint_order.as_slice()
        } else {
            skeleton.joints.as_slice()
        };
        return Ok((order, transforms));
    }

    let n = skeleton.joints.len();
    if n > 0
        && skeleton.rest_local_transforms_f64.len() == n
        && skeleton.bind_transforms_f64.len() == n
        && skeleton.parent_indices.len() == n
        && let Some(skin) = compute_skinning_from_local(
            &skeleton.rest_local_transforms_f64,
            &skeleton.parent_indices,
            &skeleton.bind_transforms_f64,
        )
    {
        return Ok((skeleton.joints.as_slice(), skin));
    }

    Ok((skeleton.joints.as_slice(), vec![IDENTITY_MAT4_F64; n]))
}

fn sample_track_skinning_transforms(
    skeleton: &UsdSkeletonData,
    track: &UsdSkelAnimationTrack,
    time_code: f64,
) -> Result<Vec<[[f64; 4]; 4]>, UsdBackendError> {
    let samples = &track.time_samples;
    for (idx, s) in samples.iter().enumerate() {
        if !s.time_code.is_finite() {
            return Err(schema_err(format!(
                "skeleton '{}' time_samples[{idx}] has non-finite time_code {}",
                track.skeleton_path, s.time_code
            )));
        }
    }

    // Sort indices by `f64::total_cmp` rather than assuming pre-sorted order
    // (PureRustUsdBackend stores sample times in a BTreeSet<u64> via `f64::to_bits()`,
    // which places negative time codes after positive ones in reversed order).
    let mut order: Vec<usize> = (0..samples.len()).collect();
    order.sort_by(|&a, &b| {
        canonical_time(samples[a].time_code).total_cmp(&canonical_time(samples[b].time_code))
    });

    let tc = canonical_time(time_code);
    let first = &samples[order[0]];
    if tc.total_cmp(&canonical_time(first.time_code)) != Ordering::Greater {
        return extract_sample_skinning(skeleton, first);
    }

    let last = &samples[*order.last().expect("non-empty time_samples")];
    if tc.total_cmp(&canonical_time(last.time_code)) != Ordering::Less {
        return extract_sample_skinning(skeleton, last);
    }

    let pos = order.partition_point(|&idx| {
        canonical_time(samples[idx].time_code).total_cmp(&tc) == Ordering::Less
    });

    let upper = &samples[order[pos]];
    if canonical_time(upper.time_code).total_cmp(&tc) == Ordering::Equal {
        return extract_sample_skinning(skeleton, upper);
    }

    let lower = &samples[order[pos - 1]];
    let t0 = canonical_time(lower.time_code);
    let t1 = canonical_time(upper.time_code);
    let span = t1 - t0;
    if !span.is_finite() || span <= 0.0 {
        return extract_sample_skinning(skeleton, lower);
    }
    let alpha = ((tc - t0) / span).clamp(0.0, 1.0);

    interpolate_samples(skeleton, lower, upper, alpha)
}

fn extract_sample_skinning(
    skeleton: &UsdSkeletonData,
    sample: &UsdSkelTimeSample,
) -> Result<Vec<[[f64; 4]; 4]>, UsdBackendError> {
    if !sample.skinning_transforms_f64.is_empty() {
        return Ok(sample.skinning_transforms_f64.clone());
    }
    let n = skeleton.joints.len();
    if n > 0
        && sample.local_joint_transforms_f64.len() == n
        && skeleton.parent_indices.len() == n
        && skeleton.bind_transforms_f64.len() == n
        && let Some(skin) = compute_skinning_from_local(
            &sample.local_joint_transforms_f64,
            &skeleton.parent_indices,
            &skeleton.bind_transforms_f64,
        )
    {
        return Ok(skin);
    }
    if n > 0
        && sample.skel_joint_transforms_f64.len() == n
        && skeleton.bind_transforms_f64.len() == n
        && let Some(skin) = compute_skinning_from_skel(
            &sample.skel_joint_transforms_f64,
            &skeleton.bind_transforms_f64,
        )
    {
        return Ok(skin);
    }
    Err(schema_err(format!(
        "skeleton '{}' time sample at {} has empty skinning_transforms_f64",
        skeleton.path, sample.time_code
    )))
}

fn interpolate_samples(
    skeleton: &UsdSkeletonData,
    lower: &UsdSkelTimeSample,
    upper: &UsdSkelTimeSample,
    alpha: f64,
) -> Result<Vec<[[f64; 4]; 4]>, UsdBackendError> {
    // Preferred path (USD-exact): when both bracketing samples have local joint transforms
    // matching the skeleton hierarchy and consistent with their skinning transforms,
    // interpolate local TRS transforms, concatenate down the skeleton hierarchy, and
    // post-multiply by inverse bind transforms. This preserves exact arc motion around
    // joint pivots (zero pivot drift) and matches Pixar OpenUSD's ComputeSkinningTransforms(t).
    if let Some(skin) = try_interpolate_via_local(skeleton, lower, upper, alpha) {
        return Ok(skin);
    }

    // Fallback path for synthetic scenes that only populate `skinning_transforms_f64`:
    // interpolate the skinning matrices directly via polar/TRS decomposition.
    let m0 = extract_sample_skinning(skeleton, lower)?;
    let m1 = extract_sample_skinning(skeleton, upper)?;
    if m0.len() != m1.len() {
        return Err(schema_err(format!(
            "skeleton '{}' skinning_transforms_f64 length mismatch across samples ({} vs {})",
            skeleton.path,
            m0.len(),
            m1.len()
        )));
    }

    Ok(m0
        .iter()
        .zip(&m1)
        .map(|(a, b)| interpolate_mat4_trs(a, b, alpha))
        .collect())
}

fn try_interpolate_via_local(
    skeleton: &UsdSkeletonData,
    lower: &UsdSkelTimeSample,
    upper: &UsdSkelTimeSample,
    alpha: f64,
) -> Option<Vec<[[f64; 4]; 4]>> {
    let n = lower.local_joint_transforms_f64.len();
    if n == 0
        || upper.local_joint_transforms_f64.len() != n
        || skeleton.parent_indices.len() != n
        || skeleton.bind_transforms_f64.len() != n
    {
        return None;
    }

    let inv_bind = invert_all_mat4(&skeleton.bind_transforms_f64)?;

    // Verify consistency with endpoint `skinning_transforms_f64` when present so synthetic
    // scenes that only edited `skinning_transforms_f64` are never overridden.
    if !lower.skinning_transforms_f64.is_empty() {
        let check0 = compute_skinning_with_inv_bind(
            &lower.local_joint_transforms_f64,
            &skeleton.parent_indices,
            &inv_bind,
        )?;
        if !mat4_slices_close(&check0, &lower.skinning_transforms_f64, 1e-4, 1e-5) {
            return None;
        }
    }
    if !upper.skinning_transforms_f64.is_empty() {
        let check1 = compute_skinning_with_inv_bind(
            &upper.local_joint_transforms_f64,
            &skeleton.parent_indices,
            &inv_bind,
        )?;
        if !mat4_slices_close(&check1, &upper.skinning_transforms_f64, 1e-4, 1e-5) {
            return None;
        }
    }

    let local_interp: Vec<[[f64; 4]; 4]> = lower
        .local_joint_transforms_f64
        .iter()
        .zip(&upper.local_joint_transforms_f64)
        .map(|(a, b)| interpolate_mat4_trs(a, b, alpha))
        .collect();

    compute_skinning_with_inv_bind(&local_interp, &skeleton.parent_indices, &inv_bind)
}

fn compute_skinning_from_local(
    local: &[[[f64; 4]; 4]],
    parent_indices: &[i32],
    bind_transforms: &[[[f64; 4]; 4]],
) -> Option<Vec<[[f64; 4]; 4]>> {
    let inv_bind = invert_all_mat4(bind_transforms)?;
    compute_skinning_with_inv_bind(local, parent_indices, &inv_bind)
}

fn compute_skinning_with_inv_bind(
    local: &[[[f64; 4]; 4]],
    parent_indices: &[i32],
    inv_bind: &[DMat4],
) -> Option<Vec<[[f64; 4]; 4]>> {
    let n = local.len();
    if parent_indices.len() != n || inv_bind.len() != n {
        return None;
    }
    let mut skel = Vec::with_capacity(n);
    for i in 0..n {
        let l = DMat4::from_rows(local[i]);
        let parent = parent_indices[i];
        let s = if parent < 0 {
            l
        } else {
            let p = usize::try_from(parent).ok()?;
            if p >= i {
                return None;
            }
            skel[p] * l
        };
        skel.push(s);
    }
    let skin = skel
        .into_iter()
        .zip(inv_bind)
        .map(|(s, &ib)| (s * ib).to_rows())
        .collect();
    Some(skin)
}

fn compute_skinning_from_skel(
    skel: &[[[f64; 4]; 4]],
    bind_transforms: &[[[f64; 4]; 4]],
) -> Option<Vec<[[f64; 4]; 4]>> {
    let inv_bind = invert_all_mat4(bind_transforms)?;
    if skel.len() != inv_bind.len() {
        return None;
    }
    Some(
        skel.iter()
            .zip(&inv_bind)
            .map(|(&s, &ib)| (DMat4::from_rows(s) * ib).to_rows())
            .collect(),
    )
}

fn invert_all_mat4(mats: &[[[f64; 4]; 4]]) -> Option<Vec<DMat4>> {
    mats.iter()
        .map(|&m| DMat4::from_rows(m).inverse())
        .collect()
}

fn mat4_slices_close(
    a: &[[[f64; 4]; 4]],
    b: &[[[f64; 4]; 4]],
    rel_tol: f64,
    abs_floor: f64,
) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).all(|(ma, mb)| {
        let mut linear_scale = 0.0_f64;
        let mut full_scale = 0.0_f64;
        for r in 0..4 {
            for c in 0..4 {
                let va = ma[r][c];
                let vb = mb[r][c];
                if !va.is_finite() || !vb.is_finite() {
                    return false;
                }
                let mag = va.abs().max(vb.abs());
                full_scale = full_scale.max(mag);
                if r < 3 && c < 3 {
                    linear_scale = linear_scale.max(mag);
                }
            }
        }
        let linear_tol = abs_floor.max(rel_tol * linear_scale);
        let full_tol = abs_floor.max(rel_tol * full_scale);
        (0..4).all(|r| {
            (0..4).all(|c| {
                let tol = if r < 3 && c < 3 { linear_tol } else { full_tol };
                (ma[r][c] - mb[r][c]).abs() <= tol
            })
        })
    })
}

fn remap_skinning_transforms(
    skeleton: &UsdSkeletonData,
    source_joint_order: &[String],
    raw_skinning: &[[[f64; 4]; 4]],
    binding_joint_order: Option<&[String]>,
    mesh_path: &str,
) -> Result<Vec<[[f64; 4]; 4]>, UsdBackendError> {
    let target_order = match binding_joint_order {
        Some(order) if !order.is_empty() => order,
        _ => {
            if source_joint_order == skeleton.joints.as_slice() {
                if raw_skinning.len() != skeleton.joints.len() {
                    return Err(schema_err(format!(
                        "skeleton '{}' skinning transforms length {} does not match skeleton joints length {} for mesh '{mesh_path}'",
                        skeleton.path,
                        raw_skinning.len(),
                        skeleton.joints.len(),
                    )));
                }
                return Ok(raw_skinning.to_vec());
            }
            if skeleton.joints.is_empty() {
                return Err(schema_err(format!(
                    "skeleton '{}' has empty joints list while skinning transforms length is {} for mesh '{mesh_path}'",
                    skeleton.path,
                    raw_skinning.len(),
                )));
            }
            skeleton.joints.as_slice()
        }
    };

    let mut source_map: HashMap<&str, usize> = HashMap::with_capacity(source_joint_order.len());
    for (idx, name) in source_joint_order.iter().enumerate() {
        source_map.entry(name.as_str()).or_insert(idx);
    }

    let mut remapped = Vec::with_capacity(target_order.len());
    for name in target_order {
        let Some(&src_idx) = source_map.get(name.as_str()) else {
            return Err(schema_err(format!(
                "binding joint_order entry '{name}' on mesh '{mesh_path}' not found in skeleton '{}'",
                skeleton.path
            )));
        };
        let Some(&mat) = raw_skinning.get(src_idx) else {
            return Err(schema_err(format!(
                "skeleton '{}' skinning transforms length {} is smaller than joint index {src_idx} ('{name}')",
                skeleton.path,
                raw_skinning.len()
            )));
        };
        remapped.push(mat);
    }

    Ok(remapped)
}

fn validate_binding_influences(
    mesh: &UsdMesh,
    binding: &UsdSkinnedMeshBinding,
    joint_count: usize,
) -> Result<(), UsdBackendError> {
    let k = binding.influences_per_component;
    if k == 0 {
        return Err(schema_err(format!(
            "mesh '{}' binding has influences_per_component == 0",
            mesh.path
        )));
    }
    if binding.joint_indices.len() != binding.joint_weights.len() {
        return Err(schema_err(format!(
            "mesh '{}' binding has mismatched joint_indices ({}) and joint_weights ({}) lengths",
            mesh.path,
            binding.joint_indices.len(),
            binding.joint_weights.len()
        )));
    }
    let expected = if binding.is_rigidly_deformed {
        k
    } else {
        mesh.points.len().checked_mul(k).ok_or_else(|| {
            schema_err(format!(
                "mesh '{}' influence count overflow ({} * {k})",
                mesh.path,
                mesh.points.len()
            ))
        })?
    };
    if binding.joint_indices.len() != expected {
        return Err(schema_err(format!(
            "mesh '{}' binding expected {expected} joint influences (rigid={}, points={}, k={k}), found {}",
            mesh.path,
            binding.is_rigidly_deformed,
            mesh.points.len(),
            binding.joint_indices.len()
        )));
    }

    for (i, &joint_idx) in binding.joint_indices.iter().enumerate() {
        if joint_idx < 0 || (joint_idx as usize) >= joint_count {
            return Err(schema_err(format!(
                "mesh '{}' binding joint_indices[{i}] = {joint_idx} out of range for {joint_count} joints",
                mesh.path
            )));
        }
    }
    for (i, &w) in binding.joint_weights.iter().enumerate() {
        if !w.is_finite() {
            return Err(schema_err(format!(
                "mesh '{}' binding joint_weights[{i}] is non-finite ({w})",
                mesh.path
            )));
        }
    }
    Ok(())
}

fn skin_points_lbs(
    points: &[[f32; 3]],
    binding: &UsdSkinnedMeshBinding,
    skinning_xforms: &[[[f64; 4]; 4]],
    normalize_weights: bool,
) -> Vec<[f32; 3]> {
    let k = binding.influences_per_component;
    let geom_bind = &binding.geom_bind_transform_f64;

    if binding.is_rigidly_deformed {
        let indices = &binding.joint_indices[..k];
        let weights = &binding.joint_weights[..k];
        let inv_sum = weight_scale(weights, normalize_weights);
        let mut blended = [[0.0_f64; 4]; 4];
        for (&j_idx, &w_raw) in indices.iter().zip(weights) {
            let w = f64::from(w_raw) * inv_sum;
            if w == 0.0 {
                continue;
            }
            let m = &skinning_xforms[j_idx as usize];
            for r in 0..3 {
                for c in 0..4 {
                    blended[r][c] += m[r][c] * w;
                }
            }
        }
        blended[3][3] = 1.0;

        return points
            .iter()
            .map(|&p| {
                let p_bind = transform_point_f64(geom_bind, p);
                let out = transform_affine_f64(&blended, p_bind);
                [out.x as f32, out.y as f32, out.z as f32]
            })
            .collect();
    }

    let mut out = Vec::with_capacity(points.len());
    for (vi, &p) in points.iter().enumerate() {
        let base = vi * k;
        let indices = &binding.joint_indices[base..base + k];
        let weights = &binding.joint_weights[base..base + k];
        let inv_sum = weight_scale(weights, normalize_weights);
        let p_bind = transform_point_f64(geom_bind, p);

        let mut accum = DVec3::ZERO;
        for (&j_idx, &w_raw) in indices.iter().zip(weights) {
            let w = f64::from(w_raw) * inv_sum;
            if w == 0.0 {
                continue;
            }
            let transformed = transform_affine_f64(&skinning_xforms[j_idx as usize], p_bind);
            accum += transformed * w;
        }
        out.push([accum.x as f32, accum.y as f32, accum.z as f32]);
    }
    out
}

#[derive(Clone, Copy, Debug)]
struct DualQuat {
    real: DQuat,
    dual: DQuat,
}

impl DualQuat {
    const ZERO: Self = Self {
        real: DQuat::new(0.0, 0.0, 0.0, 0.0),
        dual: DQuat::new(0.0, 0.0, 0.0, 0.0),
    };

    const IDENTITY: Self = Self {
        real: DQuat::IDENTITY,
        dual: DQuat::new(0.0, 0.0, 0.0, 0.0),
    };

    fn from_rotation_translation(rot: DQuat, t: DVec3) -> Self {
        let q = canonicalize_quat(rot);
        // q_d = 0.5 * (0, tx, ty, tz) * q
        let dual = DQuat::new(
            0.5 * (-t.x * q.x - t.y * q.y - t.z * q.z),
            0.5 * (t.x * q.w + t.y * q.z - t.z * q.y),
            0.5 * (-t.x * q.z + t.y * q.w + t.z * q.x),
            0.5 * (t.x * q.y - t.y * q.x + t.z * q.w),
        );
        Self { real: q, dual }
    }

    fn add_scaled(&mut self, other: Self, s: f64) {
        self.real.w += other.real.w * s;
        self.real.x += other.real.x * s;
        self.real.y += other.real.y * s;
        self.real.z += other.real.z * s;
        self.dual.w += other.dual.w * s;
        self.dual.x += other.dual.x * s;
        self.dual.y += other.dual.y * s;
        self.dual.z += other.dual.z * s;
    }

    fn normalize_or_identity(self) -> Self {
        let norm_sq = self.real.norm_sq();
        if !norm_sq.is_finite() || norm_sq <= 1e-24 {
            return Self::IDENTITY;
        }
        let inv_norm = 1.0 / norm_sq.sqrt();
        let real = DQuat::new(
            self.real.w * inv_norm,
            self.real.x * inv_norm,
            self.real.y * inv_norm,
            self.real.z * inv_norm,
        );
        let dual_raw = DQuat::new(
            self.dual.w * inv_norm,
            self.dual.x * inv_norm,
            self.dual.y * inv_norm,
            self.dual.z * inv_norm,
        );
        let proj = real.dot(dual_raw);
        let dual = DQuat::new(
            dual_raw.w - proj * real.w,
            dual_raw.x - proj * real.x,
            dual_raw.y - proj * real.y,
            dual_raw.z - proj * real.z,
        );
        Self { real, dual }
    }

    fn translation(self) -> DVec3 {
        // t = 2 * dual * conjugate(real)
        let r = self.real;
        let d = self.dual;
        DVec3::new(
            2.0 * (d.x * r.w - d.w * r.x + d.z * r.y - d.y * r.z),
            2.0 * (d.y * r.w - d.z * r.x - d.w * r.y + d.x * r.z),
            2.0 * (d.z * r.w + d.y * r.x - d.x * r.y - d.w * r.z),
        )
    }

    fn transform_point(self, p: DVec3) -> DVec3 {
        self.real.rotate_vec(p) + self.translation()
    }
}

struct DqsJoints {
    dqs: Vec<DualQuat>,
    scales: Option<Vec<DMat3>>,
}

impl DqsJoints {
    fn from_skinning_xforms(xforms: &[[[f64; 4]; 4]]) -> Self {
        let mut dqs = Vec::with_capacity(xforms.len());
        let mut scales = Vec::with_capacity(xforms.len());
        let mut has_scale = false;

        for m in xforms {
            let t = DVec3::new(m[0][3], m[1][3], m[2][3]);
            let upper = upper_mat3(m);
            if let Some((r, s)) = polar_decompose_mat3(upper) {
                let q = canonicalize_quat(DQuat::from_mat3(r));
                dqs.push(DualQuat::from_rotation_translation(q, t));
                if !mat3_is_close(s, DMat3::IDENTITY, 1e-6) {
                    has_scale = true;
                }
                scales.push(s);
            } else {
                // Singular transform contributes a zero dual quaternion and identity scale,
                // matching Pixar OpenUSD's `_ConvertToDualQuaternions`.
                dqs.push(DualQuat::ZERO);
                scales.push(DMat3::IDENTITY);
            }
        }

        Self {
            dqs,
            scales: has_scale.then_some(scales),
        }
    }

    fn blend_dual_quat(&self, indices: &[i32], weights: &[f32], inv_sum: f64) -> DualQuat {
        // Pivot joint is the first influence with the maximum weight (matching OpenUSD).
        let mut pivot_idx = indices[0] as usize;
        let mut max_w = weights[0];
        for (&idx, &w) in indices.iter().zip(weights).skip(1) {
            if w > max_w {
                max_w = w;
                pivot_idx = idx as usize;
            }
        }
        let pivot_rot = self.dqs[pivot_idx].real;

        let mut accum = DualQuat::ZERO;
        for (&idx, &w_raw) in indices.iter().zip(weights) {
            let w = f64::from(w_raw) * inv_sum;
            if w == 0.0 {
                continue;
            }
            let dq = self.dqs[idx as usize];
            // Only flip when strictly in the opposite hemisphere; at the 180-deg boundary
            // (|dot| <= 1e-12), canonicalized quaternions keep both backends deterministic.
            let sign = if dq.real.dot(pivot_rot) < -1e-12 {
                -1.0
            } else {
                1.0
            };
            accum.add_scaled(dq, w * sign);
        }

        accum.normalize_or_identity()
    }

    fn apply_scale(&self, p: DVec3, indices: &[i32], weights: &[f32], inv_sum: f64) -> DVec3 {
        let Some(scales) = &self.scales else {
            return p;
        };
        let mut accum = DVec3::ZERO;
        for (&idx, &w_raw) in indices.iter().zip(weights) {
            let w = f64::from(w_raw) * inv_sum;
            if w == 0.0 {
                continue;
            }
            accum += (scales[idx as usize] * p) * w;
        }
        accum
    }
}

fn skin_points_dqs(
    points: &[[f32; 3]],
    binding: &UsdSkinnedMeshBinding,
    skinning_xforms: &[[[f64; 4]; 4]],
    normalize_weights: bool,
) -> Vec<[f32; 3]> {
    let k = binding.influences_per_component;
    let geom_bind = &binding.geom_bind_transform_f64;
    let joints = DqsJoints::from_skinning_xforms(skinning_xforms);

    if binding.is_rigidly_deformed {
        let indices = &binding.joint_indices[..k];
        let weights = &binding.joint_weights[..k];
        let inv_sum = weight_scale(weights, normalize_weights);
        let blended_dq = joints.blend_dual_quat(indices, weights, inv_sum);
        let blended_scale = joints.scales.as_ref().map(|scales| {
            let mut acc = DMat3::ZERO;
            for (&idx, &w_raw) in indices.iter().zip(weights) {
                let w = f64::from(w_raw) * inv_sum;
                if w != 0.0 {
                    acc = mat3_add_scaled(acc, 1.0, scales[idx as usize], w);
                }
            }
            acc
        });

        return points
            .iter()
            .map(|&p| {
                let p_bind = transform_point_f64(geom_bind, p);
                let p_scaled = match blended_scale {
                    Some(s) => s * p_bind,
                    None => p_bind,
                };
                let out = blended_dq.transform_point(p_scaled);
                [out.x as f32, out.y as f32, out.z as f32]
            })
            .collect();
    }

    let mut out = Vec::with_capacity(points.len());
    for (vi, &p) in points.iter().enumerate() {
        let base = vi * k;
        let indices = &binding.joint_indices[base..base + k];
        let weights = &binding.joint_weights[base..base + k];
        let inv_sum = weight_scale(weights, normalize_weights);
        let p_bind = transform_point_f64(geom_bind, p);
        let p_scaled = joints.apply_scale(p_bind, indices, weights, inv_sum);
        let dq = joints.blend_dual_quat(indices, weights, inv_sum);
        let res = dq.transform_point(p_scaled);
        out.push([res.x as f32, res.y as f32, res.z as f32]);
    }
    out
}

fn weight_scale(weights: &[f32], normalize: bool) -> f64 {
    if !normalize {
        return 1.0;
    }
    let sum: f64 = weights.iter().map(|&w| f64::from(w)).sum();
    if sum.abs() > 1e-12 { 1.0 / sum } else { 1.0 }
}

fn compute_area_weighted_normals(
    positions: &[[f32; 3]],
    triangle_indices: &[u32],
    orientation: &str,
) -> Vec<[f32; 3]> {
    let mut accum = vec![DVec3::ZERO; positions.len()];
    let flip = orientation == "leftHanded";

    for tri in triangle_indices.as_chunks::<3>().0 {
        let i0 = tri[0] as usize;
        let i1 = tri[1] as usize;
        let i2 = tri[2] as usize;
        let p0 = DVec3::new(
            f64::from(positions[i0][0]),
            f64::from(positions[i0][1]),
            f64::from(positions[i0][2]),
        );
        let p1 = DVec3::new(
            f64::from(positions[i1][0]),
            f64::from(positions[i1][1]),
            f64::from(positions[i1][2]),
        );
        let p2 = DVec3::new(
            f64::from(positions[i2][0]),
            f64::from(positions[i2][1]),
            f64::from(positions[i2][2]),
        );
        let e1 = p1 - p0;
        let e2 = p2 - p0;
        // Magnitude of e1 x e2 equals 2 * triangle_area, naturally area-weighting each face.
        let face_n = if flip { e2.cross(e1) } else { e1.cross(e2) };
        accum[i0] += face_n;
        accum[i1] += face_n;
        accum[i2] += face_n;
    }

    accum
        .into_iter()
        .map(|n| {
            let len_sq = n.length_sq();
            if len_sq.is_finite() && len_sq > 1e-24 {
                let inv = 1.0 / len_sq.sqrt();
                [(n.x * inv) as f32, (n.y * inv) as f32, (n.z * inv) as f32]
            } else {
                [0.0, 1.0, 0.0]
            }
        })
        .collect()
}

fn interpolate_mat4_trs(a: &[[f64; 4]; 4], b: &[[f64; 4]; 4], alpha: f64) -> [[f64; 4]; 4] {
    if !is_affine_mat4(a) || !is_affine_mat4(b) {
        return lerp_mat4(a, b, alpha);
    }

    let upper_a = upper_mat3(a);
    let upper_b = upper_mat3(b);
    let det_a = upper_a.determinant();
    let det_b = upper_b.determinant();
    if !det_a.is_finite()
        || !det_b.is_finite()
        || det_a.abs() <= 1e-12
        || det_b.abs() <= 1e-12
        || det_a * det_b < 0.0
    {
        return lerp_mat4(a, b, alpha);
    }

    let (Some((rot_a, scale_a)), Some((rot_b, scale_b))) =
        (polar_decompose_mat3(upper_a), polar_decompose_mat3(upper_b))
    else {
        return lerp_mat4(a, b, alpha);
    };

    let q_a = DQuat::from_mat3(rot_a);
    let q_b = DQuat::from_mat3(rot_b);
    let q_interp = slerp_deterministic(q_a, q_b, alpha);
    let r_interp = q_interp.to_mat3();
    let s_interp = mat3_add_scaled(scale_a, 1.0 - alpha, scale_b, alpha);
    let linear = r_interp * s_interp;

    let t_a = DVec3::new(a[0][3], a[1][3], a[2][3]);
    let t_b = DVec3::new(b[0][3], b[1][3], b[2][3]);
    let t_interp = t_a * (1.0 - alpha) + t_b * alpha;

    DMat4::from_mat3_translation(linear, t_interp).to_rows()
}

fn is_affine_mat4(m: &[[f64; 4]; 4]) -> bool {
    m[3][0].abs() <= 1e-6
        && m[3][1].abs() <= 1e-6
        && m[3][2].abs() <= 1e-6
        && (m[3][3] - 1.0).abs() <= 1e-6
}

fn lerp_mat4(a: &[[f64; 4]; 4], b: &[[f64; 4]; 4], alpha: f64) -> [[f64; 4]; 4] {
    let mut out = [[0.0; 4]; 4];
    let beta = 1.0 - alpha;
    for r in 0..4 {
        for c in 0..4 {
            out[r][c] = a[r][c] * beta + b[r][c] * alpha;
        }
    }
    out
}

/// Decompose an invertible 3x3 matrix `a = r * s` where `r` is a proper rotation (`det(r) = +1`)
/// and `s = r^T * a` is symmetric, using Higham's scaled Newton polar iteration.
fn polar_decompose_mat3(a: DMat3) -> Option<(DMat3, DMat3)> {
    let det = a.determinant();
    if !det.is_finite() || det.abs() <= 1e-12 {
        return None;
    }
    let sign = if det < 0.0 { -1.0 } else { 1.0 };
    let mut x = DMat3::from_cols(a.cols[0] * sign, a.cols[1] * sign, a.cols[2] * sign);

    for _ in 0..32 {
        let inv = x.inverse()?;
        let inv_t = inv.transpose();
        let nx = mat3_frobenius_norm(x);
        let ni = mat3_frobenius_norm(inv_t);
        if !nx.is_finite() || !ni.is_finite() || nx <= 1e-15 || ni <= 1e-15 {
            return None;
        }
        let gamma = (ni / nx).sqrt();
        let next = mat3_add_scaled(x, 0.5 * gamma, inv_t, 0.5 / gamma);
        let diff = mat3_frobenius_norm(mat3_sub(next, x));
        x = next;
        if diff <= 1e-14 {
            break;
        }
    }

    let r = x.orthonormalize(1e-12)?;
    if r.determinant() <= 0.0 {
        return None;
    }
    let s = r.transpose() * a;
    Some((r, s))
}

fn canonicalize_quat(q: DQuat) -> DQuat {
    let q = q.normalize();
    for c in [q.w, q.x, q.y, q.z] {
        if c.abs() > 1e-9 {
            return if c < 0.0 { -q } else { q };
        }
    }
    DQuat::IDENTITY
}

fn slerp_deterministic(a: DQuat, b: DQuat, alpha: f64) -> DQuat {
    let q0 = canonicalize_quat(a);
    let mut q1 = canonicalize_quat(b);
    let mut dot = q0.dot(q1);
    if dot < -1e-12 {
        q1 = -q1;
        dot = -dot;
    }
    dot = dot.clamp(-1.0, 1.0);
    if dot > 0.999_999_5 {
        return DQuat::new(
            q0.w + (q1.w - q0.w) * alpha,
            q0.x + (q1.x - q0.x) * alpha,
            q0.y + (q1.y - q0.y) * alpha,
            q0.z + (q1.z - q0.z) * alpha,
        )
        .normalize();
    }
    let theta = dot.acos();
    let sin_theta = theta.sin();
    let s0 = ((1.0 - alpha) * theta).sin() / sin_theta;
    let s1 = (alpha * theta).sin() / sin_theta;
    DQuat::new(
        q0.w * s0 + q1.w * s1,
        q0.x * s0 + q1.x * s1,
        q0.y * s0 + q1.y * s1,
        q0.z * s0 + q1.z * s1,
    )
    .normalize()
}

#[inline]
fn upper_mat3(m: &[[f64; 4]; 4]) -> DMat3 {
    DMat3::from_rows([
        [m[0][0], m[0][1], m[0][2]],
        [m[1][0], m[1][1], m[1][2]],
        [m[2][0], m[2][1], m[2][2]],
    ])
}

#[inline]
fn mat3_frobenius_norm(m: DMat3) -> f64 {
    (m.cols[0].length_sq() + m.cols[1].length_sq() + m.cols[2].length_sq()).sqrt()
}

#[inline]
fn mat3_sub(a: DMat3, b: DMat3) -> DMat3 {
    DMat3::from_cols(
        a.cols[0] - b.cols[0],
        a.cols[1] - b.cols[1],
        a.cols[2] - b.cols[2],
    )
}

#[inline]
fn mat3_add_scaled(a: DMat3, sa: f64, b: DMat3, sb: f64) -> DMat3 {
    DMat3::from_cols(
        a.cols[0] * sa + b.cols[0] * sb,
        a.cols[1] * sa + b.cols[1] * sb,
        a.cols[2] * sa + b.cols[2] * sb,
    )
}

fn mat3_is_close(a: DMat3, b: DMat3, eps: f64) -> bool {
    a.approx_eq(b, eps)
}

#[inline]
fn transform_point_f64(m: &[[f64; 4]; 4], p: [f32; 3]) -> DVec3 {
    let x = f64::from(p[0]);
    let y = f64::from(p[1]);
    let z = f64::from(p[2]);
    let rx = m[0][0] * x + m[0][1] * y + m[0][2] * z + m[0][3];
    let ry = m[1][0] * x + m[1][1] * y + m[1][2] * z + m[1][3];
    let rz = m[2][0] * x + m[2][1] * y + m[2][2] * z + m[2][3];
    let rw = m[3][0] * x + m[3][1] * y + m[3][2] * z + m[3][3];
    if (rw - 1.0).abs() > 1e-12 && rw.abs() > 1e-12 {
        DVec3::new(rx / rw, ry / rw, rz / rw)
    } else {
        DVec3::new(rx, ry, rz)
    }
}

#[inline]
fn transform_affine_f64(m: &[[f64; 4]; 4], p: DVec3) -> DVec3 {
    DVec3::new(
        m[0][0] * p.x + m[0][1] * p.y + m[0][2] * p.z + m[0][3],
        m[1][0] * p.x + m[1][1] * p.y + m[1][2] * p.z + m[1][3],
        m[2][0] * p.x + m[2][1] * p.y + m[2][2] * p.z + m[2][3],
    )
}

#[inline]
fn canonical_time(t: f64) -> f64 {
    if t == 0.0 { 0.0 } else { t }
}

fn validate_mat4_finite(m: &[[f64; 4]; 4], label: &str) -> Result<(), UsdBackendError> {
    for row in m {
        for &v in row {
            if !v.is_finite() {
                return Err(schema_err(format!("{label} contains non-finite value {v}")));
            }
        }
    }
    Ok(())
}

const IDENTITY_MAT4_F64: [[f64; 4]; 4] = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
    [0.0, 0.0, 0.0, 1.0],
];

fn schema_err(msg: String) -> UsdBackendError {
    UsdBackendError::Bridge(OpenUsdError::Schema(msg))
}

fn invalid_path(msg: String) -> UsdBackendError {
    UsdBackendError::Bridge(OpenUsdError::InvalidPath(msg))
}

fn topology_err(msg: String) -> UsdBackendError {
    UsdBackendError::Bridge(OpenUsdError::InvalidTopology(msg))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::{FRAC_PI_2, PI};

    #[test]
    fn polar_decompose_recovers_rotation_and_nonuniform_scale() {
        let r_expected = DMat3::from_axis_angle(DVec3::new(0.0, 0.0, 1.0), FRAC_PI_2);
        let s_expected = DMat3::from_diagonal(DVec3::new(2.0, 0.5, 3.0));
        let m = r_expected * s_expected;
        let (r, s) = polar_decompose_mat3(m).expect("polar decompose");
        assert!(r.approx_eq(r_expected, 1e-12), "r={r:?}");
        assert!(s.approx_eq(s_expected, 1e-12), "s={s:?}");
    }

    #[test]
    fn dual_quat_round_trips_rotation_and_translation() {
        let rot = DQuat::from_axis_angle(DVec3::new(0.0, 1.0, 0.0), PI);
        let tr = DVec3::new(1.5, -2.25, 0.75);
        let dq = DualQuat::from_rotation_translation(rot, tr).normalize_or_identity();
        let p = DVec3::new(0.4, 1.0, -0.3);
        let got = dq.transform_point(p);
        let expected = rot.rotate_vec(p) + tr;
        assert!(
            (got - expected).length() < 1e-12,
            "got={got:?} expected={expected:?}"
        );
    }

    #[test]
    fn slerp_180_degree_twist_is_deterministic_across_sign_flip() {
        let q0 = DQuat::IDENTITY;
        let q1_pos = DQuat::new(1e-16, 0.0, 1.0, 0.0).normalize();
        let q1_neg = DQuat::new(-1e-16, 0.0, -1.0, 0.0).normalize();
        let mid_a = slerp_deterministic(q0, q1_pos, 0.5);
        let mid_b = slerp_deterministic(q0, q1_neg, 0.5);
        assert!(
            mid_a.approx_eq_rotation(mid_b, 1e-12),
            "mid_a={mid_a:?} mid_b={mid_b:?}"
        );
    }

    #[test]
    fn try_interpolate_via_local_falls_back_when_local_disagrees_with_skinning() {
        let skeleton = UsdSkeletonData {
            path: "/World/Rig".to_owned(),
            joints: vec!["Root".to_owned()],
            parent_indices: vec![-1],
            bind_transforms_f64: vec![IDENTITY_MAT4_F64],
            rest_local_transforms_f64: vec![IDENTITY_MAT4_F64],
            world_joint_transforms_f64: vec![IDENTITY_MAT4_F64],
        };
        let skin_upper = [
            [1.0, 0.0, 0.0, 10.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ];
        // Local transforms remain identity at both keyframes while `skinning_transforms_f64`
        // translates by +10 on X at `t = 10`, forcing the consistency check to reject local
        // interpolation and fall back to direct skinning-matrix interpolation.
        let lower = UsdSkelTimeSample {
            time_code: 0.0,
            local_joint_transforms_f64: vec![IDENTITY_MAT4_F64],
            skel_joint_transforms_f64: vec![IDENTITY_MAT4_F64],
            world_joint_transforms_f64: vec![IDENTITY_MAT4_F64],
            skinning_transforms_f64: vec![IDENTITY_MAT4_F64],
            blend_shape_weights: Vec::new(),
        };
        let upper = UsdSkelTimeSample {
            time_code: 10.0,
            local_joint_transforms_f64: vec![IDENTITY_MAT4_F64],
            skel_joint_transforms_f64: vec![IDENTITY_MAT4_F64],
            world_joint_transforms_f64: vec![IDENTITY_MAT4_F64],
            skinning_transforms_f64: vec![skin_upper],
            blend_shape_weights: Vec::new(),
        };

        assert!(
            try_interpolate_via_local(&skeleton, &lower, &upper, 0.5).is_none(),
            "local/skinning disagreement must trigger direct-matrix fallback"
        );

        let interp = interpolate_samples(&skeleton, &lower, &upper, 0.5)
            .expect("fallback direct interpolation must succeed");
        assert_eq!(interp.len(), 1);
        assert!(
            (interp[0][0][3] - 5.0).abs() < 1e-12
                && interp[0][1][3].abs() < 1e-12
                && interp[0][2][3].abs() < 1e-12,
            "expected midpoint translation (5, 0, 0), got {:?}",
            interp[0]
        );
    }

    #[test]
    fn mat4_slices_close_scales_tolerance_with_matrix_magnitude_and_rejects_non_finite() {
        let mut unit_shifted = IDENTITY_MAT4_F64;
        unit_shifted[0][3] = 5e-4;
        assert!(
            !mat4_slices_close(&[IDENTITY_MAT4_F64], &[unit_shifted], 1e-4, 1e-5),
            "5e-4 error at unit scale must exceed rel_tol=1e-4"
        );

        let large_a = [
            [1.0, 0.0, 0.0, 1.0e5],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ];
        let mut large_b = large_a;
        large_b[0][3] += 0.5; // 5e-6 relative error on translation
        assert!(
            mat4_slices_close(&[large_a], &[large_b], 1e-4, 1e-5),
            "5e-6 relative translation drift at 1e5 scale should pass rel_tol=1e-4"
        );
        let mut large_bad_rot = large_a;
        large_bad_rot[0][0] += 5e-4; // rotation block stays unit-scaled
        assert!(
            !mat4_slices_close(&[large_a], &[large_bad_rot], 1e-4, 1e-5),
            "rotation-block drift must stay bounded by linear_scale, not translation magnitude"
        );

        let mut nan_mat = IDENTITY_MAT4_F64;
        nan_mat[0][0] = f64::NAN;
        assert!(!mat4_slices_close(
            &[IDENTITY_MAT4_F64],
            &[nan_mat],
            1e-4,
            1e-5
        ));
    }
}
