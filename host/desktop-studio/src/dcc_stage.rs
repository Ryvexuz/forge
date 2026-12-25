//! DCC Stage core module for Broadsword Studio (`GAP2-04`).
//!
//! Unifies:
//! - OpenUSD stage inspection via `scene::usd_backend` (`PureRust` and GAP-01 `PixarNative` bridge),
//! - `RigProject` / `WalkClip` and rigged glTF (`rigged_biped.gltf`) loading,
//! - `animation_core::ik` analytic 2-bone & bipedal foot IK pose scrubbing,
//! - `rigging_tools::deform_dqs` dual-quaternion skinning with finite AABB bounds,
//! - `character_assets::open_human::load_open_character` `.glb` / `.vrm` ingest
//!   (preserving opt-in procedural character fallback without foreclosing artist-authored choices),
//! - Deterministic JSON stage state persistence & round-trip (`DccStageState` / `DccStageSession`),
//! - Clean geometry handoff (`DccStageGeometry` / `DccStageMesh`) for `dcc_lookdev` (`studio-render`).

use crate::agent_studio_tools::access::FilePolicy;
use crate::project_docs::artifact_index::ArtifactIndex;
use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io::{Read as _, Write as _};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use animation_core::gltf_import::{ImportedCharacter, import_rigged_gltf};
use animation_core::ik::{
    BipedFootConfig, LegChain, SlopeTerrain, StanceLock, apply_foot_ik, solve_two_bone_ik,
};
use animation_core::math::{Mat4 as AnimMat4, Quat as AnimQuat};
use animation_core::skeleton::{Pose as AnimPose, Skeleton as AnimSkeleton};
use character_assets::{CharacterGenConfig, generate_character_bundle, load_open_character};
use foundation::json::{JsonOptions, JsonValue, parse_json_with_options, to_json_pretty};
use foundation::sha256::sha256_reader;
use rigging_tools::{
    LocalPose, Quat as RigQuat, Skeleton as RigSkeleton, SkinWeightTable, Vec3 as RigVec3,
    WorldPose, default_biped_skeleton, deform_dqs, evaluate_walk_pose, invert_world_poses,
    quat_from_to,
};
use scene::gltf::GlbMaterial;
use scene::openusd_bridge::UsdLoadOptions;
use scene::usd_backend::{
    PixarNativeUsdBackend, PureRustUsdBackend, UsdBackend, UsdBackendError, UsdBackendSelector,
    UsdRenderScene, UsdSelectionPolicy, UsdWorkloadHints,
};

pub use character_assets::{OpenCharacterAsset, OpenMaterialRole};
pub use rigging_tools::{RigProject, WalkClip};
pub use scene::usd_backend::{UsdBackendCapabilities, UsdBackendKind, UsdSelectionDecision};

/// Schema version for persisted [`DccStageState`] JSON documents.
pub const DCC_STAGE_SCHEMA_VERSION: u32 = 1;

/// Maximum lookdev render width or height (in pixels) accepted from stage state or configs.
pub const MAX_LOOKDEV_DIMENSION: u32 = 4096;
/// Maximum lookdev samples-per-pixel accepted from stage state or configs.
pub const MAX_LOOKDEV_SPP: u32 = 1024;
/// Maximum turnaround frame count accepted from stage state or configs.
pub const MAX_LOOKDEV_TURNTABLE_FRAMES: u32 = 64;

/// Maximum number of explicit 2-bone IK targets accepted in persisted [`DccStageState`].
pub const MAX_DCC_STAGE_IK_TARGETS: usize = 64;

const MAX_RIG_VERTICES: usize = 250_000;
const MAX_STAGE_STATE_JSON_BYTES: u64 = 4 * 1024 * 1024;
const MAX_STAGE_JSON_DEPTH: usize = 16;
const MAX_STAGE_NAME_BYTES: usize = 256;
const MAX_STAGE_PATH_BYTES: usize = 4096;
const MAX_LIGHTING_PRESET_BYTES: usize = 128;
const MAX_CLIP_DURATION_SEC: f64 = 86_400.0;
const MAX_IK_COORD: f64 = 1_000_000.0;
const MAX_RIG_PROJECT_BYTES: u64 = 16 * 1024 * 1024;
const MAX_GLTF_JSON_BYTES: u64 = 32 * 1024 * 1024;
const MAX_GLTF_BIN_BYTES: u64 = 128 * 1024 * 1024;

static SAFE_WRITE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Ensures `dir` exists as a real directory without following symlinks in any path component.
///
/// Refuses if `dir` or any existing ancestor component is a symlink or a non-directory.
pub(crate) fn ensure_safe_dir(dir: &Path, label: &str) -> Result<(), String> {
    if dir.as_os_str().is_empty() {
        return Ok(());
    }
    let mut cur = PathBuf::new();
    for comp in dir.components() {
        cur.push(comp);
        match comp {
            Component::Prefix(_) | Component::RootDir | Component::CurDir => continue,
            Component::ParentDir | Component::Normal(_) => {}
        }
        match fs::symlink_metadata(&cur) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(format!(
                    "refusing symlinked {label} directory {}",
                    cur.display()
                ));
            }
            Ok(meta) if !meta.is_dir() => {
                return Err(format!("{label} path {} is not a directory", cur.display()));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if let Err(create_err) = fs::create_dir(&cur) {
                    if create_err.kind() == std::io::ErrorKind::AlreadyExists {
                        let meta = fs::symlink_metadata(&cur).map_err(|me| {
                            format!("failed to inspect {label} dir {}: {me}", cur.display())
                        })?;
                        if meta.file_type().is_symlink() || !meta.is_dir() {
                            return Err(format!(
                                "refusing unsafe {label} directory {}",
                                cur.display()
                            ));
                        }
                    } else {
                        return Err(format!(
                            "failed to create {label} dir {}: {create_err}",
                            cur.display()
                        ));
                    }
                }
            }
            Err(e) => {
                return Err(format!(
                    "failed to inspect {label} dir {}: {e}",
                    cur.display()
                ));
            }
        }
    }
    Ok(())
}

/// Validates that `path` is a safe regular-file write target:
/// - `path` must have a file name,
/// - every parent directory component must be a real directory (creating missing ones safely),
/// - if `path` already exists, it must be a regular file and not a symlink.
pub(crate) fn validate_safe_write_target(path: &Path, label: &str) -> Result<(), String> {
    if path.file_name().is_none() {
        return Err(format!("invalid {label} output path: {}", path.display()));
    }
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        ensure_safe_dir(parent, label)?;
    }
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(format!(
            "refusing to write {label} through symlink {}",
            path.display()
        )),
        Ok(meta) if !meta.is_file() => Err(format!(
            "refusing to write {label} to non-regular path {}",
            path.display()
        )),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!(
            "failed to inspect {label} target {}: {e}",
            path.display()
        )),
    }
}

/// Allocates a unique sibling staging path in `path`'s validated parent directory.
pub(crate) fn next_staging_sibling_path(path: &Path, suffix: &str) -> PathBuf {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let stem = path
        .file_stem()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("output");
    let seq = SAFE_WRITE_SEQ.fetch_add(1, Ordering::Relaxed);
    parent.join(format!(".{stem}.tmp.{}.{seq}{suffix}", std::process::id()))
}

/// Atomically writes `bytes` to `path` after verifying neither `path` nor any parent
/// directory is a symlink or non-regular file.
pub(crate) fn write_safe_file(path: &Path, bytes: &[u8], label: &str) -> Result<(), String> {
    write_safe_file_checked(path, bytes, label, || Ok(()))
}

pub(crate) fn write_safe_file_checked(
    path: &Path,
    bytes: &[u8],
    label: &str,
    before_publish: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    validate_safe_write_target(path, label)?;
    let tmp = next_staging_sibling_path(path, ".tmp");
    // Only a successful create gives us a staging file to clean up.
    let mut f = fs::File::create_new(&tmp).map_err(|e| {
        format!(
            "failed to create {label} staging file {}: {e}",
            tmp.display()
        )
    })?;
    let write_res = (|| -> Result<(), String> {
        f.write_all(bytes).and_then(|_| f.sync_all()).map_err(|e| {
            format!(
                "failed to write {label} staging file {}: {e}",
                tmp.display()
            )
        })?;
        drop(f);
        validate_safe_write_target(path, label)?;
        before_publish()?;
        fs::rename(&tmp, path)
            .map_err(|e| format!("failed to publish {label} to {}: {e}", path.display()))
    })();
    if write_res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    write_res
}

/// The destination has already passed the ordinary safe-write checks.
/// An existing file may also be an input under another spelling.
pub(crate) fn reject_source_alias(source: &Path, output: &Path) -> Result<(), String> {
    let conflict = || {
        format!(
            "output {} aliases a DCC source {}",
            output.display(),
            source.display()
        )
    };
    if source == output {
        return Err(conflict());
    }
    if !output.try_exists().map_err(|e| e.to_string())?
        || !source.try_exists().map_err(|e| e.to_string())?
    {
        return Ok(());
    }
    #[cfg(unix)]
    let same = {
        use std::os::unix::fs::MetadataExt;
        let a = fs::metadata(source).map_err(|e| e.to_string())?;
        let b = fs::metadata(output).map_err(|e| e.to_string())?;
        a.dev() == b.dev() && a.ino() == b.ino()
    };
    #[cfg(not(unix))]
    let same = foundation::path::canonicalize(source).map_err(|e| e.to_string())?
        == foundation::path::canonicalize(output).map_err(|e| e.to_string())?;
    if same {
        return Err(conflict());
    }
    Ok(())
}

/// Reads a regular, non-symlink file up to `max_bytes`.
pub(crate) fn read_regular_file_capped(
    path: &Path,
    max_bytes: u64,
    label: &str,
) -> Result<Vec<u8>, String> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| format!("failed to inspect {label} `{}`: {e}", path.display()))?;
    if meta.file_type().is_symlink() {
        return Err(format!(
            "refusing to read symlinked {label} `{}`",
            path.display()
        ));
    }
    if !meta.is_file() {
        return Err(format!(
            "expected regular {label} file `{}`",
            path.display()
        ));
    }
    if meta.len() > max_bytes {
        return Err(format!(
            "{label} `{}` exceeds max size ({} > {max_bytes} bytes)",
            path.display(),
            meta.len()
        ));
    }
    let mut buf = Vec::new();
    fs::File::open(path)
        .map_err(|e| format!("failed to open {label} `{}`: {e}", path.display()))?
        .take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| format!("failed to read {label} `{}`: {e}", path.display()))?;
    if buf.len() as u64 > max_bytes {
        return Err(format!(
            "{label} `{}` exceeds max size (> {max_bytes} bytes)",
            path.display()
        ));
    }
    Ok(buf)
}

/// Reads a regular, non-symlink UTF-8 text file up to `max_bytes`.
pub(crate) fn read_regular_string_capped(
    path: &Path,
    max_bytes: u64,
    label: &str,
) -> Result<String, String> {
    let bytes = read_regular_file_capped(path, max_bytes, label)?;
    String::from_utf8(bytes)
        .map_err(|e| format!("{label} `{}` is not valid UTF-8: {e}", path.display()))
}

/// Named error type for all DCC stage operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DccStageError {
    Usd(String),
    Rig(String),
    Animation(String),
    Character(String),
    Persistence(String),
    InvalidInput(String),
}

impl fmt::Display for DccStageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usd(msg) => write!(f, "DCC USD stage error: {msg}"),
            Self::Rig(msg) => write!(f, "DCC rig error: {msg}"),
            Self::Animation(msg) => write!(f, "DCC animation error: {msg}"),
            Self::Character(msg) => write!(f, "DCC character asset error: {msg}"),
            Self::Persistence(msg) => write!(f, "DCC stage persistence error: {msg}"),
            Self::InvalidInput(msg) => write!(f, "DCC invalid input: {msg}"),
        }
    }
}

impl std::error::Error for DccStageError {}

// ---------------------------------------------------------------------------
// Geometry & Lookdev Handoff Types
// ---------------------------------------------------------------------------

/// Axis-aligned 3D bounding box with guaranteed finite coordinates when constructed via [`Self::from_positions`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Aabb3 {
    pub min: [f32; 3],
    pub max: [f32; 3],
}

impl Aabb3 {
    /// Computes a finite bounding box over `positions`, returning `None` if empty or any coordinate is non-finite.
    #[must_use]
    pub fn from_positions(positions: &[[f32; 3]]) -> Option<Self> {
        if positions.is_empty() {
            return None;
        }
        let mut min = [f32::INFINITY; 3];
        let mut max = [f32::NEG_INFINITY; 3];
        for p in positions {
            for c in 0..3 {
                if !p[c].is_finite() {
                    return None;
                }
                min[c] = min[c].min(p[c]);
                max[c] = max[c].max(p[c]);
            }
        }
        let aabb = Self { min, max };
        aabb.is_finite().then_some(aabb)
    }

    #[must_use]
    pub fn is_finite(&self) -> bool {
        self.min.iter().all(|v| v.is_finite())
            && self.max.iter().all(|v| v.is_finite())
            && self.min[0] <= self.max[0]
            && self.min[1] <= self.max[1]
            && self.min[2] <= self.max[2]
    }

    #[must_use]
    pub fn union(&self, other: &Self) -> Self {
        Self {
            min: [
                self.min[0].min(other.min[0]),
                self.min[1].min(other.min[1]),
                self.min[2].min(other.min[2]),
            ],
            max: [
                self.max[0].max(other.max[0]),
                self.max[1].max(other.max[1]),
                self.max[2].max(other.max[2]),
            ],
        }
    }
}

/// Lightweight PBR material description handed off from `dcc_stage` to `dcc_lookdev`.
#[derive(Debug, Clone, PartialEq)]
pub struct DccLookdevMaterial {
    pub name: String,
    pub base_color_linear: [f32; 3],
    pub roughness: f32,
    pub metallic: f32,
    pub role: Option<OpenMaterialRole>,
}

impl Default for DccLookdevMaterial {
    fn default() -> Self {
        Self {
            name: "dcc_clay_default".to_owned(),
            base_color_linear: [0.68, 0.66, 0.63],
            roughness: 0.48,
            metallic: 0.0,
            role: None,
        }
    }
}

/// Single world-space triangulated mesh handed off from `dcc_stage` to `dcc_lookdev`.
#[derive(Debug, Clone, PartialEq)]
pub struct DccStageMesh {
    pub name: String,
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    pub indices: Vec<[u32; 3]>,
    pub bounds: Aabb3,
    pub material: DccLookdevMaterial,
}

/// Origin category of a [`DccStageGeometry`] snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DccGeometrySourceKind {
    SkinnedRig,
    OpenCharacter,
    UsdStage,
    ProceduralCharacter,
}

/// Complete renderable geometry snapshot extracted from a DCC stage subject for `dcc_lookdev`.
#[derive(Debug, Clone, PartialEq)]
pub struct DccStageGeometry {
    pub label: String,
    pub source_kind: DccGeometrySourceKind,
    pub meshes: Vec<DccStageMesh>,
    pub bounds: Aabb3,
    pub total_vertices: usize,
    pub total_triangles: usize,
    pub source_path: Option<PathBuf>,
    pub pose_time_sec: Option<f64>,
}

impl DccStageGeometry {
    /// Assembles a validated [`DccStageGeometry`] from non-empty [`DccStageMesh`] entries.
    pub fn from_meshes(
        label: impl Into<String>,
        source_kind: DccGeometrySourceKind,
        meshes: Vec<DccStageMesh>,
        source_path: Option<PathBuf>,
        pose_time_sec: Option<f64>,
    ) -> Result<Self, DccStageError> {
        if meshes.is_empty() {
            return Err(DccStageError::InvalidInput(
                "DCC stage geometry requires at least one mesh".into(),
            ));
        }
        let mut bounds = meshes[0].bounds;
        let mut total_vertices = 0_usize;
        let mut total_triangles = 0_usize;
        for m in &meshes {
            if !m.bounds.is_finite() {
                return Err(DccStageError::InvalidInput(format!(
                    "mesh `{}` has non-finite bounds",
                    m.name
                )));
            }
            bounds = bounds.union(&m.bounds);
            total_vertices += m.positions.len();
            total_triangles += m.indices.len();
        }
        Ok(Self {
            label: label.into(),
            source_kind,
            meshes,
            bounds,
            total_vertices,
            total_triangles,
            source_path,
            pose_time_sec,
        })
    }
}

// ---------------------------------------------------------------------------
// OpenUSD Stage Inspection (built on GAP-01 `scene::usd_backend`)
// ---------------------------------------------------------------------------

/// Capability report for both OpenUSD backends (`PureRust` and `PixarNative`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsdBackendProbe {
    pub pure_rust: UsdBackendCapabilities,
    pub pixar_native: UsdBackendCapabilities,
    pub preferred_backend: UsdBackendKind,
}

/// Probes available OpenUSD backends (`PureRust` and optional GAP-01 `PixarNative` bridge).
#[must_use]
pub fn probe_usd_backends() -> UsdBackendProbe {
    let pure_rust = PureRustUsdBackend::new(true).capabilities();
    let pixar_native = PixarNativeUsdBackend::new(true).capabilities();
    let preferred_backend = if pixar_native.available {
        UsdBackendKind::PixarNative
    } else {
        UsdBackendKind::PureRust
    };
    UsdBackendProbe {
        pure_rust,
        pixar_native,
        preferred_backend,
    }
}

/// Concise summary of a composed prim inside an inspected OpenUSD stage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsdStagePrimSummary {
    pub path: String,
    pub name: String,
    pub parent_path: Option<String>,
    pub type_name: String,
    pub visible: bool,
    pub is_instance: bool,
}

/// Complete stage-level inspection summary returned by [`inspect_usd_stage`].
#[derive(Debug, Clone, PartialEq)]
pub struct UsdStageInspection {
    pub path: PathBuf,
    pub active_backend: UsdBackendKind,
    pub native_provisioned: bool,
    pub fallback_used: bool,
    pub selection_reason: String,
    pub capability_notice: Option<String>,
    pub root_layer_id: String,
    pub default_prim: Option<String>,
    pub up_axis: Option<String>,
    pub meters_per_unit: Option<f64>,
    pub start_time_code: Option<f64>,
    pub end_time_code: Option<f64>,
    pub time_codes_per_second: Option<f64>,
    pub composition_errors: Vec<String>,
    pub prims: Vec<UsdStagePrimSummary>,
    pub mesh_count: usize,
    pub camera_count: usize,
    pub light_count: usize,
    pub material_count: usize,
    pub skeleton_count: usize,
    pub total_vertices: usize,
    pub total_triangles: usize,
    pub bounds: Option<Aabb3>,
}

/// Inspects an OpenUSD stage (`.usd`, `.usda`, `.usdc`, `.usdz`) via `scene::usd_backend`.
///
/// When `preferred_backend` is `None`, prefers `UsdBackendKind::PixarNative` when GAP-01's
/// native bridge is staged and gracefully falls back to `UsdBackendKind::PureRust` otherwise.
pub fn inspect_usd_stage(
    path: &Path,
    preferred_backend: Option<UsdBackendKind>,
    time_code: Option<f64>,
) -> Result<UsdStageInspection, DccStageError> {
    let (scene, decision) = load_usd_scene_graceful(path, preferred_backend, time_code)?;
    Ok(summarize_usd_scene(path, &scene, &decision))
}

/// Inspects an OpenUSD stage and extracts world-space triangulated [`DccStageGeometry`].
pub fn load_usd_stage_with_geometry(
    path: &Path,
    preferred_backend: Option<UsdBackendKind>,
    time_code: Option<f64>,
) -> Result<(UsdStageInspection, DccStageGeometry), DccStageError> {
    let (scene, decision) = load_usd_scene_graceful(path, preferred_backend, time_code)?;
    let inspection = summarize_usd_scene(path, &scene, &decision);
    let geometry = extract_usd_geometry(&scene, Some(path))?;
    Ok((inspection, geometry))
}

/// Inspects an OpenUSD stage with an explicit [`UsdSelectionPolicy`] and [`UsdWorkloadHints`].
pub fn inspect_usd_stage_with_policy(
    path: &Path,
    options: &UsdLoadOptions,
    policy: &UsdSelectionPolicy,
    hints: &UsdWorkloadHints,
) -> Result<(UsdStageInspection, UsdRenderScene), DccStageError> {
    let selector = UsdBackendSelector::new(policy.clone());
    let (scene, decision) = selector
        .load_render_scene(path, options, hints)
        .map_err(|e| DccStageError::Usd(format!("failed to load `{}`: {e}", path.display())))?;
    let inspection = summarize_usd_scene(path, &scene, &decision);
    Ok((inspection, scene))
}

fn load_usd_scene_graceful(
    path: &Path,
    preferred_backend: Option<UsdBackendKind>,
    time_code: Option<f64>,
) -> Result<(UsdRenderScene, UsdSelectionDecision), DccStageError> {
    if let Some(tc) = time_code
        && !tc.is_finite()
    {
        return Err(DccStageError::InvalidInput(
            "USD time_code must be finite".into(),
        ));
    }
    let options = UsdLoadOptions {
        time_code,
        ..UsdLoadOptions::default()
    };
    let forced_backend = match preferred_backend {
        Some(kind) => Some(kind),
        None => Some(UsdBackendKind::PixarNative),
    };
    let policy = UsdSelectionPolicy {
        forced_backend,
        allow_fallback_to_pure_rust: true,
        extract_skel_time_samples: true,
        ..UsdSelectionPolicy::default()
    };
    let selector = UsdBackendSelector::new(policy);
    let hints = UsdWorkloadHints::default();
    match selector.load_render_scene(path, &options, &hints) {
        Ok(res) => Ok(res),
        Err(UsdBackendError::NotProvisioned(notice)) => {
            let scene = PureRustUsdBackend::new(true)
                .load_render_scene(path, &options)
                .map_err(|e| {
                    DccStageError::Usd(format!(
                        "PureRust fallback failed for `{}`: {e}",
                        path.display()
                    ))
                })?;
            let decision = UsdSelectionDecision {
                chosen: UsdBackendKind::PureRust,
                native_provisioned: false,
                fallback_used: true,
                reason: "graceful fallback to PureRust after PixarNative NotProvisioned".to_owned(),
                capability_notice: Some(notice),
            };
            Ok((scene, decision))
        }
        Err(err) => Err(DccStageError::Usd(format!(
            "failed to load USD stage `{}`: {err}",
            path.display()
        ))),
    }
}

fn summarize_usd_scene(
    path: &Path,
    scene: &UsdRenderScene,
    decision: &UsdSelectionDecision,
) -> UsdStageInspection {
    let prims = scene
        .prims
        .iter()
        .map(|p| UsdStagePrimSummary {
            path: p.path.clone(),
            name: p.name.clone(),
            parent_path: p.parent_path.clone(),
            type_name: p.type_name.clone(),
            visible: p.visible,
            is_instance: p.is_instance,
        })
        .collect();
    let bounds = compute_usd_scene_bounds(scene);
    UsdStageInspection {
        path: path.to_path_buf(),
        active_backend: scene.backend,
        native_provisioned: decision.native_provisioned,
        fallback_used: decision.fallback_used,
        selection_reason: decision.reason.clone(),
        capability_notice: decision.capability_notice.clone(),
        root_layer_id: scene.metrics.root_layer_id.clone(),
        default_prim: scene.metrics.default_prim.clone(),
        up_axis: scene.metrics.up_axis.clone(),
        meters_per_unit: scene.metrics.meters_per_unit,
        start_time_code: scene.metrics.start_time_code,
        end_time_code: scene.metrics.end_time_code,
        time_codes_per_second: scene.metrics.time_codes_per_second,
        composition_errors: scene.metrics.composition_errors.clone(),
        prims,
        mesh_count: scene.meshes.len(),
        camera_count: scene.cameras.len(),
        light_count: scene.lights.len(),
        material_count: scene.materials.len(),
        skeleton_count: scene.skeletons.len(),
        total_vertices: scene.total_vertex_count(),
        total_triangles: scene.total_triangle_count(),
        bounds,
    }
}

fn compute_usd_scene_bounds(scene: &UsdRenderScene) -> Option<Aabb3> {
    let mut combined: Option<Aabb3> = None;
    for mesh in &scene.meshes {
        let world_pts: Vec<[f32; 3]> = mesh
            .points
            .iter()
            .map(|&p| transform_point_f64(&mesh.world_transform_f64, p))
            .collect();
        if let Some(b) = Aabb3::from_positions(&world_pts) {
            combined = Some(match combined {
                Some(acc) => acc.union(&b),
                None => b,
            });
        }
    }
    combined
}

/// Converts all visible triangulated meshes in a [`UsdRenderScene`] into a [`DccStageGeometry`].
pub fn extract_usd_geometry(
    scene: &UsdRenderScene,
    source_path: Option<&Path>,
) -> Result<DccStageGeometry, DccStageError> {
    let mut mat_lookup: BTreeMap<&str, DccLookdevMaterial> = BTreeMap::new();
    for mat in &scene.materials {
        let mut lookdev_mat = DccLookdevMaterial {
            name: mat.path.clone(),
            ..DccLookdevMaterial::default()
        };
        if let Some(ps) = &mat.preview_surface {
            if let Some(&rgb) = ps.diffuse_color.value() {
                lookdev_mat.base_color_linear = rgb;
            }
            if let Some(&r) = ps.roughness.value() {
                lookdev_mat.roughness = r.clamp(0.02, 1.0);
            }
            if let Some(&m) = ps.metallic.value() {
                lookdev_mat.metallic = m.clamp(0.0, 1.0);
            }
        }
        mat_lookup.insert(mat.path.as_str(), lookdev_mat);
    }

    let mut meshes = Vec::new();
    for usd_mesh in &scene.meshes {
        if !usd_mesh.visible || usd_mesh.points.is_empty() || usd_mesh.triangle_indices.len() < 3 {
            continue;
        }
        let positions: Vec<[f32; 3]> = usd_mesh
            .points
            .iter()
            .map(|&p| transform_point_f64(&usd_mesh.world_transform_f64, p))
            .collect();
        let indices: Vec<[u32; 3]> = usd_mesh
            .triangle_indices
            .as_chunks::<3>()
            .0
            .iter()
            .filter_map(|&[a, b, c]| {
                if (a as usize) < positions.len()
                    && (b as usize) < positions.len()
                    && (c as usize) < positions.len()
                {
                    Some([a, b, c])
                } else {
                    None
                }
            })
            .collect();
        if indices.is_empty() {
            continue;
        }
        let normals = if usd_mesh.normals.len() == positions.len() {
            usd_mesh
                .normals
                .iter()
                .map(|&n| transform_normal_f64(&usd_mesh.world_transform_f64, n))
                .collect()
        } else {
            compute_vertex_normals(&positions, &indices)
        };
        let uvs = if usd_mesh.st_uvs.len() == positions.len() {
            usd_mesh.st_uvs.clone()
        } else {
            vec![[0.0, 0.0]; positions.len()]
        };
        let bounds = Aabb3::from_positions(&positions).ok_or_else(|| {
            DccStageError::Usd(format!(
                "USD mesh `{}` has non-finite points",
                usd_mesh.path
            ))
        })?;
        let material = usd_mesh
            .material_path
            .as_deref()
            .and_then(|p| mat_lookup.get(p).cloned())
            .unwrap_or_else(|| DccLookdevMaterial {
                name: format!("{}_mat", usd_mesh.path),
                ..DccLookdevMaterial::default()
            });
        meshes.push(DccStageMesh {
            name: usd_mesh.path.clone(),
            positions,
            normals,
            uvs,
            indices,
            bounds,
            material,
        });
    }

    if meshes.is_empty() {
        return Err(DccStageError::Usd(
            "USD stage contains no visible triangulated meshes".into(),
        ));
    }

    let label = source_path
        .and_then(|p| p.file_stem().and_then(|s| s.to_str()))
        .map(str::to_owned)
        .unwrap_or_else(|| scene.metrics.root_layer_id.clone());

    DccStageGeometry::from_meshes(
        label,
        DccGeometrySourceKind::UsdStage,
        meshes,
        source_path.map(Path::to_path_buf),
        None,
    )
}

// ---------------------------------------------------------------------------
// RigProject / WalkClip / rigged_biped.gltf + IK Scrubbing + DQS Skinning
// ---------------------------------------------------------------------------

/// Bind-pose triangulated mesh with 4-bone DQS skinning weights.
#[derive(Debug, Clone, PartialEq)]
pub struct RigRestMesh {
    pub positions: Vec<RigVec3>,
    pub normals: Vec<RigVec3>,
    pub uvs: Vec<[f32; 2]>,
    pub indices: Vec<[u32; 3]>,
    pub skin_indices: Vec<[usize; 4]>,
    pub skin_weights: Vec<[f64; 4]>,
}

/// Explicit 2-bone IK effector override serialized in [`DccStageState`].
#[derive(Debug, Clone, PartialEq)]
pub struct DccIkTarget {
    pub effector: String,
    pub target: [f64; 3],
    pub pole: [f64; 3],
    pub enabled: bool,
}

/// Slope-aware bipedal foot IK settings applied via `animation_core::ik::apply_foot_ik`.
#[derive(Debug, Clone, PartialEq)]
pub struct DccFootIkSettings {
    pub enabled: bool,
    pub slope_deg: f64,
    pub sole_offset: f64,
}

impl Default for DccFootIkSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            slope_deg: 0.0,
            sole_offset: 0.0,
        }
    }
}

/// Diagnostic report produced by IK evaluation during pose scrubbing.
#[derive(Debug, Clone, PartialEq)]
pub struct DccIkReport {
    pub max_ground_error: f64,
    pub max_stance_slip: f64,
    pub pelvis_offset_y: f64,
    pub left_foot_pos: Option<[f32; 3]>,
    pub right_foot_pos: Option<[f32; 3]>,
    pub solved_targets: usize,
}

/// Evaluated skeletal pose and DQS-deformed mesh at a specific clip timestamp.
#[derive(Debug, Clone, PartialEq)]
pub struct SkinnedPoseSample {
    pub time_sec: f64,
    pub clip_name: String,
    pub bone_names: Vec<String>,
    pub bone_world_positions: Vec<[f32; 3]>,
    pub skinned_positions: Vec<[f32; 3]>,
    pub skinned_normals: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    pub indices: Vec<[u32; 3]>,
    pub bounds: Aabb3,
    pub ik_report: Option<DccIkReport>,
}

impl SkinnedPoseSample {
    /// Converts this posed & DQS-skinned mesh into a [`DccStageGeometry`] for `dcc_lookdev`.
    pub fn to_stage_geometry(
        &self,
        label: impl Into<String>,
        source_path: Option<PathBuf>,
    ) -> Result<DccStageGeometry, DccStageError> {
        let label_str = label.into();
        let mesh = DccStageMesh {
            name: format!("{label_str}_skinned"),
            positions: self.skinned_positions.clone(),
            normals: self.skinned_normals.clone(),
            uvs: self.uvs.clone(),
            indices: self.indices.clone(),
            bounds: self.bounds,
            material: DccLookdevMaterial {
                name: "biped_skin_lookdev".to_owned(),
                base_color_linear: [0.76, 0.62, 0.54],
                roughness: 0.44,
                metallic: 0.0,
                role: Some(OpenMaterialRole::Skin),
            },
        };
        DccStageGeometry::from_meshes(
            label_str,
            DccGeometrySourceKind::SkinnedRig,
            vec![mesh],
            source_path,
            Some(self.time_sec),
        )
    }

    /// Maximum Euclidean vertex displacement compared against `other` (in meters).
    #[must_use]
    pub fn max_vertex_delta(&self, other: &Self) -> f32 {
        self.skinned_positions
            .iter()
            .zip(other.skinned_positions.iter())
            .map(|(a, b)| {
                let dx = a[0] - b[0];
                let dy = a[1] - b[1];
                let dz = a[2] - b[2];
                (dx * dx + dy * dy + dz * dz).sqrt()
            })
            .fold(0.0_f32, f32::max)
    }
}

/// Loaded rigged glTF character (`animation_core::gltf_import::ImportedCharacter`) with
/// a triangulated bind-pose mesh ready for `animation_core::ik` + `rigging_tools::deform_dqs`.
#[derive(Debug, Clone, PartialEq)]
pub struct DccGltfRigAsset {
    pub source_path: Option<PathBuf>,
    pub imported: ImportedCharacter,
    pub rest_world: Vec<WorldPose>,
    pub rest_world_inverse: Vec<WorldPose>,
    pub rest_mesh: RigRestMesh,
}

impl DccGltfRigAsset {
    /// Names of all animation clips imported from the glTF file.
    #[must_use]
    pub fn clip_names(&self) -> Vec<String> {
        self.imported.clips.iter().map(|c| c.name.clone()).collect()
    }
}

/// Builds the default 14-bone biped [`RigProject`] paired with a watertight triangulated capsule mesh.
pub fn default_biped_rig_project(
    period_sec: f64,
) -> Result<(RigProject, RigRestMesh), DccStageError> {
    if !period_sec.is_finite() || period_sec <= 0.0 {
        return Err(DccStageError::InvalidInput(
            "walk clip period must be finite and positive".into(),
        ));
    }
    let skeleton = default_biped_skeleton();
    let (rest_mesh, weights) = build_skeleton_capsule_mesh(&skeleton)?;
    let clip = WalkClip::authored_biped_walk(period_sec);
    let project = RigProject {
        skeleton,
        weights,
        clip,
    };
    Ok((project, rest_mesh))
}

/// Saves a [`RigProject`] to disk using its canonical deterministic format (`RIGPROJ_V1`).
#[cfg(test)]
fn save_rig_project_file(project: &RigProject, path: &Path) -> Result<(), DccStageError> {
    write_safe_file(
        path,
        project.to_canonical_string().as_bytes(),
        "rig project",
    )
    .map_err(DccStageError::Persistence)
}

/// Loads a [`RigProject`] from disk and rebuilds a compatible bind-pose [`RigRestMesh`].
pub fn load_rig_project_file(path: &Path) -> Result<(RigProject, RigRestMesh), DccStageError> {
    let raw = read_regular_string_capped(path, MAX_RIG_PROJECT_BYTES, "rig project")
        .map_err(DccStageError::Rig)?;
    let project = RigProject::from_canonical_string(&raw)
        .map_err(|e| DccStageError::Rig(format!("failed to parse `{}`: {e}", path.display())))?;
    let (mut rest_mesh, _) = build_skeleton_capsule_mesh(&project.skeleton)?;
    // If the saved weight table matches the generated capsule mesh vertex count, preserve its weights.
    if project.weights.vertex_count == rest_mesh.positions.len() {
        let (idxs, ws) = sparse_table_to_dqs_4(&project.weights)?;
        rest_mesh.skin_indices = idxs;
        rest_mesh.skin_weights = ws;
    }
    Ok((project, rest_mesh))
}

/// Loads a rigged glTF 2.0 character file (e.g. `rigged_biped.gltf`) via `animation_core::gltf_import`.
pub fn load_rigged_gltf(path: &Path) -> Result<DccGltfRigAsset, DccStageError> {
    let (_, asset) = read_gltf_source(path, SourceContext::default())?;
    asset.ok_or_else(|| DccStageError::Animation("missing glTF rig".into()))
}

fn read_gltf_source(
    path: &Path,
    context: SourceContext<'_>,
) -> Result<(StageReferences, Option<DccGltfRigAsset>), DccStageError> {
    // Preserve the grant preflight for the implicit companion before opening
    // the JSON. Explicit URIs are checked separately when encountered.
    if let Some(policy) = context.policy {
        policy
            .check(&path.with_extension("bin"))
            .map_err(DccStageError::Animation)?;
    }
    StageReferences::load(Subject::Rig, path, context, |references| {
        let text = read_regular_string_capped(path, MAX_GLTF_JSON_BYTES, "glTF")
            .map_err(DccStageError::Animation)?;
        let document = rig_document(&text)?;
        let mut buffer = None;
        for entry in array(&document, "buffers") {
            let declared = match entry.get("uri") {
                Some(JsonValue::String(uri)) if uri.starts_with("data:") => continue,
                Some(JsonValue::String(uri)) => sibling_uri(path, uri)?,
                Some(_) => return Err(DccStageError::Animation("invalid buffer URI".into())),
                None => path.with_extension("bin"),
            };
            // animation_core's skeletal reader takes one external buffer.
            if buffer.as_ref().is_some_and(|prior| prior != &declared) {
                return Err(DccStageError::Animation(
                    "cannot bind several different external buffers to one rig".into(),
                ));
            }
            buffer = Some(declared);
        }
        let bytes = if let Some(buffer) = buffer {
            references.record(&buffer, "buffer", context)?;
            references.require()?;
            read_regular_file_capped(&buffer, MAX_GLTF_BIN_BYTES, "glTF buffer")
                .map_err(DccStageError::Animation)?
        } else {
            Vec::new()
        };
        for image in array(&document, "images") {
            references.image(image.get("uri").and_then(JsonValue::as_str), context)?;
        }
        import_rig_proxy(&text, &bytes, Some(path.to_owned()))
    })
}

fn array<'a>(document: &'a JsonValue, key: &str) -> &'a [JsonValue] {
    document
        .get(key)
        .and_then(JsonValue::as_array)
        .unwrap_or_default()
}

// Only the skeleton is imported. Reject dangling skin/node references before
// that projection can silently turn a malformed subject into a valid capsule.
fn rig_document(text: &str) -> Result<JsonValue, DccStageError> {
    let document = foundation::json::parse_json(text)
        .map_err(|e| DccStageError::Animation(format!("invalid glTF JSON: {e}")))?;
    let nodes = array(&document, "nodes");
    let skins = array(&document, "skins");
    let valid_node = |index: &JsonValue| index.as_u64().is_some_and(|i| i < nodes.len() as u64);
    for node in nodes {
        if node
            .get("skin")
            .is_some_and(|s| s.as_u64().is_none_or(|i| i >= skins.len() as u64))
        {
            return Err(DccStageError::Animation(
                "invalid node skin reference".into(),
            ));
        }
        if !array(node, "children").iter().all(valid_node) {
            return Err(DccStageError::Animation(
                "invalid child node reference".into(),
            ));
        }
        for (field, length) in [("translation", 3), ("rotation", 4), ("scale", 3)] {
            if node.get(field).is_some() && array(node, field).len() != length {
                return Err(DccStageError::Animation(format!(
                    "invalid {field} in rig node"
                )));
            }
        }
    }
    for skin in skins {
        let joints = array(skin, "joints");
        let mut seen = std::collections::BTreeSet::new();
        if joints.is_empty()
            || !joints
                .iter()
                .all(|index| valid_node(index) && seen.insert(index.as_u64()))
            || skin.get("skeleton").is_some_and(|index| !valid_node(index))
        {
            return Err(DccStageError::Animation(
                "invalid skin joint reference".into(),
            ));
        }
    }
    Ok(document)
}

/// Parses rigged glTF 2.0 JSON text and builds a triangulated bind-pose mesh for DQS skinning.
pub fn parse_rigged_gltf(
    gltf_text: &str,
    external_bin: &[u8],
    source_path: Option<PathBuf>,
) -> Result<DccGltfRigAsset, DccStageError> {
    rig_document(gltf_text)?;
    import_rig_proxy(gltf_text, external_bin, source_path)
}

fn import_rig_proxy(
    gltf_text: &str,
    external_bin: &[u8],
    source_path: Option<PathBuf>,
) -> Result<DccGltfRigAsset, DccStageError> {
    let imported = import_rigged_gltf(gltf_text, external_bin)
        .map_err(|e| DccStageError::Animation(format!("import_rigged_gltf failed: {e}")))?;
    let rest_pose = imported.skeleton.rest_pose();
    let rest_mats = imported
        .skeleton
        .compute_world_transforms(&rest_pose)
        .map_err(|e| DccStageError::Animation(format!("rest world transforms failed: {e}")))?;
    // A capsule uses its own inverse rest transforms. Check the authored
    // skin first so that generating the proxy cannot mask a singular bind.
    for (joint, rest) in imported.skeleton.joints.iter().zip(&rest_mats) {
        joint
            .inverse_bind
            .inverse()
            .and_then(|_| rest.inverse())
            .map_err(|e| {
                DccStageError::Animation(format!("invalid bind for {}: {e}", joint.name))
            })?;
    }
    let rest_world: Vec<WorldPose> = rest_mats
        .iter()
        .copied()
        .map(anim_mat4_to_world_pose)
        .collect();
    let rest_world_inverse = invert_world_poses(&rest_world);

    let rig_skel = anim_skeleton_to_rig_skeleton(&imported.skeleton, &rest_world);
    let (rest_mesh, _) = build_skeleton_capsule_mesh(&rig_skel)?;

    Ok(DccGltfRigAsset {
        source_path,
        imported,
        rest_world,
        rest_world_inverse,
        rest_mesh,
    })
}

/// Scrubs a [`RigProject`] + [`WalkClip`] at `time_sec`, applies optional `animation_core::ik`
/// 2-bone overrides, and runs `rigging_tools::deform_dqs` to produce skinned positions & finite AABB.
pub fn scrub_rig_project_pose(
    project: &RigProject,
    rest_mesh: &RigRestMesh,
    time_sec: f64,
    ik_targets: &[DccIkTarget],
) -> Result<SkinnedPoseSample, DccStageError> {
    if !time_sec.is_finite() {
        return Err(DccStageError::InvalidInput(
            "scrub time_sec must be finite".into(),
        ));
    }
    let (mut locals, _) = evaluate_walk_pose(&project.skeleton, &project.clip, time_sec, 0.0)
        .map_err(|e| DccStageError::Rig(format!("evaluate_walk_pose failed: {e}")))?;

    let mut solved_targets = 0_usize;
    for target in ik_targets.iter().filter(|t| t.enabled) {
        if apply_two_bone_ik_on_rig(&project.skeleton, &mut locals, target)? {
            solved_targets += 1;
        }
    }

    let rest_locals = project.skeleton.rest_local_poses();
    let rest_world = project
        .skeleton
        .eval_world_poses(&rest_locals)
        .map_err(|e| DccStageError::Rig(format!("rest pose eval failed: {e}")))?;
    let rest_world_inverse = invert_world_poses(&rest_world);
    let curr_world = project
        .skeleton
        .eval_world_poses(&locals)
        .map_err(|e| DccStageError::Rig(format!("current pose eval failed: {e}")))?;

    let (deformed_pos, deformed_nrm) = deform_dqs(
        &rest_mesh.positions,
        &rest_mesh.normals,
        &curr_world,
        &rest_world_inverse,
        &rest_mesh.skin_indices,
        &rest_mesh.skin_weights,
    )
    .map_err(|e| DccStageError::Rig(format!("deform_dqs failed: {e}")))?;

    let skinned_positions: Vec<[f32; 3]> = deformed_pos
        .iter()
        .map(|v| [v.x as f32, v.y as f32, v.z as f32])
        .collect();
    let skinned_normals: Vec<[f32; 3]> = deformed_nrm
        .iter()
        .map(|n| [n.x as f32, n.y as f32, n.z as f32])
        .collect();
    let bounds = Aabb3::from_positions(&skinned_positions).ok_or_else(|| {
        DccStageError::Rig("DQS deformation produced non-finite vertex positions".into())
    })?;

    let bone_names: Vec<String> = project
        .skeleton
        .bones
        .iter()
        .map(|b| b.name.clone())
        .collect();
    let bone_world_positions: Vec<[f32; 3]> = curr_world
        .iter()
        .map(|w| [w.pos.x as f32, w.pos.y as f32, w.pos.z as f32])
        .collect();
    let left_foot_pos = project
        .skeleton
        .bone_index("foot_l")
        .and_then(|i| bone_world_positions.get(i).copied());
    let right_foot_pos = project
        .skeleton
        .bone_index("foot_r")
        .and_then(|i| bone_world_positions.get(i).copied());

    Ok(SkinnedPoseSample {
        time_sec,
        clip_name: "biped_walk".to_owned(),
        bone_names,
        bone_world_positions,
        skinned_positions,
        skinned_normals,
        uvs: rest_mesh.uvs.clone(),
        indices: rest_mesh.indices.clone(),
        bounds,
        ik_report: Some(DccIkReport {
            max_ground_error: 0.0,
            max_stance_slip: 0.0,
            pelvis_offset_y: 0.0,
            left_foot_pos,
            right_foot_pos,
            solved_targets,
        }),
    })
}

/// Scrubs a loaded [`DccGltfRigAsset`] (e.g. `rigged_biped.gltf`) at `time_sec`, applies
/// `animation_core::ik::apply_foot_ik` + optional 2-bone IK targets, and deforms the mesh via `deform_dqs`.
pub fn scrub_gltf_rig_pose(
    asset: &DccGltfRigAsset,
    clip_name: Option<&str>,
    time_sec: f64,
    foot_ik: Option<&DccFootIkSettings>,
    ik_targets: &[DccIkTarget],
) -> Result<SkinnedPoseSample, DccStageError> {
    if !time_sec.is_finite() {
        return Err(DccStageError::InvalidInput(
            "scrub time_sec must be finite".into(),
        ));
    }
    let skel = &asset.imported.skeleton;
    let (resolved_clip_name, mut pose, clip_duration) = if asset.imported.clips.is_empty() {
        ("rest".to_owned(), skel.rest_pose(), 1.0)
    } else {
        let clip = match clip_name {
            Some(name) => asset
                .imported
                .clips
                .iter()
                .find(|c| c.name == name)
                .ok_or_else(|| {
                    DccStageError::Animation(format!("clip `{name}` not found in loaded rig"))
                })?,
            None => &asset.imported.clips[0],
        };
        (
            clip.name.clone(),
            clip.sample(skel, time_sec, true),
            clip.duration.max(1e-6),
        )
    };

    let mut ik_report = DccIkReport {
        max_ground_error: 0.0,
        max_stance_slip: 0.0,
        pelvis_offset_y: 0.0,
        left_foot_pos: None,
        right_foot_pos: None,
        solved_targets: 0,
    };

    if let Some(fik) = foot_ik
        && fik.enabled
        && let Some(biped_cfg) = find_biped_foot_config(skel, fik.sole_offset)
    {
        let phase = (time_sec.rem_euclid(clip_duration)) / clip_duration;
        let left_stance = phase >= 0.5;
        let right_stance = !left_stance;
        let terrain = SlopeTerrain {
            slope_deg: if fik.slope_deg.is_finite() {
                fik.slope_deg
            } else {
                0.0
            },
        };
        let mut stance_lock = StanceLock::default();
        let rep = apply_foot_ik(
            skel,
            &mut pose,
            &terrain,
            biped_cfg,
            left_stance,
            right_stance,
            &mut stance_lock,
        )
        .map_err(|e| DccStageError::Animation(format!("apply_foot_ik failed: {e}")))?;
        ik_report.max_ground_error = rep.max_ground_error;
        ik_report.max_stance_slip = rep.max_stance_slip;
        ik_report.pelvis_offset_y = rep.pelvis_offset_y;
    }

    for target in ik_targets.iter().filter(|t| t.enabled) {
        if apply_two_bone_ik_on_anim_pose(skel, &mut pose, target)? {
            ik_report.solved_targets += 1;
        }
    }

    let curr_mats = skel
        .compute_world_transforms(&pose)
        .map_err(|e| DccStageError::Animation(format!("compute_world_transforms failed: {e}")))?;
    let curr_world: Vec<WorldPose> = curr_mats
        .iter()
        .copied()
        .map(anim_mat4_to_world_pose)
        .collect();

    let (deformed_pos, deformed_nrm) = deform_dqs(
        &asset.rest_mesh.positions,
        &asset.rest_mesh.normals,
        &curr_world,
        &asset.rest_world_inverse,
        &asset.rest_mesh.skin_indices,
        &asset.rest_mesh.skin_weights,
    )
    .map_err(|e| DccStageError::Rig(format!("deform_dqs on glTF rig failed: {e}")))?;

    let skinned_positions: Vec<[f32; 3]> = deformed_pos
        .iter()
        .map(|v| [v.x as f32, v.y as f32, v.z as f32])
        .collect();
    let skinned_normals: Vec<[f32; 3]> = deformed_nrm
        .iter()
        .map(|n| [n.x as f32, n.y as f32, n.z as f32])
        .collect();
    let bounds = Aabb3::from_positions(&skinned_positions).ok_or_else(|| {
        DccStageError::Rig("DQS deformation on glTF rig produced non-finite bounds".into())
    })?;

    let bone_names: Vec<String> = skel.joints.iter().map(|j| j.name.clone()).collect();
    let bone_world_positions: Vec<[f32; 3]> = curr_world
        .iter()
        .map(|w| [w.pos.x as f32, w.pos.y as f32, w.pos.z as f32])
        .collect();
    ik_report.left_foot_pos = skel
        .joint_index("foot_l")
        .and_then(|i| bone_world_positions.get(i).copied());
    ik_report.right_foot_pos = skel
        .joint_index("foot_r")
        .and_then(|i| bone_world_positions.get(i).copied());

    Ok(SkinnedPoseSample {
        time_sec,
        clip_name: resolved_clip_name,
        bone_names,
        bone_world_positions,
        skinned_positions,
        skinned_normals,
        uvs: asset.rest_mesh.uvs.clone(),
        indices: asset.rest_mesh.indices.clone(),
        bounds,
        ik_report: Some(ik_report),
    })
}

fn find_biped_foot_config(skel: &AnimSkeleton, sole_offset: f64) -> Option<BipedFootConfig> {
    Some(BipedFootConfig {
        pelvis_joint: skel.joint_index("pelvis")?,
        left: LegChain {
            hip: skel.joint_index("thigh_l")?,
            knee: skel.joint_index("shin_l")?,
            ankle: skel.joint_index("foot_l")?,
        },
        right: LegChain {
            hip: skel.joint_index("thigh_r")?,
            knee: skel.joint_index("shin_r")?,
            ankle: skel.joint_index("foot_r")?,
        },
        sole_offset: if sole_offset.is_finite() {
            sole_offset
        } else {
            0.0
        },
    })
}

fn apply_two_bone_ik_on_rig(
    skel: &RigSkeleton,
    locals: &mut [LocalPose],
    target: &DccIkTarget,
) -> Result<bool, DccStageError> {
    let Some(end_idx) = skel.bone_index(&target.effector) else {
        return Ok(false);
    };
    let Some(mid_idx) = skel.bones[end_idx].parent else {
        return Ok(false);
    };
    let Some(root_idx) = skel.bones[mid_idx].parent else {
        return Ok(false);
    };

    let world = skel
        .eval_world_poses(locals)
        .map_err(|e| DccStageError::Rig(format!("IK pre-eval failed: {e}")))?;
    let sol = solve_two_bone_ik(
        world[root_idx].pos,
        world[mid_idx].pos,
        world[end_idx].pos,
        RigVec3::new(target.target[0], target.target[1], target.target[2]),
        RigVec3::new(target.pole[0], target.pole[1], target.pole[2]),
    )
    .map_err(|e| DccStageError::Animation(format!("solve_two_bone_ik failed: {e}")))?;

    let cur_upper = (world[mid_idx].pos - world[root_idx].pos)
        .try_normalize(1e-12)
        .unwrap_or(RigVec3::new(0.0, -1.0, 0.0));
    let delta_upper = quat_from_to(cur_upper, sol.upper_dir);
    let root_parent_rot = skel.bones[root_idx]
        .parent
        .map_or(RigQuat::IDENTITY, |p| world[p].rot);
    let new_root_world = (delta_upper * world[root_idx].rot)
        .try_normalize(1e-12)
        .unwrap_or(RigQuat::IDENTITY);
    locals[root_idx].rot = (root_parent_rot.conjugate() * new_root_world)
        .try_normalize(1e-12)
        .unwrap_or(RigQuat::IDENTITY);

    let world_after_upper = skel
        .eval_world_poses(locals)
        .map_err(|e| DccStageError::Rig(format!("IK mid-eval failed: {e}")))?;
    let cur_lower = (world_after_upper[end_idx].pos - world_after_upper[mid_idx].pos)
        .try_normalize(1e-12)
        .unwrap_or(RigVec3::new(0.0, -1.0, 0.0));
    let delta_lower = quat_from_to(cur_lower, sol.lower_dir);
    let new_mid_world = (delta_lower * world_after_upper[mid_idx].rot)
        .try_normalize(1e-12)
        .unwrap_or(RigQuat::IDENTITY);
    locals[mid_idx].rot = (world_after_upper[root_idx].rot.conjugate() * new_mid_world)
        .try_normalize(1e-12)
        .unwrap_or(RigQuat::IDENTITY);

    Ok(true)
}

fn apply_two_bone_ik_on_anim_pose(
    skel: &AnimSkeleton,
    pose: &mut AnimPose,
    target: &DccIkTarget,
) -> Result<bool, DccStageError> {
    let Some(end_idx) = skel.joint_index(&target.effector) else {
        return Ok(false);
    };
    let Some(mid_idx) = skel.joints[end_idx].parent else {
        return Ok(false);
    };
    let Some(root_idx) = skel.joints[mid_idx].parent else {
        return Ok(false);
    };

    let world = skel
        .compute_world_transforms(pose)
        .map_err(|e| DccStageError::Animation(format!("IK pre-eval failed: {e}")))?;
    let sol = solve_two_bone_ik(
        world[root_idx].translation(),
        world[mid_idx].translation(),
        world[end_idx].translation(),
        RigVec3::new(target.target[0], target.target[1], target.target[2]),
        RigVec3::new(target.pole[0], target.pole[1], target.pole[2]),
    )
    .map_err(|e| DccStageError::Animation(format!("solve_two_bone_ik failed: {e}")))?;

    let rest_upper_dir = skel.joints[mid_idx]
        .rest
        .translation
        .try_normalize(1e-12)
        .unwrap_or(RigVec3::new(0.0, -1.0, 0.0));
    let rest_lower_dir = skel.joints[end_idx]
        .rest
        .translation
        .try_normalize(1e-12)
        .unwrap_or(RigVec3::new(0.0, -1.0, 0.0));

    let root_parent_rot = match skel.joints[root_idx].parent {
        Some(p) => world[p].to_rotation_quat(),
        None => AnimQuat::IDENTITY,
    };
    let target_upper_local = root_parent_rot.conjugate().rotate_vec3(sol.upper_dir);
    pose.locals[root_idx].rotation =
        AnimQuat::from_rotation_arc(rest_upper_dir, target_upper_local);

    let new_root_world_rot = (root_parent_rot * pose.locals[root_idx].rotation).normalized();
    let target_lower_local = new_root_world_rot.conjugate().rotate_vec3(sol.lower_dir);
    pose.locals[mid_idx].rotation = AnimQuat::from_rotation_arc(rest_lower_dir, target_lower_local);

    Ok(true)
}

fn anim_mat4_to_world_pose(mat: AnimMat4) -> WorldPose {
    WorldPose {
        pos: mat.translation(),
        rot: mat.to_rotation_quat().0,
    }
}

fn anim_skeleton_to_rig_skeleton(skel: &AnimSkeleton, rest_world: &[WorldPose]) -> RigSkeleton {
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for w in rest_world {
        min_y = min_y.min(w.pos.y);
        max_y = max_y.max(w.pos.y);
    }
    let rest_height = (max_y - min_y).max(0.5);
    let mut child_len = vec![0.18_f64; skel.joints.len()];
    for (idx, j) in skel.joints.iter().enumerate() {
        if let Some(p) = j.parent {
            let d = (rest_world[idx].pos - rest_world[p].pos).length();
            if d > 1e-4 {
                child_len[p] = d;
            }
        }
    }
    let bones = skel
        .joints
        .iter()
        .enumerate()
        .map(|(idx, j)| rigging_tools::Bone {
            name: j.name.clone(),
            parent: j.parent,
            rest_local_pos: j.rest.translation,
            rest_local_rot: j.rest.rotation.0,
            length: child_len[idx],
        })
        .collect();
    RigSkeleton { rest_height, bones }
}

/// Generates a triangulated watertight capsule-segment mesh around every bone in `skeleton`
/// and binds smooth 4-bone DQS skinning weights.
pub fn build_skeleton_capsule_mesh(
    skeleton: &RigSkeleton,
) -> Result<(RigRestMesh, SkinWeightTable), DccStageError> {
    let rest_local = skeleton.rest_local_poses();
    let rest_world = skeleton
        .eval_world_poses(&rest_local)
        .map_err(|e| DccStageError::Rig(format!("skeleton rest pose invalid: {e}")))?;

    let mut positions: Vec<RigVec3> = Vec::new();
    let mut normals: Vec<RigVec3> = Vec::new();
    let mut uvs: Vec<[f32; 2]> = Vec::new();
    let mut indices: Vec<[u32; 3]> = Vec::new();

    // Add a solid capsule/prism segment for every parent->child bone pair plus end-effector caps.
    let mut has_children = vec![false; skeleton.bones.len()];
    for (idx, bone) in skeleton.bones.iter().enumerate() {
        if let Some(parent) = bone.parent {
            has_children[parent] = true;
            let a = rest_world[parent].pos;
            let b = rest_world[idx].pos;
            let radius = segment_radius_for_bone(&bone.name);
            if (b - a).length() > 1e-4 {
                append_octo_segment(
                    &mut positions,
                    &mut normals,
                    &mut uvs,
                    &mut indices,
                    a,
                    b,
                    radius,
                );
            }
        }
    }

    // Add head/pelvis/end-effector volumes so every bone has visible mass for lookdev framing.
    for (idx, bone) in skeleton.bones.iter().enumerate() {
        let p = rest_world[idx].pos;
        if bone.parent.is_none() || !has_children[idx] {
            let r = segment_radius_for_bone(&bone.name) * 1.15;
            let dir = if bone.name.contains("head") {
                RigVec3::new(0.0, 1.0, 0.0)
            } else if bone.name.contains("foot") {
                RigVec3::new(0.0, 0.0, 1.0)
            } else {
                RigVec3::new(0.0, -1.0, 0.0)
            };
            let len = bone.length.clamp(0.08, 0.22);
            append_octo_segment(
                &mut positions,
                &mut normals,
                &mut uvs,
                &mut indices,
                p,
                p + dir * len,
                r,
            );
        }
    }

    if positions.is_empty() {
        return Err(DccStageError::Rig(
            "skeleton produced zero mesh vertices".into(),
        ));
    }

    let weights = SkinWeightTable::bind_by_distance(skeleton, &positions, MAX_RIG_VERTICES)
        .map_err(|e| DccStageError::Rig(format!("bind_by_distance failed: {e}")))?;
    let (skin_indices, skin_weights) = sparse_table_to_dqs_4(&weights)?;

    Ok((
        RigRestMesh {
            positions,
            normals,
            uvs,
            indices,
            skin_indices,
            skin_weights,
        },
        weights,
    ))
}

fn segment_radius_for_bone(name: &str) -> f64 {
    let lower = name.to_ascii_lowercase();
    if lower.contains("pelvis") || lower.contains("spine") || lower.contains("chest") {
        0.115
    } else if lower.contains("head") {
        0.095
    } else if lower.contains("thigh") {
        0.068
    } else if lower.contains("shin") || lower.contains("shoulder") {
        0.052
    } else {
        0.042
    }
}

fn append_octo_segment(
    positions: &mut Vec<RigVec3>,
    normals: &mut Vec<RigVec3>,
    uvs: &mut Vec<[f32; 2]>,
    indices: &mut Vec<[u32; 3]>,
    start: RigVec3,
    end: RigVec3,
    radius: f64,
) {
    let axis = (end - start)
        .try_normalize(1e-12)
        .unwrap_or(RigVec3::new(0.0, 1.0, 0.0));
    let ref_up = if axis.y.abs() < 0.9 {
        RigVec3::new(0.0, 1.0, 0.0)
    } else {
        RigVec3::new(1.0, 0.0, 0.0)
    };
    let tangent = axis
        .cross(ref_up)
        .try_normalize(1e-12)
        .unwrap_or(RigVec3::new(1.0, 0.0, 0.0));
    let bitangent = axis.cross(tangent);

    const SIDES: usize = 8;
    let base = positions.len() as u32;

    // 4 rings: bottom cap center (0), bottom ring (1..=SIDES), top ring (SIDES+1..=2*SIDES), top cap center (2*SIDES+1)
    positions.push(start - axis * (radius * 0.25));
    normals.push(axis * -1.0);
    uvs.push([0.5, 0.0]);

    for ring in 0..2 {
        let center = if ring == 0 { start } else { end };
        let v = if ring == 0 { 0.15_f32 } else { 0.85_f32 };
        for s in 0..SIDES {
            let theta = (s as f64 / SIDES as f64) * std::f64::consts::TAU;
            let (st, ct) = theta.sin_cos();
            let radial = tangent * ct + bitangent * st;
            positions.push(center + radial * radius);
            normals.push(radial);
            uvs.push([s as f32 / SIDES as f32, v]);
        }
    }

    positions.push(end + axis * (radius * 0.25));
    normals.push(axis);
    uvs.push([0.5, 1.0]);

    let bot_center = base;
    let bot_ring = base + 1;
    let top_ring = base + 1 + SIDES as u32;
    let top_center = base + 1 + (2 * SIDES) as u32;

    for s in 0..SIDES as u32 {
        let next = (s + 1) % SIDES as u32;
        // Bottom cap
        indices.push([bot_center, bot_ring + next, bot_ring + s]);
        // Side quad (2 triangles)
        indices.push([bot_ring + s, bot_ring + next, top_ring + next]);
        indices.push([bot_ring + s, top_ring + next, top_ring + s]);
        // Top cap
        indices.push([top_center, top_ring + s, top_ring + next]);
    }
}

type DqsSkinBuffers = (Vec<[usize; 4]>, Vec<[f64; 4]>);

fn sparse_table_to_dqs_4(table: &SkinWeightTable) -> Result<DqsSkinBuffers, DccStageError> {
    let mut idxs = Vec::with_capacity(table.vertex_count);
    let mut ws = Vec::with_capacity(table.vertex_count);
    for (vi, infs) in table.influences.iter().enumerate() {
        let mut sorted = infs.clone();
        sorted.sort_by(|a, b| b.weight.total_cmp(&a.weight));
        sorted.truncate(4);
        let sum: f64 = sorted.iter().map(|i| i.weight).sum();
        if sum <= 1e-12 || !sum.is_finite() {
            return Err(DccStageError::Rig(format!(
                "vertex {vi} has zero skin weight sum"
            )));
        }
        let mut bi = [0_usize; 4];
        let mut bw = [0.0_f64; 4];
        for (slot, inf) in sorted.iter().enumerate() {
            bi[slot] = inf.bone;
            bw[slot] = inf.weight / sum;
        }
        idxs.push(bi);
        ws.push(bw);
    }
    Ok((idxs, ws))
}

// ---------------------------------------------------------------------------
// Character Asset Ingest (`open_human::load_open_character` + Procedural Fallback)
// ---------------------------------------------------------------------------

/// Identifies how the active DCC character asset was sourced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DccCharacterSource {
    /// Artist-authored `.glb` or `.vrm` loaded via `character_assets::open_human::load_open_character`.
    OpenCharacterFile(PathBuf),
    /// Opt-in procedural fallback (`character_assets::generate_character_bundle`),
    /// preserved without foreclosing artist-authored starter character selection.
    ProceduralFallback {
        subdiv_levels: usize,
        hair_strands: usize,
    },
}

/// Inspectable summary of an ingested DCC character asset.
#[derive(Debug, Clone, PartialEq)]
pub struct DccCharacterSummary {
    pub source: DccCharacterSource,
    pub mesh_count: usize,
    pub primitive_count: usize,
    pub triangle_count: usize,
    pub vertex_count: usize,
    pub embedded_image_count: usize,
    pub has_vrm_metadata: bool,
    pub vrm_title: Option<String>,
    pub vrm_author: Option<String>,
    pub vrm_license: Option<String>,
    pub material_roles: Vec<OpenMaterialRole>,
    pub bounds: Aabb3,
}

/// Loads an artist-authored `.glb` or `.vrm` character via `character_assets::open_human::load_open_character`.
pub fn load_open_character_asset(
    path: &Path,
) -> Result<(OpenCharacterAsset, DccCharacterSummary), DccStageError> {
    let asset = load_open_character(path).map_err(DccStageError::Character)?;
    let summary = summarize_open_character(
        &asset,
        DccCharacterSource::OpenCharacterFile(path.to_path_buf()),
    )?;
    Ok((asset, summary))
}

fn summarize_open_character(
    asset: &OpenCharacterAsset,
    source: DccCharacterSource,
) -> Result<DccCharacterSummary, DccStageError> {
    let bounds = Aabb3 {
        min: asset.bounds_min,
        max: asset.bounds_max,
    };
    if !bounds.is_finite() {
        return Err(DccStageError::Character(
            "open character asset has non-finite or empty bounds".into(),
        ));
    }
    let (vrm_title, vrm_author, vrm_license) = match &asset.doc.vrm {
        Some(vrm) => (
            vrm.title.clone(),
            vrm.author.clone(),
            vrm.license_name.clone(),
        ),
        None => (None, None, None),
    };
    Ok(DccCharacterSummary {
        source,
        mesh_count: asset.mesh_count,
        primitive_count: asset.primitive_count,
        triangle_count: asset.triangle_count,
        vertex_count: asset.vertex_count,
        // The imported document counts URI entries alongside buffer views.
        // Only embedded data travels in the character file itself.
        embedded_image_count: asset
            .doc
            .images
            .iter()
            .filter(|image| {
                !image.data.is_empty()
                    || image
                        .uri
                        .as_deref()
                        .is_some_and(|uri| uri.starts_with("data:"))
            })
            .count(),
        has_vrm_metadata: asset.has_vrm_metadata,
        vrm_title,
        vrm_author,
        vrm_license,
        material_roles: asset.material_roles.clone(),
        bounds,
    })
}

/// Extracts world-space triangulated [`DccStageGeometry`] from an [`OpenCharacterAsset`].
pub fn extract_open_character_geometry(
    asset: &OpenCharacterAsset,
    source_path: Option<&Path>,
) -> Result<DccStageGeometry, DccStageError> {
    let mut meshes = Vec::new();
    let has_node_meshes = asset.doc.nodes.iter().any(|n| n.mesh.is_some());

    if has_node_meshes {
        for (node_idx, node) in asset.doc.nodes.iter().enumerate() {
            let Some(mi) = node.mesh else {
                continue;
            };
            let Some(mesh) = asset.doc.meshes.get(mi) else {
                continue;
            };
            let base_name = node
                .name
                .as_deref()
                .or(mesh.name.as_deref())
                .unwrap_or("character_mesh");
            for (pi, prim) in mesh.primitives.iter().enumerate() {
                if let Some(stage_mesh) = convert_glb_primitive(
                    &format!("{base_name}_{node_idx}_{pi}"),
                    prim,
                    &node.world_matrix,
                    asset,
                )? {
                    meshes.push(stage_mesh);
                }
            }
        }
    } else {
        let identity = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ];
        for (mi, mesh) in asset.doc.meshes.iter().enumerate() {
            let base_name = mesh.name.as_deref().unwrap_or("character_mesh");
            for (pi, prim) in mesh.primitives.iter().enumerate() {
                if let Some(stage_mesh) = convert_glb_primitive(
                    &format!("{base_name}_{mi}_{pi}"),
                    prim,
                    &identity,
                    asset,
                )? {
                    meshes.push(stage_mesh);
                }
            }
        }
    }

    if meshes.is_empty() {
        return Err(DccStageError::Character(
            "open character asset contains no triangulated primitives".into(),
        ));
    }

    let label = source_path
        .and_then(|p| p.file_stem().and_then(|s| s.to_str()))
        .map(str::to_owned)
        .or_else(|| asset.doc.vrm.as_ref().and_then(|v| v.title.clone()))
        .unwrap_or_else(|| "open_character".to_owned());

    DccStageGeometry::from_meshes(
        label,
        DccGeometrySourceKind::OpenCharacter,
        meshes,
        source_path.map(Path::to_path_buf),
        None,
    )
}

fn convert_glb_primitive(
    name: &str,
    prim: &scene::gltf::GlbPrimitive,
    world_matrix: &[[f64; 4]; 4],
    asset: &OpenCharacterAsset,
) -> Result<Option<DccStageMesh>, DccStageError> {
    if prim.positions.is_empty() || prim.indices.len() < 3 {
        return Ok(None);
    }
    let positions: Vec<[f32; 3]> = prim
        .positions
        .iter()
        .map(|&p| transform_point_f64(world_matrix, p))
        .collect();
    let indices: Vec<[u32; 3]> = prim
        .indices
        .as_chunks::<3>()
        .0
        .iter()
        .filter_map(|&[a, b, c]| {
            if (a as usize) < positions.len()
                && (b as usize) < positions.len()
                && (c as usize) < positions.len()
            {
                Some([a, b, c])
            } else {
                None
            }
        })
        .collect();
    if indices.is_empty() {
        return Ok(None);
    }
    let normals = if prim.normals.len() == positions.len() {
        prim.normals
            .iter()
            .map(|&n| transform_normal_f64(world_matrix, n))
            .collect()
    } else {
        compute_vertex_normals(&positions, &indices)
    };
    let uvs = if prim.texcoords.len() == positions.len() {
        prim.texcoords.clone()
    } else {
        vec![[0.0, 0.0]; positions.len()]
    };
    let bounds = Aabb3::from_positions(&positions).ok_or_else(|| {
        DccStageError::Character(format!("primitive `{name}` contains non-finite positions"))
    })?;

    let (glb_mat, role) = match prim.material {
        Some(idx) => (
            asset.doc.materials.get(idx),
            asset.material_roles.get(idx).copied(),
        ),
        None => (None, None),
    };
    let material = glb_material_to_lookdev(name, glb_mat, role);

    Ok(Some(DccStageMesh {
        name: name.to_owned(),
        positions,
        normals,
        uvs,
        indices,
        bounds,
        material,
    }))
}

fn glb_material_to_lookdev(
    fallback_name: &str,
    mat: Option<&GlbMaterial>,
    role: Option<OpenMaterialRole>,
) -> DccLookdevMaterial {
    match mat {
        Some(m) => DccLookdevMaterial {
            name: m.name.clone().unwrap_or_else(|| fallback_name.to_owned()),
            base_color_linear: [
                m.base_color_factor[0].clamp(0.0, 1.0),
                m.base_color_factor[1].clamp(0.0, 1.0),
                m.base_color_factor[2].clamp(0.0, 1.0),
            ],
            roughness: m.roughness_factor.clamp(0.02, 1.0),
            metallic: m.metallic_factor.clamp(0.0, 1.0),
            role,
        },
        None => DccLookdevMaterial {
            name: fallback_name.to_owned(),
            role,
            ..DccLookdevMaterial::default()
        },
    }
}

/// Opt-in procedural fallback character geometry via `character_assets::generate_character_bundle`.
///
/// Kept intact strictly as a fallback/smoke option without foreclosing Lazlo's choice of
/// artist-authored starter `.glb`/`.vrm` characters.
pub fn extract_procedural_character_geometry(
    subdiv_levels: usize,
    hair_strands: usize,
) -> Result<(DccStageGeometry, DccCharacterSummary), DccStageError> {
    let cfg = CharacterGenConfig {
        subdiv_levels: subdiv_levels.min(2),
        hair_strands: hair_strands.min(24_000),
    };
    let bundle = generate_character_bundle(&cfg)
        .map_err(|e| DccStageError::Character(format!("generate_character_bundle failed: {e}")))?;
    let mut meshes = Vec::with_capacity(bundle.submeshes.len());
    for sub in &bundle.submeshes {
        if sub.positions.is_empty() || sub.indices.is_empty() {
            continue;
        }
        let bounds = Aabb3::from_positions(&sub.positions).ok_or_else(|| {
            DccStageError::Character(format!(
                "procedural submesh `{}` has non-finite bounds",
                sub.name
            ))
        })?;
        let mat = bundle.materials.get(sub.material_id as usize);
        let material = match mat {
            Some(m) => DccLookdevMaterial {
                name: m.name.clone(),
                base_color_linear: m.base_color_linear,
                roughness: m.roughness,
                metallic: m.metallic,
                role: None,
            },
            None => DccLookdevMaterial {
                name: sub.name.clone(),
                ..DccLookdevMaterial::default()
            },
        };
        meshes.push(DccStageMesh {
            name: sub.name.clone(),
            positions: sub.positions.clone(),
            normals: sub.normals.clone(),
            uvs: sub.uvs.clone(),
            indices: sub.indices.clone(),
            bounds,
            material,
        });
    }

    let geometry = DccStageGeometry::from_meshes(
        bundle.name.clone(),
        DccGeometrySourceKind::ProceduralCharacter,
        meshes,
        None,
        None,
    )?;
    let summary = DccCharacterSummary {
        source: DccCharacterSource::ProceduralFallback {
            subdiv_levels: cfg.subdiv_levels,
            hair_strands: cfg.hair_strands,
        },
        mesh_count: geometry.meshes.len(),
        primitive_count: geometry.meshes.len(),
        triangle_count: geometry.total_triangles,
        vertex_count: geometry.total_vertices,
        embedded_image_count: bundle.textures.len(),
        has_vrm_metadata: false,
        vrm_title: None,
        vrm_author: None,
        vrm_license: None,
        material_roles: Vec::new(),
        bounds: geometry.bounds,
    };
    Ok((geometry, summary))
}

// ---------------------------------------------------------------------------
// DCC Stage Persistence & Live Session
// ---------------------------------------------------------------------------

/// Serializable camera and turntable settings shared between `dcc_stage` and `dcc_lookdev`.
#[derive(Debug, Clone, PartialEq)]
pub struct DccLookdevCameraState {
    pub resolution: [u32; 2],
    pub spp: u32,
    pub turntable_frames: u32,
    pub turntable_yaw_deg: f64,
    pub elevation_deg: f64,
    pub distance_scale: f64,
    pub focal_length_mm: f64,
    pub lighting_preset: String,
}

impl Default for DccLookdevCameraState {
    fn default() -> Self {
        Self {
            resolution: [512, 512],
            spp: 8,
            turntable_frames: 4,
            turntable_yaw_deg: 0.0,
            elevation_deg: 12.0,
            distance_scale: 1.0,
            focal_length_mm: 50.0,
            lighting_preset: "neutral_studio".to_owned(),
        }
    }
}

/// Complete serializable DCC stage state for faithful save/reload round-trip.
#[derive(Debug, Clone, PartialEq)]
pub struct DccStageState {
    pub schema_version: u32,
    pub stage_name: String,
    pub usd_stage_path: Option<String>,
    pub usd_backend_preference: Option<UsdBackendKind>,
    pub usd_active_backend: Option<UsdBackendKind>,
    pub usd_time_code: Option<f64>,
    pub rig_asset_path: Option<String>,
    pub active_clip_name: String,
    pub clip_duration_sec: f64,
    pub scrub_time_sec: f64,
    pub foot_ik: DccFootIkSettings,
    pub ik_targets: Vec<DccIkTarget>,
    pub character_asset_path: Option<String>,
    pub use_procedural_character_fallback: bool,
    pub lookdev: DccLookdevCameraState,
    pub last_lookdev_output_png: Option<String>,
}

impl Default for DccStageState {
    fn default() -> Self {
        Self {
            schema_version: DCC_STAGE_SCHEMA_VERSION,
            stage_name: "default_dcc_stage".to_owned(),
            usd_stage_path: None,
            usd_backend_preference: None,
            usd_active_backend: None,
            usd_time_code: None,
            rig_asset_path: None,
            active_clip_name: "biped_walk".to_owned(),
            clip_duration_sec: 1.0,
            scrub_time_sec: 0.0,
            foot_ik: DccFootIkSettings::default(),
            ik_targets: Vec::new(),
            character_asset_path: None,
            use_procedural_character_fallback: false,
            lookdev: DccLookdevCameraState::default(),
            last_lookdev_output_png: None,
        }
    }
}

impl DccStageState {
    /// Serializes this stage state into a deterministic [`JsonValue`] tree.
    #[must_use]
    pub fn to_json_value(&self) -> JsonValue {
        let mut root = BTreeMap::new();
        root.insert(
            "schema_version".to_owned(),
            JsonValue::Int(i64::from(self.schema_version)),
        );
        root.insert(
            "stage_name".to_owned(),
            JsonValue::String(self.stage_name.clone()),
        );
        root.insert(
            "usd_stage_path".to_owned(),
            opt_string_json(self.usd_stage_path.as_deref()),
        );
        root.insert(
            "usd_backend_preference".to_owned(),
            opt_string_json(self.usd_backend_preference.map(usd_backend_to_str)),
        );
        root.insert(
            "usd_active_backend".to_owned(),
            opt_string_json(self.usd_active_backend.map(usd_backend_to_str)),
        );
        root.insert("usd_time_code".to_owned(), opt_f64_json(self.usd_time_code));
        root.insert(
            "rig_asset_path".to_owned(),
            opt_string_json(self.rig_asset_path.as_deref()),
        );
        root.insert(
            "active_clip_name".to_owned(),
            JsonValue::String(self.active_clip_name.clone()),
        );
        root.insert(
            "clip_duration_sec".to_owned(),
            JsonValue::Float(self.clip_duration_sec),
        );
        root.insert(
            "scrub_time_sec".to_owned(),
            JsonValue::Float(self.scrub_time_sec),
        );

        let mut foot_ik_map = BTreeMap::new();
        foot_ik_map.insert("enabled".to_owned(), JsonValue::Bool(self.foot_ik.enabled));
        foot_ik_map.insert(
            "slope_deg".to_owned(),
            JsonValue::Float(self.foot_ik.slope_deg),
        );
        foot_ik_map.insert(
            "sole_offset".to_owned(),
            JsonValue::Float(self.foot_ik.sole_offset),
        );
        root.insert("foot_ik".to_owned(), JsonValue::Object(foot_ik_map));

        let ik_arr = self
            .ik_targets
            .iter()
            .map(|t| {
                let mut m = BTreeMap::new();
                m.insert("effector".to_owned(), JsonValue::String(t.effector.clone()));
                m.insert("target".to_owned(), vec3_f64_json(t.target));
                m.insert("pole".to_owned(), vec3_f64_json(t.pole));
                m.insert("enabled".to_owned(), JsonValue::Bool(t.enabled));
                JsonValue::Object(m)
            })
            .collect();
        root.insert("ik_targets".to_owned(), JsonValue::Array(ik_arr));

        root.insert(
            "character_asset_path".to_owned(),
            opt_string_json(self.character_asset_path.as_deref()),
        );
        root.insert(
            "use_procedural_character_fallback".to_owned(),
            JsonValue::Bool(self.use_procedural_character_fallback),
        );

        let mut lookdev_map = BTreeMap::new();
        lookdev_map.insert(
            "resolution".to_owned(),
            JsonValue::Array(vec![
                JsonValue::Int(i64::from(self.lookdev.resolution[0])),
                JsonValue::Int(i64::from(self.lookdev.resolution[1])),
            ]),
        );
        lookdev_map.insert(
            "spp".to_owned(),
            JsonValue::Int(i64::from(self.lookdev.spp)),
        );
        lookdev_map.insert(
            "turntable_frames".to_owned(),
            JsonValue::Int(i64::from(self.lookdev.turntable_frames)),
        );
        lookdev_map.insert(
            "turntable_yaw_deg".to_owned(),
            JsonValue::Float(self.lookdev.turntable_yaw_deg),
        );
        lookdev_map.insert(
            "elevation_deg".to_owned(),
            JsonValue::Float(self.lookdev.elevation_deg),
        );
        lookdev_map.insert(
            "distance_scale".to_owned(),
            JsonValue::Float(self.lookdev.distance_scale),
        );
        lookdev_map.insert(
            "focal_length_mm".to_owned(),
            JsonValue::Float(self.lookdev.focal_length_mm),
        );
        lookdev_map.insert(
            "lighting_preset".to_owned(),
            JsonValue::String(self.lookdev.lighting_preset.clone()),
        );
        root.insert("lookdev".to_owned(), JsonValue::Object(lookdev_map));

        root.insert(
            "last_lookdev_output_png".to_owned(),
            opt_string_json(self.last_lookdev_output_png.as_deref()),
        );

        JsonValue::Object(root)
    }

    /// Validates all fields, bounds, finite numbers, and state invariants of this [`DccStageState`].
    pub fn validate(&self) -> Result<(), DccStageError> {
        if self.schema_version != DCC_STAGE_SCHEMA_VERSION {
            return Err(DccStageError::Persistence(format!(
                "unsupported DCC stage schema_version {} (expected {DCC_STAGE_SCHEMA_VERSION})",
                self.schema_version
            )));
        }
        validate_non_empty_str(&self.stage_name, "stage_name", MAX_STAGE_NAME_BYTES)?;
        if let Some(path) = self.usd_stage_path.as_deref() {
            validate_non_empty_str(path, "usd_stage_path", MAX_STAGE_PATH_BYTES)?;
        }
        if self.usd_stage_path.is_none() && self.usd_active_backend.is_some() {
            return Err(DccStageError::Persistence(
                "usd_active_backend cannot be set without usd_stage_path".into(),
            ));
        }
        if let Some(tc) = self.usd_time_code
            && !tc.is_finite()
        {
            return Err(DccStageError::Persistence(
                "usd_time_code must be finite".into(),
            ));
        }
        if let Some(path) = self.rig_asset_path.as_deref() {
            validate_non_empty_str(path, "rig_asset_path", MAX_STAGE_PATH_BYTES)?;
        }
        validate_non_empty_str(
            &self.active_clip_name,
            "active_clip_name",
            MAX_STAGE_NAME_BYTES,
        )?;
        if !self.clip_duration_sec.is_finite()
            || self.clip_duration_sec <= 0.0
            || self.clip_duration_sec > MAX_CLIP_DURATION_SEC
        {
            return Err(DccStageError::Persistence(format!(
                "clip_duration_sec {} out of bounds (0.0 < t <= {MAX_CLIP_DURATION_SEC})",
                self.clip_duration_sec
            )));
        }
        if !self.scrub_time_sec.is_finite()
            || self.scrub_time_sec < 0.0
            || self.scrub_time_sec > MAX_CLIP_DURATION_SEC
        {
            return Err(DccStageError::Persistence(format!(
                "scrub_time_sec {} out of bounds (0.0..={MAX_CLIP_DURATION_SEC})",
                self.scrub_time_sec
            )));
        }
        if !self.foot_ik.slope_deg.is_finite() || !(-85.0..=85.0).contains(&self.foot_ik.slope_deg)
        {
            return Err(DccStageError::Persistence(format!(
                "foot_ik.slope_deg {} out of bounds (-85.0..=85.0)",
                self.foot_ik.slope_deg
            )));
        }
        if !self.foot_ik.sole_offset.is_finite()
            || !(-10.0..=10.0).contains(&self.foot_ik.sole_offset)
        {
            return Err(DccStageError::Persistence(format!(
                "foot_ik.sole_offset {} out of bounds (-10.0..=10.0)",
                self.foot_ik.sole_offset
            )));
        }
        if self.ik_targets.len() > MAX_DCC_STAGE_IK_TARGETS {
            return Err(DccStageError::Persistence(format!(
                "ik_targets count {} exceeds max ({MAX_DCC_STAGE_IK_TARGETS})",
                self.ik_targets.len()
            )));
        }
        for (idx, target) in self.ik_targets.iter().enumerate() {
            validate_non_empty_str(
                &target.effector,
                &format!("ik_targets[{idx}].effector"),
                MAX_STAGE_NAME_BYTES,
            )?;
            validate_vec3_bounded(&target.target, &format!("ik_targets[{idx}].target"))?;
            validate_vec3_bounded(&target.pole, &format!("ik_targets[{idx}].pole"))?;
        }
        if let Some(path) = self.character_asset_path.as_deref() {
            validate_non_empty_str(path, "character_asset_path", MAX_STAGE_PATH_BYTES)?;
        }
        let [res_w, res_h] = self.lookdev.resolution;
        if res_w == 0 || res_w > MAX_LOOKDEV_DIMENSION {
            return Err(DccStageError::Persistence(format!(
                "lookdev.resolution width {res_w} out of bounds (1..={MAX_LOOKDEV_DIMENSION})"
            )));
        }
        if res_h == 0 || res_h > MAX_LOOKDEV_DIMENSION {
            return Err(DccStageError::Persistence(format!(
                "lookdev.resolution height {res_h} out of bounds (1..={MAX_LOOKDEV_DIMENSION})"
            )));
        }
        if self.lookdev.spp == 0 || self.lookdev.spp > MAX_LOOKDEV_SPP {
            return Err(DccStageError::Persistence(format!(
                "lookdev.spp {} out of bounds (1..={MAX_LOOKDEV_SPP})",
                self.lookdev.spp
            )));
        }
        if self.lookdev.turntable_frames == 0
            || self.lookdev.turntable_frames > MAX_LOOKDEV_TURNTABLE_FRAMES
        {
            return Err(DccStageError::Persistence(format!(
                "lookdev.turntable_frames {} out of bounds (1..={MAX_LOOKDEV_TURNTABLE_FRAMES})",
                self.lookdev.turntable_frames
            )));
        }
        if !self.lookdev.turntable_yaw_deg.is_finite()
            || !(-3600.0..=3600.0).contains(&self.lookdev.turntable_yaw_deg)
        {
            return Err(DccStageError::Persistence(format!(
                "lookdev.turntable_yaw_deg {} out of bounds (-3600.0..=3600.0)",
                self.lookdev.turntable_yaw_deg
            )));
        }
        if !self.lookdev.elevation_deg.is_finite()
            || !(-89.0..=89.0).contains(&self.lookdev.elevation_deg)
        {
            return Err(DccStageError::Persistence(format!(
                "lookdev.elevation_deg {} out of bounds (-89.0..=89.0)",
                self.lookdev.elevation_deg
            )));
        }
        if !self.lookdev.distance_scale.is_finite()
            || !(0.05..=100.0).contains(&self.lookdev.distance_scale)
        {
            return Err(DccStageError::Persistence(format!(
                "lookdev.distance_scale {} out of bounds (0.05..=100.0)",
                self.lookdev.distance_scale
            )));
        }
        if !self.lookdev.focal_length_mm.is_finite()
            || !(1.0..=2000.0).contains(&self.lookdev.focal_length_mm)
        {
            return Err(DccStageError::Persistence(format!(
                "lookdev.focal_length_mm {} out of bounds (1.0..=2000.0)",
                self.lookdev.focal_length_mm
            )));
        }
        validate_non_empty_str(
            &self.lookdev.lighting_preset,
            "lookdev.lighting_preset",
            MAX_LIGHTING_PRESET_BYTES,
        )?;
        if let Some(path) = self.last_lookdev_output_png.as_deref() {
            validate_non_empty_str(path, "last_lookdev_output_png", MAX_STAGE_PATH_BYTES)?;
        }
        Ok(())
    }

    /// Serializes this stage state to deterministic pretty-printed JSON.
    pub fn to_json_string(&self) -> Result<String, DccStageError> {
        self.validate()?;
        to_json_pretty(&self.to_json_value())
            .map_err(|e| DccStageError::Persistence(format!("JSON encode failed: {e}")))
    }

    /// Deserializes a [`DccStageState`] from a parsed [`JsonValue`].
    pub fn from_json_value(val: &JsonValue) -> Result<Self, DccStageError> {
        const ROOT_KEYS: &[&str] = &[
            "schema_version",
            "stage_name",
            "usd_stage_path",
            "usd_backend_preference",
            "usd_active_backend",
            "usd_time_code",
            "rig_asset_path",
            "active_clip_name",
            "clip_duration_sec",
            "scrub_time_sec",
            "foot_ik",
            "ik_targets",
            "character_asset_path",
            "use_procedural_character_fallback",
            "lookdev",
            "last_lookdev_output_png",
        ];
        const FOOT_IK_KEYS: &[&str] = &["enabled", "slope_deg", "sole_offset"];
        const IK_TARGET_KEYS: &[&str] = &["effector", "target", "pole", "enabled"];
        const LOOKDEV_KEYS: &[&str] = &[
            "resolution",
            "spp",
            "turntable_frames",
            "turntable_yaw_deg",
            "elevation_deg",
            "distance_scale",
            "focal_length_mm",
            "lighting_preset",
        ];

        let obj = val
            .as_object()
            .ok_or_else(|| DccStageError::Persistence("expected root JSON object".into()))?;
        reject_unknown_keys(obj, ROOT_KEYS, "DCC stage state")?;

        let schema_version = obj
            .get("schema_version")
            .and_then(JsonValue::as_u32)
            .ok_or_else(|| {
                DccStageError::Persistence("missing or invalid schema_version".into())
            })?;
        if schema_version != DCC_STAGE_SCHEMA_VERSION {
            return Err(DccStageError::Persistence(format!(
                "unsupported DCC stage schema_version {schema_version} (expected {DCC_STAGE_SCHEMA_VERSION})"
            )));
        }
        let stage_name = req_str(obj, "stage_name")?;
        let usd_stage_path = opt_str(obj, "usd_stage_path")?;
        let usd_backend_preference = opt_str(obj, "usd_backend_preference")?
            .map(|s| parse_usd_backend(&s))
            .transpose()?;
        let usd_active_backend = opt_str(obj, "usd_active_backend")?
            .map(|s| parse_usd_backend(&s))
            .transpose()?;
        let usd_time_code = opt_f64(obj, "usd_time_code")?;
        let rig_asset_path = opt_str(obj, "rig_asset_path")?;
        let active_clip_name = req_str(obj, "active_clip_name")?;
        let clip_duration_sec = req_f64(obj, "clip_duration_sec")?;
        let scrub_time_sec = req_f64(obj, "scrub_time_sec")?;

        let foot_ik_obj = obj
            .get("foot_ik")
            .and_then(JsonValue::as_object)
            .ok_or_else(|| DccStageError::Persistence("missing foot_ik object".into()))?;
        reject_unknown_keys(foot_ik_obj, FOOT_IK_KEYS, "foot_ik")?;
        let foot_ik = DccFootIkSettings {
            enabled: req_bool(foot_ik_obj, "enabled")?,
            slope_deg: req_f64(foot_ik_obj, "slope_deg")?,
            sole_offset: req_f64(foot_ik_obj, "sole_offset")?,
        };

        let ik_arr = obj
            .get("ik_targets")
            .and_then(JsonValue::as_array)
            .ok_or_else(|| DccStageError::Persistence("missing ik_targets array".into()))?;
        if ik_arr.len() > MAX_DCC_STAGE_IK_TARGETS {
            return Err(DccStageError::Persistence(format!(
                "ik_targets count {} exceeds max ({MAX_DCC_STAGE_IK_TARGETS})",
                ik_arr.len()
            )));
        }
        let mut ik_targets = Vec::with_capacity(ik_arr.len());
        for item in ik_arr {
            let m = item
                .as_object()
                .ok_or_else(|| DccStageError::Persistence("ik_target must be object".into()))?;
            reject_unknown_keys(m, IK_TARGET_KEYS, "ik_target")?;
            ik_targets.push(DccIkTarget {
                effector: req_str(m, "effector")?,
                target: req_vec3_f64(m, "target")?,
                pole: req_vec3_f64(m, "pole")?,
                enabled: req_bool(m, "enabled")?,
            });
        }

        let character_asset_path = opt_str(obj, "character_asset_path")?;
        let use_procedural_character_fallback = req_bool(obj, "use_procedural_character_fallback")?;

        let lookdev_obj = obj
            .get("lookdev")
            .and_then(JsonValue::as_object)
            .ok_or_else(|| DccStageError::Persistence("missing lookdev object".into()))?;
        reject_unknown_keys(lookdev_obj, LOOKDEV_KEYS, "lookdev")?;
        let res_arr = lookdev_obj
            .get("resolution")
            .and_then(JsonValue::as_array)
            .ok_or_else(|| DccStageError::Persistence("missing lookdev.resolution".into()))?;
        if res_arr.len() != 2 {
            return Err(DccStageError::Persistence(
                "lookdev.resolution must have 2 elements".into(),
            ));
        }
        let res_w = res_arr[0]
            .as_u32()
            .ok_or_else(|| DccStageError::Persistence("invalid lookdev width".into()))?;
        let res_h = res_arr[1]
            .as_u32()
            .ok_or_else(|| DccStageError::Persistence("invalid lookdev height".into()))?;
        let spp = lookdev_obj
            .get("spp")
            .and_then(JsonValue::as_u32)
            .ok_or_else(|| DccStageError::Persistence("invalid lookdev.spp".into()))?;
        let turntable_frames = lookdev_obj
            .get("turntable_frames")
            .and_then(JsonValue::as_u32)
            .ok_or_else(|| DccStageError::Persistence("invalid lookdev.turntable_frames".into()))?;
        let lookdev = DccLookdevCameraState {
            resolution: [res_w, res_h],
            spp,
            turntable_frames,
            turntable_yaw_deg: req_f64(lookdev_obj, "turntable_yaw_deg")?,
            elevation_deg: req_f64(lookdev_obj, "elevation_deg")?,
            distance_scale: req_f64(lookdev_obj, "distance_scale")?,
            focal_length_mm: req_f64(lookdev_obj, "focal_length_mm")?,
            lighting_preset: req_str(lookdev_obj, "lighting_preset")?,
        };

        let last_lookdev_output_png = opt_str(obj, "last_lookdev_output_png")?;

        let state = Self {
            schema_version,
            stage_name,
            usd_stage_path,
            usd_backend_preference,
            usd_active_backend,
            usd_time_code,
            rig_asset_path,
            active_clip_name,
            clip_duration_sec,
            scrub_time_sec,
            foot_ik,
            ik_targets,
            character_asset_path,
            use_procedural_character_fallback,
            lookdev,
            last_lookdev_output_png,
        };
        state.validate()?;
        Ok(state)
    }

    /// Parses a [`DccStageState`] from a JSON string with strict bounds and duplicate-key checks.
    pub fn from_json_string(raw: &str) -> Result<Self, DccStageError> {
        if raw.len() as u64 > MAX_STAGE_STATE_JSON_BYTES {
            return Err(DccStageError::Persistence(format!(
                "stage state JSON exceeds max size ({} > {MAX_STAGE_STATE_JSON_BYTES} bytes)",
                raw.len()
            )));
        }
        let opts = JsonOptions {
            max_bytes: MAX_STAGE_STATE_JSON_BYTES as usize,
            max_depth: MAX_STAGE_JSON_DEPTH,
            reject_duplicate_keys: true,
            overflow_int_to_float: false,
        };
        let val = parse_json_with_options(raw, opts)
            .map_err(|e| DccStageError::Persistence(format!("JSON parse failed: {e}")))?;
        Self::from_json_value(&val)
    }

    pub(crate) fn source_paths(&mut self) -> impl Iterator<Item = &mut String> {
        [
            &mut self.usd_stage_path,
            &mut self.rig_asset_path,
            &mut self.character_asset_path,
        ]
        .into_iter()
        .flatten()
    }

    // A path beneath the destination travels with the tree. No name search,
    // filesystem probes or fallback to the old folder on a moved project.
    pub(crate) fn relativize_sources(&mut self, destination: &Path) -> Result<(), DccStageError> {
        let destination = std::path::absolute(destination)
            .map_err(|e| DccStageError::Persistence(e.to_string()))?;
        if let Some(folder) = destination.parent() {
            for path in self.source_paths() {
                if let Ok(local) = Path::new(path).strip_prefix(folder)
                    && let Some(parts) = local
                        .components()
                        .map(|c| match c {
                            Component::Normal(name) => name.to_str(),
                            _ => None,
                        })
                        .collect::<Option<Vec<_>>>()
                    && !parts.is_empty()
                {
                    // `/` is read on Windows and Linux alike.
                    *path = parts.join("/");
                }
            }
        }
        self.validate()
    }

    pub(crate) fn resolve_sources(&mut self, folder: &Path) -> Result<(), DccStageError> {
        for path in self.source_paths() {
            if Path::new(path).is_relative() {
                *path = folder
                    .join(&*path)
                    .into_os_string()
                    .into_string()
                    .map_err(|_| {
                        DccStageError::Persistence("Invalid UTF-8 in DCC asset path".into())
                    })?;
            }
        }
        self.validate()
    }

    /// Writes this stage state as pretty JSON to `path`, refusing symlinked targets or parents.
    pub fn save_to_file(&self, path: &Path) -> Result<(), DccStageError> {
        let mut stored = self.clone();
        stored.relativize_sources(path)?;
        let text = stored.to_json_string()?;
        write_safe_file(path, text.as_bytes(), "stage state").map_err(DccStageError::Persistence)
    }

    /// Reads and parses a [`DccStageState`] from `path` (regular non-symlink file, size-capped).
    pub fn load_from_file(path: &Path) -> Result<Self, DccStageError> {
        let raw = read_regular_string_capped(path, MAX_STAGE_STATE_JSON_BYTES, "stage state")
            .map_err(DccStageError::Persistence)?;
        let mut state = Self::from_json_string(&raw)?;
        if let Some(folder) = path.parent() {
            state.resolve_sources(folder)?;
        }
        Ok(state)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) enum Subject {
    Usd,
    Rig,
    Character,
}

impl Subject {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Usd => "usd",
            Self::Rig => "rig",
            Self::Character => "character",
        }
    }

    pub(crate) fn path(self, state: &DccStageState) -> Option<&Path> {
        match self {
            Self::Usd => &state.usd_stage_path,
            Self::Rig => &state.rig_asset_path,
            Self::Character => &state.character_asset_path,
        }
        .as_deref()
        .map(Path::new)
    }

    /// Every file the rig or character loader reads for the source at `path`,
    /// the source first. A USD stage composes files it does not list.
    pub(crate) fn files(self, path: &Path) -> Result<Vec<PathBuf>, DccStageError> {
        let context = SourceContext::default();
        let references = match self {
            Self::Usd => {
                return Err(DccStageError::Usd(
                    "a USD stage does not list the files it reads".into(),
                ));
            }
            Self::Rig if is_gltf(path) => read_gltf_source(path, context)?.0,
            Self::Rig => {
                StageReferences::load(self, path, context, |_| load_rig_project_file(path))?.0
            }
            Self::Character => read_character_source(path, context)?.0,
        };
        references.require()?;
        Ok(references.files.into_iter().map(|file| file.path).collect())
    }
}

/// A `.gltf` rig is read as glTF, any other rig file as a saved rig project.
fn is_gltf(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("gltf"))
}

#[derive(Clone, Copy, Default)]
struct SourceContext<'a> {
    policy: Option<&'a FilePolicy>,
    index: Option<(&'a Path, &'a ArtifactIndex)>,
    restoring: bool,
}

#[derive(Debug, Clone)]
struct StageFile {
    kind: &'static str,
    path: PathBuf,
    bytes: u64,
    digest: String,
}

impl StageFile {
    fn fingerprint(
        path: &Path,
        kind: &str,
        policy: Option<&FilePolicy>,
    ) -> Result<Option<(u64, String)>, DccStageError> {
        if !check_referenced_asset_file(path, kind, policy)? {
            return Ok(None);
        }
        fs::File::open(path)
            .and_then(|mut f| sha256_reader(&mut f))
            .map(Some)
            .map_err(|e| {
                DccStageError::Persistence(format!("unreadable {kind} {}: {e}", path.display()))
            })
    }

    fn check(&self, policy: Option<&FilePolicy>) -> Result<(), DccStageError> {
        let problem = match Self::fingerprint(&self.path, self.kind, policy)? {
            None => "missing",
            Some((bytes, digest)) if bytes == self.bytes && digest == self.digest => return Ok(()),
            Some(_) => "changed",
        };
        Err(DccStageError::Persistence(format!(
            "{problem} {} {}; reopen the intended source",
            self.kind,
            self.path.display()
        )))
    }
}

/// The v1 stage stores paths only. Existing project artifact records can
/// corroborate an older capture. Otherwise only this load can be witnessed.
#[derive(Debug, Clone)]
struct StageReferences {
    source: PathBuf,
    files: Vec<StageFile>,
    problem: Option<String>,
    unverified: bool,
    textures: usize,
}

// glTF names are URIs relative to the document, not paths relative to
// Studio's current directory. Only a local file can supply a sidecar.
fn sibling_uri(source: &Path, uri: &str) -> Result<PathBuf, DccStageError> {
    let invalid = || DccStageError::Persistence(format!("invalid local asset URI {uri:?}"));
    let mut bytes = uri.bytes();
    let mut decoded = Vec::new();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let mut digit = || {
                bytes
                    .next()
                    .and_then(|d| char::from(d).to_digit(16))
                    .ok_or_else(invalid)
            };
            decoded.push((digit()? * 16 + digit()?) as u8);
        } else {
            decoded.push(b);
        }
    }
    let name = String::from_utf8(decoded).map_err(|_| invalid())?;
    if name.is_empty() || name.starts_with("//") || name.contains(['\0', ':', '\\']) {
        return Err(invalid());
    }
    Ok(source.with_file_name(name))
}

impl StageReferences {
    fn image(
        &mut self,
        uri: Option<&str>,
        context: SourceContext<'_>,
    ) -> Result<(), DccStageError> {
        self.textures += 1;
        if let Some(uri) = uri.filter(|uri| !uri.starts_with("data:")) {
            let image = sibling_uri(&self.source, uri)?;
            self.record(&image, "texture", context)?;
        }
        Ok(())
    }

    fn record(
        &mut self,
        path: &Path,
        kind: &'static str,
        context: SourceContext<'_>,
    ) -> Result<(), DccStageError> {
        if self.files.iter().any(|file| file.path == path) {
            return Ok(());
        }
        let Some((bytes, digest)) = StageFile::fingerprint(path, kind, context.policy)? else {
            self.problem
                .get_or_insert_with(|| format!("missing {kind} {}", path.display()));
            return Ok(());
        };
        let saved = context
            .index
            .and_then(|(root, index)| index.by_path(path.strip_prefix(root).ok()?.to_str()?));
        if let Some(record) = saved {
            if record.bytes() != bytes || record.sha256() != digest {
                self.problem
                    .get_or_insert_with(|| format!("changed {kind} {}", path.display()));
            }
        } else if context.restoring {
            self.unverified = true;
        }
        self.files.push(StageFile {
            kind,
            path: path.to_owned(),
            bytes,
            digest,
        });
        Ok(())
    }

    fn require(&self) -> Result<(), DccStageError> {
        if let Some(issue) = &self.problem {
            return Err(DccStageError::Persistence(issue.clone()));
        }
        Ok(())
    }

    fn check(&self, policy: Option<&FilePolicy>) -> Result<(), DccStageError> {
        self.require()?;
        for file in &self.files {
            file.check(policy)?;
        }
        Ok(())
    }

    fn load<T>(
        subject: Subject,
        path: &Path,
        context: SourceContext<'_>,
        load: impl FnOnce(&mut Self) -> Result<T, DccStageError>,
    ) -> Result<(Self, Option<T>), DccStageError> {
        let mut references = Self {
            source: path.to_owned(),
            files: Vec::new(),
            problem: None,
            unverified: false,
            textures: 0,
        };
        // Neither USD backend can apply a caller's grant to nested layers.
        // Reject before even hashing the file, including if it appears late.
        if subject == Subject::Usd && context.policy.is_some() {
            if !check_referenced_asset_file(path, "USD stage", context.policy)? && context.restoring
            {
                references.problem = Some(format!("missing usd {}", path.display()));
                return Ok((references, None));
            }
            return Err(DccStageError::Usd(
                "Cannot authorize referenced USD layers under --out".into(),
            ));
        }
        references.record(path, subject.label(), context)?;
        if references.problem.is_some() && context.restoring {
            return Ok((references, None));
        }
        references.require()?;
        let data = match load(&mut references) {
            Ok(data) => data,
            Err(error) if context.restoring && context.policy.is_none() => {
                if matches!(error, DccStageError::Persistence(_)) && references.problem.is_none() {
                    return Err(error);
                }
                references
                    .problem
                    .get_or_insert_with(|| format!("invalid {}: {error}", subject.label()));
                return Ok((references, None));
            }
            Err(error) => return Err(error),
        };
        // A native loader may have reopened several paths. Do not bind a
        // result to different bytes if a source changed during that work.
        if references.problem.is_none() {
            references.check(context.policy)?;
        }
        Ok((references, Some(data)))
    }
}

struct UsdSource {
    inspection: UsdStageInspection,
    geometry: Result<DccStageGeometry, DccStageError>,
}

fn read_usd_source(
    path: &Path,
    backend: Option<UsdBackendKind>,
    time: Option<f64>,
    context: SourceContext<'_>,
) -> Result<(StageReferences, Option<UsdSource>), DccStageError> {
    StageReferences::load(Subject::Usd, path, context, |references| {
        let (scene, decision) = load_usd_scene_graceful(path, backend, time)?;
        // The native bridge exposes texture bindings and composition errors,
        // but no complete inventory of all participating layers.
        references.unverified |= scene.backend == UsdBackendKind::PixarNative;
        if let Some(error) = scene.metrics.composition_errors.first() {
            references.problem = Some(format!("USD composition failed: {error}"));
        }
        for material in &scene.materials {
            let preview = material.texture_bindings.iter().map(|b| &b.texture);
            let material_x = material.materialx.iter().flat_map(|m| &m.textures);
            for texture in preview.chain(material_x) {
                references.textures += 1;
                let file = texture
                    .resolved_path
                    .as_deref()
                    .filter(|name| !name.is_empty())
                    .unwrap_or(&texture.asset_path);
                references.record(&path.with_file_name(file), "texture", context)?;
            }
        }
        Ok(UsdSource {
            inspection: summarize_usd_scene(path, &scene, &decision),
            geometry: extract_usd_geometry(&scene, Some(path)),
        })
    })
}

fn read_character_source(
    path: &Path,
    context: SourceContext<'_>,
) -> Result<(StageReferences, Option<OpenCharacterAsset>), DccStageError> {
    StageReferences::load(Subject::Character, path, context, |references| {
        let asset = load_open_character(path).map_err(DccStageError::Character)?;
        for image in &asset.doc.images {
            references.image(image.uri.as_deref(), context)?;
        }
        Ok(asset)
    })
}

/// Interactive/headless live DCC stage session owning stage state, loaded USD inspection,
/// active rig/clip/glTF character, open-human `.glb`/`.vrm` asset, and latest DQS-skinned pose.
#[derive(Debug, Clone)]
pub struct DccStageSession {
    pub state: DccStageState,
    selected: Option<Subject>,
    references: BTreeMap<Subject, StageReferences>,
    policy: Option<FilePolicy>,
    pub usd_inspection: Option<UsdStageInspection>,
    usd_geometry: Option<DccStageGeometry>,
    usd_geometry_error: Option<String>,
    pub rig_project: RigProject,
    pub rig_rest_mesh: RigRestMesh,
    pub gltf_rig: Option<DccGltfRigAsset>,
    pub open_character: Option<OpenCharacterAsset>,
    pub character_summary: Option<DccCharacterSummary>,
    pub last_pose: Option<SkinnedPoseSample>,
}

impl DccStageSession {
    /// Creates a new DCC stage session initialized with the canonical 14-bone biped rig & walk clip.
    pub fn new() -> Result<Self, DccStageError> {
        let (rig_project, rig_rest_mesh) = default_biped_rig_project(1.0)?;
        let mut session = Self {
            state: DccStageState::default(),
            selected: None,
            references: BTreeMap::new(),
            policy: None,
            usd_inspection: None,
            usd_geometry: None,
            usd_geometry_error: None,
            rig_project,
            rig_rest_mesh,
            gltf_rig: None,
            open_character: None,
            character_summary: None,
            last_pose: None,
        };
        let _ = session.scrub_pose(0.0)?;
        Ok(session)
    }

    /// Opens and inspects an OpenUSD stage, updating `state` and caching its geometry if present.
    pub fn open_usd_stage(
        &mut self,
        path: &Path,
        preferred_backend: Option<UsdBackendKind>,
        time_code: Option<f64>,
    ) -> Result<&UsdStageInspection, DccStageError> {
        let (references, source) =
            read_usd_source(path, preferred_backend, time_code, self.context())?;
        let source = source.ok_or_else(|| DccStageError::Usd("missing stage".into()))?;
        self.references.insert(Subject::Usd, references);
        self.selected = Some(Subject::Usd);
        self.state.usd_stage_path = Some(path.to_string_lossy().into_owned());
        self.state.usd_backend_preference = preferred_backend;
        self.state.usd_time_code = time_code;
        self.install_usd(source);
        Ok(self.usd_inspection.as_ref().unwrap())
    }

    fn install_usd(&mut self, source: UsdSource) {
        self.state.usd_active_backend = Some(source.inspection.active_backend);
        self.usd_inspection = Some(source.inspection);
        (self.usd_geometry, self.usd_geometry_error) = match source.geometry {
            Ok(geometry) => (Some(geometry), None),
            Err(error) => (None, Some(error.to_string())),
        };
    }

    fn context(&self) -> SourceContext<'_> {
        SourceContext {
            policy: self.policy.as_ref(),
            ..Default::default()
        }
    }

    /// Loads a rigged glTF character (e.g. `rigged_biped.gltf`) and scrubs it at the current timestamp.
    pub fn load_rig_gltf(&mut self, path: &Path) -> Result<&SkinnedPoseSample, DccStageError> {
        let (references, asset) = read_gltf_source(path, self.context())?;
        let asset = asset.ok_or_else(|| DccStageError::Animation("missing rig".into()))?;
        let clip = asset.imported.clips.first();
        let sample = scrub_gltf_rig_pose(
            &asset,
            clip.map(|clip| clip.name.as_str()),
            self.state.scrub_time_sec,
            Some(&self.state.foot_ik),
            &self.state.ik_targets,
        )?;
        // A failing decode or first pose leaves the previous subject intact.
        self.references.insert(Subject::Rig, references);
        self.selected = Some(Subject::Rig);
        self.state.rig_asset_path = Some(path.to_string_lossy().into_owned());
        self.state.active_clip_name = sample.clip_name.clone();
        self.state.clip_duration_sec = clip.map_or(1.0, |clip| clip.duration.max(1e-6));
        self.gltf_rig = Some(asset);
        Ok(self.last_pose.insert(sample))
    }

    /// Loads an artist-authored `.glb` or `.vrm` character via `open_human::load_open_character`.
    pub fn load_open_character(
        &mut self,
        path: &Path,
    ) -> Result<&DccCharacterSummary, DccStageError> {
        let (references, asset) = read_character_source(path, self.context())?;
        let asset = asset.ok_or_else(|| DccStageError::Character("missing character".into()))?;
        let summary = summarize_open_character(
            &asset,
            DccCharacterSource::OpenCharacterFile(path.to_owned()),
        )?;
        self.references.insert(Subject::Character, references);
        self.selected = Some(Subject::Character);
        self.state.character_asset_path = Some(path.to_string_lossy().into_owned());
        self.state.use_procedural_character_fallback = false;
        self.open_character = Some(asset);
        self.character_summary = Some(summary);
        Ok(self.character_summary.as_ref().unwrap())
    }

    /// Selects a named clip (if a multi-clip glTF rig is loaded) and updates duration metadata.
    pub fn set_active_clip(&mut self, clip_name: &str) -> Result<(), DccStageError> {
        if let Some(gltf) = &self.gltf_rig {
            let clip = gltf
                .imported
                .clips
                .iter()
                .find(|c| c.name == clip_name)
                .ok_or_else(|| {
                    DccStageError::Animation(format!("clip `{clip_name}` not found in loaded rig"))
                })?;
            self.state.active_clip_name = clip.name.clone();
            self.state.clip_duration_sec = clip.duration.max(1e-6);
        } else {
            self.state.active_clip_name = clip_name.to_owned();
        }
        Ok(())
    }

    /// Scrubs the active rig/clip at `time_sec`, solving IK and DQS skinning.
    pub fn scrub_pose(&mut self, time_sec: f64) -> Result<&SkinnedPoseSample, DccStageError> {
        let sample = if let Some(gltf) = &self.gltf_rig {
            scrub_gltf_rig_pose(
                gltf,
                Some(self.state.active_clip_name.as_str()),
                time_sec,
                Some(&self.state.foot_ik),
                &self.state.ik_targets,
            )?
        } else {
            scrub_rig_project_pose(
                &self.rig_project,
                &self.rig_rest_mesh,
                time_sec,
                &self.state.ik_targets,
            )?
        };
        self.state.scrub_time_sec = time_sec;
        self.last_pose = Some(sample);
        Ok(self.last_pose.as_ref().unwrap())
    }

    fn subject(&self) -> Subject {
        if let Some(selected) = self.selected {
            return selected;
        }
        // Legacy documents do not save an active slot. Keep their explicit
        // character/rig preference, without treating the initial pose as an
        // artist selection when only a USD stage was named.
        if self.state.character_asset_path.is_some() || self.open_character.is_some() {
            Subject::Character
        } else if self.state.rig_asset_path.is_some() || self.gltf_rig.is_some() {
            Subject::Rig
        } else if self.state.usd_stage_path.is_some() {
            Subject::Usd
        } else if self.state.use_procedural_character_fallback {
            Subject::Character
        } else {
            Subject::Rig
        }
    }

    fn check_source(&self, subject: Subject) -> Result<(), DccStageError> {
        match (subject.path(&self.state), self.references.get(&subject)) {
            (None, None) => Ok(()),
            (Some(path), Some(binding)) if binding.source == path => {
                binding.check(self.policy.as_ref())
            }
            _ => Err(DccStageError::Persistence(format!(
                "{} source changed or not loaded, reopen it explicitly",
                subject.label()
            ))),
        }
    }

    fn confirm_source(&mut self, subject: Subject) -> Result<(), DccStageError> {
        let check = self.check_source(subject);
        if let Err(error) = &check
            && let Some(binding) = self.references.get_mut(&subject)
        {
            binding.problem.get_or_insert_with(|| match error {
                DccStageError::Persistence(message) => message.clone(),
                _ => error.to_string(),
            });
        }
        check
    }

    pub(crate) fn confirm_named_usd(&mut self) -> Result<(), DccStageError> {
        if self.references.contains_key(&Subject::Usd) {
            self.confirm_source(Subject::Usd)?;
        }
        Ok(())
    }

    pub(crate) fn check_output_path(&self, output: &Path) -> Result<(), String> {
        // An inactive rig or character is still a project input.
        for binding in self.references.values() {
            // The first observation is the source itself, unless it was
            // missing, in which case its saved path still needs protection.
            for path in std::iter::once(binding.source.as_path())
                .chain(binding.files.iter().skip(1).map(|file| file.path.as_path()))
            {
                if let Some(policy) = &self.policy {
                    policy.check(path)?;
                }
                reject_source_alias(path, output)?;
            }
        }
        Ok(())
    }

    pub(crate) fn before_output_publish(&mut self, output: &Path) -> Result<(), String> {
        self.confirm_source(self.subject())
            .map_err(|e| e.to_string())?;
        self.check_output_path(output)
    }

    /// Extracts [`DccStageGeometry`] for the current posed & DQS-skinned rig.
    pub fn extract_rig_geometry(&mut self) -> Result<DccStageGeometry, DccStageError> {
        self.confirm_source(Subject::Rig)?;
        let src = Subject::Rig.path(&self.state).map(Path::to_owned);
        let label = self.state.stage_name.clone();
        self.scrub_pose(self.state.scrub_time_sec)?
            .to_stage_geometry(label, src)
    }

    /// Extracts [`DccStageGeometry`] for the loaded open-human character (or opt-in procedural fallback).
    pub fn extract_character_geometry(&self) -> Result<DccStageGeometry, DccStageError> {
        self.check_source(Subject::Character)?;
        self.character_geometry()
    }

    fn character_geometry(&self) -> Result<DccStageGeometry, DccStageError> {
        if let Some(asset) = &self.open_character {
            let src = self.state.character_asset_path.as_deref().map(Path::new);
            return extract_open_character_geometry(asset, src);
        }
        if self.state.use_procedural_character_fallback && self.state.character_asset_path.is_none()
        {
            let (geom, _) = extract_procedural_character_geometry(1, 0)?;
            return Ok(geom);
        }
        Err(DccStageError::Character(
            "no character asset loaded and procedural fallback is disabled".into(),
        ))
    }

    /// Returns cached [`DccStageGeometry`] from the currently opened OpenUSD stage, if it contains meshes.
    #[must_use]
    pub fn extract_usd_geometry(&self) -> Option<DccStageGeometry> {
        self.check_source(Subject::Usd).ok()?;
        self.usd_geometry.clone()
    }

    /// Returns the selected geometry after checking its inputs. Offline
    /// inspection and pose scrubbing never authorize a substitute for output.
    pub fn active_lookdev_geometry(&mut self) -> Result<DccStageGeometry, DccStageError> {
        match self.subject() {
            Subject::Rig => self.extract_rig_geometry(),
            Subject::Character => {
                self.confirm_source(Subject::Character)?;
                self.character_geometry()
            }
            Subject::Usd => {
                self.confirm_source(Subject::Usd)?;
                self.usd_geometry.clone().ok_or_else(|| {
                    DccStageError::Usd(
                        self.usd_geometry_error
                            .clone()
                            .unwrap_or_else(|| "no renderable USD mesh".into()),
                    )
                })
            }
        }
    }

    fn describe(&self, subject: Subject) -> String {
        let label = subject.label();
        let proxy = if subject == Subject::Rig && self.state.rig_asset_path.is_some() {
            " proxy"
        } else {
            ""
        };
        let Some(binding) = self.references.get(&subject) else {
            return if subject.path(&self.state).is_some() {
                format!("{label} not loaded{proxy}")
            } else {
                format!("{label} built-in")
            };
        };
        if subject.path(&self.state) != Some(binding.source.as_path()) {
            return format!("{label} changed{proxy}");
        }
        if let Some(problem) = &binding.problem {
            return format!("{label}{proxy} {problem}");
        }
        if subject == Subject::Usd && self.usd_geometry_error.is_some() {
            return "usd inspection only".into();
        }
        let evidence = if binding.unverified {
            " unverified"
        } else {
            ""
        };
        let textures = if binding.textures > 0 {
            format!(" textures={} (material proxy)", binding.textures)
        } else {
            String::new()
        };
        format!("{label} loaded{proxy}{evidence}{textures}")
    }

    // Called for every draw. Check disk contents on load and before rendering,
    // never from the inspector's paint loop.
    pub(crate) fn inspector_status(&self) -> String {
        let ik = if self.state.foot_ik.enabled {
            "on"
        } else {
            "off"
        };
        format!(
            "DCC {} t={:.2}s ik={ik} {}",
            self.describe(self.subject()),
            self.state.scrub_time_sec,
            self.state.active_clip_name
        )
    }

    fn live_backend(&self) -> &'static str {
        self.usd_inspection
            .as_ref()
            .map(|inspection| usd_backend_to_str(inspection.active_backend))
            .unwrap_or("none")
    }

    fn active_mesh_stats(&self) -> (usize, usize, usize, Aabb3) {
        match self.subject() {
            Subject::Usd => self
                .usd_geometry
                .as_ref()
                .map(|g| (0, g.total_vertices, g.total_triangles, g.bounds)),
            Subject::Character => self
                .character_summary
                .as_ref()
                .map(|c| (0, c.vertex_count, c.triangle_count, c.bounds)),
            Subject::Rig => self.last_pose.as_ref().map(|p| {
                (
                    p.bone_names.len(),
                    p.skinned_positions.len(),
                    p.indices.len(),
                    p.bounds,
                )
            }),
        }
        .unwrap_or((
            0,
            0,
            0,
            Aabb3 {
                min: [0.0; 3],
                max: [0.0; 3],
            },
        ))
    }

    /// Returns a concise human-readable status line suitable for Studio mode panels.
    #[must_use]
    pub fn status_summary(&self) -> String {
        let (_, verts, tris, _) = self.active_mesh_stats();
        let mut sources = vec![self.describe(self.subject())];
        for subject in [Subject::Usd, Subject::Rig, Subject::Character] {
            if subject != self.subject() && subject.path(&self.state).is_some() {
                sources.push(self.describe(subject));
            }
        }
        format!(
            "stage={} clip={} t={:.2}s usd={} verts={} tris={} subject={}",
            self.state.stage_name,
            self.state.active_clip_name,
            self.state.scrub_time_sec,
            self.live_backend(),
            verts,
            tris,
            sources.join(", ")
        )
    }

    /// Produces a 100% deterministic byte descriptor for the active DCC stage mesh suitable for
    /// `AssetDb` upsert idempotence (no timestamps, randomness, or host-specific paths).
    #[must_use]
    pub fn deterministic_mesh_descriptor_bytes(&self) -> Vec<u8> {
        let (bones, verts, tris, bounds) = self.active_mesh_stats();
        let (bmin, bmax) = (bounds.min, bounds.max);
        format!(
            "dcc_stage=v{};stage={};clip={};t={:.4};usd={};bones={};verts={};tris={};min={:.4},{:.4},{:.4};max={:.4},{:.4},{:.4}",
            self.state.schema_version,
            self.state.stage_name,
            self.state.active_clip_name,
            self.state.scrub_time_sec,
            self.live_backend(),
            bones,
            verts,
            tris,
            bmin[0],
            bmin[1],
            bmin[2],
            bmax[0],
            bmax[1],
            bmax[2],
        )
        .into_bytes()
    }

    /// Serializes this session's [`DccStageState`] to deterministic pretty-printed JSON.
    pub fn to_json_string(&self) -> Result<String, DccStageError> {
        self.state.to_json_string()
    }

    /// Reconstructs a live [`DccStageSession`] from a validated [`DccStageState`],
    /// re-hydrating referenced regular non-symlink USD, rig, and character files when present
    /// on disk and evaluating the DQS-skinned pose at `state.scrub_time_sec`.
    pub fn from_state(state: DccStageState) -> Result<Self, DccStageError> {
        Self::restore(state, None, None)
    }

    pub(crate) fn restore(
        state: DccStageState,
        policy: Option<&FilePolicy>,
        index: Option<(&Path, &ArtifactIndex)>,
    ) -> Result<Self, DccStageError> {
        state.validate()?;
        let context = SourceContext {
            policy,
            index,
            restoring: true,
        };
        if let Some(policy) = policy {
            for subject in [Subject::Usd, Subject::Rig, Subject::Character] {
                if let Some(path) = subject.path(&state) {
                    policy.check(path).map_err(DccStageError::Persistence)?;
                }
            }
        }
        let mut session = Self::new()?;
        session.state = state;
        session.policy = policy.cloned();

        if let Some(path) = Subject::Usd.path(&session.state) {
            let (references, source) = read_usd_source(
                path,
                session.state.usd_backend_preference,
                session.state.usd_time_code,
                context,
            )?;
            session.references.insert(Subject::Usd, references);
            if let Some(source) = source {
                session.install_usd(source);
            }
        }
        if let Some(path) = Subject::Rig.path(&session.state) {
            let references = if is_gltf(path) {
                let (mut references, asset) = read_gltf_source(path, context)?;
                let clip = &session.state.active_clip_name;
                if asset.as_ref().is_some_and(|asset| {
                    !asset.imported.clips.is_empty()
                        && !asset.imported.clips.iter().any(|c| &c.name == clip)
                }) {
                    references.problem = Some(format!("missing rig clip {clip}"));
                } else {
                    session.gltf_rig = asset;
                }
                references
            } else {
                let (mut references, rig) =
                    StageReferences::load(Subject::Rig, path, context, |_| {
                        load_rig_project_file(path)
                    })?;
                if let Some((project, rest_mesh)) = rig {
                    if project.weights.vertex_count != rest_mesh.positions.len() {
                        references.problem = Some("rig skin does not match the proxy mesh".into());
                    }
                    session.rig_project = project;
                    session.rig_rest_mesh = rest_mesh;
                }
                references
            };
            session.references.insert(Subject::Rig, references);
        }
        if let Some(path) = Subject::Character.path(&session.state) {
            let (references, asset) = read_character_source(path, context)?;
            session.references.insert(Subject::Character, references);
            if let Some(asset) = asset {
                let summary = summarize_open_character(
                    &asset,
                    DccCharacterSource::OpenCharacterFile(path.to_owned()),
                )?;
                session.open_character = Some(asset);
                session.character_summary = Some(summary);
            }
        }

        // Retain a scrub-capable preview even if the named rig is offline.
        // The source check prevents exposing it as the missing artist mesh.
        let t = session.state.scrub_time_sec;
        let _ = session.scrub_pose(t)?;
        Ok(session)
    }

    /// Parses [`DccStageState`] JSON and reconstructs a live [`DccStageSession`].
    pub fn from_json_str(raw: &str) -> Result<Self, DccStageError> {
        let state = DccStageState::from_json_string(raw)?;
        Self::from_state(state)
    }

    /// Saves [`DccStageState`] to `path`.
    pub fn save_state(&self, path: &Path) -> Result<(), DccStageError> {
        self.state.save_to_file(path)
    }

    /// Loads [`DccStageState`] from `path` and re-hydrates referenced USD, rig, and character files when present.
    pub fn load_state(path: &Path) -> Result<Self, DccStageError> {
        let state = DccStageState::load_from_file(path)?;
        Self::from_state(state)
    }
}

// ---------------------------------------------------------------------------
// Internal Math & JSON Helpers
// ---------------------------------------------------------------------------

fn transform_point_f64(m: &[[f64; 4]; 4], p: [f32; 3]) -> [f32; 3] {
    let x = f64::from(p[0]);
    let y = f64::from(p[1]);
    let z = f64::from(p[2]);
    [
        (m[0][0] * x + m[0][1] * y + m[0][2] * z + m[0][3]) as f32,
        (m[1][0] * x + m[1][1] * y + m[1][2] * z + m[1][3]) as f32,
        (m[2][0] * x + m[2][1] * y + m[2][2] * z + m[2][3]) as f32,
    ]
}

fn transform_normal_f64(m: &[[f64; 4]; 4], n: [f32; 3]) -> [f32; 3] {
    let x = f64::from(n[0]);
    let y = f64::from(n[1]);
    let z = f64::from(n[2]);
    let nx = m[0][0] * x + m[0][1] * y + m[0][2] * z;
    let ny = m[1][0] * x + m[1][1] * y + m[1][2] * z;
    let nz = m[2][0] * x + m[2][1] * y + m[2][2] * z;
    let len = (nx * nx + ny * ny + nz * nz).sqrt();
    if len > 1e-12 && len.is_finite() {
        [(nx / len) as f32, (ny / len) as f32, (nz / len) as f32]
    } else {
        [0.0, 1.0, 0.0]
    }
}

pub(crate) fn compute_vertex_normals(
    positions: &[[f32; 3]],
    indices: &[[u32; 3]],
) -> Vec<[f32; 3]> {
    let mut acc = vec![[0.0_f64; 3]; positions.len()];
    for &[i0, i1, i2] in indices {
        let p0 = positions[i0 as usize];
        let p1 = positions[i1 as usize];
        let p2 = positions[i2 as usize];
        let e1 = [
            f64::from(p1[0] - p0[0]),
            f64::from(p1[1] - p0[1]),
            f64::from(p1[2] - p0[2]),
        ];
        let e2 = [
            f64::from(p2[0] - p0[0]),
            f64::from(p2[1] - p0[1]),
            f64::from(p2[2] - p0[2]),
        ];
        let c = [
            e1[1] * e2[2] - e1[2] * e2[1],
            e1[2] * e2[0] - e1[0] * e2[2],
            e1[0] * e2[1] - e1[1] * e2[0],
        ];
        for idx in [i0 as usize, i1 as usize, i2 as usize] {
            acc[idx][0] += c[0];
            acc[idx][1] += c[1];
            acc[idx][2] += c[2];
        }
    }
    acc.into_iter()
        .map(|n| {
            let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
            if len > 1e-12 && len.is_finite() {
                [
                    (n[0] / len) as f32,
                    (n[1] / len) as f32,
                    (n[2] / len) as f32,
                ]
            } else {
                [0.0, 1.0, 0.0]
            }
        })
        .collect()
}

fn usd_backend_to_str(kind: UsdBackendKind) -> &'static str {
    match kind {
        UsdBackendKind::PureRust => "PureRust",
        UsdBackendKind::PixarNative => "PixarNative",
    }
}

fn parse_usd_backend(raw: &str) -> Result<UsdBackendKind, DccStageError> {
    match raw {
        "PureRust" => Ok(UsdBackendKind::PureRust),
        "PixarNative" => Ok(UsdBackendKind::PixarNative),
        other => Err(DccStageError::Persistence(format!(
            "unknown UsdBackendKind `{other}`"
        ))),
    }
}

fn opt_string_json(val: Option<&str>) -> JsonValue {
    match val {
        Some(s) => JsonValue::String(s.to_owned()),
        None => JsonValue::Null,
    }
}

fn opt_f64_json(val: Option<f64>) -> JsonValue {
    match val {
        Some(v) => JsonValue::Float(v),
        None => JsonValue::Null,
    }
}

fn vec3_f64_json(v: [f64; 3]) -> JsonValue {
    JsonValue::Array(vec![
        JsonValue::Float(v[0]),
        JsonValue::Float(v[1]),
        JsonValue::Float(v[2]),
    ])
}

fn req_str(obj: &BTreeMap<String, JsonValue>, key: &str) -> Result<String, DccStageError> {
    obj.get(key)
        .and_then(JsonValue::as_str)
        .map(str::to_owned)
        .ok_or_else(|| DccStageError::Persistence(format!("missing or invalid string `{key}`")))
}

fn opt_str(obj: &BTreeMap<String, JsonValue>, key: &str) -> Result<Option<String>, DccStageError> {
    match obj.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::String(s)) => Ok(Some(s.clone())),
        _ => Err(DccStageError::Persistence(format!(
            "expected string or null for `{key}`"
        ))),
    }
}

fn req_f64(obj: &BTreeMap<String, JsonValue>, key: &str) -> Result<f64, DccStageError> {
    obj.get(key)
        .and_then(JsonValue::as_f64)
        .ok_or_else(|| DccStageError::Persistence(format!("missing or invalid float `{key}`")))
}

fn opt_f64(obj: &BTreeMap<String, JsonValue>, key: &str) -> Result<Option<f64>, DccStageError> {
    match obj.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(v) => v.as_f64().map(Some).ok_or_else(|| {
            DccStageError::Persistence(format!("expected finite float or null for `{key}`"))
        }),
    }
}

fn req_bool(obj: &BTreeMap<String, JsonValue>, key: &str) -> Result<bool, DccStageError> {
    obj.get(key)
        .and_then(JsonValue::as_bool)
        .ok_or_else(|| DccStageError::Persistence(format!("missing or invalid bool `{key}`")))
}

fn check_referenced_asset_file(
    path: &Path,
    label: &str,
    policy: Option<&FilePolicy>,
) -> Result<bool, DccStageError> {
    if let Some(policy) = policy {
        policy.check(path).map_err(DccStageError::Persistence)?;
    }
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(DccStageError::Persistence(format!(
            "refusing symlinked {label} `{}`",
            path.display()
        ))),
        Ok(meta) if meta.is_file() => Ok(true),
        Ok(_) => Ok(false),
        Err(_) => Ok(false),
    }
}

fn validate_non_empty_str(s: &str, field: &str, max_bytes: usize) -> Result<(), DccStageError> {
    if s.trim().is_empty() {
        return Err(DccStageError::Persistence(format!(
            "`{field}` must not be empty"
        )));
    }
    if s.len() > max_bytes {
        return Err(DccStageError::Persistence(format!(
            "`{field}` exceeds max length ({} > {max_bytes} bytes)",
            s.len()
        )));
    }
    if s.contains('\0') {
        return Err(DccStageError::Persistence(format!(
            "`{field}` contains invalid NUL byte"
        )));
    }
    Ok(())
}

fn validate_vec3_bounded(v: &[f64; 3], field: &str) -> Result<(), DccStageError> {
    for (idx, &coord) in v.iter().enumerate() {
        if !coord.is_finite() || coord.abs() > MAX_IK_COORD {
            return Err(DccStageError::Persistence(format!(
                "`{field}[{idx}]` ({coord}) out of bounds (-{MAX_IK_COORD}..={MAX_IK_COORD})"
            )));
        }
    }
    Ok(())
}

fn reject_unknown_keys(
    obj: &BTreeMap<String, JsonValue>,
    allowed: &[&str],
    context: &str,
) -> Result<(), DccStageError> {
    for key in obj.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(DccStageError::Persistence(format!(
                "unknown field `{key}` in {context}"
            )));
        }
    }
    Ok(())
}

fn req_vec3_f64(obj: &BTreeMap<String, JsonValue>, key: &str) -> Result<[f64; 3], DccStageError> {
    let arr = obj
        .get(key)
        .and_then(JsonValue::as_array)
        .ok_or_else(|| DccStageError::Persistence(format!("missing array `{key}`")))?;
    if arr.len() != 3 {
        return Err(DccStageError::Persistence(format!(
            "expected 3 elements in `{key}`"
        )));
    }
    Ok([
        arr[0]
            .as_f64()
            .ok_or_else(|| DccStageError::Persistence(format!("bad float `{key}[0]`")))?,
        arr[1]
            .as_f64()
            .ok_or_else(|| DccStageError::Persistence(format!("bad float `{key}[1]`")))?,
        arr[2]
            .as_f64()
            .ok_or_else(|| DccStageError::Persistence(format!("bad float `{key}[2]`")))?,
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn forge_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("host/desktop-studio sits two levels below forge root")
            .to_path_buf()
    }

    fn temp_test_path(file_name: &str) -> PathBuf {
        let mut p = std::env::temp_dir();
        let pid = std::process::id();
        p.push(format!("broadsword_dcc_stage_{pid}_{file_name}"));
        p
    }

    fn build_minimal_glb_bytes(with_vrm_ext: bool) -> Vec<u8> {
        let positions: [[f32; 3]; 3] = [[0.0, 0.0, 0.0], [0.6, 0.0, 0.0], [0.3, 1.2, 0.2]];
        let indices: [u16; 3] = [0, 1, 2];

        let mut bin = Vec::new();
        for p in &positions {
            for c in p {
                bin.extend_from_slice(&c.to_le_bytes());
            }
        }
        let idx_offset = bin.len();
        for i in &indices {
            bin.extend_from_slice(&i.to_le_bytes());
        }
        while !bin.len().is_multiple_of(4) {
            bin.push(0);
        }

        let vrm_block = if with_vrm_ext {
            r#","extensions":{"VRM":{"specVersion":"0.0","meta":{"title":"TestVrmHero","author":"ForgeTest","licenseName":"CC0"},"humanoid":{"humanBones":[{"bone":"hips","node":0}]}}}"#
        } else {
            ""
        };
        let mut json = format!(
            r#"{{"asset":{{"version":"2.0"}},"buffers":[{{"byteLength":{}}}],"bufferViews":[{{"buffer":0,"byteOffset":0,"byteLength":36}},{{"buffer":0,"byteOffset":{},"byteLength":6}}],"accessors":[{{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3","min":[0,0,0],"max":[0.6,1.2,0.2]}},{{"bufferView":1,"componentType":5123,"count":3,"type":"SCALAR"}}],"materials":[{{"name":"F00_Face_SKIN","pbrMetallicRoughness":{{"baseColorFactor":[0.88,0.72,0.64,1.0],"metallicFactor":0.0,"roughnessFactor":0.42}}}}],"meshes":[{{"name":"Face.baked","primitives":[{{"attributes":{{"POSITION":0}},"indices":1,"material":0}}]}}],"nodes":[{{"name":"HeroRoot","mesh":0}}],"scenes":[{{"nodes":[0]}}],"scene":0{}}}"#,
            bin.len(),
            idx_offset,
            vrm_block
        )
        .into_bytes();
        while !json.len().is_multiple_of(4) {
            json.push(b' ');
        }

        let total_len = 12 + 8 + json.len() + 8 + bin.len();
        let mut glb = Vec::with_capacity(total_len);
        glb.extend_from_slice(b"glTF");
        glb.extend_from_slice(&2_u32.to_le_bytes());
        glb.extend_from_slice(&(total_len as u32).to_le_bytes());
        glb.extend_from_slice(&(json.len() as u32).to_le_bytes());
        glb.extend_from_slice(&0x4E4F_534A_u32.to_le_bytes());
        glb.extend_from_slice(&json);
        glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        glb.extend_from_slice(&0x004E_4942_u32.to_le_bytes());
        glb.extend_from_slice(&bin);
        glb
    }

    #[test]
    fn usd_stage_inspection_and_geometry_extraction() {
        let probe = probe_usd_backends();
        assert!(probe.pure_rust.available);

        let usda = forge_root().join("core/scene/tests/fixtures/usd/transforms.usda");
        assert!(
            usda.is_file(),
            "expected tracked fixture {}",
            usda.display()
        );

        let (inspection, geom) = load_usd_stage_with_geometry(&usda, None, None)
            .expect("USDA stage inspection and geometry extraction should succeed");
        assert_eq!(inspection.active_backend, probe.preferred_backend);
        assert!(inspection.mesh_count >= 1);
        assert!(inspection.total_triangles >= 2);
        assert!(inspection.prims.iter().any(|p| p.name == "quad"));
        let bounds = inspection
            .bounds
            .expect("USD stage should have mesh bounds");
        assert!(bounds.is_finite());
        assert_eq!(geom.source_kind, DccGeometrySourceKind::UsdStage);
        assert!(geom.total_triangles >= 2);
        assert!(geom.bounds.is_finite());

        // Explicit PureRust backend path also works cleanly.
        let pure_inspection =
            inspect_usd_stage(&usda, Some(UsdBackendKind::PureRust), None).expect("PureRust USD");
        assert_eq!(pure_inspection.active_backend, UsdBackendKind::PureRust);
        assert!(!pure_inspection.fallback_used);
    }

    #[test]
    fn rig_project_walk_clip_scrub_and_dqs_bounds_distinct() {
        let (project, rest_mesh) =
            default_biped_rig_project(1.0).expect("default biped rig project");
        let p0 = scrub_rig_project_pose(&project, &rest_mesh, 0.0, &[]).expect("pose t=0.0");
        let p1 = scrub_rig_project_pose(&project, &rest_mesh, 0.25, &[]).expect("pose t=0.25");
        let p2 = scrub_rig_project_pose(&project, &rest_mesh, 0.50, &[]).expect("pose t=0.50");

        assert!(p0.bounds.is_finite());
        assert!(p1.bounds.is_finite());
        assert!(p2.bounds.is_finite());
        assert!(
            p0.max_vertex_delta(&p1) > 0.05,
            "t=0.0 vs t=0.25 must deform"
        );
        assert!(
            p0.max_vertex_delta(&p2) > 0.05,
            "t=0.0 vs t=0.50 must deform"
        );
        assert_ne!(
            p0.bounds, p1.bounds,
            "walk bounds should vary across timestamps"
        );

        // Verify explicit 2-bone IK target override alters the pose.
        let ik_targets = vec![DccIkTarget {
            effector: "foot_l".to_owned(),
            target: [-0.14, 0.32, 0.30],
            pole: [0.0, 0.0, 1.0],
            enabled: true,
        }];
        let p_ik =
            scrub_rig_project_pose(&project, &rest_mesh, 0.25, &ik_targets).expect("IK override");
        assert!(p_ik.bounds.is_finite());
        assert_eq!(p_ik.ik_report.as_ref().unwrap().solved_targets, 1);
        assert!(p_ik.max_vertex_delta(&p1) > 0.02);

        // Verify geometry handoff for dcc_lookdev.
        let geom = p_ik
            .to_stage_geometry("biped_scrub", None)
            .expect("stage geometry handoff");
        assert_eq!(geom.source_kind, DccGeometrySourceKind::SkinnedRig);
        assert!(geom.total_triangles > 100);
        assert!(geom.bounds.is_finite());
    }

    #[test]
    fn rigged_biped_gltf_ik_scrub_and_dqs_skinning() {
        let gltf_path =
            forge_root().join("platform/animation-core/tests/fixtures/rigged_biped.gltf");
        assert!(
            gltf_path.is_file(),
            "expected tracked fixture {}",
            gltf_path.display()
        );

        let asset = load_rigged_gltf(&gltf_path).expect("load rigged_biped.gltf");
        assert!(asset.clip_names().contains(&"walk".to_owned()));
        assert!(asset.clip_names().contains(&"run".to_owned()));

        let foot_ik = DccFootIkSettings {
            enabled: true,
            slope_deg: 5.0,
            sole_offset: 0.0,
        };
        let s0 = scrub_gltf_rig_pose(&asset, Some("walk"), 0.0, Some(&foot_ik), &[])
            .expect("gltf walk t=0.0");
        let s1 = scrub_gltf_rig_pose(&asset, Some("walk"), 0.35, Some(&foot_ik), &[])
            .expect("gltf walk t=0.35");

        assert!(s0.bounds.is_finite());
        assert!(s1.bounds.is_finite());
        assert!(
            s0.max_vertex_delta(&s1) > 0.01,
            "rigged_biped.gltf walk clip should produce distinct skinned meshes across timestamps"
        );
        assert_ne!(s0.bounds, s1.bounds);
        let rep = s1.ik_report.as_ref().expect("foot IK report");
        assert!(rep.max_ground_error.is_finite());
    }

    #[test]
    fn open_human_glb_and_vrm_ingest_and_geometry_extraction() {
        // 1. Tracked Khronos GLB fixture via load_open_character.
        let box_glb = forge_root().join("domains/render/render/tests/fixtures/khronos/Box/Box.glb");
        assert!(box_glb.is_file(), "expected Box.glb fixture");
        let (box_asset, box_summary) =
            load_open_character_asset(&box_glb).expect("load Box.glb via open_human");
        assert!(box_summary.triangle_count >= 12);
        assert!(box_summary.bounds.is_finite());
        let box_geom = extract_open_character_geometry(&box_asset, Some(&box_glb))
            .expect("extract Box.glb geometry");
        assert_eq!(box_geom.source_kind, DccGeometrySourceKind::OpenCharacter);
        assert!(box_geom.total_triangles >= 12);

        // 2. Synthesized VRM file on disk via load_open_character.
        let vrm_path = temp_test_path("starter_hero.vrm");
        fs::write(&vrm_path, build_minimal_glb_bytes(true)).expect("write temp vrm");
        let (vrm_asset, vrm_summary) =
            load_open_character_asset(&vrm_path).expect("load VRM via open_human");
        let _ = fs::remove_file(&vrm_path);

        assert!(vrm_summary.has_vrm_metadata);
        assert_eq!(vrm_summary.vrm_title.as_deref(), Some("TestVrmHero"));
        assert_eq!(vrm_summary.material_roles, vec![OpenMaterialRole::Skin]);
        let vrm_geom =
            extract_open_character_geometry(&vrm_asset, None).expect("extract VRM geometry");
        assert_eq!(vrm_geom.total_triangles, 1);
        assert!(vrm_geom.bounds.is_finite());
    }

    #[test]
    fn stage_state_json_and_session_round_trip() {
        let usda = forge_root().join("core/scene/tests/fixtures/usd/transforms.usda");
        let gltf =
            forge_root().join("platform/animation-core/tests/fixtures/rigged_biped.gltf");
        let box_glb = forge_root().join("domains/render/render/tests/fixtures/khronos/Box/Box.glb");

        let mut session = DccStageSession::new().expect("new DCC stage session");
        session.state.stage_name = "hero_walk_lookdev".to_owned();
        let _ = session
            .open_usd_stage(&usda, Some(UsdBackendKind::PureRust), Some(12.0))
            .expect("open USD");
        let _ = session.load_rig_gltf(&gltf).expect("load glTF rig");
        session.set_active_clip("walk").expect("select walk clip");
        session.state.foot_ik = DccFootIkSettings {
            enabled: true,
            slope_deg: 3.5,
            sole_offset: 0.02,
        };
        session.state.ik_targets.push(DccIkTarget {
            effector: "foot_l".to_owned(),
            target: [-0.1, 0.15, 0.22],
            pole: [0.0, 0.2, 1.0],
            enabled: true,
        });
        session.state.lookdev = DccLookdevCameraState {
            resolution: [320, 240],
            spp: 4,
            turntable_frames: 6,
            turntable_yaw_deg: 45.0,
            elevation_deg: 18.0,
            distance_scale: 2.4,
            focal_length_mm: 85.0,
            lighting_preset: "rim_key_studio".to_owned(),
        };
        let _ = session.load_open_character(&box_glb).expect("load GLB");
        let _ = session.scrub_pose(0.4).expect("scrub pose");

        let save_path = temp_test_path("stage_roundtrip.json");
        session.save_state(&save_path).expect("save stage state");
        let reloaded = DccStageSession::load_state(&save_path).expect("reload stage state");
        let _ = fs::remove_file(&save_path);

        assert_eq!(reloaded.state, session.state);
        assert!(reloaded.usd_inspection.is_some());
        assert!(reloaded.gltf_rig.is_some());
        assert!(reloaded.open_character.is_some());
        let p_orig = session.last_pose.as_ref().unwrap();
        let p_reloaded = reloaded.last_pose.as_ref().unwrap();
        assert!(p_orig.max_vertex_delta(p_reloaded) < 1e-5);
    }

    #[test]
    fn rig_project_file_round_trip_and_deterministic_mesh_descriptor() {
        let (project, _) = default_biped_rig_project(1.2).expect("default rig project");
        let rig_path = temp_test_path("biped.rigproj");
        save_rig_project_file(&project, &rig_path).expect("save rigproj");
        let (loaded, loaded_mesh) = load_rig_project_file(&rig_path).expect("load rigproj");
        let _ = fs::remove_file(&rig_path);

        assert_eq!(loaded.skeleton.bones.len(), project.skeleton.bones.len());
        assert_eq!(loaded.clip.period, project.clip.period);
        let pose = scrub_rig_project_pose(&loaded, &loaded_mesh, 0.3, &[]).expect("scrub loaded");
        assert!(pose.bounds.is_finite());

        // Verify deterministic_mesh_descriptor_bytes is byte-for-byte identical across sessions
        // (required for AssetDb upsert idempotence in interactive.rs / dcc_preview.rs).
        let mut s_a = DccStageSession::new().expect("session A");
        let s_b = DccStageSession::new().expect("session B");
        let desc_a0 = s_a.deterministic_mesh_descriptor_bytes();
        let desc_b0 = s_b.deterministic_mesh_descriptor_bytes();
        assert_eq!(desc_a0, desc_b0);
        assert!(s_a.status_summary().contains("clip=biped_walk"));

        let _ = s_a.scrub_pose(0.35).expect("scrub A");
        let desc_a1 = s_a.deterministic_mesh_descriptor_bytes();
        assert_ne!(desc_a0, desc_a1);
    }

    #[test]
    fn procedural_character_fallback_and_staged_usd_fixture() {
        let (proc_geom, proc_summary) =
            extract_procedural_character_geometry(0, 0).expect("procedural fallback");
        assert_eq!(
            proc_geom.source_kind,
            DccGeometrySourceKind::ProceduralCharacter
        );
        assert!(proc_geom.total_triangles > 0);
        assert!(proc_geom.bounds.is_finite());
        assert_eq!(proc_summary.triangle_count, proc_geom.total_triangles);

        // If GAP-01 openusd-fixtures are staged in this worktree, verify native PixarNative inspection.
        let staged_ball = forge_root().join("shared/native/openusd-fixtures/assets/Ball/Ball.usd");
        if staged_ball.is_file() {
            let insp =
                inspect_usd_stage(&staged_ball, None, None).expect("inspect staged Ball.usd");
            assert!(insp.mesh_count >= 1);
            assert!(insp.total_triangles >= 1);
            if insp.native_provisioned {
                assert_eq!(insp.active_backend, UsdBackendKind::PixarNative);
                assert!(!insp.fallback_used);
            }
        }
    }

    #[test]
    fn stage_state_rejects_out_of_bounds_lookdev_parameters() {
        let dir = temp_test_path("bounds_dir");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create bounds test dir");

        let base_json = DccStageState::default()
            .to_json_string()
            .expect("serialize default stage state");

        let bad_cases: &[(&str, &str, &str, &str)] = &[
            (
                "huge_width.json",
                "\"resolution\": [\n      512,\n      512\n    ]",
                "\"resolution\": [8192, 512]",
                "out of bounds",
            ),
            (
                "huge_height.json",
                "\"resolution\": [\n      512,\n      512\n    ]",
                "\"resolution\": [512, 100000]",
                "out of bounds",
            ),
            (
                "zero_width.json",
                "\"resolution\": [\n      512,\n      512\n    ]",
                "\"resolution\": [0, 512]",
                "out of bounds",
            ),
            (
                "huge_spp.json",
                "\"spp\": 8",
                "\"spp\": 50000",
                "out of bounds",
            ),
            (
                "huge_frames.json",
                "\"turntable_frames\": 4",
                "\"turntable_frames\": 512",
                "out of bounds",
            ),
        ];

        for &(name, needle, replacement, expected_err) in bad_cases {
            assert!(
                base_json.contains(needle),
                "test fixture pattern `{needle}` not found in serialized state"
            );
            let bad_json = base_json.replacen(needle, replacement, 1);
            let path = dir.join(name);
            fs::write(&path, &bad_json).expect("write crafted stage JSON");
            let err = DccStageState::load_from_file(&path)
                .expect_err(&format!("expected {name} to be rejected"));
            let msg = err.to_string();
            assert!(
                msg.contains(expected_err),
                "{name}: expected error containing `{expected_err}`, got `{msg}`"
            );
            let sess_err = DccStageSession::load_state(&path)
                .expect_err(&format!("expected session load of {name} to be rejected"));
            assert!(
                sess_err.to_string().contains(expected_err),
                "{name} session load error: {sess_err}"
            );
        }

        // Exact upper bounds remain accepted.
        let mut max_state = DccStageState::default();
        max_state.lookdev.resolution = [MAX_LOOKDEV_DIMENSION, MAX_LOOKDEV_DIMENSION];
        max_state.lookdev.spp = MAX_LOOKDEV_SPP;
        max_state.lookdev.turntable_frames = MAX_LOOKDEV_TURNTABLE_FRAMES;
        let max_path = dir.join("max_valid.json");
        max_state
            .save_to_file(&max_path)
            .expect("save max valid state");
        let loaded = DccStageState::load_from_file(&max_path).expect("load max valid state");
        assert_eq!(loaded, max_state);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stage_and_rig_writes_refuse_non_regular_and_symlink_targets() {
        let dir = temp_test_path("symlink_guard_dir");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create symlink guard test dir");

        let state = DccStageState::default();
        let (project, _) = default_biped_rig_project(1.0).expect("default rig");

        // Cross-platform: refuse writing to an existing directory path.
        let existing_dir = dir.join("not_a_file");
        fs::create_dir_all(&existing_dir).expect("create existing dir");
        let dir_err = state
            .save_to_file(&existing_dir)
            .expect_err("saving stage state over directory must fail");
        assert!(
            dir_err.to_string().contains("non-regular"),
            "unexpected error: {dir_err}"
        );
        let rig_dir_err = save_rig_project_file(&project, &existing_dir)
            .expect_err("saving rig project over directory must fail");
        assert!(
            rig_dir_err.to_string().contains("non-regular"),
            "unexpected error: {rig_dir_err}"
        );

        // Cross-platform: refuse oversized stage state JSON reads.
        let huge_path = dir.join("oversized.json");
        fs::write(
            &huge_path,
            vec![b' '; (MAX_STAGE_STATE_JSON_BYTES as usize) + 16],
        )
        .expect("write oversized file");
        let size_err = DccStageState::load_from_file(&huge_path)
            .expect_err("loading oversized stage JSON must fail");
        assert!(
            size_err.to_string().contains("exceeds max size"),
            "unexpected error: {size_err}"
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;

            let outside = dir.join("outside");
            fs::create_dir_all(&outside).expect("create outside dir");
            let sentinel = outside.join("sentinel.txt");
            fs::write(&sentinel, "DO_NOT_OVERWRITE").expect("write sentinel");

            // 1. Live symlink file target for DccStageState::save_to_file.
            let state_link = dir.join("state_link.json");
            symlink(&sentinel, &state_link).expect("symlink state target");
            let err = state
                .save_to_file(&state_link)
                .expect_err("must refuse symlink state target");
            assert!(err.to_string().contains("symlink"), "{err}");
            assert_eq!(
                fs::read_to_string(&sentinel).expect("read sentinel"),
                "DO_NOT_OVERWRITE"
            );

            // 2. Dangling symlink file target.
            let dangling_target = outside.join("must_not_be_created.json");
            let dangling_link = dir.join("dangling.json");
            symlink(&dangling_target, &dangling_link).expect("symlink dangling target");
            let err = state
                .save_to_file(&dangling_link)
                .expect_err("must refuse dangling symlink target");
            assert!(err.to_string().contains("symlink"), "{err}");
            assert!(!dangling_target.exists());

            // 3. Symlinked parent directory (including nested missing child dir).
            let linked_parent = dir.join("linked_parent");
            symlink(&outside, &linked_parent).expect("symlink parent dir");
            let err = state
                .save_to_file(&linked_parent.join("nested").join("state.json"))
                .expect_err("must refuse symlinked parent directory");
            assert!(err.to_string().contains("symlink"), "{err}");
            assert!(!outside.join("nested").exists());

            // 4. Symlinked target for save_rig_project_file.
            let rig_link = dir.join("rig_link.rigproj");
            symlink(&sentinel, &rig_link).expect("symlink rig target");
            let err = save_rig_project_file(&project, &rig_link)
                .expect_err("must refuse symlink rig project target");
            assert!(err.to_string().contains("symlink"), "{err}");
            assert_eq!(
                fs::read_to_string(&sentinel).expect("read sentinel"),
                "DO_NOT_OVERWRITE"
            );

            // 5. Symlinked state file read is also refused.
            let err = DccStageState::load_from_file(&state_link)
                .expect_err("must refuse symlinked state read");
            assert!(err.to_string().contains("symlink"), "{err}");
        }

        let _ = fs::remove_dir_all(&dir);
    }
}
