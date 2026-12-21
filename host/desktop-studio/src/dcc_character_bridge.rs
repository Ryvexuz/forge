//! Character Rigging -> Animation -> Game Runtime Bridge (`IW5-D`).
//!
//! Bridges `rigging_tools`, `character_assets`, `animation_core`, and `desktop_studio::dcc_stage`
//! into a validated, deterministic character rig + animation clip bundle published to
//! `asset_db::AssetDb` (`dcc://character/<name>/rig.json` and `dcc://character/<name>/clip.json`),
//! paired with a finite-output `CharacterPoseSampler` consumable by Game Studio / `game_runtime`.

use std::collections::BTreeMap;

use animation_core::clip::{AnimationClip, JointTrack};
use animation_core::math::{Mat4 as AnimMat4, Quat as AnimQuat, Transform as AnimTransform};
use animation_core::skeleton::{Joint as AnimJoint, Skeleton as AnimSkeleton};
use asset_db::{AssetDb, AssetId, AssetKind, sha256_hex};
use character_assets::{AnatomicalRig, build_anatomical_rig};
use desktop_studio::dcc_stage::{Aabb3, RigRestMesh, build_skeleton_capsule_mesh};
use foundation::json::{JsonValue, to_json_canonical};
use rigging_tools::{
    JointLimits, LocalPose, Quat as RigQuat, Skeleton as RigSkeleton, SkinWeightTable,
    Vec3 as RigVec3, WalkClip, WorldPose, clamp_pose_to_limits, default_biped_skeleton, deform_dqs,
    evaluate_walk_pose, invert_world_poses,
};

/// Canonical schema version for exported character rig and clip manifests.
pub const CHARACTER_BRIDGE_SCHEMA_VERSION: u32 = 1;
/// Minimum allowed clip frame count.
pub const MIN_FRAME_COUNT: usize = 2;
/// Maximum allowed clip frame count.
pub const MAX_FRAME_COUNT: usize = 600;
/// Minimum allowed clip playback frame rate (FPS).
pub const MIN_FPS: f32 = 1.0;
/// Maximum allowed clip playback frame rate (FPS).
pub const MAX_FPS: f32 = 240.0;
/// Maximum allowed clip duration in seconds.
pub const MAX_DURATION_SEC: f32 = 3600.0;
/// Maximum allowed character name length in bytes.
pub const MAX_CHARACTER_NAME_LEN: usize = 128;

const MAX_RIG_BONES: usize = 64;
const WEIGHT_SUM_TOL: f64 = 1e-5;
const MIN_ROOT_MOTION_M: f64 = 1e-3;
const MIN_LIMB_MOTION_M: f64 = 1e-2;
const MIN_VERTEX_DISPLACEMENT_M: f32 = 1e-2;

/// Input specification for building a validated character rig + animation clip bundle.
#[derive(Debug, Clone, PartialEq)]
pub struct CharacterBundleSpec {
    pub character_name: String,
    pub frame_count: usize,
    pub fps: f32,
    pub duration_sec: f32,
    pub enable_ik_clamp: bool,
}

impl Default for CharacterBundleSpec {
    fn default() -> Self {
        Self {
            character_name: "biped_hero".to_owned(),
            frame_count: 32,
            fps: 30.0,
            duration_sec: 1.0,
            enable_ik_clamp: true,
        }
    }
}

impl CharacterBundleSpec {
    /// Fail-closed validation of character name, frame count, FPS, and cycle duration.
    pub fn validate(&self) -> Result<(), String> {
        let name = self.character_name.as_str();
        if name.is_empty() {
            return Err("character_name must not be empty".to_owned());
        }
        if name.len() > MAX_CHARACTER_NAME_LEN {
            return Err(format!(
                "character_name exceeds {MAX_CHARACTER_NAME_LEN} bytes (got {})",
                name.len()
            ));
        }
        if !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(format!(
                "character_name `{name}` contains unsafe characters (allowed: [A-Za-z0-9_-])"
            ));
        }
        if !(MIN_FRAME_COUNT..=MAX_FRAME_COUNT).contains(&self.frame_count) {
            return Err(format!(
                "frame_count {} out of allowed range {MIN_FRAME_COUNT}..={MAX_FRAME_COUNT}",
                self.frame_count
            ));
        }
        if !self.fps.is_finite() || !(MIN_FPS..=MAX_FPS).contains(&self.fps) {
            return Err(format!(
                "fps {} must be finite and within {MIN_FPS}..={MAX_FPS}",
                self.fps
            ));
        }
        if !self.duration_sec.is_finite()
            || self.duration_sec <= 0.0
            || self.duration_sec > MAX_DURATION_SEC
        {
            return Err(format!(
                "duration_sec {} must be finite and in (0, {MAX_DURATION_SEC}]",
                self.duration_sec
            ));
        }
        Ok(())
    }

    /// Canonical `AssetDb` URI for the exported rig manifest.
    #[must_use]
    pub fn rig_uri(&self) -> String {
        format!("dcc://character/{}/rig.json", self.character_name)
    }

    /// Canonical `AssetDb` URI for the exported animation clip manifest.
    #[must_use]
    pub fn clip_uri(&self) -> String {
        format!("dcc://character/{}/clip.json", self.character_name)
    }
}

/// World-space transform for a single joint in `f32` Game Studio / runtime format.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct JointWorldTransform {
    pub position: [f32; 3],
    /// Unit quaternion in `[x, y, z, w]` order.
    pub rotation: [f32; 4],
}

impl JointWorldTransform {
    /// Returns `true` iff all translation and rotation components are finite and unit-normalized.
    #[must_use]
    pub fn is_finite(&self) -> bool {
        let pos_ok = self.position.iter().all(|v| v.is_finite());
        let rot_ok = self.rotation.iter().all(|v| v.is_finite());
        if !pos_ok || !rot_ok {
            return false;
        }
        let norm_sq = self.rotation[0] * self.rotation[0]
            + self.rotation[1] * self.rotation[1]
            + self.rotation[2] * self.rotation[2]
            + self.rotation[3] * self.rotation[3];
        norm_sq.is_finite() && (norm_sq - 1.0).abs() <= 1e-3
    }
}

/// Evaluated world-space character pose produced by [`CharacterPoseSampler`].
#[derive(Debug, Clone, PartialEq)]
pub struct SampledCharacterPose {
    pub time_sec: f32,
    pub looping: bool,
    pub joint_names: Vec<String>,
    pub joint_transforms: Vec<JointWorldTransform>,
}

impl SampledCharacterPose {
    /// Looks up a joint's world transform by name.
    #[must_use]
    pub fn joint_by_name(&self, name: &str) -> Option<JointWorldTransform> {
        let idx = self.joint_names.iter().position(|n| n == name)?;
        self.joint_transforms.get(idx).copied()
    }

    /// Returns `true` iff every joint transform in this pose is finite and unit-normalized.
    #[must_use]
    pub fn is_finite(&self) -> bool {
        self.time_sec.is_finite()
            && self.joint_names.len() == self.joint_transforms.len()
            && !self.joint_transforms.is_empty()
            && self
                .joint_transforms
                .iter()
                .all(JointWorldTransform::is_finite)
    }
}

/// Deformed mesh summary derived from DQS skinning across all evaluated clip frames.
#[derive(Debug, Clone, PartialEq)]
pub struct DeformedMeshSummary {
    pub vertex_count: usize,
    pub triangle_count: usize,
    pub rest_bounds: Aabb3,
    pub animated_bounds: Aabb3,
    pub max_vertex_displacement_m: f32,
    pub max_weight_sum_error: f64,
}

/// Articulation and joint-limit clamping telemetry verified across the clip.
#[derive(Debug, Clone, PartialEq)]
pub struct CharacterMotionSummary {
    pub root_motion_range_m: f64,
    pub left_foot_range_z_m: f64,
    pub right_foot_range_z_m: f64,
    pub left_foot_lift_m: f64,
    pub right_foot_lift_m: f64,
    pub max_ik_limit_violation_before_rad: f64,
    pub max_ik_limit_violation_after_rad: f64,
    pub total_clamped_joint_samples: usize,
}

/// Runtime pose sampler constructed from a validated character bundle for Game Studio / `game_runtime`.
///
/// Uses `animation_core::clip::AnimationClip` (linear translation + shortest-path SLERP rotation)
/// and hierarchical FK via `animation_core::skeleton::Skeleton`, with guaranteed finite outputs.
#[derive(Debug, Clone)]
pub struct CharacterPoseSampler {
    character_name: String,
    duration_sec: f32,
    fps: f32,
    frame_count: usize,
    skeleton: AnimSkeleton,
    clip: AnimationClip,
}

impl CharacterPoseSampler {
    #[must_use]
    pub fn character_name(&self) -> &str {
        &self.character_name
    }

    #[must_use]
    pub fn duration_sec(&self) -> f32 {
        self.duration_sec
    }

    #[must_use]
    pub fn fps(&self) -> f32 {
        self.fps
    }

    #[must_use]
    pub fn frame_count(&self) -> usize {
        self.frame_count
    }

    #[must_use]
    pub fn joint_count(&self) -> usize {
        self.skeleton.joints.len()
    }

    #[must_use]
    pub fn joint_names(&self) -> Vec<String> {
        self.skeleton
            .joints
            .iter()
            .map(|j| j.name.clone())
            .collect()
    }

    /// Samples world-space joint poses at any `time_sec: f32` (clamped or looping).
    ///
    /// Non-finite inputs are sanitized to deterministic finite bounds so Game Studio previews
    /// can never observe `NaN` or infinite joint transforms.
    #[must_use]
    pub fn sample(&self, time_sec: f32, looping: bool) -> SampledCharacterPose {
        let dur = f64::from(self.duration_sec).max(1e-6);
        let eval_time = if !time_sec.is_finite() {
            if !time_sec.is_nan() && time_sec.is_sign_positive() && !looping {
                dur
            } else {
                0.0
            }
        } else if looping {
            let wrapped = f64::from(time_sec).rem_euclid(dur);
            if wrapped.is_finite() && wrapped < dur {
                wrapped
            } else {
                0.0
            }
        } else {
            f64::from(time_sec).clamp(0.0, dur)
        };

        let pose = self.clip.sample(&self.skeleton, eval_time, looping);
        let world_mats = self
            .skeleton
            .compute_world_transforms(&pose)
            .unwrap_or_else(|_| {
                let rest = self.skeleton.rest_pose();
                self.skeleton
                    .compute_world_transforms(&rest)
                    .unwrap_or_else(|_| vec![AnimMat4::IDENTITY; self.skeleton.joints.len()])
            });

        let joint_names = self.joint_names();
        let joint_transforms = world_mats
            .into_iter()
            .map(anim_mat4_to_joint_world_transform)
            .collect();

        SampledCharacterPose {
            time_sec: eval_time as f32,
            looping,
            joint_names,
            joint_transforms,
        }
    }

    /// Fail-closed variant of [`Self::sample`] that rejects non-finite `time_sec`.
    pub fn sample_strict(
        &self,
        time_sec: f32,
        looping: bool,
    ) -> Result<SampledCharacterPose, String> {
        if !time_sec.is_finite() {
            return Err(format!("sample time_sec must be finite (got {time_sec})"));
        }
        let sampled = self.sample(time_sec, looping);
        if !sampled.is_finite() {
            return Err("sampler produced non-finite joint transform".to_owned());
        }
        Ok(sampled)
    }
}

/// Complete output of [`build_character_bundle`], including `AssetDb` IDs, canonical JSON
/// manifests, SHA-256 digests, skinning/motion validation reports, and the runtime pose sampler.
#[derive(Debug, Clone)]
pub struct CharacterBundleOutput {
    pub spec: CharacterBundleSpec,
    pub rig_uri: String,
    pub clip_uri: String,
    pub rig_asset_id: AssetId,
    pub clip_asset_id: AssetId,
    pub rig_json: String,
    pub clip_json: String,
    pub rig_sha256: String,
    pub clip_sha256: String,
    pub bone_count: usize,
    pub anatomical_reference_bone_count: usize,
    pub mesh_summary: DeformedMeshSummary,
    pub motion_summary: CharacterMotionSummary,
    pub sampler: CharacterPoseSampler,
}

impl CharacterBundleOutput {
    /// Returns a reference to the runtime [`CharacterPoseSampler`].
    #[must_use]
    pub fn sampler(&self) -> &CharacterPoseSampler {
        &self.sampler
    }
}

struct EvaluatedFrame {
    frame_index: usize,
    time_sec: f64,
    locals: Vec<LocalPose>,
    worlds: Vec<WorldPose>,
    deformed_bounds: Aabb3,
}

/// Builds a validated, deterministic biped character rig + walk animation clip bundle,
/// publishes canonical JSON manifests to `db` (`dcc://character/<name>/rig.json` and
/// `dcc://character/<name>/clip.json`), and returns a runtime [`CharacterPoseSampler`].
pub fn build_character_bundle(
    spec: &CharacterBundleSpec,
    db: &mut AssetDb,
) -> Result<CharacterBundleOutput, String> {
    spec.validate()?;

    // 1. Construct and validate the canonical biped rig, capsule bind mesh, and anatomical limits.
    let skeleton = default_biped_skeleton();
    skeleton
        .validate(MAX_RIG_BONES)
        .map_err(|e| format!("biped skeleton validation failed: {e}"))?;

    let anatomical = build_anatomical_rig();
    let anatomical_reference_bone_count = anatomical.skeleton.bones.len();
    let joint_limits = map_anatomical_limits_for_biped(&skeleton, &anatomical)?;

    let (rest_mesh, weights) = build_skeleton_capsule_mesh(&skeleton)
        .map_err(|e| format!("failed to build skinned biped capsule mesh: {e}"))?;
    let max_weight_sum_error = validate_skin_weights(&weights, &rest_mesh)?;

    let rest_locals = skeleton.rest_local_poses();
    let rest_world = skeleton
        .eval_world_poses(&rest_locals)
        .map_err(|e| format!("failed to evaluate biped rest world poses: {e}"))?;
    validate_world_poses(&rest_world, "rest")?;
    let rest_world_inverse = invert_world_poses(&rest_world);

    let rest_positions_f32: Vec<[f32; 3]> = rest_mesh
        .positions
        .iter()
        .map(|p| [p.x as f32, p.y as f32, p.z as f32])
        .collect();
    let rest_bounds = Aabb3::from_positions(&rest_positions_f32)
        .ok_or_else(|| "rest mesh contains non-finite vertex positions".to_owned())?;

    // 2. Evaluate clip frames using rigging_tools walk IK + optional anatomical limit clamping + DQS skinning.
    let duration = f64::from(spec.duration_sec);
    let walk_clip = WalkClip::authored_biped_walk(duration);

    let mut frames = Vec::with_capacity(spec.frame_count);
    let mut animated_bounds = rest_bounds;
    let mut max_vertex_displacement_m = 0.0_f32;
    let mut max_ik_limit_violation_before_rad = 0.0_f64;
    let mut max_ik_limit_violation_after_rad = 0.0_f64;
    let mut total_clamped_joint_samples = 0_usize;

    for frame_index in 0..spec.frame_count {
        // Uniformly space `frame_count` distinct samples across `[0, duration)` so looping clips
        // stay periodic (including `frame_count == 2`, where frames fall at `t = 0` and `t = 0.5*duration`).
        let time_sec = (frame_index as f64 / spec.frame_count as f64) * duration;
        let (mut locals, mut worlds) = evaluate_walk_pose(&skeleton, &walk_clip, time_sec, 0.0)
            .map_err(|e| format!("walk pose evaluation failed at frame {frame_index}: {e}"))?;

        if spec.enable_ik_clamp {
            let clamp_report = clamp_pose_to_limits(&skeleton, &joint_limits, &mut locals)
                .map_err(|e| format!("joint limit clamp failed at frame {frame_index}: {e}"))?;
            max_ik_limit_violation_before_rad =
                max_ik_limit_violation_before_rad.max(clamp_report.max_violation_before_rad);
            max_ik_limit_violation_after_rad =
                max_ik_limit_violation_after_rad.max(clamp_report.max_violation_after_rad);
            total_clamped_joint_samples += clamp_report.clamped_bone_count;

            worlds = skeleton
                .eval_world_poses(&locals)
                .map_err(|e| format!("post-clamp FK failed at frame {frame_index}: {e}"))?;
        }

        validate_local_poses(&locals, frame_index)?;
        validate_world_poses(&worlds, &format!("frame {frame_index}"))?;

        let (deformed_pos, deformed_nrm) = deform_dqs(
            &rest_mesh.positions,
            &rest_mesh.normals,
            &worlds,
            &rest_world_inverse,
            &rest_mesh.skin_indices,
            &rest_mesh.skin_weights,
        )
        .map_err(|e| format!("DQS skinning failed at frame {frame_index}: {e}"))?;

        let mut deformed_f32 = Vec::with_capacity(deformed_pos.len());
        for ((pos, nrm), rest_p) in deformed_pos
            .iter()
            .zip(deformed_nrm.iter())
            .zip(rest_positions_f32.iter())
        {
            if !pos.is_finite() || !nrm.is_finite() {
                return Err(format!(
                    "DQS produced non-finite vertex/normal at frame {frame_index}"
                ));
            }
            let p32 = [pos.x as f32, pos.y as f32, pos.z as f32];
            let dx = p32[0] - rest_p[0];
            let dy = p32[1] - rest_p[1];
            let dz = p32[2] - rest_p[2];
            let disp = (dx * dx + dy * dy + dz * dz).sqrt();
            if !disp.is_finite() {
                return Err(format!(
                    "non-finite vertex displacement at frame {frame_index}"
                ));
            }
            max_vertex_displacement_m = max_vertex_displacement_m.max(disp);
            deformed_f32.push(p32);
        }

        let deformed_bounds = Aabb3::from_positions(&deformed_f32).ok_or_else(|| {
            format!("DQS deformed mesh has non-finite bounds at frame {frame_index}")
        })?;
        animated_bounds = animated_bounds.union(&deformed_bounds);

        frames.push(EvaluatedFrame {
            frame_index,
            time_sec,
            locals,
            worlds,
            deformed_bounds,
        });
    }

    // 3. Validate non-zero root and limb motion across frames.
    let motion_summary = validate_clip_motion(
        &skeleton,
        &frames,
        max_vertex_displacement_m,
        max_ik_limit_violation_before_rad,
        max_ik_limit_violation_after_rad,
        total_clamped_joint_samples,
    )?;

    let mesh_summary = DeformedMeshSummary {
        vertex_count: rest_mesh.positions.len(),
        triangle_count: rest_mesh.indices.len(),
        rest_bounds,
        animated_bounds,
        max_vertex_displacement_m,
        max_weight_sum_error,
    };

    // 4. Construct `animation_core` Skeleton + AnimationClip for the runtime sampler.
    let anim_skeleton = build_anim_skeleton(&skeleton, &rest_world)?;
    let anim_clip = build_anim_clip(&skeleton, duration, &frames)?;
    let sampler = CharacterPoseSampler {
        character_name: spec.character_name.clone(),
        duration_sec: spec.duration_sec,
        fps: spec.fps,
        frame_count: spec.frame_count,
        skeleton: anim_skeleton,
        clip: anim_clip,
    };

    // Smoke-verify sampler finiteness at start and mid-cycle before publishing.
    let _ = sampler.sample_strict(0.0, true)?;
    let _ = sampler.sample_strict(spec.duration_sec * 0.5, true)?;

    // 5. Serialize canonical deterministic JSON manifests and publish to `AssetDb`.
    let rig_uri = spec.rig_uri();
    let clip_uri = spec.clip_uri();

    let rig_value = build_rig_manifest_json(
        spec,
        &skeleton,
        &joint_limits,
        anatomical_reference_bone_count,
        &mesh_summary,
    );
    let rig_json = to_json_canonical(&rig_value)
        .map_err(|e| format!("failed to serialize canonical rig JSON: {e}"))?;
    let rig_sha256 = sha256_hex(rig_json.as_bytes());

    let clip_value =
        build_clip_manifest_json(spec, &rig_uri, &rig_sha256, &motion_summary, &frames);
    let clip_json = to_json_canonical(&clip_value)
        .map_err(|e| format!("failed to serialize canonical clip JSON: {e}"))?;
    let clip_sha256 = sha256_hex(clip_json.as_bytes());

    let rig_meta = BTreeMap::from([
        ("character".to_owned(), spec.character_name.clone()),
        ("content_type".to_owned(), "application/json".to_owned()),
        ("format".to_owned(), "dcc_character_rig_v1".to_owned()),
        (
            "schema_version".to_owned(),
            CHARACTER_BRIDGE_SCHEMA_VERSION.to_string(),
        ),
    ]);
    let rig_asset_id = db.upsert(
        rig_uri.clone(),
        AssetKind::Mesh,
        rig_json.as_bytes().to_vec(),
        rig_meta,
    );

    let clip_meta = BTreeMap::from([
        ("character".to_owned(), spec.character_name.clone()),
        ("content_type".to_owned(), "application/json".to_owned()),
        ("format".to_owned(), "dcc_character_clip_v1".to_owned()),
        ("rig_sha256".to_owned(), rig_sha256.clone()),
        ("rig_uri".to_owned(), rig_uri.clone()),
        (
            "schema_version".to_owned(),
            CHARACTER_BRIDGE_SCHEMA_VERSION.to_string(),
        ),
    ]);
    let clip_asset_id = db.upsert(
        clip_uri.clone(),
        AssetKind::Generic,
        clip_json.as_bytes().to_vec(),
        clip_meta,
    );

    db.add_dependency(clip_asset_id, rig_asset_id)
        .map_err(|e| format!("failed to link clip dependency on rig in AssetDb: {e}"))?;

    Ok(CharacterBundleOutput {
        spec: spec.clone(),
        rig_uri,
        clip_uri,
        rig_asset_id,
        clip_asset_id,
        rig_json,
        clip_json,
        rig_sha256,
        clip_sha256,
        bone_count: skeleton.bones.len(),
        anatomical_reference_bone_count,
        mesh_summary,
        motion_summary,
        sampler,
    })
}

fn map_anatomical_limits_for_biped(
    biped: &RigSkeleton,
    anatomical: &AnatomicalRig,
) -> Result<Vec<JointLimits>, String> {
    let mut out = Vec::with_capacity(biped.bones.len());
    for bone in &biped.bones {
        let mapped_idx = match bone.name.as_str() {
            "pelvis" => Some(anatomical.ids.pelvis),
            "spine" => Some(anatomical.ids.spine_01),
            "chest" => Some(anatomical.ids.chest),
            "head" => Some(anatomical.ids.head),
            "shoulder_l" => Some(anatomical.ids.upper_arm_l),
            "hand_l" => Some(anatomical.ids.hand_l),
            "shoulder_r" => Some(anatomical.ids.upper_arm_r),
            "hand_r" => Some(anatomical.ids.hand_r),
            "thigh_l" => Some(anatomical.ids.thigh_l),
            "shin_l" => Some(anatomical.ids.shin_l),
            "foot_l" => Some(anatomical.ids.foot_l),
            "thigh_r" => Some(anatomical.ids.thigh_r),
            "shin_r" => Some(anatomical.ids.shin_r),
            "foot_r" => Some(anatomical.ids.foot_r),
            _ => None,
        };
        let lim = mapped_idx
            .and_then(|idx| anatomical.limits.get(idx).copied())
            .unwrap_or_default();
        lim.validate()
            .map_err(|e| format!("invalid mapped anatomical limit for `{}`: {e}", bone.name))?;
        out.push(lim);
    }
    Ok(out)
}

fn validate_skin_weights(table: &SkinWeightTable, mesh: &RigRestMesh) -> Result<f64, String> {
    table
        .validate(WEIGHT_SUM_TOL)
        .map_err(|e| format!("SkinWeightTable validation failed: {e}"))?;
    if mesh.positions.is_empty()
        || mesh.positions.len() != table.vertex_count
        || mesh.skin_weights.len() != mesh.positions.len()
        || mesh.skin_indices.len() != mesh.positions.len()
    {
        return Err("mesh skin weight buffer length mismatch".to_owned());
    }
    let mut max_err = 0.0_f64;
    for (vi, ws) in mesh.skin_weights.iter().enumerate() {
        let mut sum = 0.0_f64;
        for &w in ws {
            if !w.is_finite() || w < 0.0 {
                return Err(format!("vertex {vi} has invalid DQS weight {w}"));
            }
            sum += w;
        }
        let err = (sum - 1.0).abs();
        if !err.is_finite() || err > WEIGHT_SUM_TOL {
            return Err(format!(
                "vertex {vi} DQS weight sum {sum:.8} exceeds tolerance {WEIGHT_SUM_TOL}"
            ));
        }
        max_err = max_err.max(err);
    }
    Ok(max_err)
}

fn validate_local_poses(locals: &[LocalPose], frame_index: usize) -> Result<(), String> {
    for (bi, pose) in locals.iter().enumerate() {
        if !pose.pos.is_finite() || !pose.rot.is_finite() || pose.rot.try_normalize(1e-12).is_none()
        {
            return Err(format!(
                "non-finite or degenerate local pose at frame {frame_index}, bone {bi}"
            ));
        }
    }
    Ok(())
}

fn validate_world_poses(worlds: &[WorldPose], label: &str) -> Result<(), String> {
    for (bi, pose) in worlds.iter().enumerate() {
        if !pose.pos.is_finite() || !pose.rot.is_finite() || pose.rot.try_normalize(1e-12).is_none()
        {
            return Err(format!(
                "non-finite or degenerate world pose at {label}, bone {bi}"
            ));
        }
    }
    Ok(())
}

fn validate_clip_motion(
    skeleton: &RigSkeleton,
    frames: &[EvaluatedFrame],
    max_vertex_displacement_m: f32,
    max_ik_limit_violation_before_rad: f64,
    max_ik_limit_violation_after_rad: f64,
    total_clamped_joint_samples: usize,
) -> Result<CharacterMotionSummary, String> {
    let pelvis = skeleton
        .bone_index("pelvis")
        .ok_or_else(|| "biped skeleton missing `pelvis` bone".to_owned())?;
    let foot_l = skeleton
        .bone_index("foot_l")
        .ok_or_else(|| "biped skeleton missing `foot_l` bone".to_owned())?;
    let foot_r = skeleton
        .bone_index("foot_r")
        .ok_or_else(|| "biped skeleton missing `foot_r` bone".to_owned())?;

    let first_pelvis = frames[0].worlds[pelvis].pos;
    let mut root_motion_range_m = 0.0_f64;
    let mut fl_min_z = f64::INFINITY;
    let mut fl_max_z = f64::NEG_INFINITY;
    let mut fr_min_z = f64::INFINITY;
    let mut fr_max_z = f64::NEG_INFINITY;
    let mut fl_min_y = f64::INFINITY;
    let mut fl_max_y = f64::NEG_INFINITY;
    let mut fr_min_y = f64::INFINITY;
    let mut fr_max_y = f64::NEG_INFINITY;

    for f in frames {
        let p = f.worlds[pelvis].pos;
        root_motion_range_m = root_motion_range_m.max((p - first_pelvis).length());

        let fl = f.worlds[foot_l].pos;
        let fr = f.worlds[foot_r].pos;
        fl_min_z = fl_min_z.min(fl.z);
        fl_max_z = fl_max_z.max(fl.z);
        fr_min_z = fr_min_z.min(fr.z);
        fr_max_z = fr_max_z.max(fr.z);
        fl_min_y = fl_min_y.min(fl.y);
        fl_max_y = fl_max_y.max(fl.y);
        fr_min_y = fr_min_y.min(fr.y);
        fr_max_y = fr_max_y.max(fr.y);
    }

    let left_foot_range_z_m = fl_max_z - fl_min_z;
    let right_foot_range_z_m = fr_max_z - fr_min_z;
    let left_foot_lift_m = fl_max_y - fl_min_y;
    let right_foot_lift_m = fr_max_y - fr_min_y;

    // For `frame_count == 2`, frames sample t=0 and t=0.5*period where pelvis_offset happens to
    // share phase symmetry, while legs/arms/spine are at opposite stride extrema.
    if frames.len() >= 3 && root_motion_range_m < MIN_ROOT_MOTION_M {
        return Err(format!(
            "clip has insufficient root motion ({root_motion_range_m:.6} m < {MIN_ROOT_MOTION_M} m)"
        ));
    }
    if left_foot_range_z_m < MIN_LIMB_MOTION_M || right_foot_range_z_m < MIN_LIMB_MOTION_M {
        return Err(format!(
            "clip has insufficient foot stride motion (left={left_foot_range_z_m:.4} m, right={right_foot_range_z_m:.4} m)"
        ));
    }
    if max_vertex_displacement_m < MIN_VERTEX_DISPLACEMENT_M {
        return Err(format!(
            "deformed mesh shows insufficient vertex motion ({max_vertex_displacement_m:.4} m < {MIN_VERTEX_DISPLACEMENT_M} m)"
        ));
    }

    Ok(CharacterMotionSummary {
        root_motion_range_m,
        left_foot_range_z_m,
        right_foot_range_z_m,
        left_foot_lift_m,
        right_foot_lift_m,
        max_ik_limit_violation_before_rad,
        max_ik_limit_violation_after_rad,
        total_clamped_joint_samples,
    })
}

fn build_anim_skeleton(
    rig_skel: &RigSkeleton,
    rest_world: &[WorldPose],
) -> Result<AnimSkeleton, String> {
    let mut joints = Vec::with_capacity(rig_skel.bones.len());
    for (idx, bone) in rig_skel.bones.iter().enumerate() {
        let rest_transform = AnimTransform {
            translation: bone.rest_local_pos,
            rotation: AnimQuat(bone.rest_local_rot).normalized(),
            scale: RigVec3::ONE,
        };
        let rest_w = rest_world[idx];
        let world_mat =
            AnimMat4::from_trs(rest_w.pos, AnimQuat(rest_w.rot).normalized(), RigVec3::ONE);
        let inverse_bind = world_mat
            .inverse()
            .map_err(|e| format!("failed to invert bind transform for `{}`: {e}", bone.name))?;
        joints.push(AnimJoint {
            name: bone.name.clone(),
            parent: bone.parent,
            rest: rest_transform,
            inverse_bind,
        });
    }
    AnimSkeleton::new(joints).map_err(|e| format!("animation_core skeleton build failed: {e}"))
}

fn build_anim_clip(
    rig_skel: &RigSkeleton,
    duration: f64,
    frames: &[EvaluatedFrame],
) -> Result<AnimationClip, String> {
    let bone_count = rig_skel.bones.len();
    let mut tracks = Vec::with_capacity(bone_count);
    for joint in 0..bone_count {
        let mut translation = Vec::with_capacity(frames.len() + 1);
        let mut rotation = Vec::with_capacity(frames.len() + 1);
        for frame in frames {
            let local = frame.locals[joint];
            translation.push((frame.time_sec, local.pos));
            rotation.push((frame.time_sec, AnimQuat(local.rot).normalized()));
        }
        // Close the periodic loop seam smoothly at `t = duration` back to frame 0.
        let first_local = frames[0].locals[joint];
        translation.push((duration, first_local.pos));
        rotation.push((duration, AnimQuat(first_local.rot).normalized()));

        tracks.push(JointTrack {
            joint,
            translation,
            rotation,
            scale: Vec::new(),
        });
    }
    Ok(AnimationClip {
        name: "biped_walk".to_owned(),
        duration,
        tracks,
    })
}

fn anim_mat4_to_joint_world_transform(mat: AnimMat4) -> JointWorldTransform {
    let pos = mat.translation();
    let rot = mat.to_rotation_quat().normalized();
    let position = if pos.is_finite() {
        [pos.x as f32, pos.y as f32, pos.z as f32]
    } else {
        [0.0, 0.0, 0.0]
    };
    let rotation = if rot.is_finite() {
        [rot.x as f32, rot.y as f32, rot.z as f32, rot.w as f32]
    } else {
        [0.0, 0.0, 0.0, 1.0]
    };
    JointWorldTransform { position, rotation }
}

fn json_vec3(v: RigVec3) -> JsonValue {
    JsonValue::Array(vec![
        JsonValue::Float(v.x),
        JsonValue::Float(v.y),
        JsonValue::Float(v.z),
    ])
}

fn json_vec3_f32(v: [f32; 3]) -> JsonValue {
    JsonValue::Array(vec![
        JsonValue::Float(f64::from(v[0])),
        JsonValue::Float(f64::from(v[1])),
        JsonValue::Float(f64::from(v[2])),
    ])
}

fn json_quat(q: RigQuat) -> JsonValue {
    let n = q.try_normalize(1e-12).unwrap_or(RigQuat::IDENTITY);
    JsonValue::Array(vec![
        JsonValue::Float(n.x),
        JsonValue::Float(n.y),
        JsonValue::Float(n.z),
        JsonValue::Float(n.w),
    ])
}

fn json_aabb3(aabb: Aabb3) -> JsonValue {
    let mut map = BTreeMap::new();
    map.insert("max".to_owned(), json_vec3_f32(aabb.max));
    map.insert("min".to_owned(), json_vec3_f32(aabb.min));
    JsonValue::Object(map)
}

fn build_rig_manifest_json(
    spec: &CharacterBundleSpec,
    skeleton: &RigSkeleton,
    limits: &[JointLimits],
    anatomical_reference_bone_count: usize,
    mesh_summary: &DeformedMeshSummary,
) -> JsonValue {
    let bones_json: Vec<JsonValue> = skeleton
        .bones
        .iter()
        .zip(limits.iter())
        .enumerate()
        .map(|(index, (bone, lim))| {
            let mut lim_map = BTreeMap::new();
            lim_map.insert(
                "hinge_axis".to_owned(),
                match lim.hinge_axis {
                    Some(axis) => json_vec3(axis),
                    None => JsonValue::Null,
                },
            );
            lim_map.insert(
                "swing_limit_rad".to_owned(),
                JsonValue::Array(vec![
                    JsonValue::Float(lim.swing_limit_rad[0]),
                    JsonValue::Float(lim.swing_limit_rad[1]),
                ]),
            );
            lim_map.insert(
                "twist_limit_rad".to_owned(),
                JsonValue::Array(vec![
                    JsonValue::Float(lim.twist_limit_rad[0]),
                    JsonValue::Float(lim.twist_limit_rad[1]),
                ]),
            );

            let mut bmap = BTreeMap::new();
            bmap.insert("index".to_owned(), JsonValue::Int(index as i64));
            bmap.insert("length".to_owned(), JsonValue::Float(bone.length));
            bmap.insert("limits".to_owned(), JsonValue::Object(lim_map));
            bmap.insert("name".to_owned(), JsonValue::String(bone.name.clone()));
            bmap.insert(
                "parent".to_owned(),
                match bone.parent {
                    Some(p) => JsonValue::Int(p as i64),
                    None => JsonValue::Null,
                },
            );
            bmap.insert("rest_local_pos".to_owned(), json_vec3(bone.rest_local_pos));
            bmap.insert("rest_local_rot".to_owned(), json_quat(bone.rest_local_rot));
            JsonValue::Object(bmap)
        })
        .collect();

    let mut mesh_map = BTreeMap::new();
    mesh_map.insert(
        "animated_bounds".to_owned(),
        json_aabb3(mesh_summary.animated_bounds),
    );
    mesh_map.insert(
        "max_vertex_displacement_m".to_owned(),
        JsonValue::Float(f64::from(mesh_summary.max_vertex_displacement_m)),
    );
    mesh_map.insert(
        "max_weight_sum_error".to_owned(),
        JsonValue::Float(mesh_summary.max_weight_sum_error),
    );
    mesh_map.insert(
        "rest_bounds".to_owned(),
        json_aabb3(mesh_summary.rest_bounds),
    );
    mesh_map.insert(
        "triangle_count".to_owned(),
        JsonValue::Int(mesh_summary.triangle_count as i64),
    );
    mesh_map.insert(
        "vertex_count".to_owned(),
        JsonValue::Int(mesh_summary.vertex_count as i64),
    );

    let mut root = BTreeMap::new();
    root.insert(
        "anatomical_reference_bone_count".to_owned(),
        JsonValue::Int(anatomical_reference_bone_count as i64),
    );
    root.insert(
        "bone_count".to_owned(),
        JsonValue::Int(skeleton.bones.len() as i64),
    );
    root.insert("bones".to_owned(), JsonValue::Array(bones_json));
    root.insert(
        "character_name".to_owned(),
        JsonValue::String(spec.character_name.clone()),
    );
    root.insert(
        "ik_limits_enabled".to_owned(),
        JsonValue::Bool(spec.enable_ik_clamp),
    );
    root.insert(
        "kind".to_owned(),
        JsonValue::String("dcc_character_rig".to_owned()),
    );
    root.insert("mesh_summary".to_owned(), JsonValue::Object(mesh_map));
    root.insert(
        "rest_height_m".to_owned(),
        JsonValue::Float(skeleton.rest_height),
    );
    root.insert(
        "schema_version".to_owned(),
        JsonValue::Int(i64::from(CHARACTER_BRIDGE_SCHEMA_VERSION)),
    );
    JsonValue::Object(root)
}

fn build_clip_manifest_json(
    spec: &CharacterBundleSpec,
    rig_uri: &str,
    rig_sha256: &str,
    motion_summary: &CharacterMotionSummary,
    frames: &[EvaluatedFrame],
) -> JsonValue {
    let frames_json: Vec<JsonValue> = frames
        .iter()
        .map(|f| {
            let joints: Vec<JsonValue> = f
                .worlds
                .iter()
                .map(|w| {
                    let mut jm = BTreeMap::new();
                    jm.insert("pos".to_owned(), json_vec3(w.pos));
                    jm.insert("rot".to_owned(), json_quat(w.rot));
                    JsonValue::Object(jm)
                })
                .collect();
            let mut fm = BTreeMap::new();
            fm.insert("deformed_bounds".to_owned(), json_aabb3(f.deformed_bounds));
            fm.insert("frame".to_owned(), JsonValue::Int(f.frame_index as i64));
            fm.insert("joints".to_owned(), JsonValue::Array(joints));
            fm.insert("time_sec".to_owned(), JsonValue::Float(f.time_sec));
            JsonValue::Object(fm)
        })
        .collect();

    let mut motion_map = BTreeMap::new();
    motion_map.insert(
        "left_foot_lift_m".to_owned(),
        JsonValue::Float(motion_summary.left_foot_lift_m),
    );
    motion_map.insert(
        "left_foot_range_z_m".to_owned(),
        JsonValue::Float(motion_summary.left_foot_range_z_m),
    );
    motion_map.insert(
        "max_ik_limit_violation_after_rad".to_owned(),
        JsonValue::Float(motion_summary.max_ik_limit_violation_after_rad),
    );
    motion_map.insert(
        "max_ik_limit_violation_before_rad".to_owned(),
        JsonValue::Float(motion_summary.max_ik_limit_violation_before_rad),
    );
    motion_map.insert(
        "right_foot_lift_m".to_owned(),
        JsonValue::Float(motion_summary.right_foot_lift_m),
    );
    motion_map.insert(
        "right_foot_range_z_m".to_owned(),
        JsonValue::Float(motion_summary.right_foot_range_z_m),
    );
    motion_map.insert(
        "root_motion_range_m".to_owned(),
        JsonValue::Float(motion_summary.root_motion_range_m),
    );
    motion_map.insert(
        "total_clamped_joint_samples".to_owned(),
        JsonValue::Int(motion_summary.total_clamped_joint_samples as i64),
    );

    let mut root = BTreeMap::new();
    root.insert(
        "character_name".to_owned(),
        JsonValue::String(spec.character_name.clone()),
    );
    root.insert(
        "clip_name".to_owned(),
        JsonValue::String("biped_walk".to_owned()),
    );
    root.insert(
        "duration_sec".to_owned(),
        JsonValue::Float(f64::from(spec.duration_sec)),
    );
    root.insert(
        "enable_ik_clamp".to_owned(),
        JsonValue::Bool(spec.enable_ik_clamp),
    );
    root.insert("fps".to_owned(), JsonValue::Float(f64::from(spec.fps)));
    root.insert(
        "frame_count".to_owned(),
        JsonValue::Int(spec.frame_count as i64),
    );
    root.insert("frames".to_owned(), JsonValue::Array(frames_json));
    root.insert(
        "kind".to_owned(),
        JsonValue::String("dcc_character_clip".to_owned()),
    );
    root.insert("motion_summary".to_owned(), JsonValue::Object(motion_map));
    root.insert(
        "rig_sha256".to_owned(),
        JsonValue::String(rig_sha256.to_owned()),
    );
    root.insert("rig_uri".to_owned(), JsonValue::String(rig_uri.to_owned()));
    root.insert(
        "schema_version".to_owned(),
        JsonValue::Int(i64::from(CHARACTER_BRIDGE_SCHEMA_VERSION)),
    );
    JsonValue::Object(root)
}
