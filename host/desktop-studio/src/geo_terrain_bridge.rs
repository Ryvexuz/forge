//! Geo Studio <-> CAD/Sim/Game Terrain Bridge (`IW6-B`).
//!
//! Bridges `gis_core` DEM rasters and vector transects into CAD/Sim/Game terrain
//! assets:
//! - Strict fail-closed validation of grid dimensions, finite elevations, positive
//!   spacing, CRS, hillshade parameters, transect waypoints, and safe asset names.
//! - Constructs or ingests a `gis_core::GeoRaster` DEM and computes elevation
//!   statistics, Horn 3x3 slope/hillshade analysis, and optional vector transect
//!   elevation profiling with line-of-sight evaluation.
//! - Triangulates the DEM into a verified manifold `mesh_kernel::halfedge::Mesh`
//!   and exports deterministic Wavefront OBJ geometry with smooth vertex normals
//!   and 3D AABB bounds.
//! - Renders a deterministic shaded-relief / hypsometric RGBA8 PNG preview via
//!   `mediaio::export_rgba_png_bytes`.
//! - Emits deterministic elevation-profile CSV and canonical pretty JSON metadata,
//!   writes all artifacts to `out_dir`, and registers them in `asset_db::AssetDb`
//!   with explicit dependency edges.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use asset_db::{AssetDb, AssetId, AssetKind, sha256_hex};
use foundation::json::{JsonValue, to_json_pretty};
use gis_core::{
    CrsInfo, DemGrid, GeoBounds, GeoFeature, GeoGeometry, GeoRaster, HillshadeParams,
    LineOfSightResult, compute_hillshade, line_of_sight,
};
use mediaio::export_rgba_png_bytes;
use mesh_kernel::halfedge::Mesh;
use mesh_kernel::vec3::Vec3;

/// Canonical metadata schema identifier emitted by this bridge.
pub const GEO_TERRAIN_SCHEMA: &str = "forge.geo_terrain_bridge.v1";
/// Minimum allowed DEM grid dimension along either axis.
pub const MIN_GRID_DIM: usize = 2;
/// Maximum allowed DEM grid dimension along either axis.
pub const MAX_GRID_DIM: usize = 256;
/// Minimum allowed positive cell spacing in metres.
pub const MIN_CELL_SIZE_M: f64 = 1e-3;
/// Maximum allowed cell spacing in metres.
pub const MAX_CELL_SIZE_M: f64 = 100_000.0;
/// Maximum allowed absolute elevation magnitude in metres.
pub const MAX_ABS_ELEVATION_M: f64 = 100_000.0;
/// Maximum allowed vertical exaggeration factor for mesh and hillshade.
pub const MAX_VERTICAL_EXAGGERATION: f64 = 100.0;
/// Minimum preview image dimension in pixels.
pub const MIN_PREVIEW_DIM: u32 = 16;
/// Maximum preview image dimension in pixels.
pub const MAX_PREVIEW_DIM: u32 = 1024;
/// Default preview image edge length in pixels.
pub const DEFAULT_PREVIEW_SIZE: u32 = 256;
/// Maximum accepted length of `asset_name` or waypoint labels in bytes.
pub const MAX_ASSET_NAME_LEN: usize = 64;
/// Maximum accepted length of a CRS definition string in bytes.
pub const MAX_CRS_LEN: usize = 128;
/// Maximum number of transect waypoints accepted in one bridge run.
pub const MAX_TRANSECT_WAYPOINTS: usize = 256;
/// Maximum number of transect profile samples accepted in one bridge run.
pub const MAX_TRANSECT_SAMPLES: usize = 2_048;
/// Maximum accepted line-of-sight clearance above ground in metres.
pub const MAX_SIGHTLINE_CLEARANCE_M: f64 = 10_000.0;
/// Default projected CRS for synthetic or explicit-grid DEMs (WGS84 / UTM zone 10N).
pub const DEFAULT_CRS: &str = "EPSG:32610";

/// Internal NODATA sentinel strictly outside `[-MAX_ABS_ELEVATION_M, MAX_ABS_ELEVATION_M]`.
const SYNTHETIC_NODATA: f64 = -999_999.0;
/// Default sample count when synthesizing the SW-to-NE diagonal transect.
const DEFAULT_TRANSECT_SAMPLES: usize = 33;

/// Windows reserved device basenames rejected in `asset_name` for cross-platform safety.
const WINDOWS_RESERVED_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Hypsometric cartographic elevation color ramp stops `(t, [r, g, b])`.
const HYPSOMETRIC_STOPS: [(f64, [u8; 3]); 6] = [
    (0.00, [34, 94, 62]),
    (0.20, [88, 138, 72]),
    (0.40, [166, 168, 96]),
    (0.60, [178, 136, 92]),
    (0.80, [148, 128, 120]),
    (1.00, [244, 246, 250]),
];

/// Fail-closed error variants returned by [`run_geo_terrain_bridge`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GeoTerrainError {
    InvalidAssetName(String),
    InvalidGrid(String),
    InvalidElevation(String),
    InvalidSpacing(String),
    InvalidCrs(String),
    InvalidHillshade(String),
    InvalidTransect(String),
    InvalidPreview(String),
    InvalidOutputDir(String),
    Gis(String),
    Mesh(String),
    PngEncode(String),
    Io(String),
    AssetDb(String),
}

impl fmt::Display for GeoTerrainError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidAssetName(m) => write!(f, "invalid asset name: {m}"),
            Self::InvalidGrid(m) => write!(f, "invalid grid specification: {m}"),
            Self::InvalidElevation(m) => write!(f, "invalid elevation data: {m}"),
            Self::InvalidSpacing(m) => write!(f, "invalid grid spacing: {m}"),
            Self::InvalidCrs(m) => write!(f, "invalid CRS: {m}"),
            Self::InvalidHillshade(m) => write!(f, "invalid hillshade parameters: {m}"),
            Self::InvalidTransect(m) => write!(f, "invalid transect specification: {m}"),
            Self::InvalidPreview(m) => write!(f, "invalid preview configuration: {m}"),
            Self::InvalidOutputDir(m) => write!(f, "invalid output directory: {m}"),
            Self::Gis(m) => write!(f, "GIS processing error: {m}"),
            Self::Mesh(m) => write!(f, "terrain mesh error: {m}"),
            Self::PngEncode(m) => write!(f, "PNG encode error: {m}"),
            Self::Io(m) => write!(f, "I/O error: {m}"),
            Self::AssetDb(m) => write!(f, "AssetDb error: {m}"),
        }
    }
}

impl std::error::Error for GeoTerrainError {}

/// Procedural analytic DEM surface profiles for deterministic generation and testing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TerrainProfile {
    /// Exact planar ramp `z(x, y) = base_elevation_m + slope_x * (x - x0) + slope_y * (y - y0)`.
    InclinedPlane {
        base_elevation_m: f64,
        slope_x: f64,
        slope_y: f64,
    },
    /// Multi-frequency alpine ridge & valley relief.
    AlpineRidge {
        base_elevation_m: f64,
        relief_m: f64,
        seed: u64,
    },
    /// Radial volcanic cone with a central summit caldera depression.
    VolcanicCaldera {
        base_elevation_m: f64,
        peak_height_m: f64,
        crater_depth_m: f64,
    },
}

/// Source DEM input for [`GeoTerrainSpec`].
#[derive(Debug, Clone, PartialEq)]
pub enum TerrainDemSource {
    /// Explicit row-major top-to-bottom (`row = 0` is North) elevation grid in metres.
    ExplicitGrid {
        ncols: usize,
        nrows: usize,
        xllcorner: f64,
        yllcorner: f64,
        cellsize_m: f64,
        elevations_m: Vec<f64>,
    },
    /// Deterministic procedural elevation grid.
    Procedural {
        ncols: usize,
        nrows: usize,
        xllcorner: f64,
        yllcorner: f64,
        cellsize_m: f64,
        profile: TerrainProfile,
    },
    /// Existing GDAL-readable GeoTIFF DEM file on disk.
    GeoTiffPath(PathBuf),
}

/// Coordinate space of [`TransectWaypoint`] coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransectCoordSpace {
    /// Native DEM CRS coordinates `(easting, northing)`.
    Crs,
    /// Normalized `(u, v)` in `[0.0, 1.0]^2` over the cell-center footprint (`(0, 0)` = SW, `(1, 1)` = NE).
    Normalized,
}

/// A named waypoint along an optional vector transect polyline.
#[derive(Debug, Clone, PartialEq)]
pub struct TransectWaypoint {
    pub label: String,
    pub x: f64,
    pub y: f64,
}

/// Optional vector transect / waypoint layer sampled across the terrain DEM.
#[derive(Debug, Clone, PartialEq)]
pub struct TransectSpec {
    pub coord_space: TransectCoordSpace,
    pub waypoints: Vec<TransectWaypoint>,
    pub sample_count: usize,
    /// Observer & target vertical height above terrain for endpoint line-of-sight check.
    pub sightline_clearance_m: f64,
}

/// Input specification for [`run_geo_terrain_bridge`].
#[derive(Debug, Clone, PartialEq)]
pub struct GeoTerrainSpec {
    /// Safe ASCII asset identifier (`[A-Za-z0-9_-]`, no path traversal or control chars).
    pub asset_name: String,
    /// Projected CRS definition used when constructing `GeoRaster` from grids (ignored for GeoTIFF).
    pub crs: String,
    /// DEM elevation source (explicit grid, procedural surface, or GeoTIFF file).
    pub source: TerrainDemSource,
    /// Vertical exaggeration applied to triangulated mesh Z elevations (`> 0`).
    pub vertical_exaggeration: f64,
    /// Horn 3x3 hillshade illumination parameters.
    pub hillshade: HillshadeParams,
    /// Optional vector transect / waypoint polyline to profile along the DEM.
    pub transect: Option<TransectSpec>,
    /// Shaded-relief PNG preview width in pixels.
    pub preview_width: u32,
    /// Shaded-relief PNG preview height in pixels.
    pub preview_height: u32,
    /// Whether to draw the transect polyline and waypoint markers onto the relief preview PNG.
    pub draw_transect_overlay: bool,
}

impl GeoTerrainSpec {
    /// Convenience constructor for a procedural alpine ridge DEM with sensible defaults.
    #[must_use]
    pub fn procedural_alpine(asset_name: impl Into<String>, ncols: usize, nrows: usize) -> Self {
        Self {
            asset_name: asset_name.into(),
            crs: DEFAULT_CRS.to_owned(),
            source: TerrainDemSource::Procedural {
                ncols,
                nrows,
                xllcorner: 595_600.0,
                yllcorner: 5_181_050.0,
                cellsize_m: 30.0,
                profile: TerrainProfile::AlpineRidge {
                    base_elevation_m: 1_200.0,
                    relief_m: 650.0,
                    seed: 42,
                },
            },
            vertical_exaggeration: 1.0,
            hillshade: HillshadeParams::default(),
            transect: None,
            preview_width: DEFAULT_PREVIEW_SIZE,
            preview_height: DEFAULT_PREVIEW_SIZE,
            draw_transect_overlay: true,
        }
    }
}

/// Axis-aligned 3D bounding box of the exported terrain mesh in local metric coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TerrainAabb {
    pub min: [f64; 3],
    pub max: [f64; 3],
}

/// Summary statistics over all DEM elevation cells.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ElevationStats {
    pub min_m: f64,
    pub max_m: f64,
    pub mean_m: f64,
    pub relief_m: f64,
    pub std_dev_m: f64,
    pub sample_count: usize,
}

/// Summary statistics over per-cell slope (degrees) and Horn hillshade (`[0, 1]`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SlopeHillshadeStats {
    pub min_slope_deg: f64,
    pub max_slope_deg: f64,
    pub mean_slope_deg: f64,
    pub min_hillshade: f64,
    pub max_hillshade: f64,
    pub mean_hillshade: f64,
}

/// Topology and geometry summary of the triangulated manifold terrain mesh.
#[derive(Debug, Clone, PartialEq)]
pub struct TerrainMeshSummary {
    pub vertex_count: usize,
    pub triangle_count: usize,
    pub boundary_edge_count: usize,
    pub euler_characteristic: i128,
    pub is_manifold: bool,
    pub aabb: TerrainAabb,
    pub mesh_kernel_sha256: String,
}

/// Single sampled station along the transect elevation profile.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProfileSample {
    pub sample_index: usize,
    pub distance_m: f64,
    pub x: f64,
    pub y: f64,
    pub elevation_m: f64,
    pub slope_deg: f64,
    pub aspect_deg: f64,
    pub grade_pct: f64,
}

/// Summary of transect elevation profiling and endpoint line-of-sight analysis.
#[derive(Debug, Clone, PartialEq)]
pub struct TransectReport {
    pub waypoint_labels: Vec<String>,
    pub total_distance_m: f64,
    pub min_elevation_m: f64,
    pub max_elevation_m: f64,
    pub elevation_gain_m: f64,
    pub elevation_loss_m: f64,
    pub line_of_sight: LineOfSightResult,
    pub samples: Vec<ProfileSample>,
}

/// AssetDb IDs, canonical URIs, on-disk paths, and SHA-256 digests of registered bridge artifacts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeoTerrainArtifacts {
    pub dem_uri: String,
    pub mesh_uri: String,
    pub png_uri: String,
    pub csv_uri: String,
    pub metadata_uri: String,
    pub dem_asset_id: AssetId,
    pub mesh_asset_id: AssetId,
    pub png_asset_id: AssetId,
    pub csv_asset_id: AssetId,
    pub metadata_asset_id: AssetId,
    pub mesh_path: PathBuf,
    pub png_path: PathBuf,
    pub csv_path: PathBuf,
    pub metadata_path: PathBuf,
    pub dem_sha256: String,
    pub mesh_sha256: String,
    pub png_sha256: String,
    pub csv_sha256: String,
    pub metadata_sha256: String,
}

/// Structured report returned by [`run_geo_terrain_bridge`].
#[derive(Debug, Clone, PartialEq)]
pub struct GeoTerrainReport {
    pub schema: String,
    pub asset_name: String,
    pub crs_definition: String,
    pub crs_code: Option<String>,
    pub ncols: usize,
    pub nrows: usize,
    pub cellsize_m: f64,
    pub bounds: GeoBounds,
    pub elevation_stats: ElevationStats,
    pub slope_hillshade: SlopeHillshadeStats,
    pub mesh: TerrainMeshSummary,
    pub transect: TransectReport,
    pub preview_width: u32,
    pub preview_height: u32,
    pub artifacts: GeoTerrainArtifacts,
}

/// Returns the canonical `AssetDb` URI prefix for a terrain bridge asset name.
#[must_use]
pub fn terrain_uri_prefix(asset_name: &str) -> String {
    format!("geo://terrain/{asset_name}")
}

/// Executes the end-to-end Geo Studio <-> CAD/Sim/Game terrain bridge.
///
/// Validates all inputs fail-closed before creating any files or modifying `db`.
/// On success, writes deterministic OBJ, PNG, CSV, and JSON files into `out_dir`,
/// registers all artifacts and their dependency edges in `db`, and returns a
/// structured [`GeoTerrainReport`].
pub fn run_geo_terrain_bridge(
    spec: &GeoTerrainSpec,
    out_dir: &Path,
    db: &mut AssetDb,
) -> Result<GeoTerrainReport, GeoTerrainError> {
    validate_asset_name("asset_name", &spec.asset_name)?;
    validate_output_dir(out_dir)?;
    let mesh_file = format!("{}_terrain.obj", spec.asset_name);
    let png_file = format!("{}_relief.png", spec.asset_name);
    let csv_file = format!("{}_profile.csv", spec.asset_name);
    let metadata_file = format!("{}_metadata.json", spec.asset_name);
    let mesh_path = out_dir.join(&mesh_file);
    let png_path = out_dir.join(&png_file);
    let csv_path = out_dir.join(&csv_file);
    let metadata_path = out_dir.join(&metadata_file);
    for target in [&mesh_path, &png_path, &csv_path, &metadata_path] {
        validate_artifact_target_path(target)?;
    }
    validate_preview_dims(spec.preview_width, spec.preview_height)?;
    validate_vertical_exaggeration(spec.vertical_exaggeration)?;
    validate_hillshade(&spec.hillshade)?;

    let (raster, dem) = build_or_ingest_raster(spec)?;
    let (ncols, nrows) = (dem.ncols, dem.nrows);

    let elevation_stats = compute_elevation_stats(&dem)?;
    let (slope_grid_deg, aspect_grid_deg) = compute_slope_aspect_grids(&dem)?;
    let hillshade_grid = compute_hillshade_grid(&dem, spec.hillshade)?;
    let slope_hillshade = summarize_slope_hillshade(&slope_grid_deg, &hillshade_grid)?;

    let EvaluatedTransect {
        report: transect_report,
        feature: transect_feature,
        waypoints_crs: resolved_waypoints_crs,
    } = evaluate_transect(
        &raster,
        &dem,
        &slope_grid_deg,
        &aspect_grid_deg,
        spec.transect.as_ref(),
    )?;

    let (mesh, mesh_summary, obj_text) = build_manifold_terrain_mesh(
        &spec.asset_name,
        raster.crs_definition(),
        &dem,
        spec.vertical_exaggeration,
    )?;
    let _mesh_vertex_check = mesh.vertices.len();

    let rgba = render_relief_preview(
        &raster,
        &dem,
        &elevation_stats,
        &hillshade_grid,
        spec.preview_width,
        spec.preview_height,
        if spec.draw_transect_overlay {
            Some(&resolved_waypoints_crs)
        } else {
            None
        },
    )?;
    let png_bytes = export_rgba_png_bytes(spec.preview_width, spec.preview_height, &rgba)
        .map_err(GeoTerrainError::PngEncode)?;

    let csv_text = format_profile_csv(&transect_report.samples);
    let dem_ascii = dem.to_ascii_grid();

    let prefix = terrain_uri_prefix(&spec.asset_name);
    let dem_uri = format!("{prefix}/dem.asc");
    let mesh_uri = format!("{prefix}/terrain.obj");
    let png_uri = format!("{prefix}/relief.png");
    let csv_uri = format!("{prefix}/profile.csv");
    let metadata_uri = format!("{prefix}/metadata.json");

    let dem_sha256 = sha256_hex(dem_ascii.as_bytes());
    let mesh_sha256 = sha256_hex(obj_text.as_bytes());
    let png_sha256 = sha256_hex(&png_bytes);
    let csv_sha256 = sha256_hex(csv_text.as_bytes());

    let metadata_json = build_metadata_json(MetadataJsonInput {
        spec,
        raster: &raster,
        dem: &dem,
        elevation_stats: &elevation_stats,
        slope_hillshade: &slope_hillshade,
        mesh_summary: &mesh_summary,
        transect: &transect_report,
        transect_feature: &transect_feature,
        dem_uri: &dem_uri,
        mesh_uri: &mesh_uri,
        png_uri: &png_uri,
        csv_uri: &csv_uri,
        metadata_uri: &metadata_uri,
        mesh_file: &mesh_file,
        png_file: &png_file,
        csv_file: &csv_file,
        metadata_file: &metadata_file,
        dem_sha256: &dem_sha256,
        mesh_sha256: &mesh_sha256,
        png_sha256: &png_sha256,
        csv_sha256: &csv_sha256,
    })?;
    let metadata_sha256 = sha256_hex(metadata_json.as_bytes());

    // All validation and computation succeeded; commit artifacts to disk and AssetDb.
    ensure_safe_output_dir(out_dir)?;
    for target in [&mesh_path, &png_path, &csv_path, &metadata_path] {
        validate_artifact_target_path(target)?;
    }

    write_file_checked(&mesh_path, obj_text.as_bytes())?;
    write_file_checked(&png_path, &png_bytes)?;
    write_file_checked(&csv_path, csv_text.as_bytes())?;
    write_file_checked(&metadata_path, metadata_json.as_bytes())?;

    let crs_def = raster.crs_definition().to_owned();
    let base_meta = |format: &str, digest: &str| {
        let mut m = BTreeMap::new();
        m.insert("bridge".to_owned(), "geo_terrain_bridge".to_owned());
        m.insert("schema".to_owned(), GEO_TERRAIN_SCHEMA.to_owned());
        m.insert("asset_name".to_owned(), spec.asset_name.clone());
        m.insert("crs".to_owned(), crs_def.clone());
        m.insert("format".to_owned(), format.to_owned());
        m.insert("sha256".to_owned(), digest.to_owned());
        m
    };

    let mut dem_meta = base_meta("esri_ascii_grid", &dem_sha256);
    dem_meta.insert("ncols".to_owned(), ncols.to_string());
    dem_meta.insert("nrows".to_owned(), nrows.to_string());
    let dem_asset_id = db.upsert(
        dem_uri.clone(),
        AssetKind::Generic,
        dem_ascii.into_bytes(),
        dem_meta,
    );

    let mut mesh_meta = base_meta("obj", &mesh_sha256);
    mesh_meta.insert("vertices".to_owned(), mesh_summary.vertex_count.to_string());
    mesh_meta.insert(
        "triangles".to_owned(),
        mesh_summary.triangle_count.to_string(),
    );
    mesh_meta.insert(
        "mesh_kernel_sha256".to_owned(),
        mesh_summary.mesh_kernel_sha256.clone(),
    );
    let mesh_asset_id = db.upsert(
        mesh_uri.clone(),
        AssetKind::Mesh,
        obj_text.into_bytes(),
        mesh_meta,
    );

    let mut png_meta = base_meta("png", &png_sha256);
    png_meta.insert("width".to_owned(), spec.preview_width.to_string());
    png_meta.insert("height".to_owned(), spec.preview_height.to_string());
    let png_asset_id = db.upsert(png_uri.clone(), AssetKind::Texture, png_bytes, png_meta);

    let mut csv_meta = base_meta("csv", &csv_sha256);
    csv_meta.insert(
        "samples".to_owned(),
        transect_report.samples.len().to_string(),
    );
    let csv_asset_id = db.upsert(
        csv_uri.clone(),
        AssetKind::Generic,
        csv_text.into_bytes(),
        csv_meta,
    );

    let metadata_meta = base_meta("json", &metadata_sha256);
    let metadata_asset_id = db.upsert(
        metadata_uri.clone(),
        AssetKind::Generic,
        metadata_json.into_bytes(),
        metadata_meta,
    );

    for derived in [mesh_asset_id, png_asset_id, csv_asset_id, metadata_asset_id] {
        db.add_dependency(derived, dem_asset_id)
            .map_err(|e| GeoTerrainError::AssetDb(e.to_string()))?;
    }
    for produced in [mesh_asset_id, png_asset_id, csv_asset_id] {
        db.add_dependency(metadata_asset_id, produced)
            .map_err(|e| GeoTerrainError::AssetDb(e.to_string()))?;
    }

    Ok(GeoTerrainReport {
        schema: GEO_TERRAIN_SCHEMA.to_owned(),
        asset_name: spec.asset_name.clone(),
        crs_definition: crs_def,
        crs_code: raster.crs_code().map(str::to_owned),
        ncols,
        nrows,
        cellsize_m: dem.cellsize,
        bounds: raster.bounds(),
        elevation_stats,
        slope_hillshade,
        mesh: mesh_summary,
        transect: transect_report,
        preview_width: spec.preview_width,
        preview_height: spec.preview_height,
        artifacts: GeoTerrainArtifacts {
            dem_uri,
            mesh_uri,
            png_uri,
            csv_uri,
            metadata_uri,
            dem_asset_id,
            mesh_asset_id,
            png_asset_id,
            csv_asset_id,
            metadata_asset_id,
            mesh_path,
            png_path,
            csv_path,
            metadata_path,
            dem_sha256,
            mesh_sha256,
            png_sha256,
            csv_sha256,
            metadata_sha256,
        },
    })
}

fn normalize_zero(v: f64) -> f64 {
    if v == 0.0 { 0.0 } else { v }
}

fn validate_asset_name(field: &str, name: &str) -> Result<(), GeoTerrainError> {
    if name.is_empty() || name.len() > MAX_ASSET_NAME_LEN {
        return Err(GeoTerrainError::InvalidAssetName(format!(
            "{field} length must be in 1..={MAX_ASSET_NAME_LEN} bytes (got {})",
            name.len()
        )));
    }
    if name.starts_with('.') || name.starts_with('-') {
        return Err(GeoTerrainError::InvalidAssetName(format!(
            "{field} '{name}' must not start with '.' or '-'"
        )));
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(GeoTerrainError::InvalidAssetName(format!(
            "{field} '{name}' must contain only ASCII [A-Za-z0-9_-] (no path separators, dots, or control chars)"
        )));
    }
    let upper = name.to_ascii_uppercase();
    if WINDOWS_RESERVED_NAMES.contains(&upper.as_str()) {
        return Err(GeoTerrainError::InvalidAssetName(format!(
            "{field} '{name}' is a reserved OS device name"
        )));
    }
    Ok(())
}

fn validate_path_safety(path: &Path, label: &str) -> Result<(), String> {
    if path.as_os_str().is_empty() {
        return Err(format!("{label} must not be empty"));
    }
    let Some(path_str) = path.to_str() else {
        return Err(format!("{label} must be valid UTF-8"));
    };
    if path_str.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(format!("{label} contains ASCII control characters"));
    }
    for comp in path.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(format!(
                "{label} must not contain parent directory traversal ('..')"
            ));
        }
    }
    Ok(())
}

fn validate_output_dir(out_dir: &Path) -> Result<(), GeoTerrainError> {
    validate_path_safety(out_dir, "out_dir").map_err(GeoTerrainError::InvalidOutputDir)?;
    let mut prefix = PathBuf::new();
    for comp in out_dir.components() {
        prefix.push(comp);
        match comp {
            Component::Prefix(_) | Component::RootDir | Component::CurDir => continue,
            Component::ParentDir | Component::Normal(_) => {}
        }
        match fs::symlink_metadata(&prefix) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(GeoTerrainError::InvalidOutputDir(format!(
                    "out_dir component {} is a symlink (refusing symlink escape)",
                    prefix.display()
                )));
            }
            Ok(meta) if !meta.file_type().is_dir() => {
                return Err(GeoTerrainError::InvalidOutputDir(format!(
                    "out_dir {} exists and is not a directory",
                    prefix.display()
                )));
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => break,
            Err(e) => {
                return Err(GeoTerrainError::InvalidOutputDir(format!(
                    "failed to inspect out_dir component {}: {e}",
                    prefix.display()
                )));
            }
        }
    }
    Ok(())
}

fn ensure_safe_output_dir(out_dir: &Path) -> Result<(), GeoTerrainError> {
    validate_path_safety(out_dir, "out_dir").map_err(GeoTerrainError::InvalidOutputDir)?;
    let mut prefix = PathBuf::new();
    for comp in out_dir.components() {
        prefix.push(comp);
        match comp {
            Component::Prefix(_) | Component::RootDir | Component::CurDir => continue,
            Component::ParentDir | Component::Normal(_) => {}
        }
        match fs::symlink_metadata(&prefix) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(GeoTerrainError::InvalidOutputDir(format!(
                    "out_dir component {} is a symlink (refusing symlink escape)",
                    prefix.display()
                )));
            }
            Ok(meta) if !meta.file_type().is_dir() => {
                return Err(GeoTerrainError::InvalidOutputDir(format!(
                    "out_dir {} exists and is not a directory",
                    prefix.display()
                )));
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if let Err(create_err) = fs::create_dir(&prefix) {
                    if create_err.kind() == io::ErrorKind::AlreadyExists {
                        let meta = fs::symlink_metadata(&prefix).map_err(|me| {
                            GeoTerrainError::Io(format!(
                                "failed to inspect output directory {}: {me}",
                                prefix.display()
                            ))
                        })?;
                        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                            return Err(GeoTerrainError::InvalidOutputDir(format!(
                                "out_dir component {} is not a safe directory",
                                prefix.display()
                            )));
                        }
                    } else {
                        return Err(GeoTerrainError::Io(format!(
                            "failed to create output directory {}: {create_err}",
                            prefix.display()
                        )));
                    }
                }
            }
            Err(e) => {
                return Err(GeoTerrainError::Io(format!(
                    "failed to inspect output directory {}: {e}",
                    prefix.display()
                )));
            }
        }
    }
    Ok(())
}

fn validate_artifact_target_path(path: &Path) -> Result<(), GeoTerrainError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(GeoTerrainError::Io(format!(
            "refusing to write artifact through symlink {}",
            path.display()
        ))),
        Ok(meta) if !meta.file_type().is_file() => Err(GeoTerrainError::Io(format!(
            "refusing to write artifact to non-regular path {}",
            path.display()
        ))),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(GeoTerrainError::Io(format!(
            "failed to inspect artifact target {}: {e}",
            path.display()
        ))),
    }
}

fn validate_preview_dims(width: u32, height: u32) -> Result<(), GeoTerrainError> {
    if !(MIN_PREVIEW_DIM..=MAX_PREVIEW_DIM).contains(&width)
        || !(MIN_PREVIEW_DIM..=MAX_PREVIEW_DIM).contains(&height)
    {
        return Err(GeoTerrainError::InvalidPreview(format!(
            "preview dimensions {width}x{height} outside {MIN_PREVIEW_DIM}..={MAX_PREVIEW_DIM}"
        )));
    }
    Ok(())
}

fn validate_vertical_exaggeration(z_scale: f64) -> Result<(), GeoTerrainError> {
    if !z_scale.is_finite() || z_scale <= 0.0 || z_scale > MAX_VERTICAL_EXAGGERATION {
        return Err(GeoTerrainError::InvalidSpacing(format!(
            "vertical_exaggeration {z_scale} must be finite and in (0, {MAX_VERTICAL_EXAGGERATION}]"
        )));
    }
    Ok(())
}

fn validate_hillshade(params: &HillshadeParams) -> Result<(), GeoTerrainError> {
    params
        .validate()
        .map_err(GeoTerrainError::InvalidHillshade)?;
    if params.z_factor > MAX_VERTICAL_EXAGGERATION {
        return Err(GeoTerrainError::InvalidHillshade(format!(
            "hillshade z_factor {} exceeds {MAX_VERTICAL_EXAGGERATION}",
            params.z_factor
        )));
    }
    Ok(())
}

fn validate_crs_string(crs: &str) -> Result<(), GeoTerrainError> {
    if crs.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(GeoTerrainError::InvalidCrs(
            "CRS string contains control characters".to_owned(),
        ));
    }
    let trimmed = crs.trim();
    if trimmed.is_empty() || crs.len() > MAX_CRS_LEN {
        return Err(GeoTerrainError::InvalidCrs(format!(
            "CRS string length must be in 1..={MAX_CRS_LEN}"
        )));
    }
    Ok(())
}

fn validate_projected_metric_crs_str(crs: &str) -> Result<(), GeoTerrainError> {
    validate_crs_string(crs)?;
    let info = CrsInfo::from_definition(crs.trim())
        .map_err(|e| GeoTerrainError::InvalidCrs(e.to_string()))?;
    validate_projected_metric_crs(&info)
}

pub(crate) fn validate_projected_metric_crs(crs: &CrsInfo) -> Result<(), GeoTerrainError> {
    let label = crs.definition();
    if crs.is_geographic {
        return Err(GeoTerrainError::InvalidCrs(format!(
            "geographic (angular/degree) CRS '{label}' is not supported; reproject the DEM to a projected metric CRS (e.g. UTM / EPSG:32610) before building terrain geometry"
        )));
    }
    validate_wkt_projected_metric(crs.wkt.trim(), label)
}

fn validate_wkt_projected_metric(wkt: &str, label: &str) -> Result<(), GeoTerrainError> {
    let Some((keyword, body)) = wkt_root_node(wkt) else {
        return Err(GeoTerrainError::InvalidCrs(format!(
            "CRS '{label}' has missing or malformed WKT; a projected metric CRS or explicit planar metric coordinate system is required"
        )));
    };
    let upper = keyword.to_ascii_uppercase();
    match upper.as_str() {
        "GEOGCS" | "GEOGCRS" | "GEOGRAPHICCRS" => Err(GeoTerrainError::InvalidCrs(format!(
            "geographic (angular/degree) CRS '{label}' is not supported; reproject the DEM to a projected metric CRS (e.g. UTM / EPSG:32610) before building terrain geometry"
        ))),
        "COMPD_CS" | "COMPOUNDCRS" => {
            for elem in wkt_top_level_elements(body) {
                if let Some((child_kw, _)) = wkt_root_node(elem) {
                    let child_upper = child_kw.to_ascii_uppercase();
                    if matches!(
                        child_upper.as_str(),
                        "GEOGCS"
                            | "GEOGCRS"
                            | "GEOGRAPHICCRS"
                            | "PROJCS"
                            | "PROJCRS"
                            | "LOCAL_CS"
                            | "ENGCRS"
                            | "ENGINEERINGCRS"
                            | "GEOCCS"
                            | "GEODCRS"
                            | "GEODETICCRS"
                    ) {
                        return validate_wkt_projected_metric(elem, label);
                    }
                }
            }
            Err(GeoTerrainError::InvalidCrs(format!(
                "compound CRS '{label}' has no recognizable horizontal projected metric CRS"
            )))
        }
        "PROJCS" | "PROJCRS" | "LOCAL_CS" | "ENGCRS" | "ENGINEERINGCRS" => {
            let Some((unit_name, to_meters)) = wkt_parse_linear_unit(body) else {
                return Err(GeoTerrainError::InvalidCrs(format!(
                    "CRS '{label}' does not declare linear metre units; require a projected metric CRS or explicit planar metric coordinates"
                )));
            };
            if !to_meters.is_finite() || (to_meters - 1.0).abs() > 1e-6 {
                return Err(GeoTerrainError::InvalidCrs(format!(
                    "CRS '{label}' uses non-metric linear unit '{unit_name}' ({to_meters} m/unit); require a projected metric CRS in metres"
                )));
            }
            Ok(())
        }
        _ => Err(GeoTerrainError::InvalidCrs(format!(
            "CRS '{label}' ({upper}) is not a projected or planar metric CRS; require a projected metric CRS (e.g. UTM / EPSG:32610)"
        ))),
    }
}

fn wkt_root_node(wkt: &str) -> Option<(&str, &str)> {
    let trimmed = wkt.trim();
    let bytes = trimmed.as_bytes();
    let mut in_quotes = false;
    let mut open_idx = None;
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'"' {
            in_quotes = !in_quotes;
        } else if !in_quotes && b == b'[' {
            open_idx = Some(idx);
            break;
        }
    }
    let open = open_idx?;
    let keyword = trimmed[..open].trim();
    if keyword.is_empty() {
        return None;
    }

    let mut depth = 0usize;
    let mut quote = false;
    let mut i = open;
    let mut close_idx = None;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' {
            if quote && i + 1 < bytes.len() && bytes[i + 1] == b'"' {
                i += 2;
                continue;
            }
            quote = !quote;
        } else if !quote {
            if b == b'[' {
                depth += 1;
            } else if b == b']' {
                depth -= 1;
                if depth == 0 {
                    close_idx = Some(i);
                    break;
                }
            }
        }
        i += 1;
    }
    let close = close_idx?;
    Some((keyword, &trimmed[open + 1..close]))
}

fn wkt_top_level_elements(body: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = body.as_bytes();
    let mut depth = 0usize;
    let mut quote = false;
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' {
            if quote && i + 1 < bytes.len() && bytes[i + 1] == b'"' {
                i += 2;
                continue;
            }
            quote = !quote;
        } else if !quote {
            match b {
                b'[' => depth += 1,
                b']' => depth = depth.saturating_sub(1),
                b',' if depth == 0 => {
                    out.push(body[start..i].trim());
                    start = i + 1;
                }
                _ => {}
            }
        }
        i += 1;
    }
    if start <= body.len() {
        let tail = body[start..].trim();
        if !tail.is_empty() {
            out.push(tail);
        }
    }
    out
}

fn wkt_parse_linear_unit(body: &str) -> Option<(String, f64)> {
    let parse_unit_node = |elem: &str| -> Option<(String, f64)> {
        let (kw, inner) = wkt_root_node(elem)?;
        if !kw.eq_ignore_ascii_case("UNIT") && !kw.eq_ignore_ascii_case("LENGTHUNIT") {
            return None;
        }
        let parts = wkt_top_level_elements(inner);
        if parts.len() < 2 {
            return None;
        }
        let name = parts[0]
            .trim()
            .trim_start_matches('"')
            .trim_end_matches('"')
            .to_owned();
        let factor = parts[1].trim().parse::<f64>().ok()?;
        Some((name, factor))
    };

    for elem in wkt_top_level_elements(body) {
        if let Some(unit) = parse_unit_node(elem) {
            return Some(unit);
        }
    }
    // WKT2 fallback: LENGTHUNIT nested inside CS[...]/AXIS[...].
    for elem in wkt_top_level_elements(body) {
        if let Some((kw, cs_body)) = wkt_root_node(elem)
            && kw.eq_ignore_ascii_case("CS")
        {
            for cs_elem in wkt_top_level_elements(cs_body) {
                if let Some(unit) = parse_unit_node(cs_elem) {
                    return Some(unit);
                }
                if let Some((ax_kw, ax_body)) = wkt_root_node(cs_elem)
                    && ax_kw.eq_ignore_ascii_case("AXIS")
                {
                    for ax_elem in wkt_top_level_elements(ax_body) {
                        if let Some(unit) = parse_unit_node(ax_elem) {
                            return Some(unit);
                        }
                    }
                }
            }
        }
    }
    None
}

fn validate_grid_geometry(
    ncols: usize,
    nrows: usize,
    xllcorner: f64,
    yllcorner: f64,
    cellsize_m: f64,
) -> Result<usize, GeoTerrainError> {
    if !(MIN_GRID_DIM..=MAX_GRID_DIM).contains(&ncols)
        || !(MIN_GRID_DIM..=MAX_GRID_DIM).contains(&nrows)
    {
        return Err(GeoTerrainError::InvalidGrid(format!(
            "grid dimensions {ncols}x{nrows} outside {MIN_GRID_DIM}..={MAX_GRID_DIM}"
        )));
    }
    if !cellsize_m.is_finite() || !(MIN_CELL_SIZE_M..=MAX_CELL_SIZE_M).contains(&cellsize_m) {
        return Err(GeoTerrainError::InvalidSpacing(format!(
            "cellsize_m {cellsize_m} must be finite and in [{MIN_CELL_SIZE_M}, {MAX_CELL_SIZE_M}]"
        )));
    }
    if !xllcorner.is_finite() || !yllcorner.is_finite() {
        return Err(GeoTerrainError::InvalidGrid(format!(
            "grid origin ({xllcorner}, {yllcorner}) must be finite"
        )));
    }
    let x_max = xllcorner + (ncols as f64) * cellsize_m;
    let y_max = yllcorner + (nrows as f64) * cellsize_m;
    if !x_max.is_finite()
        || !y_max.is_finite()
        || xllcorner + cellsize_m <= xllcorner
        || yllcorner + cellsize_m <= yllcorner
    {
        return Err(GeoTerrainError::InvalidGrid(
            "grid origin + extent loses precision or overflows f64".to_owned(),
        ));
    }
    ncols
        .checked_mul(nrows)
        .ok_or_else(|| GeoTerrainError::InvalidGrid("grid cell count overflow".to_owned()))
}

fn validate_elevation_slice(values: &[f64]) -> Result<(), GeoTerrainError> {
    for (idx, &v) in values.iter().enumerate() {
        if !v.is_finite() {
            return Err(GeoTerrainError::InvalidElevation(format!(
                "elevation at index {idx} is non-finite ({v})"
            )));
        }
        if v.abs() > MAX_ABS_ELEVATION_M {
            return Err(GeoTerrainError::InvalidElevation(format!(
                "elevation at index {idx} ({v} m) exceeds +/-{MAX_ABS_ELEVATION_M} m"
            )));
        }
    }
    Ok(())
}

fn build_or_ingest_raster(spec: &GeoTerrainSpec) -> Result<(GeoRaster, DemGrid), GeoTerrainError> {
    match &spec.source {
        TerrainDemSource::ExplicitGrid {
            ncols,
            nrows,
            xllcorner,
            yllcorner,
            cellsize_m,
            elevations_m,
        } => {
            validate_projected_metric_crs_str(&spec.crs)?;
            let expected =
                validate_grid_geometry(*ncols, *nrows, *xllcorner, *yllcorner, *cellsize_m)?;
            if elevations_m.len() != expected {
                return Err(GeoTerrainError::InvalidGrid(format!(
                    "elevations_m length {} does not match {ncols}x{nrows} ({expected})",
                    elevations_m.len()
                )));
            }
            validate_elevation_slice(elevations_m)?;
            let dem = DemGrid {
                ncols: *ncols,
                nrows: *nrows,
                xllcorner: *xllcorner,
                yllcorner: *yllcorner,
                cellsize: *cellsize_m,
                nodata: SYNTHETIC_NODATA,
                data: elevations_m.clone(),
            };
            let raster = GeoRaster::from_dem_grid(&dem, spec.crs.trim())
                .map_err(|e| GeoTerrainError::InvalidCrs(e.to_string()))?;
            validate_projected_metric_crs(raster.crs())?;
            Ok((raster, dem))
        }
        TerrainDemSource::Procedural {
            ncols,
            nrows,
            xllcorner,
            yllcorner,
            cellsize_m,
            profile,
        } => {
            validate_projected_metric_crs_str(&spec.crs)?;
            let expected =
                validate_grid_geometry(*ncols, *nrows, *xllcorner, *yllcorner, *cellsize_m)?;
            let data = generate_procedural_elevations(
                *ncols,
                *nrows,
                *xllcorner,
                *yllcorner,
                *cellsize_m,
                *profile,
                expected,
            )?;
            validate_elevation_slice(&data)?;
            let dem = DemGrid {
                ncols: *ncols,
                nrows: *nrows,
                xllcorner: *xllcorner,
                yllcorner: *yllcorner,
                cellsize: *cellsize_m,
                nodata: SYNTHETIC_NODATA,
                data,
            };
            let raster = GeoRaster::from_dem_grid(&dem, spec.crs.trim())
                .map_err(|e| GeoTerrainError::InvalidCrs(e.to_string()))?;
            validate_projected_metric_crs(raster.crs())?;
            Ok((raster, dem))
        }
        TerrainDemSource::GeoTiffPath(path) => {
            validate_path_safety(path, "geotiff_path").map_err(GeoTerrainError::Io)?;
            if !path.is_file() {
                return Err(GeoTerrainError::Io(format!(
                    "GeoTIFF file does not exist: {}",
                    path.display()
                )));
            }
            let raster = GeoRaster::open(path).map_err(|e| GeoTerrainError::Gis(e.to_string()))?;
            validate_projected_metric_crs(raster.crs())?;
            let (ncols, nrows) = raster.dims();
            let dem = raster
                .to_dem_grid()
                .map_err(|e| GeoTerrainError::Gis(e.to_string()))?;
            let expected =
                validate_grid_geometry(ncols, nrows, dem.xllcorner, dem.yllcorner, dem.cellsize)?;
            if dem.data.len() != expected {
                return Err(GeoTerrainError::InvalidGrid(format!(
                    "ingested GeoTIFF cell count {} does not match {ncols}x{nrows}",
                    dem.data.len()
                )));
            }
            for row in 0..nrows {
                for col in 0..ncols {
                    let Some(z) = raster.elev_at(col, row) else {
                        return Err(GeoTerrainError::InvalidElevation(format!(
                            "GeoTIFF contains NODATA or non-finite cell at ({col}, {row})"
                        )));
                    };
                    if z.abs() > MAX_ABS_ELEVATION_M {
                        return Err(GeoTerrainError::InvalidElevation(format!(
                            "GeoTIFF elevation {z} m at ({col}, {row}) exceeds +/-{MAX_ABS_ELEVATION_M} m"
                        )));
                    }
                }
            }
            Ok((raster, dem))
        }
    }
}

fn generate_procedural_elevations(
    ncols: usize,
    nrows: usize,
    xllcorner: f64,
    yllcorner: f64,
    cellsize_m: f64,
    profile: TerrainProfile,
    expected: usize,
) -> Result<Vec<f64>, GeoTerrainError> {
    let mut data = Vec::with_capacity(expected);
    match profile {
        TerrainProfile::InclinedPlane {
            base_elevation_m,
            slope_x,
            slope_y,
        } => {
            if !base_elevation_m.is_finite() || !slope_x.is_finite() || !slope_y.is_finite() {
                return Err(GeoTerrainError::InvalidElevation(
                    "inclined plane parameters must be finite".to_owned(),
                ));
            }
            let x0 = xllcorner + 0.5 * cellsize_m;
            let y0 = yllcorner + 0.5 * cellsize_m;
            for row in 0..nrows {
                let y = yllcorner + ((nrows - 1 - row) as f64 + 0.5) * cellsize_m;
                for col in 0..ncols {
                    let x = xllcorner + (col as f64 + 0.5) * cellsize_m;
                    let z = base_elevation_m + slope_x * (x - x0) + slope_y * (y - y0);
                    data.push(z);
                }
            }
        }
        TerrainProfile::AlpineRidge {
            base_elevation_m,
            relief_m,
            seed,
        } => {
            if !base_elevation_m.is_finite() || !relief_m.is_finite() || relief_m < 0.0 {
                return Err(GeoTerrainError::InvalidElevation(
                    "alpine ridge parameters must be finite with relief_m >= 0".to_owned(),
                ));
            }
            let phase_x = ((seed & 0xffff) as f64 / 65_536.0) * std::f64::consts::TAU;
            let phase_y = (((seed >> 16) & 0xffff) as f64 / 65_536.0) * std::f64::consts::TAU;
            for row in 0..nrows {
                let v = (nrows - 1 - row) as f64 / (nrows - 1) as f64;
                for col in 0..ncols {
                    let u = col as f64 / (ncols - 1) as f64;
                    let ridge =
                        1.0 - ((u - 0.5) * 2.0 + 0.18 * (v * std::f64::consts::TAU).sin()).abs();
                    let primary = ridge.max(0.0).powf(1.35);
                    let harmonics = 0.22
                        * (u * 3.0 * std::f64::consts::PI + phase_x).sin()
                        * (v * 2.0 * std::f64::consts::PI + phase_y).cos()
                        + 0.10 * ((u + v) * 5.0 * std::f64::consts::PI).cos();
                    let peak = (-((u - 0.52).powi(2) + (v - 0.58).powi(2)) / 0.08).exp();
                    let h = (0.55 * primary + 0.45 * peak + harmonics).max(0.0);
                    data.push(base_elevation_m + relief_m * h);
                }
            }
        }
        TerrainProfile::VolcanicCaldera {
            base_elevation_m,
            peak_height_m,
            crater_depth_m,
        } => {
            if !base_elevation_m.is_finite()
                || !peak_height_m.is_finite()
                || !crater_depth_m.is_finite()
                || peak_height_m < 0.0
                || crater_depth_m < 0.0
            {
                return Err(GeoTerrainError::InvalidElevation(
                    "volcanic caldera parameters must be finite and non-negative".to_owned(),
                ));
            }
            for row in 0..nrows {
                let v = (nrows - 1 - row) as f64 / (nrows - 1) as f64;
                for col in 0..ncols {
                    let u = col as f64 / (ncols - 1) as f64;
                    let r = (u - 0.5).hypot(v - 0.5);
                    let cone = peak_height_m * (-((r / 0.34).powi(2))).exp();
                    let crater = crater_depth_m * (-((r / 0.11).powi(2))).exp();
                    data.push(base_elevation_m + cone - crater);
                }
            }
        }
    }
    Ok(data)
}

fn compute_elevation_stats(dem: &DemGrid) -> Result<ElevationStats, GeoTerrainError> {
    let mut min_m = f64::INFINITY;
    let mut max_m = f64::NEG_INFINITY;
    let mut sum = 0.0_f64;
    let count = dem.data.len();
    for &z in &dem.data {
        if !z.is_finite() {
            return Err(GeoTerrainError::InvalidElevation(
                "non-finite elevation in DEM".to_owned(),
            ));
        }
        min_m = min_m.min(z);
        max_m = max_m.max(z);
        sum += z;
    }
    let mean_m = sum / count as f64;
    let var = dem
        .data
        .iter()
        .map(|&z| {
            let d = z - mean_m;
            d * d
        })
        .sum::<f64>()
        / count as f64;
    let std_dev_m = var.sqrt();
    let relief_m = max_m - min_m;
    if !mean_m.is_finite() || !std_dev_m.is_finite() || !relief_m.is_finite() {
        return Err(GeoTerrainError::InvalidElevation(
            "elevation statistics overflowed".to_owned(),
        ));
    }
    Ok(ElevationStats {
        min_m: normalize_zero(min_m),
        max_m: normalize_zero(max_m),
        mean_m: normalize_zero(mean_m),
        relief_m: normalize_zero(relief_m),
        std_dev_m: normalize_zero(std_dev_m),
        sample_count: count,
    })
}

/// Computes per-cell `(slope_deg, aspect_deg)` using Horn's 3x3 weighted gradient
/// with span-compensated one-sided differences on border cells so linear planes
/// yield exact analytic slope everywhere (including 2x2 grids).
fn compute_slope_aspect_grids(dem: &DemGrid) -> Result<(Vec<f64>, Vec<f64>), GeoTerrainError> {
    let mut slopes = Vec::with_capacity(dem.data.len());
    let mut aspects = Vec::with_capacity(dem.data.len());
    let last_col = dem.ncols - 1;
    let last_row = dem.nrows - 1;

    for row in 0..dem.nrows {
        let rn = row.saturating_sub(1);
        let rs = (row + 1).min(last_row);
        let dy_span = ((rs - rn) as f64) * dem.cellsize;
        for col in 0..dem.ncols {
            let cw = col.saturating_sub(1);
            let ce = (col + 1).min(last_col);
            let dx_span = ((ce - cw) as f64) * dem.cellsize;

            let at = |c: usize, r: usize| -> Result<f64, GeoTerrainError> {
                dem.elev_at(c, r).ok_or_else(|| {
                    GeoTerrainError::InvalidElevation(format!(
                        "missing/NODATA elevation at ({c}, {r})"
                    ))
                })
            };

            let a = at(cw, rn)?;
            let b = at(col, rn)?;
            let c = at(ce, rn)?;
            let d = at(cw, row)?;
            let f = at(ce, row)?;
            let g = at(cw, rs)?;
            let h = at(col, rs)?;
            let i = at(ce, rs)?;

            let dz_de = ((c + 2.0 * f + i) - (a + 2.0 * d + g)) / (4.0 * dx_span);
            let dz_dn = ((a + 2.0 * b + c) - (g + 2.0 * h + i)) / (4.0 * dy_span);
            if !dz_de.is_finite() || !dz_dn.is_finite() {
                return Err(GeoTerrainError::InvalidElevation(format!(
                    "non-finite gradient at ({col}, {row})"
                )));
            }
            let slope_deg = normalize_zero(dz_de.hypot(dz_dn).atan().to_degrees());
            let aspect_deg = normalize_zero(
                (-dz_de)
                    .atan2(-dz_dn)
                    .rem_euclid(std::f64::consts::TAU)
                    .to_degrees(),
            );
            slopes.push(slope_deg);
            aspects.push(aspect_deg);
        }
    }
    Ok((slopes, aspects))
}

fn compute_hillshade_grid(
    dem: &DemGrid,
    params: HillshadeParams,
) -> Result<Vec<f64>, GeoTerrainError> {
    let raw = compute_hillshade(dem, params).map_err(GeoTerrainError::Gis)?;
    let mut out = Vec::with_capacity(raw.len());
    for (idx, val) in raw.into_iter().enumerate() {
        let shade = val.ok_or_else(|| {
            GeoTerrainError::InvalidElevation(format!(
                "hillshade cell {idx} was NODATA or non-finite"
            ))
        })?;
        if !shade.is_finite() {
            return Err(GeoTerrainError::InvalidElevation(format!(
                "hillshade cell {idx} is non-finite"
            )));
        }
        out.push(normalize_zero(shade));
    }
    Ok(out)
}

fn summarize_slope_hillshade(
    slopes_deg: &[f64],
    hillshades: &[f64],
) -> Result<SlopeHillshadeStats, GeoTerrainError> {
    let n = slopes_deg.len() as f64;
    let min_slope = slopes_deg.iter().copied().fold(f64::INFINITY, f64::min);
    let max_slope = slopes_deg.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let mean_slope = slopes_deg.iter().sum::<f64>() / n;

    let min_hs = hillshades.iter().copied().fold(f64::INFINITY, f64::min);
    let max_hs = hillshades.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let mean_hs = hillshades.iter().sum::<f64>() / n;

    if ![min_slope, max_slope, mean_slope, min_hs, max_hs, mean_hs]
        .iter()
        .all(|v| v.is_finite())
    {
        return Err(GeoTerrainError::InvalidElevation(
            "slope/hillshade summary statistics non-finite".to_owned(),
        ));
    }

    Ok(SlopeHillshadeStats {
        min_slope_deg: normalize_zero(min_slope),
        max_slope_deg: normalize_zero(max_slope),
        mean_slope_deg: normalize_zero(mean_slope),
        min_hillshade: normalize_zero(min_hs),
        max_hillshade: normalize_zero(max_hs),
        mean_hillshade: normalize_zero(mean_hs),
    })
}

struct EvaluatedTransect {
    report: TransectReport,
    feature: GeoFeature,
    waypoints_crs: Vec<(f64, f64)>,
}

fn evaluate_transect(
    raster: &GeoRaster,
    dem: &DemGrid,
    slope_grid_deg: &[f64],
    aspect_grid_deg: &[f64],
    transect_opt: Option<&TransectSpec>,
) -> Result<EvaluatedTransect, GeoTerrainError> {
    let (x_left, y_north) = raster.cell_center(0, 0);
    let (x_right, y_south) = raster.cell_center(dem.ncols - 1, dem.nrows - 1);
    let bounds = raster.bounds();

    let (labels, coords_crs, sample_count, clearance_m) = match transect_opt {
        None => (
            vec!["sw_origin".to_owned(), "ne_summit".to_owned()],
            vec![(x_left, y_south), (x_right, y_north)],
            DEFAULT_TRANSECT_SAMPLES,
            2.0,
        ),
        Some(spec) => {
            if spec.waypoints.len() < 2 || spec.waypoints.len() > MAX_TRANSECT_WAYPOINTS {
                return Err(GeoTerrainError::InvalidTransect(format!(
                    "transect waypoint count {} must be in 2..={MAX_TRANSECT_WAYPOINTS}",
                    spec.waypoints.len()
                )));
            }
            if spec.sample_count < 2 || spec.sample_count > MAX_TRANSECT_SAMPLES {
                return Err(GeoTerrainError::InvalidTransect(format!(
                    "transect sample_count {} must be in 2..={MAX_TRANSECT_SAMPLES}",
                    spec.sample_count
                )));
            }
            if !spec.sightline_clearance_m.is_finite()
                || !(0.0..=MAX_SIGHTLINE_CLEARANCE_M).contains(&spec.sightline_clearance_m)
            {
                return Err(GeoTerrainError::InvalidTransect(format!(
                    "sightline_clearance_m {} must be finite and in [0, {MAX_SIGHTLINE_CLEARANCE_M}]",
                    spec.sightline_clearance_m
                )));
            }

            let mut seen_labels = BTreeSet::new();
            let mut labels = Vec::with_capacity(spec.waypoints.len());
            let mut coords = Vec::with_capacity(spec.waypoints.len());
            for wp in &spec.waypoints {
                validate_asset_name("waypoint label", &wp.label)
                    .map_err(|e| GeoTerrainError::InvalidTransect(e.to_string()))?;
                if !seen_labels.insert(wp.label.as_str()) {
                    return Err(GeoTerrainError::InvalidTransect(format!(
                        "duplicate transect waypoint label '{}'",
                        wp.label
                    )));
                }
                if !wp.x.is_finite() || !wp.y.is_finite() {
                    return Err(GeoTerrainError::InvalidTransect(format!(
                        "waypoint '{}' coordinates ({}, {}) must be finite",
                        wp.label, wp.x, wp.y
                    )));
                }
                let (cx, cy) = match spec.coord_space {
                    TransectCoordSpace::Normalized => {
                        if !(0.0..=1.0).contains(&wp.x) || !(0.0..=1.0).contains(&wp.y) {
                            return Err(GeoTerrainError::InvalidTransect(format!(
                                "normalized waypoint '{}' ({}, {}) outside [0.0, 1.0]",
                                wp.label, wp.x, wp.y
                            )));
                        }
                        (
                            x_left + wp.x * (x_right - x_left),
                            y_south + wp.y * (y_north - y_south),
                        )
                    }
                    TransectCoordSpace::Crs => {
                        if !bounds.contains(wp.x, wp.y) {
                            return Err(GeoTerrainError::InvalidTransect(format!(
                                "CRS waypoint '{}' ({}, {}) outside DEM bounds [{}, {}] x [{}, {}]",
                                wp.label,
                                wp.x,
                                wp.y,
                                bounds.min_x,
                                bounds.max_x,
                                bounds.min_y,
                                bounds.max_y
                            )));
                        }
                        (wp.x, wp.y)
                    }
                };
                labels.push(wp.label.clone());
                coords.push((cx, cy));
            }
            (
                labels,
                coords,
                spec.sample_count,
                spec.sightline_clearance_m,
            )
        }
    };

    let mut seg_cum = Vec::with_capacity(coords_crs.len());
    seg_cum.push(0.0_f64);
    let mut total_distance_m = 0.0_f64;
    for pair in coords_crs.windows(2) {
        let len = (pair[1].0 - pair[0].0).hypot(pair[1].1 - pair[0].1);
        if !len.is_finite() {
            return Err(GeoTerrainError::InvalidTransect(
                "transect segment length overflowed".to_owned(),
            ));
        }
        total_distance_m += len;
        seg_cum.push(total_distance_m);
    }
    if !total_distance_m.is_finite() || total_distance_m <= 1e-9 {
        return Err(GeoTerrainError::InvalidTransect(
            "transect polyline must have strictly positive total length".to_owned(),
        ));
    }

    let mut samples = Vec::with_capacity(sample_count);
    let mut min_elev = f64::INFINITY;
    let mut max_elev = f64::NEG_INFINITY;
    let mut elevation_gain_m = 0.0_f64;
    let mut elevation_loss_m = 0.0_f64;

    for idx in 0..sample_count {
        let dist = if idx + 1 == sample_count {
            total_distance_m
        } else {
            total_distance_m * (idx as f64) / ((sample_count - 1) as f64)
        };
        let (x, y) = interpolate_polyline(&coords_crs, &seg_cum, dist);
        let elev = raster.sample_bilinear(x, y).ok_or_else(|| {
            GeoTerrainError::InvalidTransect(format!(
                "transect sample {idx} at ({x}, {y}) fell outside DEM or on NODATA"
            ))
        })?;
        let (slope_deg, aspect_deg) =
            sample_slope_aspect_deg(raster, dem, slope_grid_deg, aspect_grid_deg, x, y);
        let grade_pct = if let Some(prev) = samples.last() {
            let prev: &ProfileSample = prev;
            let ds = dist - prev.distance_m;
            let dz = elev - prev.elevation_m;
            if dz > 0.0 {
                elevation_gain_m += dz;
            } else {
                elevation_loss_m += -dz;
            }
            if ds > 1e-12 {
                normalize_zero(100.0 * dz / ds)
            } else {
                0.0
            }
        } else {
            0.0
        };
        min_elev = min_elev.min(elev);
        max_elev = max_elev.max(elev);
        samples.push(ProfileSample {
            sample_index: idx,
            distance_m: normalize_zero(dist),
            x: normalize_zero(x),
            y: normalize_zero(y),
            elevation_m: normalize_zero(elev),
            slope_deg,
            aspect_deg,
            grade_pct,
        });
    }

    let first = coords_crs[0];
    let last = coords_crs[coords_crs.len() - 1];
    let step_m = (0.5 * dem.cellsize).max(MIN_CELL_SIZE_M);
    let los = line_of_sight(
        dem,
        [first.0, first.1],
        clearance_m,
        [last.0, last.1],
        clearance_m,
        step_m,
    )
    .map_err(GeoTerrainError::Gis)?;

    let mut props = BTreeMap::new();
    props.insert("kind".to_owned(), "terrain_transect".to_owned());
    props.insert("waypoints".to_owned(), labels.join(","));
    let feature = GeoFeature {
        fid: 1,
        geometry: GeoGeometry::LineString(coords_crs.clone()),
        properties: props,
    };

    let report = TransectReport {
        waypoint_labels: labels,
        total_distance_m: normalize_zero(total_distance_m),
        min_elevation_m: normalize_zero(min_elev),
        max_elevation_m: normalize_zero(max_elev),
        elevation_gain_m: normalize_zero(elevation_gain_m),
        elevation_loss_m: normalize_zero(elevation_loss_m),
        line_of_sight: los,
        samples,
    };

    Ok(EvaluatedTransect {
        report,
        feature,
        waypoints_crs: coords_crs,
    })
}

fn interpolate_polyline(coords: &[(f64, f64)], cum_dist: &[f64], target_dist: f64) -> (f64, f64) {
    let last_idx = coords.len() - 1;
    if target_dist <= 0.0 {
        return coords[0];
    }
    if target_dist >= cum_dist[last_idx] {
        return coords[last_idx];
    }
    for i in 0..last_idx {
        let d0 = cum_dist[i];
        let d1 = cum_dist[i + 1];
        if target_dist <= d1 && d1 > d0 {
            let t = ((target_dist - d0) / (d1 - d0)).clamp(0.0, 1.0);
            return (
                coords[i].0 + t * (coords[i + 1].0 - coords[i].0),
                coords[i].1 + t * (coords[i + 1].1 - coords[i].1),
            );
        }
    }
    coords[last_idx]
}

fn sample_slope_aspect_deg(
    raster: &GeoRaster,
    dem: &DemGrid,
    slope_grid_deg: &[f64],
    aspect_grid_deg: &[f64],
    x: f64,
    y: f64,
) -> (f64, f64) {
    let (x_left, y_north) = raster.cell_center(0, 0);
    let (x_right, y_south) = raster.cell_center(dem.ncols - 1, dem.nrows - 1);
    let hx = 0.25 * dem.cellsize;
    let hy = 0.25 * dem.cellsize;

    // Use GeoRaster::slope_aspect_rad on strictly interior points where its
    // +/- 0.25*cellsize stencil stays inside the cell-center footprint (avoiding
    // flat half-cell border clamping).
    if x >= x_left + hx
        && x <= x_right - hx
        && y >= y_south + hy
        && y <= y_north - hy
        && let Some((s_rad, a_rad)) = raster.slope_aspect_rad(x, y)
    {
        return (
            normalize_zero(s_rad.to_degrees()),
            normalize_zero(a_rad.to_degrees()),
        );
    }

    // Span-compensated one-sided/asymmetric stencil clamped to the cell-center
    // footprint so linear planes produce exact analytic slope at edges and corners.
    let cx = x.clamp(x_left, x_right);
    let cy = y.clamp(y_south, y_north);
    let x_lo = (cx - hx).max(x_left);
    let x_hi = (cx + hx).min(x_right);
    let y_lo = (cy - hy).max(y_south);
    let y_hi = (cy + hy).min(y_north);
    let dx = x_hi - x_lo;
    let dy = y_hi - y_lo;
    if dx > 1e-12
        && dy > 1e-12
        && let (Some(zx1), Some(zx0), Some(zy1), Some(zy0)) = (
            raster.sample_bilinear(x_hi, cy),
            raster.sample_bilinear(x_lo, cy),
            raster.sample_bilinear(cx, y_hi),
            raster.sample_bilinear(cx, y_lo),
        )
    {
        let dz_dx = (zx1 - zx0) / dx;
        let dz_dy = (zy1 - zy0) / dy;
        if dz_dx.is_finite() && dz_dy.is_finite() {
            let slope_deg = normalize_zero(dz_dx.hypot(dz_dy).atan().to_degrees());
            let aspect_deg = normalize_zero(
                (-dz_dx)
                    .atan2(-dz_dy)
                    .rem_euclid(std::f64::consts::TAU)
                    .to_degrees(),
            );
            return (slope_deg, aspect_deg);
        }
    }

    nearest_cell_slope_aspect(dem, slope_grid_deg, aspect_grid_deg, x, y)
}

fn nearest_cell_slope_aspect(
    dem: &DemGrid,
    slope_grid_deg: &[f64],
    aspect_grid_deg: &[f64],
    x: f64,
    y: f64,
) -> (f64, f64) {
    let fx = ((x - dem.xllcorner) / dem.cellsize - 0.5)
        .round()
        .clamp(0.0, (dem.ncols - 1) as f64) as usize;
    let fy_from_south = ((y - dem.yllcorner) / dem.cellsize - 0.5)
        .round()
        .clamp(0.0, (dem.nrows - 1) as f64) as usize;
    let row = (dem.nrows - 1) - fy_from_south;
    let idx = row * dem.ncols + fx;
    (slope_grid_deg[idx], aspect_grid_deg[idx])
}

/// Triangulates the DEM into a verified manifold `mesh_kernel::halfedge::Mesh`
/// and formats deterministic Wavefront OBJ text.
fn build_manifold_terrain_mesh(
    asset_name: &str,
    crs_definition: &str,
    dem: &DemGrid,
    vertical_exaggeration: f64,
) -> Result<(Mesh, TerrainMeshSummary, String), GeoTerrainError> {
    let (ncols, nrows) = (dem.ncols, dem.nrows);
    let vertex_count = ncols
        .checked_mul(nrows)
        .ok_or_else(|| GeoTerrainError::Mesh("vertex count overflow".to_owned()))?;
    let quad_count = (ncols - 1)
        .checked_mul(nrows - 1)
        .ok_or_else(|| GeoTerrainError::Mesh("quad count overflow".to_owned()))?;
    let triangle_count = quad_count
        .checked_mul(2)
        .ok_or_else(|| GeoTerrainError::Mesh("triangle count overflow".to_owned()))?;

    let mut vertices = Vec::with_capacity(vertex_count);
    let mut min_xyz = [f64::INFINITY; 3];
    let mut max_xyz = [f64::NEG_INFINITY; 3];

    for row in 0..nrows {
        let y = ((nrows - 1 - row) as f64) * dem.cellsize;
        for col in 0..ncols {
            let x = (col as f64) * dem.cellsize;
            let raw_z = dem.elev_at(col, row).ok_or_else(|| {
                GeoTerrainError::InvalidElevation(format!(
                    "missing elevation at ({col}, {row}) during triangulation"
                ))
            })?;
            let z = raw_z * vertical_exaggeration;
            if !x.is_finite() || !y.is_finite() || !z.is_finite() {
                return Err(GeoTerrainError::Mesh(format!(
                    "non-finite vertex coordinate at ({col}, {row})"
                )));
            }
            let v = Vec3::new(normalize_zero(x), normalize_zero(y), normalize_zero(z));
            min_xyz[0] = min_xyz[0].min(v.x);
            min_xyz[1] = min_xyz[1].min(v.y);
            min_xyz[2] = min_xyz[2].min(v.z);
            max_xyz[0] = max_xyz[0].max(v.x);
            max_xyz[1] = max_xyz[1].max(v.y);
            max_xyz[2] = max_xyz[2].max(v.z);
            vertices.push(v);
        }
    }

    let mut triangles = Vec::with_capacity(triangle_count);
    for row in 0..(nrows - 1) {
        for col in 0..(ncols - 1) {
            let nw = row * ncols + col;
            let ne = row * ncols + (col + 1);
            let sw = (row + 1) * ncols + col;
            let se = (row + 1) * ncols + (col + 1);
            // Counter-clockwise winding viewed from +Z yields upward normals.
            triangles.push([sw, se, ne]);
            triangles.push([sw, ne, nw]);
        }
    }

    let mesh = Mesh::from_triangles(vertices, &triangles)
        .map_err(|e| GeoTerrainError::Mesh(format!("mesh-kernel rejected triangulation: {e}")))?;

    let (boundary_edge_count, euler_characteristic) = verify_manifold_surface(&mesh, ncols, nrows)?;

    // Compute deterministic area-weighted smooth vertex normals.
    let mut normals = vec![Vec3::new(0.0, 0.0, 0.0); mesh.vertices.len()];
    for &[i0, i1, i2] in &triangles {
        let p0 = mesh.vertices[i0];
        let p1 = mesh.vertices[i1];
        let p2 = mesh.vertices[i2];
        let cross = (p1 - p0).cross(p2 - p0);
        if !cross.z.is_finite() || cross.z <= 0.0 {
            return Err(GeoTerrainError::Mesh(format!(
                "degenerate or inverted triangle [{i0}, {i1}, {i2}] with normal.z={}",
                cross.z
            )));
        }
        normals[i0] = normals[i0] + cross;
        normals[i1] = normals[i1] + cross;
        normals[i2] = normals[i2] + cross;
    }
    for n in &mut normals {
        let unit = n.normalized();
        if !unit.x.is_finite() || !unit.y.is_finite() || !unit.z.is_finite() || unit.z <= 0.0 {
            return Err(GeoTerrainError::Mesh(
                "invalid vertex normal computed during OBJ export".to_owned(),
            ));
        }
        *n = Vec3::new(
            normalize_zero(unit.x),
            normalize_zero(unit.y),
            normalize_zero(unit.z),
        );
    }

    let aabb = TerrainAabb {
        min: [
            normalize_zero(min_xyz[0]),
            normalize_zero(min_xyz[1]),
            normalize_zero(min_xyz[2]),
        ],
        max: [
            normalize_zero(max_xyz[0]),
            normalize_zero(max_xyz[1]),
            normalize_zero(max_xyz[2]),
        ],
    };
    let mesh_kernel_sha256 = sha256_hex(&mesh.to_bytes());

    let mut obj = String::with_capacity(vertex_count * 72 + triangle_count * 32);
    let _ = writeln!(obj, "# Forge Geo Terrain Bridge Wavefront OBJ");
    let _ = writeln!(obj, "# schema: {GEO_TERRAIN_SCHEMA}");
    let _ = writeln!(obj, "# asset_name: {asset_name}");
    let _ = writeln!(obj, "# crs: {crs_definition}");
    let _ = writeln!(obj, "# grid: {ncols}x{nrows}");
    let _ = writeln!(obj, "# cellsize_m: {}", normalize_zero(dem.cellsize));
    let _ = writeln!(
        obj,
        "# vertical_exaggeration: {}",
        normalize_zero(vertical_exaggeration)
    );
    let _ = writeln!(
        obj,
        "# aabb_min: {:.6} {:.6} {:.6}",
        aabb.min[0], aabb.min[1], aabb.min[2]
    );
    let _ = writeln!(
        obj,
        "# aabb_max: {:.6} {:.6} {:.6}",
        aabb.max[0], aabb.max[1], aabb.max[2]
    );
    let _ = writeln!(obj, "o {asset_name}_terrain");
    for v in &mesh.vertices {
        let _ = writeln!(obj, "v {:.6} {:.6} {:.6}", v.x, v.y, v.z);
    }
    for n in &normals {
        let _ = writeln!(obj, "vn {:.6} {:.6} {:.6}", n.x, n.y, n.z);
    }
    for &[i0, i1, i2] in &triangles {
        let a = i0 + 1;
        let b = i1 + 1;
        let c = i2 + 1;
        let _ = writeln!(obj, "f {a}//{a} {b}//{b} {c}//{c}");
    }

    let summary = TerrainMeshSummary {
        vertex_count,
        triangle_count,
        boundary_edge_count,
        euler_characteristic,
        is_manifold: true,
        aabb,
        mesh_kernel_sha256,
    };

    Ok((mesh, summary, obj))
}

/// Strictly validates open-surface 2-manifold topology on the half-edge terrain mesh.
fn verify_manifold_surface(
    mesh: &Mesh,
    ncols: usize,
    nrows: usize,
) -> Result<(usize, i128), GeoTerrainError> {
    let expected_vertices = ncols * nrows;
    let expected_faces = 2 * (ncols - 1) * (nrows - 1);
    let expected_boundary = 2 * (ncols - 1) + 2 * (nrows - 1);

    if mesh.vertices.len() != expected_vertices || mesh.faces.len() != expected_faces {
        return Err(GeoTerrainError::Mesh(format!(
            "unexpected mesh counts: V={} (exp {expected_vertices}), F={} (exp {expected_faces})",
            mesh.vertices.len(),
            mesh.faces.len()
        )));
    }
    if mesh.halfedges.len() != expected_faces * 3 {
        return Err(GeoTerrainError::Mesh("half-edge count mismatch".to_owned()));
    }

    let mut undirected_counts: BTreeMap<(usize, usize), usize> = BTreeMap::new();
    let mut boundary_edges = 0usize;

    for (he_idx, he) in mesh.halfedges.iter().enumerate() {
        let next = mesh
            .halfedges
            .get(he.next)
            .ok_or_else(|| GeoTerrainError::Mesh("invalid half-edge next pointer".to_owned()))?;
        let key = (he.origin.min(next.origin), he.origin.max(next.origin));
        *undirected_counts.entry(key).or_default() += 1;

        match he.twin {
            None => boundary_edges += 1,
            Some(twin_idx) => {
                let twin = mesh.halfedges.get(twin_idx).ok_or_else(|| {
                    GeoTerrainError::Mesh("invalid half-edge twin pointer".to_owned())
                })?;
                let twin_next = mesh
                    .halfedges
                    .get(twin.next)
                    .ok_or_else(|| GeoTerrainError::Mesh("invalid twin next pointer".to_owned()))?;
                if twin.twin != Some(he_idx)
                    || twin.origin != next.origin
                    || twin_next.origin != he.origin
                {
                    return Err(GeoTerrainError::Mesh(
                        "non-consistent half-edge twin orientation".to_owned(),
                    ));
                }
            }
        }
    }

    for (&edge, &count) in &undirected_counts {
        if count != 1 && count != 2 {
            return Err(GeoTerrainError::Mesh(format!(
                "non-manifold edge {edge:?} shared by {count} faces"
            )));
        }
    }
    let single_incidence_edges = undirected_counts.values().filter(|&&c| c == 1).count();
    if boundary_edges != single_incidence_edges || boundary_edges != expected_boundary {
        return Err(GeoTerrainError::Mesh(format!(
            "boundary edge mismatch: unpaired={boundary_edges}, single={single_incidence_edges}, expected={expected_boundary}"
        )));
    }

    let euler = mesh.euler_characteristic();
    if euler != 1 {
        return Err(GeoTerrainError::Mesh(format!(
            "expected disk Euler characteristic 1, got {euler}"
        )));
    }

    Ok((boundary_edges, euler))
}

fn hypsometric_color(t: f64) -> [f64; 3] {
    let t = if t.is_nan() { 0.5 } else { t.clamp(0.0, 1.0) };
    for pair in HYPSOMETRIC_STOPS.windows(2) {
        let (t0, c0) = pair[0];
        let (t1, c1) = pair[1];
        if t <= t1 {
            let frac = if t1 > t0 { (t - t0) / (t1 - t0) } else { 0.0 };
            return [
                f64::from(c0[0]) + (f64::from(c1[0]) - f64::from(c0[0])) * frac,
                f64::from(c0[1]) + (f64::from(c1[1]) - f64::from(c0[1])) * frac,
                f64::from(c0[2]) + (f64::from(c1[2]) - f64::from(c0[2])) * frac,
            ];
        }
    }
    let last = HYPSOMETRIC_STOPS[HYPSOMETRIC_STOPS.len() - 1].1;
    [f64::from(last[0]), f64::from(last[1]), f64::from(last[2])]
}

fn bilinear_grid(values: &[f64], ncols: usize, nrows: usize, u: f64, v_from_south: f64) -> f64 {
    let fx = (u.clamp(0.0, 1.0)) * ((ncols - 1) as f64);
    let fy = (1.0 - v_from_south.clamp(0.0, 1.0)) * ((nrows - 1) as f64);
    let c0 = (fx.floor() as usize).min(ncols - 1);
    let r0 = (fy.floor() as usize).min(nrows - 1);
    let c1 = (c0 + 1).min(ncols - 1);
    let r1 = (r0 + 1).min(nrows - 1);
    let tx = fx - (c0 as f64);
    let ty = fy - (r0 as f64);
    let z00 = values[r0 * ncols + c0];
    let z10 = values[r0 * ncols + c1];
    let z01 = values[r1 * ncols + c0];
    let z11 = values[r1 * ncols + c1];
    let top = z00 * (1.0 - tx) + z10 * tx;
    let bot = z01 * (1.0 - tx) + z11 * tx;
    top * (1.0 - ty) + bot * ty
}

fn render_relief_preview(
    raster: &GeoRaster,
    dem: &DemGrid,
    stats: &ElevationStats,
    hillshade_grid: &[f64],
    width: u32,
    height: u32,
    transect_crs: Option<&[(f64, f64)]>,
) -> Result<Vec<u8>, GeoTerrainError> {
    let (w, h) = (width as usize, height as usize);
    let (x_left, y_north) = raster.cell_center(0, 0);
    let (x_right, y_south) = raster.cell_center(dem.ncols - 1, dem.nrows - 1);
    let span_x = x_right - x_left;
    let span_y = y_north - y_south;
    let relief = stats.relief_m;

    let mut rgba = Vec::with_capacity(w * h * 4);
    for py in 0..h {
        let v = 1.0 - (py as f64) / ((h - 1) as f64);
        let cy = y_south + v * span_y;
        for px in 0..w {
            let u = (px as f64) / ((w - 1) as f64);
            let cx = x_left + u * span_x;
            let elev = raster
                .sample_bilinear(cx, cy)
                .unwrap_or_else(|| bilinear_grid(&dem.data, dem.ncols, dem.nrows, u, v));
            let t = if relief > 1e-12 {
                ((elev - stats.min_m) / relief).clamp(0.0, 1.0)
            } else {
                0.5
            };
            let hs = bilinear_grid(hillshade_grid, dem.ncols, dem.nrows, u, v).clamp(0.0, 1.0);
            let shade_gain = 0.35 + 0.65 * hs;
            let base = hypsometric_color(t);
            let r = (base[0] * shade_gain).round().clamp(0.0, 255.0) as u8;
            let g = (base[1] * shade_gain).round().clamp(0.0, 255.0) as u8;
            let b = (base[2] * shade_gain).round().clamp(0.0, 255.0) as u8;
            rgba.extend_from_slice(&[r, g, b, 255]);
        }
    }

    if let Some(waypoints) = transect_crs
        && span_x.abs() > 1e-12
        && span_y.abs() > 1e-12
    {
        let to_pixel = |(cx, cy): (f64, f64)| -> (i32, i32) {
            let u = ((cx - x_left) / span_x).clamp(0.0, 1.0);
            let v = ((cy - y_south) / span_y).clamp(0.0, 1.0);
            let px = (u * ((w - 1) as f64)).round() as i32;
            let py = ((1.0 - v) * ((h - 1) as f64)).round() as i32;
            (px, py)
        };
        let line_color = [215, 38, 48, 255];
        for pair in waypoints.windows(2) {
            let (x0, y0) = to_pixel(pair[0]);
            let (x1, y1) = to_pixel(pair[1]);
            draw_bresenham_line(&mut rgba, w, h, x0, y0, x1, y1, line_color);
        }
        for &pt in waypoints {
            let (px, py) = to_pixel(pt);
            for dy in -1..=1 {
                for dx in -1..=1 {
                    let color = if dx == 0 && dy == 0 {
                        [215, 38, 48, 255]
                    } else {
                        [255, 255, 255, 255]
                    };
                    set_pixel(&mut rgba, w, h, px + dx, py + dy, color);
                }
            }
        }
    }

    Ok(rgba)
}

fn set_pixel(rgba: &mut [u8], width: usize, height: usize, x: i32, y: i32, color: [u8; 4]) {
    if x < 0 || y < 0 {
        return;
    }
    let (ux, uy) = (x as usize, y as usize);
    if ux >= width || uy >= height {
        return;
    }
    let off = (uy * width + ux) * 4;
    rgba[off..off + 4].copy_from_slice(&color);
}

#[allow(clippy::too_many_arguments)]
fn draw_bresenham_line(
    rgba: &mut [u8],
    width: usize,
    height: usize,
    mut x0: i32,
    mut y0: i32,
    x1: i32,
    y1: i32,
    color: [u8; 4],
) {
    let dx = (x1 - x0).abs();
    let sx = if x0 < x1 { 1 } else { -1 };
    let dy = -(y1 - y0).abs();
    let sy = if y0 < y1 { 1 } else { -1 };
    let mut err = dx + dy;
    loop {
        set_pixel(rgba, width, height, x0, y0, color);
        if x0 == x1 && y0 == y1 {
            break;
        }
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            x0 += sx;
        }
        if e2 <= dx {
            err += dx;
            y0 += sy;
        }
    }
}

fn format_profile_csv(samples: &[ProfileSample]) -> String {
    let mut out =
        String::from("sample_index,distance_m,x,y,elevation_m,slope_deg,aspect_deg,grade_pct\n");
    for s in samples {
        let _ = writeln!(
            out,
            "{},{},{},{},{},{},{},{}",
            s.sample_index,
            normalize_zero(s.distance_m),
            normalize_zero(s.x),
            normalize_zero(s.y),
            normalize_zero(s.elevation_m),
            normalize_zero(s.slope_deg),
            normalize_zero(s.aspect_deg),
            normalize_zero(s.grade_pct),
        );
    }
    out
}

struct MetadataJsonInput<'a> {
    spec: &'a GeoTerrainSpec,
    raster: &'a GeoRaster,
    dem: &'a DemGrid,
    elevation_stats: &'a ElevationStats,
    slope_hillshade: &'a SlopeHillshadeStats,
    mesh_summary: &'a TerrainMeshSummary,
    transect: &'a TransectReport,
    transect_feature: &'a GeoFeature,
    dem_uri: &'a str,
    mesh_uri: &'a str,
    png_uri: &'a str,
    csv_uri: &'a str,
    metadata_uri: &'a str,
    mesh_file: &'a str,
    png_file: &'a str,
    csv_file: &'a str,
    metadata_file: &'a str,
    dem_sha256: &'a str,
    mesh_sha256: &'a str,
    png_sha256: &'a str,
    csv_sha256: &'a str,
}

fn json_obj(entries: Vec<(&str, JsonValue)>) -> JsonValue {
    let mut map = BTreeMap::new();
    for (k, v) in entries {
        map.insert(k.to_owned(), v);
    }
    JsonValue::Object(map)
}

fn json_f64(v: f64) -> JsonValue {
    JsonValue::Float(normalize_zero(v))
}

fn json_usize(v: usize) -> JsonValue {
    JsonValue::Int(i64::try_from(v).unwrap_or(i64::MAX))
}

fn build_metadata_json(input: MetadataJsonInput<'_>) -> Result<String, GeoTerrainError> {
    let bounds = input.raster.bounds();
    let los = input.transect.line_of_sight;
    let waypoint_vertex_count = match &input.transect_feature.geometry {
        GeoGeometry::LineString(pts) => pts.len(),
        _ => 0,
    };

    let root = json_obj(vec![
        ("schema", JsonValue::String(GEO_TERRAIN_SCHEMA.to_owned())),
        (
            "asset_name",
            JsonValue::String(input.spec.asset_name.clone()),
        ),
        (
            "crs",
            json_obj(vec![
                (
                    "code",
                    match input.raster.crs_code() {
                        Some(code) => JsonValue::String(code.to_owned()),
                        None => JsonValue::Null,
                    },
                ),
                (
                    "definition",
                    JsonValue::String(input.raster.crs_definition().to_owned()),
                ),
                (
                    "is_geographic",
                    JsonValue::Bool(input.raster.crs().is_geographic),
                ),
            ]),
        ),
        (
            "grid",
            json_obj(vec![
                ("ncols", json_usize(input.dem.ncols)),
                ("nrows", json_usize(input.dem.nrows)),
                ("cellsize_m", json_f64(input.dem.cellsize)),
                ("xllcorner", json_f64(input.dem.xllcorner)),
                ("yllcorner", json_f64(input.dem.yllcorner)),
                (
                    "vertical_exaggeration",
                    json_f64(input.spec.vertical_exaggeration),
                ),
                (
                    "bounds",
                    json_obj(vec![
                        ("min_x", json_f64(bounds.min_x)),
                        ("min_y", json_f64(bounds.min_y)),
                        ("max_x", json_f64(bounds.max_x)),
                        ("max_y", json_f64(bounds.max_y)),
                    ]),
                ),
            ]),
        ),
        (
            "elevation_stats",
            json_obj(vec![
                ("min_m", json_f64(input.elevation_stats.min_m)),
                ("max_m", json_f64(input.elevation_stats.max_m)),
                ("mean_m", json_f64(input.elevation_stats.mean_m)),
                ("relief_m", json_f64(input.elevation_stats.relief_m)),
                ("std_dev_m", json_f64(input.elevation_stats.std_dev_m)),
                (
                    "sample_count",
                    json_usize(input.elevation_stats.sample_count),
                ),
            ]),
        ),
        (
            "slope_hillshade",
            json_obj(vec![
                (
                    "min_slope_deg",
                    json_f64(input.slope_hillshade.min_slope_deg),
                ),
                (
                    "max_slope_deg",
                    json_f64(input.slope_hillshade.max_slope_deg),
                ),
                (
                    "mean_slope_deg",
                    json_f64(input.slope_hillshade.mean_slope_deg),
                ),
                (
                    "min_hillshade",
                    json_f64(input.slope_hillshade.min_hillshade),
                ),
                (
                    "max_hillshade",
                    json_f64(input.slope_hillshade.max_hillshade),
                ),
                (
                    "mean_hillshade",
                    json_f64(input.slope_hillshade.mean_hillshade),
                ),
                ("azimuth_deg", json_f64(input.spec.hillshade.azimuth_deg)),
                ("altitude_deg", json_f64(input.spec.hillshade.altitude_deg)),
                ("z_factor", json_f64(input.spec.hillshade.z_factor)),
            ]),
        ),
        (
            "mesh",
            json_obj(vec![
                ("vertex_count", json_usize(input.mesh_summary.vertex_count)),
                (
                    "triangle_count",
                    json_usize(input.mesh_summary.triangle_count),
                ),
                (
                    "boundary_edge_count",
                    json_usize(input.mesh_summary.boundary_edge_count),
                ),
                (
                    "euler_characteristic",
                    JsonValue::Int(
                        i64::try_from(input.mesh_summary.euler_characteristic).unwrap_or(1),
                    ),
                ),
                (
                    "is_manifold",
                    JsonValue::Bool(input.mesh_summary.is_manifold),
                ),
                (
                    "aabb_min",
                    JsonValue::Array(
                        input
                            .mesh_summary
                            .aabb
                            .min
                            .iter()
                            .copied()
                            .map(json_f64)
                            .collect(),
                    ),
                ),
                (
                    "aabb_max",
                    JsonValue::Array(
                        input
                            .mesh_summary
                            .aabb
                            .max
                            .iter()
                            .copied()
                            .map(json_f64)
                            .collect(),
                    ),
                ),
                (
                    "mesh_kernel_sha256",
                    JsonValue::String(input.mesh_summary.mesh_kernel_sha256.clone()),
                ),
            ]),
        ),
        (
            "transect",
            json_obj(vec![
                ("waypoint_count", json_usize(waypoint_vertex_count)),
                (
                    "waypoints",
                    JsonValue::Array(
                        input
                            .transect
                            .waypoint_labels
                            .iter()
                            .cloned()
                            .map(JsonValue::String)
                            .collect(),
                    ),
                ),
                ("sample_count", json_usize(input.transect.samples.len())),
                (
                    "total_distance_m",
                    json_f64(input.transect.total_distance_m),
                ),
                ("min_elevation_m", json_f64(input.transect.min_elevation_m)),
                ("max_elevation_m", json_f64(input.transect.max_elevation_m)),
                (
                    "elevation_gain_m",
                    json_f64(input.transect.elevation_gain_m),
                ),
                (
                    "elevation_loss_m",
                    json_f64(input.transect.elevation_loss_m),
                ),
                (
                    "line_of_sight",
                    json_obj(vec![
                        ("visible", JsonValue::Bool(los.visible)),
                        ("distance_m", json_f64(los.distance_m)),
                        (
                            "first_obstruction_t",
                            match los.first_obstruction_t {
                                Some(t) => json_f64(t),
                                None => JsonValue::Null,
                            },
                        ),
                        ("max_obstruction_m", json_f64(los.max_obstruction_m)),
                        ("sample_count", json_usize(los.sample_count)),
                    ]),
                ),
            ]),
        ),
        (
            "preview",
            json_obj(vec![
                ("width", JsonValue::Int(i64::from(input.spec.preview_width))),
                (
                    "height",
                    JsonValue::Int(i64::from(input.spec.preview_height)),
                ),
                (
                    "draw_transect_overlay",
                    JsonValue::Bool(input.spec.draw_transect_overlay),
                ),
            ]),
        ),
        (
            "artifacts",
            json_obj(vec![
                ("dem_uri", JsonValue::String(input.dem_uri.to_owned())),
                ("mesh_uri", JsonValue::String(input.mesh_uri.to_owned())),
                ("png_uri", JsonValue::String(input.png_uri.to_owned())),
                ("csv_uri", JsonValue::String(input.csv_uri.to_owned())),
                (
                    "metadata_uri",
                    JsonValue::String(input.metadata_uri.to_owned()),
                ),
                ("mesh_file", JsonValue::String(input.mesh_file.to_owned())),
                ("png_file", JsonValue::String(input.png_file.to_owned())),
                ("csv_file", JsonValue::String(input.csv_file.to_owned())),
                (
                    "metadata_file",
                    JsonValue::String(input.metadata_file.to_owned()),
                ),
                ("dem_sha256", JsonValue::String(input.dem_sha256.to_owned())),
                (
                    "mesh_sha256",
                    JsonValue::String(input.mesh_sha256.to_owned()),
                ),
                ("png_sha256", JsonValue::String(input.png_sha256.to_owned())),
                ("csv_sha256", JsonValue::String(input.csv_sha256.to_owned())),
            ]),
        ),
    ]);

    let mut json = to_json_pretty(&root).map_err(|e| GeoTerrainError::Io(e.to_string()))?;
    json.push('\n');
    Ok(json)
}

#[cfg(unix)]
fn configure_nofollow(opts: &mut fs::OpenOptions) {
    use std::os::unix::fs::OpenOptionsExt as _;

    #[cfg(all(
        target_os = "linux",
        any(
            target_arch = "x86_64",
            target_arch = "x86",
            target_arch = "riscv64",
            target_arch = "s390x",
            target_arch = "loongarch64"
        )
    ))]
    const O_NOFOLLOW: i32 = 0o400_000;

    #[cfg(all(
        target_os = "linux",
        any(
            target_arch = "aarch64",
            target_arch = "arm",
            target_arch = "powerpc",
            target_arch = "powerpc64"
        )
    ))]
    const O_NOFOLLOW: i32 = 0o100_000;

    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    const O_NOFOLLOW: i32 = 0x0100;

    #[cfg(not(any(
        all(
            target_os = "linux",
            any(
                target_arch = "x86_64",
                target_arch = "x86",
                target_arch = "riscv64",
                target_arch = "s390x",
                target_arch = "loongarch64",
                target_arch = "aarch64",
                target_arch = "arm",
                target_arch = "powerpc",
                target_arch = "powerpc64"
            )
        ),
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    )))]
    const O_NOFOLLOW: i32 = 0;

    opts.custom_flags(O_NOFOLLOW);
}

#[cfg(not(unix))]
fn configure_nofollow(_opts: &mut fs::OpenOptions) {}

fn write_file_checked(path: &Path, bytes: &[u8]) -> Result<(), GeoTerrainError> {
    validate_artifact_target_path(path)?;
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    configure_nofollow(&mut opts);
    let mut file = opts
        .open(path)
        .map_err(|e| GeoTerrainError::Io(format!("failed to open {}: {e}", path.display())))?;
    let meta = file
        .metadata()
        .map_err(|e| GeoTerrainError::Io(format!("failed to stat {}: {e}", path.display())))?;
    if !meta.file_type().is_file() {
        return Err(GeoTerrainError::Io(format!(
            "refusing to write artifact to non-regular file {}",
            path.display()
        )));
    }
    io::Write::write_all(&mut file, bytes)
        .map_err(|e| GeoTerrainError::Io(format!("failed to write {}: {e}", path.display())))
}
