//! GIS Terrain <-> BRep-Kernel / CAM CNC Toolpath / AssetDb bridge (`IW8-G`).
//!
//! Turns a [`GisCamBridgeSpec`] into a machinable terrain relief model:
//!
//! 1. Validates the whole spec fail-closed (grid dimensions, cell size, finite
//!    coordinates and elevations, hill parameters, model scale, tool and
//!    cutting parameters, hillshade illumination, asset name, output path).
//! 2. Builds a deterministic `gis_core::DemGrid` elevation raster (procedural
//!    ramp + Gaussian hills, or explicit row-major elevations), checks its
//!    bilinear sampling against the stored cells, and computes elevation,
//!    finite-difference slope and Horn hillshade statistics with `gis_core`.
//! 3. Maps the DEM cell centres to a millimetre heightfield (north up), and
//!    builds two `brep_kernel` solids: the rectangular machining stock block
//!    and the terrain relief envelope (the per-column maximum height profile
//!    extruded along the model Y axis). Both are validated, and their mass
//!    properties are checked against closed-form volumes so that
//!    `terrain <= envelope <= stock` holds.
//! 4. Generates a 3-axis ball-nose surface finishing toolpath over the
//!    triangulated heightfield with `cam`, exports RS-274 G-code, re-parses it,
//!    checks the motion bounds and verifies it against the target surface with
//!    the `cam` surface backplot (no gouges, no rapid crashes).
//! 5. Emits the G-code, an elevation summary JSON, a toolpath summary JSON and
//!    a SHA-256 manifest JSON.
//!
//! Artifacts are written all-or-nothing to `<out_dir>/<name>/` without
//! following symlinks and registered in [`AssetDb`] under
//! `cam://gis_terrain/<name>/...` with dependency edges
//! `gcode -> elevation`, `toolpath -> {elevation, gcode}` and
//! `manifest -> {elevation, gcode, toolpath}`. Publication is staged on a copy
//! of the database, which only replaces the caller's database once every file
//! is in place; any failure leaves both the database and the output directory
//! untouched.
//!
//! Uses `crate::bridge_support` for shared JSON string quoting.

use std::collections::BTreeMap;
use std::fmt;
use std::fmt::Write as _;
use std::path::{Component, Path, PathBuf};

use crate::bridge_support::json_quoted;

use asset_db::{AssetDb, AssetId, AssetKind, sha256_hex};
use brep_kernel::brep::{SketchPlaneFrame, Solid};
use brep_kernel::config::{BrepConfig, BrepLimits};
use cam::{
    CuttingParams, Operation, StockSpec, SurfaceBackplotConfig, SurfaceMesh, SurfaceStrategy,
    ToolMove, ToolSpec, export_gcode_rs274, generate_toolpath, parse_gcode_rs274,
    simulate_and_verify_surface_gcode,
};
use gis_core::{DemGrid, HillshadeParams, compute_hillshade};

// ---------------------------------------------------------------- limits

/// Canonical schema identifier of every JSON artifact emitted by this bridge.
pub const MANIFEST_SCHEMA: &str = "forge.gis_cam_bridge.v1";
/// AssetDb URI prefix of every published artifact.
pub const URI_PREFIX: &str = "cam://gis_terrain";
/// Artifact roles, in publication order.
pub const ROLES: [&str; 4] = ["elevation", "gcode", "toolpath", "manifest"];
/// Smallest accepted DEM dimension along either axis.
pub const MIN_GRID_DIM: usize = 3;
/// Largest accepted DEM dimension along either axis.
pub const MAX_GRID_DIM: usize = 64;
/// Smallest accepted DEM cell size, in metres.
pub const MIN_CELL_SIZE_M: f64 = 0.01;
/// Largest accepted DEM cell size, in metres.
pub const MAX_CELL_SIZE_M: f64 = 10_000.0;
/// Largest accepted magnitude of the DEM lower-left corner, in metres.
pub const MAX_ABS_CORNER_M: f64 = 1.0e7;
/// Largest accepted magnitude of any elevation (input or generated), in metres.
pub const MAX_ABS_ELEVATION_M: f64 = 10_000.0;
/// Largest accepted magnitude of a procedural ramp gradient (m per m).
pub const MAX_RAMP_SLOPE: f64 = 10.0;
/// Largest accepted number of procedural hills.
pub const MAX_HILLS: usize = 16;
/// Smallest accepted hill radius, as a fraction of the DEM extent.
pub const MIN_HILL_RADIUS_FRAC: f64 = 0.01;
/// Largest accepted hill radius, as a fraction of the DEM extent.
pub const MAX_HILL_RADIUS_FRAC: f64 = 2.0;
/// Smallest accepted model edge, in millimetres.
pub const MIN_MODEL_SIZE_MM: f64 = 10.0;
/// Largest accepted model edge, in millimetres.
pub const MAX_MODEL_SIZE_MM: f64 = 400.0;
/// Largest accepted vertical exaggeration.
pub const MAX_VERTICAL_EXAGGERATION: f64 = 50.0;
/// Smallest accepted base thickness under the lowest terrain point, in mm.
pub const MIN_BASE_THICKNESS_MM: f64 = 1.0;
/// Largest accepted base thickness under the lowest terrain point, in mm.
pub const MAX_BASE_THICKNESS_MM: f64 = 100.0;
/// Largest accepted machined relief height (after scaling), in millimetres.
pub const MAX_RELIEF_MM: f64 = 100.0;
/// Smallest accepted stock allowance above the highest terrain point, in mm.
pub const MIN_STOCK_ALLOWANCE_MM: f64 = 0.5;
/// Largest accepted stock allowance above the highest terrain point, in mm.
pub const MAX_STOCK_ALLOWANCE_MM: f64 = 20.0;
/// Smallest accepted ball-nose cutter diameter, in millimetres.
pub const MIN_TOOL_DIAMETER_MM: f64 = 1.0;
/// Largest accepted ball-nose cutter diameter, in millimetres.
pub const MAX_TOOL_DIAMETER_MM: f64 = 25.0;
/// Smallest accepted scallop height, in millimetres.
pub const MIN_SCALLOP_MM: f64 = 0.005;
/// Largest accepted scallop height, in millimetres.
pub const MAX_SCALLOP_MM: f64 = 1.0;
/// Smallest accepted chordal tolerance, in millimetres.
pub const MIN_TOLERANCE_MM: f64 = 0.001;
/// Smallest accepted XY feed rate, in millimetres per minute.
pub const MIN_FEED_MM_MIN: f64 = 10.0;
/// Largest accepted XY feed rate, in millimetres per minute.
pub const MAX_FEED_MM_MIN: f64 = 20_000.0;
/// Smallest accepted spindle speed, in revolutions per minute.
pub const MIN_SPINDLE_RPM: u32 = 1_000;
/// Largest accepted spindle speed, in revolutions per minute.
pub const MAX_SPINDLE_RPM: u32 = 60_000;
/// Largest accepted hillshade vertical exaggeration.
pub const MAX_HILLSHADE_Z_FACTOR: f64 = 100.0;
/// Largest accepted asset name length, in bytes.
pub const MAX_NAME_LEN: usize = 64;
/// Clearance of the safe retract plane above the stock top, in millimetres.
pub const SAFE_CLEARANCE_MM: f64 = 5.0;
/// Tolerance used for geometric bound invariants, in millimetres.
pub const BOUNDS_TOL_MM: f64 = 1.0e-6;
/// Penetration of the target surface allowed by the backplot, in millimetres.
pub const GOUGE_TOL_MM: f64 = 0.01;

const NODATA: f64 = -99_999.0;
const MAX_BACKPLOT_CELLS: f64 = 1_000_000.0;
const VOLUME_REL_TOL: f64 = 1.0e-9;
const WINDOWS_RESERVED: [&str; 22] = [
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

// ------------------------------------------------------------------ errors

/// Failure of a bridge run. Nothing is written or registered on error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GisCamBridgeError {
    /// The spec or the output path failed validation.
    InvalidSpec(String),
    /// DEM construction or terrain analysis failed.
    Terrain(String),
    /// B-rep solid construction or validation failed.
    Brep(String),
    /// Toolpath generation, G-code export or verification failed.
    Cam(String),
    /// File system failure (including refused symlinks).
    Io { path: String, message: String },
    /// Asset database publication failed.
    AssetDb(String),
}

impl fmt::Display for GisCamBridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSpec(m) => write!(f, "invalid GIS CAM spec: {m}"),
            Self::Terrain(m) => write!(f, "terrain analysis failed: {m}"),
            Self::Brep(m) => write!(f, "B-rep construction failed: {m}"),
            Self::Cam(m) => write!(f, "CAM toolpath failed: {m}"),
            Self::Io { path, message } => write!(f, "I/O error at {path}: {message}"),
            Self::AssetDb(m) => write!(f, "asset database publish failed: {m}"),
        }
    }
}

impl std::error::Error for GisCamBridgeError {}

type BridgeResult<T> = Result<T, GisCamBridgeError>;

fn invalid(msg: impl Into<String>) -> GisCamBridgeError {
    GisCamBridgeError::InvalidSpec(msg.into())
}

fn terrain_err(msg: impl Into<String>) -> GisCamBridgeError {
    GisCamBridgeError::Terrain(msg.into())
}

fn brep_err(stage: &'static str) -> impl Fn(brep_kernel::error::CadError) -> GisCamBridgeError {
    move |e| GisCamBridgeError::Brep(format!("{stage}: {e}"))
}

fn cam_err(stage: &'static str) -> impl Fn(cam::CamError) -> GisCamBridgeError {
    move |e| GisCamBridgeError::Cam(format!("{stage}: {e}"))
}

// -------------------------------------------------------------------- spec

/// One Gaussian hill added to the procedural ramp. Positions and radius are
/// fractions of the DEM extent (`0` = west/south edge, `1` = east/north edge).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HillSpec {
    pub center_x_frac: f64,
    pub center_y_frac: f64,
    /// Peak height in metres (negative for a basin).
    pub amplitude_m: f64,
    /// Gaussian standard deviation as a fraction of the DEM extent.
    pub radius_frac: f64,
}

/// Source of the DEM elevations.
#[derive(Debug, Clone, PartialEq)]
pub enum TerrainSource {
    /// `z = base + slope_x * (x - x0) + slope_y * (y - y0) + sum(hills)`
    /// evaluated at every cell centre, `(x0, y0)` being the lower-left corner.
    Procedural {
        base_elevation_m: f64,
        slope_x: f64,
        slope_y: f64,
        hills: Vec<HillSpec>,
    },
    /// Explicit row-major elevations, `row = 0` being the northern edge.
    Explicit { elevations_m: Vec<f64> },
}

/// Full description of one GIS terrain -> CNC relief job.
#[derive(Debug, Clone, PartialEq)]
pub struct GisCamBridgeSpec {
    /// Asset name: directory, file stem and URI segment.
    pub name: String,
    pub ncols: usize,
    pub nrows: usize,
    /// Lower-left corner of the DEM in a projected metric CRS.
    pub xllcorner_m: f64,
    pub yllcorner_m: f64,
    pub cellsize_m: f64,
    pub source: TerrainSource,
    /// Horn hillshade illumination used for the elevation summary.
    pub hillshade: HillshadeParams,
    /// Model length along X (west-east, cell centre to cell centre), in mm.
    pub model_size_x_mm: f64,
    /// Vertical exaggeration applied on top of the horizontal map scale.
    pub vertical_exaggeration: f64,
    /// Material left under the lowest terrain point, in mm.
    pub base_thickness_mm: f64,
    /// Stock material above the highest terrain point, in mm.
    pub stock_allowance_mm: f64,
    /// Ball-nose cutter diameter, in mm.
    pub tool_diameter_mm: f64,
    /// Maximum scallop (cusp) height left between passes, in mm.
    pub scallop_height_mm: f64,
    /// Chordal tolerance of the linearised path, in mm (`< scallop`).
    pub tolerance_mm: f64,
    pub feed_rate_mm_min: f64,
    pub spindle_rpm: u32,
    pub strategy: SurfaceStrategy,
}

impl GisCamBridgeSpec {
    /// A small deterministic demo: a 17 x 13 DEM with a tilted ramp, two
    /// hills and a basin, machined as a 64 x 48 mm relief.
    pub fn demo(name: &str) -> Self {
        Self {
            name: name.to_string(),
            ncols: 17,
            nrows: 13,
            xllcorner_m: 500_000.0,
            yllcorner_m: 4_100_000.0,
            cellsize_m: 25.0,
            source: TerrainSource::Procedural {
                base_elevation_m: 820.0,
                slope_x: 0.04,
                slope_y: -0.02,
                hills: vec![
                    HillSpec {
                        center_x_frac: 0.3,
                        center_y_frac: 0.6,
                        amplitude_m: 45.0,
                        radius_frac: 0.18,
                    },
                    HillSpec {
                        center_x_frac: 0.75,
                        center_y_frac: 0.35,
                        amplitude_m: 30.0,
                        radius_frac: 0.15,
                    },
                    HillSpec {
                        center_x_frac: 0.55,
                        center_y_frac: 0.8,
                        amplitude_m: -12.0,
                        radius_frac: 0.1,
                    },
                ],
            },
            hillshade: HillshadeParams::default(),
            model_size_x_mm: 64.0,
            vertical_exaggeration: 1.5,
            base_thickness_mm: 4.0,
            stock_allowance_mm: 2.0,
            tool_diameter_mm: 6.0,
            scallop_height_mm: 0.05,
            tolerance_mm: 0.01,
            feed_rate_mm_min: 1500.0,
            spindle_rpm: 12_000,
            strategy: SurfaceStrategy::ParallelRaster,
        }
    }

    /// Number of DEM cells.
    pub fn cell_count(&self) -> usize {
        self.ncols.saturating_mul(self.nrows)
    }

    /// Horizontal map scale in millimetres of model per metre of terrain.
    pub fn scale_mm_per_m(&self) -> f64 {
        self.model_size_x_mm / ((self.ncols.saturating_sub(1)) as f64 * self.cellsize_m)
    }

    /// Model length along Y (south-north, cell centre to cell centre), in mm.
    pub fn model_size_y_mm(&self) -> f64 {
        (self.nrows.saturating_sub(1)) as f64 * self.cellsize_m * self.scale_mm_per_m()
    }

    /// Validates every field fail-closed. Elevation-dependent limits (relief
    /// height) are checked once the DEM is built.
    pub fn validate(&self) -> BridgeResult<()> {
        validate_name(&self.name)?;
        for (what, n) in [("ncols", self.ncols), ("nrows", self.nrows)] {
            if !(MIN_GRID_DIM..=MAX_GRID_DIM).contains(&n) {
                return Err(invalid(format!(
                    "{what} {n} outside {MIN_GRID_DIM}..={MAX_GRID_DIM}"
                )));
            }
        }
        in_range(
            "cellsize_m",
            self.cellsize_m,
            MIN_CELL_SIZE_M,
            MAX_CELL_SIZE_M,
        )?;
        in_range(
            "xllcorner_m",
            self.xllcorner_m,
            -MAX_ABS_CORNER_M,
            MAX_ABS_CORNER_M,
        )?;
        in_range(
            "yllcorner_m",
            self.yllcorner_m,
            -MAX_ABS_CORNER_M,
            MAX_ABS_CORNER_M,
        )?;
        match &self.source {
            TerrainSource::Procedural {
                base_elevation_m,
                slope_x,
                slope_y,
                hills,
            } => {
                in_range(
                    "base_elevation_m",
                    *base_elevation_m,
                    -MAX_ABS_ELEVATION_M,
                    MAX_ABS_ELEVATION_M,
                )?;
                in_range("slope_x", *slope_x, -MAX_RAMP_SLOPE, MAX_RAMP_SLOPE)?;
                in_range("slope_y", *slope_y, -MAX_RAMP_SLOPE, MAX_RAMP_SLOPE)?;
                if hills.len() > MAX_HILLS {
                    return Err(invalid(format!(
                        "{} hills exceed the limit of {MAX_HILLS}",
                        hills.len()
                    )));
                }
                for (i, h) in hills.iter().enumerate() {
                    in_range(
                        &format!("hill {i} center_x_frac"),
                        h.center_x_frac,
                        0.0,
                        1.0,
                    )?;
                    in_range(
                        &format!("hill {i} center_y_frac"),
                        h.center_y_frac,
                        0.0,
                        1.0,
                    )?;
                    in_range(
                        &format!("hill {i} amplitude_m"),
                        h.amplitude_m,
                        -MAX_ABS_ELEVATION_M,
                        MAX_ABS_ELEVATION_M,
                    )?;
                    in_range(
                        &format!("hill {i} radius_frac"),
                        h.radius_frac,
                        MIN_HILL_RADIUS_FRAC,
                        MAX_HILL_RADIUS_FRAC,
                    )?;
                }
            }
            TerrainSource::Explicit { elevations_m } => {
                if elevations_m.len() != self.cell_count() {
                    return Err(invalid(format!(
                        "elevations_m has {} values, expected {}x{} = {}",
                        elevations_m.len(),
                        self.ncols,
                        self.nrows,
                        self.cell_count()
                    )));
                }
                for (i, &z) in elevations_m.iter().enumerate() {
                    in_range(
                        &format!("elevation {i}"),
                        z,
                        -MAX_ABS_ELEVATION_M,
                        MAX_ABS_ELEVATION_M,
                    )?;
                }
            }
        }
        self.hillshade
            .validate()
            .map_err(|e| invalid(format!("hillshade: {e}")))?;
        if self.hillshade.z_factor > MAX_HILLSHADE_Z_FACTOR {
            return Err(invalid(format!(
                "hillshade z_factor {} exceeds {MAX_HILLSHADE_Z_FACTOR}",
                self.hillshade.z_factor
            )));
        }
        in_range(
            "model_size_x_mm",
            self.model_size_x_mm,
            MIN_MODEL_SIZE_MM,
            MAX_MODEL_SIZE_MM,
        )?;
        let size_y = self.model_size_y_mm();
        if !size_y.is_finite() || !(MIN_MODEL_SIZE_MM..=MAX_MODEL_SIZE_MM).contains(&size_y) {
            return Err(invalid(format!(
                "derived model_size_y_mm {size_y} outside {MIN_MODEL_SIZE_MM}..={MAX_MODEL_SIZE_MM}"
            )));
        }
        let cell_mm = self.cellsize_m * self.scale_mm_per_m();
        if !cell_mm.is_finite() || cell_mm <= 0.0 {
            return Err(invalid("derived model cell size is not positive"));
        }
        finite("vertical_exaggeration", self.vertical_exaggeration)?;
        if self.vertical_exaggeration <= 0.0
            || self.vertical_exaggeration > MAX_VERTICAL_EXAGGERATION
        {
            return Err(invalid(format!(
                "vertical_exaggeration {} outside (0, {MAX_VERTICAL_EXAGGERATION}]",
                self.vertical_exaggeration
            )));
        }
        in_range(
            "base_thickness_mm",
            self.base_thickness_mm,
            MIN_BASE_THICKNESS_MM,
            MAX_BASE_THICKNESS_MM,
        )?;
        in_range(
            "stock_allowance_mm",
            self.stock_allowance_mm,
            MIN_STOCK_ALLOWANCE_MM,
            MAX_STOCK_ALLOWANCE_MM,
        )?;
        in_range(
            "tool_diameter_mm",
            self.tool_diameter_mm,
            MIN_TOOL_DIAMETER_MM,
            MAX_TOOL_DIAMETER_MM,
        )?;
        in_range(
            "scallop_height_mm",
            self.scallop_height_mm,
            MIN_SCALLOP_MM,
            MAX_SCALLOP_MM,
        )?;
        if self.scallop_height_mm >= 0.5 * self.tool_diameter_mm {
            return Err(invalid(format!(
                "scallop_height_mm {} must be below the tool radius {}",
                self.scallop_height_mm,
                0.5 * self.tool_diameter_mm
            )));
        }
        finite("tolerance_mm", self.tolerance_mm)?;
        if self.tolerance_mm < MIN_TOLERANCE_MM || self.tolerance_mm >= self.scallop_height_mm {
            return Err(invalid(format!(
                "tolerance_mm {} outside [{MIN_TOLERANCE_MM}, scallop_height_mm {})",
                self.tolerance_mm, self.scallop_height_mm
            )));
        }
        in_range(
            "feed_rate_mm_min",
            self.feed_rate_mm_min,
            MIN_FEED_MM_MIN,
            MAX_FEED_MM_MIN,
        )?;
        if !(MIN_SPINDLE_RPM..=MAX_SPINDLE_RPM).contains(&self.spindle_rpm) {
            return Err(invalid(format!(
                "spindle_rpm {} outside {MIN_SPINDLE_RPM}..={MAX_SPINDLE_RPM}",
                self.spindle_rpm
            )));
        }
        Ok(())
    }
}

// --------------------------------------------------------------- validation

/// AssetDb URI prefix for an asset name.
pub fn bridge_uri_prefix(name: &str) -> String {
    format!("{URI_PREFIX}/{name}")
}

/// Rejects empty, over-long, path-like, reserved or non-portable names.
pub fn validate_name(name: &str) -> BridgeResult<()> {
    if name.is_empty() || name.len() > MAX_NAME_LEN {
        return Err(invalid(format!("name must be 1..={MAX_NAME_LEN} bytes")));
    }
    if name.contains("..") || name.contains('/') || name.contains('\\') {
        return Err(invalid(format!("name {name:?} must not contain a path")));
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(invalid(format!(
            "name {name:?} may only use ASCII letters, digits, '_' and '-'"
        )));
    }
    if name.starts_with('-') {
        return Err(invalid(format!("name {name:?} must not start with '-'")));
    }
    if WINDOWS_RESERVED.contains(&name.to_ascii_lowercase().as_str()) {
        return Err(invalid(format!("name {name:?} is a reserved device name")));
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

/// Rejects output paths with `..` components, control characters or
/// non-UTF-8 bytes, and strips trailing `/` and `/.` so the symlink guard
/// sees the directory itself.
pub fn validate_out_dir(out_dir: &Path) -> BridgeResult<PathBuf> {
    let Some(text) = out_dir.to_str() else {
        return Err(invalid("output directory must be valid UTF-8"));
    };
    if text.chars().any(char::is_control) {
        return Err(invalid("output directory contains control characters"));
    }
    if out_dir
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(invalid(format!(
            "output directory {text:?} must not contain '..'"
        )));
    }
    normalize_path(out_dir)
}

// ------------------------------------------------------------------ report

/// Elevation, slope and hillshade statistics of the DEM.
#[derive(Debug, Clone, PartialEq)]
pub struct ElevationSummary {
    pub ncols: usize,
    pub nrows: usize,
    pub cellsize_m: f64,
    pub xllcorner_m: f64,
    pub yllcorner_m: f64,
    pub min_elevation_m: f64,
    pub max_elevation_m: f64,
    pub mean_elevation_m: f64,
    pub min_slope_deg: f64,
    pub max_slope_deg: f64,
    pub mean_slope_deg: f64,
    pub min_hillshade: f64,
    pub max_hillshade: f64,
    pub mean_hillshade: f64,
    /// SHA-256 of the DEM exported as ESRI ASCII grid by `gis_core`.
    pub dem_ascii_sha256: String,
}

/// Millimetre model derived from the DEM.
#[derive(Debug, Clone, PartialEq)]
pub struct ReliefModel {
    pub scale_mm_per_m: f64,
    pub size_x_mm: f64,
    pub size_y_mm: f64,
    pub cell_mm: f64,
    /// Terrain height range in the model, `[base_thickness, base + relief]`.
    pub min_z_mm: f64,
    pub max_z_mm: f64,
    pub relief_mm: f64,
    /// Stock block top (`max_z + stock_allowance`).
    pub stock_top_mm: f64,
    pub vertex_count: usize,
    pub triangle_count: usize,
    /// Exact volume under the triangulated heightfield down to `z = 0`.
    pub terrain_volume_mm3: f64,
}

/// Topology and mass properties of a `brep_kernel` solid.
#[derive(Debug, Clone, PartialEq)]
pub struct SolidSummary {
    pub faces: usize,
    pub edges: usize,
    pub vertices: usize,
    pub volume_mm3: f64,
    pub surface_area_mm2: f64,
    pub bounds_min: [f64; 3],
    pub bounds_max: [f64; 3],
}

/// Motion and verification statistics of the generated toolpath.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolpathSummary {
    pub rapid_moves: usize,
    pub feed_moves: usize,
    pub gcode_lines: usize,
    /// Feed-move extents `[min_x, min_y, min_z, max_x, max_y, max_z]`.
    pub feed_extents_mm: [f64; 6],
    /// Lowest Z of any rapid move.
    pub min_rapid_z_mm: f64,
    pub safe_z_mm: f64,
    pub cut_length_mm: f64,
    pub rapid_length_mm: f64,
    pub estimated_cut_minutes: f64,
    pub backplot_cut_moves: usize,
    pub backplot_contact_moves: usize,
    pub backplot_samples: usize,
    pub backplot_gouges: usize,
    pub backplot_rapid_crashes: usize,
    pub max_surface_error_mm: f64,
    pub min_tip_z_mm: f64,
}

/// One published artifact.
#[derive(Debug, Clone, PartialEq)]
pub struct GisCamArtifact {
    pub role: &'static str,
    pub file: String,
    pub uri: String,
    pub path: PathBuf,
    pub asset_id: AssetId,
    pub kind: AssetKind,
    pub sha256: String,
    pub byte_len: usize,
}

/// Result of a successful bridge run.
#[derive(Debug, Clone, PartialEq)]
pub struct GisCamBridgeReport {
    pub name: String,
    pub out_dir: PathBuf,
    pub elevation: ElevationSummary,
    pub model: ReliefModel,
    pub stock_solid: SolidSummary,
    pub envelope_solid: SolidSummary,
    pub toolpath: ToolpathSummary,
    pub gcode: String,
    pub elevation_json: String,
    pub toolpath_json: String,
    pub manifest_json: String,
    pub artifacts: Vec<GisCamArtifact>,
}

impl GisCamBridgeReport {
    /// The artifact published under `role`, if any.
    pub fn artifact(&self, role: &str) -> Option<&GisCamArtifact> {
        self.artifacts.iter().find(|a| a.role == role)
    }
}

// ------------------------------------------------------------------- terrain

fn generate_elevations(spec: &GisCamBridgeSpec) -> BridgeResult<Vec<f64>> {
    let data = match &spec.source {
        TerrainSource::Explicit { elevations_m } => elevations_m.clone(),
        TerrainSource::Procedural {
            base_elevation_m,
            slope_x,
            slope_y,
            hills,
        } => {
            let (nc, nr, cs) = (spec.ncols, spec.nrows, spec.cellsize_m);
            let mut out = Vec::with_capacity(spec.cell_count());
            for row in 0..nr {
                for col in 0..nc {
                    // Offsets of the cell centre from the lower-left corner.
                    let dx = (col as f64 + 0.5) * cs;
                    let dy = ((nr - 1 - row) as f64 + 0.5) * cs;
                    let u = (col as f64 + 0.5) / nc as f64;
                    let v = ((nr - 1 - row) as f64 + 0.5) / nr as f64;
                    let mut z = base_elevation_m + slope_x * dx + slope_y * dy;
                    for h in hills {
                        let d2 = (u - h.center_x_frac).powi(2) + (v - h.center_y_frac).powi(2);
                        z += h.amplitude_m * (-d2 / (2.0 * h.radius_frac * h.radius_frac)).exp();
                    }
                    out.push(z);
                }
            }
            out
        }
    };
    for (i, &z) in data.iter().enumerate() {
        if !z.is_finite() || z.abs() > MAX_ABS_ELEVATION_M {
            return Err(invalid(format!(
                "generated elevation {z} at cell {i} outside +-{MAX_ABS_ELEVATION_M} m"
            )));
        }
    }
    Ok(data)
}

fn build_dem(spec: &GisCamBridgeSpec) -> BridgeResult<DemGrid> {
    let data = generate_elevations(spec)?;
    let dem = DemGrid {
        ncols: spec.ncols,
        nrows: spec.nrows,
        xllcorner: spec.xllcorner_m,
        yllcorner: spec.yllcorner_m,
        cellsize: spec.cellsize_m,
        nodata: NODATA,
        data,
    };
    // The bilinear sampler must reproduce every stored cell at its centre.
    for row in 0..dem.nrows {
        for col in 0..dem.ncols {
            let stored = dem
                .elev_at(col, row)
                .ok_or_else(|| terrain_err(format!("cell ({col}, {row}) has no elevation")))?;
            let (x, y) = cell_center(&dem, col, row);
            let sampled = dem.sample_bilinear(x, y).ok_or_else(|| {
                terrain_err(format!("bilinear sample failed at cell ({col}, {row})"))
            })?;
            if (sampled - stored).abs() > 1e-9 * stored.abs().max(1.0) {
                return Err(terrain_err(format!(
                    "bilinear sample {sampled} at cell ({col}, {row}) differs from {stored}"
                )));
            }
        }
    }
    Ok(dem)
}

fn cell_center(dem: &DemGrid, col: usize, row: usize) -> (f64, f64) {
    (
        dem.xllcorner + (col as f64 + 0.5) * dem.cellsize,
        dem.yllcorner + ((dem.nrows - 1 - row) as f64 + 0.5) * dem.cellsize,
    )
}

fn summarize_elevation(spec: &GisCamBridgeSpec, dem: &DemGrid) -> BridgeResult<ElevationSummary> {
    let n = dem.data.len() as f64;
    let (mut lo, mut hi, mut sum) = (f64::INFINITY, f64::NEG_INFINITY, 0.0);
    for &z in &dem.data {
        lo = lo.min(z);
        hi = hi.max(z);
        sum += z;
    }

    let (mut slo, mut shi, mut ssum) = (f64::INFINITY, f64::NEG_INFINITY, 0.0);
    for row in 0..dem.nrows {
        for col in 0..dem.ncols {
            let (x, y) = cell_center(dem, col, row);
            let (slope, _aspect) = dem
                .slope_aspect_rad(x, y)
                .ok_or_else(|| terrain_err(format!("slope undefined at cell ({col}, {row})")))?;
            let deg = slope.to_degrees();
            if !deg.is_finite() || !(0.0..=90.0).contains(&deg) {
                return Err(terrain_err(format!(
                    "slope {deg} deg at cell ({col}, {row}) out of range"
                )));
            }
            slo = slo.min(deg);
            shi = shi.max(deg);
            ssum += deg;
        }
    }

    let shade = compute_hillshade(dem, spec.hillshade).map_err(terrain_err)?;
    let (mut hlo, mut hhi, mut hsum) = (f64::INFINITY, f64::NEG_INFINITY, 0.0);
    for (i, s) in shade.iter().enumerate() {
        let s = s.ok_or_else(|| terrain_err(format!("hillshade undefined at cell {i}")))?;
        if !(0.0..=1.0).contains(&s) {
            return Err(terrain_err(format!(
                "hillshade {s} at cell {i} outside [0, 1]"
            )));
        }
        hlo = hlo.min(s);
        hhi = hhi.max(s);
        hsum += s;
    }

    Ok(ElevationSummary {
        ncols: dem.ncols,
        nrows: dem.nrows,
        cellsize_m: dem.cellsize,
        xllcorner_m: dem.xllcorner,
        yllcorner_m: dem.yllcorner,
        min_elevation_m: lo,
        max_elevation_m: hi,
        mean_elevation_m: sum / n,
        min_slope_deg: slo,
        max_slope_deg: shi,
        mean_slope_deg: ssum / n,
        min_hillshade: hlo,
        max_hillshade: hhi,
        mean_hillshade: hsum / n,
        dem_ascii_sha256: sha256_hex(dem.to_ascii_grid().as_bytes()),
    })
}

// --------------------------------------------------------------- heightfield

struct Heightfield {
    model: ReliefModel,
    mesh: SurfaceMesh,
    /// Per-column maximum model height, west to east.
    column_max_z: Vec<f64>,
}

fn build_heightfield(
    spec: &GisCamBridgeSpec,
    dem: &DemGrid,
    elev: &ElevationSummary,
) -> BridgeResult<Heightfield> {
    let scale = spec.scale_mm_per_m();
    let cell_mm = spec.cellsize_m * scale;
    let z_scale = scale * spec.vertical_exaggeration;
    let relief_mm = (elev.max_elevation_m - elev.min_elevation_m) * z_scale;
    if !relief_mm.is_finite() || relief_mm > MAX_RELIEF_MM {
        return Err(invalid(format!(
            "scaled relief {relief_mm} mm exceeds {MAX_RELIEF_MM} mm; lower the vertical \
             exaggeration or model size"
        )));
    }
    let (nc, nr) = (dem.ncols, dem.nrows);
    let size_x = (nc - 1) as f64 * cell_mm;
    let size_y = (nr - 1) as f64 * cell_mm;
    let z_of = |col: usize, row: usize| -> BridgeResult<f64> {
        let e = dem
            .elev_at(col, row)
            .ok_or_else(|| terrain_err(format!("cell ({col}, {row}) has no elevation")))?;
        Ok(spec.base_thickness_mm + (e - elev.min_elevation_m) * z_scale)
    };

    // Vertex (i, j): i = column (west -> east), j = model row (south -> north).
    let mut vertices = Vec::with_capacity(nc * nr);
    let mut column_max_z = vec![f64::NEG_INFINITY; nc];
    for j in 0..nr {
        let row = nr - 1 - j;
        for (i, col_max) in column_max_z.iter_mut().enumerate() {
            let z = z_of(i, row)?;
            *col_max = col_max.max(z);
            vertices.push([i as f64 * cell_mm, j as f64 * cell_mm, z]);
        }
    }
    let w = nc as u32;
    let mut triangles = Vec::with_capacity(2 * (nc - 1) * (nr - 1));
    for j in 0..(nr - 1) as u32 {
        for i in 0..(nc - 1) as u32 {
            let v00 = j * w + i;
            let v10 = v00 + 1;
            let v01 = v00 + w;
            let v11 = v01 + 1;
            triangles.push([v00, v10, v11]);
            triangles.push([v00, v11, v01]);
        }
    }
    // Exact volume under the triangulated surface: projected area x mean height.
    let tri_area = 0.5 * cell_mm * cell_mm;
    let terrain_volume_mm3 = triangles
        .iter()
        .map(|t| {
            let zs: f64 = t.iter().map(|&k| vertices[k as usize][2]).sum();
            tri_area * zs / 3.0
        })
        .sum();
    let (min_z, max_z) = vertices
        .iter()
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), v| {
            (lo.min(v[2]), hi.max(v[2]))
        });
    let vertex_count = vertices.len();
    let triangle_count = triangles.len();
    let mesh = SurfaceMesh::new(vertices, triangles).map_err(cam_err("surface mesh"))?;

    Ok(Heightfield {
        model: ReliefModel {
            scale_mm_per_m: scale,
            size_x_mm: size_x,
            size_y_mm: size_y,
            cell_mm,
            min_z_mm: min_z,
            max_z_mm: max_z,
            relief_mm: max_z - min_z,
            stock_top_mm: max_z + spec.stock_allowance_mm,
            vertex_count,
            triangle_count,
            terrain_volume_mm3,
        },
        mesh,
        column_max_z,
    })
}

// --------------------------------------------------------------------- B-rep

fn brep_config() -> BridgeResult<BrepConfig> {
    BrepConfig::from_limits(BrepLimits {
        max_input_bytes: 4_194_304,
        max_output_bytes: 16_777_216,
        max_entities: 65_536,
        max_faces: 4_096,
        max_edges: 16_384,
        max_vertices: 16_384,
        max_nurbs_degree: 12,
        max_nurbs_poles: 256,
        coord_abs_max_mm: 1.0e6,
        length_min_mm: 1.0e-4,
        length_max_mm: 1.0e5,
        radius_min_mm: 1.0e-3,
        radius_max_mm: 1.0e4,
        weight_min: 1.0e-6,
        weight_max: 1.0e6,
        length_tol_mm: 1.0e-5,
        normal_tol: 1.0e-6,
        volume_abs_tol_mm3: 1.0e-4,
        volume_rel_tol: 1.0e-8,
        area_abs_tol_mm2: 1.0e-4,
        area_rel_tol: 1.0e-8,
        seed: 2026_1221,
    })
    .map_err(brep_err("config"))
}

fn summarize_solid(solid: &Solid, stage: &'static str) -> BridgeResult<SolidSummary> {
    let mass = solid.mass_properties().map_err(brep_err(stage))?;
    let bounds = solid.bounds().map_err(brep_err(stage))?;
    Ok(SolidSummary {
        faces: solid.faces().len(),
        edges: solid.edges().len(),
        vertices: solid.vertices().len(),
        volume_mm3: mass.volume_mm3,
        surface_area_mm2: mass.surface_area_mm2,
        bounds_min: bounds.min,
        bounds_max: bounds.max,
    })
}

fn close(a: f64, b: f64, abs_tol: f64) -> bool {
    (a - b).abs() <= abs_tol.max(VOLUME_REL_TOL * a.abs().max(b.abs()))
}

fn check_bounds(what: &str, s: &SolidSummary, min: [f64; 3], max: [f64; 3]) -> BridgeResult<()> {
    for k in 0..3 {
        if !close(s.bounds_min[k], min[k], BOUNDS_TOL_MM)
            || !close(s.bounds_max[k], max[k], BOUNDS_TOL_MM)
        {
            return Err(GisCamBridgeError::Brep(format!(
                "{what} bounds {:?}..{:?} differ from {min:?}..{max:?}",
                s.bounds_min, s.bounds_max
            )));
        }
    }
    Ok(())
}

/// Drops interior profile points that are collinear with their neighbours.
fn simplify_profile(pts: Vec<[f64; 2]>) -> Vec<[f64; 2]> {
    let n = pts.len();
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let a = pts[(i + n - 1) % n];
        let b = pts[i];
        let c = pts[(i + 1) % n];
        let cross = (b[0] - a[0]) * (c[1] - b[1]) - (b[1] - a[1]) * (c[0] - b[0]);
        let scale = (b[0] - a[0]).hypot(b[1] - a[1]) * (c[0] - b[0]).hypot(c[1] - b[1]);
        if cross.abs() > 1e-12 * scale.max(1e-30) {
            out.push(b);
        }
    }
    out
}

fn build_solids(hf: &Heightfield) -> BridgeResult<(SolidSummary, SolidSummary)> {
    let cfg = brep_config()?;
    let m = &hf.model;

    let stock = Solid::box_mm(m.size_x_mm, m.size_y_mm, m.stock_top_mm, &cfg)
        .map_err(brep_err("stock block"))?;
    stock
        .validate(&cfg)
        .map_err(brep_err("stock block validate"))?;
    let stock_sum = summarize_solid(&stock, "stock block")?;
    let stock_volume = m.size_x_mm * m.size_y_mm * m.stock_top_mm;
    if stock_sum.faces != 6 || stock_sum.vertices != 8 {
        return Err(GisCamBridgeError::Brep(format!(
            "stock block has {} faces / {} vertices, expected 6 / 8",
            stock_sum.faces, stock_sum.vertices
        )));
    }
    if !close(stock_sum.volume_mm3, stock_volume, 1e-6) {
        return Err(GisCamBridgeError::Brep(format!(
            "stock block volume {} differs from {stock_volume}",
            stock_sum.volume_mm3
        )));
    }
    check_bounds(
        "stock block",
        &stock_sum,
        [0.0, 0.0, 0.0],
        [m.size_x_mm, m.size_y_mm, m.stock_top_mm],
    )?;

    // Relief envelope: per-column maximum profile in the XZ plane (u = x,
    // v = z), counter-clockwise, extruded along +Y (the XZ frame normal is -Y).
    let nc = hf.column_max_z.len();
    let mut profile = vec![[0.0, 0.0], [m.size_x_mm, 0.0]];
    for i in (0..nc).rev() {
        profile.push([i as f64 * m.cell_mm, hf.column_max_z[i]]);
    }
    let profile = simplify_profile(profile);
    let envelope =
        Solid::extrude_profile_on_plane(SketchPlaneFrame::xz(), &profile, m.size_y_mm, -1, 1, &cfg)
            .map_err(brep_err("relief envelope"))?;
    envelope
        .validate(&cfg)
        .map_err(brep_err("relief envelope validate"))?;
    let env_sum = summarize_solid(&envelope, "relief envelope")?;
    // Trapezoid rule over the piecewise-linear column profile.
    let profile_area: f64 = hf
        .column_max_z
        .windows(2)
        .map(|w| 0.5 * (w[0] + w[1]) * m.cell_mm)
        .sum();
    let env_volume = profile_area * m.size_y_mm;
    if !close(env_sum.volume_mm3, env_volume, 1e-6) {
        return Err(GisCamBridgeError::Brep(format!(
            "relief envelope volume {} differs from {env_volume}",
            env_sum.volume_mm3
        )));
    }
    check_bounds(
        "relief envelope",
        &env_sum,
        [0.0, 0.0, 0.0],
        [m.size_x_mm, m.size_y_mm, m.max_z_mm],
    )?;
    let vol_tol = 1e-9 * stock_volume;
    if m.terrain_volume_mm3 > env_sum.volume_mm3 + vol_tol
        || env_sum.volume_mm3 > stock_sum.volume_mm3 + vol_tol
    {
        return Err(GisCamBridgeError::Brep(format!(
            "volume ordering terrain {} <= envelope {} <= stock {} violated",
            m.terrain_volume_mm3, env_sum.volume_mm3, stock_sum.volume_mm3
        )));
    }
    Ok((stock_sum, env_sum))
}

// ----------------------------------------------------------------------- CAM

struct CamOutput {
    gcode: String,
    summary: ToolpathSummary,
}

fn dist3(a: [f64; 3], b: [f64; 3]) -> f64 {
    ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2) + (b[2] - a[2]).powi(2)).sqrt()
}

fn generate_cam(spec: &GisCamBridgeSpec, hf: &Heightfield) -> BridgeResult<CamOutput> {
    let m = &hf.model;
    let stock = StockSpec::new(0.0, m.size_x_mm, 0.0, m.size_y_mm, m.stock_top_mm, 0.0)
        .map_err(cam_err("stock"))?;
    let tool = ToolSpec::ball_nose(1, spec.tool_diameter_mm, m.stock_top_mm + SAFE_CLEARANCE_MM)
        .map_err(cam_err("tool"))?;
    let safe_z = m.stock_top_mm + SAFE_CLEARANCE_MM;
    let params = CuttingParams {
        stepover_mm: 0.5 * spec.tool_diameter_mm,
        stepdown_mm: 0.5 * spec.tool_diameter_mm,
        safe_z_mm: safe_z,
        feed_xy_mm_min: spec.feed_rate_mm_min,
        feed_z_mm_min: spec.feed_rate_mm_min / 3.0,
        spindle_rpm: spec.spindle_rpm,
        lead_in_radius_mm: 0.0,
    };
    let ops = [Operation::Surface3Axis {
        mesh: hf.mesh.clone(),
        strategy: spec.strategy,
        scallop_height_mm: spec.scallop_height_mm,
        tolerance_mm: spec.tolerance_mm,
    }];
    let toolpath = generate_toolpath(&stock, &tool, &params, &ops).map_err(cam_err("toolpath"))?;
    let gcode = export_gcode_rs274(&toolpath).map_err(cam_err("G-code export"))?;
    let parsed = parse_gcode_rs274(&gcode).map_err(cam_err("G-code parse"))?;
    if !parsed.metric_mm || !parsed.absolute_mode || !parsed.has_program_end {
        return Err(GisCamBridgeError::Cam(
            "G-code must be metric, absolute and terminated".into(),
        ));
    }
    if parsed.spindle_rpm != Some(spec.spindle_rpm) {
        return Err(GisCamBridgeError::Cam(format!(
            "unexpected spindle speed {:?}",
            parsed.spindle_rpm
        )));
    }

    let mut ext = [
        f64::INFINITY,
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    ];
    let (mut rapid_moves, mut feed_moves) = (0usize, 0usize);
    let (mut cut_len, mut rapid_len, mut minutes) = (0.0, 0.0, 0.0);
    let mut min_rapid_z = f64::INFINITY;
    let mut cur: Option<[f64; 3]> = None;
    for mv in &parsed.moves {
        match *mv {
            ToolMove::Rapid { x, y, z } => {
                let p = [x, y, z];
                if let Some(c) = cur {
                    rapid_len += dist3(c, p);
                }
                min_rapid_z = min_rapid_z.min(z);
                rapid_moves += 1;
                cur = Some(p);
            }
            ToolMove::Linear { x, y, z, feed } => {
                let p = [x, y, z];
                let c = cur.ok_or_else(|| {
                    GisCamBridgeError::Cam("feed move before any positioning".into())
                })?;
                if !(feed.is_finite() && feed > 0.0) {
                    return Err(GisCamBridgeError::Cam(format!("invalid feed {feed}")));
                }
                let len = dist3(c, p);
                cut_len += len;
                minutes += len / feed;
                for k in 0..3 {
                    ext[k] = ext[k].min(p[k]);
                    ext[k + 3] = ext[k + 3].max(p[k]);
                }
                feed_moves += 1;
                cur = Some(p);
            }
            ToolMove::SpindleOn { .. } | ToolMove::SpindleOff | ToolMove::ProgramEnd => {}
            ref other => {
                return Err(GisCamBridgeError::Cam(format!(
                    "unexpected motion {other:?} in a 3-axis surfacing program"
                )));
            }
        }
    }
    if rapid_moves == 0 || feed_moves == 0 {
        return Err(GisCamBridgeError::Cam(
            "G-code has no rapid or feed motion".into(),
        ));
    }
    // Bound invariants: the ball centre stays over the model footprint, its
    // tip never dips below the lowest terrain point, never rises above the
    // safe plane, and rapids never go below the stock top.
    let t = BOUNDS_TOL_MM;
    if ext[0] < -t || ext[1] < -t || ext[3] > m.size_x_mm + t || ext[4] > m.size_y_mm + t {
        return Err(GisCamBridgeError::Cam(format!(
            "feed XY extents {ext:?} leave the {} x {} mm model footprint",
            m.size_x_mm, m.size_y_mm
        )));
    }
    if ext[2] < m.min_z_mm - GOUGE_TOL_MM || ext[5] > safe_z + t {
        return Err(GisCamBridgeError::Cam(format!(
            "feed Z extents [{}, {}] outside [{}, {safe_z}]",
            ext[2], ext[5], m.min_z_mm
        )));
    }
    if min_rapid_z < m.stock_top_mm - t {
        return Err(GisCamBridgeError::Cam(format!(
            "rapid move at Z {min_rapid_z} below the stock top {}",
            m.stock_top_mm
        )));
    }

    let area = m.size_x_mm * m.size_y_mm;
    let cell_mm = (area / MAX_BACKPLOT_CELLS).sqrt().max(0.25);
    let cfg = SurfaceBackplotConfig {
        cell_mm,
        sample_step_mm: 0.1,
        gouge_tol_mm: GOUGE_TOL_MM,
        max_surface_error_mm: (2.0 * spec.tolerance_mm).max(0.02),
    };
    let rep = simulate_and_verify_surface_gcode(&gcode, &stock, &tool, &hf.mesh, &cfg)
        .map_err(cam_err("surface backplot"))?;

    Ok(CamOutput {
        summary: ToolpathSummary {
            rapid_moves,
            feed_moves,
            gcode_lines: parsed.line_count,
            feed_extents_mm: ext,
            min_rapid_z_mm: min_rapid_z,
            safe_z_mm: safe_z,
            cut_length_mm: cut_len,
            rapid_length_mm: rapid_len,
            estimated_cut_minutes: minutes,
            backplot_cut_moves: rep.cut_move_count,
            backplot_contact_moves: rep.contact_move_count,
            backplot_samples: rep.samples_checked,
            backplot_gouges: rep.gouge_count,
            backplot_rapid_crashes: rep.rapid_crash_count,
            max_surface_error_mm: rep.max_surface_error_mm,
            min_tip_z_mm: rep.min_tip_z_mm,
        },
        gcode,
    })
}

// ----------------------------------------------------------------- JSON

fn fixed(v: f64) -> String {
    if v.is_finite() {
        let s = format!("{v:.6}");
        if s.trim_start_matches('-')
            .bytes()
            .all(|b| b == b'0' || b == b'.')
        {
            s.trim_start_matches('-').to_string()
        } else {
            s
        }
    } else {
        "null".to_string()
    }
}

fn vec_json(v: &[f64]) -> String {
    let parts: Vec<String> = v.iter().map(|&x| fixed(x)).collect();
    format!("[{}]", parts.join(", "))
}

fn solid_json(s: &SolidSummary) -> String {
    format!(
        "{{\"faces\": {}, \"edges\": {}, \"vertices\": {}, \"volume_mm3\": {}, \"surface_area_mm2\": {}, \"bounds_min_mm\": {}, \"bounds_max_mm\": {}}}",
        s.faces,
        s.edges,
        s.vertices,
        fixed(s.volume_mm3),
        fixed(s.surface_area_mm2),
        vec_json(&s.bounds_min),
        vec_json(&s.bounds_max)
    )
}

fn strategy_str(s: SurfaceStrategy) -> &'static str {
    match s {
        SurfaceStrategy::ParallelRaster => "parallel_raster",
        SurfaceStrategy::Waterline => "waterline",
    }
}

fn elevation_json(
    spec: &GisCamBridgeSpec,
    e: &ElevationSummary,
    m: &ReliefModel,
    stock: &SolidSummary,
    envelope: &SolidSummary,
) -> String {
    let source = match &spec.source {
        TerrainSource::Procedural { hills, .. } => {
            format!("{{\"kind\": \"procedural\", \"hills\": {}}}", hills.len())
        }
        TerrainSource::Explicit { .. } => "{\"kind\": \"explicit\"}".to_string(),
    };
    let mut o = String::from("{\n");
    let _ = writeln!(o, "  \"schema\": {},", json_quoted(MANIFEST_SCHEMA));
    let _ = writeln!(o, "  \"kind\": \"elevation_summary\",");
    let _ = writeln!(o, "  \"name\": {},", json_quoted(&spec.name));
    let _ = writeln!(o, "  \"source\": {source},");
    let _ = writeln!(
        o,
        "  \"grid\": {{\"ncols\": {}, \"nrows\": {}, \"cellsize_m\": {}, \"xllcorner_m\": {}, \"yllcorner_m\": {}, \"dem_ascii_sha256\": {}}},",
        e.ncols,
        e.nrows,
        fixed(e.cellsize_m),
        fixed(e.xllcorner_m),
        fixed(e.yllcorner_m),
        json_quoted(&e.dem_ascii_sha256)
    );
    let _ = writeln!(
        o,
        "  \"elevation_m\": {{\"min\": {}, \"max\": {}, \"mean\": {}, \"range\": {}}},",
        fixed(e.min_elevation_m),
        fixed(e.max_elevation_m),
        fixed(e.mean_elevation_m),
        fixed(e.max_elevation_m - e.min_elevation_m)
    );
    let _ = writeln!(
        o,
        "  \"slope_deg\": {{\"min\": {}, \"max\": {}, \"mean\": {}}},",
        fixed(e.min_slope_deg),
        fixed(e.max_slope_deg),
        fixed(e.mean_slope_deg)
    );
    let _ = writeln!(
        o,
        "  \"hillshade\": {{\"azimuth_deg\": {}, \"altitude_deg\": {}, \"z_factor\": {}, \"min\": {}, \"max\": {}, \"mean\": {}}},",
        fixed(spec.hillshade.azimuth_deg),
        fixed(spec.hillshade.altitude_deg),
        fixed(spec.hillshade.z_factor),
        fixed(e.min_hillshade),
        fixed(e.max_hillshade),
        fixed(e.mean_hillshade)
    );
    let _ = writeln!(
        o,
        "  \"model\": {{\"scale_mm_per_m\": {}, \"size_x_mm\": {}, \"size_y_mm\": {}, \"cell_mm\": {}, \"vertical_exaggeration\": {}, \"base_thickness_mm\": {}, \"min_z_mm\": {}, \"max_z_mm\": {}, \"relief_mm\": {}, \"stock_top_mm\": {}, \"vertices\": {}, \"triangles\": {}, \"terrain_volume_mm3\": {}}},",
        fixed(m.scale_mm_per_m),
        fixed(m.size_x_mm),
        fixed(m.size_y_mm),
        fixed(m.cell_mm),
        fixed(spec.vertical_exaggeration),
        fixed(spec.base_thickness_mm),
        fixed(m.min_z_mm),
        fixed(m.max_z_mm),
        fixed(m.relief_mm),
        fixed(m.stock_top_mm),
        m.vertex_count,
        m.triangle_count,
        fixed(m.terrain_volume_mm3)
    );
    let _ = writeln!(o, "  \"stock_solid\": {},", solid_json(stock));
    let _ = writeln!(o, "  \"relief_envelope_solid\": {},", solid_json(envelope));
    let _ = writeln!(
        o,
        "  \"ideal_removed_volume_mm3\": {}",
        fixed(stock.volume_mm3 - m.terrain_volume_mm3)
    );
    o.push_str("}\n");
    o
}

fn toolpath_json(
    spec: &GisCamBridgeSpec,
    t: &ToolpathSummary,
    gcode_file: &str,
    gcode_sha: &str,
) -> String {
    let mut o = String::from("{\n");
    let _ = writeln!(o, "  \"schema\": {},", json_quoted(MANIFEST_SCHEMA));
    let _ = writeln!(o, "  \"kind\": \"toolpath_summary\",");
    let _ = writeln!(o, "  \"name\": {},", json_quoted(&spec.name));
    let _ = writeln!(
        o,
        "  \"tool\": {{\"profile\": \"ball_nose\", \"diameter_mm\": {}, \"spindle_rpm\": {}, \"feed_mm_min\": {}}},",
        fixed(spec.tool_diameter_mm),
        spec.spindle_rpm,
        fixed(spec.feed_rate_mm_min)
    );
    let _ = writeln!(
        o,
        "  \"operation\": {{\"type\": \"surface_3axis\", \"strategy\": {}, \"scallop_height_mm\": {}, \"tolerance_mm\": {}, \"safe_z_mm\": {}}},",
        json_quoted(strategy_str(spec.strategy)),
        fixed(spec.scallop_height_mm),
        fixed(spec.tolerance_mm),
        fixed(t.safe_z_mm)
    );
    let _ = writeln!(
        o,
        "  \"gcode\": {{\"file\": {}, \"sha256\": {}, \"lines\": {}}},",
        json_quoted(gcode_file),
        json_quoted(gcode_sha),
        t.gcode_lines
    );
    let _ = writeln!(
        o,
        "  \"motion\": {{\"rapid_moves\": {}, \"feed_moves\": {}, \"cut_length_mm\": {}, \"rapid_length_mm\": {}, \"estimated_cut_minutes\": {}, \"min_rapid_z_mm\": {}, \"feed_extents_mm\": {}}},",
        t.rapid_moves,
        t.feed_moves,
        fixed(t.cut_length_mm),
        fixed(t.rapid_length_mm),
        fixed(t.estimated_cut_minutes),
        fixed(t.min_rapid_z_mm),
        vec_json(&t.feed_extents_mm)
    );
    let _ = writeln!(
        o,
        "  \"backplot\": {{\"cut_moves\": {}, \"contact_moves\": {}, \"samples\": {}, \"gouges\": {}, \"rapid_crashes\": {}, \"max_surface_error_mm\": {}, \"min_tip_z_mm\": {}}}",
        t.backplot_cut_moves,
        t.backplot_contact_moves,
        t.backplot_samples,
        t.backplot_gouges,
        t.backplot_rapid_crashes,
        fixed(t.max_surface_error_mm),
        fixed(t.min_tip_z_mm)
    );
    o.push_str("}\n");
    o
}

fn manifest_json(
    spec: &GisCamBridgeSpec,
    entries: &[(&'static str, String, AssetKind, Vec<u8>)],
) -> String {
    let rows: Vec<String> = entries
        .iter()
        .map(|(role, file, kind, bytes)| {
            format!(
                "{{\"role\": {}, \"file\": {}, \"kind\": {}, \"bytes\": {}, \"sha256\": {}}}",
                json_quoted(role),
                json_quoted(file),
                json_quoted(kind.as_str()),
                bytes.len(),
                json_quoted(&sha256_hex(bytes))
            )
        })
        .collect();
    let mut o = String::from("{\n");
    let _ = writeln!(o, "  \"schema\": {},", json_quoted(MANIFEST_SCHEMA));
    let _ = writeln!(o, "  \"kind\": \"manifest\",");
    let _ = writeln!(o, "  \"name\": {},", json_quoted(&spec.name));
    let _ = writeln!(
        o,
        "  \"uri_prefix\": {},",
        json_quoted(&bridge_uri_prefix(&spec.name))
    );
    let _ = writeln!(o, "  \"artifacts\": [\n    {}\n  ]", rows.join(",\n    "));
    o.push_str("}\n");
    o
}

// ------------------------------------------------------------ artifact I/O

fn io_err(path: &Path, e: std::io::Error) -> GisCamBridgeError {
    GisCamBridgeError::Io {
        path: path.display().to_string(),
        message: e.to_string(),
    }
}

fn io_msg(path: &Path, message: &str) -> GisCamBridgeError {
    GisCamBridgeError::Io {
        path: path.display().to_string(),
        message: message.to_string(),
    }
}

/// Rebuilds `path` from its components, dropping trailing `/` and `/.`.
///
/// POSIX resolves a trailing `/` or `/.` through a final symlink, so
/// `lstat("link/")` reports the target directory; every path checked for
/// symlinks goes through here first. An empty result is refused.
fn normalize_path(path: &Path) -> BridgeResult<PathBuf> {
    let normalized: PathBuf = path.components().collect();
    if normalized.as_os_str().is_empty() {
        return Err(io_msg(path, "empty path"));
    }
    Ok(normalized)
}

/// `symlink_metadata` of `path` without following links, `None` if absent.
fn lstat(path: &Path) -> BridgeResult<Option<std::fs::Metadata>> {
    let path = normalize_path(path)?;
    match std::fs::symlink_metadata(&path) {
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_err(&path, e)),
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

/// Creates `dir` and any missing parents one level at a time. Every existing
/// ancestor (up to the filesystem root) and every created component must be
/// a real directory, not a symbolic link.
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

/// Creates a fresh, uniquely named staging directory inside `out_dir`.
fn create_staging_dir(out_dir: &Path, name: &str) -> BridgeResult<PathBuf> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    for _ in 0..64 {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = out_dir.join(format!(".{name}.staging-{pid}-{n}"));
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

fn require_real_ancestors(dir: &Path) -> BridgeResult<()> {
    let mut prefix = PathBuf::new();
    for component in dir.components() {
        prefix.push(component);
        if matches!(component, Component::Prefix(_)) {
            continue;
        }
        let meta = lstat(&prefix)?.ok_or_else(|| io_msg(&prefix, "directory disappeared"))?;
        require_real_dir(&prefix, &meta)?;
    }
    Ok(())
}

/// The stage can also contain an un-restored original, or a file deposited
/// independently during publication. Clean up only entries we still own.
#[derive(Default)]
struct StageCleanup {
    files: BTreeMap<PathBuf, std::fs::Metadata>,
    previous: bool,
    retain: bool,
}

impl StageCleanup {
    fn check_file(&self, path: &Path) -> BridgeResult<&std::fs::Metadata> {
        let changed = || io_msg(path, "staging file missing or changed");
        let ours = self.files.get(path).ok_or_else(changed)?;
        let current = lstat(path)?.ok_or_else(changed)?;
        if !Self::same_file(ours, &current) {
            return Err(changed());
        }
        Ok(ours)
    }

    fn same_object(ours: &std::fs::Metadata, current: &std::fs::Metadata) -> bool {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            ours.dev() == current.dev() && ours.ino() == current.ino()
        }
        #[cfg(not(unix))]
        {
            ours.created().ok() == current.created().ok()
        }
    }

    fn same_file(ours: &std::fs::Metadata, current: &std::fs::Metadata) -> bool {
        current.is_file()
            && Self::same_object(ours, current)
            && ours.len() == current.len()
            && ours.modified().ok() == current.modified().ok()
    }

    fn rename_tracked(
        source: &Path,
        target: &Path,
        expected: &std::fs::Metadata,
    ) -> std::io::Result<std::fs::Metadata> {
        // NTFS can give a renamed file the creation time of a recent
        // occupant. Capture the new identity from the same open object,
        // not from a path which could already have changed hands.
        #[cfg(windows)]
        let handle = {
            use std::os::windows::fs::OpenOptionsExt;
            let file = std::fs::OpenOptions::new().access_mode(0).open(source)?;
            if !Self::same_file(expected, &file.metadata()?) {
                return Err(std::io::Error::other("file changed before rename"));
            }
            file
        };
        std::fs::rename(source, target)?;
        // Never turn a completed move into an unrecorded failure. If the
        // refresh fails, retain the pre-move snapshot for strict checks.
        #[cfg(windows)]
        if let Ok(after) = handle.metadata() {
            return Ok(after);
        }
        Ok(expected.clone())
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
    // A path lookup after close alone might adopt another writer's file.
    // Compare against the open handle, then track the final timestamp.
    let owned = f.metadata().map_err(|e| io_err(path, e))?;
    drop(f);
    let meta = lstat(path)?.ok_or_else(|| io_msg(path, "staged file disappeared"))?;
    if !meta.is_file() || !StageCleanup::same_object(&owned, &meta) || owned.len() != meta.len() {
        return Err(io_msg(path, "staged file changed during write"));
    }
    cleanup.files.insert(path.to_owned(), meta);
    written.map_err(|e| io_err(path, e))
}

/// Writes `files` into `job_dir` (= `out_dir/<name>`) all-or-nothing.
///
/// Symlinks are refused on `out_dir`, its ancestors, the job directory and
/// every artifact target. Files are staged in a private directory; a fresh
/// job directory is renamed into place in one step, while an existing one has
/// each target swapped in by rename with the previous file kept as a backup,
/// so any failure restores it exactly.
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
        if let Err(GisCamBridgeError::Io { message, .. }) = &mut result {
            message.push_str(&format!(" (cleanup failed: {error})"));
        } else {
            // The files are committed. A warning must not prevent DB adoption,
            // even if the diagnostic stream itself is unavailable.
            use std::io::Write as _;
            let _ = writeln!(
                std::io::stderr().lock(),
                "Relief published, cleanup failed: {error}"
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
    for (file, bytes) in files {
        #[cfg(test)]
        if files.last().is_some_and(|(last, _)| last == file) {
            rollback_tests::before_last_write(&staging.join(file));
        }
        require_real_ancestors(staging)?;
        write_new_file(&staging.join(file), bytes, cleanup)?;
    }
    if !job_exists {
        require_real_ancestors(staging)?;
        let entries = std::fs::read_dir(staging).map_err(|e| io_err(staging, e))?;
        for item in entries {
            let path = item.map_err(|e| io_err(staging, e))?.path();
            if !cleanup.files.contains_key(&path) {
                return Err(io_msg(&path, "unexpected entry in staging directory"));
            }
        }
        for path in cleanup.files.keys() {
            cleanup.check_file(path)?;
        }
        if lstat(job_dir)?.is_some() {
            return Err(io_msg(job_dir, "target appeared during publication"));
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
                let meta = StageCleanup::rename_tracked(&target, &previous, &meta)
                    .map_err(|e| io_err(&target, e))?;
                cleanup.files.insert(previous.clone(), meta);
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
            let staged_meta = cleanup.check_file(&staged)?;
            let meta = StageCleanup::rename_tracked(&staged, &target, staged_meta)
                .map_err(|e| io_err(&target, e))?;
            cleanup.files.remove(&staged);
            done.last_mut().unwrap().2 = Some((bytes, meta));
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
                let (expected, owned) = installed.as_ref().ok_or_else(changed)?;
                if !StageCleanup::same_file(owned, meta) || meta.len() != expected.len() as u64 {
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
                require_real_ancestors(&backup)?;
                cleanup.check_file(&previous)?;
                // A failed rename leaves the prior file recoverable. Never
                // delete an incumbent first to make a restore succeed.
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
                    "restore failed: {problem}. Recovery backup: {}",
                    previous.display()
                )
            } else {
                format!("rollback failed: {problem}")
            };
            if let GisCamBridgeError::Io { message, .. } = &mut err {
                message.push_str(&format!(" ({detail})"));
            }
        }
    }
    Err(err)
}

// -------------------------------------------------------------- entry point

/// File names of the four artifacts for an asset name, in [`ROLES`] order.
pub fn artifact_file_names(name: &str) -> [String; 4] {
    [
        format!("{name}_elevation.json"),
        format!("{name}.nc"),
        format!("{name}_toolpath.json"),
        format!("{name}_manifest.json"),
    ]
}

/// Runs the full GIS DEM -> B-rep stock/relief -> CAM surfacing -> G-code /
/// JSON / manifest pipeline, writes the artifacts to `out_dir/<name>/` and
/// publishes them into `db`.
///
/// Fails closed: the spec and output path are validated and every artifact is
/// computed and self-checked before anything is written. Publication is
/// staged on a copy of `db`, the files are written all-or-nothing without
/// following symlinks, and `db` is only replaced once every file is in place.
pub fn run_gis_cam_bridge(
    spec: &GisCamBridgeSpec,
    out_dir: &Path,
    db: &mut AssetDb,
) -> Result<GisCamBridgeReport, GisCamBridgeError> {
    spec.validate()?;
    let out_dir = validate_out_dir(out_dir)?;

    let dem = build_dem(spec)?;
    let elevation = summarize_elevation(spec, &dem)?;
    let hf = build_heightfield(spec, &dem, &elevation)?;
    let (stock_solid, envelope_solid) = build_solids(&hf)?;
    let cam = generate_cam(spec, &hf)?;

    let [elev_file, gcode_file, toolpath_file, manifest_file] = artifact_file_names(&spec.name);
    let gcode_sha = sha256_hex(cam.gcode.as_bytes());
    let elevation_text = elevation_json(spec, &elevation, &hf.model, &stock_solid, &envelope_solid);
    let toolpath_text = toolpath_json(spec, &cam.summary, &gcode_file, &gcode_sha);
    let mut entries: Vec<(&'static str, String, AssetKind, Vec<u8>)> = vec![
        (
            "elevation",
            elev_file,
            AssetKind::Generic,
            elevation_text.clone().into_bytes(),
        ),
        (
            "gcode",
            gcode_file,
            AssetKind::Script,
            cam.gcode.clone().into_bytes(),
        ),
        (
            "toolpath",
            toolpath_file,
            AssetKind::Generic,
            toolpath_text.clone().into_bytes(),
        ),
    ];
    let manifest = manifest_json(spec, &entries);
    entries.push((
        "manifest",
        manifest_file,
        AssetKind::Generic,
        manifest.clone().into_bytes(),
    ));

    let job_dir = out_dir.join(&spec.name);
    let prefix = bridge_uri_prefix(&spec.name);

    // Publish into a staged copy of `db` first: any failure from here on
    // leaves the caller's database untouched.
    let mut staged = db.clone();
    let mut artifacts = Vec::with_capacity(entries.len());
    for &(role, ref file, kind, ref bytes) in &entries {
        let sha256 = sha256_hex(bytes);
        let uri = format!("{prefix}/{file}");
        let metadata = BTreeMap::from([
            (
                "format".to_string(),
                file.rsplit('.').next().unwrap_or("").to_string(),
            ),
            ("bridge".to_string(), "gis_cam".to_string()),
            ("name".to_string(), spec.name.clone()),
            ("role".to_string(), role.to_string()),
            ("sha256".to_string(), sha256.clone()),
            ("source".to_string(), "gis_core".to_string()),
        ]);
        let asset_id = staged.upsert(uri.clone(), kind, bytes.clone(), metadata);
        artifacts.push(GisCamArtifact {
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
            .ok_or_else(|| GisCamBridgeError::AssetDb(format!("{role} not published")))
    };
    let elev_id = id("elevation")?;
    let gcode_id = id("gcode")?;
    let toolpath_id = id("toolpath")?;
    let manifest_id = id("manifest")?;
    let edges = [
        (gcode_id, elev_id),
        (toolpath_id, elev_id),
        (toolpath_id, gcode_id),
        (manifest_id, elev_id),
        (manifest_id, gcode_id),
        (manifest_id, toolpath_id),
    ];
    for (dependent, depends_on) in edges {
        staged
            .add_dependency(dependent, depends_on)
            .map_err(|e| GisCamBridgeError::AssetDb(e.to_string()))?;
    }
    for a in &artifacts {
        let ok = staged
            .get_by_uri(&a.uri)
            .is_some_and(|rec| rec.id == a.asset_id && sha256_hex(&rec.payload) == a.sha256);
        if !ok {
            return Err(GisCamBridgeError::AssetDb(format!(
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

    Ok(GisCamBridgeReport {
        name: spec.name.clone(),
        out_dir: job_dir,
        elevation,
        model: hf.model,
        stock_solid,
        envelope_solid,
        toolpath: cam.summary,
        gcode: cam.gcode,
        elevation_json: elevation_text,
        toolpath_json: toolpath_text,
        manifest_json: manifest,
        artifacts,
    })
}

#[cfg(test)]
mod rollback_tests {
    use super::*;
    use std::cell::Cell;
    use std::fs;

    // Synchronize a real filesystem change between backup and install. The
    // bridge still performs every I/O operation and decides its own outcome.
    type Change = fn(&Path, &Path);
    thread_local! {
        static CHANGE: Cell<Option<Change>> = const { Cell::new(None) };
        static OCCUPY_WRITE: Cell<bool> = const { Cell::new(false) };
    }

    pub(super) fn before_last_install(stage: &Path, target: &Path) {
        if let Some(change) = CHANGE.take() {
            change(stage, target);
        }
    }

    pub(super) fn before_last_write(path: &Path) {
        if OCCUPY_WRITE.take() {
            fs::write(path, "not ours").unwrap();
        }
    }

    struct Scratch(PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn rerun(change: Change, blocked: Option<&str>) {
        let root = Scratch(crate::scratch::create_dir(
            std::env::temp_dir(),
            "relief_rollback",
        ));
        let mut spec = GisCamBridgeSpec::demo("hill");
        let mut db = AssetDb::new();
        let first = run_gis_cam_bridge(&spec, &root.0, &mut db).unwrap();
        let old = db.clone();
        let job = &first.out_dir;
        fs::write(job.join("notes"), "unchanged").unwrap();
        spec.vertical_exaggeration *= 0.85;
        CHANGE.set(Some(change));
        let error = run_gis_cam_bridge(&spec, &root.0, &mut db)
            .err()
            .expect("publication overwrote a late occupant");
        assert!(CHANGE.take().is_none(), "did not reach last install");
        assert!(matches!(error, GisCamBridgeError::Io { .. }));
        assert!(db.records().eq(old.records()));
        for record in old.records() {
            assert_eq!(db.dependencies(record.id), old.dependencies(record.id));
            assert_eq!(db.dependents(record.id), old.dependents(record.id));
            assert_eq!(db.provenance(record.id), old.provenance(record.id));
        }
        assert_eq!(fs::read(job.join("notes")).unwrap(), b"unchanged");

        let mut retained = None;
        for art in &first.artifacts {
            let original = &old.get_by_uri(&art.uri).unwrap().payload;
            if Some(art.role) == blocked {
                let occupant = if art.path.is_dir() {
                    art.path.join("mine")
                } else {
                    art.path.clone()
                };
                assert_eq!(fs::read(occupant).unwrap(), b"foreign");
                let recovery = fs::read_dir(&root.0)
                    .unwrap()
                    .map(Result::unwrap)
                    .map(|entry| {
                        entry
                            .path()
                            .join(".previous")
                            .join(art.path.file_name().unwrap())
                    })
                    .find(|path| path.is_file())
                    .unwrap_or_else(|| panic!("lost previous {} after {error}", art.file));
                assert!(fs::read(&recovery).unwrap().as_slice() == original.as_slice());
                assert!(
                    error.to_string().contains(&recovery.display().to_string()),
                    "{error}"
                );
                fs::rename(&art.path, root.0.join("moved")).unwrap();
                retained = Some(recovery);
            } else {
                assert!(
                    fs::read(&art.path).unwrap().as_slice() == original.as_slice(),
                    "{}",
                    art.file
                );
            }
        }
        if blocked.is_none() {
            assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
        }
        let retry = run_gis_cam_bridge(&spec, &root.0, &mut db).unwrap();
        assert_ne!(retry.gcode, first.gcode);
        assert!(retry.model.relief_mm < first.model.relief_mm);
        for art in &retry.artifacts {
            assert!(
                db.get_by_uri(&art.uri).unwrap().payload.as_slice() == fs::read(&art.path).unwrap()
            );
        }
        if let Some(recovery) = retained {
            let art = first.artifact(blocked.unwrap()).unwrap();
            assert!(
                fs::read(recovery).unwrap().as_slice()
                    == old.get_by_uri(&art.uri).unwrap().payload.as_slice()
            );
        }
    }

    #[test]
    fn interrupted_manifest_restore_retains_and_reports_the_backup() {
        rerun(
            |_, target| {
                fs::create_dir(target).unwrap();
                fs::write(target.join("mine"), "foreign").unwrap();
            },
            Some("manifest"),
        );
    }

    #[test]
    fn regular_file_arriving_after_backup_is_preserved() {
        rerun(
            |_, target| {
                fs::write(target, "foreign").unwrap();
            },
            Some("manifest"),
        );
    }

    #[test]
    fn changed_gcode_survives_rollback_of_a_failed_manifest_install() {
        rerun(
            |stage, target| {
                fs::write(target.parent().unwrap().join("hill.nc"), "foreign").unwrap();
                fs::remove_file(stage.join(target.file_name().unwrap())).unwrap();
            },
            Some("gcode"),
        );
    }

    #[test]
    fn missing_last_staged_member_restores_every_original() {
        rerun(
            |stage, target| {
                fs::remove_file(stage.join(target.file_name().unwrap())).unwrap();
            },
            None,
        );
    }

    #[cfg(unix)]
    #[test]
    fn denied_final_install_and_restore_report_all_originals() {
        use std::os::unix::fs::PermissionsExt;

        let root = Scratch(crate::scratch::create_dir(
            std::env::temp_dir(),
            "relief_rollback",
        ));
        let mut spec = GisCamBridgeSpec::demo("hill");
        let mut db = AssetDb::new();
        let first = run_gis_cam_bridge(&spec, &root.0, &mut db).unwrap();
        let old = db.clone();
        let permissions = first.out_dir.metadata().unwrap().permissions();
        spec.vertical_exaggeration *= 0.85;
        CHANGE.set(Some(|_, target| {
            fs::set_permissions(target.parent().unwrap(), fs::Permissions::from_mode(0o555))
                .unwrap();
        }));
        let failed = run_gis_cam_bridge(&spec, &root.0, &mut db);
        fs::set_permissions(&first.out_dir, permissions).unwrap();
        let error = failed
            .err()
            .expect("final install succeeded under a read-only directory")
            .to_string();
        assert!(CHANGE.take().is_none());
        assert!(db.records().eq(old.records()));
        for record in old.records() {
            assert_eq!(db.dependencies(record.id), old.dependencies(record.id));
            assert_eq!(db.dependents(record.id), old.dependents(record.id));
            assert_eq!(db.provenance(record.id), old.provenance(record.id));
        }
        let previous = fs::read_dir(&root.0)
            .unwrap()
            .map(Result::unwrap)
            .map(|entry| entry.path().join(".previous"))
            .find(|path| path.is_dir())
            .expect("failed restorations lost their backups");
        let retry = run_gis_cam_bridge(&spec, &root.0, &mut db).unwrap();
        assert_ne!(first.gcode, retry.gcode);
        for art in &first.artifacts {
            let backup = previous.join(art.path.file_name().unwrap());
            assert!(error.contains(&backup.display().to_string()), "{error}");
            assert!(
                fs::read(backup).unwrap().as_slice()
                    == old.get_by_uri(&art.uri).unwrap().payload.as_slice()
            );
            assert!(
                fs::read(&art.path).unwrap().as_slice()
                    == db.get_by_uri(&art.uri).unwrap().payload.as_slice()
            );
        }
    }

    #[test]
    fn foreign_entry_in_previous_survives_cleanup_and_retry() {
        let root = Scratch(crate::scratch::create_dir(
            std::env::temp_dir(),
            "relief_rollback",
        ));
        let mut spec = GisCamBridgeSpec::demo("hill");
        let mut db = AssetDb::new();
        run_gis_cam_bridge(&spec, &root.0, &mut db).unwrap();
        spec.vertical_exaggeration *= 0.85;
        CHANGE.set(Some(|stage, _| {
            fs::write(stage.join(".previous/other"), "independent").unwrap();
        }));
        let second = run_gis_cam_bridge(&spec, &root.0, &mut db).unwrap();
        assert!(CHANGE.take().is_none());
        let other = fs::read_dir(&root.0)
            .unwrap()
            .map(Result::unwrap)
            .map(|entry| entry.path().join(".previous/other"))
            .find(|path| path.is_file())
            .expect("cleanup removed an unrelated file");
        assert_eq!(fs::read(&other).unwrap(), b"independent");
        let changed = second.artifact("gcode").unwrap();
        assert_eq!(fs::read_to_string(&changed.path).unwrap(), second.gcode);
        assert_eq!(
            db.get(changed.asset_id).unwrap().payload.as_slice(),
            second.gcode.as_bytes()
        );
        let retry = run_gis_cam_bridge(&spec, &root.0, &mut db).unwrap();
        assert_eq!(second.manifest_json, retry.manifest_json);
        assert_eq!(fs::read(&other).unwrap(), b"independent");
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_failure_after_publication_reports_the_stage_and_adopts_assets() {
        use std::os::unix::fs::PermissionsExt;
        use std::process::Command;

        const CHILD: &str = "FORGE_TEST_RELIEF_ROLLBACK_CLEANUP_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let child = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    &format!(
                        "{}::cleanup_failure_after_publication_reports_the_stage_and_adopts_assets",
                        module_path!().split_once("::").unwrap().1
                    ),
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&child.stderr);
            assert!(child.status.success(), "{stderr}");
            assert!(
                stderr.contains("cleanup") && stderr.contains(".hill.staging-"),
                "{stderr}"
            );
            return;
        }

        let root = Scratch(crate::scratch::create_dir(
            std::env::temp_dir(),
            "relief_rollback",
        ));
        let mut spec = GisCamBridgeSpec::demo("hill");
        let mut db = AssetDb::new();
        let first = run_gis_cam_bridge(&spec, &root.0, &mut db).unwrap();
        spec.vertical_exaggeration *= 0.85;
        let permissions = root.0.metadata().unwrap().permissions();
        CHANGE.set(Some(|stage, _| {
            fs::set_permissions(stage.parent().unwrap(), fs::Permissions::from_mode(0o555))
                .unwrap();
        }));
        let result = run_gis_cam_bridge(&spec, &root.0, &mut db);
        fs::set_permissions(&root.0, permissions).unwrap();
        let second = result.unwrap();
        assert!(CHANGE.take().is_none());
        assert_eq!(
            fs::read_dir(&root.0).unwrap().count(),
            2,
            "staging removal must really fail"
        );
        assert_ne!(first.gcode, second.gcode);
        for art in &second.artifacts {
            assert!(
                db.get_by_uri(&art.uri).unwrap().payload.as_slice() == fs::read(&art.path).unwrap()
            );
        }
        let retry = run_gis_cam_bridge(&spec, &root.0, &mut db).unwrap();
        assert_eq!(second.gcode, retry.gcode);
    }

    #[test]
    fn occupied_final_staged_write_preserves_all_outputs_and_foreign_bytes() {
        let root = Scratch(crate::scratch::create_dir(
            std::env::temp_dir(),
            "relief_rollback",
        ));
        let mut spec = GisCamBridgeSpec::demo("hill");
        let mut db = AssetDb::new();
        let first = run_gis_cam_bridge(&spec, &root.0, &mut db).unwrap();
        let old = db.clone();
        spec.vertical_exaggeration *= 0.85;
        OCCUPY_WRITE.set(true);
        let error = run_gis_cam_bridge(&spec, &root.0, &mut db).unwrap_err();
        assert!(!OCCUPY_WRITE.take());
        assert!(db.records().eq(old.records()));
        for art in &first.artifacts {
            assert!(
                fs::read(&art.path).unwrap().as_slice()
                    == old.get(art.asset_id).unwrap().payload.as_slice(),
                "{}",
                art.file
            );
        }
        let name = first
            .artifact("manifest")
            .unwrap()
            .path
            .file_name()
            .unwrap();
        let other = fs::read_dir(&root.0)
            .unwrap()
            .map(Result::unwrap)
            .map(|entry| entry.path())
            .find(|entry| *entry != first.out_dir)
            .expect("removed another writer's file")
            .join(name);
        assert_eq!(fs::read(&other).unwrap(), b"not ours");
        assert!(
            error.to_string().contains(&other.display().to_string()),
            "{error}"
        );
        let retry = run_gis_cam_bridge(&spec, &root.0, &mut db).unwrap();
        assert_ne!(first.gcode, retry.gcode);
        assert_eq!(fs::read(&other).unwrap(), b"not ours");
    }
}
