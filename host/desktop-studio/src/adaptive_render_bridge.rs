//! Adaptive Render <-> Studio-Render / Path-Tracer / Raster / AssetDb bridge (`IW8-C`).
//!
//! Runs a fully deterministic, headless CPU-only pipeline (no live GPU adapter required):
//!
//! 1. Validates the [`AdaptiveRenderBridgeSpec`] and output directory fail-closed
//!    (finite floats, safe names, Windows reserved names, non-degenerate triangles,
//!    monotonic LOD chains, camera framing, no `..` traversal, no symlinks).
//! 2. Uses `adaptive_render` CPU-safe APIs on each cluster and the whole scene:
//!    - `bounding_sphere::minimal` (Welzl) and `bounding_sphere::ritter`
//!    - `hilbert_curve::hilbert3_encode` / `hilbert3_decode` for 3D cluster spatial ordering
//!    - `hilbert_curve::sort_by_hilbert2` / `hilbert2_encode` / `hilbert2_decode` for 2D tile dispatch
//!    - `meshlet_cone::build_cone` / `is_backfacing` for conservative backface cone bounds
//!    - `oct_normal::encode` / `decode` / `encode_snorm16` / `decode_snorm16` / `angular_error_deg`
//!    - `lod_select::{LodChain, LodLevel, LodPolicy, ViewParams, projected_error_px, select, plan_budget}`
//! 3. Builds a `path_tracer::studio::StudioScene` backed by `StudioBvh`, dispatches tiles in
//!    Hilbert-2D order through `render_tile_st` (bit-deterministic CPU path tracing), and
//!    tonemaps the linear HDR beauty buffer via `tonemap_to_srgb_u8`.
//! 4. Plans and packs an interleaved multi-pass buffer using `studio_render::aov_layout`
//!    (`beauty`, `albedo`, `normal`, `cluster_id`) and verifies round-trip unpacking.
//! 5. Composites the preview through `raster::tile` + `raster::layer::Document` and measures
//!    Rec.709 luma distribution, percentiles, CDF monotonicity, and Otsu threshold with
//!    `raster::histogram::Histogram`.
//! 6. Encodes `<name>_preview.png`, `<name>_telemetry.json`, and `<name>_manifest.json`
//!    (with SHA-256 digests), stages registration + dependency edges in a cloned `AssetDb`
//!    (`preview -> telemetry`, `manifest -> {preview, telemetry}`), writes all files
//!    atomically without following symlinks, and only then commits `db`.

use std::collections::{BTreeMap, BTreeSet};
use std::f64::consts::PI;
use std::fmt;
use std::path::{Component, Path, PathBuf};

use adaptive_render::bounding_sphere::{self, Sphere, V3};
use adaptive_render::hilbert_curve::{
    MAX_ORDER_3D, hilbert2_decode, hilbert2_encode, hilbert3_decode, hilbert3_encode,
    sort_by_hilbert2,
};
use adaptive_render::lod_select::{
    LodChain, LodLevel, LodPolicy, ViewParams, plan_budget, projected_error_px, select,
};
use adaptive_render::meshlet_cone::{NormalCone, build_cone, is_backfacing};
use adaptive_render::oct_normal;
use asset_db::{AssetDb, AssetId, AssetKind, sha256_hex};
use foundation::json::{JsonValue, to_json_pretty};
use path_tracer::material::PbrMaterial;
use path_tracer::math::{Vec3, Vec3Ext};
use path_tracer::scene::Camera;
use path_tracer::studio::{
    AreaLightQuad, RichMaterial, StudioBackdrop, StudioScene, TileRenderParams, ToneMapOp,
    render_tile_st, tonemap_to_srgb_u8,
};
use path_tracer::studio_bvh::{CompactTriangle, StudioBvh};
use raster::histogram::{Histogram, otsu_threshold};
use raster::layer::{BlendMode, Document, Layer, composite_document};
use raster::tile::{TILE_SIZE, Tile, TileStore};
use studio_render::aov_layout::{AovLayout, AovSpec, BEAUTY, ChannelType};

/// Canonical manifest schema identifier.
pub const MANIFEST_SCHEMA: &str = "forge.adaptive_render_bridge.v1";
/// Canonical telemetry schema identifier.
pub const TELEMETRY_SCHEMA: &str = "forge.adaptive_render_telemetry.v1";
/// AssetDb URI prefix for bridge artifacts.
pub const URI_PREFIX: &str = "render://adaptive_bridge";
/// Artifact roles in publication order.
pub const ROLES: [&str; 3] = ["preview", "telemetry", "manifest"];

/// Maximum byte length for bridge and cluster names.
pub const MAX_NAME_LEN: usize = 64;
/// Minimum preview image dimension in pixels.
pub const MIN_DIM: u32 = 16;
/// Maximum preview image dimension in pixels (keeps CPU path tracing bounded).
pub const MAX_DIM: u32 = 512;
/// Minimum tile edge length in pixels.
pub const MIN_TILE_SIZE: u32 = 8;
/// Maximum tile edge length in pixels.
pub const MAX_TILE_SIZE: u32 = 256;
/// Minimum samples per pixel.
pub const MIN_SPP: u32 = 1;
/// Maximum samples per pixel.
pub const MAX_SPP: u32 = 64;
/// Maximum path-tracing bounce depth.
pub const MAX_DEPTH: u32 = 8;
/// Minimum exposure offset in EV.
pub const MIN_EXPOSURE: f64 = -8.0;
/// Maximum exposure offset in EV.
pub const MAX_EXPOSURE: f64 = 8.0;
/// Maximum number of clusters accepted in one spec.
pub const MAX_CLUSTERS: usize = 64;
/// Maximum vertices per cluster.
pub const MAX_VERTS_PER_CLUSTER: usize = 4_096;
/// Maximum triangles per cluster.
pub const MAX_TRIS_PER_CLUSTER: usize = 4_096;
/// Maximum total triangles across all clusters.
pub const MAX_TOTAL_TRIS: usize = 16_384;
/// Maximum LOD levels per cluster.
pub const MAX_LOD_LEVELS: usize = 8;
/// Minimum 3D Hilbert curve order.
pub const MIN_HILBERT_ORDER_3D: u32 = 1;
/// Maximum 3D Hilbert curve order (`adaptive_render::hilbert_curve::MAX_ORDER_3D`).
pub const MAX_HILBERT_ORDER_3D: u32 = MAX_ORDER_3D;
/// Maximum absolute world-space coordinate accepted.
pub const COORD_ABS_MAX: f64 = 1.0e5;
/// Minimum vertical field of view in degrees.
pub const MIN_FOV_DEG: f64 = 5.0;
/// Maximum vertical field of view in degrees.
pub const MAX_FOV_DEG: f64 = 150.0;
/// Minimum screen-space error threshold in pixels.
pub const MIN_MAX_PIXEL_ERROR: f64 = 0.01;
/// Maximum screen-space error threshold in pixels.
pub const MAX_MAX_PIXEL_ERROR: f64 = 1_000.0;

const WINDOWS_RESERVED: [&str; 22] = [
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

// ------------------------------------------------------------------ errors

/// Failure returned by [`run_adaptive_render_bridge`]. Neither `db` nor disk is
/// modified on error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdaptiveRenderBridgeError {
    /// Bridge or cluster name failed safety validation.
    InvalidName(String),
    /// A spec field is invalid, non-finite, or out of range.
    InvalidSpec(String),
    /// The output directory path failed traversal or safety validation.
    InvalidOutputDir(String),
    /// Bounding sphere, Hilbert curve, normal cone, or octahedral encoding failed.
    Spatial(String),
    /// LOD chain, projection, selection, or triangle-budget planning failed.
    Lod(String),
    /// BVH, path tracing, AOV layout, raster composition, or PNG encoding failed.
    Render(String),
    /// Filesystem failure (including refused symlinks).
    Io { path: String, message: String },
    /// `AssetDb` publication or dependency verification failed.
    AssetDb(String),
}

impl fmt::Display for AdaptiveRenderBridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidName(m) => write!(f, "invalid name: {m}"),
            Self::InvalidSpec(m) => write!(f, "invalid adaptive render spec: {m}"),
            Self::InvalidOutputDir(m) => write!(f, "invalid output directory: {m}"),
            Self::Spatial(m) => write!(f, "spatial analysis failed: {m}"),
            Self::Lod(m) => write!(f, "LOD planning failed: {m}"),
            Self::Render(m) => write!(f, "render pipeline failed: {m}"),
            Self::Io { path, message } => write!(f, "I/O error at {path}: {message}"),
            Self::AssetDb(m) => write!(f, "AssetDb publish failed: {m}"),
        }
    }
}

impl std::error::Error for AdaptiveRenderBridgeError {}

type BridgeResult<T> = Result<T, AdaptiveRenderBridgeError>;

fn invalid(msg: impl Into<String>) -> AdaptiveRenderBridgeError {
    AdaptiveRenderBridgeError::InvalidSpec(msg.into())
}

// -------------------------------------------------------------------- spec

/// One discrete LOD level description for a cluster (finest to coarsest).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LodLevelSpec {
    /// World-space geometric error relative to the source mesh (`>= 0`, strictly increasing).
    pub geometric_error: f64,
    /// Triangle count of this level (`> 0`, strictly decreasing).
    pub triangle_count: u64,
}

/// One spatial meshlet / cluster in the adaptive scene.
#[derive(Debug, Clone, PartialEq)]
pub struct ClusterSpec {
    /// Unique cluster identifier (ASCII `[A-Za-z0-9_-]`).
    pub name: String,
    /// Vertex positions in world space (meters).
    pub positions: Vec<[f64; 3]>,
    /// Counter-clockwise outward-wound triangle vertex indices.
    pub triangles: Vec<[u32; 3]>,
    /// Linear RGB albedo in `[0, 1]`.
    pub base_color: [f64; 3],
    /// PBR roughness in `[0.04, 1.0]`.
    pub roughness: f64,
    /// PBR metallic factor in `[0.0, 1.0]`.
    pub metallic: f64,
    /// Discrete LOD chain ordered finest (index 0) to coarsest.
    pub lod_levels: Vec<LodLevelSpec>,
}

/// Pinhole camera configuration.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CameraSpec {
    /// Camera eye position in world space.
    pub eye: [f64; 3],
    /// Look-at target in world space.
    pub look_at: [f64; 3],
    /// World up hint vector (must be non-collinear with view direction).
    pub up: [f64; 3],
    /// Vertical field of view in degrees.
    pub fov_y_deg: f64,
}

/// Input specification for one adaptive render bridge execution.
#[derive(Debug, Clone, PartialEq)]
pub struct AdaptiveRenderBridgeSpec {
    /// Path-safe bridge run name; artifacts are written to `<out_dir>/<name>/`.
    pub name: String,
    /// Preview width in pixels.
    pub width: u32,
    /// Preview height in pixels.
    pub height: u32,
    /// Tile edge length in pixels for Hilbert-2D tile dispatch.
    pub tile_size: u32,
    /// Path-tracing samples per pixel.
    pub spp: u32,
    /// Maximum path-tracing bounce depth.
    pub max_depth: u32,
    /// Exposure offset in EV for Khronos PBR Neutral tonemapping.
    pub exposure: f64,
    /// Deterministic path-tracer seed.
    pub seed: u64,
    /// 3D Hilbert curve order for spatial cluster ordering (`1..=MAX_ORDER_3D`).
    pub hilbert_order_3d: u32,
    /// Maximum allowed projected geometric error in pixels for LOD selection.
    pub max_pixel_error: f64,
    /// Hysteresis fraction in `[0, 1)` for LOD selection.
    pub hysteresis: f64,
    /// Global triangle budget for `adaptive_render::lod_select::plan_budget`.
    pub triangle_budget: u64,
    /// Camera configuration.
    pub camera: CameraSpec,
    /// Scene clusters.
    pub clusters: Vec<ClusterSpec>,
}

impl AdaptiveRenderBridgeSpec {
    /// Builds a fast, deterministic 4-cluster demo scene suitable for headless CI.
    ///
    /// Places four closed octahedra across distinct 3D octants with distinct PBR
    /// colors and 3-level LOD chains, framed by a perspective camera at `96x64`,
    /// `tile_size = 32`, `spp = 2`.
    pub fn demo(name: impl Into<String>) -> Self {
        let make_octahedron = |cx: f64, cy: f64, cz: f64, r: f64| {
            let positions = vec![
                [cx + r, cy, cz],
                [cx - r, cy, cz],
                [cx, cy + r, cz],
                [cx, cy - r, cz],
                [cx, cy, cz + r],
                [cx, cy, cz - r],
            ];
            // Outward CCW winding verified from center.
            let triangles = vec![
                [0, 2, 4],
                [2, 1, 4],
                [1, 3, 4],
                [3, 0, 4],
                [2, 0, 5],
                [1, 2, 5],
                [3, 1, 5],
                [0, 3, 5],
            ];
            (positions, triangles)
        };
        let make_cluster = |name: &str, center: [f64; 3], radius: f64, color: [f64; 3], rough: f64, metal: f64, lod_scale: u64| {
            let (positions, triangles) = make_octahedron(center[0], center[1], center[2], radius);
            ClusterSpec {
                name: name.to_string(),
                positions,
                triangles,
                base_color: color,
                roughness: rough,
                metallic: metal,
                lod_levels: vec![
                    LodLevelSpec {
                        geometric_error: 0.0,
                        triangle_count: 512 * lod_scale,
                    },
                    LodLevelSpec {
                        geometric_error: 0.025,
                        triangle_count: 192 * lod_scale,
                    },
                    LodLevelSpec {
                        geometric_error: 0.09,
                        triangle_count: 64 * lod_scale,
                    },
                ],
            }
        };
        Self {
            name: name.into(),
            width: 96,
            height: 64,
            tile_size: 32,
            spp: 2,
            max_depth: 2,
            exposure: 0.0,
            seed: 0x1A2B_3C4D_5E6F_7788,
            hilbert_order_3d: 4,
            max_pixel_error: 1.5,
            hysteresis: 0.1,
            triangle_budget: 900,
            camera: CameraSpec {
                eye: [0.0, 1.4, 5.2],
                look_at: [0.0, 0.1, 0.0],
                up: [0.0, 1.0, 0.0],
                fov_y_deg: 42.0,
            },
            clusters: vec![
                make_cluster("far_right_gold", [1.6, 0.7, -1.8], 0.65, [0.85, 0.62, 0.18], 0.25, 0.9, 1),
                make_cluster("near_left_coral", [-1.15, -0.1, 1.1], 0.55, [0.82, 0.28, 0.22], 0.45, 0.05, 1),
                make_cluster("mid_center_jade", [0.15, 0.2, 0.0], 0.72, [0.18, 0.68, 0.48], 0.35, 0.15, 2),
                make_cluster("back_left_cobalt", [-1.45, 0.85, -1.5], 0.60, [0.22, 0.42, 0.82], 0.30, 0.40, 1),
            ],
        }
    }

    /// Fail-closed validation of every field in the specification.
    pub fn validate(&self) -> BridgeResult<()> {
        validate_bridge_name(&self.name)?;
        if !(MIN_DIM..=MAX_DIM).contains(&self.width)
            || !(MIN_DIM..=MAX_DIM).contains(&self.height)
        {
            return Err(invalid(format!(
                "preview dimensions {}x{} outside {MIN_DIM}..={MAX_DIM}",
                self.width, self.height
            )));
        }
        if !(MIN_TILE_SIZE..=MAX_TILE_SIZE).contains(&self.tile_size) {
            return Err(invalid(format!(
                "tile_size {} outside {MIN_TILE_SIZE}..={MAX_TILE_SIZE}",
                self.tile_size
            )));
        }
        if !(MIN_SPP..=MAX_SPP).contains(&self.spp) {
            return Err(invalid(format!(
                "spp {} outside {MIN_SPP}..={MAX_SPP}",
                self.spp
            )));
        }
        if self.max_depth == 0 || self.max_depth > MAX_DEPTH {
            return Err(invalid(format!(
                "max_depth {} outside 1..={MAX_DEPTH}",
                self.max_depth
            )));
        }
        in_range("exposure", self.exposure, MIN_EXPOSURE, MAX_EXPOSURE)?;
        if !(MIN_HILBERT_ORDER_3D..=MAX_HILBERT_ORDER_3D).contains(&self.hilbert_order_3d) {
            return Err(invalid(format!(
                "hilbert_order_3d {} outside {MIN_HILBERT_ORDER_3D}..={MAX_HILBERT_ORDER_3D}",
                self.hilbert_order_3d
            )));
        }
        in_range(
            "max_pixel_error",
            self.max_pixel_error,
            MIN_MAX_PIXEL_ERROR,
            MAX_MAX_PIXEL_ERROR,
        )?;
        finite("hysteresis", self.hysteresis)?;
        if !(0.0..1.0).contains(&self.hysteresis) {
            return Err(invalid(format!(
                "hysteresis {} outside [0, 1)",
                self.hysteresis
            )));
        }
        if self.triangle_budget == 0 {
            return Err(invalid("triangle_budget must be > 0"));
        }

        validate_camera(&self.camera)?;

        if self.clusters.is_empty() || self.clusters.len() > MAX_CLUSTERS {
            return Err(invalid(format!(
                "cluster count {} outside 1..={MAX_CLUSTERS}",
                self.clusters.len()
            )));
        }

        let mut names = BTreeSet::new();
        let mut total_tris: usize = 0;
        for (ci, cluster) in self.clusters.iter().enumerate() {
            validate_ident(&format!("cluster[{ci}].name"), &cluster.name)?;
            if !names.insert(cluster.name.as_str()) {
                return Err(invalid(format!(
                    "duplicate cluster name {:?}",
                    cluster.name
                )));
            }
            if cluster.positions.is_empty() || cluster.positions.len() > MAX_VERTS_PER_CLUSTER {
                return Err(invalid(format!(
                    "cluster {:?}: vertex count {} outside 1..={MAX_VERTS_PER_CLUSTER}",
                    cluster.name,
                    cluster.positions.len()
                )));
            }
            for (vi, &p) in cluster.positions.iter().enumerate() {
                validate_vec3(
                    &format!("cluster {:?} vertex {vi}", cluster.name),
                    p,
                    COORD_ABS_MAX,
                )?;
            }
            if cluster.triangles.is_empty() || cluster.triangles.len() > MAX_TRIS_PER_CLUSTER {
                return Err(invalid(format!(
                    "cluster {:?}: triangle count {} outside 1..={MAX_TRIS_PER_CLUSTER}",
                    cluster.name,
                    cluster.triangles.len()
                )));
            }
            total_tris = total_tris
                .checked_add(cluster.triangles.len())
                .ok_or_else(|| invalid("total triangle count overflow"))?;
            if total_tris > MAX_TOTAL_TRIS {
                return Err(invalid(format!(
                    "total triangle count {total_tris} exceeds {MAX_TOTAL_TRIS}"
                )));
            }
            for (ti, &tri) in cluster.triangles.iter().enumerate() {
                for &idx in &tri {
                    if (idx as usize) >= cluster.positions.len() {
                        return Err(invalid(format!(
                            "cluster {:?} triangle {ti}: vertex index {idx} out of range ({})",
                            cluster.name,
                            cluster.positions.len()
                        )));
                    }
                }
                let a = cluster.positions[tri[0] as usize];
                let b = cluster.positions[tri[1] as usize];
                let c = cluster.positions[tri[2] as usize];
                let ab = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
                let ac = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
                let cross = [
                    ab[1] * ac[2] - ab[2] * ac[1],
                    ab[2] * ac[0] - ab[0] * ac[2],
                    ab[0] * ac[1] - ab[1] * ac[0],
                ];
                let area_sq = cross[0] * cross[0] + cross[1] * cross[1] + cross[2] * cross[2];
                if !area_sq.is_finite() || area_sq <= 1e-18 {
                    return Err(invalid(format!(
                        "cluster {:?} triangle {ti} is degenerate (zero area)",
                        cluster.name
                    )));
                }
            }
            for (k, &c) in cluster.base_color.iter().enumerate() {
                in_range(&format!("cluster {:?} base_color[{k}]", cluster.name), c, 0.0, 1.0)?;
            }
            in_range(
                &format!("cluster {:?} roughness", cluster.name),
                cluster.roughness,
                0.04,
                1.0,
            )?;
            in_range(
                &format!("cluster {:?} metallic", cluster.name),
                cluster.metallic,
                0.0,
                1.0,
            )?;
            if cluster.lod_levels.is_empty() || cluster.lod_levels.len() > MAX_LOD_LEVELS {
                return Err(invalid(format!(
                    "cluster {:?}: lod_levels count {} outside 1..={MAX_LOD_LEVELS}",
                    cluster.name,
                    cluster.lod_levels.len()
                )));
            }
            for (li, lvl) in cluster.lod_levels.iter().enumerate() {
                finite(
                    &format!("cluster {:?} lod[{li}].geometric_error", cluster.name),
                    lvl.geometric_error,
                )?;
                if lvl.triangle_count == 0 {
                    return Err(invalid(format!(
                        "cluster {:?} lod[{li}]: triangle_count must be > 0",
                        cluster.name
                    )));
                }
            }
            // Also validate monotonicity using adaptive_render::lod_select::LodChain directly.
            let levels: Vec<LodLevel> = cluster
                .lod_levels
                .iter()
                .map(|l| LodLevel {
                    geometric_error: l.geometric_error,
                    triangle_count: l.triangle_count,
                })
                .collect();
            LodChain::new(levels).map_err(|e| {
                AdaptiveRenderBridgeError::Lod(format!("cluster {:?}: {e}", cluster.name))
            })?;
        }

        Ok(())
    }
}

// --------------------------------------------------------------- validation

/// Checks that `name` is a single safe path/URI component without traversal or
/// Windows reserved device names.
pub fn validate_bridge_name(name: &str) -> BridgeResult<()> {
    validate_ident("bridge name", name)?;
    let lower = name.to_ascii_lowercase();
    if WINDOWS_RESERVED.contains(&lower.as_str()) {
        return Err(AdaptiveRenderBridgeError::InvalidName(format!(
            "name {name:?} is a reserved device name"
        )));
    }
    Ok(())
}

fn validate_ident(what: &str, s: &str) -> BridgeResult<()> {
    if s.is_empty() || s.len() > MAX_NAME_LEN {
        return Err(AdaptiveRenderBridgeError::InvalidName(format!(
            "{what} length {} outside 1..={MAX_NAME_LEN}",
            s.len()
        )));
    }
    if s.contains("..") || s.contains('/') || s.contains('\\') {
        return Err(AdaptiveRenderBridgeError::InvalidName(format!(
            "{what} {s:?} must not contain path separators or '..'"
        )));
    }
    if !s
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(AdaptiveRenderBridgeError::InvalidName(format!(
            "{what} {s:?} must use only ASCII [A-Za-z0-9_-]"
        )));
    }
    if s.starts_with('-') {
        return Err(AdaptiveRenderBridgeError::InvalidName(format!(
            "{what} {s:?} must not start with '-'"
        )));
    }
    Ok(())
}

fn finite(what: &str, v: f64) -> BridgeResult<f64> {
    if v.is_finite() {
        Ok(v)
    } else {
        Err(invalid(format!("{what} must be finite (got {v})")))
    }
}

fn in_range(what: &str, v: f64, lo: f64, hi: f64) -> BridgeResult<()> {
    finite(what, v)?;
    if !(lo..=hi).contains(&v) {
        return Err(invalid(format!("{what} {v} outside {lo}..={hi}")));
    }
    Ok(())
}

fn validate_vec3(what: &str, v: [f64; 3], abs_max: f64) -> BridgeResult<()> {
    for (axis, &c) in ["x", "y", "z"].iter().zip(v.iter()) {
        finite(&format!("{what}.{axis}"), c)?;
        if c.abs() > abs_max {
            return Err(invalid(format!(
                "{what}.{axis} value {c} exceeds magnitude limit {abs_max}"
            )));
        }
    }
    Ok(())
}

fn validate_camera(cam: &CameraSpec) -> BridgeResult<()> {
    validate_vec3("camera.eye", cam.eye, COORD_ABS_MAX)?;
    validate_vec3("camera.look_at", cam.look_at, COORD_ABS_MAX)?;
    validate_vec3("camera.up", cam.up, COORD_ABS_MAX)?;
    in_range("camera.fov_y_deg", cam.fov_y_deg, MIN_FOV_DEG, MAX_FOV_DEG)?;

    let eye = Vec3::new(cam.eye[0], cam.eye[1], cam.eye[2]);
    let look = Vec3::new(cam.look_at[0], cam.look_at[1], cam.look_at[2]);
    let up = Vec3::new(cam.up[0], cam.up[1], cam.up[2]);
    let view = look - eye;
    if view.length() <= 1e-6 {
        return Err(invalid("camera eye and look_at must not coincide"));
    }
    if up.length() <= 1e-6 {
        return Err(invalid("camera up vector must be non-zero"));
    }
    let forward = view
        .normalize_checked()
        .ok_or_else(|| invalid("camera view vector failed normalization"))?;
    let up_n = up
        .normalize_checked()
        .ok_or_else(|| invalid("camera up vector failed normalization"))?;
    if forward.cross(up_n).length() <= 1e-4 {
        return Err(invalid("camera up vector must not be collinear with view direction"));
    }
    Ok(())
}

/// Rejects output paths containing `..`, control characters, or invalid UTF-8,
/// and normalizes trailing separators so symlink checks inspect the link itself.
pub fn validate_out_dir(out_dir: &Path) -> BridgeResult<PathBuf> {
    let Some(text) = out_dir.to_str() else {
        return Err(AdaptiveRenderBridgeError::InvalidOutputDir(
            "output directory must be valid UTF-8".into(),
        ));
    };
    if text.chars().any(char::is_control) {
        return Err(AdaptiveRenderBridgeError::InvalidOutputDir(
            "output directory contains control characters".into(),
        ));
    }
    if out_dir
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(AdaptiveRenderBridgeError::InvalidOutputDir(format!(
            "output directory {text:?} must not contain '..'"
        )));
    }
    normalize_path(out_dir)
}

/// AssetDb URI prefix for a bridge run.
pub fn bridge_uri_prefix(name: &str) -> String {
    format!("{URI_PREFIX}/{name}")
}

/// Artifact file names in [`ROLES`] order: `[preview, telemetry, manifest]`.
pub fn artifact_file_names(name: &str) -> [String; 3] {
    [
        format!("{name}_preview.png"),
        format!("{name}_telemetry.json"),
        format!("{name}_manifest.json"),
    ]
}

// ------------------------------------------------------------------ report

/// Bounding sphere summary reported in double precision.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SphereReport {
    pub center: [f64; 3],
    pub radius: f64,
}

impl SphereReport {
    fn from_sphere(s: Sphere) -> Self {
        Self {
            center: [s.center.x, s.center.y, s.center.z],
            radius: s.radius,
        }
    }
}

/// Per-cluster spatial, cone, octahedral-normal, and LOD telemetry.
#[derive(Debug, Clone, PartialEq)]
pub struct ClusterTelemetry {
    pub original_index: usize,
    pub name: String,
    pub hilbert3_key: u64,
    pub hilbert_grid: [u32; 3],
    pub minimal_sphere: SphereReport,
    pub ritter_sphere: SphereReport,
    pub sphere_tightness_ratio: f64,
    pub cone_axis: [f32; 3],
    pub cone_cos_half_angle: f32,
    pub cone_cullable: bool,
    pub cone_backfacing: bool,
    pub oct_f32: [f32; 2],
    pub oct_snorm16: [i16; 2],
    pub oct_snorm16_error_deg: f32,
    pub camera_distance: f64,
    pub selected_lod: usize,
    pub budgeted_lod: usize,
    pub selected_projected_error_px: f64,
    pub selected_triangles: u64,
    pub budgeted_triangles: u64,
    pub triangle_count: usize,
}

/// Planned `studio_render::aov_layout` summary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AovSummary {
    pub pixel_stride_bytes: usize,
    pub buffer_bytes: usize,
    pub aov_names: Vec<String>,
    pub offsets: BTreeMap<String, usize>,
    pub roundtrip_verified: bool,
}

/// `raster::histogram` and `raster::layer` summary of the preview PNG.
#[derive(Debug, Clone, PartialEq)]
pub struct RasterHistogramSummary {
    pub total_pixels: u64,
    pub mean_luma: f64,
    pub min_luma: u8,
    pub max_luma: u8,
    pub p05_luma: u8,
    pub p50_luma: u8,
    pub p95_luma: u8,
    pub otsu_threshold: u8,
    pub composited_tiles: usize,
}

/// One written and `AssetDb`-registered artifact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdaptiveRenderArtifact {
    pub role: &'static str,
    pub file: String,
    pub uri: String,
    pub path: PathBuf,
    pub asset_id: AssetId,
    pub kind: AssetKind,
    pub sha256: String,
    pub byte_len: usize,
}

/// Full result of [`run_adaptive_render_bridge`].
#[derive(Debug, Clone, PartialEq)]
pub struct AdaptiveRenderBridgeReport {
    pub schema: String,
    pub name: String,
    pub out_dir: PathBuf,
    pub preview_size: (u32, u32),
    pub scene_minimal_sphere: SphereReport,
    pub scene_ritter_sphere: SphereReport,
    pub hilbert_order_3d: u32,
    pub tile_hilbert_order_2d: u32,
    pub tile_dispatch_order: Vec<[u32; 2]>,
    pub total_unconstrained_triangles: u64,
    pub total_budgeted_triangles: u64,
    pub triangle_budget: u64,
    /// Cluster telemetry sorted by deterministic 3D Hilbert curve index.
    pub clusters: Vec<ClusterTelemetry>,
    pub aov: AovSummary,
    pub histogram: RasterHistogramSummary,
    pub telemetry_json: String,
    pub manifest_json: String,
    pub artifacts: Vec<AdaptiveRenderArtifact>,
}

impl AdaptiveRenderBridgeReport {
    /// Returns the published artifact for `role` (see [`ROLES`]).
    pub fn artifact(&self, role: &str) -> Option<&AdaptiveRenderArtifact> {
        self.artifacts.iter().find(|a| a.role == role)
    }
}

// -------------------------------------------------------- spatial & LOD stage

struct SpatialAnalysis {
    scene_minimal: Sphere,
    scene_ritter: Sphere,
    clusters: Vec<ClusterTelemetry>,
    total_unconstrained_tris: u64,
    total_budgeted_tris: u64,
}

fn analyze_spatial_and_lod(spec: &AdaptiveRenderBridgeSpec) -> BridgeResult<SpatialAnalysis> {
    let mut all_points: Vec<V3> = Vec::new();
    let mut min_spheres: Vec<Sphere> = Vec::with_capacity(spec.clusters.len());
    let mut ritter_spheres: Vec<Sphere> = Vec::with_capacity(spec.clusters.len());
    let mut cones: Vec<NormalCone> = Vec::with_capacity(spec.clusters.len());
    let mut oct_f32s: Vec<[f32; 2]> = Vec::with_capacity(spec.clusters.len());
    let mut oct_s16s: Vec<[i16; 2]> = Vec::with_capacity(spec.clusters.len());
    let mut oct_errs: Vec<f32> = Vec::with_capacity(spec.clusters.len());
    let mut chains: Vec<LodChain> = Vec::with_capacity(spec.clusters.len());
    let mut distances: Vec<f64> = Vec::with_capacity(spec.clusters.len());

    let eye_v3 = V3::new(spec.camera.eye[0], spec.camera.eye[1], spec.camera.eye[2]);
    let eye_f32 = [
        spec.camera.eye[0] as f32,
        spec.camera.eye[1] as f32,
        spec.camera.eye[2] as f32,
    ];

    for cluster in &spec.clusters {
        let pts: Vec<V3> = cluster
            .positions
            .iter()
            .map(|&[x, y, z]| V3::new(x, y, z))
            .collect();
        let ms = bounding_sphere::minimal(&pts).map_err(|e| {
            AdaptiveRenderBridgeError::Spatial(format!(
                "cluster {:?} minimal bounding sphere: {e}",
                cluster.name
            ))
        })?;
        let rs = bounding_sphere::ritter(&pts).map_err(|e| {
            AdaptiveRenderBridgeError::Spatial(format!(
                "cluster {:?} ritter bounding sphere: {e}",
                cluster.name
            ))
        })?;
        // Verify conservative containment invariant for both algorithms.
        let eps = 1e-9 * ms.radius.max(1.0);
        for &p in &pts {
            if !ms.contains(p, eps) {
                return Err(AdaptiveRenderBridgeError::Spatial(format!(
                    "cluster {:?}: minimal sphere failed containment check",
                    cluster.name
                )));
            }
            if !rs.contains(p, eps) {
                return Err(AdaptiveRenderBridgeError::Spatial(format!(
                    "cluster {:?}: ritter sphere failed containment check",
                    cluster.name
                )));
            }
        }
        all_points.extend_from_slice(&pts);
        min_spheres.push(ms);
        ritter_spheres.push(rs);

        let pos_f32: Vec<[f32; 3]> = cluster
            .positions
            .iter()
            .map(|&[x, y, z]| [x as f32, y as f32, z as f32])
            .collect();
        let cone = build_cone(&pos_f32, &cluster.triangles).map_err(|e| {
            AdaptiveRenderBridgeError::Spatial(format!(
                "cluster {:?} normal cone: {e}",
                cluster.name
            ))
        })?;
        let enc_f32 = oct_normal::encode(cone.axis).map_err(|e| {
            AdaptiveRenderBridgeError::Spatial(format!(
                "cluster {:?} oct_normal encode: {e}",
                cluster.name
            ))
        })?;
        let dec_f32 = oct_normal::decode(enc_f32);
        let f32_err = oct_normal::angular_error_deg(cone.axis, dec_f32);
        if !f32_err.is_finite() || f32_err > 0.1 {
            return Err(AdaptiveRenderBridgeError::Spatial(format!(
                "cluster {:?} oct_normal f32 round-trip error {f32_err} deg too high",
                cluster.name
            )));
        }
        let enc_s16 = oct_normal::encode_snorm16(cone.axis).map_err(|e| {
            AdaptiveRenderBridgeError::Spatial(format!(
                "cluster {:?} oct_normal snorm16 encode: {e}",
                cluster.name
            ))
        })?;
        let dec_s16 = oct_normal::decode_snorm16(enc_s16);
        let s16_err = oct_normal::angular_error_deg(cone.axis, dec_s16);

        cones.push(cone);
        oct_f32s.push(enc_f32);
        oct_s16s.push([enc_s16.x, enc_s16.y]);
        oct_errs.push(s16_err);

        let levels: Vec<LodLevel> = cluster
            .lod_levels
            .iter()
            .map(|l| LodLevel {
                geometric_error: l.geometric_error,
                triangle_count: l.triangle_count,
            })
            .collect();
        let chain = LodChain::new(levels).map_err(|e| {
            AdaptiveRenderBridgeError::Lod(format!("cluster {:?}: {e}", cluster.name))
        })?;
        chains.push(chain);
        distances.push(eye_v3.distance(ms.center));
    }

    let scene_minimal = bounding_sphere::minimal(&all_points)
        .map_err(|e| AdaptiveRenderBridgeError::Spatial(format!("scene minimal sphere: {e}")))?;
    let scene_ritter = bounding_sphere::ritter(&all_points)
        .map_err(|e| AdaptiveRenderBridgeError::Spatial(format!("scene ritter sphere: {e}")))?;

    // Compute quantization AABB over cluster minimal-sphere centers.
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    for ms in &min_spheres {
        let c = [ms.center.x, ms.center.y, ms.center.z];
        for axis in 0..3 {
            lo[axis] = lo[axis].min(c[axis]);
            hi[axis] = hi[axis].max(c[axis]);
        }
    }
    let side = 1_u32 << spec.hilbert_order_3d;
    let max_coord = f64::from(side - 1);

    let view = ViewParams {
        viewport_height_px: f64::from(spec.height),
        vertical_fov_rad: spec.camera.fov_y_deg * (PI / 180.0),
    };
    let policy = LodPolicy {
        max_pixel_error: spec.max_pixel_error,
        hysteresis: spec.hysteresis,
    };

    let budget_inputs: Vec<(&LodChain, f64)> = chains
        .iter()
        .zip(distances.iter().copied())
        .collect();
    let budgeted_lods = plan_budget(&budget_inputs, &view, spec.triangle_budget)
        .map_err(|e| AdaptiveRenderBridgeError::Lod(format!("plan_budget: {e}")))?;

    let mut telemetry = Vec::with_capacity(spec.clusters.len());
    let mut total_unconstrained_tris = 0_u64;
    let mut total_budgeted_tris = 0_u64;

    for (idx, cluster) in spec.clusters.iter().enumerate() {
        let ms = min_spheres[idx];
        let rs = ritter_spheres[idx];
        let c = [ms.center.x, ms.center.y, ms.center.z];
        let mut grid = [0_u32; 3];
        for axis in 0..3 {
            let span = hi[axis] - lo[axis];
            if span > 0.0 && span.is_finite() {
                let norm = ((c[axis] - lo[axis]) / span).clamp(0.0, 1.0);
                grid[axis] = (norm * max_coord).round().clamp(0.0, max_coord) as u32;
            }
        }
        let key = hilbert3_encode(spec.hilbert_order_3d, grid[0], grid[1], grid[2])
            .map_err(|e| AdaptiveRenderBridgeError::Spatial(format!("hilbert3_encode: {e}")))?;
        let decoded = hilbert3_decode(spec.hilbert_order_3d, key)
            .map_err(|e| AdaptiveRenderBridgeError::Spatial(format!("hilbert3_decode: {e}")))?;
        if decoded != (grid[0], grid[1], grid[2]) {
            return Err(AdaptiveRenderBridgeError::Spatial(format!(
                "hilbert3 round-trip mismatch for cluster {:?}",
                cluster.name
            )));
        }

        let chain = &chains[idx];
        let dist = distances[idx];
        let selected_lod = select(chain, dist, &view, &policy, None)
            .map_err(|e| AdaptiveRenderBridgeError::Lod(format!("select: {e}")))?;
        let budgeted_lod = budgeted_lods[idx];
        let sel_lvl = chain.levels()[selected_lod];
        let bud_lvl = chain.levels()[budgeted_lod];
        let proj_err = projected_error_px(sel_lvl.geometric_error, dist, &view)
            .map_err(|e| AdaptiveRenderBridgeError::Lod(format!("projected_error_px: {e}")))?;
        // Keep JSON strictly finite even when a camera sits at exact sphere center.
        let safe_proj_err = if proj_err.is_finite() {
            proj_err
        } else {
            f64::from(spec.height)
        };

        total_unconstrained_tris = total_unconstrained_tris.saturating_add(sel_lvl.triangle_count);
        total_budgeted_tris = total_budgeted_tris.saturating_add(bud_lvl.triangle_count);

        let tightness = if ms.radius > 0.0 {
            rs.radius / ms.radius
        } else {
            1.0
        };
        let cone = cones[idx];
        telemetry.push(ClusterTelemetry {
            original_index: idx,
            name: cluster.name.clone(),
            hilbert3_key: key,
            hilbert_grid: grid,
            minimal_sphere: SphereReport::from_sphere(ms),
            ritter_sphere: SphereReport::from_sphere(rs),
            sphere_tightness_ratio: tightness,
            cone_axis: cone.axis,
            cone_cos_half_angle: cone.cos_half_angle,
            cone_cullable: cone.is_cullable(),
            cone_backfacing: is_backfacing(&cone, eye_f32),
            oct_f32: oct_f32s[idx],
            oct_snorm16: oct_s16s[idx],
            oct_snorm16_error_deg: oct_errs[idx],
            camera_distance: dist,
            selected_lod,
            budgeted_lod,
            selected_projected_error_px: safe_proj_err,
            selected_triangles: sel_lvl.triangle_count,
            budgeted_triangles: bud_lvl.triangle_count,
            triangle_count: cluster.triangles.len(),
        });
    }

    // Sort deterministically by 3D Hilbert curve index, breaking ties by original index.
    telemetry.sort_by_key(|c| (c.hilbert3_key, c.original_index));

    Ok(SpatialAnalysis {
        scene_minimal,
        scene_ritter,
        clusters: telemetry,
        total_unconstrained_tris,
        total_budgeted_tris,
    })
}

// ------------------------------------------------------------ tile ordering

fn compute_hilbert2_tile_order(
    width: u32,
    height: u32,
    tile_size: u32,
) -> BridgeResult<(u32, Vec<[u32; 2]>)> {
    let tiles_x = width.div_ceil(tile_size);
    let tiles_y = height.div_ceil(tile_size);
    let max_dim = tiles_x.max(tiles_y);
    let mut order = 1_u32;
    while (1_u32 << order) < max_dim {
        order += 1;
    }
    let mut coords: Vec<(u32, u32)> = Vec::with_capacity((tiles_x as usize) * (tiles_y as usize));
    for ty in 0..tiles_y {
        for tx in 0..tiles_x {
            let key = hilbert2_encode(order, tx, ty)
                .map_err(|e| AdaptiveRenderBridgeError::Spatial(format!("hilbert2_encode: {e}")))?;
            let decoded = hilbert2_decode(order, key)
                .map_err(|e| AdaptiveRenderBridgeError::Spatial(format!("hilbert2_decode: {e}")))?;
            if decoded != (tx, ty) {
                return Err(AdaptiveRenderBridgeError::Spatial(format!(
                    "hilbert2 round-trip mismatch at tile ({tx}, {ty})"
                )));
            }
            coords.push((tx, ty));
        }
    }
    let perm = sort_by_hilbert2(order, &coords)
        .map_err(|e| AdaptiveRenderBridgeError::Spatial(format!("sort_by_hilbert2: {e}")))?;
    let ordered = perm.into_iter().map(|i| [coords[i].0, coords[i].1]).collect();
    Ok((order, ordered))
}

// --------------------------------------------------------- render & AOV stage

struct RenderOutput {
    rgba: Vec<u8>,
    aov: AovSummary,
    histogram: RasterHistogramSummary,
}

fn build_studio_scene(
    spec: &AdaptiveRenderBridgeSpec,
    spatial: &SpatialAnalysis,
) -> BridgeResult<StudioScene> {
    let mut compact_tris: Vec<CompactTriangle> = Vec::new();
    let mut materials: Vec<RichMaterial> = Vec::with_capacity(spec.clusters.len());

    // Emit triangles in Hilbert-ordered cluster sequence so BVH material IDs follow spatial order.
    for (mat_id, entry) in spatial.clusters.iter().enumerate() {
        let cluster = &spec.clusters[entry.original_index];
        materials.push(RichMaterial::from_pbr(PbrMaterial {
            base_color: Vec3::new(
                cluster.base_color[0],
                cluster.base_color[1],
                cluster.base_color[2],
            ),
            metallic: cluster.metallic,
            roughness: cluster.roughness,
            specular_weight: 1.0,
            emission: Vec3::ZERO,
        }));
        let mid = u32::try_from(mat_id)
            .map_err(|_| AdaptiveRenderBridgeError::Render("material id overflow".into()))?;
        for &tri in &cluster.triangles {
            let p0 = cluster.positions[tri[0] as usize];
            let p1 = cluster.positions[tri[1] as usize];
            let p2 = cluster.positions[tri[2] as usize];
            let ct = CompactTriangle::from_vertices_flat(
                [p0[0] as f32, p0[1] as f32, p0[2] as f32],
                [p1[0] as f32, p1[1] as f32, p1[2] as f32],
                [p2[0] as f32, p2[1] as f32, p2[2] as f32],
                mid,
                0,
            )
            .map_err(|e| {
                AdaptiveRenderBridgeError::Render(format!(
                    "cluster {:?} triangle conversion: {e}",
                    cluster.name
                ))
            })?;
            compact_tris.push(ct);
        }
    }

    let bvh = StudioBvh::build(compact_tris, Vec::new(), COORD_ABS_MAX)
        .map_err(|e| AdaptiveRenderBridgeError::Render(format!("StudioBvh::build: {e}")))?;

    let scene_center = Vec3::new(
        spatial.scene_minimal.center.x,
        spatial.scene_minimal.center.y,
        spatial.scene_minimal.center.z,
    );
    let r = spatial.scene_minimal.radius.max(1.0);
    let key_light = AreaLightQuad::from_center_target(
        scene_center + Vec3::new(r * 2.2, r * 2.5, r * 2.0),
        scene_center,
        Vec3::new(0.0, 1.0, 0.0),
        r * 1.4,
        r * 1.4,
        Vec3::new(7.5, 7.1, 6.4),
    );
    let fill_light = AreaLightQuad::from_center_target(
        scene_center + Vec3::new(-r * 2.4, r * 1.0, r * 1.6),
        scene_center,
        Vec3::new(0.0, 1.0, 0.0),
        r * 1.6,
        r * 1.6,
        Vec3::new(2.2, 2.7, 3.6),
    );

    Ok(StudioScene {
        camera: Camera {
            eye: Vec3::new(spec.camera.eye[0], spec.camera.eye[1], spec.camera.eye[2]),
            look_at: Vec3::new(
                spec.camera.look_at[0],
                spec.camera.look_at[1],
                spec.camera.look_at[2],
            ),
            up: Vec3::new(spec.camera.up[0], spec.camera.up[1], spec.camera.up[2]),
            fov_y_deg: spec.camera.fov_y_deg,
        },
        bvh,
        materials,
        textures: Vec::new(),
        lights: vec![key_light, fill_light],
        backdrop: StudioBackdrop::studio_cyclorama_default(),
        character_aabb: Some(bvh_bounds_fallback(&spatial.scene_minimal)),
        lights_visible_to_camera: false,
    })
}

fn bvh_bounds_fallback(s: &Sphere) -> path_tracer::math::Aabb {
    let r = s.radius.max(0.01);
    path_tracer::math::Aabb {
        min: Vec3::new(s.center.x - r, s.center.y - r, s.center.z - r),
        max: Vec3::new(s.center.x + r, s.center.y + r, s.center.z + r),
    }
}

fn render_and_analyze(
    spec: &AdaptiveRenderBridgeSpec,
    spatial: &SpatialAnalysis,
    tile_order: &[[u32; 2]],
) -> BridgeResult<RenderOutput> {
    let scene = build_studio_scene(spec, spatial)?;
    let w = spec.width as usize;
    let h = spec.height as usize;
    let pixel_count = w
        .checked_mul(h)
        .ok_or_else(|| AdaptiveRenderBridgeError::Render("preview pixel count overflow".into()))?;

    let mut radiance_buf = vec![[0.0_f32; 3]; pixel_count];
    let mut albedo_buf = vec![[0.0_f32; 3]; pixel_count];
    let mut normal_buf = vec![[0.0_f32; 3]; pixel_count];
    let mut tile_id_buf = vec![0_u32; pixel_count];

    for (dispatch_idx, &[tx, ty]) in tile_order.iter().enumerate() {
        let tile_x = tx * spec.tile_size;
        let tile_y = ty * spec.tile_size;
        let tile_w = (spec.width - tile_x).min(spec.tile_size);
        let tile_h = (spec.height - tile_y).min(spec.tile_size);

        let params = TileRenderParams {
            full_width: spec.width,
            full_height: spec.height,
            tile_x,
            tile_y,
            tile_w,
            tile_h,
            halo_px: 0,
            spp: spec.spp,
            min_spp: spec.spp,
            variance_threshold: 0.0,
            max_depth: spec.max_depth,
            sss_max_steps: 0,
            seed: spec.seed,
            num_threads: 1,
            denoise: false,
            sigma_color: 0.35,
            sigma_normal: 0.25,
            sigma_albedo: 0.20,
        };
        let out = render_tile_st(&scene, params);
        for ly in 0..tile_h as usize {
            for lx in 0..tile_w as usize {
                let src = ly * (tile_w as usize) + lx;
                let dst = (tile_y as usize + ly) * w + (tile_x as usize + lx);
                radiance_buf[dst] = out.radiance[src];
                albedo_buf[dst] = out.albedo[src];
                normal_buf[dst] = out.normal[src];
                tile_id_buf[dst] = dispatch_idx as u32;
            }
        }
    }

    // Plan and pack interleaved multi-pass AOV frame via studio_render::aov_layout.
    let layout = AovLayout::plan(&[
        AovSpec::new(BEAUTY, &["r", "g", "b"], ChannelType::F16),
        AovSpec::new("albedo", &["r", "g", "b"], ChannelType::F16),
        AovSpec::new("normal", &["x", "y", "z"], ChannelType::F16),
        AovSpec::new("tile_dispatch", &["id"], ChannelType::U32),
    ])
    .map_err(|e| AdaptiveRenderBridgeError::Render(format!("AovLayout::plan: {e}")))?;
    let buffer_bytes = layout
        .buffer_len(w, h)
        .map_err(|e| AdaptiveRenderBridgeError::Render(format!("AovLayout::buffer_len: {e}")))?;
    let mut aov_bytes = vec![0_u8; buffer_bytes];
    let stride = layout.pixel_stride_bytes;
    let mut px_map = BTreeMap::new();
    for i in 0..pixel_count {
        let r = radiance_buf[i];
        let a = albedo_buf[i];
        let n = normal_buf[i];
        px_map.insert(BEAUTY.to_string(), vec![r[0], r[1], r[2]]);
        px_map.insert("albedo".to_string(), vec![a[0], a[1], a[2]]);
        px_map.insert("normal".to_string(), vec![n[0], n[1], n[2]]);
        px_map.insert("tile_dispatch".to_string(), vec![tile_id_buf[i] as f32]);
        let start = i * stride;
        layout
            .pack_pixel_f32(&px_map, &mut aov_bytes[start..start + stride])
            .map_err(|e| AdaptiveRenderBridgeError::Render(format!("AOV pack pixel {i}: {e}")))?;
    }
    // Verify round-trip unpacking at corner and center pixels.
    let sample_indices = [0_usize, pixel_count / 2];
    for si in sample_indices {
        let start = si * stride;
        let unpacked = layout
            .unpack_pixel_f32(&aov_bytes[start..start + stride])
            .map_err(|e| AdaptiveRenderBridgeError::Render(format!("AOV unpack pixel {si}: {e}")))?;
        let has_beauty = unpacked
            .get(BEAUTY)
            .is_some_and(|v| v.len() == 3 && v.iter().all(|c| c.is_finite()));
        if !has_beauty {
            return Err(AdaptiveRenderBridgeError::Render(format!(
                "AOV beauty round-trip failed at pixel {si}"
            )));
        }
    }
    let aov_names: Vec<String> = layout.entries.iter().map(|e| e.name.clone()).collect();
    let offsets: BTreeMap<String, usize> = layout
        .entries
        .iter()
        .map(|e| (e.name.clone(), e.byte_offset))
        .collect();
    let aov_summary = AovSummary {
        pixel_stride_bytes: stride,
        buffer_bytes,
        aov_names,
        offsets,
        roundtrip_verified: true,
    };

    // Tonemap linear HDR beauty to sRGB RGBA8 (`tonemap_to_srgb_u8` takes a linear gain).
    let exposure_gain = spec.exposure.exp2();
    let mut rgba = vec![0_u8; pixel_count * 4];
    for (i, &rad) in radiance_buf.iter().enumerate() {
        let lin = Vec3::new(f64::from(rad[0]), f64::from(rad[1]), f64::from(rad[2]));
        let rgb = tonemap_to_srgb_u8(lin, exposure_gain, ToneMapOp::KhronosPbrNeutral);
        let o = i * 4;
        rgba[o] = rgb[0];
        rgba[o + 1] = rgb[1];
        rgba[o + 2] = rgb[2];
        rgba[o + 3] = 255;
    }

    // Round-trip preview through raster::tile + raster::layer::Document compositing.
    let tiles_x = spec.width.div_ceil(TILE_SIZE as u32);
    let tiles_y = spec.height.div_ceil(TILE_SIZE as u32);
    let mut store = TileStore::new();
    for ty in 0..tiles_y {
        for tx in 0..tiles_x {
            let mut tile = Tile::default();
            let base_x = (tx as usize) * TILE_SIZE;
            let base_y = (ty as usize) * TILE_SIZE;
            let copy_w = (w - base_x).min(TILE_SIZE);
            let copy_h = (h - base_y).min(TILE_SIZE);
            for ly in 0..copy_h {
                for lx in 0..copy_w {
                    let o = ((base_y + ly) * w + (base_x + lx)) * 4;
                    let px = [
                        f32::from(rgba[o]) / 255.0,
                        f32::from(rgba[o + 1]) / 255.0,
                        f32::from(rgba[o + 2]) / 255.0,
                        f32::from(rgba[o + 3]) / 255.0,
                    ];
                    tile.set_pixel(lx, ly, px).map_err(|e| {
                        AdaptiveRenderBridgeError::Render(format!("raster tile set_pixel: {e}"))
                    })?;
                }
            }
            store.write_tile(tx as i32, ty as i32, tile);
        }
    }
    let layer = Layer::new(store, 1.0, BlendMode::Normal, None)
        .map_err(|e| AdaptiveRenderBridgeError::Render(format!("raster Layer::new: {e}")))?;
    let mut doc = Document::new(spec.width, spec.height)
        .map_err(|e| AdaptiveRenderBridgeError::Render(format!("raster Document::new: {e}")))?;
    doc.push_layer(layer);
    let composited = composite_document(&doc)
        .map_err(|e| AdaptiveRenderBridgeError::Render(format!("raster composite_document: {e}")))?;
    let composited_tiles = composited.len();

    // Extract RGBA8 from composited tiles and compute luma histogram via raster::histogram.
    let mut final_rgba = vec![0_u8; pixel_count * 4];
    for ty in 0..tiles_y {
        for tx in 0..tiles_x {
            let Some(tile) = composited.tile_at(tx as i32, ty as i32) else {
                continue;
            };
            let base_x = (tx as usize) * TILE_SIZE;
            let base_y = (ty as usize) * TILE_SIZE;
            let copy_w = (w - base_x).min(TILE_SIZE);
            let copy_h = (h - base_y).min(TILE_SIZE);
            for ly in 0..copy_h {
                for lx in 0..copy_w {
                    let px = tile.pixel(lx, ly).map_err(|e| {
                        AdaptiveRenderBridgeError::Render(format!("raster tile read: {e}"))
                    })?;
                    let o = ((base_y + ly) * w + (base_x + lx)) * 4;
                    final_rgba[o] = (px[0] * 255.0).round().clamp(0.0, 255.0) as u8;
                    final_rgba[o + 1] = (px[1] * 255.0).round().clamp(0.0, 255.0) as u8;
                    final_rgba[o + 2] = (px[2] * 255.0).round().clamp(0.0, 255.0) as u8;
                    final_rgba[o + 3] = (px[3] * 255.0).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    }

    let hist = Histogram::from_rgba8_luma(&final_rgba)
        .map_err(|e| AdaptiveRenderBridgeError::Render(format!("raster histogram: {e}")))?;
    let cdf = hist.cdf();
    if cdf[255] != hist.total {
        return Err(AdaptiveRenderBridgeError::Render(
            "raster histogram CDF total mismatch".into(),
        ));
    }
    let (min_luma, max_luma) = hist.min_max();
    let p05_luma = hist
        .percentile(5.0)
        .map_err(|e| AdaptiveRenderBridgeError::Render(format!("histogram p05: {e}")))?;
    let p50_luma = hist
        .percentile(50.0)
        .map_err(|e| AdaptiveRenderBridgeError::Render(format!("histogram p50: {e}")))?;
    let p95_luma = hist
        .percentile(95.0)
        .map_err(|e| AdaptiveRenderBridgeError::Render(format!("histogram p95: {e}")))?;
    let otsu = otsu_threshold(&hist);

    Ok(RenderOutput {
        rgba: final_rgba,
        aov: aov_summary,
        histogram: RasterHistogramSummary {
            total_pixels: hist.total,
            mean_luma: hist.mean(),
            min_luma,
            max_luma,
            p05_luma,
            p50_luma,
            p95_luma,
            otsu_threshold: otsu,
            composited_tiles,
        },
    })
}

// ------------------------------------------------------------ JSON encoding

fn obj(pairs: Vec<(&str, JsonValue)>) -> JsonValue {
    let mut map = BTreeMap::new();
    for (k, v) in pairs {
        map.insert(k.to_string(), v);
    }
    JsonValue::Object(map)
}

fn json_f64(v: f64) -> JsonValue {
    JsonValue::Float(if v.is_finite() { v } else { 0.0 })
}

fn json_sphere(s: SphereReport) -> JsonValue {
    obj(vec![
        (
            "center",
            JsonValue::Array(s.center.into_iter().map(json_f64).collect()),
        ),
        ("radius", json_f64(s.radius)),
    ])
}

fn build_telemetry_json(
    spec: &AdaptiveRenderBridgeSpec,
    spatial: &SpatialAnalysis,
    tile_order_2d: u32,
    tile_dispatch: &[[u32; 2]],
    aov: &AovSummary,
    hist: &RasterHistogramSummary,
) -> BridgeResult<String> {
    let clusters_json: Vec<JsonValue> = spatial
        .clusters
        .iter()
        .map(|c| {
            obj(vec![
                ("budgeted_lod", JsonValue::Int(c.budgeted_lod as i64)),
                (
                    "budgeted_triangles",
                    JsonValue::Int(c.budgeted_triangles as i64),
                ),
                ("camera_distance", json_f64(c.camera_distance)),
                (
                    "cone_axis",
                    JsonValue::Array(c.cone_axis.into_iter().map(|v| json_f64(f64::from(v))).collect()),
                ),
                ("cone_backfacing", JsonValue::Bool(c.cone_backfacing)),
                (
                    "cone_cos_half_angle",
                    json_f64(f64::from(c.cone_cos_half_angle)),
                ),
                ("cone_cullable", JsonValue::Bool(c.cone_cullable)),
                (
                    "hilbert3_key",
                    JsonValue::String(c.hilbert3_key.to_string()),
                ),
                (
                    "hilbert_grid",
                    JsonValue::Array(c.hilbert_grid.into_iter().map(|v| JsonValue::Int(i64::from(v))).collect()),
                ),
                ("minimal_sphere", json_sphere(c.minimal_sphere)),
                ("name", JsonValue::String(c.name.clone())),
                (
                    "oct_f32",
                    JsonValue::Array(c.oct_f32.into_iter().map(|v| json_f64(f64::from(v))).collect()),
                ),
                (
                    "oct_snorm16",
                    JsonValue::Array(c.oct_snorm16.into_iter().map(|v| JsonValue::Int(i64::from(v))).collect()),
                ),
                (
                    "oct_snorm16_error_deg",
                    json_f64(f64::from(c.oct_snorm16_error_deg)),
                ),
                ("original_index", JsonValue::Int(c.original_index as i64)),
                ("ritter_sphere", json_sphere(c.ritter_sphere)),
                ("selected_lod", JsonValue::Int(c.selected_lod as i64)),
                (
                    "selected_projected_error_px",
                    json_f64(c.selected_projected_error_px),
                ),
                (
                    "selected_triangles",
                    JsonValue::Int(c.selected_triangles as i64),
                ),
                ("sphere_tightness_ratio", json_f64(c.sphere_tightness_ratio)),
                ("triangle_count", JsonValue::Int(c.triangle_count as i64)),
            ])
        })
        .collect();

    let offsets_json: BTreeMap<String, JsonValue> = aov
        .offsets
        .iter()
        .map(|(k, &v)| (k.clone(), JsonValue::Int(v as i64)))
        .collect();

    let tiles_json: Vec<JsonValue> = tile_dispatch
        .iter()
        .map(|&[tx, ty]| JsonValue::Array(vec![JsonValue::Int(i64::from(tx)), JsonValue::Int(i64::from(ty))]))
        .collect();

    let root = obj(vec![
        (
            "aov",
            obj(vec![
                (
                    "aov_names",
                    JsonValue::Array(aov.aov_names.iter().cloned().map(JsonValue::String).collect()),
                ),
                ("buffer_bytes", JsonValue::Int(aov.buffer_bytes as i64)),
                ("offsets", JsonValue::Object(offsets_json)),
                (
                    "pixel_stride_bytes",
                    JsonValue::Int(aov.pixel_stride_bytes as i64),
                ),
                ("roundtrip_verified", JsonValue::Bool(aov.roundtrip_verified)),
            ]),
        ),
        ("clusters", JsonValue::Array(clusters_json)),
        ("hilbert_order_3d", JsonValue::Int(i64::from(spec.hilbert_order_3d))),
        (
            "histogram",
            obj(vec![
                ("composited_tiles", JsonValue::Int(hist.composited_tiles as i64)),
                ("max_luma", JsonValue::Int(i64::from(hist.max_luma))),
                ("mean_luma", json_f64(hist.mean_luma)),
                ("min_luma", JsonValue::Int(i64::from(hist.min_luma))),
                ("otsu_threshold", JsonValue::Int(i64::from(hist.otsu_threshold))),
                ("p05_luma", JsonValue::Int(i64::from(hist.p05_luma))),
                ("p50_luma", JsonValue::Int(i64::from(hist.p50_luma))),
                ("p95_luma", JsonValue::Int(i64::from(hist.p95_luma))),
                ("total_pixels", JsonValue::Int(hist.total_pixels as i64)),
            ]),
        ),
        ("name", JsonValue::String(spec.name.clone())),
        (
            "preview_size",
            JsonValue::Array(vec![
                JsonValue::Int(i64::from(spec.width)),
                JsonValue::Int(i64::from(spec.height)),
            ]),
        ),
        (
            "scene_minimal_sphere",
            json_sphere(SphereReport::from_sphere(spatial.scene_minimal)),
        ),
        (
            "scene_ritter_sphere",
            json_sphere(SphereReport::from_sphere(spatial.scene_ritter)),
        ),
        ("schema", JsonValue::String(TELEMETRY_SCHEMA.to_string())),
        ("seed", JsonValue::String(spec.seed.to_string())),
        ("spp", JsonValue::Int(i64::from(spec.spp))),
        ("tile_dispatch_order", JsonValue::Array(tiles_json)),
        ("tile_hilbert_order_2d", JsonValue::Int(i64::from(tile_order_2d))),
        (
            "total_budgeted_triangles",
            JsonValue::Int(spatial.total_budgeted_tris as i64),
        ),
        (
            "total_unconstrained_triangles",
            JsonValue::Int(spatial.total_unconstrained_tris as i64),
        ),
        ("triangle_budget", JsonValue::Int(spec.triangle_budget as i64)),
    ]);

    to_json_pretty(&root)
        .map(|s| format!("{s}\n"))
        .map_err(|e| AdaptiveRenderBridgeError::Render(format!("telemetry JSON encode: {e}")))
}

fn build_manifest_json(
    spec: &AdaptiveRenderBridgeSpec,
    entries: &[(&'static str, String, AssetKind, Vec<u8>)],
) -> BridgeResult<String> {
    let prefix = bridge_uri_prefix(&spec.name);
    let artifacts_json: Vec<JsonValue> = entries
        .iter()
        .map(|(role, file, kind, bytes)| {
            obj(vec![
                ("bytes", JsonValue::Int(bytes.len() as i64)),
                ("file", JsonValue::String(file.clone())),
                ("kind", JsonValue::String(kind.as_str().to_string())),
                ("role", JsonValue::String((*role).to_string())),
                ("sha256", JsonValue::String(sha256_hex(bytes))),
                ("uri", JsonValue::String(format!("{prefix}/{file}"))),
            ])
        })
        .collect();

    let root = obj(vec![
        ("artifacts", JsonValue::Array(artifacts_json)),
        ("cluster_count", JsonValue::Int(spec.clusters.len() as i64)),
        ("name", JsonValue::String(spec.name.clone())),
        (
            "preview_size",
            JsonValue::Array(vec![
                JsonValue::Int(i64::from(spec.width)),
                JsonValue::Int(i64::from(spec.height)),
            ]),
        ),
        ("schema", JsonValue::String(MANIFEST_SCHEMA.to_string())),
        ("uri_prefix", JsonValue::String(prefix)),
    ]);

    to_json_pretty(&root)
        .map(|s| format!("{s}\n"))
        .map_err(|e| AdaptiveRenderBridgeError::Render(format!("manifest JSON encode: {e}")))
}

// ------------------------------------------------------------ artifact I/O

fn io_err(path: &Path, e: std::io::Error) -> AdaptiveRenderBridgeError {
    AdaptiveRenderBridgeError::Io {
        path: path.display().to_string(),
        message: e.to_string(),
    }
}

fn io_msg(path: &Path, message: &str) -> AdaptiveRenderBridgeError {
    AdaptiveRenderBridgeError::Io {
        path: path.display().to_string(),
        message: message.to_string(),
    }
}

/// Rebuilds `path` from its components so trailing `/` or `/.` cannot hide a symlink.
fn normalize_path(path: &Path) -> BridgeResult<PathBuf> {
    let normalized: PathBuf = path.components().collect();
    if normalized.as_os_str().is_empty() {
        return Err(io_msg(path, "empty path"));
    }
    Ok(normalized)
}

fn lstat(path: &Path) -> BridgeResult<Option<std::fs::Metadata>> {
    let path = normalize_path(path)?;
    match std::fs::symlink_metadata(&path) {
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_err(&path, e)),
    }
}

fn require_real_dir(path: &Path, meta: &std::fs::Metadata) -> BridgeResult<()> {
    if meta.file_type().is_symlink() {
        return Err(io_msg(
            path,
            "refusing to use a symbolic link as a directory",
        ));
    }
    if !meta.is_dir() {
        return Err(io_msg(path, "exists and is not a directory"));
    }
    Ok(())
}

/// Creates `dir` and missing parents one level at a time, refusing symlinks on
/// every existing ancestor and created directory.
fn create_real_dir_all(dir: &Path) -> BridgeResult<()> {
    let dir = normalize_path(dir)?;
    let mut missing: Vec<&Path> = Vec::new();
    let mut found_existing = false;
    for cur in dir.ancestors() {
        if cur.as_os_str().is_empty() {
            break;
        }
        match lstat(cur)? {
            Some(meta) => {
                require_real_dir(cur, &meta)?;
                found_existing = true;
            }
            None if found_existing => {
                return Err(io_msg(cur, "ancestor vanished during directory checks"));
            }
            None => missing.push(cur),
        }
    }
    for d in missing.into_iter().rev() {
        match std::fs::create_dir(d) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(io_err(d, e)),
        }
        match lstat(d)? {
            Some(meta) => require_real_dir(d, &meta)?,
            None => return Err(io_msg(d, "vanished after creation")),
        }
    }
    Ok(())
}

fn create_staging_dir(out_dir: &Path, name: &str) -> BridgeResult<PathBuf> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    for _ in 0..64 {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = out_dir.join(format!(".{name}.adaptive-staging-{pid}-{n}"));
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(io_err(&dir, e)),
        }
    }
    Err(io_msg(
        out_dir,
        "could not create a unique staging directory",
    ))
}

/// Record files actually acquired by this attempt. A recovery directory can
/// also hold un-restored originals and entries deposited by other writers.
#[derive(Clone)]
struct TrackedFile {
    id: foundation::file_id::FileId,
    meta: std::fs::Metadata,
}

impl TrackedFile {
    fn from_path(path: &Path) -> std::io::Result<Self> {
        let meta = std::fs::symlink_metadata(path)?;
        let id = foundation::file_id::FileId::from_path(path)?;
        Ok(Self { id, meta })
    }

    fn from_file(file: &std::fs::File) -> std::io::Result<Self> {
        let meta = file.metadata()?;
        let id = foundation::file_id::FileId::from_file(file)?;
        Ok(Self { id, meta })
    }
}

#[derive(Default)]
struct StageCleanup {
    files: BTreeMap<PathBuf, TrackedFile>,
    previous: bool,
    retain: bool,
}

fn check_publication_dir(path: &Path) -> BridgeResult<()> {
    let meta = lstat(path)?.ok_or_else(|| io_msg(path, "directory vanished during publication"))?;
    require_real_dir(path, &meta)
}

fn same_file(a: &TrackedFile, b: &TrackedFile) -> bool {
    a.id == b.id && a.meta.is_file() && b.meta.is_file()
}

fn unchanged_file(a: &TrackedFile, b: &TrackedFile) -> bool {
    same_file(a, b)
        && a.meta.len() == b.meta.len()
        && a.meta.modified().ok() == b.meta.modified().ok()
        && a.meta.permissions() == b.meta.permissions()
}

fn capture_renamed(path: &Path, owner: &mut TrackedFile) -> std::io::Result<()> {
    let current = TrackedFile::from_path(path)?;
    if !unchanged_file(&current, owner) {
        return Err(std::io::Error::other("artifact changed during rename"));
    }
    *owner = current;
    Ok(())
}

impl StageCleanup {
    fn check_file(&self, path: &Path) -> BridgeResult<()> {
        let changed = || io_msg(path, "staging file missing or changed");
        let expected = self.files.get(path).ok_or_else(changed)?;
        let Some(_) = lstat(path)? else {
            return Err(changed());
        };
        if !TrackedFile::from_path(path).is_ok_and(|current| unchanged_file(expected, &current)) {
            return Err(changed());
        }
        Ok(())
    }

    fn finish(&self, staging: &Path) -> BridgeResult<()> {
        if self.retain {
            return Ok(());
        }
        check_publication_dir(staging)?;
        let backup = staging.join(".previous");
        if self.previous {
            check_publication_dir(&backup)?;
        }
        for file in self.files.keys() {
            if lstat(file)?.is_some() {
                self.check_file(file)?;
                std::fs::remove_file(file).map_err(|e| io_err(file, e))?;
            }
        }
        if self.previous {
            std::fs::remove_dir(&backup).map_err(|e| io_err(&backup, e))?;
        }
        std::fs::remove_dir(staging).map_err(|e| io_err(staging, e))
    }
}

fn write_new_file(path: &Path, bytes: &[u8], cleanup: &mut StageCleanup) -> BridgeResult<()> {
    use std::io::Write as _;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| io_err(path, e))?;
    let written = f.write_all(bytes).and_then(|()| f.sync_all());
    let identity = TrackedFile::from_file(&f).map_err(|e| io_err(path, e))?;
    drop(f);
    let _ = lstat(path)?.ok_or_else(|| io_msg(path, "staging file disappeared"))?;
    let current = TrackedFile::from_path(path).map_err(|e| io_err(path, e))?;
    if !same_file(&identity, &current) {
        return Err(io_msg(path, "staging file replaced"));
    }
    cleanup.files.insert(path.to_owned(), current);
    written.map_err(|e| io_err(path, e))
}

fn write_artifacts_atomically(
    out_dir: &Path,
    job_dir: &Path,
    name: &str,
    files: &[(&str, &[u8])],
) -> BridgeResult<()> {
    create_real_dir_all(out_dir)?;
    let job_exists = match lstat(job_dir)? {
        Some(meta) => {
            require_real_dir(job_dir, &meta)?;
            true
        }
        None => false,
    };
    if job_exists {
        for (file, _) in files {
            let target = job_dir.join(file);
            if let Some(meta) = lstat(&target)? {
                if meta.file_type().is_symlink() {
                    return Err(io_msg(&target, "refusing to overwrite a symbolic link"));
                }
                if !meta.is_file() {
                    return Err(io_msg(&target, "exists and is not a regular file"));
                }
            }
        }
    }
    let staging = create_staging_dir(out_dir, name)?;
    #[cfg(test)]
    tests::before_writes(&staging);
    let mut cleanup = StageCleanup::default();
    let mut result = stage_and_commit(&staging, job_dir, job_exists, files, &mut cleanup);
    // A successful fresh rename consumes the stage. Never clean a reused path.
    if (job_exists || result.is_err())
        && let Err(error) = cleanup.finish(&staging)
    {
        if let Err(AdaptiveRenderBridgeError::Io { message, .. }) = &mut result {
            message.push_str(&format!(" (cleanup failed: {error})"));
        } else {
            // The new files are committed. Keep DB adoption possible even if
            // cleanup or the diagnostic stream itself is unavailable.
            use std::io::Write as _;
            let _ = writeln!(
                std::io::stderr().lock(),
                "Adaptive render published, cleanup failed: {error}"
            );
        }
    }

    result
}

fn stage_and_commit(
    staging: &Path,
    job_dir: &Path,
    job_exists: bool,
    files: &[(&str, &[u8])],
    cleanup: &mut StageCleanup,
) -> BridgeResult<()> {
    check_publication_dir(staging)?;
    for &(file, bytes) in files {
        write_new_file(&staging.join(file), bytes, cleanup)?;
    }
    if !job_exists {
        if lstat(job_dir)?.is_some() {
            return Err(io_msg(job_dir, "target appeared during publication"));
        }
        for &(file, _) in files {
            cleanup.check_file(&staging.join(file))?;
        }
        if std::fs::read_dir(staging)
            .map_err(|e| io_err(staging, e))?
            .count()
            != files.len()
        {
            return Err(io_msg(staging, "unexpected files in staging directory"));
        }
        return std::fs::rename(staging, job_dir).map_err(|e| io_err(job_dir, e));
    }
    let backup = staging.join(".previous");
    std::fs::create_dir(&backup).map_err(|e| io_err(&backup, e))?;
    cleanup.previous = true;
    let mut done = Vec::with_capacity(files.len());
    let mut failure = None;
    for &(file, bytes) in files {
        let target = job_dir.join(file);
        let previous = backup.join(file);
        let staged = staging.join(file);
        let mut install = || {
            check_publication_dir(job_dir)?;
            check_publication_dir(&backup)?;
            let old = match lstat(&target)? {
                Some(meta) => Some(TrackedFile {
                    id: foundation::file_id::FileId::from_path(&target)
                        .map_err(|e| io_err(&target, e))?,
                    meta,
                }),
                None => None,
            };
            let had_previous = old.is_some();
            if let Some(entry) = &old {
                let meta = &entry.meta;
                if meta.file_type().is_symlink() {
                    return Err(io_msg(&target, "refusing to overwrite a symbolic link"));
                }
                if !meta.is_file() {
                    return Err(io_msg(&target, "exists and is not a regular file"));
                }
                if lstat(&previous)?.is_some() {
                    return Err(io_msg(&previous, "backup path occupied"));
                }
                std::fs::rename(&target, &previous).map_err(|e| io_err(&target, e))?;
            }
            // Track even the final member between backup and installation.
            done.push((file, had_previous, None));
            if let Some(meta) = old {
                let owner = cleanup.files.entry(previous.clone()).or_insert(meta);
                capture_renamed(&previous, owner).map_err(|e| io_err(&previous, e))?;
            }
            #[cfg(test)]
            if done.len() == files.len() {
                tests::before_last_install(staging, &target);
            }
            check_publication_dir(job_dir)?;
            if lstat(&target)?.is_some() {
                return Err(io_msg(&target, "target appeared during publication"));
            }
            check_publication_dir(staging)?;
            cleanup.check_file(&staged)?;
            std::fs::rename(&staged, &target).map_err(|e| io_err(&target, e))?;
            let installed = cleanup.files.remove(&staged).expect("checked staged file");
            let (_, owner) = done
                .last_mut()
                .expect("tracked install")
                .2
                .insert((bytes, installed));
            capture_renamed(&target, owner).map_err(|e| io_err(&target, e))?;
            Ok(())
        };
        if let Err(error) = install() {
            failure = Some(error);
            break;
        }
    }
    let Some(mut err) = failure else {
        return Ok(());
    };
    for (file, had_previous, installed) in done.into_iter().rev() {
        if !had_previous && installed.is_none() {
            continue;
        }
        let target = job_dir.join(file);
        let previous = backup.join(file);
        let mut restore = || {
            check_publication_dir(job_dir)?;
            let current = lstat(&target)?;
            if lstat(&target)?.is_some() {
                let changed = || io_msg(&target, "target occupied or edited");
                let (expected, installed) = installed.as_ref().ok_or_else(changed)?;
                let current = TrackedFile::from_path(&target).map_err(|e| io_err(&target, e))?;
                if !unchanged_file(&current, installed) {
                    return Err(changed());
                }
                use std::io::Read as _;
                let mut input = std::fs::File::open(&target).map_err(|e| io_err(&target, e))?;
                let mut buf = [0; 8192];
                for part in expected.chunks(buf.len()) {
                    input
                        .read_exact(&mut buf[..part.len()])
                        .map_err(|e| io_err(&target, e))?;
                    if &buf[..part.len()] != part {
                        return Err(changed());
                    }
                }
            }
            if had_previous {
                check_publication_dir(&backup)?;
                cleanup.check_file(&previous)?;
                // Never unlink the current file to force a replacement.
                std::fs::rename(&previous, &target).map_err(|e| io_err(&target, e))?;
                cleanup.files.remove(&previous);
            } else if current.is_some() {
                std::fs::remove_file(&target).map_err(|e| io_err(&target, e))?;
            }
            Ok(())
        };
        if let Err(problem) = restore() {
            let detail = if had_previous {
                cleanup.retain = true;
                format!(
                    "restore of {} failed: {problem}. Recovery backup: {}",
                    target.display(),
                    previous.display()
                )
            } else {
                format!("rollback of {} failed: {problem}", target.display())
            };
            if let AdaptiveRenderBridgeError::Io { message, .. } = &mut err {
                message.push_str(&format!(" ({detail})"));
            }
        }
    }
    Err(err)
}


// -------------------------------------------------------------- entry point

/// Runs the Adaptive Render <-> Studio-Render / Path-Tracer / Raster / AssetDb bridge.
///
/// Fails closed: validates the spec and output path, computes every spatial,
/// LOD, render, AOV, raster, and manifest artifact on CPU (no GPU adapter),
/// stages registration and dependency edges on a clone of `db`, writes all
/// files atomically without following symlinks, and replaces `*db` only once
/// every file is committed on disk.
pub fn run_adaptive_render_bridge(
    spec: &AdaptiveRenderBridgeSpec,
    out_dir: &Path,
    db: &mut AssetDb,
) -> Result<AdaptiveRenderBridgeReport, AdaptiveRenderBridgeError> {
    spec.validate()?;
    let out_dir = validate_out_dir(out_dir)?;
    let job_dir = out_dir.join(&spec.name);

    // 1. CPU-safe adaptive_render spatial ordering, cones, octahedral normals, and LOD planning.
    let spatial = analyze_spatial_and_lod(spec)?;
    let (tile_hilbert_order_2d, tile_dispatch_order) =
        compute_hilbert2_tile_order(spec.width, spec.height, spec.tile_size)?;

    // 2. Headless CPU path-tracing + AOV layout packing + raster tile compositing & histogram.
    let rendered = render_and_analyze(spec, &spatial, &tile_dispatch_order)?;
    let png = mediaio::png::export_rgba_png_bytes(spec.width, spec.height, &rendered.rgba)
        .map_err(AdaptiveRenderBridgeError::Render)?;

    let telemetry_json = build_telemetry_json(
        spec,
        &spatial,
        tile_hilbert_order_2d,
        &tile_dispatch_order,
        &rendered.aov,
        &rendered.histogram,
    )?;

    let [preview_file, telemetry_file, manifest_file] = artifact_file_names(&spec.name);
    let mut entries: Vec<(&'static str, String, AssetKind, Vec<u8>)> = vec![
        ("preview", preview_file, AssetKind::Texture, png),
        (
            "telemetry",
            telemetry_file,
            AssetKind::Generic,
            telemetry_json.clone().into_bytes(),
        ),
    ];
    let manifest_json = build_manifest_json(spec, &entries)?;
    entries.push((
        "manifest",
        manifest_file,
        AssetKind::Generic,
        manifest_json.clone().into_bytes(),
    ));

    // 3. Stage AssetDb registration + dependency edges before touching disk.
    let prefix = bridge_uri_prefix(&spec.name);
    let mut staged = db.clone();
    let mut artifacts = Vec::with_capacity(entries.len());
    for &(role, ref file, kind, ref bytes) in &entries {
        let sha256 = sha256_hex(bytes);
        let uri = format!("{prefix}/{file}");
        let metadata = BTreeMap::from([
            ("bridge".to_string(), "adaptive_render_bridge".to_string()),
            ("schema".to_string(), MANIFEST_SCHEMA.to_string()),
            ("name".to_string(), spec.name.clone()),
            ("role".to_string(), role.to_string()),
            (
                "format".to_string(),
                file.rsplit('.').next().unwrap_or("").to_string(),
            ),
            ("sha256".to_string(), sha256.clone()),
            ("source".to_string(), "adaptive_render".to_string()),
        ]);
        let asset_id = staged.upsert(uri.clone(), kind, bytes.clone(), metadata);
        artifacts.push(AdaptiveRenderArtifact {
            role,
            file: file.clone(),
            uri,
            path: job_dir.join(file),
            asset_id,
            kind,
            sha256,
            byte_len: bytes.len(),
        });
    }

    let id = |role: &str| {
        artifacts
            .iter()
            .find(|a| a.role == role)
            .map(|a| a.asset_id)
            .ok_or_else(|| AdaptiveRenderBridgeError::AssetDb(format!("{role} not published")))
    };
    let preview_id = id("preview")?;
    let telemetry_id = id("telemetry")?;
    let manifest_id = id("manifest")?;
    for (dependent, depends_on) in [
        (preview_id, telemetry_id),
        (manifest_id, preview_id),
        (manifest_id, telemetry_id),
    ] {
        staged
            .add_dependency(dependent, depends_on)
            .map_err(|e| AdaptiveRenderBridgeError::AssetDb(e.to_string()))?;
    }
    for a in &artifacts {
        let ok = staged
            .get_by_uri(&a.uri)
            .is_some_and(|rec| rec.id == a.asset_id && sha256_hex(&rec.payload) == a.sha256);
        if !ok {
            return Err(AdaptiveRenderBridgeError::AssetDb(format!(
                "{} does not match its digest after publish",
                a.uri
            )));
        }
    }

    // 4. Write all artifacts atomically, then commit AssetDb.
    let files: Vec<(&str, &[u8])> = entries
        .iter()
        .map(|(_, file, _, bytes)| (file.as_str(), bytes.as_slice()))
        .collect();
    write_artifacts_atomically(&out_dir, &job_dir, &spec.name, &files)?;
    *db = staged;

    Ok(AdaptiveRenderBridgeReport {
        schema: MANIFEST_SCHEMA.to_string(),
        name: spec.name.clone(),
        out_dir: job_dir,
        preview_size: (spec.width, spec.height),
        scene_minimal_sphere: SphereReport::from_sphere(spatial.scene_minimal),
        scene_ritter_sphere: SphereReport::from_sphere(spatial.scene_ritter),
        hilbert_order_3d: spec.hilbert_order_3d,
        tile_hilbert_order_2d,
        tile_dispatch_order,
        total_unconstrained_triangles: spatial.total_unconstrained_tris,
        total_budgeted_triangles: spatial.total_budgeted_tris,
        triangle_budget: spec.triangle_budget,
        clusters: spatial.clusters,
        aov: rendered.aov,
        histogram: rendered.histogram,
        telemetry_json,
        manifest_json,
        artifacts,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    // Synchronize a real filesystem change with a precise publication phase.
    // No operation or result in the bridge is stubbed.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Obstruction {
        LastWrite,
        MissingStage,
        Directory,
        RegularFile,
        EditedEarlier,
        Cleanup,
    }
    thread_local! { static CHANGE: std::cell::Cell<Option<Obstruction>> = const { std::cell::Cell::new(None) }; }
    const LAST: &str = "cut_manifest.json";
    const EARLIER: &str = "cut_preview.png";
    const PREVIOUS: &str = ".previous";
    pub(super) fn before_writes(stage: &Path) {
        if CHANGE.get() == Some(Obstruction::LastWrite) {
            CHANGE.take();
            std::fs::write(stage.join(LAST), b"another writer").unwrap();
        }
    }
    pub(super) fn before_last_install(stage: &Path, target: &Path) {
        use std::fs;
        if let Some(change) = CHANGE.take() {
            assert_eq!(target.file_name().unwrap(), LAST);
            match change {
                Obstruction::Directory => {
                    fs::create_dir(target).unwrap();
                    fs::write(target.join("notes"), b"another writer").unwrap();
                }
                Obstruction::RegularFile => fs::write(target, b"another writer").unwrap(),
                Obstruction::EditedEarlier | Obstruction::MissingStage => {
                    if change == Obstruction::EditedEarlier {
                        fs::write(target.with_file_name(EARLIER), b"another writer").unwrap();
                    }
                    fs::rename(stage.join(LAST), stage.parent().unwrap().join("held")).unwrap();
                }
                Obstruction::Cleanup => {
                    fs::write(stage.join(PREVIOUS).join("notes"), b"another writer").unwrap()
                }
                Obstruction::LastWrite => unreachable!(),
            }
        }
    }
    struct RollbackScratch(PathBuf);
    impl Drop for RollbackScratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn exercise_rollback(change: Obstruction) {
        use std::fs;
        let root = RollbackScratch(crate::scratch::create_dir(
            std::env::temp_dir(),
            "raster-rollback",
        ));
        let mut spec = AdaptiveRenderBridgeSpec {
            width: 48,
            height: 32,
            tile_size: 16,
            spp: 1,
            triangle_budget: 50_000,
            max_pixel_error: 0.05,
            ..AdaptiveRenderBridgeSpec::demo("cut")
        };
        let mut db = AssetDb::new();
        let first = run_adaptive_render_bridge(&spec, &root.0, &mut db).unwrap();
        let notes = first.out_dir.join("unrelated");
        fs::write(&notes, b"user notes").unwrap();
        #[cfg(windows)]
        {
            use std::os::windows::fs::FileTimesExt;
            // Give the old file a distinct creation time so NTFS tunneling can
            // make it observably different from the fresh staged file.
            fs::OpenOptions::new()
                .write(true)
                .open(&first.artifacts[0].path)
                .unwrap()
                .set_times(fs::FileTimes::new().set_created(
                    std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000),
                ))
                .unwrap();
        }
        let old = db.clone();
        let modes: Vec<_> = first
            .artifacts
            .iter()
            .map(|a| fs::metadata(&a.path).unwrap().permissions())
            .collect();
        spec.triangle_budget = 400;
        spec.exposure = 1.25;
        CHANGE.set(Some(change));
        let result = run_adaptive_render_bridge(&spec, &root.0, &mut db);
        assert_eq!(CHANGE.take(), None, "did not reach the requested phase");
        let stages: Vec<_> = fs::read_dir(&root.0)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with("."))
            .collect();
        let mut retained = None;
        if change == Obstruction::Cleanup {
            let published = result.unwrap();
            assert_eq!(stages.len(), 1);
            let foreign = stages[0].join(PREVIOUS).join("notes");
            assert_eq!(fs::read(&foreign).unwrap(), b"another writer");
            for art in &published.artifacts {
                assert!(
                    fs::read(&art.path).unwrap()
                        == db.get(art.asset_id).unwrap().payload.as_slice()
                );
            }
            retained = Some((foreign, b"another writer".to_vec()));
        } else {
            let error = result.expect_err("publication should have failed");
            assert!(matches!(error, AdaptiveRenderBridgeError::Io { .. }));
            assert!(db.records().eq(old.records()));
            for record in old.records() {
                assert_eq!(db.dependencies(record.id), old.dependencies(record.id));
            }
            let blocked = match change {
                Obstruction::Directory | Obstruction::RegularFile => Some(LAST),
                Obstruction::EditedEarlier => Some(EARLIER),
                _ => None,
            };
            for (art, mode) in first.artifacts.iter().zip(modes) {
                let old_data = old.get(art.asset_id).unwrap().payload.as_slice();
                let file = art.path.file_name().unwrap();
                let original = if Some(file) == blocked.map(std::ffi::OsStr::new) {
                    let occupied = if art.path.is_dir() {
                        art.path.join("notes")
                    } else {
                        art.path.clone()
                    };
                    assert_eq!(fs::read(&occupied).unwrap(), b"another writer");
                    assert_eq!(stages.len(), 1, "lost original: {error}");
                    let backup = stages[0].join(PREVIOUS).join(file);
                    assert!(
                        error.to_string().contains(&backup.display().to_string()),
                        "{error}"
                    );
                    assert!(
                        error.to_string().contains(&art.path.display().to_string()),
                        "{error}"
                    );
                    fs::rename(&art.path, root.0.join("moved")).unwrap();
                    retained = Some((backup.clone(), old_data.to_vec()));
                    backup
                } else {
                    art.path.clone()
                };
                assert!(
                    fs::read(&original).unwrap() == old_data,
                    "{}",
                    art.path.display()
                );
                assert_eq!(fs::metadata(&original).unwrap().permissions(), mode);
            }
            if change == Obstruction::LastWrite {
                assert_eq!(stages.len(), 1, "removed another writer’s file");
                let path = stages[0].join(LAST);
                assert_eq!(fs::read(&path).unwrap(), b"another writer");
                assert!(
                    error.to_string().contains(&path.display().to_string()),
                    "{error}"
                );
                retained = Some((path, b"another writer".to_vec()));
            } else if change == Obstruction::MissingStage {
                assert!(stages.is_empty());
            }
        }
        assert_eq!(fs::read(&notes).unwrap(), b"user notes");
        let retry = run_adaptive_render_bridge(&spec, &root.0, &mut db).unwrap();
        assert_ne!(
            first.total_budgeted_triangles,
            retry.total_budgeted_triangles
        );
        assert_ne!(first.artifacts[0].sha256, retry.artifacts[0].sha256);
        for art in &retry.artifacts {
            let bytes = fs::read(&art.path).unwrap();
            assert_eq!(sha256_hex(&bytes), art.sha256);
            assert!(bytes == db.get_by_uri(&art.uri).unwrap().payload.as_slice());
        }
        if let Some((path, bytes)) = retained {
            assert!(fs::read(path).unwrap() == bytes);
        }
        assert_eq!(fs::read(&notes).unwrap(), b"user notes");
    }

    #[test]
    fn raster_rollback_last_write_keeps_unrelated_stage_file() {
        exercise_rollback(Obstruction::LastWrite);
    }
    #[test]
    fn raster_rollback_missing_final_install_restores_all_members() {
        exercise_rollback(Obstruction::MissingStage);
    }
    #[test]
    fn raster_rollback_blocked_restore_retains_old_report() {
        exercise_rollback(Obstruction::Directory);
    }
    #[test]
    fn raster_rollback_late_file_survives_install() {
        exercise_rollback(Obstruction::RegularFile);
    }
    #[test]
    fn raster_rollback_earlier_edit_and_backup_survive_rollback() {
        exercise_rollback(Obstruction::EditedEarlier);
    }
    #[test]
    fn raster_rollback_cleanup_retains_notes_after_success() {
        exercise_rollback(Obstruction::Cleanup);
    }
}
