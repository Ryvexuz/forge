//! Backend-agnostic OpenUSD loading contract (`UsdBackend`) decoupling Broadsword's
//! renderers (`domains/render/path-tracer`, `domains/render/studio-render`) and scene
//! consumers from the underlying USD implementation (`PureRust` vs `PixarNative`).
//!
//! - [`PureRustUsdBackend`] delegates to [`crate::openusd_bridge`] (`openusd 0.9.0`).
//! - [`PixarNativeUsdBackend`] dynamically loads `bsw_usd_bridge.dll` (built opt-in via
//!   `core/scene/native/build_bridge.py` against `native/bsw_usd_c_abi.h`) through
//!   [`foundation::dynlib::DynLib`], or returns [`UsdBackendError::NotProvisioned`] when
//!   no native C-ABI bridge library is provisioned.

use crate::hierarchy::Node;
use crate::math::Mat4;
use crate::openusd_bridge::{
    OpenUsdError, UsdCameraProjectionData, UsdChannel, UsdLightKindData, UsdLoadOptions, UsdMesh,
    UsdPreviewSurfaceData, UsdPrimInfo, UsdSkeletonData, UsdSkinnedMeshBinding, UsdTextureRef,
    load_render_bundle,
};
use crate::scene::{Mesh, Scene};
use core::ffi::{CStr, c_char, c_void};
use foundation::dynlib::{DynLib, DynLibError};
#[cfg(target_os = "linux")]
use foundation::native::resolve_bridge_dir;
use foundation::native::{NativeLib, resolve_current_dir, resolve_from_manifest_or_cwd};
use std::collections::BTreeMap;
use std::ffi::CString;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// Environment variable pointing to an opt-in compiled `bsw_usd_bridge.dll` / `.so` / `.dylib`.
pub const ENV_USD_BRIDGE_DLL: &str = "FORGE_USD_BRIDGE_DLL";
const COMPAT_ENV_USD_BRIDGE_DLL: &str = "BROADSWORD_USD_BRIDGE_DLL";

/// Environment variable pointing to a Forge-relative directory containing the Linux sidecar
/// OpenUSD C-ABI bridge (`libpxr_usd_c_bridge.so`).
pub const ENV_OPENUSD_BRIDGE_DIR: &str = "FORGE_OPENUSD_BRIDGE_DIR";

#[cfg(target_os = "linux")]
const OPENUSD_BRIDGE_ID: &str = "openusd-native";
#[cfg(target_os = "linux")]
const LINUX_BRIDGE_LIB_NAME: &str = "libpxr_usd_c_bridge.so";
#[cfg(target_os = "linux")]
const LINUX_PRELOAD_LIBS: &[&str] = &[
    "libtbb.so.12",
    "libusd_tf.so",
    "libusd_gf.so",
    "libusd_vt.so",
    "libusd_plug.so",
    "libusd_ar.so",
    "libusd_sdf.so",
    "libusd_usd.so",
    "libusd_usdGeom.so",
    "libusd_usdLux.so",
    "libusd_usdShade.so",
    "libusd_usdSkel.so",
];

/// Version of `core/scene/native/bsw_usd_c_abi.h` expected by [`PixarNativeUsdBackend`].
pub const BSW_USD_C_ABI_VERSION: u32 = 1;

/// Selectable OpenUSD execution backend.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UsdBackendKind {
    /// Pure-Rust `openusd 0.9.0` + `openusd-schemas 0.9.0`.
    PureRust,
    /// Native Pixar C++ OpenUSD behind the versioned `bsw_usd_c_abi.h` dynamic bridge.
    PixarNative,
}

/// Feature and runtime capability summary reported by a [`UsdBackend`] implementation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsdBackendCapabilities {
    pub kind: UsdBackendKind,
    pub available: bool,
    pub backend_version: String,
    pub supports_usda: bool,
    pub supports_usdc: bool,
    pub supports_usdz: bool,
    pub supports_composition_arcs: bool,
    pub supports_cameras: bool,
    pub supports_lights: bool,
    pub supports_preview_surface: bool,
    pub supports_materialx: bool,
    pub supports_usd_skel: bool,
    pub supports_hydra: bool,
    pub supports_plugin_discovery: bool,
    pub supports_save: bool,
}

/// Errors produced by [`UsdBackend`] implementations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UsdBackendError {
    /// The selected backend (typically `PixarNative`) is not provisioned on this machine.
    NotProvisioned(String),
    /// Pure-Rust `openusd` bridge failure.
    Bridge(OpenUsdError),
    /// Dynamic library load or symbol lookup error.
    DynLib(String),
    /// C-ABI version mismatch between Rust host and native bridge DLL.
    AbiMismatch { expected: u32, found: u32 },
    /// Native C++ bridge returned an error status.
    NativeFailure(String),
    /// Path encoding or I/O error.
    InvalidPath(String),
}

impl fmt::Display for UsdBackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotProvisioned(msg) => write!(f, "not yet provisioned: {msg}"),
            Self::Bridge(err) => write!(f, "{err}"),
            Self::DynLib(msg) => write!(f, "native USD bridge load failed: {msg}"),
            Self::AbiMismatch { expected, found } => write!(
                f,
                "native USD bridge C-ABI mismatch: expected v{expected}, found v{found}"
            ),
            Self::NativeFailure(msg) => write!(f, "native USD bridge error: {msg}"),
            Self::InvalidPath(msg) => write!(f, "invalid path: {msg}"),
        }
    }
}

impl std::error::Error for UsdBackendError {}

impl From<OpenUsdError> for UsdBackendError {
    fn from(err: OpenUsdError) -> Self {
        Self::Bridge(err)
    }
}

impl From<DynLibError> for UsdBackendError {
    fn from(err: DynLibError) -> Self {
        match err {
            DynLibError::MissingFile { path } => Self::NotProvisioned(format!(
                "PixarNative USD bridge not found at {}",
                path.display()
            )),
            other => Self::DynLib(other.to_string()),
        }
    }
}

/// Stage-level units, frame range, and composition diagnostics.
#[derive(Clone, Debug, PartialEq)]
pub struct UsdStageMetrics {
    pub root_layer_id: String,
    pub default_prim: Option<String>,
    pub up_axis: Option<String>,
    pub meters_per_unit: Option<f64>,
    pub start_time_code: Option<f64>,
    pub end_time_code: Option<f64>,
    pub time_codes_per_second: Option<f64>,
    pub composition_errors: Vec<String>,
}

/// Projection mode for [`UsdCameraSpec`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsdCameraProjection {
    Perspective,
    Orthographic,
}

/// Composed `UsdGeomCamera` specification ready for `path-tracer` and `studio-render`.
#[derive(Clone, Debug, PartialEq)]
pub struct UsdCameraSpec {
    pub path: String,
    pub world_transform_f64: [[f64; 4]; 4],
    pub world_transform: Mat4,
    pub visible: bool,
    pub projection: UsdCameraProjection,
    pub focal_length: f32,
    pub horizontal_aperture: f32,
    pub vertical_aperture: f32,
    pub horizontal_aperture_offset: f32,
    pub vertical_aperture_offset: f32,
    pub f_stop: f32,
    pub focus_distance: f32,
    pub near_clip: f32,
    pub far_clip: f32,
}

impl UsdCameraSpec {
    /// Vertical field of view in degrees derived from `vertical_aperture` and `focal_length`.
    #[must_use]
    pub fn fov_y_deg(&self) -> f64 {
        let fl = f64::from(self.focal_length).max(1e-4);
        let ap = f64::from(self.vertical_aperture).max(1e-4);
        2.0 * (ap / (2.0 * fl)).atan().to_degrees()
    }

    /// Horizontal field of view in degrees derived from `horizontal_aperture` and `focal_length`.
    #[must_use]
    pub fn fov_x_deg(&self) -> f64 {
        let fl = f64::from(self.focal_length).max(1e-4);
        let ap = f64::from(self.horizontal_aperture).max(1e-4);
        2.0 * (ap / (2.0 * fl)).atan().to_degrees()
    }

    /// Camera world-space eye position extracted from `world_transform_f64`.
    #[must_use]
    pub fn world_eye(&self) -> [f64; 3] {
        [
            self.world_transform_f64[0][3],
            self.world_transform_f64[1][3],
            self.world_transform_f64[2][3],
        ]
    }

    /// Camera world-space forward direction (`-Z` in USD camera local coordinates), normalized.
    #[must_use]
    pub fn world_forward(&self) -> [f64; 3] {
        normalize3([
            -self.world_transform_f64[0][2],
            -self.world_transform_f64[1][2],
            -self.world_transform_f64[2][2],
        ])
    }

    /// Camera world-space up direction (`+Y` in USD camera local coordinates), normalized.
    #[must_use]
    pub fn world_up(&self) -> [f64; 3] {
        normalize3([
            self.world_transform_f64[0][1],
            self.world_transform_f64[1][1],
            self.world_transform_f64[2][1],
        ])
    }
}

/// Typed `UsdLux` light specialization.
#[derive(Clone, Debug, PartialEq)]
pub enum UsdLightKind {
    RectLight {
        width: f32,
        height: f32,
        texture_file: Option<UsdTextureRef>,
    },
    DistantLight {
        angle_deg: f32,
    },
    DomeLight {
        texture_file: Option<UsdTextureRef>,
        texture_format: Option<String>,
    },
    SphereLight {
        radius: f32,
        treat_as_point: bool,
    },
}

/// Composed `UsdLux` light specification ready for `path-tracer` and `studio-render`.
#[derive(Clone, Debug, PartialEq)]
pub struct UsdLightSpec {
    pub path: String,
    pub world_transform_f64: [[f64; 4]; 4],
    pub world_transform: Mat4,
    pub visible: bool,
    pub kind: UsdLightKind,
    pub color: [f32; 3],
    pub intensity: f32,
    pub exposure: f32,
    pub enable_color_temperature: bool,
    pub color_temperature: f32,
    pub normalize: bool,
}

impl UsdLightSpec {
    /// Linear emission scale combining `color`, `intensity`, and `2^exposure` (with
    /// approximate Planckian tint when `enable_color_temperature` is set).
    #[must_use]
    pub fn effective_radiance(&self) -> [f32; 3] {
        let scale = self.intensity * 2.0_f32.powf(self.exposure);
        let temp = if self.enable_color_temperature {
            kelvin_to_linear_rgb(self.color_temperature)
        } else {
            [1.0, 1.0, 1.0]
        };
        [
            self.color[0] * temp[0] * scale,
            self.color[1] * temp[1] * scale,
            self.color[2] * temp[2] * scale,
        ]
    }
}

/// Named texture binding discovered on a USD material shader network.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsdMaterialTextureBinding {
    pub channel: String,
    pub texture: UsdTextureRef,
}

/// MaterialX (`mtlx` context or `ND_*` node) metadata extracted from a `UsdShadeMaterial`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsdMaterialXMetadata {
    pub render_context: String,
    pub shader_path: String,
    pub shader_id: Option<String>,
    pub node_def: Option<String>,
    pub inputs: Vec<(String, String)>,
    pub textures: Vec<UsdTextureRef>,
}

/// Unified material description combining `UsdPreviewSurface`, flattened texture bindings,
/// and optional MaterialX metadata.
#[derive(Clone, Debug, PartialEq)]
pub struct UsdMaterialSpec {
    pub path: String,
    pub preview_surface: Option<UsdPreviewSurfaceData>,
    pub texture_bindings: Vec<UsdMaterialTextureBinding>,
    pub materialx: Option<UsdMaterialXMetadata>,
}

/// One time-sampled `UsdSkel` joint/blend-shape evaluation at `time_code`.
#[derive(Clone, Debug, PartialEq)]
pub struct UsdSkelTimeSample {
    pub time_code: f64,
    pub local_joint_transforms_f64: Vec<[[f64; 4]; 4]>,
    pub skel_joint_transforms_f64: Vec<[[f64; 4]; 4]>,
    pub world_joint_transforms_f64: Vec<[[f64; 4]; 4]>,
    pub skinning_transforms_f64: Vec<[[f64; 4]; 4]>,
    pub blend_shape_weights: Vec<f32>,
}

/// Time-sampled skeletal animation track bound to a `UsdSkelSkeleton`.
#[derive(Clone, Debug, PartialEq)]
pub struct UsdSkelAnimationTrack {
    pub skeleton_path: String,
    pub joint_order: Vec<String>,
    pub blend_shape_order: Vec<String>,
    pub time_samples: Vec<UsdSkelTimeSample>,
}

/// Complete, `Send + Sync`, backend-agnostic renderable USD scene extracted for Broadsword.
#[derive(Clone, Debug, PartialEq)]
pub struct UsdRenderScene {
    pub backend: UsdBackendKind,
    pub metrics: UsdStageMetrics,
    pub prims: Vec<UsdPrimInfo>,
    pub meshes: Vec<UsdMesh>,
    pub cameras: Vec<UsdCameraSpec>,
    pub lights: Vec<UsdLightSpec>,
    pub materials: Vec<UsdMaterialSpec>,
    pub skeletons: Vec<UsdSkeletonData>,
    pub skel_tracks: Vec<UsdSkelAnimationTrack>,
    pub skinned_bindings: Vec<UsdSkinnedMeshBinding>,
}

impl UsdRenderScene {
    /// Returns the first visible camera (or first camera if all are invisible), if any.
    #[must_use]
    pub fn primary_camera(&self) -> Option<&UsdCameraSpec> {
        self.cameras
            .iter()
            .find(|c| c.visible)
            .or_else(|| self.cameras.first())
    }

    /// Total authored vertex count across all extracted meshes.
    #[must_use]
    pub fn total_vertex_count(&self) -> usize {
        self.meshes.iter().map(|m| m.points.len()).sum()
    }

    /// Total polygon face count across all extracted meshes.
    #[must_use]
    pub fn total_face_count(&self) -> usize {
        self.meshes.iter().map(|m| m.face_vertex_counts.len()).sum()
    }

    /// Total triangulated triangle count across all extracted meshes.
    #[must_use]
    pub fn total_triangle_count(&self) -> usize {
        self.meshes
            .iter()
            .map(|m| m.triangle_indices.len() / 3)
            .sum()
    }

    /// Convert extracted hierarchy and triangulated meshes into Broadsword's [`Scene`].
    pub fn to_scene(&self) -> Result<Scene, UsdBackendError> {
        let mut scene = Scene::default();
        let mut path_to_node = BTreeMap::new();
        for prim in &self.prims {
            let parent = prim
                .parent_path
                .as_deref()
                .and_then(|p| path_to_node.get(p).copied());
            let node_idx = scene.hierarchy.nodes.len();
            scene.hierarchy.nodes.push(Node {
                parent,
                mesh: None,
                transform: crate::transform::decompose_affine_trs(&prim.local_transform_f64),
            });
            path_to_node.insert(prim.path.as_str(), node_idx);
        }
        for usd_mesh in &self.meshes {
            let Some(&node_idx) = path_to_node.get(usd_mesh.path.as_str()) else {
                continue;
            };
            let mesh_idx = scene.meshes.len();
            scene.meshes.push(Mesh {
                positions: usd_mesh.points.clone(),
                indices: usd_mesh.triangle_indices.clone(),
            });
            let idx_u32 = u32::try_from(mesh_idx).map_err(|_| {
                UsdBackendError::Bridge(OpenUsdError::InvalidTopology(
                    "mesh count exceeded u32::MAX".into(),
                ))
            })?;
            scene.hierarchy.nodes[node_idx].mesh = Some(idx_u32);
        }
        Ok(scene)
    }
}

/// Abstract backend interface for loading composed OpenUSD stages into [`UsdRenderScene`].
pub trait UsdBackend: Send + Sync {
    fn kind(&self) -> UsdBackendKind;
    fn capabilities(&self) -> UsdBackendCapabilities;
    fn load_render_scene(
        &self,
        path: &Path,
        options: &UsdLoadOptions,
    ) -> Result<UsdRenderScene, UsdBackendError>;
}

/// Pure-Rust OpenUSD backend powered by `openusd 0.9.0` + `openusd-schemas 0.9.0`.
#[derive(Clone, Copy, Debug, Default)]
pub struct PureRustUsdBackend {
    /// Whether to sample all authored `UsdSkelAnimation` timeSamples when loading render scenes.
    pub extract_skel_time_samples: bool,
}

impl PureRustUsdBackend {
    #[must_use]
    pub const fn new(extract_skel_time_samples: bool) -> Self {
        Self {
            extract_skel_time_samples,
        }
    }
}

impl UsdBackend for PureRustUsdBackend {
    fn kind(&self) -> UsdBackendKind {
        UsdBackendKind::PureRust
    }

    fn capabilities(&self) -> UsdBackendCapabilities {
        UsdBackendCapabilities {
            kind: UsdBackendKind::PureRust,
            available: true,
            backend_version: "openusd 0.9.0 / openusd-schemas 0.9.0".to_owned(),
            supports_usda: true,
            supports_usdc: true,
            supports_usdz: true,
            supports_composition_arcs: true,
            supports_cameras: true,
            supports_lights: true,
            supports_preview_surface: true,
            supports_materialx: true,
            supports_usd_skel: true,
            supports_hydra: false,
            supports_plugin_discovery: false,
            supports_save: true,
        }
    }

    fn load_render_scene(
        &self,
        path: &Path,
        options: &UsdLoadOptions,
    ) -> Result<UsdRenderScene, UsdBackendError> {
        let mut bundle = load_render_bundle(path, options, self.extract_skel_time_samples)?;
        let snapshot = bundle.snapshot;
        let metrics = UsdStageMetrics {
            root_layer_id: snapshot.root_layer_id,
            default_prim: snapshot.default_prim,
            up_axis: snapshot.up_axis,
            meters_per_unit: snapshot.meters_per_unit,
            start_time_code: snapshot.start_time_code,
            end_time_code: snapshot.end_time_code,
            time_codes_per_second: snapshot.time_codes_per_second,
            composition_errors: snapshot.composition_errors,
        };
        let cameras = bundle
            .cameras
            .into_iter()
            .map(|c| UsdCameraSpec {
                path: c.path,
                world_transform_f64: c.world_transform_f64,
                world_transform: c.world_transform,
                visible: c.visible,
                projection: match c.projection {
                    UsdCameraProjectionData::Perspective => UsdCameraProjection::Perspective,
                    UsdCameraProjectionData::Orthographic => UsdCameraProjection::Orthographic,
                },
                focal_length: c.focal_length,
                horizontal_aperture: c.horizontal_aperture,
                vertical_aperture: c.vertical_aperture,
                horizontal_aperture_offset: c.horizontal_aperture_offset,
                vertical_aperture_offset: c.vertical_aperture_offset,
                f_stop: c.f_stop,
                focus_distance: c.focus_distance,
                near_clip: c.near_clip,
                far_clip: c.far_clip,
            })
            .collect();
        let lights = bundle
            .lights
            .into_iter()
            .map(|l| UsdLightSpec {
                path: l.path,
                world_transform_f64: l.world_transform_f64,
                world_transform: l.world_transform,
                visible: l.visible,
                kind: match l.kind {
                    UsdLightKindData::Rect {
                        width,
                        height,
                        texture_file,
                    } => UsdLightKind::RectLight {
                        width,
                        height,
                        texture_file,
                    },
                    UsdLightKindData::Distant { angle_deg } => {
                        UsdLightKind::DistantLight { angle_deg }
                    }
                    UsdLightKindData::Dome {
                        texture_file,
                        texture_format,
                    } => UsdLightKind::DomeLight {
                        texture_file,
                        texture_format,
                    },
                    UsdLightKindData::Sphere {
                        radius,
                        treat_as_point,
                    } => UsdLightKind::SphereLight {
                        radius,
                        treat_as_point,
                    },
                },
                color: l.color,
                intensity: l.intensity,
                exposure: l.exposure,
                enable_color_temperature: l.enable_color_temperature,
                color_temperature: l.color_temperature,
                normalize: l.normalize,
            })
            .collect();
        let materials = snapshot
            .materials
            .into_iter()
            .map(|m| {
                let mtlx =
                    bundle
                        .materialx_by_path
                        .remove(&m.path)
                        .map(|mx| UsdMaterialXMetadata {
                            render_context: mx.render_context,
                            shader_path: mx.shader_path,
                            shader_id: mx.shader_id,
                            node_def: mx.node_def,
                            inputs: mx.inputs,
                            textures: mx.textures,
                        });
                let texture_bindings =
                    collect_texture_bindings(m.preview_surface.as_ref(), mtlx.as_ref());
                UsdMaterialSpec {
                    path: m.path,
                    preview_surface: m.preview_surface,
                    texture_bindings,
                    materialx: mtlx,
                }
            })
            .collect();
        let skel_tracks = bundle
            .skel_tracks
            .into_iter()
            .map(|tr| UsdSkelAnimationTrack {
                skeleton_path: tr.skeleton_path,
                joint_order: tr.joint_order,
                blend_shape_order: tr.blend_shape_order,
                time_samples: tr
                    .time_samples
                    .into_iter()
                    .map(|s| UsdSkelTimeSample {
                        time_code: s.time_code,
                        local_joint_transforms_f64: s.local_joint_transforms_f64,
                        skel_joint_transforms_f64: s.skel_joint_transforms_f64,
                        world_joint_transforms_f64: s.world_joint_transforms_f64,
                        skinning_transforms_f64: s.skinning_transforms_f64,
                        blend_shape_weights: s.blend_shape_weights,
                    })
                    .collect(),
            })
            .collect();

        Ok(UsdRenderScene {
            backend: UsdBackendKind::PureRust,
            metrics,
            prims: snapshot.prims,
            meshes: snapshot.meshes,
            cameras,
            lights,
            materials,
            skeletons: snapshot.skeletons,
            skel_tracks,
            skinned_bindings: snapshot.skinned_bindings,
        })
    }
}

/// Native Pixar C++ OpenUSD backend loaded dynamically via [`DynLib`] against
/// `core/scene/native/bsw_usd_c_abi.h`.
#[derive(Debug, Default)]
pub struct PixarNativeUsdBackend {
    explicit_dll_path: Option<PathBuf>,
    pub extract_skel_time_samples: bool,
}

impl PixarNativeUsdBackend {
    /// Discover the native bridge DLL via `BROADSWORD_USD_BRIDGE_DLL` (returns
    /// [`UsdBackendError::NotProvisioned`] when unset or missing).
    #[must_use]
    pub const fn new(extract_skel_time_samples: bool) -> Self {
        Self {
            explicit_dll_path: None,
            extract_skel_time_samples,
        }
    }

    /// Target an explicit `bsw_usd_bridge.dll` / `.so` / `.dylib` path.
    #[must_use]
    pub fn from_dll_path(path: impl Into<PathBuf>, extract_skel_time_samples: bool) -> Self {
        Self {
            explicit_dll_path: Some(path.into()),
            extract_skel_time_samples,
        }
    }

    fn resolve_dll_path(&self) -> Result<PathBuf, UsdBackendError> {
        if let Some(p) = &self.explicit_dll_path {
            if p.is_file() {
                return Ok(p.clone());
            }
            return Err(UsdBackendError::NotProvisioned(format!(
                "PixarNative USD bridge not found at {} (build via core/scene/native/build_bridge.py)",
                p.display()
            )));
        }
        for env_name in [ENV_USD_BRIDGE_DLL, COMPAT_ENV_USD_BRIDGE_DLL] {
            if let Ok(val) = std::env::var(env_name) {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    let p = PathBuf::from(trimmed);
                    if !p.is_absolute() {
                        return Err(UsdBackendError::NotProvisioned(format!(
                            "{env_name} must be an absolute path: {}",
                            p.display()
                        )));
                    }
                    if p.is_file() {
                        return Ok(p);
                    }
                    return Err(UsdBackendError::NotProvisioned(format!(
                        "{env_name} points to missing file {}",
                        p.display()
                    )));
                }
            }
        }
        #[cfg(target_os = "linux")]
        {
            let explicit_bridge_override = std::env::var(ENV_OPENUSD_BRIDGE_DIR)
                .ok()
                .is_some_and(|v| !v.is_empty());
            if let Some(openusd_dir) = locate_openusd_root() {
                let bridge_dir = resolve_bridge_dir(
                    &openusd_dir,
                    OPENUSD_BRIDGE_ID,
                    Some(ENV_OPENUSD_BRIDGE_DIR),
                    option_env!("CARGO_MANIFEST_DIR"),
                )
                .map_err(|err| {
                    UsdBackendError::NotProvisioned(format!(
                        "invalid OpenUSD bridge directory: {err}"
                    ))
                })?;
                let sidecar = bridge_dir.join(LINUX_BRIDGE_LIB_NAME);
                if sidecar.is_file() {
                    return Ok(sidecar);
                }
                if explicit_bridge_override {
                    return Err(UsdBackendError::NotProvisioned(format!(
                        "{ENV_OPENUSD_BRIDGE_DIR} points to missing bridge {}",
                        sidecar.display()
                    )));
                }
                for cand in native_bridge_candidates(&openusd_dir) {
                    if cand.is_file() {
                        return Ok(cand);
                    }
                }
            } else if explicit_bridge_override {
                return Err(UsdBackendError::NotProvisioned(format!(
                    "{ENV_OPENUSD_BRIDGE_DIR} is set, but OpenUSD SDK could not be resolved"
                )));
            }
        }
        #[cfg(not(target_os = "linux"))]
        if let Some(openusd_dir) = locate_openusd_root() {
            for cand in native_bridge_candidates(&openusd_dir) {
                if cand.is_file() {
                    return Ok(cand);
                }
            }
        }
        Err(UsdBackendError::NotProvisioned(format!(
            "PixarNative C++ OpenUSD bridge is not yet provisioned (run `python -I scripts/native_deps.py fetch openusd-native` + `core/scene/native/build_bridge.py`, or set {ENV_USD_BRIDGE_DLL})"
        )))
    }

    fn open_bridge(&self) -> Result<&'static NativeBridgeFns, UsdBackendError> {
        static BRIDGE_CACHE: OnceLock<Mutex<BTreeMap<PathBuf, &'static NativeBridgeFns>>> =
            OnceLock::new();
        let dll_path = self.resolve_dll_path()?;
        let cache = BRIDGE_CACHE.get_or_init(|| Mutex::new(BTreeMap::new()));
        {
            let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(&fns) = guard.get(&dll_path) {
                return Ok(fns);
            }
        }
        #[cfg(target_os = "linux")]
        let preloaded = preload_linux_openusd_libs()?;
        #[cfg(not(target_os = "linux"))]
        let preloaded: Vec<DynLib> = Vec::new();
        let lib = match (
            dll_path.parent(),
            dll_path.file_name().and_then(|s| s.to_str()),
        ) {
            (Some(dir), Some(name)) if !dir.as_os_str().is_empty() => {
                DynLib::open_in_dir(dir, name)?
            }
            _ => DynLib::open_path(&dll_path)?,
        };
        // SAFETY: Symbol signatures strictly match `core/scene/native/bsw_usd_c_abi.h` v1.
        let abi_version_fn: unsafe extern "C" fn() -> u32 =
            unsafe { lib.symbol_str("bsw_usd_abi_version") }?;
        // SAFETY: `abi_version_fn` has no pointer parameters and returns the C-ABI version constant.
        let found_abi = unsafe { abi_version_fn() };
        if found_abi != BSW_USD_C_ABI_VERSION {
            return Err(UsdBackendError::AbiMismatch {
                expected: BSW_USD_C_ABI_VERSION,
                found: found_abi,
            });
        }
        // SAFETY: Symbol signature matches `bsw_usd_c_abi.h` v1.
        let backend_info: unsafe extern "C" fn() -> BswUsdBackendInfoC =
            unsafe { lib.symbol_str("bsw_usd_backend_info") }?;
        // SAFETY: Symbol signature matches `bsw_usd_c_abi.h` v1.
        let load_render_scene: unsafe extern "C" fn(
            *const c_char,
            *const BswUsdLoadOptionsC,
            *mut BswUsdRenderSceneC,
            *mut *mut c_char,
        ) -> i32 = unsafe { lib.symbol_str("bsw_usd_load_render_scene") }?;
        // SAFETY: Symbol signature matches `bsw_usd_c_abi.h` v1.
        let free_render_scene: unsafe extern "C" fn(*mut BswUsdRenderSceneC) =
            unsafe { lib.symbol_str("bsw_usd_free_render_scene") }?;
        // SAFETY: Symbol signature matches `bsw_usd_c_abi.h` v1.
        let free_string: unsafe extern "C" fn(*mut c_char) =
            unsafe { lib.symbol_str("bsw_usd_free_string") }?;

        // Leak the OS module handles for process lifetime so Pixar OpenUSD C++ static
        // singletons (PlugRegistry, TfType, TBB) are never torn down and reloaded.
        let fns: &'static NativeBridgeFns = Box::leak(Box::new(NativeBridgeFns {
            _preloaded: preloaded.into_iter().map(DynLib::leak).collect(),
            _lib: lib.leak(),
            backend_info,
            load_render_scene,
            free_render_scene,
            free_string,
        }));
        let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        let entry = *guard.entry(dll_path).or_insert(fns);
        Ok(entry)
    }
}

impl UsdBackend for PixarNativeUsdBackend {
    fn kind(&self) -> UsdBackendKind {
        UsdBackendKind::PixarNative
    }

    fn capabilities(&self) -> UsdBackendCapabilities {
        match self.open_bridge() {
            Ok(fns) => {
                // SAFETY: `bsw_usd_backend_info` returns static POD pointers valid for library lifetime.
                let info = unsafe { (fns.backend_info)() };
                // SAFETY: `info.sdk_name` is a static NUL-terminated string or null.
                let sdk_name =
                    unsafe { cstr_opt(info.sdk_name) }.unwrap_or_else(|| "PixarNative".into());
                // SAFETY: `info.sdk_version` is a static NUL-terminated string or null.
                let sdk_ver = unsafe { cstr_opt(info.sdk_version) }.unwrap_or_default();
                UsdBackendCapabilities {
                    kind: UsdBackendKind::PixarNative,
                    available: true,
                    backend_version: format!("{sdk_name} {sdk_ver} (pxr {})", info.pxr_version),
                    supports_usda: true,
                    supports_usdc: true,
                    supports_usdz: true,
                    supports_composition_arcs: true,
                    supports_cameras: true,
                    supports_lights: true,
                    supports_preview_surface: true,
                    supports_materialx: info.supports_materialx != 0,
                    supports_usd_skel: true,
                    supports_hydra: info.supports_hydra != 0,
                    supports_plugin_discovery: info.supports_plugin_discovery != 0,
                    supports_save: true,
                }
            }
            Err(_) => UsdBackendCapabilities {
                kind: UsdBackendKind::PixarNative,
                available: false,
                backend_version: "not yet provisioned".to_owned(),
                supports_usda: true,
                supports_usdc: true,
                supports_usdz: true,
                supports_composition_arcs: true,
                supports_cameras: true,
                supports_lights: true,
                supports_preview_surface: true,
                supports_materialx: true,
                supports_usd_skel: true,
                supports_hydra: true,
                supports_plugin_discovery: true,
                supports_save: true,
            },
        }
    }

    fn load_render_scene(
        &self,
        path: &Path,
        options: &UsdLoadOptions,
    ) -> Result<UsdRenderScene, UsdBackendError> {
        let fns = self.open_bridge()?;
        let path_str = path
            .to_str()
            .ok_or_else(|| UsdBackendError::InvalidPath(path.display().to_string()))?;
        let c_path = CString::new(path_str)
            .map_err(|_| UsdBackendError::InvalidPath(path.display().to_string()))?;
        let mask_cstrings: Vec<CString> = options
            .population_mask
            .iter()
            .map(|s| {
                CString::new(s.as_str())
                    .map_err(|_| UsdBackendError::InvalidPath(format!("NUL in mask path: {s}")))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mask_ptrs: Vec<*const c_char> = mask_cstrings.iter().map(|c| c.as_ptr()).collect();

        let c_opts = BswUsdLoadOptionsC {
            abi_version: BSW_USD_C_ABI_VERSION,
            has_time_code: u8::from(options.time_code.is_some()),
            time_code: options.time_code.unwrap_or(0.0),
            load_payloads: u8::from(options.load_payloads),
            traverse_instance_proxies: u8::from(options.traverse_instance_proxies),
            extract_skel_time_samples: u8::from(self.extract_skel_time_samples),
            population_mask: if mask_ptrs.is_empty() {
                core::ptr::null()
            } else {
                mask_ptrs.as_ptr()
            },
            population_mask_count: mask_ptrs.len(),
        };

        let mut raw_scene = BswUsdRenderSceneC::default();
        let mut raw_err: *mut c_char = core::ptr::null_mut();
        // SAFETY: All pointers remain valid across the synchronous C call; `raw_scene` and
        // `raw_err` are freed deterministically below.
        let status = unsafe {
            (fns.load_render_scene)(c_path.as_ptr(), &c_opts, &mut raw_scene, &mut raw_err)
        };
        if !raw_err.is_null() {
            // SAFETY: `raw_err` is a NUL-terminated error string allocated by `bsw_usd_load_render_scene`.
            let msg = unsafe { CStr::from_ptr(raw_err) }
                .to_string_lossy()
                .into_owned();
            // SAFETY: `raw_err` must be freed via `fns.free_string`.
            unsafe { (fns.free_string)(raw_err) };
            // SAFETY: `raw_scene` is freed via `fns.free_render_scene` after partial/failed load.
            unsafe { (fns.free_render_scene)(&mut raw_scene) };
            return Err(UsdBackendError::NativeFailure(msg));
        }
        if status != 0 {
            // SAFETY: `raw_scene` is freed via `fns.free_render_scene` on non-zero status.
            unsafe { (fns.free_render_scene)(&mut raw_scene) };
            return Err(UsdBackendError::NativeFailure(format!(
                "native bridge returned status {status}"
            )));
        }

        struct SceneGuard<'a> {
            scene: BswUsdRenderSceneC,
            free_fn: unsafe extern "C" fn(*mut BswUsdRenderSceneC),
            _marker: core::marker::PhantomData<&'a NativeBridgeFns>,
        }
        impl Drop for SceneGuard<'_> {
            fn drop(&mut self) {
                // SAFETY: `self.scene` was initialized by `bsw_usd_load_render_scene`.
                unsafe { (self.free_fn)(&mut self.scene) };
            }
        }
        let guard = SceneGuard {
            scene: raw_scene,
            free_fn: fns.free_render_scene,
            _marker: core::marker::PhantomData,
        };
        // SAFETY: `guard.scene` is populated and valid for the duration of conversion.
        unsafe { convert_native_scene(&guard.scene) }
    }
}

/// Load a [`UsdRenderScene`] using the default [`PureRustUsdBackend`].
pub fn load_render_scene(
    path: &Path,
    options: &UsdLoadOptions,
) -> Result<UsdRenderScene, UsdBackendError> {
    PureRustUsdBackend::new(true).load_render_scene(path, options)
}

/// Load a [`UsdRenderScene`] using an explicit [`UsdBackendKind`].
pub fn load_render_scene_with(
    kind: UsdBackendKind,
    path: &Path,
    options: &UsdLoadOptions,
) -> Result<UsdRenderScene, UsdBackendError> {
    match kind {
        UsdBackendKind::PureRust => PureRustUsdBackend::new(true).load_render_scene(path, options),
        UsdBackendKind::PixarNative => {
            PixarNativeUsdBackend::new(true).load_render_scene(path, options)
        }
    }
}

fn locate_openusd_root() -> Option<PathBuf> {
    resolve_from_manifest_or_cwd(NativeLib::OpenUsd, option_env!("CARGO_MANIFEST_DIR"))
        .or_else(|_| resolve_current_dir(NativeLib::OpenUsd))
        .ok()
}

#[cfg(target_os = "linux")]
fn preload_linux_openusd_libs() -> Result<Vec<DynLib>, UsdBackendError> {
    let openusd_dir = locate_openusd_root().ok_or_else(|| {
        UsdBackendError::NotProvisioned(
            "OpenUSD SDK root could not be resolved for Linux runtime preload".to_owned(),
        )
    })?;
    let lib_dir = openusd_dir.join("lib");
    if !lib_dir.is_dir() {
        return Err(UsdBackendError::NotProvisioned(format!(
            "OpenUSD SDK lib directory not found at {}",
            lib_dir.display()
        )));
    }
    let mut libs = Vec::with_capacity(LINUX_PRELOAD_LIBS.len());
    for name in LINUX_PRELOAD_LIBS {
        let lib = DynLib::open_in_dir(&lib_dir, name).map_err(|err| match err {
            DynLibError::MissingFile { path } => UsdBackendError::NotProvisioned(format!(
                "OpenUSD runtime preload library `{name}` not found at {}",
                path.display()
            )),
            other => UsdBackendError::DynLib(format!(
                "failed to preload OpenUSD runtime `{name}` from {}: {other}",
                lib_dir.display()
            )),
        })?;
        libs.push(lib);
    }
    Ok(libs)
}

fn native_bridge_candidates(openusd_dir: &Path) -> Vec<PathBuf> {
    #[cfg(windows)]
    let names: &[&str] = &["bsw_usd_bridge.dll"];
    #[cfg(target_os = "macos")]
    let names: &[&str] = &["libbsw_usd_bridge.dylib"];
    #[cfg(all(unix, not(target_os = "macos")))]
    let names: &[&str] = &["libpxr_usd_c_bridge.so", "libbsw_usd_bridge.so"];

    let mut out = Vec::with_capacity(names.len() * 3);
    for lib_name in names {
        out.push(openusd_dir.join("Library").join("bin").join(lib_name));
        out.push(openusd_dir.join("bin").join(lib_name));
        out.push(openusd_dir.join("lib").join(lib_name));
    }
    out
}

/// Default stage file size threshold (32 MiB) above which [`UsdSelectionPolicy`] prefers
/// `PixarNative` when provisioned.
pub const DEFAULT_NATIVE_FILE_BYTES_THRESHOLD: u64 = 32 * 1024 * 1024;

/// Default prim-count threshold above which [`UsdSelectionPolicy`] prefers `PixarNative`
/// when provisioned.
pub const DEFAULT_NATIVE_PRIM_COUNT_THRESHOLD: usize = 25_000;

/// Policy governing automatic selection between [`PureRustUsdBackend`] and
/// [`PixarNativeUsdBackend`].
///
/// By default, [`UsdBackendSelector`] chooses `PureRust` whenever it is sufficient and
/// only escalates to `PixarNative` when it is provisioned AND requested for MaterialX/Hydra,
/// plugin discovery, or stages exceeding configured size/prim thresholds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsdSelectionPolicy {
    /// Optional explicit override forcing `PureRust` or `PixarNative`.
    pub forced_backend: Option<UsdBackendKind>,
    /// Escalate to `PixarNative` when MaterialX shading/execution is requested.
    pub prefer_native_for_materialx: bool,
    /// Escalate to `PixarNative` when Hydra rendering/imaging is requested.
    pub prefer_native_for_hydra: bool,
    /// Escalate to `PixarNative` when USD plugin/ArResolver discovery is requested.
    pub prefer_native_for_plugins: bool,
    /// Escalate to `PixarNative` when input stage file bytes meet or exceed this threshold.
    pub native_file_bytes_threshold: Option<u64>,
    /// Escalate to `PixarNative` when estimated prim count meets or exceeds this threshold.
    pub native_prim_count_threshold: Option<usize>,
    /// Fall back to `PureRust` with a capability notice when `PixarNative` is preferred (or
    /// forced when `allow_fallback_on_forced` is set) but `openusd-native` is not provisioned.
    pub allow_fallback_to_pure_rust: bool,
    /// Whether `UsdSkelAnimation` timeSamples should be sampled during scene extraction.
    pub extract_skel_time_samples: bool,
}

impl Default for UsdSelectionPolicy {
    fn default() -> Self {
        Self {
            forced_backend: None,
            prefer_native_for_materialx: true,
            prefer_native_for_hydra: true,
            prefer_native_for_plugins: true,
            native_file_bytes_threshold: Some(DEFAULT_NATIVE_FILE_BYTES_THRESHOLD),
            native_prim_count_threshold: Some(DEFAULT_NATIVE_PRIM_COUNT_THRESHOLD),
            allow_fallback_to_pure_rust: true,
            extract_skel_time_samples: true,
        }
    }
}

/// Workload and stage hints inspected by [`UsdBackendSelector::select`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UsdWorkloadHints {
    /// Caller requires full MaterialX stdlib/nodegraph evaluation.
    pub requires_materialx: bool,
    /// Caller requires Hydra rendering/imaging delegation.
    pub requires_hydra: bool,
    /// Caller requires USD `plugInfo.json` / custom `ArResolver` plugin discovery.
    pub requires_plugin_discovery: bool,
    /// Optional known/estimated prim count for the target stage.
    pub estimated_prim_count: Option<usize>,
    /// Optional explicit stage byte size (if `None`, `select` inspects `fs::metadata(path)`).
    pub stage_file_bytes: Option<u64>,
}

/// Outcome of [`UsdBackendSelector::select`] explaining the chosen backend and any fallback.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsdSelectionDecision {
    pub chosen: UsdBackendKind,
    pub native_provisioned: bool,
    pub fallback_used: bool,
    pub reason: String,
    pub capability_notice: Option<String>,
}

/// Policy-driven selector choosing between [`PureRustUsdBackend`] and [`PixarNativeUsdBackend`].
#[derive(Debug)]
pub struct UsdBackendSelector {
    policy: UsdSelectionPolicy,
    native_backend: PixarNativeUsdBackend,
}

impl Default for UsdBackendSelector {
    fn default() -> Self {
        Self::new(UsdSelectionPolicy::default())
    }
}

impl UsdBackendSelector {
    /// Create a selector using default `PixarNativeUsdBackend` discovery.
    #[must_use]
    pub fn new(policy: UsdSelectionPolicy) -> Self {
        let skel = policy.extract_skel_time_samples;
        Self {
            policy,
            native_backend: PixarNativeUsdBackend::new(skel),
        }
    }

    /// Create a selector with an explicit [`PixarNativeUsdBackend`] (e.g. targeting a custom DLL path).
    #[must_use]
    pub fn with_native_backend(
        policy: UsdSelectionPolicy,
        mut native_backend: PixarNativeUsdBackend,
    ) -> Self {
        native_backend.extract_skel_time_samples = policy.extract_skel_time_samples;
        Self {
            policy,
            native_backend,
        }
    }

    #[must_use]
    pub fn policy(&self) -> &UsdSelectionPolicy {
        &self.policy
    }

    /// Evaluate `policy` against `hints` and stage metadata, returning a [`UsdSelectionDecision`].
    #[must_use]
    pub fn select(&self, path: Option<&Path>, hints: &UsdWorkloadHints) -> UsdSelectionDecision {
        let native_caps = self.native_backend.capabilities();
        let native_provisioned = native_caps.available;

        if let Some(forced) = self.policy.forced_backend {
            return match forced {
                UsdBackendKind::PureRust => UsdSelectionDecision {
                    chosen: UsdBackendKind::PureRust,
                    native_provisioned,
                    fallback_used: false,
                    reason: "policy forced PureRust".to_owned(),
                    capability_notice: None,
                },
                UsdBackendKind::PixarNative if native_provisioned => UsdSelectionDecision {
                    chosen: UsdBackendKind::PixarNative,
                    native_provisioned: true,
                    fallback_used: false,
                    reason: "policy forced PixarNative".to_owned(),
                    capability_notice: None,
                },
                UsdBackendKind::PixarNative => {
                    let notice =
                        "PixarNative requested by policy, but optional openusd-native is not staged/built; falling back to PureRust"
                            .to_owned();
                    UsdSelectionDecision {
                        chosen: if self.policy.allow_fallback_to_pure_rust {
                            UsdBackendKind::PureRust
                        } else {
                            UsdBackendKind::PixarNative
                        },
                        native_provisioned: false,
                        fallback_used: self.policy.allow_fallback_to_pure_rust,
                        reason: "policy forced PixarNative (unprovisioned)".to_owned(),
                        capability_notice: Some(notice),
                    }
                }
            };
        }

        let mut triggers: Vec<String> = Vec::new();
        if hints.requires_hydra && self.policy.prefer_native_for_hydra {
            triggers.push("Hydra imaging requested".to_owned());
        }
        if hints.requires_materialx && self.policy.prefer_native_for_materialx {
            triggers.push("MaterialX shading requested".to_owned());
        }
        if hints.requires_plugin_discovery && self.policy.prefer_native_for_plugins {
            triggers.push("USD plugin discovery requested".to_owned());
        }
        if let (Some(est), Some(thresh)) = (
            hints.estimated_prim_count,
            self.policy.native_prim_count_threshold,
        ) && est >= thresh
        {
            triggers.push(format!("estimated prim count {est} >= threshold {thresh}"));
        }
        if let Some(byte_thresh) = self.policy.native_file_bytes_threshold {
            let file_bytes = hints
                .stage_file_bytes
                .or_else(|| path.and_then(|p| fs::metadata(p).ok().map(|m| m.len())));
            if let Some(bytes) = file_bytes
                && bytes >= byte_thresh
            {
                triggers.push(format!(
                    "stage size {bytes} bytes >= threshold {byte_thresh}"
                ));
            }
        }

        if triggers.is_empty() {
            return UsdSelectionDecision {
                chosen: UsdBackendKind::PureRust,
                native_provisioned,
                fallback_used: false,
                reason: "PureRust sufficient for stage and workload".to_owned(),
                capability_notice: None,
            };
        }

        let trigger_summary = triggers.join("; ");
        if native_provisioned {
            return UsdSelectionDecision {
                chosen: UsdBackendKind::PixarNative,
                native_provisioned: true,
                fallback_used: false,
                reason: format!("auto-selected PixarNative ({trigger_summary})"),
                capability_notice: None,
            };
        }

        let notice = format!(
            "PixarNative preferred ({trigger_summary}), but optional openusd-native is not provisioned; falling back to PureRust (run `python -I scripts/native_deps.py fetch openusd-native` + `core/scene/native/build_bridge.py` to enable)"
        );
        UsdSelectionDecision {
            chosen: if self.policy.allow_fallback_to_pure_rust {
                UsdBackendKind::PureRust
            } else {
                UsdBackendKind::PixarNative
            },
            native_provisioned: false,
            fallback_used: self.policy.allow_fallback_to_pure_rust,
            reason: format!("auto-select fallback to PureRust ({trigger_summary})"),
            capability_notice: Some(notice),
        }
    }

    /// Select a backend via [`Self::select`] and load `path` into [`UsdRenderScene`].
    pub fn load_render_scene(
        &self,
        path: &Path,
        options: &UsdLoadOptions,
        hints: &UsdWorkloadHints,
    ) -> Result<(UsdRenderScene, UsdSelectionDecision), UsdBackendError> {
        let decision = self.select(Some(path), hints);
        let scene = match decision.chosen {
            UsdBackendKind::PureRust => {
                PureRustUsdBackend::new(self.policy.extract_skel_time_samples)
                    .load_render_scene(path, options)?
            }
            UsdBackendKind::PixarNative => self.native_backend.load_render_scene(path, options)?,
        };
        Ok((scene, decision))
    }
}

/// Auto-select an OpenUSD backend using `policy` and `hints`, then load `path`.
pub fn load_render_scene_auto(
    path: &Path,
    options: &UsdLoadOptions,
    policy: &UsdSelectionPolicy,
    hints: &UsdWorkloadHints,
) -> Result<(UsdRenderScene, UsdSelectionDecision), UsdBackendError> {
    UsdBackendSelector::new(policy.clone()).load_render_scene(path, options, hints)
}

fn push_channel_tex<T>(
    bindings: &mut Vec<UsdMaterialTextureBinding>,
    channel: &str,
    ch: &UsdChannel<T>,
) {
    if let Some(tex) = ch.texture() {
        bindings.push(UsdMaterialTextureBinding {
            channel: channel.to_owned(),
            texture: tex.clone(),
        });
    }
}

fn collect_texture_bindings(
    preview: Option<&UsdPreviewSurfaceData>,
    mtlx: Option<&UsdMaterialXMetadata>,
) -> Vec<UsdMaterialTextureBinding> {
    let mut bindings = Vec::new();
    if let Some(ps) = preview {
        push_channel_tex(&mut bindings, "diffuseColor", &ps.diffuse_color);
        push_channel_tex(&mut bindings, "emissiveColor", &ps.emissive_color);
        push_channel_tex(&mut bindings, "specularColor", &ps.specular_color);
        push_channel_tex(&mut bindings, "metallic", &ps.metallic);
        push_channel_tex(&mut bindings, "roughness", &ps.roughness);
        push_channel_tex(&mut bindings, "clearcoat", &ps.clearcoat);
        push_channel_tex(&mut bindings, "clearcoatRoughness", &ps.clearcoat_roughness);
        push_channel_tex(&mut bindings, "opacity", &ps.opacity);
        push_channel_tex(&mut bindings, "opacityThreshold", &ps.opacity_threshold);
        push_channel_tex(&mut bindings, "ior", &ps.ior);
        push_channel_tex(&mut bindings, "normal", &ps.normal);
        push_channel_tex(&mut bindings, "occlusion", &ps.occlusion);
    }
    if let Some(mx) = mtlx {
        for (idx, tex) in mx.textures.iter().enumerate() {
            bindings.push(UsdMaterialTextureBinding {
                channel: format!("mtlx:{idx}"),
                texture: tex.clone(),
            });
        }
    }
    bindings
}

fn normalize3(v: [f64; 3]) -> [f64; 3] {
    foundation::vec::DVec3::from_array(v)
        .try_normalize(1e-12)
        .map_or([0.0, 0.0, -1.0], foundation::vec::DVec3::to_array)
}

/// Approximate Planckian color-temperature tint normalized to D65 (~6500K).
fn kelvin_to_linear_rgb(kelvin: f32) -> [f32; 3] {
    let temp = kelvin.clamp(1000.0, 40000.0) / 100.0;
    let r = if temp <= 66.0 {
        1.0
    } else {
        (329.698_73 * (temp - 60.0).powf(-0.133_204_76) / 255.0).clamp(0.0, 1.0)
    };
    let g = if temp <= 66.0 {
        ((99.470_8 * temp.ln() - 161.119_57) / 255.0).clamp(0.0, 1.0)
    } else {
        (288.122_16 * (temp - 60.0).powf(-0.075_514_85) / 255.0).clamp(0.0, 1.0)
    };
    let b = if temp >= 66.0 {
        1.0
    } else if temp <= 19.0 {
        0.0
    } else {
        ((138.517_73 * (temp - 10.0).ln() - 305.044_8) / 255.0).clamp(0.0, 1.0)
    };
    [r.powf(2.2), g.powf(2.2), b.powf(2.2)]
}

struct NativeBridgeFns {
    _preloaded: Vec<&'static DynLib>,
    _lib: &'static DynLib,
    backend_info: unsafe extern "C" fn() -> BswUsdBackendInfoC,
    load_render_scene: unsafe extern "C" fn(
        *const c_char,
        *const BswUsdLoadOptionsC,
        *mut BswUsdRenderSceneC,
        *mut *mut c_char,
    ) -> i32,
    free_render_scene: unsafe extern "C" fn(*mut BswUsdRenderSceneC),
    free_string: unsafe extern "C" fn(*mut c_char),
}

#[repr(C)]
struct BswUsdBackendInfoC {
    abi_version: u32,
    pxr_version: u32,
    sdk_name: *const c_char,
    sdk_version: *const c_char,
    supports_materialx: u8,
    supports_hydra: u8,
    supports_plugin_discovery: u8,
    reserved: u8,
}

#[repr(C)]
struct BswUsdLoadOptionsC {
    abi_version: u32,
    has_time_code: u8,
    time_code: f64,
    load_payloads: u8,
    traverse_instance_proxies: u8,
    extract_skel_time_samples: u8,
    population_mask: *const *const c_char,
    population_mask_count: usize,
}

#[repr(C)]
struct BswUsdStageMetricsC {
    root_layer_id: *const c_char,
    default_prim: *const c_char,
    up_axis: *const c_char,
    has_meters_per_unit: u8,
    meters_per_unit: f64,
    has_time_range: u8,
    start_time_code: f64,
    end_time_code: f64,
    time_codes_per_second: f64,
    composition_errors: *const *const c_char,
    composition_error_count: usize,
}

impl Default for BswUsdStageMetricsC {
    fn default() -> Self {
        Self {
            root_layer_id: core::ptr::null(),
            default_prim: core::ptr::null(),
            up_axis: core::ptr::null(),
            has_meters_per_unit: 0,
            meters_per_unit: 0.0,
            has_time_range: 0,
            start_time_code: 0.0,
            end_time_code: 0.0,
            time_codes_per_second: 0.0,
            composition_errors: core::ptr::null(),
            composition_error_count: 0,
        }
    }
}

#[repr(C)]
struct BswUsdPrimC {
    path: *const c_char,
    name: *const c_char,
    parent_path: *const c_char,
    type_name: *const c_char,
    is_instance: u8,
    is_instance_proxy: u8,
    visible: u8,
    local_transform: [f64; 16],
    world_transform: [f64; 16],
}

#[repr(C)]
struct BswUsdMeshC {
    path: *const c_char,
    world_transform: [f64; 16],
    visible: u8,
    double_sided: u8,
    orientation: *const c_char,
    material_path: *const c_char,
    points: *const f32,
    point_count: usize,
    face_vertex_counts: *const i32,
    face_count: usize,
    face_vertex_indices: *const i32,
    face_index_count: usize,
    triangle_indices: *const u32,
    triangle_corner_indices: *const u32,
    triangle_index_count: usize,
    normals_interp: i32,
    normals: *const f32,
    normal_count: usize,
    triangle_corner_normals: *const f32,
    triangle_corner_normal_count: usize,
    st_interp: i32,
    st_uvs: *const f32,
    st_uv_count: usize,
    triangle_corner_uvs: *const f32,
    triangle_corner_uv_count: usize,
}

#[repr(C)]
struct BswUsdCameraC {
    path: *const c_char,
    world_transform: [f64; 16],
    visible: u8,
    projection: i32,
    focal_length: f32,
    horizontal_aperture: f32,
    vertical_aperture: f32,
    horizontal_aperture_offset: f32,
    vertical_aperture_offset: f32,
    f_stop: f32,
    focus_distance: f32,
    near_clip: f32,
    far_clip: f32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct BswUsdTextureRefC {
    asset_path: *const c_char,
    resolved_path: *const c_char,
}

#[repr(C)]
struct BswUsdLightC {
    path: *const c_char,
    world_transform: [f64; 16],
    visible: u8,
    kind: i32,
    color: [f32; 3],
    intensity: f32,
    exposure: f32,
    enable_color_temperature: u8,
    color_temperature: f32,
    normalize: u8,
    width: f32,
    height: f32,
    radius: f32,
    angle_deg: f32,
    treat_as_point: u8,
    texture_format: *const c_char,
    texture_file: BswUsdTextureRefC,
}

#[repr(C)]
struct BswUsdChannelVec3C {
    kind: i32,
    value: [f32; 3],
    texture: BswUsdTextureRefC,
}

#[repr(C)]
struct BswUsdChannelF32C {
    kind: i32,
    value: f32,
    texture: BswUsdTextureRefC,
}

#[repr(C)]
struct BswUsdKeyValueC {
    key: *const c_char,
    value: *const c_char,
}

#[repr(C)]
struct BswUsdMaterialC {
    path: *const c_char,
    has_preview_surface: u8,
    preview_shader_path: *const c_char,
    diffuse_color: BswUsdChannelVec3C,
    emissive_color: BswUsdChannelVec3C,
    specular_color: BswUsdChannelVec3C,
    metallic: BswUsdChannelF32C,
    roughness: BswUsdChannelF32C,
    clearcoat: BswUsdChannelF32C,
    clearcoat_roughness: BswUsdChannelF32C,
    opacity: BswUsdChannelF32C,
    opacity_threshold: BswUsdChannelF32C,
    ior: BswUsdChannelF32C,
    normal: BswUsdChannelVec3C,
    occlusion: BswUsdChannelF32C,
    has_materialx: u8,
    mtlx_render_context: *const c_char,
    mtlx_shader_path: *const c_char,
    mtlx_shader_id: *const c_char,
    mtlx_node_def: *const c_char,
    mtlx_inputs: *const BswUsdKeyValueC,
    mtlx_input_count: usize,
    mtlx_textures: *const BswUsdTextureRefC,
    mtlx_texture_count: usize,
}

#[repr(C)]
struct BswUsdSkelTimeSampleC {
    time_code: f64,
    local_joint_transforms: *const f64,
    skel_joint_transforms: *const f64,
    world_joint_transforms: *const f64,
    skinning_transforms: *const f64,
    joint_matrix_count: usize,
    blend_shape_weights: *const f32,
    blend_shape_weight_count: usize,
}

#[repr(C)]
struct BswUsdSkeletonC {
    path: *const c_char,
    joints: *const *const c_char,
    joint_count: usize,
    parent_indices: *const i32,
    bind_transforms: *const f64,
    rest_local_transforms: *const f64,
    world_joint_transforms: *const f64,
    blend_shape_order: *const *const c_char,
    blend_shape_count: usize,
    time_samples: *const BswUsdSkelTimeSampleC,
    time_sample_count: usize,
}

#[repr(C)]
struct BswUsdSkinnedBindingC {
    mesh_path: *const c_char,
    skeleton_path: *const c_char,
    is_rigidly_deformed: u8,
    influences_per_component: usize,
    joint_indices: *const i32,
    joint_index_count: usize,
    joint_weights: *const f32,
    joint_weight_count: usize,
    geom_bind_transform: [f64; 16],
    skinning_method: *const c_char,
    joint_order: *const *const c_char,
    joint_order_count: usize,
    blend_shapes: *const *const c_char,
    blend_shape_count: usize,
}

#[repr(C)]
struct BswUsdRenderSceneC {
    abi_version: u32,
    metrics: BswUsdStageMetricsC,
    prims: *const BswUsdPrimC,
    prim_count: usize,
    meshes: *const BswUsdMeshC,
    mesh_count: usize,
    cameras: *const BswUsdCameraC,
    camera_count: usize,
    lights: *const BswUsdLightC,
    light_count: usize,
    materials: *const BswUsdMaterialC,
    material_count: usize,
    skeletons: *const BswUsdSkeletonC,
    skeleton_count: usize,
    skinned_bindings: *const BswUsdSkinnedBindingC,
    skinned_binding_count: usize,
    opaque: *mut c_void,
}

impl Default for BswUsdRenderSceneC {
    fn default() -> Self {
        Self {
            abi_version: 0,
            metrics: BswUsdStageMetricsC::default(),
            prims: core::ptr::null(),
            prim_count: 0,
            meshes: core::ptr::null(),
            mesh_count: 0,
            cameras: core::ptr::null(),
            camera_count: 0,
            lights: core::ptr::null(),
            light_count: 0,
            materials: core::ptr::null(),
            material_count: 0,
            skeletons: core::ptr::null(),
            skeleton_count: 0,
            skinned_bindings: core::ptr::null(),
            skinned_binding_count: 0,
            opaque: core::ptr::null_mut(),
        }
    }
}

unsafe fn cstr_opt(ptr: *const c_char) -> Option<String> {
    if ptr.is_null() {
        None
    } else {
        // SAFETY: Caller guarantees non-null `ptr` points to a valid NUL-terminated C string.
        Some(
            unsafe { CStr::from_ptr(ptr) }
                .to_string_lossy()
                .into_owned(),
        )
    }
}

unsafe fn cstr_req(ptr: *const c_char) -> String {
    // SAFETY: Caller upholds `cstr_opt` precondition on `ptr`.
    unsafe { cstr_opt(ptr) }.unwrap_or_default()
}

unsafe fn slice_from<'a, T>(ptr: *const T, len: usize) -> &'a [T] {
    if ptr.is_null() || len == 0 {
        &[]
    } else {
        // SAFETY: Caller guarantees `ptr` is valid and aligned for `len` initialized `T` items for `'a`.
        unsafe { core::slice::from_raw_parts(ptr, len) }
    }
}

fn flat_to_rows_f64(m: &[f64; 16]) -> [[f64; 4]; 4] {
    [
        [m[0], m[1], m[2], m[3]],
        [m[4], m[5], m[6], m[7]],
        [m[8], m[9], m[10], m[11]],
        [m[12], m[13], m[14], m[15]],
    ]
}

fn flat_to_mat4(m: &[f64; 16]) -> Mat4 {
    Mat4 {
        m: [
            [m[0] as f32, m[1] as f32, m[2] as f32, m[3] as f32],
            [m[4] as f32, m[5] as f32, m[6] as f32, m[7] as f32],
            [m[8] as f32, m[9] as f32, m[10] as f32, m[11] as f32],
            [m[12] as f32, m[13] as f32, m[14] as f32, m[15] as f32],
        ],
    }
}

fn mats_slice_to_rows(ptr: *const f64, count: usize) -> Vec<[[f64; 4]; 4]> {
    // SAFETY: Caller passes matrix array pointer from `BswUsdRenderSceneC` valid for `count * 16` `f64` values.
    let raw = unsafe { slice_from(ptr, count * 16) };
    raw.as_chunks::<16>()
        .0
        .iter()
        .map(flat_to_rows_f64)
        .collect()
}

fn decode_interp(code: i32) -> Option<crate::openusd_bridge::UsdInterpolation> {
    use crate::openusd_bridge::UsdInterpolation;
    match code {
        0 => Some(UsdInterpolation::Constant),
        1 => Some(UsdInterpolation::Uniform),
        2 => Some(UsdInterpolation::Varying),
        3 => Some(UsdInterpolation::Vertex),
        4 => Some(UsdInterpolation::FaceVarying),
        _ => None,
    }
}

unsafe fn convert_tex_ref(r: &BswUsdTextureRefC) -> Option<UsdTextureRef> {
    // SAFETY: Caller guarantees `r.asset_path` is null or a valid C string in the live scene buffer.
    let asset = unsafe { cstr_opt(r.asset_path) }?;
    if asset.is_empty() {
        return None;
    }
    Some(UsdTextureRef {
        asset_path: asset,
        // SAFETY: Caller guarantees `r.resolved_path` is null or a valid C string in the live scene buffer.
        resolved_path: unsafe { cstr_opt(r.resolved_path) },
    })
}

unsafe fn convert_vec3_ch(ch: &BswUsdChannelVec3C) -> UsdChannel<[f32; 3]> {
    match ch.kind {
        1 => UsdChannel::Value(ch.value),
        // SAFETY: Caller guarantees `ch.texture` C-string pointers are valid while the scene is alive.
        2 => match unsafe { convert_tex_ref(&ch.texture) } {
            Some(tex) => UsdChannel::Texture(tex),
            None => UsdChannel::Unset,
        },
        _ => UsdChannel::Unset,
    }
}

unsafe fn convert_f32_ch(ch: &BswUsdChannelF32C) -> UsdChannel<f32> {
    match ch.kind {
        1 => UsdChannel::Value(ch.value),
        // SAFETY: Caller guarantees `ch.texture` C-string pointers are valid while the scene is alive.
        2 => match unsafe { convert_tex_ref(&ch.texture) } {
            Some(tex) => UsdChannel::Texture(tex),
            None => UsdChannel::Unset,
        },
        _ => UsdChannel::Unset,
    }
}

unsafe fn convert_native_scene(
    raw: &BswUsdRenderSceneC,
) -> Result<UsdRenderScene, UsdBackendError> {
    if raw.abi_version != BSW_USD_C_ABI_VERSION {
        return Err(UsdBackendError::AbiMismatch {
            expected: BSW_USD_C_ABI_VERSION,
            found: raw.abi_version,
        });
    }

    // SAFETY: `raw` is kept alive by `SceneGuard`; all sub-pointers and counts originate from `bsw_usd_load_render_scene`.
    unsafe {
        let comp_errs = slice_from(
            raw.metrics.composition_errors,
            raw.metrics.composition_error_count,
        )
        .iter()
        .map(|&p| cstr_req(p))
        .collect();

        let metrics = UsdStageMetrics {
            root_layer_id: cstr_req(raw.metrics.root_layer_id),
            default_prim: cstr_opt(raw.metrics.default_prim),
            up_axis: cstr_opt(raw.metrics.up_axis),
            meters_per_unit: (raw.metrics.has_meters_per_unit != 0)
                .then_some(raw.metrics.meters_per_unit),
            start_time_code: (raw.metrics.has_time_range != 0)
                .then_some(raw.metrics.start_time_code),
            end_time_code: (raw.metrics.has_time_range != 0).then_some(raw.metrics.end_time_code),
            time_codes_per_second: (raw.metrics.has_time_range != 0)
                .then_some(raw.metrics.time_codes_per_second),
            composition_errors: comp_errs,
        };

        let prims = slice_from(raw.prims, raw.prim_count)
            .iter()
            .map(|p| UsdPrimInfo {
                path: cstr_req(p.path),
                name: cstr_req(p.name),
                parent_path: cstr_opt(p.parent_path),
                type_name: cstr_req(p.type_name),
                is_instance: p.is_instance != 0,
                is_instance_proxy: p.is_instance_proxy != 0,
                visible: p.visible != 0,
                local_transform_f64: flat_to_rows_f64(&p.local_transform),
                world_transform_f64: flat_to_rows_f64(&p.world_transform),
                world_transform: flat_to_mat4(&p.world_transform),
            })
            .collect();

        let meshes = slice_from(raw.meshes, raw.mesh_count)
            .iter()
            .map(|m| {
                let pts = slice_from(m.points, m.point_count * 3)
                    .as_chunks::<3>()
                    .0
                    .to_vec();
                let normals = slice_from(m.normals, m.normal_count * 3)
                    .as_chunks::<3>()
                    .0
                    .to_vec();
                let tri_normals = slice_from(
                    m.triangle_corner_normals,
                    m.triangle_corner_normal_count * 3,
                )
                .as_chunks::<3>()
                .0
                .to_vec();
                let st_uvs = slice_from(m.st_uvs, m.st_uv_count * 2)
                    .as_chunks::<2>()
                    .0
                    .to_vec();
                let tri_uvs = slice_from(m.triangle_corner_uvs, m.triangle_corner_uv_count * 2)
                    .as_chunks::<2>()
                    .0
                    .to_vec();

                UsdMesh {
                    path: cstr_req(m.path),
                    world_transform: flat_to_mat4(&m.world_transform),
                    world_transform_f64: flat_to_rows_f64(&m.world_transform),
                    visible: m.visible != 0,
                    double_sided: m.double_sided != 0,
                    orientation: cstr_opt(m.orientation)
                        .unwrap_or_else(|| "rightHanded".to_owned()),
                    points: pts,
                    face_vertex_counts: slice_from(m.face_vertex_counts, m.face_count).to_vec(),
                    face_vertex_indices: slice_from(m.face_vertex_indices, m.face_index_count)
                        .to_vec(),
                    triangle_indices: slice_from(m.triangle_indices, m.triangle_index_count)
                        .to_vec(),
                    triangle_corner_indices: slice_from(
                        m.triangle_corner_indices,
                        m.triangle_index_count,
                    )
                    .to_vec(),
                    normals_interpolation: decode_interp(m.normals_interp),
                    normals,
                    triangle_corner_normals: tri_normals,
                    st_interpolation: decode_interp(m.st_interp),
                    st_uvs,
                    triangle_corner_uvs: tri_uvs,
                    material_path: cstr_opt(m.material_path),
                }
            })
            .collect();

        let cameras = slice_from(raw.cameras, raw.camera_count)
            .iter()
            .map(|c| UsdCameraSpec {
                path: cstr_req(c.path),
                world_transform_f64: flat_to_rows_f64(&c.world_transform),
                world_transform: flat_to_mat4(&c.world_transform),
                visible: c.visible != 0,
                projection: if c.projection == 1 {
                    UsdCameraProjection::Orthographic
                } else {
                    UsdCameraProjection::Perspective
                },
                focal_length: c.focal_length,
                horizontal_aperture: c.horizontal_aperture,
                vertical_aperture: c.vertical_aperture,
                horizontal_aperture_offset: c.horizontal_aperture_offset,
                vertical_aperture_offset: c.vertical_aperture_offset,
                f_stop: c.f_stop,
                focus_distance: c.focus_distance,
                near_clip: c.near_clip,
                far_clip: c.far_clip,
            })
            .collect();

        let lights = slice_from(raw.lights, raw.light_count)
            .iter()
            .map(|l| {
                let tex = convert_tex_ref(&l.texture_file);
                let kind = match l.kind {
                    0 => UsdLightKind::RectLight {
                        width: l.width,
                        height: l.height,
                        texture_file: tex,
                    },
                    1 => UsdLightKind::DistantLight {
                        angle_deg: l.angle_deg,
                    },
                    2 => UsdLightKind::DomeLight {
                        texture_file: tex,
                        texture_format: cstr_opt(l.texture_format),
                    },
                    _ => UsdLightKind::SphereLight {
                        radius: l.radius,
                        treat_as_point: l.treat_as_point != 0,
                    },
                };
                UsdLightSpec {
                    path: cstr_req(l.path),
                    world_transform_f64: flat_to_rows_f64(&l.world_transform),
                    world_transform: flat_to_mat4(&l.world_transform),
                    visible: l.visible != 0,
                    kind,
                    color: l.color,
                    intensity: l.intensity,
                    exposure: l.exposure,
                    enable_color_temperature: l.enable_color_temperature != 0,
                    color_temperature: l.color_temperature,
                    normalize: l.normalize != 0,
                }
            })
            .collect();

        let materials = slice_from(raw.materials, raw.material_count)
            .iter()
            .map(|m| {
                let preview_surface = (m.has_preview_surface != 0).then(|| UsdPreviewSurfaceData {
                    shader_path: cstr_req(m.preview_shader_path),
                    diffuse_color: convert_vec3_ch(&m.diffuse_color),
                    emissive_color: convert_vec3_ch(&m.emissive_color),
                    specular_color: convert_vec3_ch(&m.specular_color),
                    metallic: convert_f32_ch(&m.metallic),
                    roughness: convert_f32_ch(&m.roughness),
                    clearcoat: convert_f32_ch(&m.clearcoat),
                    clearcoat_roughness: convert_f32_ch(&m.clearcoat_roughness),
                    opacity: convert_f32_ch(&m.opacity),
                    opacity_threshold: convert_f32_ch(&m.opacity_threshold),
                    ior: convert_f32_ch(&m.ior),
                    normal: convert_vec3_ch(&m.normal),
                    occlusion: convert_f32_ch(&m.occlusion),
                });
                let materialx = (m.has_materialx != 0).then(|| UsdMaterialXMetadata {
                    render_context: cstr_req(m.mtlx_render_context),
                    shader_path: cstr_req(m.mtlx_shader_path),
                    shader_id: cstr_opt(m.mtlx_shader_id),
                    node_def: cstr_opt(m.mtlx_node_def),
                    inputs: slice_from(m.mtlx_inputs, m.mtlx_input_count)
                        .iter()
                        .map(|kv| (cstr_req(kv.key), cstr_req(kv.value)))
                        .collect(),
                    textures: slice_from(m.mtlx_textures, m.mtlx_texture_count)
                        .iter()
                        .filter_map(|t| convert_tex_ref(t))
                        .collect(),
                });
                let texture_bindings =
                    collect_texture_bindings(preview_surface.as_ref(), materialx.as_ref());
                UsdMaterialSpec {
                    path: cstr_req(m.path),
                    preview_surface,
                    texture_bindings,
                    materialx,
                }
            })
            .collect();

        let mut skeletons = Vec::with_capacity(raw.skeleton_count);
        let mut skel_tracks = Vec::new();
        for s in slice_from(raw.skeletons, raw.skeleton_count) {
            let spath = cstr_req(s.path);
            let joints: Vec<String> = slice_from(s.joints, s.joint_count)
                .iter()
                .map(|&p| cstr_req(p))
                .collect();
            let parents = slice_from(s.parent_indices, s.joint_count).to_vec();
            skeletons.push(UsdSkeletonData {
                path: spath.clone(),
                joints: joints.clone(),
                parent_indices: parents,
                bind_transforms_f64: mats_slice_to_rows(s.bind_transforms, s.joint_count),
                rest_local_transforms_f64: mats_slice_to_rows(
                    s.rest_local_transforms,
                    s.joint_count,
                ),
                world_joint_transforms_f64: mats_slice_to_rows(
                    s.world_joint_transforms,
                    s.joint_count,
                ),
            });
            if s.time_sample_count > 0 {
                let blend_order: Vec<String> = slice_from(s.blend_shape_order, s.blend_shape_count)
                    .iter()
                    .map(|&p| cstr_req(p))
                    .collect();
                let time_samples = slice_from(s.time_samples, s.time_sample_count)
                    .iter()
                    .map(|ts| UsdSkelTimeSample {
                        time_code: ts.time_code,
                        local_joint_transforms_f64: mats_slice_to_rows(
                            ts.local_joint_transforms,
                            ts.joint_matrix_count,
                        ),
                        skel_joint_transforms_f64: mats_slice_to_rows(
                            ts.skel_joint_transforms,
                            ts.joint_matrix_count,
                        ),
                        world_joint_transforms_f64: mats_slice_to_rows(
                            ts.world_joint_transforms,
                            ts.joint_matrix_count,
                        ),
                        skinning_transforms_f64: mats_slice_to_rows(
                            ts.skinning_transforms,
                            ts.joint_matrix_count,
                        ),
                        blend_shape_weights: slice_from(
                            ts.blend_shape_weights,
                            ts.blend_shape_weight_count,
                        )
                        .to_vec(),
                    })
                    .collect();
                skel_tracks.push(UsdSkelAnimationTrack {
                    skeleton_path: spath,
                    joint_order: joints,
                    blend_shape_order: blend_order,
                    time_samples,
                });
            }
        }

        let skinned_bindings = slice_from(raw.skinned_bindings, raw.skinned_binding_count)
            .iter()
            .map(|b| UsdSkinnedMeshBinding {
                mesh_path: cstr_req(b.mesh_path),
                skeleton_path: cstr_opt(b.skeleton_path),
                is_rigidly_deformed: b.is_rigidly_deformed != 0,
                influences_per_component: b.influences_per_component,
                joint_indices: slice_from(b.joint_indices, b.joint_index_count).to_vec(),
                joint_weights: slice_from(b.joint_weights, b.joint_weight_count).to_vec(),
                geom_bind_transform_f64: flat_to_rows_f64(&b.geom_bind_transform),
                skinning_method: cstr_opt(b.skinning_method)
                    .unwrap_or_else(|| "classicLinear".to_owned()),
                joint_order: (b.joint_order_count > 0).then(|| {
                    slice_from(b.joint_order, b.joint_order_count)
                        .iter()
                        .map(|&p| cstr_req(p))
                        .collect()
                }),
                blend_shapes: slice_from(b.blend_shapes, b.blend_shape_count)
                    .iter()
                    .map(|&p| cstr_req(p))
                    .collect(),
            })
            .collect();

        Ok(UsdRenderScene {
            backend: UsdBackendKind::PixarNative,
            metrics,
            prims,
            meshes,
            cameras,
            lights,
            materials,
            skeletons,
            skel_tracks,
            skinned_bindings,
        })
    }
}
