//! Real GeoTIFF DEM + OSM/GeoJSON/GPKG import, print-ready cartographic SVG+PNG export
//! (`platform/vector2d`), AssetDb publishing, and `game-runtime` terrain heightfield handoff
//! (Roadmap Nodes 3.24 / 4.11, GAP-12).
//!
//! This module is strictly additive alongside the existing synthetic 33x33 `GeoStudioState`
//! pipeline and consumes `gis_core::facade::{GeoRaster, GeoVector, CrsTransform}` backed by
//! real `gdal_native` and `proj_native`.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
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
use text::draw::GlyphCache;
use text::font::{FontFace, OutlineCmd};
use text::layout::{LayoutOptions, StyleSpan, TextLayout, layout_text};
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

    /// Plain-English elevation unit phrase for the printed map data credit line.
    pub fn elevation_unit_credit(&self) -> &'static str {
        if self.raw_unit.is_some() {
            "metres"
        } else {
            "metres (unit not stated in file)"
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

/// Default print resolution in dots per inch (ISO A4 Landscape = 3508 × 2480 px).
pub const DEFAULT_PRINT_MAP_DPI: u32 = 300;
/// Supported print resolution range in dots per inch.
pub const MIN_PRINT_MAP_DPI: u32 = 72;
pub const MAX_PRINT_MAP_DPI: u32 = 600;

/// User-editable print sheet settings stored on `DesktopStudioApp`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeoPrintSettings {
    pub title: Option<String>,
    pub subtitle: Option<String>,
    pub data_credit: Option<String>,
    pub dpi: u32,
}

impl Default for GeoPrintSettings {
    fn default() -> Self {
        Self {
            title: None,
            subtitle: None,
            data_credit: None,
            dpi: DEFAULT_PRINT_MAP_DPI,
        }
    }
}

impl GeoPrintSettings {
    /// Formats the settings for the in-app editable sheet-setup prompt.
    #[must_use]
    pub fn format_prompt_line(&self, fallback_title: &str) -> String {
        let title = self
            .title
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(fallback_title);
        let subtitle = self.subtitle.as_deref().unwrap_or("");
        let credit = self.data_credit.as_deref().unwrap_or("");
        format!(
            "title={title} | subtitle={subtitle} | credit={credit} | dpi={}",
            self.dpi
        )
    }

    /// Parses `title=... | subtitle=... | credit=... | dpi=...` from the in-app sheet prompt.
    /// Fails closed on unknown keys or invalid DPI without mutating `self`.
    pub fn apply_prompt_line(&mut self, line: &str) -> Result<(), String> {
        let mut next = self.clone();
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return Err(
                "Enter title=..., subtitle=..., credit=..., or dpi=300 separated by '|'"
                    .to_string(),
            );
        }
        for part in trimmed.split('|') {
            let entry = part.trim();
            if entry.is_empty() {
                continue;
            }
            let Some((raw_k, raw_v)) = entry.split_once('=') else {
                return Err(format!(
                    "Expected key=value in '{entry}' (keys: title, subtitle, credit, dpi)"
                ));
            };
            let key = raw_k.trim().to_ascii_lowercase();
            let val = raw_v.trim();
            let opt = if val.is_empty() {
                None
            } else {
                Some(val.to_string())
            };
            match key.as_str() {
                "title" => next.title = opt,
                "subtitle" => next.subtitle = opt,
                "credit" | "data_credit" => next.data_credit = opt,
                "dpi" => {
                    let parsed: u32 = val
                        .parse()
                        .map_err(|_| format!("Invalid DPI '{val}' (expected 72..=600)"))?;
                    validate_print_dpi(parsed)?;
                    next.dpi = parsed;
                }
                _ => {
                    return Err(format!(
                        "Unknown map sheet key '{key}' (expected title, subtitle, credit, dpi)"
                    ));
                }
            }
        }
        *self = next;
        Ok(())
    }
}

/// Validates a print resolution in DPI.
pub fn validate_print_dpi(dpi: u32) -> Result<u32, String> {
    if !(MIN_PRINT_MAP_DPI..=MAX_PRINT_MAP_DPI).contains(&dpi) {
        return Err(format!(
            "print DPI {dpi} out of supported range {MIN_PRINT_MAP_DPI}..={MAX_PRINT_MAP_DPI}"
        ));
    }
    Ok(dpi)
}

/// Computes exact pixel dimensions `(width, height)` for physical paper millimetres at `dpi`.
#[must_use]
pub fn paper_mm_to_pixels(paper_width_mm: f64, paper_height_mm: f64, dpi: u32) -> (u32, u32) {
    let w = (paper_width_mm / 25.4 * f64::from(dpi)).round().max(240.0) as u32;
    let h = (paper_height_mm / 25.4 * f64::from(dpi)).round().max(180.0) as u32;
    (w, h)
}

/// Converts a raw file stem or identifier (e.g. `"mt_rainier_patch_utm10n"`) into a clean
/// human-readable map title (`"Mt. Rainier Patch"`).
#[must_use]
pub fn humanize_map_title(raw: &str) -> String {
    let base = Path::new(raw)
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(raw)
        .trim();
    let is_crs_token = |tok: &str| {
        let lower = tok.to_ascii_lowercase();
        lower == "wgs84"
            || lower == "nad83"
            || lower == "dem"
            || lower == "geotiff"
            || lower == "tif"
            || lower == "tiff"
            || (lower.starts_with("epsg")
                && lower.len() > 4
                && lower[4..].chars().all(|c| c.is_ascii_digit()))
            || (lower.starts_with("utm")
                && lower.len() >= 5
                && lower[3..lower.len() - 1].chars().all(|c| c.is_ascii_digit())
                && matches!(lower.as_bytes().last(), Some(b'n' | b's')))
    };
    let mut raw_tokens: Vec<&str> = base
        .split(|c: char| c == '_' || c == '-' || c.is_whitespace())
        .filter(|s| !s.is_empty())
        .collect();
    while raw_tokens.len() > 1 && raw_tokens.last().is_some_and(|t| is_crs_token(t)) {
        raw_tokens.pop();
    }
    if raw_tokens.is_empty() {
        return "Topographic Map".to_string();
    }
    raw_tokens
        .into_iter()
        .map(|tok| {
            let lower = tok.to_ascii_lowercase();
            match lower.as_str() {
                "mt" => "Mt.".to_string(),
                "st" => "St.".to_string(),
                "rd" => "Rd.".to_string(),
                "usgs" | "utm" | "wgs" | "crs" => tok.to_ascii_uppercase(),
                _ => {
                    let mut chars = tok.chars();
                    match chars.next() {
                        Some(first) => {
                            let mut word = first.to_uppercase().to_string();
                            word.push_str(&chars.as_str().to_ascii_lowercase());
                            word
                        }
                        None => String::new(),
                    }
                }
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Options controlling print-ready cartographic SVG + PNG map export.
#[derive(Debug, Clone)]
pub struct PrintMapOptions {
    pub width: u32,
    pub height: u32,
    /// Target print resolution in dots per inch (default: `300` dpi).
    pub dpi: u32,
    /// Stated paper size name printed on the sheet (e.g. `"A4 Landscape"`).
    pub paper_name: String,
    /// Physical sheet width in millimetres (default: 297.0 mm, ISO A4 landscape).
    pub paper_width_mm: f64,
    /// Physical sheet height in millimetres (default: 210.0 mm, ISO A4 landscape).
    pub paper_height_mm: f64,
    pub title: Option<String>,
    /// Optional custom subtitle line; generated from paper, scale, CRS, extent, and elevation if `None`.
    pub subtitle: Option<String>,
    /// Optional custom data credit line; generated from DEM and overlay sources if `None`.
    pub data_credit: Option<String>,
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

impl PrintMapOptions {
    /// Creates A4 Landscape print options sized to an exact DPI (`72..=600`).
    pub fn with_dpi(dpi: u32) -> Result<Self, String> {
        let mut opts = Self::default();
        opts.set_dpi(dpi)?;
        Ok(opts)
    }

    /// Updates `dpi` and recomputes `(width, height)` for the current paper dimensions.
    pub fn set_dpi(&mut self, dpi: u32) -> Result<(), String> {
        validate_print_dpi(dpi)?;
        let (w, h) = paper_mm_to_pixels(self.paper_width_mm, self.paper_height_mm, dpi);
        self.dpi = dpi;
        self.width = w;
        self.height = h;
        Ok(())
    }
}

impl Default for PrintMapOptions {
    fn default() -> Self {
        let paper_width_mm = 297.0;
        let paper_height_mm = 210.0;
        let (width, height) =
            paper_mm_to_pixels(paper_width_mm, paper_height_mm, DEFAULT_PRINT_MAP_DPI);
        Self {
            width,
            height,
            dpi: DEFAULT_PRINT_MAP_DPI,
            paper_name: "A4 Landscape".to_string(),
            paper_width_mm,
            paper_height_mm,
            title: None,
            subtitle: None,
            data_credit: None,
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
    pub dpi: u32,
    pub paper_name: String,
    pub paper_width_mm: f64,
    pub paper_height_mm: f64,
    pub scale_denominator: u64,
    pub scale_bar_mm: f64,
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
    /// East-west (X) span in game-runtime world metres.
    pub world_size: f32,
    /// North-south (Z) span in game-runtime world metres.
    pub world_size_z: f32,
    pub crs: CrsInfo,
    /// Vertical datum offset subtracted from DEM meters (`0.0` = true meters ASL).
    pub datum_offset_m: f64,
}

impl TerrainWorldMapping {
    /// Horizontal world extent `(world_size_x, world_size_z)` in metres.
    #[must_use]
    pub fn world_extent(&self) -> (f32, f32) {
        (self.world_size, self.world_size_z)
    }

    /// Maps a point in the DEM's CRS into game-runtime world `(x, z)`.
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
        let half_x = f64::from(self.world_size) * 0.5;
        let half_z = f64::from(self.world_size_z) * 0.5;
        let wx = (-half_x + u.clamp(0.0, 1.0) * f64::from(self.world_size)) as f32;
        let wz = (-half_z + v.clamp(0.0, 1.0) * f64::from(self.world_size_z)) as f32;
        Some((wx, wz))
    }

    /// Maps game-runtime world `(x, z)` back to `(geo_x, geo_y)` in the DEM's CRS.
    #[must_use]
    pub fn world_to_geo(&self, world_x: f32, world_z: f32) -> (f64, f64) {
        let half_x = f64::from(self.world_size) * 0.5;
        let half_z = f64::from(self.world_size_z) * 0.5;
        let u = ((f64::from(world_x) + half_x) / f64::from(self.world_size)).clamp(0.0, 1.0);
        let v = ((f64::from(world_z) + half_z) / f64::from(self.world_size_z)).clamp(0.0, 1.0);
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

    let (ground_width_m, ground_height_m) = cell_center_ground_extent_m(&raster)?;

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

    let mut overlays = Vec::new();
    let mut reprojected_feature_count = 0usize;

    for vpath in &config.vector_paths {
        let (loaded, reprojected) = load_vector_overlay_file(vpath, raster.crs(), bounds)?;
        extend_overlays_dedup(&mut overlays, loaded, bounds);
        reprojected_feature_count += reprojected;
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

/// Loads an OSM, GeoJSON, or GeoPackage vector overlay file, reprojects it into `dem_crs`,
/// and verifies it contains at least one feature overlapping `dem_bounds`.
pub fn load_vector_overlay_file(
    vpath: &Path,
    dem_crs: &CrsInfo,
    dem_bounds: GeoBounds,
) -> Result<(Vec<VectorOverlayFeature>, usize), String> {
    if !vpath.is_file() {
        return Err(format!(
            "vector overlay file does not exist: {}",
            vpath.display()
        ));
    }
    let vec_ds = GeoVector::open(vpath)
        .map_err(|e| format!("failed to open vector file {}: {e}", vpath.display()))?;
    let dem_crs_def = dem_crs.definition().to_string();
    let mut overlays = Vec::new();
    let mut reprojected_count = 0usize;
    let mut overlapping_count = 0usize;

    for layer in &vec_ds.layers {
        let layer_crs_def = layer
            .crs
            .as_ref()
            .map(|c| c.definition())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("EPSG:4326");
        let needs_transform = !crs_matches(layer.crs.as_ref(), dem_crs, layer_crs_def);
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
                    reprojected_count += 1;
                    transform_geometry(&feat.geometry, xform)?
                }
                None => feat.geometry.clone(),
            };
            if !geometry_overlaps_bounds(&geom, dem_bounds) {
                continue;
            }
            overlapping_count += 1;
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

    if overlapping_count == 0 {
        let total_features: usize = vec_ds.layers.iter().map(|l| l.features.len()).sum();
        if total_features == 0 {
            return Err(format!(
                "vector overlay {} contains no valid features",
                vpath.display()
            ));
        }
        return Err(format!(
            "vector overlay {} does not overlap the open terrain bounds",
            vpath.display()
        ));
    }

    let mut deduped = Vec::with_capacity(overlays.len());
    extend_overlays_dedup(&mut deduped, overlays, dem_bounds);
    Ok((deduped, reprojected_count))
}

/// Returns a copy of `dataset` with an OSM, GeoJSON, or GeoPackage overlay file appended,
/// deduplicating true duplicate features that match existing overlays in class, name, and geometry.
/// Fails closed if the file cannot be read, contains no features, or does not overlap the DEM.
pub fn append_vector_overlay(
    dataset: &GeoRealDataset,
    overlay_path: &Path,
) -> Result<(GeoRealDataset, usize), String> {
    let (loaded, reprojected) =
        load_vector_overlay_file(overlay_path, dataset.raster.crs(), dataset.bounds)?;
    let mut updated = dataset.clone();
    if !updated.vector_paths.iter().any(|p| p == overlay_path) {
        updated.vector_paths.push(overlay_path.to_path_buf());
    }
    let added = extend_overlays_dedup(&mut updated.overlays, loaded, dataset.bounds);
    updated.reprojected_feature_count += reprojected;
    Ok((updated, added))
}

fn extend_overlays_dedup(
    existing: &mut Vec<VectorOverlayFeature>,
    incoming: Vec<VectorOverlayFeature>,
    dem_bounds: GeoBounds,
) -> usize {
    let span = dem_bounds.width().max(dem_bounds.height()).max(1e-6);
    let tol = (span * 2e-4).max(1e-6);
    let mut added = 0usize;
    for feat in incoming {
        if existing
            .iter()
            .any(|prev| features_are_duplicate(prev, &feat, tol))
        {
            continue;
        }
        existing.push(feat);
        added += 1;
    }
    added
}

fn features_are_duplicate(
    a: &VectorOverlayFeature,
    b: &VectorOverlayFeature,
    tol: f64,
) -> bool {
    if a.kind != b.kind {
        return false;
    }
    let norm_label = |l: &Option<String>| {
        l.as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase)
    };
    if norm_label(&a.label) != norm_label(&b.label) {
        return false;
    }
    geometries_match(&a.geometry, &b.geometry, tol)
}

fn points_close(a: (f64, f64), b: (f64, f64), tol: f64) -> bool {
    (a.0 - b.0).abs() <= tol && (a.1 - b.1).abs() <= tol
}

fn lines_match(a: &[(f64, f64)], b: &[(f64, f64)], tol: f64) -> bool {
    if a.len() != b.len() || a.is_empty() {
        return false;
    }
    let fwd = a.iter().zip(b.iter()).all(|(&p, &q)| points_close(p, q, tol));
    if fwd {
        return true;
    }
    a.iter()
        .zip(b.iter().rev())
        .all(|(&p, &q)| points_close(p, q, tol))
}

fn strip_closed_ring(ring: &[(f64, f64)], tol: f64) -> &[(f64, f64)] {
    if ring.len() >= 2 && points_close(ring[0], ring[ring.len() - 1], tol) {
        &ring[..ring.len() - 1]
    } else {
        ring
    }
}

fn rings_match(a: &[(f64, f64)], b: &[(f64, f64)], tol: f64) -> bool {
    let ra = strip_closed_ring(a, tol);
    let rb = strip_closed_ring(b, tol);
    if ra.len() != rb.len() || ra.is_empty() {
        return false;
    }
    ra.iter()
        .all(|&p| rb.iter().any(|&q| points_close(p, q, tol)))
        && rb
            .iter()
            .all(|&q| ra.iter().any(|&p| points_close(p, q, tol)))
}

fn single_point_geom(g: &GeoGeometry) -> Option<(f64, f64)> {
    match g {
        GeoGeometry::Point(p) => Some(*p),
        GeoGeometry::MultiPoint(pts) if pts.len() == 1 => Some(pts[0]),
        _ => None,
    }
}

fn single_line_geom(g: &GeoGeometry) -> Option<&[(f64, f64)]> {
    match g {
        GeoGeometry::LineString(pts) => Some(pts.as_slice()),
        GeoGeometry::MultiLineString(lines) if lines.len() == 1 => Some(lines[0].as_slice()),
        _ => None,
    }
}

fn single_poly_geom(g: &GeoGeometry) -> Option<&[(f64, f64)]> {
    match g {
        GeoGeometry::Polygon { exterior, .. } => Some(exterior.as_slice()),
        GeoGeometry::MultiPolygon(polys) if polys.len() == 1 => Some(polys[0].0.as_slice()),
        _ => None,
    }
}

fn geometries_match(a: &GeoGeometry, b: &GeoGeometry, tol: f64) -> bool {
    if let (Some(pa), Some(pb)) = (single_point_geom(a), single_point_geom(b)) {
        return points_close(pa, pb, tol);
    }
    if let (Some(la), Some(lb)) = (single_line_geom(a), single_line_geom(b)) {
        return lines_match(la, lb, tol);
    }
    if let (Some(pa), Some(pb)) = (single_poly_geom(a), single_poly_geom(b)) {
        return rings_match(pa, pb, tol);
    }
    match (a, b) {
        (GeoGeometry::MultiPoint(pa), GeoGeometry::MultiPoint(pb)) => {
            pa.len() == pb.len()
                && pa.iter().all(|&p| pb.iter().any(|&q| points_close(p, q, tol)))
        }
        (GeoGeometry::MultiLineString(la), GeoGeometry::MultiLineString(lb)) => {
            la.len() == lb.len()
                && la
                    .iter()
                    .all(|sa| lb.iter().any(|sb| lines_match(sa, sb, tol)))
        }
        (GeoGeometry::MultiPolygon(pa), GeoGeometry::MultiPolygon(pb)) => {
            pa.len() == pb.len()
                && pa
                    .iter()
                    .all(|(ea, _)| pb.iter().any(|(eb, _)| rings_match(ea, eb, tol)))
        }
        _ => false,
    }
}

fn cell_center_ground_extent_m(raster: &GeoRaster) -> Result<(f64, f64), String> {
    let (x_left, y_north) = raster.cell_center(0, 0);
    let (x_right, y_south) = raster.cell_center(raster.width() - 1, raster.height() - 1);
    let mid_x = 0.5 * (x_left + x_right);
    let mid_y = 0.5 * (y_north + y_south);
    let to_wgs = if raster.crs().is_geographic && raster.crs().epsg() == Some(4326) {
        None
    } else {
        Some(
            CrsTransform::new(raster.crs().definition(), "EPSG:4326")
                .map_err(|e| format!("failed to create DEM->WGS84 transform: {e}"))?,
        )
    };
    let project = |x: f64, y: f64| -> Result<LonLat, String> {
        let (lon, lat) = match &to_wgs {
            Some(ct) => ct
                .forward(x, y)
                .map_err(|e| format!("PROJ DEM->WGS84 failed for ({x}, {y}): {e}"))?,
            None => (x, y),
        };
        Ok(LonLat::new(lon, lat))
    };
    let w_left = project(x_left, mid_y)?;
    let w_right = project(x_right, mid_y)?;
    let w_south = project(mid_x, y_south)?;
    let w_north = project(mid_x, y_north)?;
    let ground_width_m = CrsTransform::geodesic_wgs84(w_left, w_right)
        .map_err(|e| format!("PROJ geodesic width failed: {e}"))?
        .distance_m;
    let ground_height_m = CrsTransform::geodesic_wgs84(w_south, w_north)
        .map_err(|e| format!("PROJ geodesic height failed: {e}"))?
        .distance_m;
    Ok((ground_width_m, ground_height_m))
}

fn aspect_preserving_world_extent(ground_width_m: f64, ground_height_m: f64) -> (f32, f32) {
    let longest = ground_width_m.max(ground_height_m).max(1e-6);
    if ((ground_width_m - ground_height_m).abs() / longest) <= 1e-3 {
        return (GAME_TERRAIN_WORLD_SIZE, GAME_TERRAIN_WORLD_SIZE);
    }
    let max_world = f64::from(GAME_TERRAIN_WORLD_SIZE);
    let min_world = 2.0_f64;
    if ground_width_m >= ground_height_m {
        let z = (max_world * (ground_height_m / ground_width_m)).clamp(min_world, max_world);
        (GAME_TERRAIN_WORLD_SIZE, z as f32)
    } else {
        let x = (max_world * (ground_width_m / ground_height_m)).clamp(min_world, max_world);
        (x as f32, GAME_TERRAIN_WORLD_SIZE)
    }
}

fn point_in_bounds(x: f64, y: f64, b: GeoBounds) -> bool {
    x >= b.min_x && x <= b.max_x && y >= b.min_y && y <= b.max_y
}

fn segment_intersects_bounds(a: (f64, f64), b_pt: (f64, f64), b: GeoBounds) -> bool {
    let dx = b_pt.0 - a.0;
    let dy = b_pt.1 - a.1;
    let mut t0 = 0.0_f64;
    let mut t1 = 1.0_f64;
    for (p, q) in [
        (-dx, a.0 - b.min_x),
        (dx, b.max_x - a.0),
        (-dy, a.1 - b.min_y),
        (dy, b.max_y - a.1),
    ] {
        if p.abs() < 1e-15 {
            if q < 0.0 {
                return false;
            }
        } else {
            let r = q / p;
            if p < 0.0 {
                if r > t1 {
                    return false;
                }
                if r > t0 {
                    t0 = r;
                }
            } else {
                if r < t0 {
                    return false;
                }
                if r < t1 {
                    t1 = r;
                }
            }
        }
    }
    t0 <= t1
}

fn ring_contains_point(ring: &[(f64, f64)], px: f64, py: f64) -> bool {
    let n = ring.len();
    if n < 3 {
        return false;
    }
    let mut inside = false;
    let mut j = n - 1;
    for i in 0..n {
        let (xi, yi) = ring[i];
        let (xj, yj) = ring[j];
        if ((yi > py) != (yj > py)) && (px < (xj - xi) * (py - yi) / (yj - yi) + xi) {
            inside = !inside;
        }
        j = i;
    }
    inside
}

fn geometry_overlaps_bounds(geom: &GeoGeometry, b: GeoBounds) -> bool {
    let check_line = |pts: &[(f64, f64)]| -> bool {
        pts.iter().any(|&(x, y)| point_in_bounds(x, y, b))
            || pts.windows(2).any(|w| segment_intersects_bounds(w[0], w[1], b))
    };
    let check_poly = |ext: &[(f64, f64)]| -> bool {
        check_line(ext)
            || (ext.len() >= 2 && segment_intersects_bounds(ext[ext.len() - 1], ext[0], b))
            || ring_contains_point(ext, 0.5 * (b.min_x + b.max_x), 0.5 * (b.min_y + b.max_y))
    };
    match geom {
        GeoGeometry::Point((x, y)) => point_in_bounds(*x, *y, b),
        GeoGeometry::MultiPoint(pts) => pts.iter().any(|&(x, y)| point_in_bounds(x, y, b)),
        GeoGeometry::LineString(pts) => check_line(pts),
        GeoGeometry::MultiLineString(lines) => lines.iter().any(|l| check_line(l)),
        GeoGeometry::Polygon { exterior, .. } => check_poly(exterior),
        GeoGeometry::MultiPolygon(polys) => polys.iter().any(|(ext, _)| check_poly(ext)),
    }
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
    page_w_mm: f64,
    page_h_mm: f64,
    border_mm: f64,
    header_y_mm: f64,
    sidebar_x_mm: f64,
    footer_y_mm: f64,
    /// Map neatline origin and exact true-scale size in page millimetres.
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    scale_denom: u64,
    x_left: f64,
    x_right: f64,
    y_north: f64,
    y_south: f64,
}

#[derive(Debug, Clone, Copy)]
struct PageTransform {
    px_per_mm: f64,
    origin_x_px: f64,
    origin_y_px: f64,
}

impl PageTransform {
    fn from_page(width_px: u32, height_px: u32, page_w_mm: f64, page_h_mm: f64) -> Self {
        let px_per_mm = (f64::from(width_px) / page_w_mm).min(f64::from(height_px) / page_h_mm);
        let origin_x_px = 0.5 * (f64::from(width_px) - page_w_mm * px_per_mm);
        let origin_y_px = 0.5 * (f64::from(height_px) - page_h_mm * px_per_mm);
        Self {
            px_per_mm,
            origin_x_px,
            origin_y_px,
        }
    }

    fn pt(self, mx: f64, my: f64) -> (f64, f64) {
        (
            self.origin_x_px + mx * self.px_per_mm,
            self.origin_y_px + my * self.px_per_mm,
        )
    }

    fn len(self, mm: f64) -> f64 {
        mm * self.px_per_mm
    }
}

fn choose_true_scale_denominator(
    ground_width_m: f64,
    ground_height_m: f64,
    avail_w_mm: f64,
    avail_h_mm: f64,
) -> u64 {
    const STANDARD_SCALES: &[u64] = &[
        100, 200, 250, 500, 1_000, 1_250, 2_000, 2_500, 5_000, 7_500, 10_000, 12_500, 15_000,
        20_000, 24_000, 25_000, 30_000, 40_000, 50_000, 75_000, 100_000, 125_000, 150_000,
        200_000, 250_000, 500_000, 1_000_000, 2_000_000, 5_000_000, 10_000_000,
    ];
    let min_x = (ground_width_m * 1000.0) / avail_w_mm.max(10.0);
    let min_y = (ground_height_m * 1000.0) / avail_h_mm.max(10.0);
    let min_scale = min_x.max(min_y).max(1.0);
    for &s in STANDARD_SCALES {
        if (s as f64) + 1e-6 >= min_scale {
            return s;
        }
    }
    let exp = min_scale.log10().floor();
    let pow10 = 10.0_f64.powf(exp);
    for mult in [1.0, 1.25, 2.0, 2.5, 5.0, 10.0] {
        let cand = mult * pow10;
        if cand + 1e-6 >= min_scale {
            return cand.ceil() as u64;
        }
    }
    min_scale.ceil() as u64
}

impl MapFrame {
    fn from_options(options: &PrintMapOptions, dataset: &GeoRealDataset) -> Self {
        let page_w_mm = options.paper_width_mm.max(120.0);
        let page_h_mm = options.paper_height_mm.max(90.0);
        let sx = page_w_mm / 297.0;
        let sy = page_h_mm / 210.0;
        let border_mm = 8.0 * sx.min(sy);
        let header_y_mm = border_mm + 18.5 * sy;
        let sidebar_x_mm = page_w_mm - border_mm - 75.0 * sx;
        let footer_y_mm = page_h_mm - border_mm - 31.0 * sy;
        let left_margin_mm = border_mm + 21.0 * sx;

        let avail_x = left_margin_mm;
        let avail_y = header_y_mm + 3.5 * sy;
        let avail_w = (sidebar_x_mm - 5.0 * sx - avail_x).max(40.0);
        let avail_h = (footer_y_mm - 8.5 * sy - avail_y).max(30.0);

        let scale_denom = choose_true_scale_denominator(
            dataset.ground_width_m,
            dataset.ground_height_m,
            avail_w,
            avail_h,
        );
        let mw = (dataset.ground_width_m * 1000.0) / scale_denom as f64;
        let mh = (dataset.ground_height_m * 1000.0) / scale_denom as f64;
        let mx = avail_x + 0.5 * (avail_w - mw);
        let my = avail_y + 0.5 * (avail_h - mh);
        let (x_left, x_right, y_north, y_south) = dataset.cell_center_extent();

        Self {
            page_w_mm,
            page_h_mm,
            border_mm,
            header_y_mm,
            sidebar_x_mm,
            footer_y_mm,
            x: mx,
            y: my,
            w: mw,
            h: mh,
            scale_denom,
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
            label: format!("{:.3}° {hemi}", lon.abs()),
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
            label: format!("{:.3}° {hemi}", lat.abs()),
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

fn choose_scale_bar_meters(scale_denom: u64, max_bar_mm: f64) -> (f64, f64) {
    const NICE_M: [f64; 22] = [
        1.0, 2.0, 5.0, 10.0, 20.0, 25.0, 50.0, 100.0, 200.0, 250.0, 500.0, 1_000.0, 2_000.0,
        2_500.0, 5_000.0, 10_000.0, 20_000.0, 25_000.0, 50_000.0, 100_000.0, 200_000.0, 500_000.0,
    ];
    let mm_per_m = 1000.0 / (scale_denom.max(1) as f64);
    let max_mm = max_bar_mm.clamp(25.0, 82.0);
    let target_mm = (max_mm * 0.65).clamp(28.0, 56.0);
    let mut best_m = NICE_M[0];
    let mut best_diff = f64::INFINITY;
    for &m in &NICE_M {
        let len_mm = m * mm_per_m;
        if len_mm < 20.0 || len_mm > max_mm {
            continue;
        }
        let diff = (len_mm - target_mm).abs();
        if diff < best_diff {
            best_diff = diff;
            best_m = m;
        }
    }
    if !best_diff.is_finite() {
        best_m = pick_nice_interval(target_mm / mm_per_m, 1, &NICE_M);
    }
    let bar_mm = best_m * mm_per_m;
    (best_m, bar_mm)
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
    xform: PageTransform,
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
    let step_x_m = (dataset.ground_width_m / (cols - 1) as f64).max(1e-3);
    let step_y_m = (dataset.ground_height_m / (rows - 1) as f64).max(1e-3);

    // Precompute cell-center elevation and surface gradients once for fast 300+ dpi sampling.
    let mut grid: Vec<Option<(f64, f64, f64)>> = vec![None; cols * rows];
    for r in 0..rows {
        for c in 0..cols {
            let Some(z) = dataset.raster.value_at(c, r) else {
                continue;
            };
            let zl = c
                .checked_sub(1)
                .and_then(|cl| dataset.raster.value_at(cl, r));
            let zr = (c + 1 < cols)
                .then(|| dataset.raster.value_at(c + 1, r))
                .flatten();
            let zn = r
                .checked_sub(1)
                .and_then(|rn| dataset.raster.value_at(c, rn));
            let zs = (r + 1 < rows)
                .then(|| dataset.raster.value_at(c, r + 1))
                .flatten();
            let dz_dx = match (zl, zr) {
                (Some(l), Some(rv)) => (rv - l) / (2.0 * step_x_m),
                (Some(l), None) => (z - l) / step_x_m,
                (None, Some(rv)) => (rv - z) / step_x_m,
                (None, None) => 0.0,
            };
            let dz_dy = match (zs, zn) {
                (Some(s), Some(n)) => (n - s) / (2.0 * step_y_m),
                (Some(s), None) => (z - s) / step_y_m,
                (None, Some(n)) => (n - z) / step_y_m,
                (None, None) => 0.0,
            };
            grid[r * cols + c] = Some((z, dz_dx, dz_dy));
        }
    }

    let (fx0, fy0) = xform.pt(frame.x, frame.y);
    let (fx1, fy1) = xform.pt(frame.x + frame.w, frame.y + frame.h);
    let fw_px = (fx1 - fx0).max(1.0);
    let fh_px = (fy1 - fy0).max(1.0);

    let x0 = (fx0.floor() as isize).clamp(0, w as isize) as usize;
    let x1 = (fx1.ceil() as isize).clamp(0, w as isize) as usize;
    let y0 = (fy0.floor() as isize).clamp(0, h as isize) as usize;
    let y1 = (fy1.ceil() as isize).clamp(0, h as isize) as usize;

    let max_c = (cols - 1) as f64;
    let max_r = (rows - 1) as f64;

    for py in y0..y1 {
        let v = ((py as f64 + 0.5 - fy0) / fh_px).clamp(0.0, 1.0);
        let rf = v * max_r;
        let r0 = (rf.floor() as usize).min(rows - 1);
        let r1 = (r0 + 1).min(rows - 1);
        let tr = rf - r0 as f64;
        for px in x0..x1 {
            let u = ((px as f64 + 0.5 - fx0) / fw_px).clamp(0.0, 1.0);
            let cf = u * max_c;
            let c0 = (cf.floor() as usize).min(cols - 1);
            let c1 = (c0 + 1).min(cols - 1);
            let tc = cf - c0 as f64;

            let s00 = grid[r0 * cols + c0];
            let s10 = grid[r0 * cols + c1];
            let s01 = grid[r1 * cols + c0];
            let s11 = grid[r1 * cols + c1];
            let (z, dz_dx, dz_dy) = match (s00, s10, s01, s11) {
                (Some(a), Some(b), Some(c), Some(d)) => {
                    let w00 = (1.0 - tc) * (1.0 - tr);
                    let w10 = tc * (1.0 - tr);
                    let w01 = (1.0 - tc) * tr;
                    let w11 = tc * tr;
                    (
                        a.0 * w00 + b.0 * w10 + c.0 * w01 + d.0 * w11,
                        a.1 * w00 + b.1 * w10 + c.1 * w01 + d.1 * w11,
                        a.2 * w00 + b.2 * w10 + c.2 * w01 + d.2 * w11,
                    )
                }
                _ => {
                    let mut sum_w = 0.0_f64;
                    let mut acc = (0.0_f64, 0.0_f64, 0.0_f64);
                    for (sample, wt) in [
                        (s00, (1.0 - tc) * (1.0 - tr)),
                        (s10, tc * (1.0 - tr)),
                        (s01, (1.0 - tc) * tr),
                        (s11, tc * tr),
                    ] {
                        if let Some(v3) = sample {
                            acc.0 += v3.0 * wt;
                            acc.1 += v3.1 * wt;
                            acc.2 += v3.2 * wt;
                            sum_w += wt;
                        }
                    }
                    if sum_w <= 1e-9 {
                        continue;
                    }
                    (acc.0 / sum_w, acc.1 / sum_w, acc.2 / sum_w)
                }
            };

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LegendEntry {
    MajorContour,
    MinorContour,
    PrimaryRoad,
    MinorRoad,
    Waterway,
    Building,
    OpenArea,
    OtherLine,
    Landmark,
    Graticule,
}

impl LegendEntry {
    const fn label(self) -> &'static str {
        match self {
            Self::MajorContour => "Major contour",
            Self::MinorContour => "Minor contour",
            Self::PrimaryRoad => "Primary road",
            Self::MinorRoad => "Minor road / trail",
            Self::Waterway => "Waterway",
            Self::Building => "Building",
            Self::OpenArea => "Meadow / open area",
            Self::OtherLine => "Boundary / path",
            Self::Landmark => "Landmark / POI",
            Self::Graticule => "WGS84 grid",
        }
    }
}

fn is_major_road(feat: &VectorOverlayFeature) -> bool {
    feat.highway.as_deref().is_some_and(|h| {
        matches!(
            h,
            "motorway" | "trunk" | "primary" | "secondary" | "tertiary"
        )
    })
}

fn has_polygon_geometry(geom: &GeoGeometry) -> bool {
    match geom {
        GeoGeometry::Polygon { exterior, .. } => exterior.len() >= 3,
        GeoGeometry::MultiPolygon(polys) => polys.iter().any(|(ext, _)| ext.len() >= 3),
        _ => false,
    }
}

fn has_line_geometry(geom: &GeoGeometry) -> bool {
    match geom {
        GeoGeometry::LineString(pts) => pts.len() >= 2,
        GeoGeometry::MultiLineString(lines) => lines.iter().any(|l| l.len() >= 2),
        _ => false,
    }
}

fn collect_legend_entries(
    dataset: &GeoRealDataset,
    contours: &[ContourLevel],
    graticule: &[GraticuleLine],
) -> Vec<LegendEntry> {
    let mut entries = Vec::new();
    if contours.iter().any(|l| l.major && !l.segments.is_empty()) {
        entries.push(LegendEntry::MajorContour);
    }
    if contours.iter().any(|l| !l.major && !l.segments.is_empty()) {
        entries.push(LegendEntry::MinorContour);
    }
    if dataset
        .overlays
        .iter()
        .any(|f| f.kind == VectorOverlayKind::Road && is_major_road(f))
    {
        entries.push(LegendEntry::PrimaryRoad);
    }
    if dataset
        .overlays
        .iter()
        .any(|f| f.kind == VectorOverlayKind::Road && !is_major_road(f))
    {
        entries.push(LegendEntry::MinorRoad);
    }
    if dataset
        .overlays
        .iter()
        .any(|f| f.kind == VectorOverlayKind::Waterway)
    {
        entries.push(LegendEntry::Waterway);
    }
    if dataset
        .overlays
        .iter()
        .any(|f| f.kind == VectorOverlayKind::Building)
    {
        entries.push(LegendEntry::Building);
    }
    if dataset
        .overlays
        .iter()
        .any(|f| f.kind == VectorOverlayKind::Feature && has_polygon_geometry(&f.geometry))
    {
        entries.push(LegendEntry::OpenArea);
    }
    if dataset
        .overlays
        .iter()
        .any(|f| f.kind == VectorOverlayKind::Feature && has_line_geometry(&f.geometry))
    {
        entries.push(LegendEntry::OtherLine);
    }
    if dataset
        .overlays
        .iter()
        .any(|f| f.kind == VectorOverlayKind::Landmark && !geometry_points(&f.geometry).is_empty())
    {
        entries.push(LegendEntry::Landmark);
    }
    if !graticule.is_empty() {
        entries.push(LegendEntry::Graticule);
    }
    entries
}

#[derive(Debug, Clone, Copy)]
struct SheetChromeGeometry {
    border_x: f64,
    border_y: f64,
    border_w: f64,
    border_h: f64,
    header_rule_y: f64,
    sidebar_x: f64,
    footer_rule_y: f64,
    sb_x: f64,
    sb_y: f64,
    sb_h: f64,
    sb_w: f64,
    legend_x: f64,
    legend_w: f64,
    na_cx: f64,
    na_top: f64,
    na_h: f64,
    na_half_w: f64,
    ramp_y: f64,
    ramp_h: f64,
    sym_y0: f64,
    sym_step: f64,
    sym_w: f64,
    info_rule_y: f64,
    info_y0: f64,
    info_step: f64,
    credit_y: f64,
}

impl SheetChromeGeometry {
    fn from_frame(frame: &MapFrame, scale_bar_mm: f64, legend_entry_count: usize) -> Self {
        let sx = frame.page_w_mm / 297.0;
        let sy = frame.page_h_mm / 210.0;
        let b = frame.border_mm;
        let legend_x = frame.sidebar_x_mm + 4.5 * sx;
        let legend_w = (frame.page_w_mm - b - 4.5 * sx - legend_x).max(30.0);
        let sym_y0 = frame.header_y_mm + 49.5 * sy;
        let sym_step = 5.5 * sy;
        let info_rule_y = sym_y0 + (legend_entry_count.max(1) as f64) * sym_step + 1.8 * sy;
        let info_y0 = info_rule_y + 5.6 * sy;
        Self {
            border_x: b,
            border_y: b,
            border_w: frame.page_w_mm - 2.0 * b,
            border_h: frame.page_h_mm - 2.0 * b,
            header_rule_y: frame.header_y_mm,
            sidebar_x: frame.sidebar_x_mm,
            footer_rule_y: frame.footer_y_mm,
            sb_x: b + 5.0 * sx,
            sb_y: frame.footer_y_mm + 4.2 * sy,
            sb_h: 3.0 * sy,
            sb_w: scale_bar_mm,
            legend_x,
            legend_w,
            na_cx: legend_x + 0.5 * legend_w,
            na_top: frame.header_y_mm + 8.5 * sy,
            na_h: 12.5 * sy,
            na_half_w: 3.8 * sx,
            ramp_y: frame.header_y_mm + 34.5 * sy,
            ramp_h: 4.5 * sy,
            sym_y0,
            sym_step,
            sym_w: 11.5 * sx,
            info_rule_y,
            info_y0,
            info_step: 5.3 * sy,
            credit_y: frame.page_h_mm - b - 3.0 * sy,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn build_vector2d_overlay_scene(
    dataset: &GeoRealDataset,
    frame: &MapFrame,
    chrome: &SheetChromeGeometry,
    xform: PageTransform,
    options: &PrintMapOptions,
    contours: &[ContourLevel],
    graticule: &[GraticuleLine],
    legend_entries: &[LegendEntry],
) -> Scene {
    let mut scene = Scene::new(options.width, options.height, Color::TRANSPARENT);
    let sw = |mm: f64| (xform.len(mm) as f32).max(0.6);

    let (fx0, fy0) = xform.pt(frame.x, frame.y);
    let mut clip_path = VecPath::new();
    push_rect(&mut clip_path, fx0, fy0, xform.len(frame.w), xform.len(frame.h));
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
    let tick_len_mm = 1.8;
    for line in graticule {
        let pts_px: Vec<(f64, f64)> = line.points.iter().map(|&(x, y)| xform.pt(x, y)).collect();
        push_polyline(&mut grat_path, &pts_px, false);
        if let Some((tx, ty)) = line.tick_pos {
            let (p0x, p0y) = xform.pt(tx, ty);
            if line.is_meridian {
                let (p1x, p1y) = xform.pt(tx, ty + tick_len_mm);
                tick_path.move_to(p0x as f32, p0y as f32);
                tick_path.line_to(p1x as f32, p1y as f32);
            } else {
                let (p1x, p1y) = xform.pt(tx - tick_len_mm, ty);
                tick_path.move_to(p1x as f32, p1y as f32);
                tick_path.line_to(p0x as f32, p0y as f32);
            }
        }
    }
    if !grat_path.cmds.is_empty() {
        scene.commands.push(DrawCmd::Stroke {
            id: "graticule-lines".to_string(),
            paint: PaintRef::Solid(Color::from_rgba8(42, 68, 96, 255)),
            style: StrokeStyle {
                width: sw(0.22),
                cap: LineCap::Butt,
                join: LineJoin::Bevel,
                miter_limit: 4.0,
            },
            opacity: 0.44,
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
            let (ax, ay) = xform.pt(a.0, a.1);
            let (bx, by) = xform.pt(b.0, b.1);
            target.move_to(ax as f32, ay as f32);
            target.line_to(bx as f32, by as f32);
        }
    }
    if !minor_contours.cmds.is_empty() {
        scene.commands.push(DrawCmd::Stroke {
            id: "contours-minor".to_string(),
            paint: PaintRef::Solid(Color::from_rgba8(136, 98, 62, 255)),
            style: StrokeStyle {
                width: sw(0.22),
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
                width: sw(0.42),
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
    let mut other_polys = VecPath::new();
    let mut other_lines = VecPath::new();
    let mut landmark_halos = VecPath::new();
    let mut landmark_cores = VecPath::new();

    for feat in &dataset.overlays {
        match feat.kind {
            VectorOverlayKind::Waterway => {
                append_geom_lines(&feat.geometry, frame, xform, &mut water_lines);
                append_geom_polys(&feat.geometry, frame, xform, &mut water_fill);
            }
            VectorOverlayKind::Building => {
                append_geom_lines(&feat.geometry, frame, xform, &mut building_fill);
                append_geom_polys(&feat.geometry, frame, xform, &mut building_fill);
            }
            VectorOverlayKind::Road => {
                let target = if is_major_road(feat) {
                    &mut road_primary
                } else {
                    &mut road_minor
                };
                append_geom_lines(&feat.geometry, frame, xform, target);
                append_geom_polys(&feat.geometry, frame, xform, target);
            }
            VectorOverlayKind::Landmark => {
                for (gx, gy) in geometry_points(&feat.geometry) {
                    let (mx, my) = frame.geo_to_px(gx, gy);
                    let (px, py) = xform.pt(mx, my);
                    push_diamond(&mut landmark_halos, px, py, xform.len(1.85));
                    push_diamond(&mut landmark_cores, px, py, xform.len(1.2));
                }
            }
            VectorOverlayKind::Feature => {
                append_geom_lines(&feat.geometry, frame, xform, &mut other_lines);
                append_geom_polys(&feat.geometry, frame, xform, &mut other_polys);
            }
        }
    }

    if !water_fill.cmds.is_empty() {
        scene.commands.push(DrawCmd::Fill {
            id: "water-fill".to_string(),
            paint: PaintRef::Solid(Color::from_rgba8(118, 178, 224, 255)),
            fill_rule: FillRule::NonZero,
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
                width: sw(0.70),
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
            fill_rule: FillRule::NonZero,
            opacity: 0.88,
            clip: Some("map-clip".to_string()),
            transform: Matrix::IDENTITY,
            path: building_fill.clone(),
        });
        scene.commands.push(DrawCmd::Stroke {
            id: "buildings-outline".to_string(),
            paint: PaintRef::Solid(Color::from_rgba8(36, 30, 26, 255)),
            style: StrokeStyle {
                width: sw(0.28),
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
                width: sw(0.95),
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
                width: sw(0.52),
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
                width: sw(1.25),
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
                width: sw(0.72),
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
    if !other_polys.cmds.is_empty() {
        scene.commands.push(DrawCmd::Fill {
            id: "other-overlays-fill".to_string(),
            paint: PaintRef::Solid(Color::from_rgba8(142, 176, 124, 255)),
            fill_rule: FillRule::NonZero,
            opacity: 0.30,
            clip: Some("map-clip".to_string()),
            transform: Matrix::IDENTITY,
            path: other_polys.clone(),
        });
        scene.commands.push(DrawCmd::Stroke {
            id: "other-overlays-outline".to_string(),
            paint: PaintRef::Solid(Color::from_rgba8(74, 116, 62, 255)),
            style: StrokeStyle {
                width: sw(0.45),
                cap: LineCap::Round,
                join: LineJoin::Round,
                miter_limit: 4.0,
            },
            opacity: 0.85,
            clip: Some("map-clip".to_string()),
            transform: Matrix::IDENTITY,
            path: other_polys,
        });
    }
    if !other_lines.cmds.is_empty() {
        scene.commands.push(DrawCmd::Stroke {
            id: "other-overlays".to_string(),
            paint: PaintRef::Solid(Color::from_rgba8(74, 116, 62, 255)),
            style: StrokeStyle {
                width: sw(0.45),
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

    // 4. Sheet borders, dividers, and map neatline.
    let mut border_path = VecPath::new();
    let (bx, by) = xform.pt(chrome.border_x, chrome.border_y);
    push_rect(
        &mut border_path,
        bx,
        by,
        xform.len(chrome.border_w),
        xform.len(chrome.border_h),
    );
    push_rect(&mut border_path, fx0, fy0, xform.len(frame.w), xform.len(frame.h));
    scene.commands.push(DrawCmd::Stroke {
        id: "map-neatline".to_string(),
        paint: PaintRef::Solid(Color::from_rgba8(32, 40, 52, 255)),
        style: StrokeStyle {
            width: sw(0.45),
            cap: LineCap::Square,
            join: LineJoin::Miter,
            miter_limit: 4.0,
        },
        opacity: 1.0,
        clip: None,
        transform: Matrix::IDENTITY,
        path: border_path,
    });

    let mut rules_path = VecPath::new();
    let (h0x, h0y) = xform.pt(chrome.border_x, chrome.header_rule_y);
    let (h1x, h1y) = xform.pt(chrome.border_x + chrome.border_w, chrome.header_rule_y);
    rules_path.move_to(h0x as f32, h0y as f32);
    rules_path.line_to(h1x as f32, h1y as f32);
    let (s0x, s0y) = xform.pt(chrome.sidebar_x, chrome.header_rule_y);
    let (s1x, s1y) = xform.pt(chrome.sidebar_x, chrome.border_y + chrome.border_h);
    rules_path.move_to(s0x as f32, s0y as f32);
    rules_path.line_to(s1x as f32, s1y as f32);
    let (f0x, f0y) = xform.pt(chrome.border_x, chrome.footer_rule_y);
    let (f1x, f1y) = xform.pt(chrome.sidebar_x, chrome.footer_rule_y);
    rules_path.move_to(f0x as f32, f0y as f32);
    rules_path.line_to(f1x as f32, f1y as f32);
    let (i0x, i0y) = xform.pt(chrome.legend_x, chrome.info_rule_y);
    let (i1x, i1y) = xform.pt(chrome.legend_x + chrome.legend_w, chrome.info_rule_y);
    rules_path.move_to(i0x as f32, i0y as f32);
    rules_path.line_to(i1x as f32, i1y as f32);
    scene.commands.push(DrawCmd::Stroke {
        id: "sheet-dividers".to_string(),
        paint: PaintRef::Solid(Color::from_rgba8(120, 128, 138, 255)),
        style: StrokeStyle {
            width: sw(0.28),
            cap: LineCap::Butt,
            join: LineJoin::Miter,
            miter_limit: 4.0,
        },
        opacity: 0.85,
        clip: None,
        transform: Matrix::IDENTITY,
        path: rules_path,
    });

    if !tick_path.cmds.is_empty() {
        scene.commands.push(DrawCmd::Stroke {
            id: "graticule-ticks".to_string(),
            paint: PaintRef::Solid(Color::from_rgba8(32, 40, 52, 255)),
            style: StrokeStyle {
                width: sw(0.32),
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

    // 5. True-scale metric scale bar (4 alternating segments).
    let seg_w = chrome.sb_w / 4.0;
    let mut sb_dark = VecPath::new();
    let mut sb_light = VecPath::new();
    for i in 0..4 {
        let (sx, sy) = xform.pt(chrome.sb_x + i as f64 * seg_w, chrome.sb_y);
        if i % 2 == 0 {
            push_rect(&mut sb_dark, sx, sy, xform.len(seg_w), xform.len(chrome.sb_h));
        } else {
            push_rect(&mut sb_light, sx, sy, xform.len(seg_w), xform.len(chrome.sb_h));
        }
    }
    let (sbx, sby) = xform.pt(chrome.sb_x, chrome.sb_y);
    let mut sb_frame = VecPath::new();
    push_rect(
        &mut sb_frame,
        sbx,
        sby,
        xform.len(chrome.sb_w),
        xform.len(chrome.sb_h),
    );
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
            width: sw(0.32),
            cap: LineCap::Square,
            join: LineJoin::Miter,
            miter_limit: 4.0,
        },
        opacity: 1.0,
        clip: None,
        transform: Matrix::IDENTITY,
        path: sb_frame,
    });

    // 6. North arrow in right sidebar.
    let na_tip = xform.pt(chrome.na_cx, chrome.na_top);
    let na_left_pt = xform.pt(chrome.na_cx - chrome.na_half_w, chrome.na_top + chrome.na_h);
    let na_right_pt = xform.pt(chrome.na_cx + chrome.na_half_w, chrome.na_top + chrome.na_h);
    let na_notch = xform.pt(chrome.na_cx, chrome.na_top + chrome.na_h * 0.72);
    let mut na_left = VecPath::new();
    push_polyline(&mut na_left, &[na_tip, na_left_pt, na_notch], true);
    let mut na_right = VecPath::new();
    push_polyline(&mut na_right, &[na_tip, na_right_pt, na_notch], true);
    scene.commands.push(DrawCmd::Fill {
        id: "north-arrow-left".to_string(),
        paint: PaintRef::Solid(Color::from_rgba8(28, 36, 48, 255)),
        fill_rule: FillRule::NonZero,
        opacity: 1.0,
        clip: None,
        transform: Matrix::IDENTITY,
        path: na_left,
    });
    scene.commands.push(DrawCmd::Fill {
        id: "north-arrow-right-fill".to_string(),
        paint: PaintRef::Solid(Color::from_rgba8(252, 250, 244, 255)),
        fill_rule: FillRule::NonZero,
        opacity: 1.0,
        clip: None,
        transform: Matrix::IDENTITY,
        path: na_right.clone(),
    });
    scene.commands.push(DrawCmd::Stroke {
        id: "north-arrow-right".to_string(),
        paint: PaintRef::Solid(Color::from_rgba8(28, 36, 48, 255)),
        style: StrokeStyle {
            width: sw(0.36),
            cap: LineCap::Butt,
            join: LineJoin::Miter,
            miter_limit: 4.0,
        },
        opacity: 1.0,
        clip: None,
        transform: Matrix::IDENTITY,
        path: na_right,
    });

    // 7. Legend swatches: elevation ramp + feature symbology.
    let ramp_box_w = chrome.legend_w / 5.0;
    let mut ramp_border = VecPath::new();
    for i in 0..5 {
        let t = i as f64 / 4.0;
        let c = hypsometric_color(t);
        let (rx, ry) = xform.pt(chrome.legend_x + i as f64 * ramp_box_w, chrome.ramp_y);
        let mut sw_path = VecPath::new();
        push_rect(
            &mut sw_path,
            rx,
            ry,
            xform.len(ramp_box_w),
            xform.len(chrome.ramp_h),
        );
        push_rect(
            &mut ramp_border,
            rx,
            ry,
            xform.len(ramp_box_w),
            xform.len(chrome.ramp_h),
        );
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
            path: sw_path,
        });
    }
    scene.commands.push(DrawCmd::Stroke {
        id: "legend-elev-border".to_string(),
        paint: PaintRef::Solid(Color::from_rgba8(64, 72, 84, 255)),
        style: StrokeStyle {
            width: sw(0.22),
            cap: LineCap::Butt,
            join: LineJoin::Miter,
            miter_limit: 4.0,
        },
        opacity: 1.0,
        clip: None,
        transform: Matrix::IDENTITY,
        path: ramp_border,
    });

    let sym_line = |row: usize| {
        let y = chrome.sym_y0 + row as f64 * chrome.sym_step;
        let (p0x, p0y) = xform.pt(chrome.legend_x, y);
        let (p1x, p1y) = xform.pt(chrome.legend_x + chrome.sym_w, y);
        let mut p = VecPath::new();
        p.move_to(p0x as f32, p0y as f32);
        p.line_to(p1x as f32, p1y as f32);
        p
    };
    for (row, &entry) in legend_entries.iter().enumerate() {
        let row_y = chrome.sym_y0 + row as f64 * chrome.sym_step;
        match entry {
            LegendEntry::MajorContour => {
                scene.commands.push(DrawCmd::Stroke {
                    id: "legend-sym-major-contour".to_string(),
                    paint: PaintRef::Solid(Color::from_rgba8(86, 52, 26, 255)),
                    style: StrokeStyle {
                        width: sw(0.48),
                        cap: LineCap::Butt,
                        join: LineJoin::Bevel,
                        miter_limit: 4.0,
                    },
                    opacity: 0.92,
                    clip: None,
                    transform: Matrix::IDENTITY,
                    path: sym_line(row),
                });
            }
            LegendEntry::MinorContour => {
                scene.commands.push(DrawCmd::Stroke {
                    id: "legend-sym-minor-contour".to_string(),
                    paint: PaintRef::Solid(Color::from_rgba8(136, 98, 62, 255)),
                    style: StrokeStyle {
                        width: sw(0.26),
                        cap: LineCap::Butt,
                        join: LineJoin::Bevel,
                        miter_limit: 4.0,
                    },
                    opacity: 0.78,
                    clip: None,
                    transform: Matrix::IDENTITY,
                    path: sym_line(row),
                });
            }
            LegendEntry::PrimaryRoad => {
                scene.commands.push(DrawCmd::Stroke {
                    id: "legend-sym-road-primary-casing".to_string(),
                    paint: PaintRef::Solid(Color::from_rgba8(48, 32, 22, 255)),
                    style: StrokeStyle {
                        width: sw(1.15),
                        cap: LineCap::Round,
                        join: LineJoin::Round,
                        miter_limit: 4.0,
                    },
                    opacity: 0.95,
                    clip: None,
                    transform: Matrix::IDENTITY,
                    path: sym_line(row),
                });
                scene.commands.push(DrawCmd::Stroke {
                    id: "legend-sym-road-primary-fill".to_string(),
                    paint: PaintRef::Solid(Color::from_rgba8(232, 146, 36, 255)),
                    style: StrokeStyle {
                        width: sw(0.65),
                        cap: LineCap::Round,
                        join: LineJoin::Round,
                        miter_limit: 4.0,
                    },
                    opacity: 1.0,
                    clip: None,
                    transform: Matrix::IDENTITY,
                    path: sym_line(row),
                });
            }
            LegendEntry::MinorRoad => {
                scene.commands.push(DrawCmd::Stroke {
                    id: "legend-sym-road-minor-casing".to_string(),
                    paint: PaintRef::Solid(Color::from_rgba8(54, 42, 34, 255)),
                    style: StrokeStyle {
                        width: sw(0.90),
                        cap: LineCap::Round,
                        join: LineJoin::Round,
                        miter_limit: 4.0,
                    },
                    opacity: 0.9,
                    clip: None,
                    transform: Matrix::IDENTITY,
                    path: sym_line(row),
                });
                scene.commands.push(DrawCmd::Stroke {
                    id: "legend-sym-road-minor-fill".to_string(),
                    paint: PaintRef::Solid(Color::from_rgba8(244, 212, 114, 255)),
                    style: StrokeStyle {
                        width: sw(0.48),
                        cap: LineCap::Round,
                        join: LineJoin::Round,
                        miter_limit: 4.0,
                    },
                    opacity: 0.98,
                    clip: None,
                    transform: Matrix::IDENTITY,
                    path: sym_line(row),
                });
            }
            LegendEntry::Waterway => {
                scene.commands.push(DrawCmd::Stroke {
                    id: "legend-sym-waterway".to_string(),
                    paint: PaintRef::Solid(Color::from_rgba8(32, 112, 184, 255)),
                    style: StrokeStyle {
                        width: sw(0.70),
                        cap: LineCap::Round,
                        join: LineJoin::Round,
                        miter_limit: 4.0,
                    },
                    opacity: 0.95,
                    clip: None,
                    transform: Matrix::IDENTITY,
                    path: sym_line(row),
                });
            }
            LegendEntry::Building => {
                let (blx, bly) = xform.pt(chrome.legend_x + chrome.sym_w * 0.25, row_y - 1.4);
                let mut bldg_box = VecPath::new();
                push_rect(
                    &mut bldg_box,
                    blx,
                    bly,
                    xform.len(chrome.sym_w * 0.5),
                    xform.len(2.8),
                );
                scene.commands.push(DrawCmd::Fill {
                    id: "legend-sym-building-fill".to_string(),
                    paint: PaintRef::Solid(Color::from_rgba8(82, 74, 68, 255)),
                    fill_rule: FillRule::NonZero,
                    opacity: 0.9,
                    clip: None,
                    transform: Matrix::IDENTITY,
                    path: bldg_box.clone(),
                });
                scene.commands.push(DrawCmd::Stroke {
                    id: "legend-sym-building-outline".to_string(),
                    paint: PaintRef::Solid(Color::from_rgba8(36, 30, 26, 255)),
                    style: StrokeStyle {
                        width: sw(0.28),
                        cap: LineCap::Butt,
                        join: LineJoin::Miter,
                        miter_limit: 4.0,
                    },
                    opacity: 1.0,
                    clip: None,
                    transform: Matrix::IDENTITY,
                    path: bldg_box,
                });
            }
            LegendEntry::OpenArea => {
                let (arx, ary) = xform.pt(chrome.legend_x + chrome.sym_w * 0.15, row_y - 1.35);
                let mut area_box = VecPath::new();
                push_rect(
                    &mut area_box,
                    arx,
                    ary,
                    xform.len(chrome.sym_w * 0.7),
                    xform.len(2.7),
                );
                scene.commands.push(DrawCmd::Fill {
                    id: "legend-sym-area-fill".to_string(),
                    paint: PaintRef::Solid(Color::from_rgba8(142, 176, 124, 255)),
                    fill_rule: FillRule::NonZero,
                    opacity: 0.42,
                    clip: None,
                    transform: Matrix::IDENTITY,
                    path: area_box.clone(),
                });
                scene.commands.push(DrawCmd::Stroke {
                    id: "legend-sym-area-outline".to_string(),
                    paint: PaintRef::Solid(Color::from_rgba8(74, 116, 62, 255)),
                    style: StrokeStyle {
                        width: sw(0.35),
                        cap: LineCap::Butt,
                        join: LineJoin::Miter,
                        miter_limit: 4.0,
                    },
                    opacity: 0.9,
                    clip: None,
                    transform: Matrix::IDENTITY,
                    path: area_box,
                });
            }
            LegendEntry::OtherLine => {
                scene.commands.push(DrawCmd::Stroke {
                    id: "legend-sym-other-line".to_string(),
                    paint: PaintRef::Solid(Color::from_rgba8(74, 116, 62, 255)),
                    style: StrokeStyle {
                        width: sw(0.45),
                        cap: LineCap::Round,
                        join: LineJoin::Round,
                        miter_limit: 4.0,
                    },
                    opacity: 0.85,
                    clip: None,
                    transform: Matrix::IDENTITY,
                    path: sym_line(row),
                });
            }
            LegendEntry::Landmark => {
                let (poix, poiy) = xform.pt(chrome.legend_x + chrome.sym_w * 0.5, row_y);
                let mut poi_halo = VecPath::new();
                let mut poi_core = VecPath::new();
                push_diamond(&mut poi_halo, poix, poiy, xform.len(1.8));
                push_diamond(&mut poi_core, poix, poiy, xform.len(1.2));
                scene.commands.push(DrawCmd::Fill {
                    id: "legend-sym-poi-halo".to_string(),
                    paint: PaintRef::Solid(Color::from_rgba8(255, 252, 245, 255)),
                    fill_rule: FillRule::NonZero,
                    opacity: 0.96,
                    clip: None,
                    transform: Matrix::IDENTITY,
                    path: poi_halo,
                });
                scene.commands.push(DrawCmd::Fill {
                    id: "legend-sym-poi-core".to_string(),
                    paint: PaintRef::Solid(Color::from_rgba8(198, 42, 42, 255)),
                    fill_rule: FillRule::NonZero,
                    opacity: 1.0,
                    clip: None,
                    transform: Matrix::IDENTITY,
                    path: poi_core,
                });
            }
            LegendEntry::Graticule => {
                scene.commands.push(DrawCmd::Stroke {
                    id: "legend-sym-graticule".to_string(),
                    paint: PaintRef::Solid(Color::from_rgba8(42, 68, 96, 255)),
                    style: StrokeStyle {
                        width: sw(0.28),
                        cap: LineCap::Butt,
                        join: LineJoin::Bevel,
                        miter_limit: 4.0,
                    },
                    opacity: 0.65,
                    clip: None,
                    transform: Matrix::IDENTITY,
                    path: sym_line(row),
                });
            }
        }
    }

    scene
}

fn append_geom_lines(
    geom: &GeoGeometry,
    frame: &MapFrame,
    xform: PageTransform,
    line_target: &mut VecPath,
) {
    match geom {
        GeoGeometry::LineString(pts) => {
            let px: Vec<(f64, f64)> = pts
                .iter()
                .map(|&(x, y)| {
                    let (mx, my) = frame.geo_to_px(x, y);
                    xform.pt(mx, my)
                })
                .collect();
            push_polyline(line_target, &px, false);
        }
        GeoGeometry::MultiLineString(lines) => {
            for line in lines {
                let px: Vec<(f64, f64)> = line
                    .iter()
                    .map(|&(x, y)| {
                        let (mx, my) = frame.geo_to_px(x, y);
                        xform.pt(mx, my)
                    })
                    .collect();
                push_polyline(line_target, &px, false);
            }
        }
        GeoGeometry::Point(_)
        | GeoGeometry::MultiPoint(_)
        | GeoGeometry::Polygon { .. }
        | GeoGeometry::MultiPolygon(_) => {}
    }
}

fn append_geom_polys(
    geom: &GeoGeometry,
    frame: &MapFrame,
    xform: PageTransform,
    poly_target: &mut VecPath,
) {
    match geom {
        GeoGeometry::Polygon {
            exterior,
            interiors,
        } => {
            let ext: Vec<(f64, f64)> = exterior
                .iter()
                .map(|&(x, y)| {
                    let (mx, my) = frame.geo_to_px(x, y);
                    xform.pt(mx, my)
                })
                .collect();
            push_polyline(poly_target, &ext, true);
            for ring in interiors {
                let hole: Vec<(f64, f64)> = ring
                    .iter()
                    .map(|&(x, y)| {
                        let (mx, my) = frame.geo_to_px(x, y);
                        xform.pt(mx, my)
                    })
                    .collect();
                push_polyline(poly_target, &hole, true);
            }
        }
        GeoGeometry::MultiPolygon(polys) => {
            for (ext, ints) in polys {
                let ext_px: Vec<(f64, f64)> = ext
                    .iter()
                    .map(|&(x, y)| {
                        let (mx, my) = frame.geo_to_px(x, y);
                        xform.pt(mx, my)
                    })
                    .collect();
                push_polyline(poly_target, &ext_px, true);
                for ring in ints {
                    let hole: Vec<(f64, f64)> = ring
                        .iter()
                        .map(|&(x, y)| {
                            let (mx, my) = frame.geo_to_px(x, y);
                            xform.pt(mx, my)
                        })
                        .collect();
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextAnchor {
    Start,
    Middle,
    End,
}

const INTER_REGULAR_TTF: &[u8] =
    include_bytes!("../../../platform/text/assets/fonts/Inter-Regular.ttf");
const INTER_SEMIBOLD_TTF: &[u8] =
    include_bytes!("../../../platform/text/assets/fonts/Inter-SemiBold.ttf");

static PRINT_MAP_FONTS: OnceLock<Vec<FontFace>> = OnceLock::new();

fn print_map_fonts() -> &'static [FontFace] {
    PRINT_MAP_FONTS.get_or_init(|| {
        let regular = FontFace::from_bytes(INTER_REGULAR_TTF.to_vec(), 0)
            .expect("embedded Inter-Regular.ttf is valid SFNT");
        let semibold = FontFace::from_bytes(INTER_SEMIBOLD_TTF.to_vec(), 0)
            .expect("embedded Inter-SemiBold.ttf is valid SFNT");
        vec![regular, semibold]
    })
}

/// Print-map typography engine powered by `platform/text` and embedded Inter outline fonts.
/// Shapes text once for exact metrics, extracts vector `<path>` outlines for SVG, and
/// rasterizes anti-aliased coverage bitmaps for PNG.
struct PrintMapTextEngine {
    glyph_cache: GlyphCache,
    layout_cache: HashMap<(String, u32, bool), TextLayout>,
}

impl PrintMapTextEngine {
    fn new() -> Self {
        Self {
            glyph_cache: GlyphCache::new(4096),
            layout_cache: HashMap::with_capacity(256),
        }
    }

    fn layout_px(&mut self, text: &str, font_size_px: f32, bold: bool) -> TextLayout {
        let size_key = (font_size_px * 10.0).round().max(1.0) as u32;
        if let Some(cached) = self.layout_cache.get(&(text.to_owned(), size_key, bold)) {
            return cached.clone();
        }
        if self.layout_cache.len() >= 2048 {
            self.layout_cache.clear();
        }
        let font_id = usize::from(bold);
        let span = StyleSpan {
            byte_start: 0,
            byte_end: text.len(),
            font_id: Some(font_id),
            font_size_px,
            weight: if bold { 600 } else { 400 },
            italic: false,
            color: [255, 255, 255, 255],
        };
        let opts = LayoutOptions {
            max_width: f32::INFINITY,
            default_font_size_px: font_size_px,
            default_color: [255, 255, 255, 255],
            base_level: None,
            features: Vec::new(),
            disable_bidi: false,
            language: String::new(),
        };
        let layout = layout_text(text, &[span], print_map_fonts(), &opts).unwrap_or(TextLayout {
            width: 0.0,
            height: font_size_px,
            lines: Vec::new(),
        });
        self.layout_cache
            .insert((text.to_owned(), size_key, bold), layout.clone());
        layout
    }

    fn measure_width_mm(&mut self, text: &str, font_size_mm: f64, bold: bool) -> f64 {
        if text.is_empty() {
            return 0.0;
        }
        const SHAPE_SCALE: f64 = 100.0;
        let layout = self.layout_px(text, (font_size_mm * SHAPE_SCALE) as f32, bold);
        f64::from(layout.width) / SHAPE_SCALE
    }

    fn measure_width_px(&mut self, text: &str, font_size_px: f32, bold: bool) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        self.layout_px(text, font_size_px, bold).width
    }

    /// Builds an SVG `<path>` `d` attribute containing real Inter vector glyph outlines
    /// positioned at `(origin_x_mm, baseline_y_mm)` in page millimetres.
    fn svg_outline_path_d(
        &mut self,
        text: &str,
        font_size_mm: f64,
        bold: bool,
        origin_x_mm: f64,
        baseline_y_mm: f64,
    ) -> String {
        if text.is_empty() {
            return String::new();
        }
        const SHAPE_SCALE: f64 = 100.0;
        let layout = self.layout_px(text, (font_size_mm * SHAPE_SCALE) as f32, bold);
        let fonts = print_map_fonts();
        let mut d = String::with_capacity(text.len() * 96);
        for line in &layout.lines {
            for run in &line.runs {
                let Some(face) = fonts.get(run.font_id) else {
                    continue;
                };
                let unit_scale = font_size_mm / f64::from(face.units_per_em());
                for glyph in &run.glyphs {
                    let Some(cmds) = face.outline_glyph(glyph.glyph_id) else {
                        continue;
                    };
                    let gx = origin_x_mm + f64::from(glyph.x) / SHAPE_SCALE;
                    let gy = baseline_y_mm + f64::from(glyph.y) / SHAPE_SCALE;
                    for cmd in cmds {
                        match cmd {
                            OutlineCmd::MoveTo(x, y) => {
                                let _ = write!(
                                    d,
                                    "M{:.2} {:.2} ",
                                    gx + f64::from(x) * unit_scale,
                                    gy - f64::from(y) * unit_scale
                                );
                            }
                            OutlineCmd::LineTo(x, y) => {
                                let _ = write!(
                                    d,
                                    "L{:.2} {:.2} ",
                                    gx + f64::from(x) * unit_scale,
                                    gy - f64::from(y) * unit_scale
                                );
                            }
                            OutlineCmd::QuadTo(x1, y1, x, y) => {
                                let _ = write!(
                                    d,
                                    "Q{:.2} {:.2} {:.2} {:.2} ",
                                    gx + f64::from(x1) * unit_scale,
                                    gy - f64::from(y1) * unit_scale,
                                    gx + f64::from(x) * unit_scale,
                                    gy - f64::from(y) * unit_scale
                                );
                            }
                            OutlineCmd::CubicTo(x1, y1, x2, y2, x, y) => {
                                let _ = write!(
                                    d,
                                    "C{:.2} {:.2} {:.2} {:.2} {:.2} {:.2} ",
                                    gx + f64::from(x1) * unit_scale,
                                    gy - f64::from(y1) * unit_scale,
                                    gx + f64::from(x2) * unit_scale,
                                    gy - f64::from(y2) * unit_scale,
                                    gx + f64::from(x) * unit_scale,
                                    gy - f64::from(y) * unit_scale
                                );
                            }
                            OutlineCmd::Close => d.push_str("Z "),
                        }
                    }
                }
            }
        }
        d
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text_baseline_bgra(
        &mut self,
        pixels: &mut [u32],
        fb_w: usize,
        fb_h: usize,
        x: f32,
        baseline_y: f32,
        font_size_px: f32,
        bold: bool,
        text_str: &str,
        rgba: [u8; 4],
        clip: [i32; 4],
    ) {
        if text_str.is_empty() {
            return;
        }
        let mut layout = self.layout_px(text_str, font_size_px, bold);
        let line_base = layout
            .lines
            .first()
            .map_or(font_size_px * 0.80, |l| l.baseline_y);
        for line in &mut layout.lines {
            for run in &mut line.runs {
                run.color = rgba;
            }
        }
        self.glyph_cache.draw_layout_into_bgra_u32(
            &layout,
            print_map_fonts(),
            x,
            baseline_y - line_base,
            pixels,
            fb_w,
            fb_h,
            clip,
        );
    }
}

#[derive(Debug, Clone)]
struct PlacedLabel {
    x_mm: f64,
    y_mm: f64,
    text: String,
    font_size_mm: f64,
    bold: bool,
    anchor: TextAnchor,
    color: [u8; 3],
    halo: bool,
    clipped_to_map: bool,
    bbox_mm: Option<RectMm>,
}

#[derive(Debug, Clone)]
struct ContourLabel {
    level_idx: usize,
    elevation_m: f64,
    cx_mm: f64,
    cy_mm: f64,
    angle_rad: f64,
    gap_half_w_mm: f64,
    gap_half_h_mm: f64,
    font_size_mm: f64,
    text: String,
    color: [u8; 3],
    aabb_mm: RectMm,
}

struct SheetLabels {
    header: Vec<PlacedLabel>,
    graticule: Vec<PlacedLabel>,
    contour_labels: Vec<ContourLabel>,
    landmarks: Vec<PlacedLabel>,
    scale_bar: Vec<PlacedLabel>,
    north_arrow: Vec<PlacedLabel>,
    legend: Vec<PlacedLabel>,
    credit: Vec<PlacedLabel>,
}

impl SheetLabels {
    fn all(&self) -> impl Iterator<Item = &PlacedLabel> {
        self.header
            .iter()
            .chain(&self.graticule)
            .chain(&self.landmarks)
            .chain(&self.scale_bar)
            .chain(&self.north_arrow)
            .chain(&self.legend)
            .chain(&self.credit)
    }
}

type Segment2D = ((f64, f64), (f64, f64));
type RectMm = (f64, f64, f64, f64);

fn boxes_overlap(a: RectMm, b: RectMm) -> bool {
    a.0 < b.2 && b.0 < a.2 && a.1 < b.3 && b.1 < a.3
}

fn inflate_rect(r: RectMm, pad: f64) -> RectMm {
    (r.0 - pad, r.1 - pad, r.2 + pad, r.3 + pad)
}

fn segment_intersects_rect(a: (f64, f64), b: (f64, f64), r: RectMm) -> bool {
    let dx = b.0 - a.0;
    let dy = b.1 - a.1;
    let mut t0 = 0.0_f64;
    let mut t1 = 1.0_f64;
    for (p, q) in [
        (-dx, a.0 - r.0),
        (dx, r.2 - a.0),
        (-dy, a.1 - r.1),
        (dy, r.3 - a.1),
    ] {
        if p.abs() < 1e-12 {
            if q < 0.0 {
                return false;
            }
        } else {
            let s = q / p;
            if p < 0.0 {
                if s > t1 {
                    return false;
                }
                if s > t0 {
                    t0 = s;
                }
            } else {
                if s < t0 {
                    return false;
                }
                if s < t1 {
                    t1 = s;
                }
            }
        }
    }
    t0 <= t1
}

fn rect_fits_inside_polygon(rect: RectMm, ring: &[(f64, f64)], margin: f64) -> bool {
    if ring.len() < 3 {
        return false;
    }
    let r = inflate_rect(rect, margin);
    let cx = 0.5 * (r.0 + r.2);
    let cy = 0.5 * (r.1 + r.3);
    let test_pts = [
        (r.0, r.1),
        (r.2, r.1),
        (r.2, r.3),
        (r.0, r.3),
        (cx, r.1),
        (cx, r.3),
        (r.0, cy),
        (r.2, cy),
        (cx, cy),
    ];
    if !test_pts.iter().all(|&(x, y)| ring_contains_point(ring, x, y)) {
        return false;
    }
    for w in ring.windows(2) {
        if segment_intersects_rect(w[0], w[1], r) {
            return false;
        }
    }
    !segment_intersects_rect(ring[ring.len() - 1], ring[0], r)
}

fn polygon_ring_mm(geom: &GeoGeometry, frame: &MapFrame) -> Option<Vec<(f64, f64)>> {
    let raw = match geom {
        GeoGeometry::Polygon { exterior, .. } => exterior.as_slice(),
        GeoGeometry::MultiPolygon(polys) => polys.first().map(|(ext, _)| ext.as_slice())?,
        _ => return None,
    };
    let pts: Vec<(f64, f64)> = raw.iter().map(|&(gx, gy)| frame.geo_to_px(gx, gy)).collect();
    if pts.len() < 3 { None } else { Some(pts) }
}

fn wrap_area_label_candidates(name: &str) -> Vec<Vec<String>> {
    let words: Vec<&str> = name.split_whitespace().collect();
    if words.is_empty() {
        return Vec::new();
    }
    let mut out = vec![vec![words.join(" ")]];
    if words.len() == 2 {
        out.push(vec![words[0].to_string(), words[1].to_string()]);
    } else if words.len() >= 3 {
        // Balanced 2-line splits.
        for split in 1..words.len() {
            let a = words[..split].join(" ");
            let b = words[split..].join(" ");
            out.push(vec![a, b]);
        }
        // Balanced 3-line split when 3+ words.
        if words.len() == 3 {
            out.push(vec![
                words[0].to_string(),
                words[1].to_string(),
                words[2].to_string(),
            ]);
        } else {
            let s1 = words.len() / 3;
            let s2 = (words.len() * 2) / 3;
            out.push(vec![
                words[..s1].join(" "),
                words[s1..s2].join(" "),
                words[s2..].join(" "),
            ]);
        }
    }
    out
}

fn min_dist_rect_to_segments(r: RectMm, segs: &[Segment2D]) -> f64 {
    let cx = 0.5 * (r.0 + r.2);
    let cy = 0.5 * (r.1 + r.3);
    let mut best = f64::INFINITY;
    for &(a, b) in segs {
        if segment_intersects_rect(a, b, r) {
            return 0.0;
        }
        best = best.min(point_to_segment_dist((cx, cy), a, b));
    }
    best
}

struct ContourLabelCandidate {
    score: f64,
    arc_s: f64,
    cx: f64,
    cy: f64,
    angle_rad: f64,
    aabb: RectMm,
}

fn stitch_contour_polylines(segments: &[Segment2D]) -> Vec<Vec<(f64, f64)>> {
    if segments.is_empty() {
        return Vec::new();
    }
    let key = |p: (f64, f64)| -> (i64, i64) {
        ((p.0 * 1000.0).round() as i64, (p.1 * 1000.0).round() as i64)
    };
    let mut adj: BTreeMap<(i64, i64), Vec<usize>> = BTreeMap::new();
    for (idx, &(a, b)) in segments.iter().enumerate() {
        adj.entry(key(a)).or_default().push(idx);
        adj.entry(key(b)).or_default().push(idx);
    }

    let mut used = vec![false; segments.len()];
    let mut chains = Vec::new();

    let pick_next = |endpoint: (f64, f64),
                     prev_dir: (f64, f64),
                     used: &[bool],
                     adj: &BTreeMap<(i64, i64), Vec<usize>>|
     -> Option<(usize, (f64, f64))> {
        let ep_key = key(endpoint);
        let cands = adj.get(&ep_key)?;
        let mut best: Option<(usize, (f64, f64), f64)> = None;
        for &si in cands {
            if used[si] {
                continue;
            }
            let (a, b) = segments[si];
            let next_pt = if key(a) == ep_key { b } else { a };
            let dx = next_pt.0 - endpoint.0;
            let dy = next_pt.1 - endpoint.1;
            let len = dx.hypot(dy).max(1e-9);
            let dot = (dx * prev_dir.0 + dy * prev_dir.1) / len;
            if best.is_none_or(|(_, _, best_dot)| dot > best_dot) {
                best = Some((si, next_pt, dot));
            }
        }
        best.map(|(si, pt, _)| (si, pt))
    };

    for i in 0..segments.len() {
        if used[i] {
            continue;
        }
        used[i] = true;
        let (a, b) = segments[i];
        let mut chain = VecDeque::from([a, b]);

        loop {
            let back = *chain.back().unwrap();
            let prev = chain[chain.len() - 2];
            let dir_len = (back.0 - prev.0).hypot(back.1 - prev.1).max(1e-9);
            let dir = ((back.0 - prev.0) / dir_len, (back.1 - prev.1) / dir_len);
            let Some((si, next_pt)) = pick_next(back, dir, &used, &adj) else {
                break;
            };
            used[si] = true;
            chain.push_back(next_pt);
            if key(next_pt) == key(*chain.front().unwrap()) {
                break;
            }
        }

        loop {
            let front = *chain.front().unwrap();
            let next = chain[1];
            let dir_len = (front.0 - next.0).hypot(front.1 - next.1).max(1e-9);
            let dir = ((front.0 - next.0) / dir_len, (front.1 - next.1) / dir_len);
            let Some((si, prev_pt)) = pick_next(front, dir, &used, &adj) else {
                break;
            };
            used[si] = true;
            chain.push_front(prev_pt);
            if key(prev_pt) == key(*chain.back().unwrap()) {
                break;
            }
        }

        chains.push(chain.into_iter().collect());
    }

    chains
}

fn polyline_cum_lengths(pts: &[(f64, f64)]) -> Vec<f64> {
    let mut cum = Vec::with_capacity(pts.len());
    cum.push(0.0);
    for w in pts.windows(2) {
        let prev = *cum.last().unwrap();
        cum.push(prev + (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1));
    }
    cum
}

fn sample_polyline_at(pts: &[(f64, f64)], cum: &[f64], s: f64) -> (f64, f64) {
    if pts.is_empty() {
        return (0.0, 0.0);
    }
    if s <= 0.0 || pts.len() == 1 {
        return pts[0];
    }
    let total = *cum.last().unwrap_or(&0.0);
    if s >= total {
        return *pts.last().unwrap();
    }
    let idx = cum.partition_point(|&v| v < s).saturating_sub(1);
    let i1 = (idx + 1).min(pts.len() - 1);
    let seg_len = (cum[i1] - cum[idx]).max(1e-9);
    let t = ((s - cum[idx]) / seg_len).clamp(0.0, 1.0);
    (
        pts[idx].0 + (pts[i1].0 - pts[idx].0) * t,
        pts[idx].1 + (pts[i1].1 - pts[idx].1) * t,
    )
}

fn point_to_segment_dist(p: (f64, f64), a: (f64, f64), b: (f64, f64)) -> f64 {
    let abx = b.0 - a.0;
    let aby = b.1 - a.1;
    let len_sq = abx * abx + aby * aby;
    if len_sq <= 1e-12 {
        return (p.0 - a.0).hypot(p.1 - a.1);
    }
    let t = (((p.0 - a.0) * abx + (p.1 - a.1) * aby) / len_sq).clamp(0.0, 1.0);
    let qx = a.0 + abx * t;
    let qy = a.1 + aby * t;
    (p.0 - qx).hypot(p.1 - qy)
}

fn collect_overlay_segments_mm(dataset: &GeoRealDataset, frame: &MapFrame) -> Vec<Segment2D> {
    let mut segs = Vec::new();
    let push_pts = |pts: &[(f64, f64)], close: bool, out: &mut Vec<Segment2D>| {
        for w in pts.windows(2) {
            out.push((frame.geo_to_px(w[0].0, w[0].1), frame.geo_to_px(w[1].0, w[1].1)));
        }
        if close && pts.len() >= 3 {
            out.push((
                frame.geo_to_px(pts[pts.len() - 1].0, pts[pts.len() - 1].1),
                frame.geo_to_px(pts[0].0, pts[0].1),
            ));
        }
    };
    for feat in &dataset.overlays {
        if !matches!(
            feat.kind,
            VectorOverlayKind::Road | VectorOverlayKind::Waterway | VectorOverlayKind::Building
        ) {
            continue;
        }
        match &feat.geometry {
            GeoGeometry::LineString(pts) => push_pts(pts, false, &mut segs),
            GeoGeometry::MultiLineString(lines) => {
                for l in lines {
                    push_pts(l, false, &mut segs);
                }
            }
            GeoGeometry::Polygon { exterior, .. } => push_pts(exterior, true, &mut segs),
            GeoGeometry::MultiPolygon(polys) => {
                for (ext, _) in polys {
                    push_pts(ext, true, &mut segs);
                }
            }
            GeoGeometry::Point(_) | GeoGeometry::MultiPoint(_) => {}
        }
    }
    segs
}

fn obb_aabb(cx: f64, cy: f64, hw: f64, hh: f64, angle_rad: f64) -> (f64, f64, f64, f64) {
    let ca = angle_rad.cos().abs();
    let sa = angle_rad.sin().abs();
    let rx = hw * ca + hh * sa;
    let ry = hw * sa + hh * ca;
    (cx - rx, cy - ry, cx + rx, cy + ry)
}

#[allow(clippy::too_many_arguments)]
fn place_major_contour_labels(
    contours: &[ContourLevel],
    frame: &MapFrame,
    overlay_segs: &[Segment2D],
    avoid_boxes: &[RectMm],
    marker_boxes: &[RectMm],
    measure_engine: &mut PrintMapTextEngine,
) -> Vec<ContourLabel> {
    let sx = frame.page_w_mm / 297.0;
    let sy = frame.page_h_mm / 210.0;
    let fs = sx.min(sy);
    let cl_font_mm = 2.25 * fs;
    let frame_margin = 2.8 * fs;

    let mut placed: Vec<ContourLabel> = Vec::new();
    let mut placed_aabbs: Vec<RectMm> = Vec::new();

    for (level_idx, level) in contours.iter().enumerate() {
        if !level.major || level.segments.is_empty() {
            continue;
        }
        let text = format!("{:.0} m", level.elevation_m);
        let text_w = measure_engine.measure_width_mm(&text, cl_font_mm, true);
        let gap_half_w = 0.5 * text_w + 1.15 * fs;
        let gap_half_h = 0.5 * cl_font_mm + 0.55 * fs;
        let min_chain_len = (gap_half_w * 2.8).max(15.0 * fs);

        let mut chains = stitch_contour_polylines(&level.segments);
        chains.sort_by(|a, b| {
            let la = *polyline_cum_lengths(a).last().unwrap_or(&0.0);
            let lb = *polyline_cum_lengths(b).last().unwrap_or(&0.0);
            lb.total_cmp(&la)
        });

        for chain in chains {
            let cum = polyline_cum_lengths(&chain);
            let total_len = *cum.last().unwrap_or(&0.0);
            if total_len < min_chain_len {
                continue;
            }
            let target_count = if total_len > 92.0 * fs { 2 } else { 1 };
            let margin_s = (gap_half_w + 2.5 * fs).min(total_len * 0.35);
            let step_s = (2.8 * fs).max(1.5);

            let mut chain_cands: Vec<ContourLabelCandidate> = Vec::new();
            let mut s = margin_s;
            while s <= total_len - margin_s {
                let p_c = sample_polyline_at(&chain, &cum, s);
                let p_back = sample_polyline_at(&chain, &cum, (s - gap_half_w).max(0.0));
                let p_fwd = sample_polyline_at(&chain, &cum, (s + gap_half_w).min(total_len));
                let dx = p_fwd.0 - p_back.0;
                let dy = p_fwd.1 - p_back.1;
                let chord_len = dx.hypot(dy);
                let straightness = chord_len / (2.0 * gap_half_w).max(1e-6);

                if straightness >= 0.88 && chord_len > 1e-4 {
                    let nx = -dy / chord_len;
                    let ny = dx / chord_len;
                    let mut max_dev = 0.0_f64;
                    for (vi, &vlen) in cum.iter().enumerate() {
                        if vlen >= s - gap_half_w && vlen <= s + gap_half_w {
                            let pt = chain[vi];
                            let dev = ((pt.0 - p_back.0) * nx + (pt.1 - p_back.1) * ny).abs();
                            max_dev = max_dev.max(dev);
                        }
                    }

                    if max_dev <= 0.90 * fs {
                        let mut angle_rad = dy.atan2(dx);
                        if angle_rad > std::f64::consts::FRAC_PI_2 {
                            angle_rad -= std::f64::consts::PI;
                        } else if angle_rad < -std::f64::consts::FRAC_PI_2 {
                            angle_rad += std::f64::consts::PI;
                        }
                        let aabb = obb_aabb(p_c.0, p_c.1, gap_half_w, gap_half_h, angle_rad);
                        let inside_frame = aabb.0 >= frame.x + frame_margin
                            && aabb.2 <= frame.x + frame.w - frame_margin
                            && aabb.1 >= frame.y + frame_margin
                            && aabb.3 <= frame.y + frame.h - frame_margin;

                        let pad_box = inflate_rect(aabb, 1.5 * fs);
                        let hits_avoid = avoid_boxes.iter().any(|&b| boxes_overlap(pad_box, b));
                        let hits_marker = marker_boxes.iter().any(|&b| boxes_overlap(pad_box, b));
                        let hits_road_or_water = overlay_segs
                            .iter()
                            .any(|&(a, b)| segment_intersects_rect(a, b, inflate_rect(aabb, 1.2 * fs)));

                        if inside_frame && !hits_avoid && !hits_marker && !hits_road_or_water {
                            let edge_dist = (p_c.0 - frame.x)
                                .min(frame.x + frame.w - p_c.0)
                                .min(p_c.1 - frame.y)
                                .min(frame.y + frame.h - p_c.1);
                            let min_ovl_dist = min_dist_rect_to_segments(aabb, overlay_segs);
                            let ovl_bonus = min_ovl_dist.min(12.0 * fs) * 0.12;
                            let score = straightness * 3.0
                                + angle_rad.cos() * 1.4
                                + edge_dist.min(14.0 * fs) * 0.12
                                + ovl_bonus;
                            chain_cands.push(ContourLabelCandidate {
                                score,
                                arc_s: s,
                                cx: p_c.0,
                                cy: p_c.1,
                                angle_rad,
                                aabb,
                            });
                        }
                    }
                }
                s += step_s;
            }

            chain_cands.sort_by(|a, b| b.score.total_cmp(&a.score));
            let mut chosen_s: Vec<f64> = Vec::new();
            for cand in chain_cands {
                let ContourLabelCandidate {
                    arc_s: s_pos,
                    cx,
                    cy,
                    angle_rad,
                    aabb,
                    ..
                } = cand;
                if chosen_s.len() >= target_count {
                    break;
                }
                if chosen_s
                    .iter()
                    .any(|&prev_s| (s_pos - prev_s).abs() < 46.0 * fs)
                {
                    continue;
                }
                let pad_self = inflate_rect(aabb, 2.6 * fs);
                if placed_aabbs.iter().any(|&b| boxes_overlap(pad_self, b))
                    || placed
                        .iter()
                        .any(|p| (cx - p.cx_mm).hypot(cy - p.cy_mm) < 18.0 * fs)
                {
                    continue;
                }
                chosen_s.push(s_pos);
                placed_aabbs.push(aabb);
                placed.push(ContourLabel {
                    level_idx,
                    elevation_m: level.elevation_m,
                    cx_mm: cx,
                    cy_mm: cy,
                    angle_rad,
                    gap_half_w_mm: gap_half_w,
                    gap_half_h_mm: gap_half_h,
                    font_size_mm: cl_font_mm,
                    text: text.clone(),
                    color: [72, 42, 18],
                    aabb_mm: aabb,
                });
            }
        }
    }

    placed
}

fn clip_segment_outside_obb(
    a: (f64, f64),
    b: (f64, f64),
    label: &ContourLabel,
    out: &mut Vec<Segment2D>,
) {
    let ca = label.angle_rad.cos();
    let sa = label.angle_rad.sin();
    let to_local = |p: (f64, f64)| -> (f64, f64) {
        let dx = p.0 - label.cx_mm;
        let dy = p.1 - label.cy_mm;
        (dx * ca + dy * sa, -dx * sa + dy * ca)
    };
    let (u0, v0) = to_local(a);
    let (u1, v1) = to_local(b);
    let du = u1 - u0;
    let dv = v1 - v0;
    let hw = label.gap_half_w_mm;
    let hh = label.gap_half_h_mm;

    let mut t0 = 0.0_f64;
    let mut t1 = 1.0_f64;
    for (p, q) in [
        (-du, u0 + hw),
        (du, hw - u0),
        (-dv, v0 + hh),
        (dv, hh - v0),
    ] {
        if p.abs() < 1e-12 {
            if q < 0.0 {
                out.push((a, b));
                return;
            }
        } else {
            let r = q / p;
            if p < 0.0 {
                if r > t1 {
                    out.push((a, b));
                    return;
                }
                if r > t0 {
                    t0 = r;
                }
            } else {
                if r < t0 {
                    out.push((a, b));
                    return;
                }
                if r < t1 {
                    t1 = r;
                }
            }
        }
    }

    if t0 > t1 {
        out.push((a, b));
        return;
    }
    let lerp = |t: f64| (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);
    if t0 > 1e-4 {
        out.push((a, lerp(t0)));
    }
    if t1 < 1.0 - 1e-4 {
        out.push((lerp(t1), b));
    }
}

fn mask_contour_segments_for_labels(
    contours: &mut [ContourLevel],
    contour_labels: &[ContourLabel],
) {
    for label in contour_labels {
        let Some(level) = contours.get_mut(label.level_idx) else {
            continue;
        };
        let mut next = Vec::with_capacity(level.segments.len() + 4);
        for &(a, b) in &level.segments {
            clip_segment_outside_obb(a, b, label, &mut next);
        }
        level.segments = next;
    }
}

fn geometry_polygon_centroid(geom: &GeoGeometry) -> Option<(f64, f64)> {
    let ring = match geom {
        GeoGeometry::Polygon { exterior, .. } => exterior.as_slice(),
        GeoGeometry::MultiPolygon(polys) => polys.first().map(|(ext, _)| ext.as_slice())?,
        _ => return None,
    };
    let pts = if ring.len() >= 2 && ring.first() == ring.last() {
        &ring[..ring.len() - 1]
    } else {
        ring
    };
    if pts.is_empty() {
        return None;
    }
    let (sx, sy) = pts.iter().fold((0.0, 0.0), |(ax, ay), &(x, y)| (ax + x, ay + y));
    Some((sx / pts.len() as f64, sy / pts.len() as f64))
}

fn fit_text_to_width_mm(
    engine: &mut PrintMapTextEngine,
    text: &str,
    font_size_mm: f64,
    bold: bool,
    max_w_mm: f64,
) -> String {
    if engine.measure_width_mm(text, font_size_mm, bold) <= max_w_mm {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut lo = 0usize;
    let mut hi = chars.len();
    while lo < hi {
        let mid = lo.midpoint(hi + 1);
        let mut cand: String = chars[..mid].iter().collect();
        cand.push_str("...");
        if engine.measure_width_mm(&cand, font_size_mm, bold) <= max_w_mm {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let mut out: String = chars[..lo].iter().collect();
    out.push_str("...");
    out
}

fn wrap_credit_lines_to_width_mm(
    engine: &mut PrintMapTextEngine,
    raw_lines: &[String],
    font_size_mm: f64,
    max_w_mm: f64,
) -> Vec<String> {
    const MAX_CREDIT_LINES: usize = 3;
    let mut out: Vec<String> = Vec::new();
    for raw in raw_lines {
        if out.len() >= MAX_CREDIT_LINES {
            break;
        }
        if engine.measure_width_mm(raw, font_size_mm, false) <= max_w_mm {
            out.push(raw.clone());
            continue;
        }
        let mut current = String::new();
        for token in raw.split(' ') {
            if token.is_empty() {
                continue;
            }
            let candidate = if current.is_empty() {
                token.to_string()
            } else {
                format!("{current} {token}")
            };
            if engine.measure_width_mm(&candidate, font_size_mm, false) <= max_w_mm {
                current = candidate;
            } else if current.is_empty() {
                out.push(fit_text_to_width_mm(
                    engine,
                    token,
                    font_size_mm,
                    false,
                    max_w_mm,
                ));
                if out.len() >= MAX_CREDIT_LINES {
                    break;
                }
            } else {
                out.push(current);
                if out.len() >= MAX_CREDIT_LINES {
                    current = String::new();
                    break;
                }
                if engine.measure_width_mm(token, font_size_mm, false) <= max_w_mm {
                    current = token.to_string();
                } else {
                    current = fit_text_to_width_mm(engine, token, font_size_mm, false, max_w_mm);
                }
            }
        }
        if !current.is_empty() && out.len() < MAX_CREDIT_LINES {
            out.push(fit_text_to_width_mm(
                engine,
                &current,
                font_size_mm,
                false,
                max_w_mm,
            ));
        }
    }
    out
}

fn shorten_filename_for_credit(name: &str, max_chars: usize) -> String {
    let count = name.chars().count();
    if count <= max_chars || max_chars < 12 {
        return name.to_string();
    }
    let head = (max_chars - 3) * 2 / 3;
    let tail = (max_chars - 3) - head;
    let start: String = name.chars().take(head).collect();
    let end: String = name.chars().skip(count - tail).collect();
    format!("{start}...{end}")
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars || max_chars < 4 {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars - 3).collect();
    out.push_str("...");
    out
}

fn format_data_credit_lines(dataset: &GeoRealDataset, options: &PrintMapOptions) -> Vec<String> {
    if let Some(custom) = options.data_credit.as_deref()
        && !custom.trim().is_empty()
    {
        return vec![custom.trim().to_string()];
    }
    let dem_raw = dataset
        .dem_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(&dataset.name);
    let dem_name = shorten_filename_for_credit(dem_raw, 48);
    let crs_label = dataset.raster.crs().code.as_deref().unwrap_or("CUSTOM CRS");
    let elev_credit = dataset.elevation_unit_credit();
    let line1 = format!("DATA CREDIT: DEM {dem_name} ({crs_label}, {elev_credit})");
    if dataset.vector_paths.is_empty() {
        vec![format!("{line1} | Broadsword Forge (GDAL/PROJ)")]
    } else {
        let overlay_summary = dataset
            .vector_paths
            .iter()
            .map(|p| {
                let raw = p
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("overlay");
                shorten_filename_for_credit(raw, 42)
            })
            .collect::<Vec<_>>()
            .join(", ");
        vec![
            line1,
            format!("OVERLAYS: {overlay_summary} | Broadsword Forge (GDAL/PROJ)"),
        ]
    }
}

#[allow(clippy::too_many_arguments)]
fn build_sheet_labels(
    dataset: &GeoRealDataset,
    frame: &MapFrame,
    chrome: &SheetChromeGeometry,
    options: &PrintMapOptions,
    contour_interval_m: f64,
    contours: &[ContourLevel],
    graticule: &[GraticuleLine],
    legend_entries: &[LegendEntry],
    scale_bar_meters: f64,
    measure_engine: &mut PrintMapTextEngine,
) -> SheetLabels {
    let sx = frame.page_w_mm / 297.0;
    let sy = frame.page_h_mm / 210.0;
    let fs = sx.min(sy);
    let title = options
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| humanize_map_title(&dataset.name));
    let crs_label = dataset.raster.crs().code.as_deref().unwrap_or("CUSTOM CRS");
    let ink = [28, 34, 42];
    let muted = [66, 82, 100];
    let header_max_w = (chrome.border_x + chrome.border_w - 5.0 * sx - chrome.sb_x).max(80.0);

    let mut header = Vec::new();
    let title_str = fit_text_to_width_mm(measure_engine, &title, 4.9 * fs, true, header_max_w);
    header.push(PlacedLabel {
        x_mm: chrome.sb_x,
        y_mm: chrome.border_y + 7.8 * sy,
        text: title_str,
        font_size_mm: 4.9 * fs,
        bold: true,
        anchor: TextAnchor::Start,
        color: ink,
        halo: false,
        clipped_to_map: false,
        bbox_mm: None,
    });
    let subtitle = options
        .subtitle
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            format!(
                "{} ({:.0} × {:.0} mm)  ·  SCALE 1:{}  ·  {}  ·  Extent {:.0} × {:.0} m  ·  Elevation {:.0}–{:.0} m",
                options.paper_name,
                frame.page_w_mm,
                frame.page_h_mm,
                frame.scale_denom,
                crs_label,
                dataset.ground_width_m,
                dataset.ground_height_m,
                dataset.min_elevation_m,
                dataset.max_elevation_m,
            )
        });
    header.push(PlacedLabel {
        x_mm: chrome.sb_x,
        y_mm: chrome.border_y + 13.8 * sy,
        text: fit_text_to_width_mm(measure_engine, &subtitle, 2.55 * fs, false, header_max_w),
        font_size_mm: 2.55 * fs,
        bold: false,
        anchor: TextAnchor::Start,
        color: muted,
        halo: false,
        clipped_to_map: false,
        bbox_mm: None,
    });

    // Graticule labels with spacing guard against overlaps.
    let mut graticule_labels = Vec::new();
    let mut last_meridian_x: Option<f64> = None;
    let mut last_parallel_y: Option<f64> = None;
    for line in graticule {
        let Some((tx, ty)) = line.tick_pos else {
            continue;
        };
        if line.is_meridian {
            let min_gap = 18.0 * sx;
            if last_meridian_x.is_none_or(|prev| (tx - prev).abs() >= min_gap)
                && tx >= frame.x + 4.0 * sx
                && tx <= frame.x + frame.w - 4.0 * sx
            {
                last_meridian_x = Some(tx);
                graticule_labels.push(PlacedLabel {
                    x_mm: tx,
                    y_mm: ty + 5.2 * sy,
                    text: line.label.clone(),
                    font_size_mm: 2.35 * fs,
                    bold: false,
                    anchor: TextAnchor::Middle,
                    color: ink,
                    halo: false,
                    clipped_to_map: false,
                    bbox_mm: None,
                });
            }
        } else {
            let min_gap = 7.0 * sy;
            if last_parallel_y.is_none_or(|prev| (ty - prev).abs() >= min_gap)
                && ty >= frame.y + 2.5 * sy
                && ty <= frame.y + frame.h - 2.5 * sy
            {
                last_parallel_y = Some(ty);
                graticule_labels.push(PlacedLabel {
                    x_mm: tx - 2.5 * sx,
                    y_mm: ty + 0.85 * sy,
                    text: line.label.clone(),
                    font_size_mm: 2.35 * fs,
                    bold: false,
                    anchor: TextAnchor::End,
                    color: ink,
                    halo: false,
                    clipped_to_map: false,
                    bbox_mm: None,
                });
            }
        }
    }

    // Collect obstacles before placing any map-interior labels so landmarks, area labels,
    // and contour labels stay off markers, roads, waterways, buildings, and each other.
    let overlay_segs = collect_overlay_segments_mm(dataset, frame);
    let mut marker_boxes: Vec<RectMm> = Vec::new();
    for feat in &dataset.overlays {
        if feat.kind == VectorOverlayKind::Landmark {
            for (gx, gy) in geometry_points(&feat.geometry) {
                let (mx, my) = frame.geo_to_px(gx, gy);
                marker_boxes.push((mx - 2.1 * fs, my - 2.1 * fs, mx + 2.1 * fs, my + 2.1 * fs));
            }
        }
    }

    let mut landmarks: Vec<PlacedLabel> = Vec::new();
    let mut placed_boxes: Vec<RectMm> = Vec::new();
    let mut placed_anchor_pts: Vec<(String, f64, f64)> = Vec::new();
    let lm_font_mm = 2.65 * fs;
    let pad_x = 1.8 * sx;
    let pad_y = 1.8 * sy;

    // 1. Place point landmarks using 8 compass positions, keeping off markers, roads/waterways,
    //    other labels, and the map frame neatline.
    for feat in &dataset.overlays {
        if feat.kind != VectorOverlayKind::Landmark {
            continue;
        }
        let Some(name) = feat.label.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let label_text = truncate_chars(name, 28);
        for (gx, gy) in geometry_points(&feat.geometry) {
            let (mx, my) = frame.geo_to_px(gx, gy);
            if mx < frame.x || mx > frame.x + frame.w || my < frame.y || my > frame.y + frame.h {
                continue;
            }
            if placed_anchor_pts.iter().any(|(prev_name, px, py)| {
                prev_name == &label_text && (mx - px).hypot(my - py) < 12.0 * fs
            }) {
                continue;
            }
            let text_w = measure_engine.measure_width_mm(&label_text, lm_font_mm, true);
            let asc = lm_font_mm * 0.82;
            let desc = lm_font_mm * 0.24;
            let off_x = 2.6 * sx;
            let off_y = 2.6 * sy;
            let candidates: [(f64, f64, TextAnchor, f64); 8] = [
                (mx + off_x, my + 0.34 * lm_font_mm, TextAnchor::Start, 1.0),
                (mx - off_x, my + 0.34 * lm_font_mm, TextAnchor::End, 0.95),
                (mx, my - off_y - desc, TextAnchor::Middle, 0.90),
                (mx, my + off_y + asc, TextAnchor::Middle, 0.85),
                (mx + off_x * 0.85, my - off_y * 0.75, TextAnchor::Start, 0.75),
                (mx - off_x * 0.85, my - off_y * 0.75, TextAnchor::End, 0.72),
                (mx + off_x * 0.85, my + off_y * 0.75 + asc, TextAnchor::Start, 0.70),
                (mx - off_x * 0.85, my + off_y * 0.75 + asc, TextAnchor::End, 0.68),
            ];
            let mut best: Option<(bool, f64, f64, f64, TextAnchor, RectMm)> = None;
            for (cx, cy, anchor, pref) in candidates {
                let (x0, x1) = match anchor {
                    TextAnchor::Start => (cx, cx + text_w),
                    TextAnchor::End => (cx - text_w, cx),
                    TextAnchor::Middle => (cx - 0.5 * text_w, cx + 0.5 * text_w),
                };
                let raw_box: RectMm = (x0, cy - asc, x1, cy + desc);
                let halo_box = inflate_rect(raw_box, 0.45 * fs);
                let inside = halo_box.0 >= frame.x + pad_x
                    && halo_box.2 <= frame.x + frame.w - pad_x
                    && halo_box.1 >= frame.y + pad_y
                    && halo_box.3 <= frame.y + frame.h - pad_y;
                if !inside {
                    continue;
                }
                let guard_box = inflate_rect(halo_box, 0.6 * fs);
                if placed_boxes.iter().any(|&b| boxes_overlap(guard_box, b)) {
                    continue;
                }
                if marker_boxes.iter().any(|&m| boxes_overlap(halo_box, m)) {
                    continue;
                }
                let hits_seg = overlay_segs
                    .iter()
                    .any(|&(a, b)| segment_intersects_rect(a, b, inflate_rect(halo_box, 0.45 * fs)));
                let seg_dist = min_dist_rect_to_segments(halo_box, &overlay_segs).min(12.0);
                let score = pref * 2.0 + seg_dist * 0.25;
                let better = match best {
                    None => true,
                    Some((best_clear, best_score, ..)) => {
                        let clear = !hits_seg;
                        (clear && !best_clear) || (clear == best_clear && score > best_score)
                    }
                };
                if better {
                    best = Some((!hits_seg, score, cx, cy, anchor, halo_box));
                }
            }
            if let Some((_, _, cx, cy, anchor, bbox)) = best {
                placed_boxes.push(bbox);
                placed_anchor_pts.push((label_text.clone(), mx, my));
                landmarks.push(PlacedLabel {
                    x_mm: cx,
                    y_mm: cy,
                    text: label_text.clone(),
                    font_size_mm: lm_font_mm,
                    bold: true,
                    anchor,
                    color: [24, 20, 18],
                    halo: true,
                    clipped_to_map: true,
                    bbox_mm: Some(bbox),
                });
            }
        }
    }

    // 2. Place named polygon area labels (e.g. "Paradise Alpine Meadow"):
    //    wrap or shrink to fit strictly inside the polygon outline first; if too small,
    //    place beside the polygon, keeping off roads, markers, other labels, and frame edges.
    for feat in &dataset.overlays {
        if feat.kind != VectorOverlayKind::Feature {
            continue;
        }
        let Some(name) = feat.label.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(ring_mm) = polygon_ring_mm(&feat.geometry, frame) else {
            continue;
        };
        let Some((gx, gy)) = geometry_polygon_centroid(&feat.geometry) else {
            continue;
        };
        let (cent_x, cent_y) = frame.geo_to_px(gx, gy);
        let label_name = truncate_chars(name, 34);
        if placed_anchor_pts.iter().any(|(prev_name, px, py)| {
            prev_name == &label_name && (cent_x - px).hypot(cent_y - py) < 12.0 * fs
        }) {
            continue;
        }
        let wrap_opts = wrap_area_label_candidates(&label_name);
        struct AreaLabelPlacement {
            lines: Vec<String>,
            font_mm: f64,
            anchor_x: f64,
            first_base: f64,
            anchor: TextAnchor,
            group_box: RectMm,
        }
        struct BesideAreaCandidate {
            clear: bool,
            dist: f64,
            placement: AreaLabelPlacement,
        }
        let mut chosen_lines: Option<AreaLabelPlacement> = None;

        // Pass A: fit inside the polygon (prefer larger font, fewer lines, centered).
        'interior: for &font_mm in &[2.15 * fs, 1.95 * fs, 1.75 * fs, 1.55 * fs] {
            let line_step = font_mm * 1.32;
            for lines in &wrap_opts {
                let max_w = lines
                    .iter()
                    .map(|l| measure_engine.measure_width_mm(l, font_mm, false))
                    .fold(0.0_f64, f64::max);
                let total_h = (lines.len().saturating_sub(1) as f64) * line_step + font_mm * 1.05;
                for &(ox, oy) in &[(0.0, 0.0), (0.0, -sy), (0.0, sy)] {
                    let cx = cent_x + ox;
                    let cy_mid = cent_y + oy;
                    let group_box: RectMm = (
                        cx - 0.5 * max_w - 0.4 * fs,
                        cy_mid - 0.5 * total_h - 0.35 * fs,
                        cx + 0.5 * max_w + 0.4 * fs,
                        cy_mid + 0.5 * total_h + 0.35 * fs,
                    );
                    let in_frame = group_box.0 >= frame.x + pad_x
                        && group_box.2 <= frame.x + frame.w - pad_x
                        && group_box.1 >= frame.y + pad_y
                        && group_box.3 <= frame.y + frame.h - pad_y;
                    if !in_frame {
                        continue;
                    }
                    if !rect_fits_inside_polygon(group_box, &ring_mm, 0.75 * fs) {
                        continue;
                    }
                    let guard = inflate_rect(group_box, 0.6 * fs);
                    if placed_boxes.iter().any(|&b| boxes_overlap(guard, b))
                        || marker_boxes.iter().any(|&m| boxes_overlap(group_box, m))
                    {
                        continue;
                    }
                    if overlay_segs
                        .iter()
                        .any(|&(a, b)| segment_intersects_rect(a, b, inflate_rect(group_box, 0.4 * fs)))
                    {
                        continue;
                    }
                    let first_baseline = cy_mid - 0.5 * total_h + font_mm * 0.82;
                    chosen_lines = Some(AreaLabelPlacement {
                        lines: lines.clone(),
                        font_mm,
                        anchor_x: cx,
                        first_base: first_baseline,
                        anchor: TextAnchor::Middle,
                        group_box,
                    });
                    break 'interior;
                }
            }
        }

        // Pass B: fallback beside the polygon if too small to hold wrapped text inside.
        if chosen_lines.is_none() {
            let mut min_x = f64::INFINITY;
            let mut max_x = f64::NEG_INFINITY;
            let mut min_y = f64::INFINITY;
            let mut max_y = f64::NEG_INFINITY;
            for &(px, py) in &ring_mm {
                min_x = min_x.min(px);
                max_x = max_x.max(px);
                min_y = min_y.min(py);
                max_y = max_y.max(py);
            }
            let font_mm = 2.0 * fs;
            let line_step = font_mm * 1.32;
            let gap = 1.6 * fs;
            let mut best_beside: Option<BesideAreaCandidate> = None;
            for lines in wrap_opts.iter().take(2) {
                let max_w = lines
                    .iter()
                    .map(|l| measure_engine.measure_width_mm(l, font_mm, false))
                    .fold(0.0_f64, f64::max);
                let total_h = (lines.len().saturating_sub(1) as f64) * line_step + font_mm * 1.05;
                let beside_spots: [(f64, f64, TextAnchor); 4] = [
                    (0.5 * (min_x + max_x), min_y - gap - 0.5 * total_h, TextAnchor::Middle),
                    (0.5 * (min_x + max_x), max_y + gap + 0.5 * total_h, TextAnchor::Middle),
                    (max_x + gap, 0.5 * (min_y + max_y), TextAnchor::Start),
                    (min_x - gap, 0.5 * (min_y + max_y), TextAnchor::End),
                ];
                for (anchor_x, cy_mid, anchor) in beside_spots {
                    let (x0, x1) = match anchor {
                        TextAnchor::Start => (anchor_x, anchor_x + max_w),
                        TextAnchor::End => (anchor_x - max_w, anchor_x),
                        TextAnchor::Middle => (anchor_x - 0.5 * max_w, anchor_x + 0.5 * max_w),
                    };
                    let group_box: RectMm = (
                        x0 - 0.4 * fs,
                        cy_mid - 0.5 * total_h - 0.35 * fs,
                        x1 + 0.4 * fs,
                        cy_mid + 0.5 * total_h + 0.35 * fs,
                    );
                    let in_frame = group_box.0 >= frame.x + pad_x
                        && group_box.2 <= frame.x + frame.w - pad_x
                        && group_box.1 >= frame.y + pad_y
                        && group_box.3 <= frame.y + frame.h - pad_y;
                    if !in_frame {
                        continue;
                    }
                    let guard = inflate_rect(group_box, 0.6 * fs);
                    if placed_boxes.iter().any(|&b| boxes_overlap(guard, b))
                        || marker_boxes.iter().any(|&m| boxes_overlap(group_box, m))
                    {
                        continue;
                    }
                    let hits_seg = overlay_segs
                        .iter()
                        .any(|&(a, b)| segment_intersects_rect(a, b, inflate_rect(group_box, 0.4 * fs)));
                    let dist = min_dist_rect_to_segments(group_box, &overlay_segs).min(12.0);
                    let clear = !hits_seg;
                    let better = match &best_beside {
                        None => true,
                        Some(prev) => {
                            (clear && !prev.clear) || (clear == prev.clear && dist > prev.dist)
                        }
                    };
                    if better {
                        let first_baseline = cy_mid - 0.5 * total_h + font_mm * 0.82;
                        best_beside = Some(BesideAreaCandidate {
                            clear,
                            dist,
                            placement: AreaLabelPlacement {
                                lines: lines.clone(),
                                font_mm,
                                anchor_x,
                                first_base: first_baseline,
                                anchor,
                                group_box,
                            },
                        });
                    }
                }
            }
            if let Some(best) = best_beside {
                chosen_lines = Some(best.placement);
            }
        }

        if let Some(AreaLabelPlacement {
            lines,
            font_mm,
            anchor_x: ax,
            first_base,
            anchor,
            group_box,
        }) = chosen_lines
        {
            let line_step = font_mm * 1.32;
            placed_boxes.push(group_box);
            placed_anchor_pts.push((label_name, cent_x, cent_y));
            for (li, line_text) in lines.into_iter().enumerate() {
                let lw = measure_engine.measure_width_mm(&line_text, font_mm, false);
                let y_mm = first_base + li as f64 * line_step;
                let (x0, x1) = match anchor {
                    TextAnchor::Start => (ax, ax + lw),
                    TextAnchor::End => (ax - lw, ax),
                    TextAnchor::Middle => (ax - 0.5 * lw, ax + 0.5 * lw),
                };
                let line_box: RectMm = (
                    x0 - 0.35 * fs,
                    y_mm - font_mm * 0.82 - 0.2 * fs,
                    x1 + 0.35 * fs,
                    y_mm + font_mm * 0.24 + 0.2 * fs,
                );
                landmarks.push(PlacedLabel {
                    x_mm: ax,
                    y_mm,
                    text: line_text,
                    font_size_mm: font_mm,
                    bold: false,
                    anchor,
                    color: [42, 74, 34],
                    halo: true,
                    clipped_to_map: true,
                    bbox_mm: Some(line_box),
                });
            }
        }
    }

    // 3. Major contour elevation labels placed along smooth sections, upright, strictly clear
    //    of place names, area labels, markers, roads, waterways, and frame edges.
    let contour_labels = place_major_contour_labels(
        contours,
        frame,
        &overlay_segs,
        &placed_boxes,
        &marker_boxes,
        measure_engine,
    );

    // Scale bar labels.
    let half_label = format_metric_distance(scale_bar_meters * 0.5);
    let full_label = format_metric_distance(scale_bar_meters);
    let sb_label_y = chrome.sb_y + chrome.sb_h + 3.8 * sy;
    let mut scale_bar = vec![
        PlacedLabel {
            x_mm: chrome.sb_x,
            y_mm: sb_label_y,
            text: "0 m".to_string(),
            font_size_mm: 2.5 * fs,
            bold: false,
            anchor: TextAnchor::Start,
            color: ink,
            halo: false,
            clipped_to_map: false,
            bbox_mm: None,
        },
        PlacedLabel {
            x_mm: chrome.sb_x + chrome.sb_w * 0.5,
            y_mm: sb_label_y,
            text: half_label,
            font_size_mm: 2.5 * fs,
            bold: false,
            anchor: TextAnchor::Middle,
            color: ink,
            halo: false,
            clipped_to_map: false,
            bbox_mm: None,
        },
        PlacedLabel {
            x_mm: chrome.sb_x + chrome.sb_w,
            y_mm: sb_label_y,
            text: full_label,
            font_size_mm: 2.5 * fs,
            bold: false,
            anchor: TextAnchor::End,
            color: ink,
            halo: false,
            clipped_to_map: false,
            bbox_mm: None,
        },
    ];
    let scale_info_x = chrome.sb_x + chrome.sb_w + 8.0 * sx;
    let scale_info_max_w = (chrome.sidebar_x - 4.0 * sx - scale_info_x).max(20.0);
    scale_bar.push(PlacedLabel {
        x_mm: scale_info_x,
        y_mm: chrome.sb_y + 2.4 * sy,
        text: fit_text_to_width_mm(
            measure_engine,
            &format!(
                "SCALE 1:{}  ·  CI {:.0} m  ·  {}",
                frame.scale_denom, contour_interval_m, crs_label
            ),
            2.65 * fs,
            true,
            scale_info_max_w,
        ),
        font_size_mm: 2.65 * fs,
        bold: true,
        anchor: TextAnchor::Start,
        color: ink,
        halo: false,
        clipped_to_map: false,
        bbox_mm: None,
    });
    scale_bar.push(PlacedLabel {
        x_mm: scale_info_x,
        y_mm: sb_label_y,
        text: fit_text_to_width_mm(
            measure_engine,
            &format!(
                "1 cm on page = {} on ground ({})",
                format_metric_distance(frame.scale_denom as f64 / 100.0),
                options.paper_name
            ),
            2.35 * fs,
            false,
            scale_info_max_w,
        ),
        font_size_mm: 2.35 * fs,
        bold: false,
        anchor: TextAnchor::Start,
        color: muted,
        halo: false,
        clipped_to_map: false,
        bbox_mm: None,
    });

    // North arrow label.
    let north_arrow = vec![PlacedLabel {
        x_mm: chrome.na_cx,
        y_mm: chrome.na_top - 1.5 * sy,
        text: "N".to_string(),
        font_size_mm: 3.4 * fs,
        bold: true,
        anchor: TextAnchor::Middle,
        color: ink,
        halo: false,
        clipped_to_map: false,
        bbox_mm: None,
    }];

    // Legend labels (only drawn classes).
    let mut legend = vec![
        PlacedLabel {
            x_mm: chrome.legend_x,
            y_mm: chrome.ramp_y - 7.5 * sy,
            text: "LEGEND".to_string(),
            font_size_mm: 3.1 * fs,
            bold: true,
            anchor: TextAnchor::Start,
            color: ink,
            halo: false,
            clipped_to_map: false,
            bbox_mm: None,
        },
        PlacedLabel {
            x_mm: chrome.legend_x,
            y_mm: chrome.ramp_y - 2.0 * sy,
            text: "Elevation (m)".to_string(),
            font_size_mm: 2.35 * fs,
            bold: false,
            anchor: TextAnchor::Start,
            color: muted,
            halo: false,
            clipped_to_map: false,
            bbox_mm: None,
        },
        PlacedLabel {
            x_mm: chrome.legend_x,
            y_mm: chrome.ramp_y + chrome.ramp_h + 3.4 * sy,
            text: format!("{:.0} m", dataset.min_elevation_m),
            font_size_mm: 2.3 * fs,
            bold: false,
            anchor: TextAnchor::Start,
            color: muted,
            halo: false,
            clipped_to_map: false,
            bbox_mm: None,
        },
        PlacedLabel {
            x_mm: chrome.legend_x + chrome.legend_w,
            y_mm: chrome.ramp_y + chrome.ramp_h + 3.4 * sy,
            text: format!("{:.0} m", dataset.max_elevation_m),
            font_size_mm: 2.3 * fs,
            bold: false,
            anchor: TextAnchor::End,
            color: muted,
            halo: false,
            clipped_to_map: false,
            bbox_mm: None,
        },
    ];
    for (idx, &entry) in legend_entries.iter().enumerate() {
        legend.push(PlacedLabel {
            x_mm: chrome.legend_x + chrome.sym_w + 3.0 * sx,
            y_mm: chrome.sym_y0 + idx as f64 * chrome.sym_step + 0.9 * sy,
            text: entry.label().to_string(),
            font_size_mm: 2.45 * fs,
            bold: false,
            anchor: TextAnchor::Start,
            color: ink,
            halo: false,
            clipped_to_map: false,
            bbox_mm: None,
        });
    }

    let mut info_lines = vec![
        format!("PAPER: {}", options.paper_name),
        format!("SIZE: {:.0} × {:.0} mm", frame.page_w_mm, frame.page_h_mm),
        format!("SCALE: 1:{}", frame.scale_denom),
        format!("CONTOURS: {contour_interval_m:.0} m"),
        format!("CRS: {crs_label}"),
        format!(
            "DEM: {}×{} · SLOPE {:.1}°",
            dataset.raster.width(),
            dataset.raster.height(),
            dataset.mean_slope_deg
        ),
    ];
    if dataset.overlays.is_empty() {
        info_lines.push("OVERLAYS: none".to_string());
    } else {
        info_lines.push(format!(
            "ROADS: {}   WATER: {}",
            dataset.overlay_count(VectorOverlayKind::Road),
            dataset.overlay_count(VectorOverlayKind::Waterway)
        ));
        let areas = dataset.overlay_count(VectorOverlayKind::Feature);
        if areas > 0 {
            info_lines.push(format!(
                "BLDGS: {}  AREAS: {}  POIS: {}",
                dataset.overlay_count(VectorOverlayKind::Building),
                areas,
                dataset.overlay_count(VectorOverlayKind::Landmark)
            ));
        } else {
            info_lines.push(format!(
                "BLDGS: {}   POIS: {}",
                dataset.overlay_count(VectorOverlayKind::Building),
                dataset.overlay_count(VectorOverlayKind::Landmark)
            ));
        }
    }
    info_lines.push("ENGINE: gis-core+vector2d".to_string());
    let sidebar_text_max_w = (chrome.legend_w - 1.0 * sx).max(20.0);
    for (idx, line) in info_lines.iter().enumerate() {
        legend.push(PlacedLabel {
            x_mm: chrome.legend_x,
            y_mm: chrome.info_y0 + idx as f64 * chrome.info_step,
            text: fit_text_to_width_mm(
                measure_engine,
                line,
                2.35 * fs,
                false,
                sidebar_text_max_w,
            ),
            font_size_mm: 2.35 * fs,
            bold: false,
            anchor: TextAnchor::Start,
            color: [38, 50, 66],
            halo: false,
            clipped_to_map: false,
            bbox_mm: None,
        });
    }

    // Data credit lines measured against the exact left footer width so they never cross
    // the sidebar divider in either PNG or SVG.
    let credit_font_mm = 2.15 * fs;
    let credit_max_w = (chrome.sidebar_x - 6.0 * sx - chrome.sb_x).max(40.0);
    let raw_credit_lines = format_data_credit_lines(dataset, options);
    let fitted_credit_lines = wrap_credit_lines_to_width_mm(
        measure_engine,
        &raw_credit_lines,
        credit_font_mm,
        credit_max_w,
    );
    let credit_step = 3.8 * sy;
    let credit_count = fitted_credit_lines.len();
    let credit: Vec<PlacedLabel> = fitted_credit_lines
        .iter()
        .enumerate()
        .map(|(idx, line)| {
            let y_mm =
                chrome.credit_y - ((credit_count.saturating_sub(1) - idx) as f64) * credit_step;
            let lw = measure_engine.measure_width_mm(line, credit_font_mm, false);
            PlacedLabel {
                x_mm: chrome.sb_x,
                y_mm,
                text: line.clone(),
                font_size_mm: credit_font_mm,
                bold: false,
                anchor: TextAnchor::Start,
                color: muted,
                halo: false,
                clipped_to_map: false,
                bbox_mm: Some((
                    chrome.sb_x,
                    y_mm - credit_font_mm * 0.85,
                    chrome.sb_x + lw,
                    y_mm + credit_font_mm * 0.25,
                )),
            }
        })
        .collect();

    SheetLabels {
        header,
        graticule: graticule_labels,
        contour_labels,
        landmarks,
        scale_bar,
        north_arrow,
        legend,
        credit,
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_rotated_contour_label_bgra(
    engine: &mut PrintMapTextEngine,
    bgra: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    xform: PageTransform,
    label: &ContourLabel,
    clip: [i32; 4],
) {
    let font_px = (xform.len(label.font_size_mm) as f32).clamp(6.0, 96.0);
    let text_w = engine.measure_width_px(&label.text, font_px, true);
    let pad = ((font_px * 0.45).ceil() as usize).max(8);
    let tile_w = (text_w.ceil() as usize + pad * 2).max(16);
    let tile_h = ((font_px * 1.8).ceil() as usize + pad * 2).max(16);
    let tile_cx = tile_w as f32 * 0.5;
    let tile_cy = tile_h as f32 * 0.5;
    let draw_x = tile_cx - text_w * 0.5;
    let baseline_y = tile_cy + font_px * 0.36;
    let tile_clip = [0, 0, tile_w as i32, tile_h as i32];

    let mut halo_tile = vec![0xff00_0000u32; tile_w * tile_h];
    let r = (font_px * 0.14).clamp(1.2, 4.0);
    let d = r * 0.707;
    let r_in = r * 0.55;
    let offsets = [
        (-r, 0.0),
        (r, 0.0),
        (0.0, -r),
        (0.0, r),
        (-d, -d),
        (d, -d),
        (-d, d),
        (d, d),
        (-r_in, 0.0),
        (r_in, 0.0),
        (0.0, -r_in),
        (0.0, r_in),
    ];
    for (ox, oy) in offsets {
        engine.draw_text_baseline_bgra(
            &mut halo_tile,
            tile_w,
            tile_h,
            draw_x + ox,
            baseline_y + oy,
            font_px,
            true,
            &label.text,
            [255, 255, 255, 255],
            tile_clip,
        );
    }

    let mut fg_tile = vec![0xff00_0000u32; tile_w * tile_h];
    engine.draw_text_baseline_bgra(
        &mut fg_tile,
        tile_w,
        tile_h,
        draw_x,
        baseline_y,
        font_px,
        true,
        &label.text,
        [255, 255, 255, 255],
        tile_clip,
    );

    let (cx_px, cy_px) = xform.pt(label.cx_mm, label.cy_mm);
    let ca = label.angle_rad.cos();
    let sa = label.angle_rad.sin();
    let half_w = tile_w as f64 * 0.5;
    let half_h = tile_h as f64 * 0.5;
    let rx = half_w * ca.abs() + half_h * sa.abs();
    let ry = half_w * sa.abs() + half_h * ca.abs();

    let min_x = ((cx_px - rx).floor() as i32).max(clip[0]).max(0);
    let max_x = ((cx_px + rx).ceil() as i32).min(clip[2]).min(fb_w as i32);
    let min_y = ((cy_px - ry).floor() as i32).max(clip[1]).max(0);
    let max_y = ((cy_px + ry).ceil() as i32).min(clip[3]).min(fb_h as i32);

    let sample_mask = |tile: &[u32], sx: f64, sy: f64| -> f32 {
        let x0 = sx.floor() as isize;
        let y0 = sy.floor() as isize;
        let fx = (sx - x0 as f64) as f32;
        let fy = (sy - y0 as f64) as f32;
        let at = |ix: isize, iy: isize| -> f32 {
            if ix < 0 || iy < 0 || ix >= tile_w as isize || iy >= tile_h as isize {
                0.0
            } else {
                (((tile[iy as usize * tile_w + ix as usize] >> 16) & 0xff) as f32) / 255.0
            }
        };
        let v00 = at(x0, y0);
        let v10 = at(x0 + 1, y0);
        let v01 = at(x0, y0 + 1);
        let v11 = at(x0 + 1, y0 + 1);
        let top = v00 + (v10 - v00) * fx;
        let bot = v01 + (v11 - v01) * fx;
        top + (bot - top) * fy
    };

    let halo_col = [248.0_f32, 244.0_f32, 234.0_f32];
    let fg_col = [
        f32::from(label.color[0]),
        f32::from(label.color[1]),
        f32::from(label.color[2]),
    ];

    for py in min_y..max_y {
        let dy = (py as f64 + 0.5) - cy_px;
        for px in min_x..max_x {
            let dx = (px as f64 + 0.5) - cx_px;
            let u = dx * ca + dy * sa;
            let v = -dx * sa + dy * ca;
            let tx = u + half_w - 0.5;
            let ty = v + half_h - 0.5;
            if tx < -1.0 || ty < -1.0 || tx > tile_w as f64 || ty > tile_h as f64 {
                continue;
            }
            let ha = (sample_mask(&halo_tile, tx, ty) * 0.96).clamp(0.0, 1.0);
            let fa = sample_mask(&fg_tile, tx, ty).clamp(0.0, 1.0);
            if ha <= 1e-3 && fa <= 1e-3 {
                continue;
            }
            let idx = py as usize * fb_w + px as usize;
            let dst = bgra[idx];
            let mut r = ((dst >> 16) & 0xff) as f32;
            let mut g = ((dst >> 8) & 0xff) as f32;
            let mut b = (dst & 0xff) as f32;
            if ha > 1e-3 {
                r = r * (1.0 - ha) + halo_col[0] * ha;
                g = g * (1.0 - ha) + halo_col[1] * ha;
                b = b * (1.0 - ha) + halo_col[2] * ha;
            }
            if fa > 1e-3 {
                r = r * (1.0 - fa) + fg_col[0] * fa;
                g = g * (1.0 - fa) + fg_col[1] * fa;
                b = b * (1.0 - fa) + fg_col[2] * fa;
            }
            bgra[idx] = 0xff00_0000
                | ((r.clamp(0.0, 255.0).round() as u32) << 16)
                | ((g.clamp(0.0, 255.0).round() as u32) << 8)
                | (b.clamp(0.0, 255.0).round() as u32);
        }
    }
}

fn render_labels_into_rgba(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    frame: &MapFrame,
    xform: PageTransform,
    labels: &SheetLabels,
    engine: &mut PrintMapTextEngine,
) {
    let w = width as usize;
    let h = height as usize;
    let mut bgra = vec![0u32; w * h];
    for (dst, src) in bgra.iter_mut().zip(rgba.as_chunks::<4>().0.iter()) {
        *dst = (u32::from(src[3]) << 24)
            | (u32::from(src[0]) << 16)
            | (u32::from(src[1]) << 8)
            | u32::from(src[2]);
    }

    let (mx0, my0) = xform.pt(frame.x, frame.y);
    let (mx1, my1) = xform.pt(frame.x + frame.w, frame.y + frame.h);
    let map_clip = [
        mx0.floor() as i32,
        my0.floor() as i32,
        mx1.ceil() as i32,
        my1.ceil() as i32,
    ];
    let full_clip = [0, 0, width as i32, height as i32];

    for cl in &labels.contour_labels {
        draw_rotated_contour_label_bgra(engine, &mut bgra, w, h, xform, cl, map_clip);
    }
    for label in labels.all() {
        let font_px = (xform.len(label.font_size_mm) as f32).clamp(6.0, 128.0);
        let (px, py_baseline) = xform.pt(label.x_mm, label.y_mm);
        let text_w = engine.measure_width_px(&label.text, font_px, label.bold);
        let draw_x = match label.anchor {
            TextAnchor::Start => px as f32,
            TextAnchor::Middle => px as f32 - text_w * 0.5,
            TextAnchor::End => px as f32 - text_w,
        };
        let clip = if label.clipped_to_map {
            map_clip
        } else {
            full_clip
        };
        if label.halo {
            let halo_rgba = [248, 244, 234, 248];
            let r = (font_px * 0.14).clamp(1.2, 4.2);
            let d = r * 0.707;
            let r_in = r * 0.55;
            let offsets = [
                (-r, 0.0),
                (r, 0.0),
                (0.0, -r),
                (0.0, r),
                (-d, -d),
                (d, -d),
                (-d, d),
                (d, d),
                (-r_in, 0.0),
                (r_in, 0.0),
                (0.0, -r_in),
                (0.0, r_in),
            ];
            for (ox, oy) in offsets {
                engine.draw_text_baseline_bgra(
                    &mut bgra,
                    w,
                    h,
                    draw_x + ox,
                    py_baseline as f32 + oy,
                    font_px,
                    label.bold,
                    &label.text,
                    halo_rgba,
                    clip,
                );
            }
        }
        let col = [label.color[0], label.color[1], label.color[2], 255];
        engine.draw_text_baseline_bgra(
            &mut bgra,
            w,
            h,
            draw_x,
            py_baseline as f32,
            font_px,
            label.bold,
            &label.text,
            col,
            clip,
        );
    }

    for (dst, &src) in rgba.as_chunks_mut::<4>().0.iter_mut().zip(bgra.iter()) {
        dst[0] = ((src >> 16) & 0xff) as u8;
        dst[1] = ((src >> 8) & 0xff) as u8;
        dst[2] = (src & 0xff) as u8;
        dst[3] = 255;
    }
}

fn emit_svg_label(svg: &mut String, label: &PlacedLabel, engine: &mut PrintMapTextEngine) {
    let text_w = engine.measure_width_mm(&label.text, label.font_size_mm, label.bold);
    let origin_x = match label.anchor {
        TextAnchor::Start => label.x_mm,
        TextAnchor::Middle => label.x_mm - 0.5 * text_w,
        TextAnchor::End => label.x_mm - text_w,
    };
    let d = engine.svg_outline_path_d(
        &label.text,
        label.font_size_mm,
        label.bold,
        origin_x,
        label.y_mm,
    );
    if d.is_empty() {
        return;
    }
    let halo = if label.halo {
        " paint-order=\"stroke\" stroke=\"#f8f4ea\" stroke-width=\"0.95\" stroke-linejoin=\"round\""
    } else {
        ""
    };
    let bbox_attr = match label.bbox_mm {
        Some((x0, y0, x1, y1)) => format!(" data-bbox-mm=\"{x0:.2},{y0:.2},{x1:.2},{y1:.2}\""),
        None => String::new(),
    };
    let esc = xml_escape(&label.text);
    let _ = writeln!(
        svg,
        "  <path data-label=\"1\" data-text=\"{esc}\" aria-label=\"{esc}\" data-x-mm=\"{origin_x:.2}\" data-y-mm=\"{:.2}\" data-width-mm=\"{text_w:.2}\" data-font-size-mm=\"{:.2}\"{bbox_attr} d=\"{d}\" fill=\"#{:02x}{:02x}{:02x}\"{halo}/>",
        label.y_mm,
        label.font_size_mm,
        label.color[0],
        label.color[1],
        label.color[2],
    );
}

fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

/// Inserts a standard PNG `pHYs` chunk after `IHDR` recording exact print DPI in pixels/metre.
fn inject_png_phys_dpi(png_bytes: &[u8], dpi: u32) -> Vec<u8> {
    const PNG_SIG: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
    if png_bytes.len() < 33 || png_bytes[..8] != PNG_SIG || &png_bytes[12..16] != b"IHDR" {
        return png_bytes.to_vec();
    }
    let ihdr_len = u32::from_be_bytes([png_bytes[8], png_bytes[9], png_bytes[10], png_bytes[11]])
        as usize;
    let insert_at = 8 + 4 + 4 + ihdr_len + 4;
    if insert_at > png_bytes.len() {
        return png_bytes.to_vec();
    }
    let ppm = (f64::from(dpi.max(1)) / 0.0254).round() as u32;
    let mut payload = [0u8; 13];
    payload[0..4].copy_from_slice(b"pHYs");
    payload[4..8].copy_from_slice(&ppm.to_be_bytes());
    payload[8..12].copy_from_slice(&ppm.to_be_bytes());
    payload[12] = 1; // unit = metre
    let crc = crc32_ieee(&payload);

    let mut out = Vec::with_capacity(png_bytes.len() + 21);
    out.extend_from_slice(&png_bytes[..insert_at]);
    out.extend_from_slice(&9u32.to_be_bytes());
    out.extend_from_slice(&payload);
    out.extend_from_slice(&crc.to_be_bytes());
    out.extend_from_slice(&png_bytes[insert_at..]);
    out
}

#[allow(clippy::too_many_arguments)]
fn build_print_svg(
    dataset: &GeoRealDataset,
    frame: &MapFrame,
    chrome: &SheetChromeGeometry,
    options: &PrintMapOptions,
    effective_dpi: u32,
    contours: &[ContourLevel],
    graticule: &[GraticuleLine],
    legend_entries: &[LegendEntry],
    scale_bar_meters: f64,
    labels: &SheetLabels,
    engine: &mut PrintMapTextEngine,
) -> String {
    let pw = frame.page_w_mm;
    let ph = frame.page_h_mm;
    let mut svg = String::with_capacity(128 * 1024);
    let _ = writeln!(
        svg,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{pw:.2}mm\" height=\"{ph:.2}mm\" viewBox=\"0 0 {pw:.2} {ph:.2}\" data-paper=\"{}\" data-scale=\"1:{}\" data-scale-denominator=\"{}\" data-dpi=\"{effective_dpi}\" data-font=\"Inter\" data-text-mode=\"outlines\">",
        xml_escape(&options.paper_name),
        frame.scale_denom,
        frame.scale_denom
    );
    let _ = writeln!(
        svg,
        "<desc>Paper {} ({pw:.0} x {ph:.0} mm). Scale 1:{}. Source CRS {}. Map CRS {}. Elevations in m.</desc>",
        xml_escape(&options.paper_name),
        frame.scale_denom,
        xml_escape(&dataset.source_crs),
        xml_escape(dataset.raster.crs_definition()),
    );
    svg.push_str("<defs>\n");
    let _ = writeln!(
        svg,
        "  <clipPath id=\"map-clip\"><rect x=\"{:.2}\" y=\"{:.2}\" width=\"{:.2}\" height=\"{:.2}\"/></clipPath>",
        frame.x, frame.y, frame.w, frame.h
    );
    svg.push_str("</defs>\n");
    let _ = writeln!(
        svg,
        "<rect width=\"{pw:.2}\" height=\"{ph:.2}\" fill=\"#f6f2e8\"/>"
    );
    let _ = writeln!(
        svg,
        "<rect x=\"{:.2}\" y=\"{:.2}\" width=\"{:.2}\" height=\"{:.2}\" fill=\"none\" stroke=\"#202834\" stroke-width=\"0.45\"/>",
        chrome.border_x, chrome.border_y, chrome.border_w, chrome.border_h
    );
    let _ = writeln!(
        svg,
        "<line x1=\"{:.2}\" y1=\"{:.2}\" x2=\"{:.2}\" y2=\"{:.2}\" stroke=\"#78808a\" stroke-width=\"0.28\"/>",
        chrome.border_x,
        chrome.header_rule_y,
        chrome.border_x + chrome.border_w,
        chrome.header_rule_y
    );
    let _ = writeln!(
        svg,
        "<line x1=\"{:.2}\" y1=\"{:.2}\" x2=\"{:.2}\" y2=\"{:.2}\" stroke=\"#78808a\" stroke-width=\"0.28\"/>",
        chrome.sidebar_x,
        chrome.header_rule_y,
        chrome.sidebar_x,
        chrome.border_y + chrome.border_h
    );
    let _ = writeln!(
        svg,
        "<line x1=\"{:.2}\" y1=\"{:.2}\" x2=\"{:.2}\" y2=\"{:.2}\" stroke=\"#78808a\" stroke-width=\"0.28\"/>",
        chrome.border_x, chrome.footer_rule_y, chrome.sidebar_x, chrome.footer_rule_y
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
                    (px1 - px0) + 0.16,
                    (py1 - py0) + 0.16,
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
    svg.push_str("  <g clip-path=\"url(#map-clip)\" fill=\"none\" stroke=\"#2a4460\" stroke-width=\"0.22\" stroke-opacity=\"0.44\">\n");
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
                    "  <line x1=\"{tx:.2}\" y1=\"{ty:.2}\" x2=\"{tx:.2}\" y2=\"{:.2}\" stroke=\"#202834\" stroke-width=\"0.32\"/>",
                    ty + 1.8
                );
            } else {
                let _ = writeln!(
                    svg,
                    "  <line x1=\"{:.2}\" y1=\"{ty:.2}\" x2=\"{tx:.2}\" y2=\"{ty:.2}\" stroke=\"#202834\" stroke-width=\"0.32\"/>",
                    tx - 1.8
                );
            }
        }
    }
    for label in &labels.graticule {
        emit_svg_label(&mut svg, label, engine);
    }
    svg.push_str("</g>\n");

    // 3. Elevation contour lines.
    svg.push_str("<g id=\"contours\" clip-path=\"url(#map-clip)\" fill=\"none\">\n");
    svg.push_str("  <g id=\"contours-minor\" stroke=\"#88623e\" stroke-width=\"0.22\" stroke-opacity=\"0.65\">\n");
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
    svg.push_str("  <g id=\"contours-major\" stroke=\"#56341a\" stroke-width=\"0.42\" stroke-opacity=\"0.88\">\n");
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
                let mm: Vec<(f64, f64)> = pts.iter().map(|&(x, y)| frame.geo_to_px(x, y)).collect();
                let d = format_svg_polyline_d(&mm, false);
                emit_svg_line_overlay(&mut svg, feat, &d, kind_attr, name_attr);
            }
            GeoGeometry::MultiLineString(lines) => {
                for line in lines {
                    let mm: Vec<(f64, f64)> =
                        line.iter().map(|&(x, y)| frame.geo_to_px(x, y)).collect();
                    let d = format_svg_polyline_d(&mm, false);
                    emit_svg_line_overlay(&mut svg, feat, &d, kind_attr, name_attr);
                }
            }
            GeoGeometry::Polygon { exterior, .. } => {
                let mm: Vec<(f64, f64)> = exterior
                    .iter()
                    .map(|&(x, y)| frame.geo_to_px(x, y))
                    .collect();
                let d = format_svg_polyline_d(&mm, true);
                let (fill, fill_op, stroke, stroke_w) = match feat.kind {
                    VectorOverlayKind::Waterway => ("#76b2e0", "0.78", "#2070b8", "0.35"),
                    VectorOverlayKind::Building => ("#524a44", "0.88", "#241e1a", "0.28"),
                    _ => ("#8eb07c", "0.30", "#4a743e", "0.45"),
                };
                let _ = writeln!(
                    svg,
                    "  <path data-kind=\"{kind_attr}\" data-name=\"{}\" d=\"{d}\" fill=\"{fill}\" fill-opacity=\"{fill_op}\" stroke=\"{stroke}\" stroke-width=\"{stroke_w}\"/>",
                    xml_escape(name_attr)
                );
            }
            GeoGeometry::MultiPolygon(polys) => {
                for (ext, _) in polys {
                    let mm: Vec<(f64, f64)> =
                        ext.iter().map(|&(x, y)| frame.geo_to_px(x, y)).collect();
                    let d = format_svg_polyline_d(&mm, true);
                    let (fill, fill_op, stroke, stroke_w) = match feat.kind {
                        VectorOverlayKind::Waterway => ("#76b2e0", "0.78", "#2070b8", "0.35"),
                        VectorOverlayKind::Building => ("#524a44", "0.88", "#241e1a", "0.28"),
                        _ => ("#8eb07c", "0.30", "#4a743e", "0.45"),
                    };
                    let _ = writeln!(
                        svg,
                        "  <path data-kind=\"{kind_attr}\" data-name=\"{}\" d=\"{d}\" fill=\"{fill}\" fill-opacity=\"{fill_op}\" stroke=\"{stroke}\" stroke-width=\"{stroke_w}\"/>",
                        xml_escape(name_attr)
                    );
                }
            }
            GeoGeometry::Point(pt) => {
                let (mx, my) = frame.geo_to_px(pt.0, pt.1);
                emit_svg_landmark(&mut svg, mx, my, kind_attr, name_attr);
            }
            GeoGeometry::MultiPoint(pts) => {
                for &(gx, gy) in pts {
                    let (mx, my) = frame.geo_to_px(gx, gy);
                    emit_svg_landmark(&mut svg, mx, my, kind_attr, name_attr);
                }
            }
        }
    }
    for label in &labels.landmarks {
        emit_svg_label(&mut svg, label, engine);
    }
    svg.push_str("</g>\n");

    // 4b. Major contour elevation labels (upright along contour lines, Inter vector outlines,
    //     with cream halo and carved contour line gaps).
    svg.push_str("<g id=\"contour-labels\" clip-path=\"url(#map-clip)\">\n");
    for cl in &labels.contour_labels {
        let deg = cl.angle_rad.to_degrees();
        let text_w = engine.measure_width_mm(&cl.text, cl.font_size_mm, true);
        let y_shift = cl.font_size_mm * 0.36;
        let d = engine.svg_outline_path_d(&cl.text, cl.font_size_mm, true, -0.5 * text_w, y_shift);
        if d.is_empty() {
            continue;
        }
        let esc = xml_escape(&cl.text);
        let (bx0, by0, bx1, by1) = cl.aabb_mm;
        let _ = writeln!(
            svg,
            "  <g data-contour-label=\"1\" data-text=\"{esc}\" aria-label=\"{esc}\" data-elevation-m=\"{:.0}\" data-angle-deg=\"{deg:.1}\" data-bbox-mm=\"{bx0:.2},{by0:.2},{bx1:.2},{by1:.2}\" transform=\"translate({:.2} {:.2}) rotate({deg:.1})\"><path d=\"{d}\" fill=\"#{:02x}{:02x}{:02x}\" paint-order=\"stroke\" stroke=\"#f8f4ea\" stroke-width=\"0.90\" stroke-linejoin=\"round\"/></g>",
            cl.elevation_m,
            cl.cx_mm,
            cl.cy_mm,
            cl.color[0],
            cl.color[1],
            cl.color[2],
        );
    }
    svg.push_str("</g>\n");

    // 5. Neatline frame.
    let _ = writeln!(
        svg,
        "<rect id=\"map-neatline\" x=\"{:.2}\" y=\"{:.2}\" width=\"{:.2}\" height=\"{:.2}\" fill=\"none\" stroke=\"#202834\" stroke-width=\"0.45\"/>",
        frame.x, frame.y, frame.w, frame.h
    );

    // 6. True-scale metric scale bar.
    let seg_w = chrome.sb_w / 4.0;
    let _ = writeln!(
        svg,
        "<g id=\"scale-bar\" data-meters=\"{scale_bar_meters:.2}\" data-length-mm=\"{:.3}\">",
        chrome.sb_w
    );
    for i in 0..4 {
        let sx = chrome.sb_x + i as f64 * seg_w;
        let fill = if i % 2 == 0 { "#1c222a" } else { "#fcfaf4" };
        let _ = writeln!(
            svg,
            "  <rect x=\"{sx:.3}\" y=\"{:.3}\" width=\"{seg_w:.3}\" height=\"{:.3}\" fill=\"{fill}\" stroke=\"#1c222a\" stroke-width=\"0.28\"/>",
            chrome.sb_y, chrome.sb_h
        );
    }
    for label in &labels.scale_bar {
        emit_svg_label(&mut svg, label, engine);
    }
    svg.push_str("</g>\n");

    // 7. North arrow.
    svg.push_str("<g id=\"north-arrow\">\n");
    let _ = writeln!(
        svg,
        "  <polygon points=\"{:.2},{:.2} {:.2},{:.2} {:.2},{:.2}\" fill=\"#1c2430\"/>",
        chrome.na_cx,
        chrome.na_top,
        chrome.na_cx - chrome.na_half_w,
        chrome.na_top + chrome.na_h,
        chrome.na_cx,
        chrome.na_top + chrome.na_h * 0.72
    );
    let _ = writeln!(
        svg,
        "  <polygon points=\"{:.2},{:.2} {:.2},{:.2} {:.2},{:.2}\" fill=\"#fcfaf4\" stroke=\"#1c2430\" stroke-width=\"0.34\"/>",
        chrome.na_cx,
        chrome.na_top,
        chrome.na_cx + chrome.na_half_w,
        chrome.na_top + chrome.na_h,
        chrome.na_cx,
        chrome.na_top + chrome.na_h * 0.72
    );
    for label in &labels.north_arrow {
        emit_svg_label(&mut svg, label, engine);
    }
    svg.push_str("</g>\n");

    // 8. Cartographic legend panel.
    svg.push_str("<g id=\"legend\">\n");
    let ramp_box_w = chrome.legend_w / 5.0;
    for i in 0..5 {
        let c = hypsometric_color(i as f64 / 4.0);
        let _ = writeln!(
            svg,
            "  <rect x=\"{:.2}\" y=\"{:.2}\" width=\"{ramp_box_w:.2}\" height=\"{:.2}\" fill=\"rgb({},{},{})\" stroke=\"#404854\" stroke-width=\"0.20\"/>",
            chrome.legend_x + i as f64 * ramp_box_w,
            chrome.ramp_y,
            chrome.ramp_h,
            c[0].round() as u8,
            c[1].round() as u8,
            c[2].round() as u8
        );
    }
    let sym_x0 = chrome.legend_x;
    let sym_x1 = chrome.legend_x + chrome.sym_w;
    let sym_y = |row: usize| chrome.sym_y0 + row as f64 * chrome.sym_step;
    for (row, &entry) in legend_entries.iter().enumerate() {
        let y = sym_y(row);
        match entry {
            LegendEntry::MajorContour => {
                let _ = writeln!(
                    svg,
                    "  <line x1=\"{sym_x0:.2}\" y1=\"{y:.2}\" x2=\"{sym_x1:.2}\" y2=\"{y:.2}\" stroke=\"#56341a\" stroke-width=\"0.48\"/>"
                );
            }
            LegendEntry::MinorContour => {
                let _ = writeln!(
                    svg,
                    "  <line x1=\"{sym_x0:.2}\" y1=\"{y:.2}\" x2=\"{sym_x1:.2}\" y2=\"{y:.2}\" stroke=\"#88623e\" stroke-width=\"0.26\"/>"
                );
            }
            LegendEntry::PrimaryRoad => {
                let _ = writeln!(
                    svg,
                    "  <line x1=\"{sym_x0:.2}\" y1=\"{y:.2}\" x2=\"{sym_x1:.2}\" y2=\"{y:.2}\" stroke=\"#302016\" stroke-width=\"1.15\" stroke-linecap=\"round\"/>"
                );
                let _ = writeln!(
                    svg,
                    "  <line x1=\"{sym_x0:.2}\" y1=\"{y:.2}\" x2=\"{sym_x1:.2}\" y2=\"{y:.2}\" stroke=\"#e89224\" stroke-width=\"0.65\" stroke-linecap=\"round\"/>"
                );
            }
            LegendEntry::MinorRoad => {
                let _ = writeln!(
                    svg,
                    "  <line x1=\"{sym_x0:.2}\" y1=\"{y:.2}\" x2=\"{sym_x1:.2}\" y2=\"{y:.2}\" stroke=\"#362a22\" stroke-width=\"0.90\" stroke-linecap=\"round\"/>"
                );
                let _ = writeln!(
                    svg,
                    "  <line x1=\"{sym_x0:.2}\" y1=\"{y:.2}\" x2=\"{sym_x1:.2}\" y2=\"{y:.2}\" stroke=\"#f4d472\" stroke-width=\"0.48\" stroke-linecap=\"round\"/>"
                );
            }
            LegendEntry::Waterway => {
                let _ = writeln!(
                    svg,
                    "  <line x1=\"{sym_x0:.2}\" y1=\"{y:.2}\" x2=\"{sym_x1:.2}\" y2=\"{y:.2}\" stroke=\"#2070b8\" stroke-width=\"0.70\" stroke-linecap=\"round\"/>"
                );
            }
            LegendEntry::Building => {
                let _ = writeln!(
                    svg,
                    "  <rect x=\"{:.2}\" y=\"{:.2}\" width=\"{:.2}\" height=\"2.80\" fill=\"#524a44\" stroke=\"#241e1a\" stroke-width=\"0.28\"/>",
                    sym_x0 + chrome.sym_w * 0.25,
                    y - 1.4,
                    chrome.sym_w * 0.5
                );
            }
            LegendEntry::OpenArea => {
                let _ = writeln!(
                    svg,
                    "  <rect x=\"{:.2}\" y=\"{:.2}\" width=\"{:.2}\" height=\"2.70\" fill=\"#8eb07c\" fill-opacity=\"0.42\" stroke=\"#4a743e\" stroke-width=\"0.35\"/>",
                    sym_x0 + chrome.sym_w * 0.15,
                    y - 1.35,
                    chrome.sym_w * 0.7
                );
            }
            LegendEntry::OtherLine => {
                let _ = writeln!(
                    svg,
                    "  <line x1=\"{sym_x0:.2}\" y1=\"{y:.2}\" x2=\"{sym_x1:.2}\" y2=\"{y:.2}\" stroke=\"#4a743e\" stroke-width=\"0.45\" stroke-linecap=\"round\"/>"
                );
            }
            LegendEntry::Landmark => {
                let poi_cx = sym_x0 + chrome.sym_w * 0.5;
                let _ = writeln!(
                    svg,
                    "  <polygon points=\"{poi_cx:.2},{:.2} {:.2},{y:.2} {poi_cx:.2},{:.2} {:.2},{y:.2}\" fill=\"#c62a2a\" stroke=\"#fffcf5\" stroke-width=\"0.45\"/>",
                    y - 1.35,
                    poi_cx + 1.35,
                    y + 1.35,
                    poi_cx - 1.35
                );
            }
            LegendEntry::Graticule => {
                let _ = writeln!(
                    svg,
                    "  <line x1=\"{sym_x0:.2}\" y1=\"{y:.2}\" x2=\"{sym_x1:.2}\" y2=\"{y:.2}\" stroke=\"#2a4460\" stroke-width=\"0.28\" stroke-opacity=\"0.65\"/>"
                );
            }
        }
    }
    let _ = writeln!(
        svg,
        "  <line x1=\"{:.2}\" y1=\"{:.2}\" x2=\"{:.2}\" y2=\"{:.2}\" stroke=\"#78808a\" stroke-width=\"0.24\"/>",
        chrome.legend_x,
        chrome.info_rule_y,
        chrome.legend_x + chrome.legend_w,
        chrome.info_rule_y
    );
    for label in &labels.legend {
        emit_svg_label(&mut svg, label, engine);
    }
    svg.push_str("</g>\n");

    // 9. Title banner and data credit line.
    svg.push_str("<g id=\"map-chrome\">\n");
    for label in &labels.header {
        emit_svg_label(&mut svg, label, engine);
    }
    svg.push_str("</g>\n");
    svg.push_str("<g id=\"data-credit\">\n");
    for label in &labels.credit {
        emit_svg_label(&mut svg, label, engine);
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
            let (casing_w, inner_w, inner_col) = if is_major_road(feat) {
                ("1.25", "0.72", "#e89224")
            } else {
                ("0.95", "0.52", "#f4d472")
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
                "  <path data-kind=\"{kind_attr}\" data-name=\"{}\" d=\"{d}\" fill=\"none\" stroke=\"#2070b8\" stroke-width=\"0.70\" stroke-linecap=\"round\" stroke-linejoin=\"round\"/>",
                xml_escape(name_attr)
            );
        }
        _ => {
            let _ = writeln!(
                svg,
                "  <path data-kind=\"{kind_attr}\" data-name=\"{}\" d=\"{d}\" fill=\"none\" stroke=\"#4a743e\" stroke-width=\"0.45\" stroke-linecap=\"round\"/>",
                xml_escape(name_attr)
            );
        }
    }
}

fn emit_svg_landmark(svg: &mut String, mx: f64, my: f64, kind_attr: &str, name_attr: &str) {
    let _ = writeln!(
        svg,
        "  <polygon data-kind=\"{kind_attr}\" data-name=\"{}\" data-cx-mm=\"{mx:.3}\" data-cy-mm=\"{my:.3}\" points=\"{mx:.2},{:.2} {:.2},{my:.2} {mx:.2},{:.2} {:.2},{my:.2}\" fill=\"#c62a2a\" stroke=\"#fffcf5\" stroke-width=\"0.48\"/>",
        xml_escape(name_attr),
        my - 1.4,
        mx + 1.4,
        my + 1.4,
        mx - 1.4
    );
}

/// Renders a print-ready cartographic map (stated paper size, true 1:N scale, hillshade,
/// contours, OSM/GeoJSON/GPKG overlays, metric scale bar, lat/lon graticule, north arrow,
/// legend, and data credit line) to BOTH SVG (in page millimetres) and PNG using
/// `platform/vector2d` and `platform/text`.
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
    if !options.paper_width_mm.is_finite()
        || !options.paper_height_mm.is_finite()
        || options.paper_width_mm < 100.0
        || options.paper_height_mm < 80.0
    {
        return Err(format!(
            "invalid paper dimensions {}x{} mm",
            options.paper_width_mm, options.paper_height_mm
        ));
    }

    let frame = MapFrame::from_options(options, dataset);
    let xform = PageTransform::from_page(
        options.width,
        options.height,
        frame.page_w_mm,
        frame.page_h_mm,
    );
    let effective_dpi = {
        let (expected_w, expected_h) =
            paper_mm_to_pixels(frame.page_w_mm, frame.page_h_mm, options.dpi);
        if options.width == expected_w && options.height == expected_h {
            options.dpi
        } else {
            (xform.px_per_mm * 25.4).round().clamp(1.0, 2400.0) as u32
        }
    };
    let (contour_interval_m, mut contours) = extract_contours(dataset, &frame, options);
    let graticule = build_graticule(dataset, &frame, options)?;
    let legend_entries = collect_legend_entries(dataset, &contours, &graticule);
    let max_bar_mm = (frame.sidebar_x_mm - frame.border_mm - 90.0).clamp(32.0, 76.0);
    let (scale_bar_meters, scale_bar_mm) = choose_scale_bar_meters(frame.scale_denom, max_bar_mm);
    let chrome = SheetChromeGeometry::from_frame(&frame, scale_bar_mm, legend_entries.len());
    let mut text_engine = PrintMapTextEngine::new();
    let labels = build_sheet_labels(
        dataset,
        &frame,
        &chrome,
        options,
        contour_interval_m,
        &contours,
        &graticule,
        &legend_entries,
        scale_bar_meters,
        &mut text_engine,
    );
    mask_contour_segments_for_labels(&mut contours, &labels.contour_labels);
    let contour_segment_count: usize = contours.iter().map(|l| l.segments.len()).sum();

    let svg_text = build_print_svg(
        dataset,
        &frame,
        &chrome,
        options,
        effective_dpi,
        &contours,
        &graticule,
        &legend_entries,
        scale_bar_meters,
        &labels,
        &mut text_engine,
    );

    let mut base_rgba = render_hillshade_base_rgba(dataset, &frame, xform, options);
    let scene = build_vector2d_overlay_scene(
        dataset,
        &frame,
        &chrome,
        xform,
        options,
        &contours,
        &graticule,
        &legend_entries,
    );
    let rendered = render_vector_scene(&scene, options.width, options.height)
        .map_err(|e| format!("vector2d print map render failed: {e}"))?;
    composite_premul_over_opaque(&mut base_rgba, &rendered.data);
    render_labels_into_rgba(
        &mut base_rgba,
        options.width,
        options.height,
        &frame,
        xform,
        &labels,
        &mut text_engine,
    );
    let raw_png = export_rgba_png_bytes(options.width, options.height, &base_rgba)
        .map_err(|e| format!("PNG encode failed: {e}"))?;
    let png_bytes = inject_png_phys_dpi(&raw_png, effective_dpi);

    Ok(PrintMapExport {
        svg_text,
        png_bytes,
        width: options.width,
        height: options.height,
        dpi: effective_dpi,
        paper_name: options.paper_name.clone(),
        paper_width_mm: frame.page_w_mm,
        paper_height_mm: frame.page_h_mm,
        scale_denominator: frame.scale_denom,
        scale_bar_mm,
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
    png_meta.insert("dpi".into(), exported.dpi.to_string());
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

    let (world_size_x, world_size_z) =
        aspect_preserving_world_extent(dataset.ground_width_m, dataset.ground_height_m);

    let mapping = TerrainWorldMapping {
        x_left,
        x_right,
        y_north,
        y_south,
        world_size: world_size_x,
        world_size_z,
        crs: dataset.raster.crs().clone(),
        datum_offset_m: 0.0,
    };

    let center_elev = hf.sample_bilinear(0.5, 0.5);
    let relief_m = (dataset.max_elevation_m - dataset.min_elevation_m).max(10.0) as f32;
    let mut level = PlayableLevel::new(&dataset.name);
    level.biome = dataset.biome;
    level.terrain_world_size = world_size_x;
    level.terrain_world_size_z = if (world_size_x - world_size_z).abs() > 1e-3 {
        Some(world_size_z)
    } else {
        None
    };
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
        foundation::path::canonicalize(&config.dem_path).unwrap_or_else(|_| config.dem_path.clone());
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
