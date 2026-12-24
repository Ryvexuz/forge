//! Real GeoTIFF DEM + OSM/GeoJSON/GPKG import, print-ready cartographic SVG+PNG export
//! (`platform/vector2d`), AssetDb publishing, and `game-runtime` terrain heightfield handoff
//! (Roadmap Nodes 3.24 / 4.11, GAP-12).
//!
//! This module is strictly additive alongside the existing synthetic 33x33 `GeoStudioState`
//! pipeline and consumes `gis_core::facade::{GeoRaster, GeoVector, CrsTransform}` backed by
//! real `gdal_native` and `proj_native`.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use asset_db::AssetKind;
use foundation::json::{JsonOptions, JsonValue, parse_json_with_options, to_json_canonical};
use foundation::sha256::{sha256_hex, sha256_reader};
use game_runtime::play::PlayableGame;
use gis_core::LonLat;
use gis_core::facade::{
    CrsInfo, CrsTransform, GeoBounds, GeoFeature, GeoGeometry, GeoRaster, GeoVector,
};
use live_link::LiveDocument;
use live_link::level::{
    LevelBiome, LevelEntity, LevelEntityKind, PlayableLevel, TerrainHeightfield,
};
use mediaio::export_rgba_png_bytes;
use vector2d::geom::Matrix;
use vector2d::paint::Color;
use vector2d::path::{FillRule, Path as VecPath};
use vector2d::render::render as render_vector_scene;
use vector2d::scene::{ClipDef, DrawCmd, PaintRef, Scene};
use vector2d::stroke::{LineCap, LineJoin, StrokeStyle};

use crate::live_adapters::geo_terrain::{
    ImportedTerrain, decode_imported_terrain_grid, encode_imported_terrain_grid, is_metre_unit,
    raw_elevation_band, terrain_from_geotiff_with_unit, terrain_from_raster,
};

/// `AssetDb` URI storing metadata for the most recently imported real GeoTIFF terrain.
pub const LAST_IMPORTED_TERRAIN_URI: &str = "geo://terrain/last_imported.json";
/// `AssetDb` URI storing the validated exact elevation grid for the most recently
/// imported real terrain when it can be carried unchanged by `geo_terrain_bridge`.
pub const LAST_IMPORTED_TERRAIN_GRID_URI: &str = "geo://terrain/last_imported_grid.bin";
/// Project-document key storing the remembered imported terrain reference in `.bssession`.
pub const GEO_IMPORTED_TERRAIN_DOC_KEY: &str = "geo_imported_terrain";

const REMEMBERED_TERRAIN_FORMAT: &str = "broadsword.geo_imported_terrain";
const REMEMBERED_TERRAIN_VERSION: u64 = 2;
const MAX_REMEMBERED_TERRAIN_BYTES: usize = 64 * 1024;
const MAX_REMEMBERED_TERRAIN_DEPTH: usize = 6;
const REMEMBERED_TERRAIN_KEYS: &[&str] = &[
    "adapter_error",
    "crs",
    "dem_path",
    "dims",
    "format",
    "name",
    "target_crs",
    "version",
];

/// Matches `game_runtime::play::TERRAIN_GRID_N` (64 cells -> 65x65 vertices).
pub const GAME_TERRAIN_GRID_N: usize = 64;
/// Matches `game_runtime::play::TERRAIN_GRID_N + 1`.
pub const GAME_TERRAIN_VERTICES: usize = GAME_TERRAIN_GRID_N + 1;
/// Matches `game_runtime::play::TERRAIN_WORLD_SIZE` (96.0 m playable span).
pub const GAME_TERRAIN_WORLD_SIZE: f32 = 96.0;

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Configuration for importing a real GeoTIFF DEM and optional OSM/GeoJSON/GPKG vector overlays.
#[derive(Debug, Clone)]
pub struct GeoImportConfig {
    pub dem_path: PathBuf,
    pub vector_paths: Vec<PathBuf>,
    /// Optional target CRS (e.g. `"EPSG:32610"`). When `None`, retains the DEM's native CRS.
    pub target_crs: Option<String>,
    /// Dataset/level name (sanitized for `.bslevel` and AssetDb URIs; derived from DEM stem if empty).
    pub name: String,
    pub biome: LevelBiome,
}

impl GeoImportConfig {
    #[must_use]
    pub fn new(dem_path: impl Into<PathBuf>, vector_paths: Vec<PathBuf>) -> Self {
        let dem_path = dem_path.into();
        let name = dem_path
            .file_stem()
            .and_then(|s| s.to_str())
            .map(sanitize_dataset_name)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "real_dem".to_string());
        Self {
            dem_path,
            vector_paths,
            target_crs: None,
            name,
            biome: LevelBiome::Alpine,
        }
    }
}

/// Locates the first-party provenance-documented Mt. Rainier GeoTIFF + GeoJSON fixtures
/// inside `domains/geo/gis-core/test_data/` when available under `forge_root`.
#[must_use]
pub fn default_fixture_config(forge_root: &Path) -> Option<GeoImportConfig> {
    let data_dir = forge_root.join("domains/geo/gis-core/test_data");
    let dem = data_dir.join("mt_rainier_patch_utm10n.tif");
    if !dem.is_file() {
        return None;
    }
    let mut vectors = Vec::new();
    let geojson = data_dir.join("mt_rainier_patch_features.geojson");
    if geojson.is_file() {
        vectors.push(geojson);
    }
    let mut cfg = GeoImportConfig::new(dem, vectors);
    cfg.name = "mt_rainier_patch".to_string();
    cfg.biome = LevelBiome::Alpine;
    Some(cfg)
}

/// Resolves the default real GeoTIFF + GeoJSON fixture automatically via workspace roots
/// or `CARGO_MANIFEST_DIR`.
#[must_use]
pub fn default_fixture_config_auto() -> Option<GeoImportConfig> {
    if let Some((forge_root, _)) = crate::modes_ui::resolve_forge_and_repo_roots()
        && let Some(cfg) = default_fixture_config(&forge_root)
    {
        return Some(cfg);
    }
    if let Some(manifest_dir) = option_env!("CARGO_MANIFEST_DIR")
        && let Some(forge_root) = Path::new(manifest_dir).parent().and_then(|p| p.parent())
        && let Some(cfg) = default_fixture_config(forge_root)
    {
        return Some(cfg);
    }
    None
}

/// Cartographic classification of an imported OSM / GeoJSON / GPKG vector feature.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VectorOverlayKind {
    Road,
    Waterway,
    Building,
    Landmark,
    Feature,
}

impl VectorOverlayKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Road => "road",
            Self::Waterway => "waterway",
            Self::Building => "building",
            Self::Landmark => "landmark",
            Self::Feature => "feature",
        }
    }
}

/// A single imported vector overlay feature already reprojected into the DEM's CRS.
#[derive(Debug, Clone)]
pub struct VectorOverlayFeature {
    pub fid: i64,
    pub layer: String,
    pub kind: VectorOverlayKind,
    pub label: Option<String>,
    pub highway: Option<String>,
    pub waterway: Option<String>,
    pub geometry: GeoGeometry,
    pub properties: BTreeMap<String, String>,
}

/// Imported real GeoTIFF DEM paired with CRS-aligned OSM/GeoJSON/GPKG vector overlays.
#[derive(Debug, Clone)]
pub struct GeoRealDataset {
    pub name: String,
    pub dem_path: PathBuf,
    pub vector_paths: Vec<PathBuf>,
    pub raster: GeoRaster,
    /// Horizontal CRS before any requested reprojection.
    pub source_crs: String,
    /// Unit of the unscaled source values. Missing metadata means assumed metres.
    pub raw_unit: Option<String>,
    pub bounds: GeoBounds,
    pub bounds_wgs84: GeoBounds,
    /// Metric east-west ground extent at center latitude (ellipsoidal WGS84 via PROJ).
    pub ground_width_m: f64,
    /// Metric north-south ground extent at center longitude (ellipsoidal WGS84 via PROJ).
    pub ground_height_m: f64,
    pub min_elevation_m: f64,
    pub max_elevation_m: f64,
    pub mean_slope_deg: f64,
    pub overlays: Vec<VectorOverlayFeature>,
    pub biome: LevelBiome,
    pub reprojected_feature_count: usize,
}

impl GeoRealDataset {
    /// Distinguish a declared metre band from an unlabelled one. Neither
    /// establishes a vertical datum or an elevation above sea level.
    pub fn raw_height_label(&self) -> &'static str {
        if self.raw_unit.is_some() {
            "raw m declared"
        } else {
            "raw m assumed"
        }
    }

    /// Cell-center geographic/projected extent `(x_left, x_right, y_north, y_south)`.
    #[must_use]
    pub fn cell_center_extent(&self) -> (f64, f64, f64, f64) {
        let (x_left, y_north) = self.raster.cell_center(0, 0);
        let (x_right, y_south) = self
            .raster
            .cell_center(self.raster.width() - 1, self.raster.height() - 1);
        (x_left, x_right, y_north, y_south)
    }

    /// Count of overlays matching `kind`.
    #[must_use]
    pub fn overlay_count(&self, kind: VectorOverlayKind) -> usize {
        self.overlays.iter().filter(|f| f.kind == kind).count()
    }
}

/// Options controlling print-ready cartographic SVG + PNG map export.
#[derive(Debug, Clone)]
pub struct PrintMapOptions {
    pub width: u32,
    pub height: u32,
    pub title: Option<String>,
    /// Target number of contour levels when `contour_interval_m` is `None`.
    pub contour_levels: usize,
    /// Explicit contour interval in meters; computed automatically if `None`.
    pub contour_interval_m: Option<f64>,
    /// Desired interior graticule lines per axis.
    pub graticule_lines: usize,
    /// Sun azimuth clockwise from north in degrees (cartographic default: 315 deg NW).
    pub sun_azimuth_deg: f64,
    /// Sun altitude above horizon in degrees (default: 45 deg).
    pub sun_altitude_deg: f64,
    /// Vertical exaggeration factor for hillshade normals.
    pub vertical_exaggeration: f64,
}

impl Default for PrintMapOptions {
    fn default() -> Self {
        Self {
            width: 960,
            height: 720,
            title: None,
            contour_levels: 10,
            contour_interval_m: None,
            graticule_lines: 4,
            sun_azimuth_deg: 315.0,
            sun_altitude_deg: 45.0,
            vertical_exaggeration: 1.5,
        }
    }
}

/// Exported print-ready cartographic SVG and PNG map artifacts plus summary metrics.
#[derive(Debug, Clone)]
pub struct PrintMapExport {
    pub svg_text: String,
    pub png_bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub contour_interval_m: f64,
    pub contour_segment_count: usize,
    pub road_count: usize,
    pub waterway_count: usize,
    pub building_count: usize,
    pub landmark_count: usize,
    pub graticule_line_count: usize,
    pub scale_bar_meters: f64,
    pub svg_uri: Option<String>,
    pub png_uri: Option<String>,
}

/// Exact affine mapping between DEM CRS coordinates and `game-runtime` world `(x, z)`.
#[derive(Debug, Clone)]
pub struct TerrainWorldMapping {
    pub x_left: f64,
    pub x_right: f64,
    pub y_north: f64,
    pub y_south: f64,
    pub world_size: f32,
    pub crs: CrsInfo,
    /// Vertical datum offset subtracted from DEM meters (`0.0` = true meters ASL).
    pub datum_offset_m: f64,
}

impl TerrainWorldMapping {
    /// Maps a point in the DEM's CRS into game-runtime world `(x, z) in [-half, +half]^2`.
    #[must_use]
    pub fn geo_to_world(&self, geo_x: f64, geo_y: f64) -> Option<(f32, f32)> {
        let dx = self.x_right - self.x_left;
        let dy = self.y_south - self.y_north;
        if !geo_x.is_finite()
            || !geo_y.is_finite()
            || !dx.is_finite()
            || !dy.is_finite()
            || dx.abs() < 1e-12
            || dy.abs() < 1e-12
        {
            return None;
        }
        let u = (geo_x - self.x_left) / dx;
        let v = (geo_y - self.y_north) / dy;
        if !(-1e-6..=1.0 + 1e-6).contains(&u) || !(-1e-6..=1.0 + 1e-6).contains(&v) {
            return None;
        }
        let half = f64::from(self.world_size) * 0.5;
        let wx = (-half + u.clamp(0.0, 1.0) * f64::from(self.world_size)) as f32;
        let wz = (-half + v.clamp(0.0, 1.0) * f64::from(self.world_size)) as f32;
        Some((wx, wz))
    }

    /// Maps game-runtime world `(x, z)` back to `(geo_x, geo_y)` in the DEM's CRS.
    #[must_use]
    pub fn world_to_geo(&self, world_x: f32, world_z: f32) -> (f64, f64) {
        let half = f64::from(self.world_size) * 0.5;
        let u = ((f64::from(world_x) + half) / f64::from(self.world_size)).clamp(0.0, 1.0);
        let v = ((f64::from(world_z) + half) / f64::from(self.world_size)).clamp(0.0, 1.0);
        let gx = self.x_left + u * (self.x_right - self.x_left);
        let gy = self.y_north + v * (self.y_south - self.y_north);
        (gx, gy)
    }

    /// Reprojects a WGS84 `(lon_deg, lat_deg)` point via real PROJ into game-runtime `(x, z)`.
    pub fn wgs84_to_world(&self, lon_deg: f64, lat_deg: f64) -> Result<Option<(f32, f32)>, String> {
        let (gx, gy) = if self.crs.is_geographic && self.crs.epsg() == Some(4326) {
            (lon_deg, lat_deg)
        } else {
            let ct = CrsTransform::new("EPSG:4326", self.crs.definition())
                .map_err(|e| format!("failed to create WGS84->DEM transform: {e}"))?;
            ct.forward(lon_deg, lat_deg)
                .map_err(|e| format!("failed to project WGS84 point: {e}"))?
        };
        Ok(self.geo_to_world(gx, gy))
    }
}

/// Real DEM heightfield level and world coordinate mapping prepared for `game-runtime`.
#[derive(Debug, Clone)]
pub struct GameTerrainHandoff {
    pub level: PlayableLevel,
    pub mapping: TerrainWorldMapping,
    pub level_uri: String,
    pub min_elevation_m: f64,
    pub max_elevation_m: f64,
}

/// Verification report comparing `game-runtime` terrain queries against source GeoTIFF elevation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TerrainAccuracyReport {
    pub samples_checked: usize,
    pub max_abs_err_m: f64,
    pub mean_abs_err_m: f64,
    pub rms_err_m: f64,
}

/// Compact summary returned to Studio UI/CLI callers after running the real Geo pipeline.
#[derive(Debug, Clone)]
pub struct GeoRealImportSummary {
    pub name: String,
    pub dims: (usize, usize),
    pub crs_label: String,
    pub min_elevation_m: f64,
    pub max_elevation_m: f64,
    pub overlay_features: usize,
    pub svg_uri: String,
    pub png_uri: String,
    pub level_uri: String,
    pub svg_bytes: usize,
    pub png_bytes: usize,
    pub max_terrain_err_m: f64,
}

/// Sanitizes an arbitrary file stem/title into a safe `.bslevel` and URI identifier.
#[must_use]
pub fn sanitize_dataset_name(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(64));
    for ch in raw.chars() {
        if out.len() >= 64 {
            break;
        }
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            out.push(ch);
        } else if ch.is_whitespace() || ch == '.' {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        "geo_dem".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Imports a real GeoTIFF DEM and zero or more OSM/GeoJSON/GPKG vector files via
/// `gis_core::facade`, aligning all vector features to the DEM's CRS using `CrsTransform`.
pub fn import_geo_dataset(config: &GeoImportConfig) -> Result<GeoRealDataset, String> {
    if !config.dem_path.is_file() {
        return Err(format!(
            "GeoTIFF DEM file does not exist: {}",
            config.dem_path.display()
        ));
    }

    let (raw_raster, raw_unit) = raw_elevation_band(&config.dem_path)
        .map_err(|e| format!("failed to open GeoTIFF {}: {e}", config.dem_path.display()))?;
    let source_crs = raw_raster.crs_definition().to_owned();

    let raster = if let Some(ref target_crs) = config.target_crs {
        let same_crs = raw_raster
            .crs()
            .code
            .as_deref()
            .is_some_and(|c| c.eq_ignore_ascii_case(target_crs))
            || raw_raster.crs().definition() == target_crs;
        if same_crs {
            raw_raster
        } else {
            let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
            let tmp_path = std::env::temp_dir().join(format!(
                "broadsword_geo_warp_{}_{seq}.tif",
                std::process::id()
            ));
            let warp_res = GeoRaster::reproject_file(&config.dem_path, &tmp_path, target_crs, None)
                .map_err(|e| format!("failed to reproject DEM to {target_crs}: {e}"));
            let _ = std::fs::remove_file(&tmp_path);
            warp_res?
        }
    } else {
        raw_raster
    };

    if raster.width() < 2 || raster.height() < 2 {
        return Err(format!(
            "DEM dimensions {}x{} must be at least 2x2",
            raster.width(),
            raster.height()
        ));
    }

    let (min_elevation_m, max_elevation_m) = raster
        .min_max_elevation()
        .ok_or_else(|| "DEM contains no valid finite elevation samples".to_string())?;
    if !min_elevation_m.is_finite() || !max_elevation_m.is_finite() {
        return Err("DEM min/max elevation is non-finite".to_string());
    }

    let bounds = raster.bounds();
    let bounds_wgs84 = raster
        .bounds_wgs84()
        .map_err(|e| format!("failed to compute WGS84 bounds via PROJ: {e}"))?;

    let mid_lat = 0.5 * (bounds_wgs84.min_y + bounds_wgs84.max_y);
    let mid_lon = 0.5 * (bounds_wgs84.min_x + bounds_wgs84.max_x);
    let ground_width_m = CrsTransform::geodesic_wgs84(
        LonLat::new(bounds_wgs84.min_x, mid_lat),
        LonLat::new(bounds_wgs84.max_x, mid_lat),
    )
    .map_err(|e| format!("PROJ geodesic width failed: {e}"))?
    .distance_m;
    let ground_height_m = CrsTransform::geodesic_wgs84(
        LonLat::new(mid_lon, bounds_wgs84.min_y),
        LonLat::new(mid_lon, bounds_wgs84.max_y),
    )
    .map_err(|e| format!("PROJ geodesic height failed: {e}"))?
    .distance_m;

    if !ground_width_m.is_finite()
        || !ground_height_m.is_finite()
        || ground_width_m <= 0.0
        || ground_height_m <= 0.0
    {
        return Err(format!(
            "invalid metric ground extent ({ground_width_m} m x {ground_height_m} m)"
        ));
    }

    let mean_slope_deg = compute_mean_slope_deg(&raster, ground_width_m, ground_height_m);

    let dem_crs_def = raster.crs().definition().to_string();
    let mut overlays = Vec::new();
    let mut reprojected_feature_count = 0usize;

    for vpath in &config.vector_paths {
        if !vpath.is_file() {
            return Err(format!(
                "vector overlay file does not exist: {}",
                vpath.display()
            ));
        }
        let vec_ds = GeoVector::open(vpath)
            .map_err(|e| format!("failed to open vector file {}: {e}", vpath.display()))?;
        for layer in &vec_ds.layers {
            let layer_crs_def = layer
                .crs
                .as_ref()
                .map(|c| c.definition())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("EPSG:4326");
            let needs_transform = !crs_matches(layer.crs.as_ref(), raster.crs(), layer_crs_def);
            let ct = if needs_transform {
                Some(CrsTransform::new(layer_crs_def, &dem_crs_def).map_err(|e| {
                    format!(
                        "failed to create CRS transform ({layer_crs_def} -> {dem_crs_def}): {e}"
                    )
                })?)
            } else {
                None
            };

            for feat in &layer.features {
                let geom = match &ct {
                    Some(xform) => {
                        reprojected_feature_count += 1;
                        transform_geometry(&feat.geometry, xform)?
                    }
                    None => feat.geometry.clone(),
                };
                let kind = classify_feature(feat, &layer.name);
                overlays.push(VectorOverlayFeature {
                    fid: feat.fid,
                    layer: layer.name.clone(),
                    kind,
                    label: feat.name().map(str::to_string),
                    highway: feat.highway().map(str::to_string),
                    waterway: feat.waterway().map(str::to_string),
                    geometry: geom,
                    properties: feat.properties.clone(),
                });
            }
        }
    }

    let name = if config.name.trim().is_empty() {
        config
            .dem_path
            .file_stem()
            .and_then(|s| s.to_str())
            .map(sanitize_dataset_name)
            .unwrap_or_else(|| "real_dem".to_string())
    } else {
        sanitize_dataset_name(&config.name)
    };

    Ok(GeoRealDataset {
        name,
        dem_path: config.dem_path.clone(),
        vector_paths: config.vector_paths.clone(),
        raster,
        source_crs,
        raw_unit,
        bounds,
        bounds_wgs84,
        ground_width_m,
        ground_height_m,
        min_elevation_m,
        max_elevation_m,
        mean_slope_deg,
        overlays,
        biome: config.biome,
        reprojected_feature_count,
    })
}

fn crs_matches(layer_crs: Option<&CrsInfo>, dem_crs: &CrsInfo, layer_crs_def: &str) -> bool {
    if let (Some(lc), Some(dc)) = (layer_crs.and_then(|c| c.epsg()), dem_crs.epsg()) {
        return lc == dc;
    }
    if let Some(code) = dem_crs.code.as_deref()
        && code.eq_ignore_ascii_case(layer_crs_def)
    {
        return true;
    }
    dem_crs.definition() == layer_crs_def
}

fn classify_feature(feat: &GeoFeature, layer_name: &str) -> VectorOverlayKind {
    if matches!(
        feat.geometry,
        GeoGeometry::Point(_) | GeoGeometry::MultiPoint(_)
    ) {
        return VectorOverlayKind::Landmark;
    }
    if feat.highway().is_some() {
        return VectorOverlayKind::Road;
    }
    if feat.waterway().is_some()
        || feat
            .natural()
            .is_some_and(|n| n.eq_ignore_ascii_case("water"))
    {
        return VectorOverlayKind::Waterway;
    }
    if feat.building().is_some() {
        return VectorOverlayKind::Building;
    }
    let lower_layer = layer_name.to_ascii_lowercase();
    if lower_layer.contains("road") || lower_layer.contains("highway") {
        return VectorOverlayKind::Road;
    }
    if lower_layer.contains("water") || lower_layer.contains("river") {
        return VectorOverlayKind::Waterway;
    }
    if lower_layer.contains("building") {
        return VectorOverlayKind::Building;
    }
    VectorOverlayKind::Feature
}

fn transform_coords(coords: &[(f64, f64)], ct: &CrsTransform) -> Result<Vec<(f64, f64)>, String> {
    let mut out = Vec::with_capacity(coords.len());
    for &(x, y) in coords {
        let (tx, ty) = ct
            .forward(x, y)
            .map_err(|e| format!("PROJ transform failed for ({x}, {y}): {e}"))?;
        if !tx.is_finite() || !ty.is_finite() {
            return Err(format!(
                "PROJ transform produced non-finite coordinate ({tx}, {ty})"
            ));
        }
        out.push((tx, ty));
    }
    Ok(out)
}

fn transform_geometry(geom: &GeoGeometry, ct: &CrsTransform) -> Result<GeoGeometry, String> {
    match geom {
        GeoGeometry::Point((x, y)) => {
            let (tx, ty) = ct
                .forward(*x, *y)
                .map_err(|e| format!("PROJ transform failed for point ({x}, {y}): {e}"))?;
            if !tx.is_finite() || !ty.is_finite() {
                return Err(format!("non-finite projected point ({tx}, {ty})"));
            }
            Ok(GeoGeometry::Point((tx, ty)))
        }
        GeoGeometry::LineString(pts) => Ok(GeoGeometry::LineString(transform_coords(pts, ct)?)),
        GeoGeometry::Polygon {
            exterior,
            interiors,
        } => {
            let ext = transform_coords(exterior, ct)?;
            let mut ints = Vec::with_capacity(interiors.len());
            for ring in interiors {
                ints.push(transform_coords(ring, ct)?);
            }
            Ok(GeoGeometry::Polygon {
                exterior: ext,
                interiors: ints,
            })
        }
        GeoGeometry::MultiPoint(pts) => Ok(GeoGeometry::MultiPoint(transform_coords(pts, ct)?)),
        GeoGeometry::MultiLineString(lines) => {
            let mut out = Vec::with_capacity(lines.len());
            for line in lines {
                out.push(transform_coords(line, ct)?);
            }
            Ok(GeoGeometry::MultiLineString(out))
        }
        GeoGeometry::MultiPolygon(polys) => {
            let mut out = Vec::with_capacity(polys.len());
            for (ext, ints) in polys {
                let t_ext = transform_coords(ext, ct)?;
                let mut t_ints = Vec::with_capacity(ints.len());
                for ring in ints {
                    t_ints.push(transform_coords(ring, ct)?);
                }
                out.push((t_ext, t_ints));
            }
            Ok(GeoGeometry::MultiPolygon(out))
        }
    }
}

fn compute_mean_slope_deg(raster: &GeoRaster, ground_width_m: f64, ground_height_m: f64) -> f64 {
    let w = raster.width();
    let h = raster.height();
    if w < 3 || h < 3 {
        return 0.0;
    }
    let dx_m = (ground_width_m / (w - 1) as f64).max(1e-3);
    let dy_m = (ground_height_m / (h - 1) as f64).max(1e-3);
    let mut sum_deg = 0.0_f64;
    let mut count = 0usize;
    for r in 1..(h - 1) {
        for c in 1..(w - 1) {
            if let (Some(zl), Some(zr), Some(zn), Some(zs)) = (
                raster.value_at(c - 1, r),
                raster.value_at(c + 1, r),
                raster.value_at(c, r - 1),
                raster.value_at(c, r + 1),
            ) {
                let dz_dx = (zr - zl) / (2.0 * dx_m);
                let dz_dy = (zn - zs) / (2.0 * dy_m);
                let slope_rad = (dz_dx * dz_dx + dz_dy * dz_dy).sqrt().atan();
                sum_deg += slope_rad.to_degrees();
                count += 1;
            }
        }
    }
    if count > 0 {
        sum_deg / count as f64
    } else {
        0.0
    }
}

#[derive(Debug, Clone, Copy)]
struct MapFrame {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    x_left: f64,
    x_right: f64,
    y_north: f64,
    y_south: f64,
}

impl MapFrame {
    fn from_canvas(width: u32, height: u32, dataset: &GeoRealDataset) -> Self {
        let cw = f64::from(width);
        let ch = f64::from(height);
        let left_margin = (cw * 0.075).clamp(54.0, 90.0);
        let top_margin = (ch * 0.08).clamp(46.0, 72.0);
        let right_margin = (cw * 0.21).clamp(155.0, 230.0);
        let bottom_margin = (ch * 0.12).clamp(68.0, 100.0);

        let avail_w = (cw - left_margin - right_margin).max(120.0);
        let avail_h = (ch - top_margin - bottom_margin).max(120.0);

        let aspect = (dataset.ground_width_m / dataset.ground_height_m).clamp(0.35, 3.0);
        let (mw, mh) = if avail_w / avail_h > aspect {
            (avail_h * aspect, avail_h)
        } else {
            (avail_w, avail_w / aspect)
        };
        let mx = left_margin + 0.5 * (avail_w - mw);
        let my = top_margin + 0.5 * (avail_h - mh);
        let (x_left, x_right, y_north, y_south) = dataset.cell_center_extent();

        Self {
            x: mx,
            y: my,
            w: mw,
            h: mh,
            x_left,
            x_right,
            y_north,
            y_south,
        }
    }

    fn geo_to_px(&self, gx: f64, gy: f64) -> (f64, f64) {
        let u = (gx - self.x_left) / (self.x_right - self.x_left);
        let v = (gy - self.y_north) / (self.y_south - self.y_north);
        (self.x + u * self.w, self.y + v * self.h)
    }

    fn grid_to_px(&self, col_f: f64, row_f: f64, cols: usize, rows: usize) -> (f64, f64) {
        let u = col_f / (cols - 1) as f64;
        let v = row_f / (rows - 1) as f64;
        (self.x + u * self.w, self.y + v * self.h)
    }
}

struct ContourLevel {
    elevation_m: f64,
    major: bool,
    segments: Vec<((f64, f64), (f64, f64))>,
}

struct GraticuleLine {
    is_meridian: bool,
    label: String,
    points: Vec<(f64, f64)>,
    tick_pos: Option<(f64, f64)>,
}

fn pick_nice_interval(span: f64, target_steps: usize, candidates: &[f64]) -> f64 {
    let ideal = (span / target_steps.max(1) as f64).max(1e-6);
    let mut best = candidates[0];
    let mut best_ratio = f64::INFINITY;
    for &c in candidates {
        let ratio = if c >= ideal { c / ideal } else { ideal / c };
        if ratio < best_ratio {
            best_ratio = ratio;
            best = c;
        }
    }
    best
}

fn hypsometric_color(t: f64) -> [f64; 3] {
    let t = t.clamp(0.0, 1.0);
    const STOPS: [(f64, [f64; 3]); 5] = [
        (0.00, [118.0, 162.0, 114.0]),
        (0.28, [168.0, 190.0, 130.0]),
        (0.56, [212.0, 190.0, 142.0]),
        (0.82, [194.0, 174.0, 158.0]),
        (1.00, [242.0, 240.0, 236.0]),
    ];
    for w in STOPS.windows(2) {
        let (t0, c0) = w[0];
        let (t1, c1) = w[1];
        if t <= t1 {
            let f = ((t - t0) / (t1 - t0).max(1e-9)).clamp(0.0, 1.0);
            return [
                c0[0] + (c1[0] - c0[0]) * f,
                c0[1] + (c1[1] - c0[1]) * f,
                c0[2] + (c1[2] - c0[2]) * f,
            ];
        }
    }
    STOPS[STOPS.len() - 1].1
}

fn shaded_relief_rgb(
    elev: f64,
    dz_dx: f64,
    dz_dy: f64,
    min_z: f64,
    span_z: f64,
    sun: [f64; 3],
    vex: f64,
) -> [u8; 3] {
    let nx = -dz_dx * vex;
    let ny = -dz_dy * vex;
    let nz = 1.0;
    let inv_len = 1.0 / (nx * nx + ny * ny + nz * nz).sqrt().max(1e-9);
    let shade = ((nx * sun[0] + ny * sun[1] + nz * sun[2]) * inv_len).clamp(0.0, 1.0);
    let base = hypsometric_color((elev - min_z) / span_z);
    let gain = 0.50 + 0.58 * shade;
    [
        (base[0] * gain).clamp(0.0, 255.0).round() as u8,
        (base[1] * gain).clamp(0.0, 255.0).round() as u8,
        (base[2] * gain).clamp(0.0, 255.0).round() as u8,
    ]
}

fn sun_vector(azimuth_deg: f64, altitude_deg: f64) -> [f64; 3] {
    let az = azimuth_deg.to_radians();
    let alt = altitude_deg.to_radians();
    [alt.cos() * az.sin(), alt.cos() * az.cos(), alt.sin()]
}

fn extract_contours(
    dataset: &GeoRealDataset,
    frame: &MapFrame,
    options: &PrintMapOptions,
) -> (f64, Vec<ContourLevel>) {
    let span = (dataset.max_elevation_m - dataset.min_elevation_m).max(1e-3);
    const INTERVALS: [f64; 13] = [
        1.0, 2.0, 5.0, 10.0, 20.0, 25.0, 50.0, 100.0, 200.0, 250.0, 500.0, 1000.0, 2000.0,
    ];
    let interval = match options.contour_interval_m {
        Some(iv) if iv.is_finite() && iv > 0.0 => iv,
        _ => pick_nice_interval(span, options.contour_levels.clamp(3, 30), &INTERVALS),
    };

    let cols = dataset.raster.width();
    let rows = dataset.raster.height();
    let first_idx = (dataset.min_elevation_m / interval).ceil() as i64;
    let last_idx = (dataset.max_elevation_m / interval).floor() as i64;

    let mut levels = Vec::new();
    for idx in first_idx..=last_idx {
        let iso = idx as f64 * interval;
        if iso <= dataset.min_elevation_m + 1e-6 || iso >= dataset.max_elevation_m - 1e-6 {
            continue;
        }
        let major = idx.rem_euclid(4) == 0;
        let mut segments = Vec::new();

        for r in 0..(rows - 1) {
            for c in 0..(cols - 1) {
                let (Some(h00), Some(h10), Some(h11), Some(h01)) = (
                    dataset.raster.value_at(c, r),
                    dataset.raster.value_at(c + 1, r),
                    dataset.raster.value_at(c + 1, r + 1),
                    dataset.raster.value_at(c, r + 1),
                ) else {
                    continue;
                };

                let mask = (u8::from(h00 >= iso))
                    | (u8::from(h10 >= iso) << 1)
                    | (u8::from(h11 >= iso) << 2)
                    | (u8::from(h01 >= iso) << 3);
                if mask == 0 || mask == 15 {
                    continue;
                }

                let cf = c as f64;
                let rf = r as f64;
                let interp = |va: f64, vb: f64, pa: (f64, f64), pb: (f64, f64)| -> (f64, f64) {
                    let t = ((iso - va) / (vb - va)).clamp(0.0, 1.0);
                    frame.grid_to_px(
                        pa.0 + (pb.0 - pa.0) * t,
                        pa.1 + (pb.1 - pa.1) * t,
                        cols,
                        rows,
                    )
                };

                let e_top = || interp(h00, h10, (cf, rf), (cf + 1.0, rf));
                let e_right = || interp(h10, h11, (cf + 1.0, rf), (cf + 1.0, rf + 1.0));
                let e_bottom = || interp(h11, h01, (cf + 1.0, rf + 1.0), (cf, rf + 1.0));
                let e_left = || interp(h01, h00, (cf, rf + 1.0), (cf, rf));

                match mask {
                    1 | 14 => segments.push((e_left(), e_top())),
                    2 | 13 => segments.push((e_top(), e_right())),
                    3 | 12 => segments.push((e_left(), e_right())),
                    4 | 11 => segments.push((e_right(), e_bottom())),
                    6 | 9 => segments.push((e_top(), e_bottom())),
                    7 | 8 => segments.push((e_bottom(), e_left())),
                    5 => {
                        let center = 0.25 * (h00 + h10 + h11 + h01);
                        if center >= iso {
                            segments.push((e_left(), e_bottom()));
                            segments.push((e_top(), e_right()));
                        } else {
                            segments.push((e_left(), e_top()));
                            segments.push((e_right(), e_bottom()));
                        }
                    }
                    10 => {
                        let center = 0.25 * (h00 + h10 + h11 + h01);
                        if center >= iso {
                            segments.push((e_left(), e_top()));
                            segments.push((e_right(), e_bottom()));
                        } else {
                            segments.push((e_top(), e_right()));
                            segments.push((e_left(), e_bottom()));
                        }
                    }
                    _ => {}
                }
            }
        }

        if !segments.is_empty() {
            levels.push(ContourLevel {
                elevation_m: iso,
                major,
                segments,
            });
        }
    }

    (interval, levels)
}

fn build_graticule(
    dataset: &GeoRealDataset,
    frame: &MapFrame,
    options: &PrintMapOptions,
) -> Result<Vec<GraticuleLine>, String> {
    let b = dataset.bounds_wgs84;
    let lon_span = (b.max_x - b.min_x).abs();
    let lat_span = (b.max_y - b.min_y).abs();
    let n_lines = options.graticule_lines.clamp(2, 8);

    const DEG_STEPS: [f64; 18] = [
        0.0005, 0.001, 0.002, 0.0025, 0.005, 0.01, 0.02, 0.025, 0.05, 0.1, 0.2, 0.25, 0.5, 1.0,
        2.0, 5.0, 10.0, 15.0,
    ];

    let sample_ticks = |min_v: f64, max_v: f64, span: f64| -> Vec<f64> {
        let step = pick_nice_interval(span, n_lines + 1, &DEG_STEPS);
        let start = (min_v / step).ceil() as i64;
        let end = (max_v / step).floor() as i64;
        let mut vals = Vec::new();
        for i in start..=end {
            let v = i as f64 * step;
            if v > min_v + span * 0.03 && v < max_v - span * 0.03 {
                vals.push(v);
            }
        }
        if vals.len() < 2 {
            vals.clear();
            for k in 1..=n_lines {
                vals.push(min_v + span * (k as f64 / (n_lines + 1) as f64));
            }
        }
        vals
    };

    let lons = sample_ticks(b.min_x, b.max_x, lon_span);
    let lats = sample_ticks(b.min_y, b.max_y, lat_span);

    let ct = if dataset.raster.crs().is_geographic && dataset.raster.crs().epsg() == Some(4326) {
        None
    } else {
        Some(
            CrsTransform::new("EPSG:4326", dataset.raster.crs().definition())
                .map_err(|e| format!("graticule CRS transform failed: {e}"))?,
        )
    };

    let project_wgs84 = |lon: f64, lat: f64| -> Result<(f64, f64), String> {
        let (gx, gy) = match &ct {
            Some(xform) => xform
                .forward(lon, lat)
                .map_err(|e| format!("graticule point transform failed: {e}"))?,
            None => (lon, lat),
        };
        Ok(frame.geo_to_px(gx, gy))
    };

    let mut out = Vec::with_capacity(lons.len() + lats.len());
    const SAMPLES: usize = 12;

    for lon in lons {
        let mut pts = Vec::with_capacity(SAMPLES + 1);
        for s in 0..=SAMPLES {
            let t = s as f64 / SAMPLES as f64;
            let lat = b.min_y + (b.max_y - b.min_y) * t;
            pts.push(project_wgs84(lon, lat)?);
        }
        let tick_pos = intersect_horizontal(&pts, frame.y + frame.h, frame.x, frame.x + frame.w);
        let hemi = if lon >= 0.0 { 'E' } else { 'W' };
        out.push(GraticuleLine {
            is_meridian: true,
            label: format!("{:.3}°{hemi}", lon.abs()),
            points: pts,
            tick_pos,
        });
    }

    for lat in lats {
        let mut pts = Vec::with_capacity(SAMPLES + 1);
        for s in 0..=SAMPLES {
            let t = s as f64 / SAMPLES as f64;
            let lon = b.min_x + (b.max_x - b.min_x) * t;
            pts.push(project_wgs84(lon, lat)?);
        }
        let tick_pos = intersect_vertical(&pts, frame.x, frame.y, frame.y + frame.h);
        let hemi = if lat >= 0.0 { 'N' } else { 'S' };
        out.push(GraticuleLine {
            is_meridian: false,
            label: format!("{:.3}°{hemi}", lat.abs()),
            points: pts,
            tick_pos,
        });
    }

    Ok(out)
}

fn intersect_horizontal(
    pts: &[(f64, f64)],
    y_edge: f64,
    x_min: f64,
    x_max: f64,
) -> Option<(f64, f64)> {
    for seg in pts.windows(2) {
        let (x0, y0) = seg[0];
        let (x1, y1) = seg[1];
        if (y0 - y_edge) * (y1 - y_edge) <= 0.0 && (y1 - y0).abs() > 1e-9 {
            let t = ((y_edge - y0) / (y1 - y0)).clamp(0.0, 1.0);
            let x = x0 + (x1 - x0) * t;
            if x >= x_min - 2.0 && x <= x_max + 2.0 {
                return Some((x.clamp(x_min, x_max), y_edge));
            }
        }
    }
    pts.first().map(|&(x, _)| (x.clamp(x_min, x_max), y_edge))
}

fn intersect_vertical(
    pts: &[(f64, f64)],
    x_edge: f64,
    y_min: f64,
    y_max: f64,
) -> Option<(f64, f64)> {
    for seg in pts.windows(2) {
        let (x0, y0) = seg[0];
        let (x1, y1) = seg[1];
        if (x0 - x_edge) * (x1 - x_edge) <= 0.0 && (x1 - x0).abs() > 1e-9 {
            let t = ((x_edge - x0) / (x1 - x0)).clamp(0.0, 1.0);
            let y = y0 + (y1 - y0) * t;
            if y >= y_min - 2.0 && y <= y_max + 2.0 {
                return Some((x_edge, y.clamp(y_min, y_max)));
            }
        }
    }
    pts.first().map(|&(_, y)| (x_edge, y.clamp(y_min, y_max)))
}

fn choose_scale_bar_meters(ground_width_m: f64, frame_width_px: f64) -> (f64, f64) {
    const NICE_M: [f64; 16] = [
        10.0, 20.0, 25.0, 50.0, 100.0, 200.0, 250.0, 500.0, 1_000.0, 2_000.0, 2_500.0, 5_000.0,
        10_000.0, 20_000.0, 50_000.0, 100_000.0,
    ];
    let px_per_m = frame_width_px / ground_width_m.max(1e-3);
    let target_m = (frame_width_px * 0.28) / px_per_m;
    let mut best_m = NICE_M[0];
    let mut best_diff = f64::INFINITY;
    for &m in &NICE_M {
        let w_px = m * px_per_m;
        if w_px < 48.0 || w_px > frame_width_px * 0.48 {
            continue;
        }
        let diff = (m - target_m).abs();
        if diff < best_diff {
            best_diff = diff;
            best_m = m;
        }
    }
    if !best_diff.is_finite() {
        best_m = pick_nice_interval(target_m, 1, &NICE_M);
    }
    let bar_px = (best_m * px_per_m).clamp(40.0, frame_width_px * 0.55);
    (best_m, bar_px)
}

fn format_metric_distance(meters: f64) -> String {
    if meters >= 1000.0 {
        let km = meters / 1000.0;
        if (km - km.round()).abs() < 1e-3 {
            format!("{:.0} km", km.round())
        } else {
            format!("{km:.1} km")
        }
    } else {
        format!("{meters:.0} m")
    }
}

fn push_rect(path: &mut VecPath, x: f64, y: f64, w: f64, h: f64) {
    path.move_to(x as f32, y as f32);
    path.line_to((x + w) as f32, y as f32);
    path.line_to((x + w) as f32, (y + h) as f32);
    path.line_to(x as f32, (y + h) as f32);
    path.close();
}

fn push_polyline(path: &mut VecPath, pts: &[(f64, f64)], close: bool) {
    if pts.len() < 2 {
        return;
    }
    path.move_to(pts[0].0 as f32, pts[0].1 as f32);
    for &(x, y) in &pts[1..] {
        path.line_to(x as f32, y as f32);
    }
    if close {
        path.close();
    }
}

fn push_diamond(path: &mut VecPath, cx: f64, cy: f64, r: f64) {
    path.move_to(cx as f32, (cy - r) as f32);
    path.line_to((cx + r) as f32, cy as f32);
    path.line_to(cx as f32, (cy + r) as f32);
    path.line_to((cx - r) as f32, cy as f32);
    path.close();
}

fn xml_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

fn render_hillshade_base_rgba(
    dataset: &GeoRealDataset,
    frame: &MapFrame,
    options: &PrintMapOptions,
) -> Vec<u8> {
    let w = options.width as usize;
    let h = options.height as usize;
    // Warm archival cartographic paper background.
    let mut rgba = vec![0u8; w * h * 4];
    for px in rgba.as_chunks_mut::<4>().0 {
        px[0] = 246;
        px[1] = 242;
        px[2] = 232;
        px[3] = 255;
    }

    let sun = sun_vector(options.sun_azimuth_deg, options.sun_altitude_deg);
    let span_z = (dataset.max_elevation_m - dataset.min_elevation_m).max(1e-3);
    let cols = dataset.raster.width();
    let rows = dataset.raster.height();
    let step_x_geo = (frame.x_right - frame.x_left) / (cols - 1) as f64;
    let step_y_geo = (frame.y_north - frame.y_south) / (rows - 1) as f64;
    let step_x_m = (dataset.ground_width_m / (cols - 1) as f64).max(1e-3);
    let step_y_m = (dataset.ground_height_m / (rows - 1) as f64).max(1e-3);

    let x0 = (frame.x.floor() as isize).clamp(0, w as isize) as usize;
    let x1 = ((frame.x + frame.w).ceil() as isize).clamp(0, w as isize) as usize;
    let y0 = (frame.y.floor() as isize).clamp(0, h as isize) as usize;
    let y1 = ((frame.y + frame.h).ceil() as isize).clamp(0, h as isize) as usize;

    let min_gx = frame.x_left.min(frame.x_right);
    let max_gx = frame.x_left.max(frame.x_right);
    let min_gy = frame.y_south.min(frame.y_north);
    let max_gy = frame.y_south.max(frame.y_north);

    for py in y0..y1 {
        let v = ((py as f64 + 0.5 - frame.y) / frame.h).clamp(0.0, 1.0);
        let gy = frame.y_north + v * (frame.y_south - frame.y_north);
        for px in x0..x1 {
            let u = ((px as f64 + 0.5 - frame.x) / frame.w).clamp(0.0, 1.0);
            let gx = frame.x_left + u * (frame.x_right - frame.x_left);
            let Some(z) = dataset.raster.sample_bilinear(gx, gy) else {
                continue;
            };
            let gx_l = (gx - 0.5 * step_x_geo).clamp(min_gx, max_gx);
            let gx_r = (gx + 0.5 * step_x_geo).clamp(min_gx, max_gx);
            let gy_s = (gy - 0.5 * step_y_geo).clamp(min_gy, max_gy);
            let gy_n = (gy + 0.5 * step_y_geo).clamp(min_gy, max_gy);
            let zl = dataset.raster.sample_bilinear(gx_l, gy).unwrap_or(z);
            let zr = dataset.raster.sample_bilinear(gx_r, gy).unwrap_or(z);
            let zs = dataset.raster.sample_bilinear(gx, gy_s).unwrap_or(z);
            let zn = dataset.raster.sample_bilinear(gx, gy_n).unwrap_or(z);

            let dx_frac = ((gx_r - gx_l).abs() / step_x_geo.abs().max(1e-9)).max(1e-3);
            let dy_frac = ((gy_n - gy_s).abs() / step_y_geo.abs().max(1e-9)).max(1e-3);
            let dz_dx = (zr - zl) / (dx_frac * step_x_m);
            let dz_dy = (zn - zs) / (dy_frac * step_y_m);

            let rgb = shaded_relief_rgb(
                z,
                dz_dx,
                dz_dy,
                dataset.min_elevation_m,
                span_z,
                sun,
                options.vertical_exaggeration,
            );
            let off = (py * w + px) * 4;
            rgba[off] = rgb[0];
            rgba[off + 1] = rgb[1];
            rgba[off + 2] = rgb[2];
            rgba[off + 3] = 255;
        }
    }

    rgba
}

fn build_vector2d_overlay_scene(
    dataset: &GeoRealDataset,
    frame: &MapFrame,
    options: &PrintMapOptions,
    contours: &[ContourLevel],
    graticule: &[GraticuleLine],
    scale_bar_px: f64,
) -> Scene {
    let mut scene = Scene::new(options.width, options.height, Color::TRANSPARENT);

    let mut clip_path = VecPath::new();
    push_rect(&mut clip_path, frame.x, frame.y, frame.w, frame.h);
    scene.clips.push(ClipDef {
        id: "map-clip".to_string(),
        fill_rule: FillRule::NonZero,
        parent_clip: None,
        transform: Matrix::IDENTITY,
        path: clip_path,
    });

    // 1. Graticule grid lines (clipped to map frame) + exterior ticks.
    let mut grat_path = VecPath::new();
    let mut tick_path = VecPath::new();
    for line in graticule {
        push_polyline(&mut grat_path, &line.points, false);
        if let Some((tx, ty)) = line.tick_pos {
            if line.is_meridian {
                tick_path.move_to(tx as f32, ty as f32);
                tick_path.line_to(tx as f32, (ty + 6.0) as f32);
            } else {
                tick_path.move_to((tx - 6.0) as f32, ty as f32);
                tick_path.line_to(tx as f32, ty as f32);
            }
        }
    }
    if !grat_path.cmds.is_empty() {
        scene.commands.push(DrawCmd::Stroke {
            id: "graticule-lines".to_string(),
            paint: PaintRef::Solid(Color::from_rgba8(42, 68, 96, 255)),
            style: StrokeStyle {
                width: 0.85,
                cap: LineCap::Butt,
                join: LineJoin::Bevel,
                miter_limit: 4.0,
            },
            opacity: 0.42,
            clip: Some("map-clip".to_string()),
            transform: Matrix::IDENTITY,
            path: grat_path,
        });
    }

    // 2. Elevation contour lines (minor + major index).
    let mut minor_contours = VecPath::new();
    let mut major_contours = VecPath::new();
    for level in contours {
        let target = if level.major {
            &mut major_contours
        } else {
            &mut minor_contours
        };
        for &(a, b) in &level.segments {
            target.move_to(a.0 as f32, a.1 as f32);
            target.line_to(b.0 as f32, b.1 as f32);
        }
    }
    if !minor_contours.cmds.is_empty() {
        scene.commands.push(DrawCmd::Stroke {
            id: "contours-minor".to_string(),
            paint: PaintRef::Solid(Color::from_rgba8(136, 98, 62, 255)),
            style: StrokeStyle {
                width: 0.8,
                cap: LineCap::Butt,
                join: LineJoin::Bevel,
                miter_limit: 4.0,
            },
            opacity: 0.65,
            clip: Some("map-clip".to_string()),
            transform: Matrix::IDENTITY,
            path: minor_contours,
        });
    }
    if !major_contours.cmds.is_empty() {
        scene.commands.push(DrawCmd::Stroke {
            id: "contours-major".to_string(),
            paint: PaintRef::Solid(Color::from_rgba8(86, 52, 26, 255)),
            style: StrokeStyle {
                width: 1.55,
                cap: LineCap::Butt,
                join: LineJoin::Bevel,
                miter_limit: 4.0,
            },
            opacity: 0.88,
            clip: Some("map-clip".to_string()),
            transform: Matrix::IDENTITY,
            path: major_contours,
        });
    }

    // 3. OSM / GeoJSON / GPKG overlays.
    let mut water_fill = VecPath::new();
    let mut water_lines = VecPath::new();
    let mut building_fill = VecPath::new();
    let mut road_primary = VecPath::new();
    let mut road_minor = VecPath::new();
    let mut other_lines = VecPath::new();
    let mut landmark_halos = VecPath::new();
    let mut landmark_cores = VecPath::new();

    for feat in &dataset.overlays {
        match feat.kind {
            VectorOverlayKind::Waterway => {
                append_geom_lines(&feat.geometry, frame, &mut water_lines);
                append_geom_polys(&feat.geometry, frame, &mut water_fill);
            }
            VectorOverlayKind::Building => {
                append_geom_lines(&feat.geometry, frame, &mut building_fill);
                append_geom_polys(&feat.geometry, frame, &mut building_fill);
            }
            VectorOverlayKind::Road => {
                let is_major = feat.highway.as_deref().is_some_and(|h| {
                    matches!(
                        h,
                        "motorway" | "trunk" | "primary" | "secondary" | "tertiary"
                    )
                });
                let target = if is_major {
                    &mut road_primary
                } else {
                    &mut road_minor
                };
                append_geom_lines(&feat.geometry, frame, target);
                append_geom_polys(&feat.geometry, frame, target);
            }
            VectorOverlayKind::Landmark => {
                for (gx, gy) in geometry_points(&feat.geometry) {
                    let (px, py) = frame.geo_to_px(gx, gy);
                    push_diamond(&mut landmark_halos, px, py, 6.2);
                    push_diamond(&mut landmark_cores, px, py, 4.0);
                }
            }
            VectorOverlayKind::Feature => {
                append_geom_lines(&feat.geometry, frame, &mut other_lines);
                append_geom_polys(&feat.geometry, frame, &mut other_lines);
            }
        }
    }

    if !water_fill.cmds.is_empty() {
        scene.commands.push(DrawCmd::Fill {
            id: "water-fill".to_string(),
            paint: PaintRef::Solid(Color::from_rgba8(118, 178, 224, 255)),
            fill_rule: FillRule::EvenOdd,
            opacity: 0.78,
            clip: Some("map-clip".to_string()),
            transform: Matrix::IDENTITY,
            path: water_fill,
        });
    }
    if !water_lines.cmds.is_empty() {
        scene.commands.push(DrawCmd::Stroke {
            id: "water-lines".to_string(),
            paint: PaintRef::Solid(Color::from_rgba8(32, 112, 184, 255)),
            style: StrokeStyle {
                width: 2.5,
                cap: LineCap::Round,
                join: LineJoin::Round,
                miter_limit: 4.0,
            },
            opacity: 0.92,
            clip: Some("map-clip".to_string()),
            transform: Matrix::IDENTITY,
            path: water_lines,
        });
    }
    if !building_fill.cmds.is_empty() {
        scene.commands.push(DrawCmd::Fill {
            id: "buildings-fill".to_string(),
            paint: PaintRef::Solid(Color::from_rgba8(82, 74, 68, 255)),
            fill_rule: FillRule::EvenOdd,
            opacity: 0.88,
            clip: Some("map-clip".to_string()),
            transform: Matrix::IDENTITY,
            path: building_fill.clone(),
        });
        scene.commands.push(DrawCmd::Stroke {
            id: "buildings-outline".to_string(),
            paint: PaintRef::Solid(Color::from_rgba8(36, 30, 26, 255)),
            style: StrokeStyle {
                width: 1.0,
                cap: LineCap::Butt,
                join: LineJoin::Miter,
                miter_limit: 4.0,
            },
            opacity: 0.95,
            clip: Some("map-clip".to_string()),
            transform: Matrix::IDENTITY,
            path: building_fill,
        });
    }
    if !road_minor.cmds.is_empty() {
        scene.commands.push(DrawCmd::Stroke {
            id: "roads-minor-casing".to_string(),
            paint: PaintRef::Solid(Color::from_rgba8(54, 42, 34, 255)),
            style: StrokeStyle {
                width: 3.4,
                cap: LineCap::Round,
                join: LineJoin::Round,
                miter_limit: 4.0,
            },
            opacity: 0.9,
            clip: Some("map-clip".to_string()),
            transform: Matrix::IDENTITY,
            path: road_minor.clone(),
        });
        scene.commands.push(DrawCmd::Stroke {
            id: "roads-minor-fill".to_string(),
            paint: PaintRef::Solid(Color::from_rgba8(244, 212, 114, 255)),
            style: StrokeStyle {
                width: 1.8,
                cap: LineCap::Round,
                join: LineJoin::Round,
                miter_limit: 4.0,
            },
            opacity: 0.98,
            clip: Some("map-clip".to_string()),
            transform: Matrix::IDENTITY,
            path: road_minor,
        });
    }
    if !road_primary.cmds.is_empty() {
        scene.commands.push(DrawCmd::Stroke {
            id: "roads-primary-casing".to_string(),
            paint: PaintRef::Solid(Color::from_rgba8(48, 32, 22, 255)),
            style: StrokeStyle {
                width: 4.6,
                cap: LineCap::Round,
                join: LineJoin::Round,
                miter_limit: 4.0,
            },
            opacity: 0.95,
            clip: Some("map-clip".to_string()),
            transform: Matrix::IDENTITY,
            path: road_primary.clone(),
        });
        scene.commands.push(DrawCmd::Stroke {
            id: "roads-primary-fill".to_string(),
            paint: PaintRef::Solid(Color::from_rgba8(232, 146, 36, 255)),
            style: StrokeStyle {
                width: 2.6,
                cap: LineCap::Round,
                join: LineJoin::Round,
                miter_limit: 4.0,
            },
            opacity: 1.0,
            clip: Some("map-clip".to_string()),
            transform: Matrix::IDENTITY,
            path: road_primary,
        });
    }
    if !other_lines.cmds.is_empty() {
        scene.commands.push(DrawCmd::Stroke {
            id: "other-overlays".to_string(),
            paint: PaintRef::Solid(Color::from_rgba8(74, 116, 62, 255)),
            style: StrokeStyle {
                width: 1.6,
                cap: LineCap::Round,
                join: LineJoin::Round,
                miter_limit: 4.0,
            },
            opacity: 0.85,
            clip: Some("map-clip".to_string()),
            transform: Matrix::IDENTITY,
            path: other_lines,
        });
    }
    if !landmark_halos.cmds.is_empty() {
        scene.commands.push(DrawCmd::Fill {
            id: "landmarks-halo".to_string(),
            paint: PaintRef::Solid(Color::from_rgba8(255, 252, 245, 255)),
            fill_rule: FillRule::NonZero,
            opacity: 0.96,
            clip: Some("map-clip".to_string()),
            transform: Matrix::IDENTITY,
            path: landmark_halos,
        });
        scene.commands.push(DrawCmd::Fill {
            id: "landmarks-core".to_string(),
            paint: PaintRef::Solid(Color::from_rgba8(198, 42, 42, 255)),
            fill_rule: FillRule::NonZero,
            opacity: 1.0,
            clip: Some("map-clip".to_string()),
            transform: Matrix::IDENTITY,
            path: landmark_cores,
        });
    }

    // 4. Map chrome: outer sheet border, map neatline, graticule ticks, scale bar, north arrow, legend swatches.
    let mut border_path = VecPath::new();
    push_rect(
        &mut border_path,
        10.0,
        10.0,
        f64::from(options.width) - 20.0,
        f64::from(options.height) - 20.0,
    );
    push_rect(&mut border_path, frame.x, frame.y, frame.w, frame.h);
    scene.commands.push(DrawCmd::Stroke {
        id: "map-neatline".to_string(),
        paint: PaintRef::Solid(Color::from_rgba8(32, 40, 52, 255)),
        style: StrokeStyle {
            width: 1.8,
            cap: LineCap::Square,
            join: LineJoin::Miter,
            miter_limit: 4.0,
        },
        opacity: 1.0,
        clip: None,
        transform: Matrix::IDENTITY,
        path: border_path,
    });

    if !tick_path.cmds.is_empty() {
        scene.commands.push(DrawCmd::Stroke {
            id: "graticule-ticks".to_string(),
            paint: PaintRef::Solid(Color::from_rgba8(32, 40, 52, 255)),
            style: StrokeStyle {
                width: 1.2,
                cap: LineCap::Butt,
                join: LineJoin::Miter,
                miter_limit: 4.0,
            },
            opacity: 1.0,
            clip: None,
            transform: Matrix::IDENTITY,
            path: tick_path,
        });
    }

    // Scale bar: 4 alternating dark/light segments below the map frame.
    let sb_x = frame.x;
    let sb_y = frame.y + frame.h + 32.0;
    let sb_h = 10.0;
    let seg_w = scale_bar_px / 4.0;
    let mut sb_dark = VecPath::new();
    let mut sb_light = VecPath::new();
    for i in 0..4 {
        let sx = sb_x + i as f64 * seg_w;
        if i % 2 == 0 {
            push_rect(&mut sb_dark, sx, sb_y, seg_w, sb_h);
        } else {
            push_rect(&mut sb_light, sx, sb_y, seg_w, sb_h);
        }
    }
    let mut sb_frame = VecPath::new();
    push_rect(&mut sb_frame, sb_x, sb_y, scale_bar_px, sb_h);
    scene.commands.push(DrawCmd::Fill {
        id: "scale-bar-dark".to_string(),
        paint: PaintRef::Solid(Color::from_rgba8(28, 34, 42, 255)),
        fill_rule: FillRule::NonZero,
        opacity: 1.0,
        clip: None,
        transform: Matrix::IDENTITY,
        path: sb_dark,
    });
    scene.commands.push(DrawCmd::Fill {
        id: "scale-bar-light".to_string(),
        paint: PaintRef::Solid(Color::from_rgba8(252, 250, 244, 255)),
        fill_rule: FillRule::NonZero,
        opacity: 1.0,
        clip: None,
        transform: Matrix::IDENTITY,
        path: sb_light,
    });
    scene.commands.push(DrawCmd::Stroke {
        id: "scale-bar-outline".to_string(),
        paint: PaintRef::Solid(Color::from_rgba8(28, 34, 42, 255)),
        style: StrokeStyle {
            width: 1.2,
            cap: LineCap::Square,
            join: LineJoin::Miter,
            miter_limit: 4.0,
        },
        opacity: 1.0,
        clip: None,
        transform: Matrix::IDENTITY,
        path: sb_frame,
    });

    // North arrow in right legend sidebar.
    let legend_x = frame.x + frame.w + 22.0;
    let na_cx = legend_x + 70.0;
    let na_top = frame.y + 18.0;
    let mut na_left = VecPath::new();
    push_polyline(
        &mut na_left,
        &[
            (na_cx, na_top),
            (na_cx - 12.0, na_top + 38.0),
            (na_cx, na_top + 28.0),
        ],
        true,
    );
    let mut na_right = VecPath::new();
    push_polyline(
        &mut na_right,
        &[
            (na_cx, na_top),
            (na_cx + 12.0, na_top + 38.0),
            (na_cx, na_top + 28.0),
        ],
        true,
    );
    scene.commands.push(DrawCmd::Fill {
        id: "north-arrow-left".to_string(),
        paint: PaintRef::Solid(Color::from_rgba8(28, 36, 48, 255)),
        fill_rule: FillRule::NonZero,
        opacity: 1.0,
        clip: None,
        transform: Matrix::IDENTITY,
        path: na_left,
    });
    scene.commands.push(DrawCmd::Stroke {
        id: "north-arrow-right".to_string(),
        paint: PaintRef::Solid(Color::from_rgba8(28, 36, 48, 255)),
        style: StrokeStyle {
            width: 1.4,
            cap: LineCap::Butt,
            join: LineJoin::Miter,
            miter_limit: 4.0,
        },
        opacity: 1.0,
        clip: None,
        transform: Matrix::IDENTITY,
        path: na_right,
    });

    // Legend swatches (elevation ramp bands).
    let ramp_y = frame.y + 92.0;
    for i in 0..5 {
        let t = i as f64 / 4.0;
        let c = hypsometric_color(t);
        let mut sw = VecPath::new();
        push_rect(&mut sw, legend_x + i as f64 * 26.0, ramp_y, 26.0, 14.0);
        scene.commands.push(DrawCmd::Fill {
            id: format!("legend-elev-{i}"),
            paint: PaintRef::Solid(Color::from_rgba8(
                c[0].round() as u8,
                c[1].round() as u8,
                c[2].round() as u8,
                255,
            )),
            fill_rule: FillRule::NonZero,
            opacity: 1.0,
            clip: None,
            transform: Matrix::IDENTITY,
            path: sw,
        });
    }

    scene
}

fn append_geom_lines(geom: &GeoGeometry, frame: &MapFrame, line_target: &mut VecPath) {
    match geom {
        GeoGeometry::LineString(pts) => {
            let px: Vec<(f64, f64)> = pts.iter().map(|&(x, y)| frame.geo_to_px(x, y)).collect();
            push_polyline(line_target, &px, false);
        }
        GeoGeometry::MultiLineString(lines) => {
            for line in lines {
                let px: Vec<(f64, f64)> =
                    line.iter().map(|&(x, y)| frame.geo_to_px(x, y)).collect();
                push_polyline(line_target, &px, false);
            }
        }
        GeoGeometry::Point(_)
        | GeoGeometry::MultiPoint(_)
        | GeoGeometry::Polygon { .. }
        | GeoGeometry::MultiPolygon(_) => {}
    }
}

fn append_geom_polys(geom: &GeoGeometry, frame: &MapFrame, poly_target: &mut VecPath) {
    match geom {
        GeoGeometry::Polygon {
            exterior,
            interiors,
        } => {
            let ext: Vec<(f64, f64)> = exterior
                .iter()
                .map(|&(x, y)| frame.geo_to_px(x, y))
                .collect();
            push_polyline(poly_target, &ext, true);
            for ring in interiors {
                let hole: Vec<(f64, f64)> =
                    ring.iter().map(|&(x, y)| frame.geo_to_px(x, y)).collect();
                push_polyline(poly_target, &hole, true);
            }
        }
        GeoGeometry::MultiPolygon(polys) => {
            for (ext, ints) in polys {
                let ext_px: Vec<(f64, f64)> =
                    ext.iter().map(|&(x, y)| frame.geo_to_px(x, y)).collect();
                push_polyline(poly_target, &ext_px, true);
                for ring in ints {
                    let hole: Vec<(f64, f64)> =
                        ring.iter().map(|&(x, y)| frame.geo_to_px(x, y)).collect();
                    push_polyline(poly_target, &hole, true);
                }
            }
        }
        GeoGeometry::Point(_)
        | GeoGeometry::MultiPoint(_)
        | GeoGeometry::LineString(_)
        | GeoGeometry::MultiLineString(_) => {}
    }
}

fn geometry_points(geom: &GeoGeometry) -> Vec<(f64, f64)> {
    match geom {
        GeoGeometry::Point(pt) => vec![*pt],
        GeoGeometry::MultiPoint(pts) => pts.clone(),
        _ => Vec::new(),
    }
}

fn composite_premul_over_opaque(base: &mut [u8], overlay_premul: &[u8]) {
    for (dst, src) in base
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(overlay_premul.as_chunks::<4>().0.iter())
    {
        let sa = f32::from(src[3]) / 255.0;
        if sa <= 0.0 {
            continue;
        }
        let inv = 1.0 - sa;
        dst[0] = (f32::from(src[0]) + f32::from(dst[0]) * inv)
            .clamp(0.0, 255.0)
            .round() as u8;
        dst[1] = (f32::from(src[1]) + f32::from(dst[1]) * inv)
            .clamp(0.0, 255.0)
            .round() as u8;
        dst[2] = (f32::from(src[2]) + f32::from(dst[2]) * inv)
            .clamp(0.0, 255.0)
            .round() as u8;
        dst[3] = 255;
    }
}

fn format_svg_polyline_d(pts: &[(f64, f64)], close: bool) -> String {
    let mut d = String::new();
    for (i, &(x, y)) in pts.iter().enumerate() {
        let cmd = if i == 0 { 'M' } else { 'L' };
        let _ = write!(d, "{cmd}{x:.2} {y:.2} ");
    }
    if close {
        d.push('Z');
    }
    d
}

#[allow(clippy::too_many_arguments)]
fn build_print_svg(
    dataset: &GeoRealDataset,
    frame: &MapFrame,
    options: &PrintMapOptions,
    contour_interval_m: f64,
    contours: &[ContourLevel],
    graticule: &[GraticuleLine],
    scale_bar_meters: f64,
    scale_bar_px: f64,
) -> String {
    let w = options.width;
    let h = options.height;
    let title = options
        .title
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&dataset.name);
    let crs_label = dataset.raster.crs().code.as_deref().unwrap_or("CUSTOM CRS");

    let mut svg = String::with_capacity(64 * 1024);
    let _ = writeln!(
        svg,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w}\" height=\"{h}\" viewBox=\"0 0 {w} {h}\">"
    );
    let _ = writeln!(
        svg,
        "<desc>Source CRS {}. Map CRS {}. Elevations {}.</desc>",
        xml_escape(&dataset.source_crs),
        xml_escape(dataset.raster.crs_definition()),
        dataset.raw_height_label()
    );
    svg.push_str("<defs>\n");
    let _ = writeln!(
        svg,
        "  <clipPath id=\"map-clip\"><rect x=\"{:.2}\" y=\"{:.2}\" width=\"{:.2}\" height=\"{:.2}\"/></clipPath>",
        frame.x, frame.y, frame.w, frame.h
    );
    svg.push_str("</defs>\n");
    let _ = writeln!(svg, "<rect width=\"{w}\" height=\"{h}\" fill=\"#f6f2e8\"/>");
    let _ = writeln!(
        svg,
        "<rect x=\"10\" y=\"10\" width=\"{}\" height=\"{}\" fill=\"none\" stroke=\"#202834\" stroke-width=\"1.8\"/>",
        w - 20,
        h - 20
    );

    // 1. Hillshade relief grid (clipped to map frame).
    svg.push_str("<g id=\"hillshade\" clip-path=\"url(#map-clip)\">\n");
    let cols = dataset.raster.width();
    let rows = dataset.raster.height();
    let step_c = (cols / 64).max(1);
    let step_r = (rows / 64).max(1);
    let sun = sun_vector(options.sun_azimuth_deg, options.sun_altitude_deg);
    let span_z = (dataset.max_elevation_m - dataset.min_elevation_m).max(1e-3);
    let dx_m = (dataset.ground_width_m / (cols - 1) as f64).max(1e-3);
    let dy_m = (dataset.ground_height_m / (rows - 1) as f64).max(1e-3);

    let mut r = 0;
    while r + step_r < rows {
        let r_next = (r + step_r).min(rows - 1);
        let mut c = 0;
        while c + step_c < cols {
            let c_next = (c + step_c).min(cols - 1);
            let cm = (c + c_next) / 2;
            let rm = (r + r_next) / 2;
            if let Some(z) = dataset.raster.value_at(cm, rm) {
                let zl = dataset
                    .raster
                    .value_at(cm.saturating_sub(1), rm)
                    .unwrap_or(z);
                let zr = dataset
                    .raster
                    .value_at((cm + 1).min(cols - 1), rm)
                    .unwrap_or(z);
                let zn = dataset
                    .raster
                    .value_at(cm, rm.saturating_sub(1))
                    .unwrap_or(z);
                let zs = dataset
                    .raster
                    .value_at(cm, (rm + 1).min(rows - 1))
                    .unwrap_or(z);
                let dz_dx = (zr - zl) / (2.0 * dx_m);
                let dz_dy = (zn - zs) / (2.0 * dy_m);
                let rgb = shaded_relief_rgb(
                    z,
                    dz_dx,
                    dz_dy,
                    dataset.min_elevation_m,
                    span_z,
                    sun,
                    options.vertical_exaggeration,
                );
                let (px0, py0) = frame.grid_to_px(c as f64, r as f64, cols, rows);
                let (px1, py1) = frame.grid_to_px(c_next as f64, r_next as f64, cols, rows);
                let _ = writeln!(
                    svg,
                    "  <rect x=\"{px0:.2}\" y=\"{py0:.2}\" width=\"{:.2}\" height=\"{:.2}\" fill=\"rgb({},{},{})\"/>",
                    (px1 - px0) + 0.6,
                    (py1 - py0) + 0.6,
                    rgb[0],
                    rgb[1],
                    rgb[2]
                );
            }
            c += step_c;
        }
        r += step_r;
    }
    svg.push_str("</g>\n");

    // 2. Graticule lines, ticks, and WGS84 coordinate labels.
    svg.push_str("<g id=\"graticule\">\n");
    svg.push_str("  <g clip-path=\"url(#map-clip)\" fill=\"none\" stroke=\"#2a4460\" stroke-width=\"0.85\" stroke-opacity=\"0.42\">\n");
    for line in graticule {
        let d = format_svg_polyline_d(&line.points, false);
        let _ = writeln!(
            svg,
            "    <path data-graticule=\"{}\" d=\"{d}\"/>",
            if line.is_meridian {
                "meridian"
            } else {
                "parallel"
            }
        );
    }
    svg.push_str("  </g>\n");
    for line in graticule {
        if let Some((tx, ty)) = line.tick_pos {
            if line.is_meridian {
                let _ = writeln!(
                    svg,
                    "  <line x1=\"{tx:.2}\" y1=\"{ty:.2}\" x2=\"{tx:.2}\" y2=\"{:.2}\" stroke=\"#202834\" stroke-width=\"1.2\"/>",
                    ty + 6.0
                );
                let _ = writeln!(
                    svg,
                    "  <text x=\"{tx:.2}\" y=\"{:.2}\" text-anchor=\"middle\" fill=\"#202834\" font-family=\"monospace\" font-size=\"10\">{}</text>",
                    ty + 19.0,
                    xml_escape(&line.label)
                );
            } else {
                let _ = writeln!(
                    svg,
                    "  <line x1=\"{:.2}\" y1=\"{ty:.2}\" x2=\"{tx:.2}\" y2=\"{ty:.2}\" stroke=\"#202834\" stroke-width=\"1.2\"/>",
                    tx - 6.0
                );
                let _ = writeln!(
                    svg,
                    "  <text x=\"{:.2}\" y=\"{:.2}\" text-anchor=\"end\" fill=\"#202834\" font-family=\"monospace\" font-size=\"10\">{}</text>",
                    tx - 9.0,
                    ty + 3.5,
                    xml_escape(&line.label)
                );
            }
        }
    }
    svg.push_str("</g>\n");

    // 3. Elevation contour lines.
    svg.push_str("<g id=\"contours\" clip-path=\"url(#map-clip)\" fill=\"none\">\n");
    svg.push_str("  <g id=\"contours-minor\" stroke=\"#88623e\" stroke-width=\"0.8\" stroke-opacity=\"0.65\">\n");
    for level in contours.iter().filter(|l| !l.major) {
        let mut d = String::new();
        for &(a, b) in &level.segments {
            let _ = write!(d, "M{:.2} {:.2} L{:.2} {:.2} ", a.0, a.1, b.0, b.1);
        }
        let _ = writeln!(
            svg,
            "    <path data-elevation-m=\"{:.1}\" d=\"{d}\"/>",
            level.elevation_m
        );
    }
    svg.push_str("  </g>\n");
    svg.push_str("  <g id=\"contours-major\" stroke=\"#56341a\" stroke-width=\"1.55\" stroke-opacity=\"0.88\">\n");
    for level in contours.iter().filter(|l| l.major) {
        let mut d = String::new();
        for &(a, b) in &level.segments {
            let _ = write!(d, "M{:.2} {:.2} L{:.2} {:.2} ", a.0, a.1, b.0, b.1);
        }
        let _ = writeln!(
            svg,
            "    <path data-elevation-m=\"{:.1}\" d=\"{d}\"/>",
            level.elevation_m
        );
    }
    svg.push_str("  </g>\n");
    svg.push_str("</g>\n");

    // 4. OSM / GeoJSON / GPKG vector overlays.
    svg.push_str("<g id=\"osm-overlays\" clip-path=\"url(#map-clip)\">\n");
    for feat in &dataset.overlays {
        let kind_attr = feat.kind.as_str();
        let name_attr = feat.label.as_deref().unwrap_or("");
        match &feat.geometry {
            GeoGeometry::LineString(pts) => {
                let px: Vec<(f64, f64)> = pts.iter().map(|&(x, y)| frame.geo_to_px(x, y)).collect();
                let d = format_svg_polyline_d(&px, false);
                emit_svg_line_overlay(&mut svg, feat, &d, kind_attr, name_attr);
            }
            GeoGeometry::MultiLineString(lines) => {
                for line in lines {
                    let px: Vec<(f64, f64)> =
                        line.iter().map(|&(x, y)| frame.geo_to_px(x, y)).collect();
                    let d = format_svg_polyline_d(&px, false);
                    emit_svg_line_overlay(&mut svg, feat, &d, kind_attr, name_attr);
                }
            }
            GeoGeometry::Polygon { exterior, .. } => {
                let px: Vec<(f64, f64)> = exterior
                    .iter()
                    .map(|&(x, y)| frame.geo_to_px(x, y))
                    .collect();
                let d = format_svg_polyline_d(&px, true);
                let (fill, stroke) = match feat.kind {
                    VectorOverlayKind::Waterway => ("#76b2e0", "#2070b8"),
                    VectorOverlayKind::Building => ("#524a44", "#241e1a"),
                    _ => ("#8eb07c", "#4a743e"),
                };
                let _ = writeln!(
                    svg,
                    "  <path data-kind=\"{kind_attr}\" data-name=\"{}\" d=\"{d}\" fill=\"{fill}\" fill-opacity=\"0.82\" stroke=\"{stroke}\" stroke-width=\"1.1\"/>",
                    xml_escape(name_attr)
                );
            }
            GeoGeometry::MultiPolygon(polys) => {
                for (ext, _) in polys {
                    let px: Vec<(f64, f64)> =
                        ext.iter().map(|&(x, y)| frame.geo_to_px(x, y)).collect();
                    let d = format_svg_polyline_d(&px, true);
                    let (fill, stroke) = match feat.kind {
                        VectorOverlayKind::Waterway => ("#76b2e0", "#2070b8"),
                        VectorOverlayKind::Building => ("#524a44", "#241e1a"),
                        _ => ("#8eb07c", "#4a743e"),
                    };
                    let _ = writeln!(
                        svg,
                        "  <path data-kind=\"{kind_attr}\" data-name=\"{}\" d=\"{d}\" fill=\"{fill}\" fill-opacity=\"0.82\" stroke=\"{stroke}\" stroke-width=\"1.1\"/>",
                        xml_escape(name_attr)
                    );
                }
            }
            GeoGeometry::Point(pt) => {
                let (px, py) = frame.geo_to_px(pt.0, pt.1);
                emit_svg_landmark(&mut svg, px, py, kind_attr, name_attr);
            }
            GeoGeometry::MultiPoint(pts) => {
                for &(gx, gy) in pts {
                    let (px, py) = frame.geo_to_px(gx, gy);
                    emit_svg_landmark(&mut svg, px, py, kind_attr, name_attr);
                }
            }
        }
    }
    svg.push_str("</g>\n");

    // 5. Neatline frame.
    let _ = writeln!(
        svg,
        "<rect x=\"{:.2}\" y=\"{:.2}\" width=\"{:.2}\" height=\"{:.2}\" fill=\"none\" stroke=\"#202834\" stroke-width=\"1.8\"/>",
        frame.x, frame.y, frame.w, frame.h
    );

    // 6. Metric scale bar.
    let sb_x = frame.x;
    let sb_y = frame.y + frame.h + 32.0;
    let sb_h = 10.0;
    let seg_w = scale_bar_px / 4.0;
    let half_label = format_metric_distance(scale_bar_meters * 0.5);
    let full_label = format_metric_distance(scale_bar_meters);
    let scale_denom = ((dataset.ground_width_m / (frame.w / 96.0 * 0.0254)).round() as u64).max(1);
    svg.push_str("<g id=\"scale-bar\">\n");
    for i in 0..4 {
        let sx = sb_x + i as f64 * seg_w;
        let fill = if i % 2 == 0 { "#1c222a" } else { "#fcfaf4" };
        let _ = writeln!(
            svg,
            "  <rect x=\"{sx:.2}\" y=\"{sb_y:.2}\" width=\"{seg_w:.2}\" height=\"{sb_h:.2}\" fill=\"{fill}\" stroke=\"#1c222a\" stroke-width=\"1.0\"/>"
        );
    }
    let _ = writeln!(
        svg,
        "  <text x=\"{sb_x:.2}\" y=\"{:.2}\" fill=\"#1c222a\" font-family=\"monospace\" font-size=\"10\">0 m</text>",
        sb_y + 23.0
    );
    let _ = writeln!(
        svg,
        "  <text x=\"{:.2}\" y=\"{:.2}\" text-anchor=\"middle\" fill=\"#1c222a\" font-family=\"monospace\" font-size=\"10\">{half_label}</text>",
        sb_x + scale_bar_px * 0.5,
        sb_y + 23.0
    );
    let _ = writeln!(
        svg,
        "  <text x=\"{:.2}\" y=\"{:.2}\" text-anchor=\"end\" fill=\"#1c222a\" font-family=\"monospace\" font-size=\"10\">{full_label}</text>",
        sb_x + scale_bar_px,
        sb_y + 23.0
    );
    let _ = writeln!(
        svg,
        "  <text x=\"{:.2}\" y=\"{:.2}\" fill=\"#364454\" font-family=\"monospace\" font-size=\"10\">SCALE ~ 1:{scale_denom} | CI: {contour_interval_m:.0} m | {crs_label}</text>",
        sb_x + scale_bar_px + 14.0,
        sb_y + 9.0
    );
    svg.push_str("</g>\n");

    // 7. Title banner, north arrow, and cartographic legend panel.
    let legend_x = frame.x + frame.w + 22.0;
    let na_cx = legend_x + 70.0;
    let na_top = frame.y + 18.0;
    svg.push_str("<g id=\"map-chrome\">\n");
    let _ = writeln!(
        svg,
        "  <text x=\"{:.2}\" y=\"34\" fill=\"#1c222a\" font-family=\"monospace\" font-size=\"16\" font-weight=\"bold\">BROADSWORD TOPOGRAPHIC MAP — {}</text>",
        frame.x,
        xml_escape(title)
    );
    let _ = writeln!(
        svg,
        "  <text x=\"{:.2}\" y=\"49\" fill=\"#425264\" font-family=\"monospace\" font-size=\"10\">CRS: {} | EXTENT: {:.0} m x {:.0} m | ELEV: {:.1}..{:.1} {}</text>",
        frame.x,
        xml_escape(crs_label),
        dataset.ground_width_m,
        dataset.ground_height_m,
        dataset.min_elevation_m,
        dataset.max_elevation_m,
        dataset.raw_height_label()
    );
    let _ = writeln!(
        svg,
        "  <polygon points=\"{na_cx:.1},{na_top:.1} {:.1},{:.1} {na_cx:.1},{:.1}\" fill=\"#1c2430\"/>",
        na_cx - 12.0,
        na_top + 38.0,
        na_top + 28.0
    );
    let _ = writeln!(
        svg,
        "  <polygon points=\"{na_cx:.1},{na_top:.1} {:.1},{:.1} {na_cx:.1},{:.1}\" fill=\"#fcfaf4\" stroke=\"#1c2430\" stroke-width=\"1.2\"/>",
        na_cx + 12.0,
        na_top + 38.0,
        na_top + 28.0
    );
    let _ = writeln!(
        svg,
        "  <text x=\"{na_cx:.1}\" y=\"{:.1}\" text-anchor=\"middle\" fill=\"#1c2430\" font-family=\"monospace\" font-size=\"12\" font-weight=\"bold\">N</text>",
        na_top - 4.0
    );

    let ramp_y = frame.y + 92.0;
    for i in 0..5 {
        let c = hypsometric_color(i as f64 / 4.0);
        let _ = writeln!(
            svg,
            "  <rect x=\"{:.1}\" y=\"{ramp_y:.1}\" width=\"26\" height=\"14\" fill=\"rgb({},{},{})\" stroke=\"#404854\" stroke-width=\"0.6\"/>",
            legend_x + i as f64 * 26.0,
            c[0].round() as u8,
            c[1].round() as u8,
            c[2].round() as u8
        );
    }
    let _ = writeln!(
        svg,
        "  <text x=\"{legend_x:.1}\" y=\"{:.1}\" fill=\"#202834\" font-family=\"monospace\" font-size=\"10\" font-weight=\"bold\">ELEVATION (m ASL)</text>",
        ramp_y - 6.0
    );
    let _ = writeln!(
        svg,
        "  <text x=\"{legend_x:.1}\" y=\"{:.1}\" fill=\"#364454\" font-family=\"monospace\" font-size=\"9\">{:.0} m</text>",
        ramp_y + 26.0,
        dataset.min_elevation_m
    );
    let _ = writeln!(
        svg,
        "  <text x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"end\" fill=\"#364454\" font-family=\"monospace\" font-size=\"9\">{:.0} m</text>",
        legend_x + 130.0,
        ramp_y + 26.0,
        dataset.max_elevation_m
    );

    let info_y = ramp_y + 52.0;
    let lines = [
        format!(
            "DEM: {}x{}",
            dataset.raster.width(),
            dataset.raster.height()
        ),
        format!("CONTOURS: {contour_interval_m:.0} m"),
        format!("SLOPE: {:.1} deg", dataset.mean_slope_deg),
        format!("ROADS: {}", dataset.overlay_count(VectorOverlayKind::Road)),
        format!(
            "WATER: {}",
            dataset.overlay_count(VectorOverlayKind::Waterway)
        ),
        format!(
            "BLDGS: {}",
            dataset.overlay_count(VectorOverlayKind::Building)
        ),
        format!(
            "POIS:  {}",
            dataset.overlay_count(VectorOverlayKind::Landmark)
        ),
        format!("CRS:   {crs_label}"),
        "ENGINE: gis-core+vector2d".to_string(),
    ];
    for (idx, line) in lines.iter().enumerate() {
        let _ = writeln!(
            svg,
            "  <text x=\"{legend_x:.1}\" y=\"{:.1}\" fill=\"#263242\" font-family=\"monospace\" font-size=\"10\">{}</text>",
            info_y + idx as f64 * 17.0,
            xml_escape(line)
        );
    }
    svg.push_str("</g>\n");
    svg.push_str("</svg>\n");
    svg
}

fn emit_svg_line_overlay(
    svg: &mut String,
    feat: &VectorOverlayFeature,
    d: &str,
    kind_attr: &str,
    name_attr: &str,
) {
    match feat.kind {
        VectorOverlayKind::Road => {
            let is_major = feat.highway.as_deref().is_some_and(|h| {
                matches!(
                    h,
                    "motorway" | "trunk" | "primary" | "secondary" | "tertiary"
                )
            });
            let (casing_w, inner_w, inner_col) = if is_major {
                ("4.6", "2.6", "#e89224")
            } else {
                ("3.4", "1.8", "#f4d472")
            };
            let _ = writeln!(
                svg,
                "  <path data-kind=\"{kind_attr}\" data-name=\"{}\" d=\"{d}\" fill=\"none\" stroke=\"#302016\" stroke-width=\"{casing_w}\" stroke-linecap=\"round\" stroke-linejoin=\"round\"/>",
                xml_escape(name_attr)
            );
            let _ = writeln!(
                svg,
                "  <path data-kind=\"{kind_attr}\" data-name=\"{}\" d=\"{d}\" fill=\"none\" stroke=\"{inner_col}\" stroke-width=\"{inner_w}\" stroke-linecap=\"round\" stroke-linejoin=\"round\"/>",
                xml_escape(name_attr)
            );
        }
        VectorOverlayKind::Waterway => {
            let _ = writeln!(
                svg,
                "  <path data-kind=\"{kind_attr}\" data-name=\"{}\" d=\"{d}\" fill=\"none\" stroke=\"#2070b8\" stroke-width=\"2.5\" stroke-linecap=\"round\" stroke-linejoin=\"round\"/>",
                xml_escape(name_attr)
            );
        }
        _ => {
            let _ = writeln!(
                svg,
                "  <path data-kind=\"{kind_attr}\" data-name=\"{}\" d=\"{d}\" fill=\"none\" stroke=\"#4a743e\" stroke-width=\"1.6\" stroke-linecap=\"round\"/>",
                xml_escape(name_attr)
            );
        }
    }
}

fn emit_svg_landmark(svg: &mut String, px: f64, py: f64, kind_attr: &str, name_attr: &str) {
    let _ = writeln!(
        svg,
        "  <polygon data-kind=\"{kind_attr}\" data-name=\"{}\" points=\"{px:.2},{:.2} {:.2},{py:.2} {px:.2},{:.2} {:.2},{py:.2}\" fill=\"#c62a2a\" stroke=\"#fffcf5\" stroke-width=\"1.8\"/>",
        xml_escape(name_attr),
        py - 5.0,
        px + 5.0,
        py + 5.0,
        px - 5.0
    );
    if !name_attr.is_empty() {
        let _ = writeln!(
            svg,
            "  <text x=\"{:.2}\" y=\"{:.2}\" fill=\"#1e1a18\" font-family=\"monospace\" font-size=\"10\" font-weight=\"bold\">{}</text>",
            px + 8.0,
            py + 3.5,
            xml_escape(name_attr)
        );
    }
}

/// Renders a print-ready cartographic map (hillshade, contours, OSM/GeoJSON overlays,
/// metric scale bar, and lat/lon graticule) to BOTH SVG and PNG using `platform/vector2d`.
pub fn export_print_map(
    dataset: &GeoRealDataset,
    options: &PrintMapOptions,
) -> Result<PrintMapExport, String> {
    if options.width < 240 || options.height < 180 {
        return Err(format!(
            "print map dimensions {}x{} too small (minimum 240x180)",
            options.width, options.height
        ));
    }

    let frame = MapFrame::from_canvas(options.width, options.height, dataset);
    let (contour_interval_m, contours) = extract_contours(dataset, &frame, options);
    let contour_segment_count: usize = contours.iter().map(|l| l.segments.len()).sum();
    let graticule = build_graticule(dataset, &frame, options)?;
    let (scale_bar_meters, scale_bar_px) = choose_scale_bar_meters(dataset.ground_width_m, frame.w);

    let svg_text = build_print_svg(
        dataset,
        &frame,
        options,
        contour_interval_m,
        &contours,
        &graticule,
        scale_bar_meters,
        scale_bar_px,
    );

    let mut base_rgba = render_hillshade_base_rgba(dataset, &frame, options);
    let scene = build_vector2d_overlay_scene(
        dataset,
        &frame,
        options,
        &contours,
        &graticule,
        scale_bar_px,
    );
    let rendered = render_vector_scene(&scene, options.width, options.height)
        .map_err(|e| format!("vector2d print map render failed: {e}"))?;
    composite_premul_over_opaque(&mut base_rgba, &rendered.data);
    let png_bytes = export_rgba_png_bytes(options.width, options.height, &base_rgba)
        .map_err(|e| format!("PNG encode failed: {e}"))?;

    Ok(PrintMapExport {
        svg_text,
        png_bytes,
        width: options.width,
        height: options.height,
        contour_interval_m,
        contour_segment_count,
        road_count: dataset.overlay_count(VectorOverlayKind::Road),
        waterway_count: dataset.overlay_count(VectorOverlayKind::Waterway),
        building_count: dataset.overlay_count(VectorOverlayKind::Building),
        landmark_count: dataset.overlay_count(VectorOverlayKind::Landmark),
        graticule_line_count: graticule.len(),
        scale_bar_meters,
        svg_uri: None,
        png_uri: None,
    })
}

/// Exports print-ready SVG + PNG maps and publishes both artifacts to `doc.db` (`AssetDb`).
pub fn export_print_map_and_publish(
    dataset: &GeoRealDataset,
    options: &PrintMapOptions,
    doc: &mut LiveDocument,
) -> Result<PrintMapExport, String> {
    let mut exported = export_print_map(dataset, options)?;
    let svg_uri = format!("geo://maps/{}_print.svg", dataset.name);
    let png_uri = format!("geo://maps/{}_print.png", dataset.name);
    let crs_label = dataset.raster.crs_definition().to_owned();

    let mut shared_meta = BTreeMap::new();
    shared_meta.insert("engine".into(), "gis-core::facade+vector2d".into());
    shared_meta.insert("crs".into(), crs_label);
    shared_meta.insert(
        "dem_dims".into(),
        format!("{}x{}", dataset.raster.width(), dataset.raster.height()),
    );
    shared_meta.insert(
        "elevation_range_m".into(),
        format!(
            "{:.2}..{:.2}",
            dataset.min_elevation_m, dataset.max_elevation_m
        ),
    );
    shared_meta.insert(
        "contour_interval_m".into(),
        format!("{:.2}", exported.contour_interval_m),
    );
    shared_meta.insert(
        "scale_bar_m".into(),
        format!("{:.1}", exported.scale_bar_meters),
    );
    shared_meta.insert("roads".into(), exported.road_count.to_string());
    shared_meta.insert("waterways".into(), exported.waterway_count.to_string());
    shared_meta.insert(
        "graticule_lines".into(),
        exported.graticule_line_count.to_string(),
    );

    let mut svg_meta = shared_meta.clone();
    svg_meta.insert("format".into(), "svg_print_map".into());
    doc.db.upsert(
        &svg_uri,
        AssetKind::Generic,
        exported.svg_text.as_bytes().to_vec(),
        svg_meta,
    );

    let mut png_meta = shared_meta;
    png_meta.insert("format".into(), "png_print_map".into());
    png_meta.insert("width".into(), exported.width.to_string());
    png_meta.insert("height".into(), exported.height.to_string());
    doc.db.upsert(
        &png_uri,
        AssetKind::Texture,
        exported.png_bytes.clone(),
        png_meta,
    );

    exported.svg_uri = Some(svg_uri);
    exported.png_uri = Some(png_uri);
    Ok(exported)
}

/// Builds a `PlayableLevel` carrying exact real DEM meter elevations on the 65x65
/// `game-runtime` terrain grid and publishes the `.bslevel` record into `AssetDb`.
pub fn build_game_terrain_handoff(
    dataset: &GeoRealDataset,
    doc: &mut LiveDocument,
) -> Result<GameTerrainHandoff, String> {
    let (x_left, x_right, y_north, y_south) = dataset.cell_center_extent();
    let fallback_elev = 0.5 * (dataset.min_elevation_m + dataset.max_elevation_m);

    let mut raw_heights: Vec<Option<f64>> =
        Vec::with_capacity(GAME_TERRAIN_VERTICES * GAME_TERRAIN_VERTICES);
    let mut valid_count = 0usize;
    for iz in 0..GAME_TERRAIN_VERTICES {
        let v = iz as f64 / GAME_TERRAIN_GRID_N as f64;
        let gy = y_north + v * (y_south - y_north);
        for ix in 0..GAME_TERRAIN_VERTICES {
            let u = ix as f64 / GAME_TERRAIN_GRID_N as f64;
            let gx = x_left + u * (x_right - x_left);
            let sample = dataset.raster.sample_bilinear(gx, gy);
            if let Some(elev) = sample {
                if !elev.is_finite() {
                    return Err(format!("non-finite DEM elevation at grid ({ix}, {iz})"));
                }
                valid_count += 1;
            }
            raw_heights.push(sample);
        }
    }
    if valid_count == 0 {
        return Err("DEM produced zero valid elevation samples on heightfield grid".to_string());
    }

    // Fill any NODATA border cells (e.g. rotated corners after GDAL CRS warp) by diffusing
    // outward from valid neighbors so boundary triangles never jump to a global mean.
    let mut filled = raw_heights;
    let max_passes = GAME_TERRAIN_VERTICES * 2;
    for _ in 0..max_passes {
        let mut next = filled.clone();
        let mut remaining = 0usize;
        for iz in 0..GAME_TERRAIN_VERTICES {
            for ix in 0..GAME_TERRAIN_VERTICES {
                let idx = iz * GAME_TERRAIN_VERTICES + ix;
                if filled[idx].is_some() {
                    continue;
                }
                let mut sum = 0.0_f64;
                let mut wsum = 0.0_f64;
                for dz in -1_isize..=1 {
                    for dx in -1_isize..=1 {
                        if dx == 0 && dz == 0 {
                            continue;
                        }
                        let nx = ix as isize + dx;
                        let nz = iz as isize + dz;
                        if nx >= 0
                            && nx < GAME_TERRAIN_VERTICES as isize
                            && nz >= 0
                            && nz < GAME_TERRAIN_VERTICES as isize
                        {
                            let nidx = (nz as usize) * GAME_TERRAIN_VERTICES + (nx as usize);
                            if let Some(v) = filled[nidx] {
                                let w = if dx == 0 || dz == 0 { 1.0 } else { 0.5 };
                                sum += v * w;
                                wsum += w;
                            }
                        }
                    }
                }
                if wsum > 0.0 {
                    next[idx] = Some(sum / wsum);
                } else {
                    remaining += 1;
                }
            }
        }
        filled = next;
        if remaining == 0 {
            break;
        }
    }

    let heights: Vec<f32> = filled
        .into_iter()
        .map(|opt| opt.unwrap_or(fallback_elev) as f32)
        .collect();

    let hf = TerrainHeightfield {
        ncols: GAME_TERRAIN_VERTICES,
        nrows: GAME_TERRAIN_VERTICES,
        heights,
    };

    let mapping = TerrainWorldMapping {
        x_left,
        x_right,
        y_north,
        y_south,
        world_size: GAME_TERRAIN_WORLD_SIZE,
        crs: dataset.raster.crs().clone(),
        datum_offset_m: 0.0,
    };

    let center_elev = hf.sample_bilinear(0.5, 0.5);
    let relief_m = (dataset.max_elevation_m - dataset.min_elevation_m).max(10.0) as f32;
    let mut level = PlayableLevel::new(&dataset.name);
    level.biome = dataset.biome;
    level.terrain_world_size = GAME_TERRAIN_WORLD_SIZE;
    level.terrain_height_scale = relief_m;
    level.player_spawn = [0.0, center_elev, 0.0];
    level.heightfield = Some(hf);

    // Populate landmark entities from real vector POIs inside DEM bounds.
    let mut next_id = 1u64;
    for feat in &dataset.overlays {
        if feat.kind != VectorOverlayKind::Landmark {
            continue;
        }
        for (gx, gy) in geometry_points(&feat.geometry) {
            if let Some((wx, wz)) = mapping.geo_to_world(gx, gy) {
                let elev = dataset
                    .raster
                    .sample_bilinear(gx, gy)
                    .unwrap_or(fallback_elev) as f32;
                let ename = feat
                    .label
                    .as_deref()
                    .map(sanitize_dataset_name)
                    .unwrap_or_else(|| format!("poi_{next_id}"));
                level.entities.push(LevelEntity {
                    id: next_id,
                    name: ename,
                    kind: LevelEntityKind::Prop,
                    pos: [wx, elev, wz],
                    yaw: 0.0,
                    speed: 0.0,
                });
                next_id += 1;
            }
        }
    }

    let level_text = level.to_text().map_err(|e| e.to_string())?;
    let level_uri = format!("geo://levels/{}.bslevel", dataset.name);
    let mut meta = BTreeMap::new();
    meta.insert("engine".into(), "gis-core::facade".into());
    meta.insert("crs".into(), dataset.raster.crs_definition().to_owned());
    meta.insert("biome".into(), level.biome.as_str().into());
    meta.insert(
        "dims".into(),
        format!("{GAME_TERRAIN_VERTICES}x{GAME_TERRAIN_VERTICES}"),
    );
    meta.insert(
        "min_elevation_m".into(),
        format!("{:.3}", dataset.min_elevation_m),
    );
    meta.insert(
        "max_elevation_m".into(),
        format!("{:.3}", dataset.max_elevation_m),
    );
    doc.db
        .upsert(&level_uri, AssetKind::Scene, level_text.into_bytes(), meta);

    Ok(GameTerrainHandoff {
        level,
        mapping,
        level_uri,
        min_elevation_m: dataset.min_elevation_m,
        max_elevation_m: dataset.max_elevation_m,
    })
}

/// Instantiates a real `game-runtime` `PlayableGame` loaded directly from the DEM `PlayableLevel`.
#[must_use]
pub fn create_game_runtime_session(handoff: &GameTerrainHandoff) -> PlayableGame {
    PlayableGame::from_level(Some(&handoff.level), false)
}

/// Verifies `game-runtime` terrain height queries match the source GeoTIFF elevation within
/// `max_err_m` meters across a `sample_grid x sample_grid` lattice spanning the DEM.
pub fn verify_terrain_elevation_accuracy(
    dataset: &GeoRealDataset,
    handoff: &GameTerrainHandoff,
    session: &PlayableGame,
    sample_grid: usize,
    max_err_m: f64,
) -> Result<TerrainAccuracyReport, String> {
    if sample_grid < 2 {
        return Err("sample_grid must be >= 2".to_string());
    }
    if !max_err_m.is_finite() || max_err_m <= 0.0 {
        return Err("max_err_m must be finite and > 0".to_string());
    }

    let (x_left, x_right, y_north, y_south) = dataset.cell_center_extent();
    let mut samples_checked = 0usize;
    let mut max_abs_err_m = 0.0_f64;
    let mut worst_sample: Option<(usize, usize, f64, f64)> = None;
    let mut sum_abs_err_m = 0.0_f64;
    let mut sum_sq_err_m = 0.0_f64;

    for r in 0..sample_grid {
        let v = r as f64 / (sample_grid - 1) as f64;
        let gy = y_north + v * (y_south - y_north);
        for c in 0..sample_grid {
            let u = c as f64 / (sample_grid - 1) as f64;
            let gx = x_left + u * (x_right - x_left);
            let Some(expected_m) = dataset.raster.sample_bilinear(gx, gy) else {
                continue;
            };
            let (wx, wz) = handoff
                .mapping
                .geo_to_world(gx, gy)
                .ok_or_else(|| format!("geo_to_world failed at ({gx}, {gy})"))?;
            let queried_m =
                f64::from(session.terrain_height_at(wx, wz)) + handoff.mapping.datum_offset_m;
            if !queried_m.is_finite() {
                return Err(format!(
                    "non-finite game-runtime terrain height at ({wx}, {wz})"
                ));
            }
            let err = (queried_m - expected_m).abs();
            if err > max_abs_err_m {
                max_abs_err_m = err;
                worst_sample = Some((c, r, expected_m, queried_m));
            }
            sum_abs_err_m += err;
            sum_sq_err_m += err * err;
            samples_checked += 1;
        }
    }

    if samples_checked == 0 {
        return Err("no valid DEM elevation samples were checked".to_string());
    }

    let report = TerrainAccuracyReport {
        samples_checked,
        max_abs_err_m,
        mean_abs_err_m: sum_abs_err_m / samples_checked as f64,
        rms_err_m: (sum_sq_err_m / samples_checked as f64).sqrt(),
    };

    if report.max_abs_err_m >= max_err_m {
        let worst = worst_sample
            .map(|(c, r, exp, got)| format!(" at ({c},{r}): dem={exp:.3}m runtime={got:.3}m"))
            .unwrap_or_default();
        return Err(format!(
            "game-runtime terrain elevation error {:.4} m >= tolerance {:.4} m (rms {:.4} m across {} samples{worst})",
            report.max_abs_err_m, max_err_m, report.rms_err_m, report.samples_checked
        ));
    }

    Ok(report)
}

/// Runs the complete Geo Studio real import pipeline:
/// GeoTIFF + vector import -> print-ready SVG+PNG export -> `game-runtime` terrain handoff +
/// `< 0.1 m` elevation verification -> `AssetDb` publishing.
pub fn run_geo_real_pipeline(
    config: &GeoImportConfig,
    map_options: &PrintMapOptions,
    doc: &mut LiveDocument,
) -> Result<
    (
        GeoRealDataset,
        PrintMapExport,
        GameTerrainHandoff,
        GeoRealImportSummary,
    ),
    String,
> {
    let (dataset, sha256) = observe_file(&config.dem_path, None, || import_geo_dataset(config))?;
    let map = export_print_map_and_publish(&dataset, map_options, doc)?;
    let handoff = build_game_terrain_handoff(&dataset, doc)?;
    let session = create_game_runtime_session(&handoff);
    let accuracy = verify_terrain_elevation_accuracy(&dataset, &handoff, &session, 17, 0.1)?;
    record_last_imported_terrain(config, &dataset, sha256, doc)?;

    let summary = GeoRealImportSummary {
        name: dataset.name.clone(),
        dims: (dataset.raster.width(), dataset.raster.height()),
        crs_label: dataset.raster.crs_definition().to_owned(),
        min_elevation_m: dataset.min_elevation_m,
        max_elevation_m: dataset.max_elevation_m,
        overlay_features: dataset.overlays.len(),
        svg_uri: map.svg_uri.clone().unwrap_or_default(),
        png_uri: map.png_uri.clone().unwrap_or_default(),
        level_uri: handoff.level_uri.clone(),
        svg_bytes: map.svg_text.len(),
        png_bytes: map.png_bytes.len(),
        max_terrain_err_m: accuracy.max_abs_err_m,
    };

    Ok((dataset, map, handoff, summary))
}

/// A remembered selection pins both the original file and (where supported)
/// the exact north-first grid passed to the live bridge after any warp.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerrainReference {
    pub sha256: String,
    pub grid_sha256: Option<String>,
    pub source_crs: String,
    pub raw_unit: Option<String>,
}

/// Hash the file on either side of the GDAL read, including any requested
/// warp. A cold live run checks a pinned digest before opening replacement
/// bytes. Project open and the offline cache never inspect this path.
fn observe_file<T>(
    path: &Path,
    expected: Option<&str>,
    read: impl FnOnce() -> Result<T, String>,
) -> Result<(T, String), String> {
    let digest = || {
        if !path.is_file() {
            return Err(format!(
                "DEM {} is missing or not a regular file",
                path.display()
            ));
        }
        let mut file = std::fs::File::open(path)
            .map_err(|e| format!("cannot open DEM {}: {e}", path.display()))?;
        sha256_reader(&mut file)
            .map(|(_, hash)| hash)
            .map_err(|e| format!("cannot read DEM {}: {e}", path.display()))
    };
    let before = digest()?;
    if let Some(saved) = expected
        && saved != before
    {
        return Err(format!(
            "remembered DEM changed at {} (expected SHA-256 {saved}, found {before}). Reimport to select the new file.",
            path.display()
        ));
    }
    let result = read()?;
    if digest()? != before {
        return Err(format!("DEM changed while reading {}", path.display()));
    }
    Ok((result, before))
}

/// Metadata describing the most recently imported real GeoTIFF terrain so
/// `geo_live_terrain` can run on it by default instead of a preset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RememberedGeoTerrain {
    pub name: String,
    pub dem_path: PathBuf,
    pub target_crs: Option<String>,
    pub crs: String,
    pub dims: (usize, usize),
    /// Exact adapter refusal when the imported raster cannot be passed unchanged
    /// to `geo_terrain_bridge` (e.g. geographic CRS, NODATA holes, > 256x256).
    pub adapter_error: Option<String>,
    /// Absent only for v1 documents, whose original bytes cannot be verified.
    pub source: Option<TerrainReference>,
}

fn record_last_imported_terrain(
    config: &GeoImportConfig,
    dataset: &GeoRealDataset,
    sha256: String,
    doc: &mut LiveDocument,
) -> Result<(), String> {
    let dem_path =
        std::fs::canonicalize(&config.dem_path).unwrap_or_else(|_| config.dem_path.clone());
    let grid = terrain_from_raster(&dataset.name, &dataset.raster)
        .map_err(|err| err.to_string())
        .and_then(|terrain| {
            crate::geo_terrain_bridge::validate_projected_metric_crs(dataset.raster.crs())
                .map_err(|err| err.to_string())?;
            Ok(encode_imported_terrain_grid(&terrain))
        });
    let info = RememberedGeoTerrain {
        name: dataset.name.clone(),
        dem_path,
        target_crs: config.target_crs.clone(),
        crs: dataset.raster.crs_definition().to_owned(),
        dims: (dataset.raster.width(), dataset.raster.height()),
        adapter_error: grid.as_ref().err().cloned(),
        source: Some(TerrainReference {
            sha256,
            grid_sha256: grid.as_ref().ok().map(|bytes| sha256_hex(bytes)),
            source_crs: dataset.source_crs.clone(),
            raw_unit: dataset.raw_unit.clone(),
        }),
    };
    // Validate the complete reference before replacing either cache record.
    let encoded = encode_remembered_terrain(&info)?;
    match grid {
        Ok(bytes) => {
            let mut grid_meta = BTreeMap::new();
            grid_meta.insert("format".into(), "broadsword.geo_imported_grid.v1".into());
            grid_meta.insert("name".into(), info.name.clone());
            grid_meta.insert("crs".into(), info.crs.clone());
            grid_meta.insert("dims".into(), format!("{}x{}", info.dims.0, info.dims.1));
            doc.db.upsert(
                LAST_IMPORTED_TERRAIN_GRID_URI,
                AssetKind::Generic,
                bytes,
                grid_meta,
            );
        }
        Err(_) => {
            let _ = doc.db.remove_by_uri(LAST_IMPORTED_TERRAIN_GRID_URI);
        }
    }
    let mut meta = BTreeMap::new();
    meta.insert("format".into(), REMEMBERED_TERRAIN_FORMAT.into());
    meta.insert("name".into(), info.name.clone());
    meta.insert("crs".into(), info.crs.clone());
    doc.db.upsert(
        LAST_IMPORTED_TERRAIN_URI,
        AssetKind::Generic,
        encoded.into_bytes(),
        meta,
    );
    Ok(())
}

/// Encodes a [`RememberedGeoTerrain`] into deterministic canonical JSON.
pub fn encode_remembered_terrain(info: &RememberedGeoTerrain) -> Result<String, String> {
    validate_remembered_terrain(info)?;
    let dem_path = info.dem_path.to_str().ok_or_else(|| {
        format!(
            "imported DEM path is not valid UTF-8: {}",
            info.dem_path.display()
        )
    })?;
    let mut root = BTreeMap::new();
    root.insert(
        "format".to_owned(),
        JsonValue::String(REMEMBERED_TERRAIN_FORMAT.to_owned()),
    );
    let version = if let Some(source) = &info.source {
        let mut fields = BTreeMap::new();
        fields.insert("sha256".into(), JsonValue::String(source.sha256.clone()));
        fields.insert(
            "source_crs".into(),
            JsonValue::String(source.source_crs.clone()),
        );
        for (key, field) in [
            ("grid_sha256", &source.grid_sha256),
            ("raw_unit", &source.raw_unit),
        ] {
            fields.insert(
                key.into(),
                field.clone().map_or(JsonValue::Null, JsonValue::String),
            );
        }
        root.insert("source".into(), JsonValue::Object(fields));
        REMEMBERED_TERRAIN_VERSION
    } else {
        1
    };
    root.insert("version".to_owned(), JsonValue::Int(version as i64));
    root.insert("name".to_owned(), JsonValue::String(info.name.clone()));
    root.insert(
        "dem_path".to_owned(),
        JsonValue::String(dem_path.to_owned()),
    );
    root.insert(
        "target_crs".to_owned(),
        info.target_crs
            .as_ref()
            .map_or(JsonValue::Null, |crs| JsonValue::String(crs.clone())),
    );
    root.insert("crs".to_owned(), JsonValue::String(info.crs.clone()));
    root.insert(
        "dims".to_owned(),
        JsonValue::Array(vec![
            JsonValue::Int(i64::try_from(info.dims.0).map_err(|_| "DEM width overflow")?),
            JsonValue::Int(i64::try_from(info.dims.1).map_err(|_| "DEM height overflow")?),
        ]),
    );
    root.insert(
        "adapter_error".to_owned(),
        info.adapter_error
            .as_ref()
            .map_or(JsonValue::Null, |err| JsonValue::String(err.clone())),
    );
    let encoded = to_json_canonical(&JsonValue::Object(root))
        .map_err(|e| format!("failed to encode remembered terrain: {e}"))?;
    if encoded.len() > MAX_REMEMBERED_TERRAIN_BYTES {
        return Err(format!(
            "remembered terrain payload ({} bytes) exceeds limit ({MAX_REMEMBERED_TERRAIN_BYTES})",
            encoded.len()
        ));
    }
    Ok(encoded)
}

/// Parses and fail-closed validates a [`RememberedGeoTerrain`] JSON payload.
pub fn decode_remembered_terrain(payload: &str) -> Result<RememberedGeoTerrain, String> {
    if payload.is_empty() || payload.len() > MAX_REMEMBERED_TERRAIN_BYTES {
        return Err(format!(
            "remembered terrain payload size ({} bytes) out of bounds",
            payload.len()
        ));
    }
    let root = parse_json_with_options(
        payload,
        JsonOptions::strict(MAX_REMEMBERED_TERRAIN_BYTES, MAX_REMEMBERED_TERRAIN_DEPTH),
    )
    .map_err(|e| format!("malformed remembered terrain JSON: {e}"))?;
    let map = root
        .as_object()
        .ok_or("remembered terrain JSON must be an object")?;
    for key in REMEMBERED_TERRAIN_KEYS {
        if !map.contains_key(*key) {
            return Err(format!("remembered terrain missing required field `{key}`"));
        }
    }
    let format = map
        .get("format")
        .and_then(JsonValue::as_str)
        .ok_or("remembered terrain `format` must be a string")?;
    if format != REMEMBERED_TERRAIN_FORMAT {
        return Err(format!(
            "unsupported remembered terrain format `{format}` (expected `{REMEMBERED_TERRAIN_FORMAT}`)"
        ));
    }
    let version = map
        .get("version")
        .and_then(JsonValue::as_u64)
        .ok_or("remembered terrain `version` must be an integer")?;
    if !matches!(version, 1 | REMEMBERED_TERRAIN_VERSION) {
        return Err(format!("unsupported remembered terrain version {version}"));
    }
    if let Some(unknown) = map.keys().find(|key| {
        !REMEMBERED_TERRAIN_KEYS.contains(&key.as_str())
            && !(version == REMEMBERED_TERRAIN_VERSION && *key == "source")
    }) {
        return Err(format!("remembered terrain has unknown field {unknown}"));
    }
    let source = if version == REMEMBERED_TERRAIN_VERSION {
        let fields = map
            .get("source")
            .and_then(JsonValue::as_object)
            .ok_or("remembered terrain source must be an object")?;
        let required = |field: &str| {
            fields
                .get(field)
                .and_then(JsonValue::as_str)
                .map(str::to_owned)
                .ok_or_else(|| format!("remembered terrain source {field} must be a string"))
        };
        let optional = |field: &str| match fields.get(field) {
            Some(JsonValue::Null) => Ok(None),
            _ => required(field).map(Some),
        };
        let reference = TerrainReference {
            sha256: required("sha256")?,
            grid_sha256: optional("grid_sha256")?,
            source_crs: required("source_crs")?,
            raw_unit: optional("raw_unit")?,
        };
        if fields.len() != 4 {
            return Err("unknown field in remembered terrain source".into());
        }
        Some(reference)
    } else {
        None
    };
    let name = map
        .get("name")
        .and_then(JsonValue::as_str)
        .ok_or("remembered terrain `name` must be a string")?
        .to_owned();
    let dem_path = PathBuf::from(
        map.get("dem_path")
            .and_then(JsonValue::as_str)
            .ok_or("remembered terrain `dem_path` must be a string")?,
    );
    let target_crs = match map.get("target_crs") {
        Some(JsonValue::Null) => None,
        Some(JsonValue::String(s)) => Some(s.clone()),
        _ => return Err("remembered terrain `target_crs` must be a string or null".into()),
    };
    let crs = map
        .get("crs")
        .and_then(JsonValue::as_str)
        .ok_or("remembered terrain `crs` must be a string")?
        .to_owned();
    let dims_arr = map
        .get("dims")
        .and_then(JsonValue::as_array)
        .ok_or("remembered terrain `dims` must be a 2-element array")?;
    if dims_arr.len() != 2 {
        return Err("remembered terrain `dims` must have 2 elements".into());
    }
    let w = dims_arr[0]
        .as_u64()
        .and_then(|v| usize::try_from(v).ok())
        .ok_or("remembered terrain `dims[0]` must be a non-negative integer")?;
    let h = dims_arr[1]
        .as_u64()
        .and_then(|v| usize::try_from(v).ok())
        .ok_or("remembered terrain `dims[1]` must be a non-negative integer")?;
    let adapter_error = match map.get("adapter_error") {
        Some(JsonValue::Null) => None,
        Some(JsonValue::String(s)) => Some(s.clone()),
        _ => return Err("remembered terrain `adapter_error` must be a string or null".into()),
    };

    let info = RememberedGeoTerrain {
        name,
        dem_path,
        target_crs,
        crs,
        dims: (w, h),
        adapter_error,
        source,
    };
    validate_remembered_terrain(&info)?;
    Ok(info)
}

fn validate_remembered_terrain(info: &RememberedGeoTerrain) -> Result<(), String> {
    if let Some(source) = &info.source {
        for hash in std::iter::once(&source.sha256).chain(source.grid_sha256.iter()) {
            if hash.len() != 64
                || !hash
                    .bytes()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
            {
                return Err("invalid SHA-256 in remembered terrain source".into());
            }
        }
        if source.grid_sha256.is_some() == info.adapter_error.is_some() {
            return Err("remembered terrain must have either a grid digest or a refusal".into());
        }
        if source.source_crs.trim().is_empty() || source.source_crs.chars().any(char::is_control) {
            return Err("invalid remembered terrain source CRS".into());
        }
        if let Some(unit) = &source.raw_unit
            && (unit.trim() != unit || !is_metre_unit(unit))
        {
            return Err("invalid remembered terrain elevation unit".into());
        }
    }
    if info.name.trim().is_empty() || info.name.chars().any(char::is_control) {
        return Err("remembered terrain `name` must be non-empty printable text".into());
    }
    let dem_str = info
        .dem_path
        .to_str()
        .ok_or("remembered terrain `dem_path` must be UTF-8")?;
    if dem_str.trim().is_empty() || dem_str.chars().any(char::is_control) {
        return Err("remembered terrain `dem_path` must be non-empty printable text".into());
    }
    if info.crs.trim().is_empty() || info.crs.chars().any(char::is_control) {
        return Err("remembered terrain `crs` must be non-empty printable text".into());
    }
    if let Some(target) = &info.target_crs
        && (target.trim().is_empty() || target.chars().any(char::is_control))
    {
        return Err("remembered terrain `target_crs` must be non-empty printable text".into());
    }
    if info.dims.0 < 2 || info.dims.1 < 2 {
        return Err(format!(
            "remembered terrain dimensions {}x{} must be at least 2x2",
            info.dims.0, info.dims.1
        ));
    }
    Ok(())
}

/// Returns metadata for the most recently imported real terrain stored in `doc.db`, if any.
pub fn last_imported_terrain(doc: &LiveDocument) -> Result<Option<RememberedGeoTerrain>, String> {
    let Some(record) = doc.db.get_by_uri(LAST_IMPORTED_TERRAIN_URI) else {
        return Ok(None);
    };
    let text = std::str::from_utf8(&record.payload)
        .map_err(|e| format!("stored remembered terrain is not UTF-8: {e}"))?;
    decode_remembered_terrain(text).map(Some)
}

/// Returns the cached validated [`ImportedTerrain`] grid stored in `doc.db`, if present.
pub(crate) fn last_imported_terrain_grid(
    doc: &LiveDocument,
) -> Result<Option<ImportedTerrain>, String> {
    let Some(record) = doc.db.get_by_uri(LAST_IMPORTED_TERRAIN_GRID_URI) else {
        return Ok(None);
    };
    decode_imported_terrain_grid(&record.payload)
        .map(Some)
        .map_err(|e| e.to_string())
}

/// The saved refusal wins over any cache entry. In particular, a supported
/// grid left by a different import with the same filename cannot unlock it.
impl RememberedGeoTerrain {
    pub(crate) fn check_supported(&self) -> Result<(), String> {
        if let Some(err) = &self.adapter_error {
            return Err(format!(
                "imported terrain '{}' ({}, {}) cannot be used by geo_live_terrain: {err}",
                self.name,
                self.crs,
                self.dem_path.display()
            ));
        }
        Ok(())
    }

    fn check_shape(&self, grid: &ImportedTerrain) -> Result<(), String> {
        if grid.crs != self.crs
            || (grid.ncols, grid.nrows) != self.dims
            || grid.asset_name != self.name
        {
            return Err(format!(
                "imported terrain '{}' grid or CRS changed (expected {}x{} {}, found {}x{} {}). Reimport this DEM.",
                self.name, self.dims.0, self.dims.1, self.crs, grid.ncols, grid.nrows, grid.crs
            ));
        }
        Ok(())
    }

    pub(crate) fn check_cached_grid(&self, grid: &ImportedTerrain) -> Result<(), String> {
        self.check_supported()?;
        self.check_shape(grid)?;
        if let Some(source) = &self.source
            && source.grid_sha256.as_ref() != Some(&sha256_hex(&encode_imported_terrain_grid(grid)))
        {
            return Err(format!(
                "cached grid changed for imported terrain '{}'. Reimport this DEM.",
                self.name
            ));
        }
        Ok(())
    }
}

/// Resolve a file on the live worker, either explicitly chosen or from a
/// remembered selection. Cached warps never reach this function.
pub(crate) fn read_live_dem(
    path: &Path,
    remembered: Option<&RememberedGeoTerrain>,
    refresh: Option<&std::sync::OnceLock<TerrainReference>>,
) -> Result<(ImportedTerrain, TerrainReference), String> {
    let saved = remembered.and_then(|info| info.source.as_ref());
    let expected = match refresh {
        Some(accepted) => accepted.get(),
        None => saved,
    };
    let ((mut grid, source_crs, raw_unit), sha256) =
        observe_file(path, expected.map(|s| s.sha256.as_str()), || {
            if let Some(info) = remembered
                && let Some(target) = &info.target_crs
            {
                let mut config = GeoImportConfig::new(path, Vec::new());
                config.name.clone_from(&info.name);
                config.target_crs = Some(target.clone());
                let dataset = import_geo_dataset(&config)?;
                let grid = terrain_from_raster(&dataset.name, &dataset.raster)
                    .map_err(|e| e.to_string())?;
                Ok((grid, dataset.source_crs, dataset.raw_unit))
            } else {
                let (grid, unit) =
                    terrain_from_geotiff_with_unit(path).map_err(|e| e.to_string())?;
                let crs = grid.crs.clone();
                Ok((grid, crs, unit))
            }
        })?;
    if let Some(info) = remembered {
        grid.asset_name.clone_from(&info.name);
        info.check_shape(&grid)?;
    }
    if let Some(saved) = saved
        && (source_crs != saved.source_crs || raw_unit != saved.raw_unit)
    {
        return Err(format!(
            "DEM source CRS or elevation unit changed at {}. Reimport this DEM.",
            path.display()
        ));
    }
    let current = TerrainReference {
        sha256,
        source_crs,
        raw_unit,
        grid_sha256: Some(sha256_hex(&encode_imported_terrain_grid(&grid))),
    };
    let expected = match refresh {
        Some(accepted) => Some(accepted.get_or_init(|| current.clone())),
        None => saved,
    };
    if expected.is_some_and(|expected| expected != &current) {
        return Err(format!(
            "DEM grid changed at {}. Reimport this DEM.",
            path.display()
        ));
    }
    Ok((grid, current))
}
