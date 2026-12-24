//! DCC Procedural/Sculpt <-> Mesh LOD & Quality Pipeline Bridge (`IW7-C`).
//!
//! Turns a procedural base shape into a published, multi-level LOD chain:
//! - Strict fail-closed validation of the spec: shape dimensions, subdivision
//!   level, sculpt/smoothing parameters, weld epsilon, LOD target ratios,
//!   triangle budgets, preview size and path-safe names (no traversal, no
//!   absolute paths, no control characters, no symlinks, no NaN/Inf).
//! - Builds the base mesh from `procedural_geometry` (box -> Catmull-Clark
//!   subdivision surface) or `mesh_kernel::gen::icosphere`.
//! - Applies deterministic sculpt displacement along vertex normals, then
//!   `sculpt_model::taubin_smooth` smoothing and `sculpt_model::vertex_weld`
//!   welding, producing a verified watertight LOD0.
//! - Builds LOD1..LODk with a deterministic quadric-error edge-collapse
//!   decimator that keeps the surface closed and manifold (link condition and
//!   normal-flip guard), stopping exactly at each target triangle count.
//! - Computes per-LOD quality metrics with `sculpt_model::tri_quality` and the
//!   `mesh_kernel::halfedge` watertight predicate (counts, bounds, area,
//!   volume, radius ratio, minimum angle, boundary/non-manifold edges, Euler
//!   characteristic).
//! - Exports per-LOD OBJ files, a metrics CSV, a manifest JSON and a shaded +
//!   wireframe comparison PNG, publishes them into a staged copy of `AssetDb`
//!   with dependency edges, writes the files all-or-nothing and only then
//!   commits the database.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};
use std::fmt::{self, Write as _};
use std::path::{Component, Path, PathBuf};

use asset_db::{AssetDb, AssetId, AssetKind, sha256_hex};
use foundation::json::{JsonValue, to_json_pretty};
use mesh_kernel::halfedge::Mesh as HalfEdgeMesh;
use mesh_kernel::vec3::Vec3;
use procedural_geometry::config::ProceduralConfig;
use procedural_geometry::mesh::make_box;
use procedural_geometry::subdivision::{BoundaryRule, PolyMesh, catmull_clark};
use sculpt_model::taubin_smooth::{self, SmoothParams};
use sculpt_model::{tri_quality, vertex_weld};

/// Canonical manifest schema identifier emitted by this bridge.
pub const DCC_LOD_SCHEMA: &str = "forge.dcc_lod_bridge.v1";
/// URI prefix of every asset published by this bridge.
pub const URI_PREFIX: &str = "dcc://lod_bridge";
/// Maximum length of the bridge name in bytes.
pub const MAX_NAME_LEN: usize = 64;
/// Maximum subdivision level (Catmull-Clark levels or icosphere level).
pub const MAX_SUBDIVISION_LEVEL: u32 = 5;
/// Maximum number of reduced LOD levels after LOD0.
pub const MAX_LOD_LEVELS: usize = 6;
/// Maximum number of Taubin smoothing iterations.
pub const MAX_SMOOTH_ITERATIONS: u32 = 200;
/// Hard ceiling on any triangle budget.
pub const MAX_TRIANGLE_BUDGET: usize = 50_000;
/// Smallest allowed triangle floor for any LOD (a closed manifold needs >= 4).
pub const MIN_TRIANGLE_FLOOR: usize = 8;
/// Smallest allowed shape dimension (box edge or sphere radius).
pub const MIN_DIMENSION: f64 = 1e-3;
/// Largest allowed shape dimension (box edge or sphere radius).
pub const MAX_DIMENSION: f64 = 1_000.0;
/// Maximum sculpt amplitude as a fraction of the shape's smallest half-extent.
pub const MAX_SCULPT_AMPLITUDE: f64 = 0.25;
/// Maximum sculpt noise frequency (radians per normalized unit).
pub const MAX_SCULPT_FREQUENCY: f64 = 64.0;
/// Maximum vertex-weld epsilon as a fraction of the shape's smallest half-extent.
pub const MAX_WELD_EPSILON: f64 = 1e-3;
/// Minimum preview edge length in pixels.
pub const MIN_PREVIEW_DIM: u32 = 64;
/// Maximum preview edge length in pixels.
pub const MAX_PREVIEW_DIM: u32 = 2_048;
/// Minimum width of one LOD panel in the comparison preview.
pub const MIN_PANEL_WIDTH: u32 = 32;

/// Windows reserved device basenames rejected in names for cross-platform safety.
const WINDOWS_RESERVED_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Weight of the squared edge length in the collapse cost (favours uniform triangles).
const LENGTH_COST_WEIGHT: f64 = 0.05;
/// Minimum cosine between a triangle's normal before and after a collapse.
const MIN_FLIP_COS: f64 = 0.2;
/// Minimum radius ratio any triangle may have after a collapse.
const MIN_COLLAPSE_RADIUS_RATIO: f64 = 0.02;

// ------------------------------------------------------------------ errors

/// Errors returned by [`run_dcc_lod_bridge`].
#[derive(Debug, Clone, PartialEq)]
pub enum DccLodBridgeError {
    /// The bridge name is empty, too long, or not path safe.
    InvalidName(String),
    /// A spec field is out of range, non-finite or inconsistent.
    InvalidSpec(String),
    /// The output directory path is unsafe.
    InvalidOutputDir(String),
    /// LOD0 would exceed the triangle budget.
    TriangleBudget {
        /// Triangles LOD0 would have.
        requested: usize,
        /// Configured `max_triangles`.
        budget: usize,
    },
    /// Base mesh construction, sculpting, smoothing or welding failed.
    Geometry(String),
    /// The decimator could not reach a LOD target.
    LodTarget {
        /// LOD index.
        lod: usize,
        /// Target triangle count.
        target: usize,
        /// Triangle count reached.
        reached: usize,
    },
    /// Quality metrics could not be computed.
    Quality(String),
    /// Preview rendering or encoding failed.
    Render(String),
    /// A filesystem operation failed or was refused.
    Io {
        /// Path involved.
        path: String,
        /// Failure description.
        message: String,
    },
    /// Publishing into `AssetDb` failed.
    AssetDb(String),
}

impl fmt::Display for DccLodBridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidName(m) => write!(f, "invalid bridge name: {m}"),
            Self::InvalidSpec(m) => write!(f, "invalid DCC LOD spec: {m}"),
            Self::InvalidOutputDir(m) => write!(f, "invalid output directory: {m}"),
            Self::TriangleBudget { requested, budget } => write!(
                f,
                "LOD0 needs {requested} triangles, over the budget of {budget}"
            ),
            Self::Geometry(m) => write!(f, "geometry failure: {m}"),
            Self::LodTarget {
                lod,
                target,
                reached,
            } => write!(
                f,
                "LOD{lod} could not reach {target} triangles (stopped at {reached})"
            ),
            Self::Quality(m) => write!(f, "quality metrics failure: {m}"),
            Self::Render(m) => write!(f, "preview render failure: {m}"),
            Self::Io { path, message } => write!(f, "I/O failure at {path}: {message}"),
            Self::AssetDb(m) => write!(f, "AssetDb publish failure: {m}"),
        }
    }
}

impl std::error::Error for DccLodBridgeError {}

type BridgeResult<T> = Result<T, DccLodBridgeError>;

fn invalid(msg: impl Into<String>) -> DccLodBridgeError {
    DccLodBridgeError::InvalidSpec(msg.into())
}

// -------------------------------------------------------------------- spec

/// Procedural base shape.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DccBaseShape {
    /// `procedural_geometry::mesh::make_box` refined by Catmull-Clark subdivision.
    SubdividedBox {
        /// Extent along X.
        width: f64,
        /// Extent along Y.
        height: f64,
        /// Extent along Z.
        depth: f64,
    },
    /// `mesh_kernel::gen::icosphere` scaled to `radius`.
    Icosphere {
        /// Sphere radius.
        radius: f64,
    },
}

impl DccBaseShape {
    /// Stable identifier used in the manifest and metadata.
    pub fn kind_id(&self) -> &'static str {
        match self {
            Self::SubdividedBox { .. } => "subdivided_box",
            Self::Icosphere { .. } => "icosphere",
        }
    }

    /// Smallest half-extent of the shape; sculpt amplitude and weld epsilon scale with it.
    fn min_half_extent(&self) -> f64 {
        match *self {
            Self::SubdividedBox {
                width,
                height,
                depth,
            } => 0.5 * width.min(height).min(depth),
            Self::Icosphere { radius } => radius,
        }
    }

    /// Triangle count of the base mesh at `level`, before welding.
    fn triangle_count(&self, level: u32) -> Option<usize> {
        let base = match self {
            Self::SubdividedBox { .. } => 12_usize,
            Self::Icosphere { .. } => 20_usize,
        };
        4_usize.checked_pow(level)?.checked_mul(base)
    }
}

/// Deterministic sculpt displacement along vertex normals.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SculptSpec {
    /// Displacement amplitude as a fraction of the smallest half-extent, `0..=MAX_SCULPT_AMPLITUDE`.
    pub amplitude: f64,
    /// Noise frequency in `(0, MAX_SCULPT_FREQUENCY]`.
    pub frequency: f64,
    /// Seed of the noise phases.
    pub seed: u64,
}

/// Taubin smoothing parameters (see `sculpt_model::taubin_smooth`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SmoothingSpec {
    /// Number of lambda|mu pass pairs, `0..=MAX_SMOOTH_ITERATIONS`.
    pub iterations: u32,
    /// Shrink factor in `(0, 1)`.
    pub lambda: f64,
    /// Inflate factor in `[-1, 0)` with `|mu| > lambda`.
    pub mu: f64,
}

/// Full bridge input.
#[derive(Debug, Clone, PartialEq)]
pub struct DccLodBridgeSpec {
    /// Path-safe bridge name; artifacts go to `out_dir/<name>/`.
    pub name: String,
    /// Procedural base shape.
    pub base: DccBaseShape,
    /// Subdivision level, `0..=MAX_SUBDIVISION_LEVEL`.
    pub subdivision_level: u32,
    /// Sculpt displacement.
    pub sculpt: SculptSpec,
    /// Taubin smoothing.
    pub smoothing: SmoothingSpec,
    /// Weld epsilon as a fraction of the smallest half-extent, `0..=MAX_WELD_EPSILON`.
    pub weld_epsilon: f64,
    /// Target triangle ratios of LOD1..LODk relative to LOD0, strictly decreasing in `(0, 1)`.
    pub lod_ratios: Vec<f64>,
    /// Triangle budget of LOD0.
    pub max_triangles: usize,
    /// Triangle floor of every LOD.
    pub min_triangles: usize,
    /// Preview width in pixels (one panel per LOD).
    pub preview_width: u32,
    /// Preview height in pixels (shaded row over wireframe row).
    pub preview_height: u32,
}

impl DccLodBridgeSpec {
    /// A valid default spec: a 2x1x1.5 box subdivided 3 times, lightly sculpted
    /// and smoothed, with LODs at 50%, 25% and 12.5%.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            base: DccBaseShape::SubdividedBox {
                width: 2.0,
                height: 1.0,
                depth: 1.5,
            },
            subdivision_level: 3,
            sculpt: SculptSpec {
                amplitude: 0.08,
                frequency: 6.0,
                seed: 7,
            },
            smoothing: SmoothingSpec {
                iterations: 4,
                lambda: 0.5,
                mu: -0.53,
            },
            weld_epsilon: 1e-6,
            lod_ratios: vec![0.5, 0.25, 0.125],
            max_triangles: 20_000,
            min_triangles: 32,
            preview_width: 512,
            preview_height: 256,
        }
    }

    /// Triangle count LOD0 will have for this spec (before welding).
    pub fn lod0_triangle_estimate(&self) -> BridgeResult<usize> {
        self.base
            .triangle_count(self.subdivision_level)
            .ok_or_else(|| invalid("subdivision level overflows the triangle count"))
    }

    /// Target triangle count of each LOD (index 0 is LOD0) for a LOD0 of `lod0` triangles.
    pub fn lod_targets(&self, lod0: usize) -> BridgeResult<Vec<usize>> {
        let mut targets = vec![lod0];
        for (i, &ratio) in self.lod_ratios.iter().enumerate() {
            let lod = i + 1;
            let raw = (ratio * lod0 as f64).floor();
            if !raw.is_finite() || raw < 0.0 {
                return Err(invalid(format!("LOD{lod} target is not finite")));
            }
            let target = raw as usize;
            if target < self.min_triangles {
                return Err(invalid(format!(
                    "LOD{lod} target {target} (ratio {ratio} of {lod0}) is below min_triangles {}",
                    self.min_triangles
                )));
            }
            let prev = targets[targets.len() - 1];
            if target >= prev {
                return Err(invalid(format!(
                    "LOD{lod} target {target} does not reduce LOD{} target {prev}",
                    lod - 1
                )));
            }
            targets.push(target);
        }
        Ok(targets)
    }

    /// Fail-closed validation of every field. Nothing is built or written
    /// unless this succeeds.
    pub fn validate(&self) -> BridgeResult<()> {
        validate_bridge_name(&self.name)?;
        match self.base {
            DccBaseShape::SubdividedBox {
                width,
                height,
                depth,
            } => {
                for (what, v) in [("width", width), ("height", height), ("depth", depth)] {
                    dimension(what, v)?;
                }
            }
            DccBaseShape::Icosphere { radius } => dimension("radius", radius)?,
        }
        if self.subdivision_level > MAX_SUBDIVISION_LEVEL {
            return Err(invalid(format!(
                "subdivision_level {} exceeds {MAX_SUBDIVISION_LEVEL}",
                self.subdivision_level
            )));
        }
        let s = self.sculpt;
        if !s.amplitude.is_finite() || !(0.0..=MAX_SCULPT_AMPLITUDE).contains(&s.amplitude) {
            return Err(invalid(format!(
                "sculpt amplitude {} outside 0..={MAX_SCULPT_AMPLITUDE}",
                s.amplitude
            )));
        }
        if !s.frequency.is_finite() || s.frequency <= 0.0 || s.frequency > MAX_SCULPT_FREQUENCY {
            return Err(invalid(format!(
                "sculpt frequency {} outside (0, {MAX_SCULPT_FREQUENCY}]",
                s.frequency
            )));
        }
        let sm = self.smoothing;
        if sm.iterations > MAX_SMOOTH_ITERATIONS {
            return Err(invalid(format!(
                "smoothing iterations {} exceed {MAX_SMOOTH_ITERATIONS}",
                sm.iterations
            )));
        }
        if !sm.lambda.is_finite() || sm.lambda <= 0.0 || sm.lambda >= 1.0 {
            return Err(invalid(format!(
                "smoothing lambda {} outside (0, 1)",
                sm.lambda
            )));
        }
        if !sm.mu.is_finite() || sm.mu < -1.0 || sm.mu >= 0.0 || sm.mu.abs() <= sm.lambda {
            return Err(invalid(format!(
                "smoothing mu {} must be in [-1, 0) with |mu| > lambda",
                sm.mu
            )));
        }
        if !self.weld_epsilon.is_finite() || !(0.0..=MAX_WELD_EPSILON).contains(&self.weld_epsilon)
        {
            return Err(invalid(format!(
                "weld_epsilon {} outside 0..={MAX_WELD_EPSILON}",
                self.weld_epsilon
            )));
        }
        if self.lod_ratios.is_empty() || self.lod_ratios.len() > MAX_LOD_LEVELS {
            return Err(invalid(format!(
                "lod_ratios must have 1..={MAX_LOD_LEVELS} entries (got {})",
                self.lod_ratios.len()
            )));
        }
        let mut prev = 1.0_f64;
        for (i, &r) in self.lod_ratios.iter().enumerate() {
            if !r.is_finite() || r <= 0.0 || r >= 1.0 {
                return Err(invalid(format!("LOD{} ratio {r} outside (0, 1)", i + 1)));
            }
            if r >= prev {
                return Err(invalid(format!(
                    "LOD{} ratio {r} must be strictly below the previous ratio {prev}",
                    i + 1
                )));
            }
            prev = r;
        }
        if !(MIN_TRIANGLE_FLOOR..=MAX_TRIANGLE_BUDGET).contains(&self.max_triangles) {
            return Err(invalid(format!(
                "max_triangles {} outside {MIN_TRIANGLE_FLOOR}..={MAX_TRIANGLE_BUDGET}",
                self.max_triangles
            )));
        }
        if self.min_triangles < MIN_TRIANGLE_FLOOR || self.min_triangles > self.max_triangles {
            return Err(invalid(format!(
                "min_triangles {} outside {MIN_TRIANGLE_FLOOR}..=max_triangles ({})",
                self.min_triangles, self.max_triangles
            )));
        }
        for (what, v) in [
            ("preview_width", self.preview_width),
            ("preview_height", self.preview_height),
        ] {
            if !(MIN_PREVIEW_DIM..=MAX_PREVIEW_DIM).contains(&v) {
                return Err(invalid(format!(
                    "{what} {v} outside {MIN_PREVIEW_DIM}..={MAX_PREVIEW_DIM}"
                )));
            }
        }
        let panels = self.lod_ratios.len() as u32 + 1;
        if self.preview_width / panels < MIN_PANEL_WIDTH {
            return Err(invalid(format!(
                "preview_width {} leaves less than {MIN_PANEL_WIDTH} px for each of {panels} LOD panels",
                self.preview_width
            )));
        }
        let lod0 = self.lod0_triangle_estimate()?;
        if lod0 > self.max_triangles {
            return Err(DccLodBridgeError::TriangleBudget {
                requested: lod0,
                budget: self.max_triangles,
            });
        }
        self.lod_targets(lod0)?;
        Ok(())
    }
}

fn dimension(what: &str, v: f64) -> BridgeResult<()> {
    if !v.is_finite() || !(MIN_DIMENSION..=MAX_DIMENSION).contains(&v) {
        return Err(invalid(format!(
            "{what} {v} outside {MIN_DIMENSION}..={MAX_DIMENSION}"
        )));
    }
    Ok(())
}

/// Checks that `name` is a safe single path component and URI segment:
/// 1..=MAX_NAME_LEN bytes of ASCII `[A-Za-z0-9_-]`, not starting with `-`,
/// and not a reserved Windows device name.
pub fn validate_bridge_name(name: &str) -> BridgeResult<()> {
    if name.is_empty() || name.len() > MAX_NAME_LEN {
        return Err(DccLodBridgeError::InvalidName(format!(
            "length must be in 1..={MAX_NAME_LEN} bytes (got {})",
            name.len()
        )));
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(DccLodBridgeError::InvalidName(format!(
            "{name:?} must contain only ASCII [A-Za-z0-9_-] (no separators, dots or control chars)"
        )));
    }
    if name.starts_with('-') {
        return Err(DccLodBridgeError::InvalidName(format!(
            "{name:?} must not start with '-'"
        )));
    }
    if WINDOWS_RESERVED_NAMES.contains(&name.to_ascii_uppercase().as_str()) {
        return Err(DccLodBridgeError::InvalidName(format!(
            "{name:?} is a reserved device name"
        )));
    }
    Ok(())
}

/// URI prefix of every asset of the bridge run `name`.
pub fn bridge_uri_prefix(name: &str) -> String {
    format!("{URI_PREFIX}/{name}")
}

// ------------------------------------------------------------------ report

/// Quality metrics of one triangle mesh.
#[derive(Debug, Clone, PartialEq)]
pub struct MeshQualityMetrics {
    /// Vertex count.
    pub vertex_count: usize,
    /// Triangle count.
    pub triangle_count: usize,
    /// Unique undirected edge count.
    pub edge_count: usize,
    /// Axis-aligned bounding box minimum.
    pub bbox_min: [f64; 3],
    /// Axis-aligned bounding box maximum.
    pub bbox_max: [f64; 3],
    /// Total surface area.
    pub surface_area: f64,
    /// Signed enclosed volume (positive for outward winding).
    pub volume: f64,
    /// Minimum triangle radius ratio (`1` equilateral, `0` degenerate).
    pub min_radius_ratio: f64,
    /// Mean triangle radius ratio.
    pub mean_radius_ratio: f64,
    /// Smallest interior angle in degrees.
    pub min_angle_deg: f64,
    /// Triangles classified degenerate by `tri_quality::is_degenerate`.
    pub degenerate_triangles: usize,
    /// Edges used by exactly one triangle.
    pub boundary_edges: usize,
    /// Edges used by more than two triangles.
    pub non_manifold_edges: usize,
    /// Every directed edge appears once and no edge is non-manifold.
    pub manifold: bool,
    /// `mesh_kernel::halfedge::Mesh::is_watertight`.
    pub watertight: bool,
    /// Euler characteristic `V - E + F`.
    pub euler_characteristic: i64,
}

/// One LOD level.
#[derive(Debug, Clone, PartialEq)]
pub struct DccLodLevel {
    /// LOD index (0 is full resolution).
    pub lod: usize,
    /// Requested ratio relative to LOD0 (`1.0` for LOD0).
    pub target_ratio: f64,
    /// Requested maximum triangle count.
    pub target_triangles: usize,
    /// Achieved `triangle_count / lod0_triangle_count`.
    pub achieved_ratio: f64,
    /// Edge collapses performed since the previous LOD.
    pub collapses: usize,
    /// Enclosed volume relative to LOD0.
    pub volume_ratio: f64,
    /// Quality metrics.
    pub metrics: MeshQualityMetrics,
    /// Vertex positions.
    pub positions: Vec<[f64; 3]>,
    /// Outward-wound triangles.
    pub triangles: Vec<[u32; 3]>,
}

/// Statistics of the sculpt / smoothing / weld stage.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SculptStats {
    /// Vertices moved by the sculpt displacement.
    pub displaced_vertices: usize,
    /// Largest absolute sculpt displacement.
    pub max_displacement: f64,
    /// Taubin iterations applied.
    pub smoothing_iterations: u32,
    /// Largest vertex shift caused by smoothing.
    pub smoothing_max_shift: f64,
    /// Vertices merged by welding.
    pub welded_vertices: usize,
    /// Triangles dropped by welding.
    pub weld_removed_triangles: usize,
}

/// One published artifact.
#[derive(Debug, Clone, PartialEq)]
pub struct DccLodArtifact {
    /// Role (`base_mesh`, `lod0`..`lodk`, `metrics_csv`, `preview_png`, `manifest`).
    pub role: String,
    /// File name inside the job directory.
    pub file: String,
    /// AssetDb URI.
    pub uri: String,
    /// Absolute path written.
    pub path: PathBuf,
    /// AssetDb id.
    pub asset_id: AssetId,
    /// AssetDb kind.
    pub kind: AssetKind,
    /// SHA-256 of the bytes.
    pub sha256: String,
    /// Byte length.
    pub byte_len: usize,
}

/// Result of [`run_dcc_lod_bridge`].
#[derive(Debug, Clone, PartialEq)]
pub struct DccLodBridgeReport {
    /// [`DCC_LOD_SCHEMA`].
    pub schema: String,
    /// Bridge name.
    pub name: String,
    /// Job directory `out_dir/<name>`.
    pub out_dir: PathBuf,
    /// Metrics of the unsculpted procedural base mesh.
    pub base: MeshQualityMetrics,
    /// Sculpt / smoothing / weld statistics.
    pub sculpt: SculptStats,
    /// LOD0..LODk.
    pub lods: Vec<DccLodLevel>,
    /// Preview width.
    pub preview_width: u32,
    /// Preview height.
    pub preview_height: u32,
    /// Published artifacts in publish order.
    pub artifacts: Vec<DccLodArtifact>,
}

impl DccLodBridgeReport {
    /// Artifact with `role`, if published.
    pub fn artifact(&self, role: &str) -> Option<&DccLodArtifact> {
        self.artifacts.iter().find(|a| a.role == role)
    }
}

// ------------------------------------------------------------- base mesh

/// Indexed triangle mesh used through the pipeline.
#[derive(Debug, Clone, PartialEq)]
struct TriMesh {
    positions: Vec<[f64; 3]>,
    triangles: Vec<[u32; 3]>,
}

fn geometry(stage: &str) -> impl Fn(String) -> DccLodBridgeError + '_ {
    move |m| DccLodBridgeError::Geometry(format!("{stage}: {m}"))
}

fn procedural_config() -> ProceduralConfig {
    ProceduralConfig {
        max_config_bytes: 4_096,
        max_asset_bytes: 8 * 1024 * 1024,
        max_nodes: 1_024,
        max_edges: 4_096,
        max_vertices: 1_000_000,
        max_faces: 1_000_000,
        max_attributes: 1_000_000,
        max_script_fuel: 1_024,
        max_script_bytes: 4_096,
        max_param_count: 16,
        worker_timeout_ms: 1_000,
        coord_abs_max: 1e6,
        dim_min: MIN_DIMENSION,
        dim_max: MAX_DIMENSION,
        floors_min: 1,
        floors_max: 1,
        transform_atol: 1e-12,
        transform_rtol: 1e-12,
        artifact_subdir: "dcc_lod".into(),
        fixture_building: "dcc_lod".into(),
        fixture_invalid: "dcc_lod".into(),
    }
}

fn to_u32(i: usize) -> BridgeResult<u32> {
    u32::try_from(i).map_err(|_| DccLodBridgeError::Geometry("vertex index exceeds u32".into()))
}

fn build_base_mesh(spec: &DccLodBridgeSpec) -> BridgeResult<TriMesh> {
    match spec.base {
        DccBaseShape::SubdividedBox {
            width,
            height,
            depth,
        } => {
            let cfg = procedural_config();
            let boxed = make_box(width, height, depth, -0.5 * height, 0, "dcc_lod", &cfg)
                .map_err(|e| geometry("make_box")(e.to_string()))?;
            let faces = boxed
                .faces
                .iter()
                .map(|f| {
                    f.iter()
                        .map(|&i| to_u32(i))
                        .collect::<BridgeResult<Vec<u32>>>()
                })
                .collect::<BridgeResult<Vec<_>>>()?;
            let poly = PolyMesh::new(boxed.positions, faces);
            let sub = catmull_clark(&poly, spec.subdivision_level, BoundaryRule::Smooth)
                .map_err(|e| geometry("catmull_clark")(e.to_string()))?;
            let mut triangles = Vec::with_capacity(sub.faces.len() * 2);
            for f in &sub.faces {
                triangulate_face(&sub.positions, f, &mut triangles)?;
            }
            Ok(TriMesh {
                positions: sub.positions,
                triangles,
            })
        }
        DccBaseShape::Icosphere { radius } => {
            let ico = mesh_kernel::r#gen::icosphere(spec.subdivision_level)
                .map_err(|e| geometry("icosphere")(e.to_string()))?;
            let positions = ico
                .vertices
                .iter()
                .map(|p| [p[0] * radius, p[1] * radius, p[2] * radius])
                .collect();
            let triangles = ico
                .triangles
                .iter()
                .map(|t| Ok([to_u32(t[0])?, to_u32(t[1])?, to_u32(t[2])?]))
                .collect::<BridgeResult<Vec<_>>>()?;
            Ok(TriMesh {
                positions,
                triangles,
            })
        }
    }
}

/// Triangulates a polygon; quads split along their shorter diagonal.
fn triangulate_face(
    positions: &[[f64; 3]],
    face: &[u32],
    out: &mut Vec<[u32; 3]>,
) -> BridgeResult<()> {
    let pos = |i: u32| {
        positions
            .get(i as usize)
            .copied()
            .ok_or_else(|| DccLodBridgeError::Geometry(format!("face index {i} out of range")))
    };
    match face {
        [a, b, c] => out.push([*a, *b, *c]),
        [a, b, c, d] => {
            let ac = dist2(pos(*a)?, pos(*c)?);
            let bd = dist2(pos(*b)?, pos(*d)?);
            if bd < ac {
                out.push([*a, *b, *d]);
                out.push([*b, *c, *d]);
            } else {
                out.push([*a, *b, *c]);
                out.push([*a, *c, *d]);
            }
        }
        _ if face.len() > 4 => {
            for k in 1..face.len() - 1 {
                out.push([face[0], face[k], face[k + 1]]);
            }
        }
        _ => {
            return Err(DccLodBridgeError::Geometry(format!(
                "face with {} vertices",
                face.len()
            )));
        }
    }
    Ok(())
}

// ------------------------------------------------------- vector helpers

fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn add(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn scale(a: [f64; 3], s: f64) -> [f64; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn norm(a: [f64; 3]) -> f64 {
    dot(a, a).sqrt()
}

fn dist2(a: [f64; 3], b: [f64; 3]) -> f64 {
    let d = sub(a, b);
    dot(d, d)
}

fn tri_cross(p: &[[f64; 3]], t: [u32; 3]) -> [f64; 3] {
    let a = p[t[0] as usize];
    cross(sub(p[t[1] as usize], a), sub(p[t[2] as usize], a))
}

fn vertex_normals(mesh: &TriMesh) -> Vec<[f64; 3]> {
    let mut n = vec![[0.0; 3]; mesh.positions.len()];
    for &t in &mesh.triangles {
        let c = tri_cross(&mesh.positions, t);
        for &v in &t {
            n[v as usize] = add(n[v as usize], c);
        }
    }
    for v in &mut n {
        let l = norm(*v);
        *v = if l > 0.0 && l.is_finite() {
            scale(*v, 1.0 / l)
        } else {
            [0.0; 3]
        };
    }
    n
}

fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

// --------------------------------------------------- sculpt + quality pass

fn sculpt_and_clean(
    spec: &DccLodBridgeSpec,
    base: &TriMesh,
) -> BridgeResult<(TriMesh, SculptStats)> {
    let half = spec.base.min_half_extent();
    let mut mesh = base.clone();

    // 1. Deterministic displacement along vertex normals.
    let amp = spec.sculpt.amplitude * half;
    let mut displaced_vertices = 0;
    let mut max_displacement = 0.0_f64;
    if amp > 0.0 {
        let mut state = spec.sculpt.seed;
        let mut phase = [0.0; 3];
        for p in &mut phase {
            *p = (splitmix64(&mut state) >> 11) as f64 / (1_u64 << 53) as f64
                * std::f64::consts::TAU;
        }
        let normals = vertex_normals(&mesh);
        let extent = mesh
            .positions
            .iter()
            .flat_map(|p| p.iter())
            .fold(0.0_f64, |m, c| m.max(c.abs()))
            .max(f64::MIN_POSITIVE);
        let f = spec.sculpt.frequency;
        for (p, n) in mesh.positions.iter_mut().zip(&normals) {
            let u = scale(*p, 1.0 / extent);
            let d = amp
                * (f * u[0] + phase[0]).sin()
                * (f * u[1] + phase[1]).sin()
                * (f * u[2] + phase[2]).sin();
            if d != 0.0 && norm(*n) > 0.0 {
                *p = add(*p, scale(*n, d));
                displaced_vertices += 1;
                max_displacement = max_displacement.max(d.abs());
            }
        }
    }

    // 2. Taubin smoothing.
    let before = mesh.positions.clone();
    taubin_smooth::smooth(
        &mut mesh.positions,
        &mesh.triangles,
        &SmoothParams {
            lambda: spec.smoothing.lambda,
            mu: spec.smoothing.mu,
            iterations: spec.smoothing.iterations,
            pin_boundary: true,
        },
    )
    .map_err(|e| geometry("taubin_smooth")(e.to_string()))?;
    let smoothing_max_shift = before
        .iter()
        .zip(&mesh.positions)
        .fold(0.0_f64, |m, (a, b)| m.max(dist2(*a, *b).sqrt()));

    // 3. Weld coincident vertices and drop collapsed triangles.
    let eps = spec.weld_epsilon * half;
    let welded = vertex_weld::weld(&mesh.positions, &mesh.triangles, eps)
        .map_err(|e| geometry("vertex_weld")(e.to_string()))?;
    let welded = vertex_weld::compact_unused(welded);
    let welded_vertices = mesh.positions.len().saturating_sub(welded.positions.len());
    let weld_removed_triangles = welded.removed_triangles;
    let out = TriMesh {
        positions: welded.positions,
        triangles: welded.indices,
    };
    if out
        .positions
        .iter()
        .any(|p| p.iter().any(|c| !c.is_finite()))
    {
        return Err(DccLodBridgeError::Geometry(
            "sculpt produced a non-finite position".into(),
        ));
    }
    Ok((
        out,
        SculptStats {
            displaced_vertices,
            max_displacement,
            smoothing_iterations: spec.smoothing.iterations,
            smoothing_max_shift,
            welded_vertices,
            weld_removed_triangles,
        },
    ))
}

// ----------------------------------------------------------------- metrics

fn compute_metrics(mesh: &TriMesh) -> BridgeResult<MeshQualityMetrics> {
    let p = &mesh.positions;
    let tris = &mesh.triangles;
    if tris.is_empty() || p.is_empty() {
        return Err(DccLodBridgeError::Quality("empty mesh".into()));
    }
    let mut bbox_min = [f64::INFINITY; 3];
    let mut bbox_max = [f64::NEG_INFINITY; 3];
    for q in p {
        for k in 0..3 {
            if !q[k].is_finite() {
                return Err(DccLodBridgeError::Quality("non-finite position".into()));
            }
            bbox_min[k] = bbox_min[k].min(q[k]);
            bbox_max[k] = bbox_max[k].max(q[k]);
        }
    }
    let mut directed: BTreeMap<(u32, u32), u32> = BTreeMap::new();
    let mut undirected: BTreeMap<(u32, u32), u32> = BTreeMap::new();
    let mut surface_area = 0.0;
    let mut volume = 0.0;
    let mut min_angle_deg = f64::INFINITY;
    for &t in tris {
        if t.iter().any(|&i| i as usize >= p.len()) {
            return Err(DccLodBridgeError::Quality(
                "triangle index out of range".into(),
            ));
        }
        for k in 0..3 {
            let (a, b) = (t[k], t[(k + 1) % 3]);
            *directed.entry((a, b)).or_insert(0) += 1;
            *undirected.entry((a.min(b), a.max(b))).or_insert(0) += 1;
        }
        let (a, b, c) = (p[t[0] as usize], p[t[1] as usize], p[t[2] as usize]);
        surface_area += 0.5 * norm(cross(sub(b, a), sub(c, a)));
        volume += dot(a, cross(b, c)) / 6.0;
        let q = tri_quality::triangle_quality(a, b, c)
            .map_err(|e| DccLodBridgeError::Quality(e.to_string()))?;
        min_angle_deg = min_angle_deg.min(q.min_angle_deg);
    }
    let diag2 = dist2(bbox_min, bbox_max);
    let report = tri_quality::mesh_report(p, tris, 1e-12 * diag2.max(f64::MIN_POSITIVE))
        .map_err(|e| DccLodBridgeError::Quality(e.to_string()))?;
    let boundary_edges = undirected.values().filter(|&&c| c == 1).count();
    let non_manifold_edges = undirected.values().filter(|&&c| c > 2).count();
    let manifold = non_manifold_edges == 0 && directed.values().all(|&c| c == 1);
    let he = HalfEdgeMesh::from_triangles(
        p.iter().map(|q| Vec3::new(q[0], q[1], q[2])).collect(),
        &tris
            .iter()
            .map(|t| [t[0] as usize, t[1] as usize, t[2] as usize])
            .collect::<Vec<_>>(),
    )
    .map_err(|e| DccLodBridgeError::Quality(format!("halfedge build: {e}")))?;
    let watertight = he.is_watertight();
    let v = i64::try_from(p.len()).unwrap_or(i64::MAX);
    let e = i64::try_from(undirected.len()).unwrap_or(i64::MAX);
    let f = i64::try_from(tris.len()).unwrap_or(i64::MAX);
    Ok(MeshQualityMetrics {
        vertex_count: p.len(),
        triangle_count: tris.len(),
        edge_count: undirected.len(),
        bbox_min,
        bbox_max,
        surface_area,
        volume,
        min_radius_ratio: report.min_radius_ratio,
        mean_radius_ratio: report.mean_radius_ratio,
        min_angle_deg,
        degenerate_triangles: report.degenerate,
        boundary_edges,
        non_manifold_edges,
        manifold,
        watertight,
        euler_characteristic: v - e + f,
    })
}

fn require_closed(what: &str, m: &MeshQualityMetrics) -> BridgeResult<()> {
    if !m.watertight || !m.manifold || m.boundary_edges != 0 || m.degenerate_triangles != 0 {
        return Err(DccLodBridgeError::Geometry(format!(
            "{what} is not a clean closed manifold (watertight {}, manifold {}, boundary edges {}, degenerate {})",
            m.watertight, m.manifold, m.boundary_edges, m.degenerate_triangles
        )));
    }
    // NaN fails every ordered comparison, so test for it before the sign check.
    if !m.volume.is_finite() {
        return Err(DccLodBridgeError::Geometry(format!(
            "{what} has non-finite volume {} (coordinates too large)",
            m.volume
        )));
    }
    if m.volume <= 0.0 {
        return Err(DccLodBridgeError::Geometry(format!(
            "{what} has non-positive volume {} (inverted winding)",
            m.volume
        )));
    }
    Ok(())
}

// --------------------------------------------------------------- decimator

type Quadric = [f64; 10];

fn plane_quadric(n: [f64; 3], d: f64) -> Quadric {
    [
        n[0] * n[0],
        n[0] * n[1],
        n[0] * n[2],
        n[0] * d,
        n[1] * n[1],
        n[1] * n[2],
        n[1] * d,
        n[2] * n[2],
        n[2] * d,
        d * d,
    ]
}

fn quadric_eval(q: &Quadric, p: [f64; 3]) -> f64 {
    let [x, y, z] = p;
    q[0] * x * x
        + 2.0 * q[1] * x * y
        + 2.0 * q[2] * x * z
        + 2.0 * q[3] * x
        + q[4] * y * y
        + 2.0 * q[5] * y * z
        + 2.0 * q[6] * y
        + q[7] * z * z
        + 2.0 * q[8] * z
        + q[9]
}

/// Heap entry: (cost bits, a, b, stamp a, stamp b); `a < b`.
type HeapEntry = Reverse<(u64, u32, u32, u32, u32)>;

/// Deterministic quadric-error edge-collapse decimator for closed manifolds.
struct Decimator {
    pos: Vec<[f64; 3]>,
    tris: Vec<[u32; 3]>,
    tri_alive: Vec<bool>,
    vert_alive: Vec<bool>,
    vert_tris: Vec<Vec<u32>>,
    quadric: Vec<Quadric>,
    stamp: Vec<u32>,
    heap: BinaryHeap<HeapEntry>,
    alive_tris: usize,
    preserve_components: bool,
}

impl Decimator {
    fn new(mesh: &TriMesh) -> Self {
        Self::with_options(mesh, false)
    }

    fn new_preserving_components(mesh: &TriMesh) -> Self {
        Self::with_options(mesh, true)
    }

    fn with_options(mesh: &TriMesh, preserve_components: bool) -> Self {
        let n = mesh.positions.len();
        let mut vert_tris = vec![Vec::new(); n];
        let mut quadric = vec![[0.0; 10]; n];
        for (ti, &t) in mesh.triangles.iter().enumerate() {
            let c = tri_cross(&mesh.positions, t);
            let l = norm(c);
            let q = if l > 0.0 && l.is_finite() {
                let nrm = scale(c, 1.0 / l);
                plane_quadric(nrm, -dot(nrm, mesh.positions[t[0] as usize]))
            } else {
                [0.0; 10]
            };
            for &v in &t {
                vert_tris[v as usize].push(ti as u32);
                for k in 0..10 {
                    quadric[v as usize][k] += q[k];
                }
            }
        }
        let mut d = Self {
            pos: mesh.positions.clone(),
            tris: mesh.triangles.clone(),
            tri_alive: vec![true; mesh.triangles.len()],
            vert_alive: vec![true; n],
            vert_tris,
            quadric,
            stamp: vec![0; n],
            heap: BinaryHeap::new(),
            alive_tris: mesh.triangles.len(),
            preserve_components,
        };
        d.rebuild_heap();
        d
    }

    fn neighbors(&self, v: u32) -> BTreeSet<u32> {
        let mut out = BTreeSet::new();
        for &t in &self.vert_tris[v as usize] {
            for &w in &self.tris[t as usize] {
                if w != v {
                    out.insert(w);
                }
            }
        }
        out
    }

    /// Best placement and cost for collapsing edge `(a, b)`.
    fn evaluate(&self, a: u32, b: u32) -> Option<(f64, [f64; 3])> {
        let (pa, pb) = (self.pos[a as usize], self.pos[b as usize]);
        let mut q = self.quadric[a as usize];
        for (k, v) in q.iter_mut().enumerate() {
            *v += self.quadric[b as usize][k];
        }
        let len_term = LENGTH_COST_WEIGHT * dist2(pa, pb);
        let mid = scale(add(pa, pb), 0.5);
        let mut best: Option<(f64, [f64; 3])> = None;
        for cand in [mid, pa, pb] {
            let cost = quadric_eval(&q, cand).max(0.0) + len_term;
            if !cost.is_finite() {
                continue;
            }
            if best.is_none_or(|(c, _)| cost < c) {
                best = Some((cost, cand));
            }
        }
        best
    }

    fn push_edge(&mut self, a: u32, b: u32) {
        let (a, b) = (a.min(b), a.max(b));
        if let Some((cost, _)) = self.evaluate(a, b) {
            self.heap.push(Reverse((
                cost.to_bits(),
                a,
                b,
                self.stamp[a as usize],
                self.stamp[b as usize],
            )));
        }
    }

    fn rebuild_heap(&mut self) {
        self.heap.clear();
        let mut edges = BTreeSet::new();
        for (ti, t) in self.tris.iter().enumerate() {
            if !self.tri_alive[ti] {
                continue;
            }
            for k in 0..3 {
                let (a, b) = (t[k], t[(k + 1) % 3]);
                edges.insert((a.min(b), a.max(b)));
            }
        }
        for (a, b) in edges {
            self.push_edge(a, b);
        }
    }

    /// Checks that collapsing `b` into `a` at `p` keeps a closed manifold
    /// without flipped or sliver triangles.
    fn can_collapse(&self, a: u32, b: u32, p: [f64; 3]) -> bool {
        let shared: Vec<u32> = self.vert_tris[a as usize]
            .iter()
            .copied()
            .filter(|&t| self.tris[t as usize].contains(&b))
            .collect();
        if shared.len() != 2 || self.alive_tris < MIN_TRIANGLE_FLOOR + 2 {
            return false;
        }
        let mut opposite = BTreeSet::new();
        for &t in &shared {
            for &w in &self.tris[t as usize] {
                if w != a && w != b {
                    opposite.insert(w);
                }
            }
        }
        let na = self.neighbors(a);
        let nb = self.neighbors(b);
        let common: BTreeSet<u32> = na.intersection(&nb).copied().collect();
        if common != opposite || common.len() != 2 {
            return false;
        }
        if self.preserve_components {
            if na.len() + nb.len() < 7 {
                return false;
            }
            for &w in &opposite {
                if self.neighbors(w).len() < 4 {
                    return false;
                }
            }
        }
        for &v in &[a, b] {
            for &t in &self.vert_tris[v as usize] {
                if shared.contains(&t) {
                    continue;
                }
                let tri = self.tris[t as usize];
                let old = tri_cross(&self.pos, tri);
                let moved = tri.map(|w| {
                    if w == a || w == b {
                        p
                    } else {
                        self.pos[w as usize]
                    }
                });
                let new = cross(sub(moved[1], moved[0]), sub(moved[2], moved[0]));
                let (lo, ln) = (norm(old), norm(new));
                if !(ln > 0.0 && ln.is_finite()) || dot(old, new) < MIN_FLIP_COS * lo * ln {
                    return false;
                }
                match tri_quality::triangle_quality(moved[0], moved[1], moved[2]) {
                    Ok(q) if q.radius_ratio >= MIN_COLLAPSE_RADIUS_RATIO => {}
                    _ => return false,
                }
            }
        }
        true
    }

    fn collapse(&mut self, a: u32, b: u32, p: [f64; 3]) {
        let b_tris = std::mem::take(&mut self.vert_tris[b as usize]);
        for t in b_tris {
            let tri = self.tris[t as usize];
            if tri.contains(&a) {
                self.tri_alive[t as usize] = false;
                self.alive_tris -= 1;
                for &w in &tri {
                    if w != b {
                        self.vert_tris[w as usize].retain(|&x| x != t);
                    }
                }
            } else {
                self.tris[t as usize] = tri.map(|w| if w == b { a } else { w });
                self.vert_tris[a as usize].push(t);
            }
        }
        self.vert_tris[a as usize].sort_unstable();
        self.vert_alive[b as usize] = false;
        self.pos[a as usize] = p;
        let qb = self.quadric[b as usize];
        for (k, v) in self.quadric[a as usize].iter_mut().enumerate() {
            *v += qb[k];
        }
        self.stamp[a as usize] = self.stamp[a as usize].wrapping_add(1);
        self.stamp[b as usize] = self.stamp[b as usize].wrapping_add(1);
        for w in self.neighbors(a) {
            self.push_edge(a, w);
        }
    }

    /// Collapses edges until at most `target` triangles remain, never going
    /// below `floor`; returns the number of collapses.
    fn reduce_to(&mut self, target: usize, floor: usize) -> usize {
        let mut collapses = 0;
        let mut progressed_since_rebuild = true;
        while self.alive_tris > target && self.alive_tris >= floor + 2 {
            let Some(Reverse((_, a, b, sa, sb))) = self.heap.pop() else {
                if !progressed_since_rebuild {
                    break;
                }
                progressed_since_rebuild = false;
                self.rebuild_heap();
                continue;
            };
            let (ai, bi) = (a as usize, b as usize);
            if !self.vert_alive[ai]
                || !self.vert_alive[bi]
                || self.stamp[ai] != sa
                || self.stamp[bi] != sb
            {
                continue;
            }
            let Some((_, p)) = self.evaluate(a, b) else {
                continue;
            };
            if !self.can_collapse(a, b, p) {
                continue;
            }
            self.collapse(a, b, p);
            collapses += 1;
            progressed_since_rebuild = true;
        }
        collapses
    }

    /// Compacts live vertices and triangles, preserving index order.
    fn snapshot(&self) -> TriMesh {
        let mut remap = vec![u32::MAX; self.pos.len()];
        let mut positions = Vec::new();
        for (i, p) in self.pos.iter().enumerate() {
            if self.vert_alive[i] && !self.vert_tris[i].is_empty() {
                remap[i] = positions.len() as u32;
                positions.push(*p);
            }
        }
        let triangles = self
            .tris
            .iter()
            .enumerate()
            .filter(|(i, _)| self.tri_alive[*i])
            .map(|(_, t)| t.map(|v| remap[v as usize]))
            .collect();
        TriMesh {
            positions,
            triangles,
        }
    }
}

fn build_lod_chain(
    spec: &DccLodBridgeSpec,
    lod0: TriMesh,
    lod0_metrics: MeshQualityMetrics,
) -> BridgeResult<Vec<DccLodLevel>> {
    let n0 = lod0.triangles.len();
    let targets = spec.lod_targets(n0)?;
    let mut decimator = Decimator::new(&lod0);
    let volume0 = lod0_metrics.volume;
    let mut levels = vec![DccLodLevel {
        lod: 0,
        target_ratio: 1.0,
        target_triangles: n0,
        achieved_ratio: 1.0,
        collapses: 0,
        volume_ratio: 1.0,
        metrics: lod0_metrics,
        positions: lod0.positions,
        triangles: lod0.triangles,
    }];
    for (i, (&ratio, &target)) in spec.lod_ratios.iter().zip(&targets[1..]).enumerate() {
        let lod = i + 1;
        let collapses = decimator.reduce_to(target, spec.min_triangles);
        let mesh = decimator.snapshot();
        let reached = mesh.triangles.len();
        let prev = levels[levels.len() - 1].metrics.triangle_count;
        if reached > target || reached >= prev || reached < spec.min_triangles {
            return Err(DccLodBridgeError::LodTarget {
                lod,
                target,
                reached,
            });
        }
        let metrics = compute_metrics(&mesh)?;
        require_closed(&format!("LOD{lod}"), &metrics)?;
        levels.push(DccLodLevel {
            lod,
            target_ratio: ratio,
            target_triangles: target,
            achieved_ratio: reached as f64 / n0 as f64,
            collapses,
            volume_ratio: metrics.volume / volume0,
            metrics,
            positions: mesh.positions,
            triangles: mesh.triangles,
        });
    }
    Ok(levels)
}

// ------------------------------------------------------------------ export

fn fmt_f(v: f64, prec: usize) -> String {
    let s = format!("{v:.prec$}");
    if s.starts_with('-') && s[1..].bytes().all(|c| c == b'0' || c == b'.') {
        s[1..].to_owned()
    } else {
        s
    }
}

fn format_obj(name: &str, role: &str, positions: &[[f64; 3]], tris: &[[u32; 3]]) -> String {
    let mut s = String::with_capacity(positions.len() * 40 + tris.len() * 24 + 128);
    let _ = writeln!(s, "# {DCC_LOD_SCHEMA}");
    let _ = writeln!(s, "# bridge {name} role {role}");
    let _ = writeln!(s, "# vertices {} triangles {}", positions.len(), tris.len());
    let _ = writeln!(s, "o {name}_{role}");
    for p in positions {
        let _ = writeln!(
            s,
            "v {} {} {}",
            fmt_f(p[0], 9),
            fmt_f(p[1], 9),
            fmt_f(p[2], 9)
        );
    }
    for t in tris {
        let _ = writeln!(
            s,
            "f {} {} {}",
            u64::from(t[0]) + 1,
            u64::from(t[1]) + 1,
            u64::from(t[2]) + 1
        );
    }
    s
}

/// Column header of the LOD metrics CSV.
pub const METRICS_CSV_HEADER: &str = "lod,target_ratio,target_triangles,triangles,vertices,edges,achieved_ratio,collapses,min_radius_ratio,mean_radius_ratio,min_angle_deg,degenerate,boundary_edges,non_manifold_edges,manifold,watertight,euler,surface_area,volume,volume_ratio,bbox_min_x,bbox_min_y,bbox_min_z,bbox_max_x,bbox_max_y,bbox_max_z";

fn format_metrics_csv(levels: &[DccLodLevel]) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "{METRICS_CSV_HEADER}");
    for l in levels {
        let m = &l.metrics;
        let _ = writeln!(
            s,
            "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
            l.lod,
            fmt_f(l.target_ratio, 6),
            l.target_triangles,
            m.triangle_count,
            m.vertex_count,
            m.edge_count,
            fmt_f(l.achieved_ratio, 6),
            l.collapses,
            fmt_f(m.min_radius_ratio, 6),
            fmt_f(m.mean_radius_ratio, 6),
            fmt_f(m.min_angle_deg, 4),
            m.degenerate_triangles,
            m.boundary_edges,
            m.non_manifold_edges,
            m.manifold,
            m.watertight,
            m.euler_characteristic,
            fmt_f(m.surface_area, 6),
            fmt_f(m.volume, 6),
            fmt_f(l.volume_ratio, 6),
            fmt_f(m.bbox_min[0], 6),
            fmt_f(m.bbox_min[1], 6),
            fmt_f(m.bbox_min[2], 6),
            fmt_f(m.bbox_max[0], 6),
            fmt_f(m.bbox_max[1], 6),
            fmt_f(m.bbox_max[2], 6),
        );
    }
    s
}

fn jf(v: f64) -> JsonValue {
    if v.is_finite() {
        JsonValue::Float(if v == 0.0 { 0.0 } else { v })
    } else {
        JsonValue::Null
    }
}

fn ju(v: usize) -> JsonValue {
    JsonValue::Int(i64::try_from(v).unwrap_or(i64::MAX))
}

fn js(v: &str) -> JsonValue {
    JsonValue::String(v.to_owned())
}

fn jobj(entries: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(
        entries
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect(),
    )
}

fn jvec3(v: [f64; 3]) -> JsonValue {
    JsonValue::Array(v.iter().map(|&c| jf(c)).collect())
}

fn metrics_json(m: &MeshQualityMetrics) -> JsonValue {
    jobj(vec![
        ("vertices", ju(m.vertex_count)),
        ("triangles", ju(m.triangle_count)),
        ("edges", ju(m.edge_count)),
        ("bbox_min", jvec3(m.bbox_min)),
        ("bbox_max", jvec3(m.bbox_max)),
        ("surface_area", jf(m.surface_area)),
        ("volume", jf(m.volume)),
        ("min_radius_ratio", jf(m.min_radius_ratio)),
        ("mean_radius_ratio", jf(m.mean_radius_ratio)),
        ("min_angle_deg", jf(m.min_angle_deg)),
        ("degenerate_triangles", ju(m.degenerate_triangles)),
        ("boundary_edges", ju(m.boundary_edges)),
        ("non_manifold_edges", ju(m.non_manifold_edges)),
        ("manifold", JsonValue::Bool(m.manifold)),
        ("watertight", JsonValue::Bool(m.watertight)),
        (
            "euler_characteristic",
            JsonValue::Int(m.euler_characteristic),
        ),
    ])
}

/// Staged artifact bytes before publishing: (role, file, kind, bytes).
type Entry = (String, String, AssetKind, Vec<u8>);

struct ManifestInput<'a> {
    spec: &'a DccLodBridgeSpec,
    base: &'a MeshQualityMetrics,
    sculpt: &'a SculptStats,
    levels: &'a [DccLodLevel],
    entries: &'a [Entry],
}

fn manifest_json(input: &ManifestInput<'_>) -> BridgeResult<String> {
    let spec = input.spec;
    let prefix = bridge_uri_prefix(&spec.name);
    let base_shape = match spec.base {
        DccBaseShape::SubdividedBox {
            width,
            height,
            depth,
        } => jobj(vec![
            ("kind", js(spec.base.kind_id())),
            ("width", jf(width)),
            ("height", jf(height)),
            ("depth", jf(depth)),
        ]),
        DccBaseShape::Icosphere { radius } => jobj(vec![
            ("kind", js(spec.base.kind_id())),
            ("radius", jf(radius)),
        ]),
    };
    let sha_of = |role: &str| {
        input
            .entries
            .iter()
            .find(|e| e.0 == role)
            .map(|e| (e.1.clone(), sha256_hex(&e.3), e.3.len()))
    };
    let lods = input
        .levels
        .iter()
        .map(|l| {
            let role = format!("lod{}", l.lod);
            let (file, sha, bytes) = sha_of(&role).unwrap_or_default();
            jobj(vec![
                ("lod", ju(l.lod)),
                ("file", js(&file)),
                ("uri", js(&format!("{prefix}/{file}"))),
                ("sha256", js(&sha)),
                ("bytes", ju(bytes)),
                ("target_ratio", jf(l.target_ratio)),
                ("target_triangles", ju(l.target_triangles)),
                ("achieved_ratio", jf(l.achieved_ratio)),
                ("collapses", ju(l.collapses)),
                ("volume_ratio", jf(l.volume_ratio)),
                ("metrics", metrics_json(&l.metrics)),
            ])
        })
        .collect();
    let artifacts = input
        .entries
        .iter()
        .map(|(role, file, kind, bytes)| {
            (
                role.clone(),
                jobj(vec![
                    ("file", js(file)),
                    ("uri", js(&format!("{prefix}/{file}"))),
                    ("kind", js(&kind.to_string())),
                    ("sha256", js(&sha256_hex(bytes))),
                    ("bytes", ju(bytes.len())),
                ]),
            )
        })
        .collect();
    let s = input.sculpt;
    let root = jobj(vec![
        ("schema", js(DCC_LOD_SCHEMA)),
        ("name", js(&spec.name)),
        ("uri_prefix", js(&prefix)),
        ("base_shape", base_shape),
        ("subdivision_level", ju(spec.subdivision_level as usize)),
        (
            "sculpt",
            jobj(vec![
                ("amplitude", jf(spec.sculpt.amplitude)),
                ("frequency", jf(spec.sculpt.frequency)),
                ("seed", js(&spec.sculpt.seed.to_string())),
                ("displaced_vertices", ju(s.displaced_vertices)),
                ("max_displacement", jf(s.max_displacement)),
            ]),
        ),
        (
            "smoothing",
            jobj(vec![
                ("iterations", ju(spec.smoothing.iterations as usize)),
                ("lambda", jf(spec.smoothing.lambda)),
                ("mu", jf(spec.smoothing.mu)),
                ("max_shift", jf(s.smoothing_max_shift)),
            ]),
        ),
        (
            "weld",
            jobj(vec![
                ("epsilon", jf(spec.weld_epsilon)),
                ("merged_vertices", ju(s.welded_vertices)),
                ("removed_triangles", ju(s.weld_removed_triangles)),
            ]),
        ),
        (
            "budget",
            jobj(vec![
                ("max_triangles", ju(spec.max_triangles)),
                ("min_triangles", ju(spec.min_triangles)),
            ]),
        ),
        ("base_metrics", metrics_json(input.base)),
        ("lods", JsonValue::Array(lods)),
        (
            "preview",
            jobj(vec![
                ("width", ju(spec.preview_width as usize)),
                ("height", ju(spec.preview_height as usize)),
                ("panels", ju(input.levels.len())),
            ]),
        ),
        ("artifacts", JsonValue::Object(artifacts)),
    ]);
    let mut out = to_json_pretty(&root).map_err(|e| DccLodBridgeError::AssetDb(e.to_string()))?;
    out.push('\n');
    Ok(out)
}

// ----------------------------------------------------------------- preview

struct Canvas {
    w: usize,
    h: usize,
    rgba: Vec<u8>,
    depth: Vec<f64>,
}

impl Canvas {
    fn new(w: usize, h: usize) -> Self {
        let rgba = [22_u8, 24, 30, 255].repeat(w * h);
        Self {
            w,
            h,
            rgba,
            depth: vec![f64::NEG_INFINITY; w * h],
        }
    }

    fn put(&mut self, x: usize, y: usize, c: [u8; 3]) {
        if x < self.w && y < self.h {
            let i = (y * self.w + x) * 4;
            self.rgba[i..i + 3].copy_from_slice(&c);
        }
    }
}

#[derive(Clone, Copy)]
struct Rect {
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
}

fn view_rotate(p: [f64; 3]) -> [f64; 3] {
    let (sy, cy) = (-35.0_f64).to_radians().sin_cos();
    let (sp, cp) = 25.0_f64.to_radians().sin_cos();
    let x1 = cy * p[0] + sy * p[2];
    let z1 = -sy * p[0] + cy * p[2];
    let y2 = cp * p[1] - sp * z1;
    let z2 = sp * p[1] + cp * z1;
    [x1, y2, z2]
}

fn edge_fn(a: [f64; 2], b: [f64; 2], p: [f64; 2]) -> f64 {
    (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0])
}

fn raster_triangle(cv: &mut Canvas, r: Rect, s: [[f64; 3]; 3], color: [u8; 3]) {
    let a = [s[0][0], s[0][1]];
    let b = [s[1][0], s[1][1]];
    let c = [s[2][0], s[2][1]];
    let area = edge_fn(a, b, c);
    if area.abs() < 1e-12 || !area.is_finite() {
        return;
    }
    let minx = a[0].min(b[0]).min(c[0]).floor().max(r.x0 as f64);
    let maxx = a[0].max(b[0]).max(c[0]).ceil().min(r.x1 as f64 - 1.0);
    let miny = a[1].min(b[1]).min(c[1]).floor().max(r.y0 as f64);
    let maxy = a[1].max(b[1]).max(c[1]).ceil().min(r.y1 as f64 - 1.0);
    if !(minx <= maxx && miny <= maxy) {
        return;
    }
    let (x0, x1, y0, y1) = (minx as usize, maxx as usize, miny as usize, maxy as usize);
    for y in y0..=y1 {
        for x in x0..=x1 {
            let p = [x as f64 + 0.5, y as f64 + 0.5];
            let w0 = edge_fn(b, c, p) / area;
            let w1 = edge_fn(c, a, p) / area;
            let w2 = edge_fn(a, b, p) / area;
            if w0 < -1e-9 || w1 < -1e-9 || w2 < -1e-9 {
                continue;
            }
            let z = w0 * s[0][2] + w1 * s[1][2] + w2 * s[2][2];
            let i = y * cv.w + x;
            if z > cv.depth[i] {
                cv.depth[i] = z;
                cv.put(x, y, color);
            }
        }
    }
}

fn draw_line(cv: &mut Canvas, r: Rect, a: [f64; 2], b: [f64; 2], color: [u8; 3]) {
    if !(a[0].is_finite() && a[1].is_finite() && b[0].is_finite() && b[1].is_finite()) {
        return;
    }
    let (mut x, mut y) = (a[0].round() as i64, a[1].round() as i64);
    let (x1, y1) = (b[0].round() as i64, b[1].round() as i64);
    let dx = (x1 - x).abs();
    let dy = -(y1 - y).abs();
    let sx = if x < x1 { 1 } else { -1 };
    let sy = if y < y1 { 1 } else { -1 };
    let mut err = dx + dy;
    for _ in 0..=(dx.max(-dy) + 1) {
        if x >= r.x0 as i64 && x < r.x1 as i64 && y >= r.y0 as i64 && y < r.y1 as i64 {
            cv.put(x as usize, y as usize, color);
        }
        if x == x1 && y == y1 {
            break;
        }
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            x += sx;
        }
        if e2 <= dx {
            err += dx;
            y += sy;
        }
    }
}

/// Renders one column per LOD: Lambert-shaded on top, wireframe below, all
/// with the same view transform so the columns compare directly.
fn render_preview(levels: &[DccLodLevel], width: u32, height: u32) -> BridgeResult<Vec<u8>> {
    let (w, h) = (width as usize, height as usize);
    let panels = levels.len().max(1);
    let pw = w / panels;
    let hh = h / 2;
    if pw < MIN_PANEL_WIDTH as usize || hh < 8 {
        return Err(DccLodBridgeError::Render("preview too small".into()));
    }
    let Some(lod0) = levels.first() else {
        return Err(DccLodBridgeError::Render("no LOD levels".into()));
    };
    let mut lo = [f64::INFINITY; 2];
    let mut hi = [f64::NEG_INFINITY; 2];
    for p in &lod0.positions {
        let v = view_rotate(*p);
        for k in 0..2 {
            lo[k] = lo[k].min(v[k]);
            hi[k] = hi[k].max(v[k]);
        }
    }
    let span = [(hi[0] - lo[0]).max(1e-12), (hi[1] - lo[1]).max(1e-12)];
    let fit = (0.84 * pw as f64 / span[0]).min(0.84 * hh as f64 / span[1]);
    if !fit.is_finite() || fit <= 0.0 {
        return Err(DccLodBridgeError::Render("degenerate view extent".into()));
    }
    let center = [0.5 * (lo[0] + hi[0]), 0.5 * (lo[1] + hi[1])];
    let light = {
        let l = [-0.4, 0.6, 0.7];
        scale(l, 1.0 / norm(l))
    };
    let mut cv = Canvas::new(w, h);
    for (i, level) in levels.iter().enumerate() {
        let shaded = Rect {
            x0: i * pw,
            y0: 0,
            x1: (i + 1) * pw,
            y1: hh,
        };
        let wire = Rect {
            x0: i * pw,
            y0: hh,
            x1: (i + 1) * pw,
            y1: h,
        };
        let project = |p: [f64; 3], r: Rect| {
            let v = view_rotate(p);
            let cx = 0.5 * (r.x0 + r.x1) as f64;
            let cy = 0.5 * (r.y0 + r.y1) as f64;
            [
                cx + (v[0] - center[0]) * fit,
                cy - (v[1] - center[1]) * fit,
                v[2],
            ]
        };
        for &t in &level.triangles {
            let pts = t.map(|v| level.positions[v as usize]);
            let n = view_rotate(cross(sub(pts[1], pts[0]), sub(pts[2], pts[0])));
            let ln = norm(n);
            if !(ln > 0.0 && ln.is_finite()) || n[2] <= 0.0 {
                continue;
            }
            let shade = 0.18 + 0.82 * (dot(n, light) / ln).max(0.0);
            let color = [
                (shade * 190.0).round().clamp(0.0, 255.0) as u8,
                (shade * 200.0).round().clamp(0.0, 255.0) as u8,
                (shade * 222.0).round().clamp(0.0, 255.0) as u8,
            ];
            raster_triangle(&mut cv, shaded, pts.map(|p| project(p, shaded)), color);
            let sp = pts.map(|p| project(p, wire));
            for k in 0..3 {
                let (a, b) = (sp[k], sp[(k + 1) % 3]);
                draw_line(&mut cv, wire, [a[0], a[1]], [b[0], b[1]], [110, 220, 160]);
            }
        }
        // Panel separators.
        if i > 0 {
            for y in 0..h {
                cv.put(i * pw, y, [70, 74, 84]);
            }
        }
    }
    for x in 0..w {
        cv.put(x, hh, [70, 74, 84]);
    }
    Ok(cv.rgba)
}

// --------------------------------------------------------- safe file output

fn io_msg(path: &Path, message: impl fmt::Display) -> DccLodBridgeError {
    DccLodBridgeError::Io {
        path: path.display().to_string(),
        message: message.to_string(),
    }
}

/// Rejects empty, non-UTF-8, control-character and `..` output paths.
fn validate_out_dir(out_dir: &Path) -> BridgeResult<PathBuf> {
    let bad = |m: &str| DccLodBridgeError::InvalidOutputDir(m.to_owned());
    if out_dir.as_os_str().is_empty() {
        return Err(bad("out_dir must not be empty"));
    }
    let Some(s) = out_dir.to_str() else {
        return Err(bad("out_dir must be valid UTF-8"));
    };
    if s.chars().any(char::is_control) {
        return Err(bad("out_dir contains control characters"));
    }
    if out_dir
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(bad("out_dir must not contain '..' traversal"));
    }
    // Rebuild from components to drop trailing `/` and `/.`, which would make
    // lstat resolve a final symlink.
    let normalized: PathBuf = out_dir.components().collect();
    if normalized.as_os_str().is_empty() {
        return Err(bad("out_dir normalizes to an empty path"));
    }
    Ok(normalized)
}

/// `symlink_metadata` of `path` without following links, `None` if absent.
fn lstat(path: &Path) -> BridgeResult<Option<std::fs::Metadata>> {
    match std::fs::symlink_metadata(path) {
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_msg(path, e)),
    }
}

/// Fails unless `path` is a real directory (not a symlink to one).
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

/// Creates `dir` and missing parents one level at a time, each a real directory.
fn create_real_dir_all(dir: &Path) -> BridgeResult<()> {
    let mut missing: Vec<&Path> = Vec::new();
    let mut cur = dir;
    loop {
        match lstat(cur)? {
            Some(meta) => {
                if missing.is_empty() {
                    require_real_dir(cur, &meta)?;
                }
                break;
            }
            None => {
                missing.push(cur);
                match cur.parent() {
                    Some(p) if !p.as_os_str().is_empty() => cur = p,
                    _ => break,
                }
            }
        }
    }
    for d in missing.into_iter().rev() {
        match std::fs::create_dir(d) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(io_msg(d, e)),
        }
        match lstat(d)? {
            Some(meta) => require_real_dir(d, &meta)?,
            None => return Err(io_msg(d, "vanished after creation")),
        }
    }
    Ok(())
}

/// Creates a fresh, uniquely named staging directory inside `out_dir`.
fn create_staging_dir(out_dir: &Path, name: &str) -> BridgeResult<PathBuf> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    for _ in 0..64 {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = out_dir.join(format!(".{name}.lod-staging-{pid}-{n}"));
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(io_msg(&dir, e)),
        }
    }
    Err(io_msg(
        out_dir,
        "could not create a unique staging directory",
    ))
}

fn require_real_ancestors(path: &Path) -> BridgeResult<()> {
    for dir in path.ancestors().take_while(|p| !p.as_os_str().is_empty()) {
        let meta =
            lstat(dir)?.ok_or_else(|| io_msg(dir, "directory vanished during publication"))?;
        require_real_dir(dir, &meta)?;
    }
    Ok(())
}

/// The stage can also contain an un-restored original, or a file deposited
/// independently during publication. Clean up only entries we still own.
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
}

#[derive(Default)]
struct StageCleanup {
    files: BTreeMap<PathBuf, TrackedFile>,
    previous: bool,
    retain: bool,
}

impl StageCleanup {
    fn check_file(&self, path: &Path) -> BridgeResult<()> {
        let changed = || io_msg(path, "staging file missing or changed");
        let ours = self.files.get(path).ok_or_else(changed)?;
        let _ = lstat(path)?.ok_or_else(changed)?;
        let current = TrackedFile::from_path(path).map_err(|_| changed())?;
        if ours.id != current.id
            || !current.meta.is_file()
            || ours.meta.len() != current.meta.len()
            || ours.meta.modified().ok() != current.meta.modified().ok()
        {
            return Err(changed());
        }
        Ok(())
    }

    fn finish(&self, staging: &Path) -> BridgeResult<()> {
        if self.retain {
            return Ok(());
        }
        require_real_ancestors(staging)?;
        let backup = staging.join(".previous");
        if self.previous {
            require_real_ancestors(&backup)?;
        }
        for file in self.files.keys() {
            if lstat(file)?.is_some() {
                self.check_file(file)?;
                std::fs::remove_file(file).map_err(|e| io_msg(file, e))?;
            }
        }
        if self.previous {
            std::fs::remove_dir(&backup).map_err(|e| io_msg(&backup, e))?;
        }
        std::fs::remove_dir(staging).map_err(|e| io_msg(staging, e))
    }
}

fn write_new_file(path: &Path, bytes: &[u8], cleanup: &mut StageCleanup) -> BridgeResult<()> {
    use std::io::Write as _;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| io_msg(path, e))?;
    let written = f.write_all(bytes).and_then(|()| f.sync_all());
    drop(f);
    if lstat(path)?.is_some()
        && let Ok(entry) = TrackedFile::from_path(path)
    {
        cleanup.files.insert(path.to_owned(), entry);
    }
    written.map_err(|e| io_msg(path, e))
}

/// Writes `files` into `job_dir` all-or-nothing.
///
/// Symlinks are refused on `out_dir`, the job directory, every created
/// directory and every artifact target. Files are written into a private
/// staging directory first; a fresh job directory is renamed into place in
/// one step, while in an existing one each target is swapped in by rename
/// with the previous file kept as a backup. Report the backup location
/// if an install fails and the original cannot be restored.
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
    let mut cleanup = StageCleanup::default();
    let mut result = stage_and_commit(&staging, job_dir, job_exists, files, &mut cleanup);
    // A successful fresh rename has already consumed the stage. Do not touch
    // that name again, even if another writer immediately reuses it.
    if (job_exists || result.is_err())
        && let Err(error) = cleanup.finish(&staging)
    {
        if let Err(DccLodBridgeError::Io { message, .. }) = &mut result {
            message.push_str(&format!(" (cleanup failed: {error})"));
        } else {
            // The files are committed. A warning must not prevent DB adoption,
            // even if the diagnostic stream itself is unavailable.
            use std::io::Write as _;
            let _ = writeln!(
                std::io::stderr().lock(),
                "DCC LOD published, cleanup failed: {error}"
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
    #[cfg(test)]
    if let Some((last, _)) = files.last() {
        rollback_tests::before_writes(staging, job_dir, last);
    }
    for (file, bytes) in files {
        write_new_file(&staging.join(file), bytes, cleanup)?;
    }
    if !job_exists {
        if lstat(job_dir)?.is_some() {
            return Err(io_msg(job_dir, "target appeared during publication"));
        }
        return std::fs::rename(staging, job_dir).map_err(|e| io_msg(job_dir, e));
    }
    let backup = staging.join(".previous");
    std::fs::create_dir(&backup).map_err(|e| io_msg(&backup, e))?;
    cleanup.previous = true;
    let mut done = Vec::with_capacity(files.len());
    let mut failure = None;
    for &(file, bytes) in files {
        let target = job_dir.join(file);
        let previous = backup.join(file);
        let staged = staging.join(file);
        let mut install = || {
            require_real_ancestors(job_dir)?;
            require_real_ancestors(&backup)?;
            let old = lstat(&target)?;
            let had_previous = old.is_some();
            if let Some(meta) = old {
                if meta.file_type().is_symlink() {
                    return Err(io_msg(&target, "refusing to overwrite a symbolic link"));
                }
                if !meta.is_file() {
                    return Err(io_msg(&target, "exists and is not a regular file"));
                }
                if lstat(&previous)?.is_some() {
                    return Err(io_msg(&previous, "backup path occupied"));
                }
                let tracked = TrackedFile {
                    id: foundation::file_id::FileId::from_path(&target)
                        .map_err(|e| io_msg(&target, e))?,
                    meta,
                };
                std::fs::rename(&target, &previous).map_err(|e| io_msg(&target, e))?;
                cleanup.files.insert(previous.clone(), tracked);
            }
            done.push((file, had_previous, None));
            #[cfg(test)]
            if done.len() == files.len() {
                rollback_tests::before_last_install(staging, &target);
            }
            require_real_ancestors(job_dir)?;
            if lstat(&target)?.is_some() {
                return Err(io_msg(&target, "target appeared during publication"));
            }
            require_real_ancestors(staging)?;
            cleanup.check_file(&staged)?;
            std::fs::rename(&staged, &target).map_err(|e| io_msg(&target, e))?;
            cleanup.files.remove(&staged);
            done.last_mut().unwrap().2 = Some(bytes);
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
            require_real_ancestors(job_dir)?;
            let current = lstat(&target)?;
            if let Some(meta) = &current {
                let changed = || io_msg(&target, "target occupied or edited");
                let expected = installed.ok_or_else(changed)?;
                if !meta.is_file() || meta.len() != expected.len() as u64 {
                    return Err(changed());
                }
                use std::io::Read as _;
                let mut input = std::fs::File::open(&target).map_err(|e| io_msg(&target, e))?;
                let mut buf = [0; 8192];
                for part in expected.chunks(buf.len()) {
                    input
                        .read_exact(&mut buf[..part.len()])
                        .map_err(|e| io_msg(&target, e))?;
                    if &buf[..part.len()] != part {
                        return Err(changed());
                    }
                }
            }
            if had_previous {
                require_real_ancestors(&backup)?;
                cleanup.check_file(&previous)?;
                // A failed rename leaves the prior file recoverable. Never
                // delete an incumbent first to make a restore succeed.
                std::fs::rename(&previous, &target).map_err(|e| io_msg(&target, e))?;
                cleanup.files.remove(&previous);
            } else if current.is_some() {
                std::fs::remove_file(&target).map_err(|e| io_msg(&target, e))?;
            }
            Ok(())
        };
        if let Err(problem) = restore() {
            let detail = if had_previous {
                cleanup.retain = true;
                format!(
                    "restore failed: {problem}. Recovery backup: {}",
                    previous.display()
                )
            } else {
                format!("rollback failed: {problem}")
            };
            if let DccLodBridgeError::Io { message, .. } = &mut err {
                message.push_str(&format!(" ({detail})"));
            }
        }
    }
    Err(err)
}

// ------------------------------------------------------------- entry point

/// Runs the procedural -> sculpt -> LOD -> quality pipeline, writes the
/// artifacts to `out_dir/<name>/` and publishes them into `db`.
///
/// Fails closed: the spec and `out_dir` are validated and every artifact is
/// computed and self-checked before anything is written. Publishing is
/// staged on a copy of `db`, files are written all-or-nothing without
/// following symlinks, and `db` is only replaced once every file is in
/// place, so any error leaves both `db` and the job directory unchanged.
pub fn run_dcc_lod_bridge(
    spec: &DccLodBridgeSpec,
    out_dir: &Path,
    db: &mut AssetDb,
) -> Result<DccLodBridgeReport, DccLodBridgeError> {
    spec.validate()?;
    let out_dir = validate_out_dir(out_dir)?;
    let job_dir = out_dir.join(&spec.name);

    // Geometry.
    let base = build_base_mesh(spec)?;
    let base_metrics = compute_metrics(&base)?;
    require_closed("procedural base mesh", &base_metrics)?;
    let (lod0, sculpt) = sculpt_and_clean(spec, &base)?;
    let lod0_metrics = compute_metrics(&lod0)?;
    require_closed("sculpted LOD0", &lod0_metrics)?;
    if lod0_metrics.triangle_count > spec.max_triangles {
        return Err(DccLodBridgeError::TriangleBudget {
            requested: lod0_metrics.triangle_count,
            budget: spec.max_triangles,
        });
    }
    let levels = build_lod_chain(spec, lod0, lod0_metrics)?;

    // Artifacts.
    let mut entries: Vec<Entry> = vec![(
        "base_mesh".into(),
        "base.obj".into(),
        AssetKind::Mesh,
        format_obj(&spec.name, "base", &base.positions, &base.triangles).into_bytes(),
    )];
    for l in &levels {
        let role = format!("lod{}", l.lod);
        entries.push((
            role.clone(),
            format!("{role}.obj"),
            AssetKind::Mesh,
            format_obj(&spec.name, &role, &l.positions, &l.triangles).into_bytes(),
        ));
    }
    entries.push((
        "metrics_csv".into(),
        "lod_metrics.csv".into(),
        AssetKind::Generic,
        format_metrics_csv(&levels).into_bytes(),
    ));
    let rgba = render_preview(&levels, spec.preview_width, spec.preview_height)?;
    let png = mediaio::export_rgba_png_bytes(spec.preview_width, spec.preview_height, &rgba)
        .map_err(DccLodBridgeError::Render)?;
    entries.push((
        "preview_png".into(),
        "lod_preview.png".into(),
        AssetKind::Texture,
        png,
    ));
    let manifest = manifest_json(&ManifestInput {
        spec,
        base: &base_metrics,
        sculpt: &sculpt,
        levels: &levels,
        entries: &entries,
    })?;
    entries.push((
        "manifest".into(),
        "lod_manifest.json".into(),
        AssetKind::Generic,
        manifest.into_bytes(),
    ));

    // Publish into a staged copy of `db`.
    let prefix = bridge_uri_prefix(&spec.name);
    let mut staged = db.clone();
    let mut artifacts = Vec::with_capacity(entries.len());
    for (role, file, kind, bytes) in &entries {
        let sha256 = sha256_hex(bytes);
        let uri = format!("{prefix}/{file}");
        let metadata = BTreeMap::from([
            ("bridge".to_owned(), "dcc_lod_bridge".to_owned()),
            ("schema".to_owned(), DCC_LOD_SCHEMA.to_owned()),
            ("name".to_owned(), spec.name.clone()),
            ("role".to_owned(), role.clone()),
            (
                "format".to_owned(),
                file.rsplit('.').next().unwrap_or("").to_owned(),
            ),
            ("sha256".to_owned(), sha256.clone()),
            ("source".to_owned(), spec.base.kind_id().to_owned()),
        ]);
        let asset_id = staged.upsert(uri.clone(), *kind, bytes.clone(), metadata);
        artifacts.push(DccLodArtifact {
            role: role.clone(),
            file: file.clone(),
            uri,
            path: job_dir.join(file),
            asset_id,
            kind: *kind,
            sha256,
            byte_len: bytes.len(),
        });
    }
    let id = |role: &str| {
        artifacts
            .iter()
            .find(|a| a.role == role)
            .map(|a| a.asset_id)
            .ok_or_else(|| DccLodBridgeError::AssetDb(format!("{role} not published")))
    };
    let mut edges = vec![(id("lod0")?, id("base_mesh")?)];
    for l in levels.iter().skip(1) {
        edges.push((
            id(&format!("lod{}", l.lod))?,
            id(&format!("lod{}", l.lod - 1))?,
        ));
    }
    for l in &levels {
        let lod_id = id(&format!("lod{}", l.lod))?;
        edges.push((id("metrics_csv")?, lod_id));
        edges.push((id("preview_png")?, lod_id));
    }
    let manifest_id = id("manifest")?;
    edges.extend(
        artifacts
            .iter()
            .filter(|a| a.role != "manifest")
            .map(|a| (manifest_id, a.asset_id)),
    );
    for (dependent, depends_on) in edges {
        staged
            .add_dependency(dependent, depends_on)
            .map_err(|e| DccLodBridgeError::AssetDb(e.to_string()))?;
    }
    for a in &artifacts {
        let ok = staged
            .get_by_uri(&a.uri)
            .is_some_and(|rec| rec.id == a.asset_id && sha256_hex(&rec.payload) == a.sha256);
        if !ok {
            return Err(DccLodBridgeError::AssetDb(format!(
                "{} does not match its digest after publish",
                a.uri
            )));
        }
    }

    // Write every file atomically, then commit the database.
    let files: Vec<(&str, &[u8])> = entries
        .iter()
        .map(|(_, file, _, bytes)| (file.as_str(), bytes.as_slice()))
        .collect();
    write_artifacts_atomically(&out_dir, &job_dir, &spec.name, &files)?;
    *db = staged;

    Ok(DccLodBridgeReport {
        schema: DCC_LOD_SCHEMA.to_owned(),
        name: spec.name.clone(),
        out_dir: job_dir,
        base: base_metrics,
        sculpt,
        lods: levels,
        preview_width: spec.preview_width,
        preview_height: spec.preview_height,
        artifacts,
    })
}

// -------------------------------------------------- real-mesh LOD pipeline

/// Spec for building a published LOD chain from an explicit real triangle mesh.
#[derive(Debug, Clone, PartialEq)]
pub struct DccMeshLodSpec {
    /// Path-safe bridge name; artifacts go to `out_dir/<name>/`.
    pub name: String,
    /// Target triangle ratios of LOD1..LODk relative to LOD0, strictly decreasing in `(0, 1)`.
    pub lod_ratios: Vec<f64>,
    /// Triangle budget of LOD0.
    pub max_triangles: usize,
    /// Triangle floor of every LOD.
    pub min_triangles: usize,
    /// Preview width in pixels (one panel per LOD).
    pub preview_width: u32,
    /// Preview height in pixels (shaded row over wireframe row).
    pub preview_height: u32,
}

impl DccMeshLodSpec {
    /// Default spec for an explicit real mesh with LODs at 50%, 25%, and 12.5%.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            lod_ratios: vec![0.5, 0.25, 0.125],
            max_triangles: 20_000,
            min_triangles: MIN_TRIANGLE_FLOOR,
            preview_width: 512,
            preview_height: 256,
        }
    }

    /// Copies the mesh-agnostic LOD, budget, and preview settings from a [`DccLodBridgeSpec`].
    pub fn from_bridge_spec(spec: &DccLodBridgeSpec) -> Self {
        Self {
            name: spec.name.clone(),
            lod_ratios: spec.lod_ratios.clone(),
            max_triangles: spec.max_triangles,
            min_triangles: spec.min_triangles,
            preview_width: spec.preview_width,
            preview_height: spec.preview_height,
        }
    }

    /// Fail-closed validation of all spec fields.
    pub fn validate(&self) -> BridgeResult<()> {
        validate_bridge_name(&self.name)?;
        if self.lod_ratios.is_empty() || self.lod_ratios.len() > MAX_LOD_LEVELS {
            return Err(invalid(format!(
                "lod_ratios must have 1..={MAX_LOD_LEVELS} entries (got {})",
                self.lod_ratios.len()
            )));
        }
        let mut prev = 1.0_f64;
        for (i, &r) in self.lod_ratios.iter().enumerate() {
            if !r.is_finite() || r <= 0.0 || r >= 1.0 {
                return Err(invalid(format!("LOD{} ratio {r} outside (0, 1)", i + 1)));
            }
            if r >= prev {
                return Err(invalid(format!(
                    "LOD{} ratio {r} must be strictly below the previous ratio {prev}",
                    i + 1
                )));
            }
            prev = r;
        }
        if !(MIN_TRIANGLE_FLOOR..=MAX_TRIANGLE_BUDGET).contains(&self.max_triangles) {
            return Err(invalid(format!(
                "max_triangles {} outside {MIN_TRIANGLE_FLOOR}..={MAX_TRIANGLE_BUDGET}",
                self.max_triangles
            )));
        }
        if self.min_triangles < MIN_TRIANGLE_FLOOR || self.min_triangles > self.max_triangles {
            return Err(invalid(format!(
                "min_triangles {} outside {MIN_TRIANGLE_FLOOR}..=max_triangles ({})",
                self.min_triangles, self.max_triangles
            )));
        }
        for (what, v) in [
            ("preview_width", self.preview_width),
            ("preview_height", self.preview_height),
        ] {
            if !(MIN_PREVIEW_DIM..=MAX_PREVIEW_DIM).contains(&v) {
                return Err(invalid(format!(
                    "{what} {v} outside {MIN_PREVIEW_DIM}..={MAX_PREVIEW_DIM}"
                )));
            }
        }
        let panels = self.lod_ratios.len() as u32 + 1;
        if self.preview_width / panels < MIN_PANEL_WIDTH {
            return Err(invalid(format!(
                "preview_width {} leaves less than {MIN_PANEL_WIDTH} px for each of {panels} LOD panels",
                self.preview_width
            )));
        }
        Ok(())
    }

    /// Monotonic non-increasing target triangle counts for an explicit LOD0 of `lod0` triangles.
    pub fn lod_targets(&self, lod0: usize) -> BridgeResult<Vec<usize>> {
        if lod0 > self.max_triangles {
            return Err(DccLodBridgeError::TriangleBudget {
                requested: lod0,
                budget: self.max_triangles,
            });
        }
        if lod0 < self.min_triangles {
            return Err(DccLodBridgeError::Geometry(format!(
                "input mesh has {lod0} triangles, below min_triangles {}",
                self.min_triangles
            )));
        }
        let mut targets = vec![lod0];
        for (i, &ratio) in self.lod_ratios.iter().enumerate() {
            let lod = i + 1;
            let raw = (ratio * lod0 as f64).floor();
            if !raw.is_finite() || raw < 0.0 {
                return Err(invalid(format!("LOD{lod} target is not finite")));
            }
            let prev = targets[targets.len() - 1];
            let target = (raw as usize).max(self.min_triangles).min(prev);
            targets.push(target);
        }
        Ok(targets)
    }
}

fn validate_explicit_mesh(
    positions: &[[f64; 3]],
    triangles: &[[u32; 3]],
    spec: &DccMeshLodSpec,
) -> BridgeResult<(TriMesh, MeshQualityMetrics)> {
    if positions.is_empty() {
        return Err(DccLodBridgeError::Geometry(
            "input mesh has no vertices".into(),
        ));
    }
    if triangles.is_empty() {
        return Err(DccLodBridgeError::Geometry(
            "input mesh has no triangles".into(),
        ));
    }
    if u32::try_from(positions.len()).is_err() {
        return Err(DccLodBridgeError::Geometry(
            "input mesh vertex count exceeds u32".into(),
        ));
    }
    if triangles.len() > spec.max_triangles {
        return Err(DccLodBridgeError::TriangleBudget {
            requested: triangles.len(),
            budget: spec.max_triangles,
        });
    }
    if triangles.len() < spec.min_triangles {
        return Err(DccLodBridgeError::Geometry(format!(
            "input mesh has {} triangles, below min_triangles {}",
            triangles.len(),
            spec.min_triangles
        )));
    }
    for (vi, p) in positions.iter().enumerate() {
        if p.iter().any(|c| !c.is_finite()) {
            return Err(DccLodBridgeError::Geometry(format!(
                "input mesh vertex {vi} has non-finite coordinate"
            )));
        }
    }

    let mut referenced = vec![false; positions.len()];
    let mut directed: BTreeMap<(u32, u32), u32> = BTreeMap::new();
    let mut undirected: BTreeMap<(u32, u32), u32> = BTreeMap::new();
    for (ti, &t) in triangles.iter().enumerate() {
        for &idx in &t {
            if idx as usize >= positions.len() {
                return Err(DccLodBridgeError::Geometry(format!(
                    "triangle {ti} references out-of-range vertex index {idx} (vertex count {})",
                    positions.len()
                )));
            }
            referenced[idx as usize] = true;
        }
        if t[0] == t[1] || t[1] == t[2] || t[0] == t[2] {
            return Err(DccLodBridgeError::Geometry(format!(
                "triangle {ti} has duplicate vertex indices {t:?}"
            )));
        }
        for k in 0..3 {
            let (a, b) = (t[k], t[(k + 1) % 3]);
            *directed.entry((a, b)).or_insert(0) += 1;
            *undirected.entry((a.min(b), a.max(b))).or_insert(0) += 1;
        }
    }

    let unreferenced = referenced.iter().filter(|&&used| !used).count();
    if unreferenced > 0 {
        return Err(DccLodBridgeError::Geometry(format!(
            "input mesh has {unreferenced} unreferenced vertex/vertices"
        )));
    }
    if let Some((&(u, v), &count)) = undirected.iter().find(|&(_, &c)| c > 2) {
        return Err(DccLodBridgeError::Geometry(format!(
            "input mesh has non-manifold edge ({u}, {v}) shared by {count} triangles"
        )));
    }
    if let Some((&(u, v), &count)) = directed.iter().find(|&(_, &c)| c > 1) {
        return Err(DccLodBridgeError::Geometry(format!(
            "input mesh has non-manifold directed edge ({u}, {v}) used {count} times"
        )));
    }
    let boundary = undirected.values().filter(|&&c| c == 1).count();
    if boundary > 0 {
        return Err(DccLodBridgeError::Geometry(format!(
            "input mesh is not a closed manifold ({boundary} open boundary edge(s))"
        )));
    }

    let mesh = TriMesh {
        positions: positions.to_vec(),
        triangles: triangles.to_vec(),
    };
    let metrics = compute_metrics(&mesh)?;
    require_closed("input mesh", &metrics)?;
    Ok((mesh, metrics))
}

fn build_lod_chain_for_real_mesh(
    spec: &DccMeshLodSpec,
    lod0: TriMesh,
    lod0_metrics: MeshQualityMetrics,
) -> BridgeResult<Vec<DccLodLevel>> {
    let n0 = lod0.triangles.len();
    let targets = spec.lod_targets(n0)?;
    let mut decimator = Decimator::new_preserving_components(&lod0);
    let volume0 = lod0_metrics.volume;
    let mut levels = vec![DccLodLevel {
        lod: 0,
        target_ratio: 1.0,
        target_triangles: n0,
        achieved_ratio: 1.0,
        collapses: 0,
        volume_ratio: 1.0,
        metrics: lod0_metrics,
        positions: lod0.positions,
        triangles: lod0.triangles,
    }];
    for (i, (&ratio, &target)) in spec.lod_ratios.iter().zip(&targets[1..]).enumerate() {
        let lod = i + 1;
        let collapses = decimator.reduce_to(target, spec.min_triangles);
        let mesh = decimator.snapshot();
        let reached = mesh.triangles.len();
        let prev = levels[levels.len() - 1].metrics.triangle_count;
        if reached > prev || reached < spec.min_triangles {
            return Err(DccLodBridgeError::LodTarget {
                lod,
                target,
                reached,
            });
        }
        let metrics = compute_metrics(&mesh)?;
        require_closed(&format!("LOD{lod}"), &metrics)?;
        levels.push(DccLodLevel {
            lod,
            target_ratio: ratio,
            target_triangles: target,
            achieved_ratio: reached as f64 / n0 as f64,
            collapses,
            volume_ratio: metrics.volume / volume0,
            metrics,
            positions: mesh.positions,
            triangles: mesh.triangles,
        });
    }
    Ok(levels)
}

fn manifest_json_for_mesh(
    spec: &DccMeshLodSpec,
    base: &MeshQualityMetrics,
    sculpt: &SculptStats,
    levels: &[DccLodLevel],
    entries: &[Entry],
) -> BridgeResult<String> {
    let prefix = bridge_uri_prefix(&spec.name);
    let base_shape = jobj(vec![
        ("kind", js("explicit_mesh")),
        ("vertices", ju(base.vertex_count)),
        ("triangles", ju(base.triangle_count)),
    ]);
    let sha_of = |role: &str| {
        entries
            .iter()
            .find(|e| e.0 == role)
            .map(|e| (e.1.clone(), sha256_hex(&e.3), e.3.len()))
    };
    let lods = levels
        .iter()
        .map(|l| {
            let role = format!("lod{}", l.lod);
            let (file, sha, bytes) = sha_of(&role).unwrap_or_default();
            jobj(vec![
                ("lod", ju(l.lod)),
                ("file", js(&file)),
                ("uri", js(&format!("{prefix}/{file}"))),
                ("sha256", js(&sha)),
                ("bytes", ju(bytes)),
                ("target_ratio", jf(l.target_ratio)),
                ("target_triangles", ju(l.target_triangles)),
                ("achieved_ratio", jf(l.achieved_ratio)),
                ("collapses", ju(l.collapses)),
                ("volume_ratio", jf(l.volume_ratio)),
                ("metrics", metrics_json(&l.metrics)),
            ])
        })
        .collect();
    let artifacts = entries
        .iter()
        .map(|(role, file, kind, bytes)| {
            (
                role.clone(),
                jobj(vec![
                    ("file", js(file)),
                    ("uri", js(&format!("{prefix}/{file}"))),
                    ("kind", js(&kind.to_string())),
                    ("sha256", js(&sha256_hex(bytes))),
                    ("bytes", ju(bytes.len())),
                ]),
            )
        })
        .collect();
    let root = jobj(vec![
        ("schema", js(DCC_LOD_SCHEMA)),
        ("name", js(&spec.name)),
        ("uri_prefix", js(&prefix)),
        ("base_shape", base_shape),
        ("subdivision_level", ju(0)),
        (
            "sculpt",
            jobj(vec![
                ("amplitude", jf(0.0)),
                ("frequency", jf(0.0)),
                ("seed", js("0")),
                ("displaced_vertices", ju(sculpt.displaced_vertices)),
                ("max_displacement", jf(sculpt.max_displacement)),
            ]),
        ),
        (
            "smoothing",
            jobj(vec![
                ("iterations", ju(sculpt.smoothing_iterations as usize)),
                ("lambda", jf(0.0)),
                ("mu", jf(0.0)),
                ("max_shift", jf(sculpt.smoothing_max_shift)),
            ]),
        ),
        (
            "weld",
            jobj(vec![
                ("epsilon", jf(0.0)),
                ("merged_vertices", ju(sculpt.welded_vertices)),
                ("removed_triangles", ju(sculpt.weld_removed_triangles)),
            ]),
        ),
        (
            "budget",
            jobj(vec![
                ("max_triangles", ju(spec.max_triangles)),
                ("min_triangles", ju(spec.min_triangles)),
            ]),
        ),
        ("base_metrics", metrics_json(base)),
        ("lods", JsonValue::Array(lods)),
        (
            "preview",
            jobj(vec![
                ("width", ju(spec.preview_width as usize)),
                ("height", ju(spec.preview_height as usize)),
                ("panels", ju(levels.len())),
            ]),
        ),
        ("artifacts", JsonValue::Object(artifacts)),
    ]);
    let mut out = to_json_pretty(&root).map_err(|e| DccLodBridgeError::AssetDb(e.to_string()))?;
    out.push('\n');
    Ok(out)
}

/// Validates an explicit closed manifold triangle mesh and builds a deterministic,
/// monotonic LOD chain in memory without writing files or modifying `AssetDb`.
pub fn build_lod_chain_from_mesh(
    spec: &DccMeshLodSpec,
    positions: &[[f64; 3]],
    triangles: &[[u32; 3]],
) -> Result<Vec<DccLodLevel>, DccLodBridgeError> {
    spec.validate()?;
    let (lod0, lod0_metrics) = validate_explicit_mesh(positions, triangles, spec)?;
    build_lod_chain_for_real_mesh(spec, lod0, lod0_metrics)
}

/// Runs the real-mesh -> LOD -> quality pipeline on explicit vertex positions and
/// outward-wound triangle indices, writes the artifacts to `out_dir/<name>/`,
/// and publishes them into `db`.
///
/// Fails closed: `spec`, `out_dir`, and the input mesh topology and geometry are
/// validated and every artifact is computed and self-checked before anything is
/// written or published, leaving both `db` and the output directory unchanged on
/// any error.
pub fn run_dcc_lod_bridge_from_mesh(
    spec: &DccMeshLodSpec,
    positions: &[[f64; 3]],
    triangles: &[[u32; 3]],
    out_dir: &Path,
    db: &mut AssetDb,
) -> Result<DccLodBridgeReport, DccLodBridgeError> {
    spec.validate()?;
    let out_dir = validate_out_dir(out_dir)?;
    let job_dir = out_dir.join(&spec.name);

    let (base, base_metrics) = validate_explicit_mesh(positions, triangles, spec)?;
    let sculpt = SculptStats {
        displaced_vertices: 0,
        max_displacement: 0.0,
        smoothing_iterations: 0,
        smoothing_max_shift: 0.0,
        welded_vertices: 0,
        weld_removed_triangles: 0,
    };
    let levels = build_lod_chain_for_real_mesh(spec, base.clone(), base_metrics.clone())?;

    let mut entries: Vec<Entry> = vec![(
        "base_mesh".into(),
        "base.obj".into(),
        AssetKind::Mesh,
        format_obj(&spec.name, "base", &base.positions, &base.triangles).into_bytes(),
    )];
    for l in &levels {
        let role = format!("lod{}", l.lod);
        entries.push((
            role.clone(),
            format!("{role}.obj"),
            AssetKind::Mesh,
            format_obj(&spec.name, &role, &l.positions, &l.triangles).into_bytes(),
        ));
    }
    entries.push((
        "metrics_csv".into(),
        "lod_metrics.csv".into(),
        AssetKind::Generic,
        format_metrics_csv(&levels).into_bytes(),
    ));
    let rgba = render_preview(&levels, spec.preview_width, spec.preview_height)?;
    let png = mediaio::export_rgba_png_bytes(spec.preview_width, spec.preview_height, &rgba)
        .map_err(DccLodBridgeError::Render)?;
    entries.push((
        "preview_png".into(),
        "lod_preview.png".into(),
        AssetKind::Texture,
        png,
    ));
    let manifest = manifest_json_for_mesh(spec, &base_metrics, &sculpt, &levels, &entries)?;
    entries.push((
        "manifest".into(),
        "lod_manifest.json".into(),
        AssetKind::Generic,
        manifest.into_bytes(),
    ));

    let prefix = bridge_uri_prefix(&spec.name);
    let mut staged = db.clone();
    let mut artifacts = Vec::with_capacity(entries.len());
    for (role, file, kind, bytes) in &entries {
        let sha256 = sha256_hex(bytes);
        let uri = format!("{prefix}/{file}");
        let metadata = BTreeMap::from([
            ("bridge".to_owned(), "dcc_lod_bridge".to_owned()),
            ("schema".to_owned(), DCC_LOD_SCHEMA.to_owned()),
            ("name".to_owned(), spec.name.clone()),
            ("role".to_owned(), role.clone()),
            (
                "format".to_owned(),
                file.rsplit('.').next().unwrap_or("").to_owned(),
            ),
            ("sha256".to_owned(), sha256.clone()),
            ("source".to_owned(), "explicit_mesh".to_owned()),
        ]);
        let asset_id = staged.upsert(uri.clone(), *kind, bytes.clone(), metadata);
        artifacts.push(DccLodArtifact {
            role: role.clone(),
            file: file.clone(),
            uri,
            path: job_dir.join(file),
            asset_id,
            kind: *kind,
            sha256,
            byte_len: bytes.len(),
        });
    }
    let id = |role: &str| {
        artifacts
            .iter()
            .find(|a| a.role == role)
            .map(|a| a.asset_id)
            .ok_or_else(|| DccLodBridgeError::AssetDb(format!("{role} not published")))
    };
    let mut edges = vec![(id("lod0")?, id("base_mesh")?)];
    for l in levels.iter().skip(1) {
        edges.push((
            id(&format!("lod{}", l.lod))?,
            id(&format!("lod{}", l.lod - 1))?,
        ));
    }
    for l in &levels {
        let lod_id = id(&format!("lod{}", l.lod))?;
        edges.push((id("metrics_csv")?, lod_id));
        edges.push((id("preview_png")?, lod_id));
    }
    let manifest_id = id("manifest")?;
    edges.extend(
        artifacts
            .iter()
            .filter(|a| a.role != "manifest")
            .map(|a| (manifest_id, a.asset_id)),
    );
    for (dependent, depends_on) in edges {
        staged
            .add_dependency(dependent, depends_on)
            .map_err(|e| DccLodBridgeError::AssetDb(e.to_string()))?;
    }
    for a in &artifacts {
        let ok = staged
            .get_by_uri(&a.uri)
            .is_some_and(|rec| rec.id == a.asset_id && sha256_hex(&rec.payload) == a.sha256);
        if !ok {
            return Err(DccLodBridgeError::AssetDb(format!(
                "{} does not match its digest after publish",
                a.uri
            )));
        }
    }

    let files: Vec<(&str, &[u8])> = entries
        .iter()
        .map(|(_, file, _, bytes)| (file.as_str(), bytes.as_slice()))
        .collect();
    write_artifacts_atomically(&out_dir, &job_dir, &spec.name, &files)?;
    *db = staged;

    Ok(DccLodBridgeReport {
        schema: DCC_LOD_SCHEMA.to_owned(),
        name: spec.name.clone(),
        out_dir: job_dir,
        base: base_metrics,
        sculpt,
        lods: levels,
        preview_width: spec.preview_width,
        preview_height: spec.preview_height,
        artifacts,
    })
}

#[cfg(test)]
mod rollback_tests {
    use super::*;
    use std::cell::Cell;
    use std::fs;

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Change {
        Directory,
        File,
        EditedInstall,
        BeforeBackup,
        StagedWrite,
        Missing,
        ForeignCleanup,
        #[cfg(unix)]
        DenyRestore,
        #[cfg(unix)]
        DenyCleanup,
    }
    thread_local! {
        static CHANGE: Cell<Option<Change>> = const { Cell::new(None) };
    }

    pub(super) fn before_writes(stage: &Path, job: &Path, last: &str) {
        match CHANGE.get() {
            Some(Change::StagedWrite) => {
                CHANGE.take();
                fs::write(stage.join(last), "unrelated").unwrap();
            }
            Some(Change::BeforeBackup) => {
                CHANGE.take();
                let target = job.join(last);
                fs::rename(&target, job.join("held")).unwrap();
                fs::create_dir(&target).unwrap();
                fs::write(target.join("mine"), "foreign").unwrap();
            }
            _ => {}
        }
    }

    // Change real filesystem entries between the last backup and its install.
    // Every write, failure, undo and cleanup still goes through the bridge.
    pub(super) fn before_last_install(stage: &Path, target: &Path) {
        let Some(change) = CHANGE.take() else { return };
        let job = target.parent().unwrap();
        match change {
            Change::StagedWrite | Change::BeforeBackup => unreachable!(),
            Change::Directory => {
                fs::create_dir(target).unwrap();
                fs::write(target.join("mine"), "foreign").unwrap();
            }
            Change::File => fs::write(target, "foreign").unwrap(),
            Change::EditedInstall | Change::Missing => {
                if change == Change::EditedInstall {
                    fs::write(job.join("lod0.obj"), "foreign").unwrap();
                }
                fs::remove_file(stage.join(target.file_name().unwrap())).unwrap();
            }
            Change::ForeignCleanup => fs::write(stage.join(".previous/other"), "personal").unwrap(),
            #[cfg(unix)]
            Change::DenyRestore | Change::DenyCleanup => {
                use std::os::unix::fs::PermissionsExt;
                let path = if change == Change::DenyRestore {
                    job
                } else {
                    stage.parent().unwrap()
                };
                fs::set_permissions(path, fs::Permissions::from_mode(0o555)).unwrap();
            }
        }
    }

    struct Scratch(PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn check(change: Change) {
        let root = Scratch(crate::scratch::create_dir(std::env::temp_dir(), "lod"));
        let mut spec = DccLodBridgeSpec::new("repeat");
        spec.subdivision_level = 2;
        spec.lod_ratios = vec![0.5, 0.25];
        spec.preview_width = 192;
        spec.preview_height = 128;
        let mut db = AssetDb::new();
        let first = run_dcc_lod_bridge(&spec, &root.0, &mut db).unwrap();
        let old = db.clone();
        let job = &first.out_dir;
        fs::write(job.join("notes"), "keep").unwrap();
        #[cfg(unix)]
        let permissions = [&root.0, job].map(|p| (p, p.metadata().unwrap().permissions()));
        spec.sculpt.seed += 1;
        CHANGE.set(Some(change));
        let result = run_dcc_lod_bridge(&spec, &root.0, &mut db);
        #[cfg(unix)]
        for (path, mode) in permissions {
            fs::set_permissions(path, mode).unwrap();
        }
        assert!(CHANGE.take().is_none(), "did not reach the last install");
        assert_eq!(fs::read(job.join("notes")).unwrap(), b"keep");

        let stage = fs::read_dir(&root.0)
            .unwrap()
            .map(Result::unwrap)
            .map(|entry| entry.path())
            .find(|path| path != job);
        let mut retained = Vec::new();
        let published = match change {
            Change::ForeignCleanup => {
                let other = stage
                    .as_ref()
                    .expect("foreign entry deleted")
                    .join(".previous/other");
                assert_eq!(fs::read(&other).unwrap(), b"personal");
                retained.push((other, b"personal".to_vec()));
                true
            }
            #[cfg(unix)]
            Change::DenyCleanup => {
                assert!(stage.is_some(), "cleanup should be denied");
                true
            }
            _ => false,
        };
        if published {
            let report = result.unwrap();
            assert_ne!(report.lods[0].metrics.volume, first.lods[0].metrics.volume);
            for art in &report.artifacts {
                assert!(
                    fs::read(&art.path).unwrap().as_slice()
                        == db.get_by_uri(&art.uri).unwrap().payload.as_slice()
                );
            }
        } else {
            let error = result.expect_err("overwrote a late occupant");
            assert!(matches!(error, DccLodBridgeError::Io { .. }));
            assert!(db.records().eq(old.records()));
            let message = error.to_string();
            let last = first.artifact("manifest").unwrap();
            if change == Change::BeforeBackup {
                assert_eq!(fs::read(last.path.join("mine")).unwrap(), b"foreign");
                fs::rename(&last.path, job.join("late")).unwrap();
                fs::rename(job.join("held"), &last.path).unwrap();
            }
            if change == Change::StagedWrite {
                let other = stage
                    .as_ref()
                    .expect("lost the other writer's file")
                    .join(&last.file);
                assert_eq!(fs::read(&other).unwrap(), b"unrelated");
                assert!(message.contains(&other.display().to_string()), "{message}");
                retained.push((other, b"unrelated".to_vec()));
            }
            for art in &first.artifacts {
                let original = old.get_by_uri(&art.uri).unwrap().payload.as_slice();
                let occupied = match change {
                    Change::Directory | Change::File => art.role == "manifest",
                    Change::EditedInstall => art.role == "lod0",
                    _ => false,
                };
                if occupied {
                    let other = if art.path.is_dir() {
                        art.path.join("mine")
                    } else {
                        art.path.clone()
                    };
                    assert!(
                        fs::read(&other).unwrap() == b"foreign",
                        "lost a late occupant"
                    );
                    fs::rename(&art.path, job.join("moved")).unwrap();
                }
                #[cfg(unix)]
                let denied = change == Change::DenyRestore;
                #[cfg(not(unix))]
                let denied = false;
                if denied || occupied {
                    let backup = stage
                        .as_ref()
                        .expect("lost a previous file")
                        .join(".previous")
                        .join(&art.file);
                    assert!(fs::read(&backup).unwrap() == original);
                    assert!(message.contains(&backup.display().to_string()), "{message}");
                    retained.push((backup, original.to_vec()));
                } else {
                    assert!(fs::read(&art.path).unwrap() == original, "{}", art.file);
                }
            }
            if matches!(change, Change::Missing | Change::BeforeBackup) {
                assert!(stage.is_none());
            }
        }
        let retry = run_dcc_lod_bridge(&spec, &root.0, &mut db).unwrap();
        assert_ne!(retry.lods[0].metrics.volume, first.lods[0].metrics.volume);
        for art in &retry.artifacts {
            assert!(
                fs::read(&art.path).unwrap().as_slice()
                    == db.get_by_uri(&art.uri).unwrap().payload.as_slice()
            );
        }
        for (path, bytes) in retained {
            assert!(fs::read(path).unwrap() == bytes);
        }
        assert_eq!(fs::read(job.join("notes")).unwrap(), b"keep");
    }

    #[test]
    fn selected_model_and_previous_lods_survive_a_failed_manifest_move() {
        use crate::live_adapters::model_lod::extract_from_model_scene;
        use crate::studio_shell::StudioId;
        let root = Scratch(crate::scratch::create_dir(
            std::env::temp_dir(),
            "selected-lod",
        ));
        let mut app = crate::DesktopStudioApp::new_cpu_preview();
        app.select_studio(StudioId::Dcc);
        app.run_script_text("model_new\nmodel_set width 5\nmodel_set floors 2\nmodel_subdivide 1")
            .unwrap();
        let selected = app.model.as_ref().unwrap().serialize();
        let mesh = extract_from_model_scene(app.model.as_ref().unwrap()).unwrap();
        assert_eq!(mesh.triangles.len(), 144);
        let mut spec = DccMeshLodSpec::new("building");
        spec.lod_ratios = vec![0.75];
        let publish = |spec: &DccMeshLodSpec, db: &mut AssetDb| {
            run_dcc_lod_bridge_from_mesh(spec, &mesh.positions, &mesh.triangles, &root.0, db)
        };
        let first = publish(&spec, &mut app.workspace.context.doc.db).unwrap();
        let old = app.workspace.context.doc.db.clone();
        let uri = app.workspace.context.selected_uri.clone();
        spec.lod_ratios = vec![0.5];
        CHANGE.set(Some(Change::Missing));
        let result = publish(&spec, &mut app.workspace.context.doc.db);
        assert!(matches!(result, Err(DccLodBridgeError::Io { .. })));
        assert!(CHANGE.take().is_none());
        assert!(app.workspace.context.doc.db.records().eq(old.records()));
        for art in &first.artifacts {
            assert!(
                fs::read(&art.path).unwrap() == old.get(art.asset_id).unwrap().payload.as_slice()
            );
        }
        assert_eq!(app.workspace.context.selected_uri, uri);
        assert_eq!(app.model.as_ref().unwrap().serialize(), selected);
        let retry = publish(&spec, &mut app.workspace.context.doc.db).unwrap();
        assert_eq!(retry.lods[0].positions, mesh.positions);
        assert_eq!(retry.lods[0].triangles, mesh.triangles);
        assert!(retry.lods[1].achieved_ratio < first.lods[1].achieved_ratio);
        assert_eq!(app.workspace.context.selected_uri, uri);
        assert_eq!(app.model.as_ref().unwrap().serialize(), selected);
    }

    #[test]
    fn late_directory_before_backup_survives() {
        check(Change::BeforeBackup);
    }
    #[test]
    fn occupied_final_staged_write_preserves_foreign_file() {
        check(Change::StagedWrite);
    }
    #[test]
    fn blocked_restore_retains_the_backup() {
        check(Change::Directory);
    }
    #[test]
    fn a_late_regular_file_is_preserved() {
        check(Change::File);
    }
    #[test]
    fn changed_install_survives_rollback() {
        check(Change::EditedInstall);
    }
    #[test]
    fn missing_last_member_restores_all_files() {
        check(Change::Missing);
    }
    #[test]
    fn cleanup_leaves_independent_files_unmodified() {
        check(Change::ForeignCleanup);
    }
    #[cfg(unix)]
    #[test]
    fn permission_denied_on_install_and_all_restores() {
        check(Change::DenyRestore);
    }
    #[cfg(unix)]
    #[test]
    fn cleanup_denied_after_publication_adopts_assets_and_reports_stage() {
        const CHILD: &str = "FORGE_TEST_LOD_CLEANUP";
        if std::env::var_os(CHILD).is_some() {
            check(Change::DenyCleanup);
            return;
        }
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "dcc_lod_bridge::rollback_tests::cleanup_denied_after_publication_adopts_assets_and_reports_stage", "--nocapture"])
            .env(CHILD, "1")
            .output().unwrap();
        let stderr = String::from_utf8_lossy(&child.stderr);
        assert!(child.status.success(), "{stderr}");
        assert!(
            stderr.contains("cleanup") && stderr.contains(".repeat.lod-staging-"),
            "{stderr}"
        );
    }
}
