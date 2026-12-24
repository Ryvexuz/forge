//! Fail-closed, two-phase atomic project-document persistence for Geo Studio
//! (`StudioSessionData::studio_docs` key `"geo_scene"`).
//!
//! Uses a two-phase atomic contract matching sibling `project_docs` modules:
//! - [`capture`] serializes `app.workspace.interactive.geo` and optional
//!   DEM/vector layer metadata into deterministic canonical JSON, returning
//!   `Ok(None)` when untouched at fresh default state.
//! - [`prepare`] purely parses and fail-closed validates the payload without
//!   mutating [`DesktopStudioApp`].
//! - [`install`] and [`reset`] infallibly restore validated state (or clean
//!   defaults) into [`DesktopStudioApp`].
//! - [`dirty_digest`] computes a deterministic lowercase SHA-256 hex digest of
//!   all persisted Geo Studio state, returning `Ok(None)` when untouched.

use std::collections::BTreeMap;

use crate::DesktopStudioApp;
use crate::geo_real_import::{GeoRealDataset, PrintMapOptions};
use crate::studio_shell::GeoStudioState;
use asset_db::AssetKind;
use foundation::json::{JsonOptions, JsonValue, parse_json_with_options, to_json_canonical};
use foundation::sha256::sha256_hex;
use gis_core::facade::GeoBounds;

/// Canonical `StudioSessionData::studio_docs` key for Geo Studio documents.
pub const DOC_KEY: &str = "geo_scene";

/// Self-identifying format tag stored inside the JSON envelope.
pub const FORMAT_TAG: &str = "broadsword.geo_scene";

/// Supported schema version for `"geo_scene"` project documents.
pub const FORMAT_VERSION: u64 = 1;

/// Maximum accepted payload size (2 MiB, comfortably below `session::MAX_DOCS_BYTES`).
pub const MAX_PAYLOAD_BYTES: usize = 2 * 1024 * 1024;

/// `AssetDb` URI storing optional validated DEM/vector layer metadata for the active Geo scene.
pub const LAYER_METADATA_URI: &str = "geo://scene/layer_metadata";

const MAX_JSON_DEPTH: usize = 12;
const GEO_PRESET_NAMES: [&str; 3] = ["alpine_ridge", "volcanic_caldera", "river_canyon"];
const ALLOWED_VECTOR_KINDS: [&str; 5] = ["road", "waterway", "building", "landmark", "feature"];

const MIN_ELEVATION_SCALE: f32 = 1.0;
const MAX_ELEVATION_SCALE: f32 = 80.0;
const MAX_DEM_DIM: usize = 65_536;
const MAX_SVG_BYTES: usize = 64 * 1024 * 1024;
const MAX_NAME_BYTES: usize = 256;
const MAX_CRS_BYTES: usize = 4_096;
const MAX_LAYER_NAME_BYTES: usize = 256;
const MAX_VECTOR_LAYERS: usize = 256;
const MAX_FEATURE_COUNT: usize = 10_000_000;
const MAX_CONTOUR_INTERVAL_M: f64 = 100_000.0;
const MAX_BOUND_ABS: f64 = 1.0e12;

const ROOT_KEYS: &[&str] = &["format", "interactive", "layer_metadata", "version"];
const INTERACTIVE_KEYS: &[&str] = &[
    "elevation_scale",
    "last_dem_dims",
    "last_svg_bytes",
    "loaded_dem_name",
    "preset_idx",
    "preset_name",
    "seed",
];
const LAYER_METADATA_KEYS: &[&str] = &[
    "bounds",
    "contour_interval_m",
    "crs_label",
    "terrain_export",
    "vector_layers",
];
const BOUNDS_KEYS: &[&str] = &["max_x", "max_y", "min_x", "min_y"];
const TERRAIN_EXPORT_KEYS: &[&str] = &[
    "export_game_terrain",
    "export_png",
    "export_svg",
    "include_contours",
    "include_vector_overlays",
];
const VECTOR_LAYER_KEYS: &[&str] = &["feature_count", "kind", "name", "visible"];

/// Validated axis-aligned 2D spatial bounds in the scene's CRS units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GeoSceneBounds {
    pub min_x: f64,
    pub min_y: f64,
    pub max_x: f64,
    pub max_y: f64,
}

impl GeoSceneBounds {
    /// Creates spatial bounds from `(min_x, min_y, max_x, max_y)`.
    #[must_use]
    pub const fn new(min_x: f64, min_y: f64, max_x: f64, max_y: f64) -> Self {
        Self {
            min_x,
            min_y,
            max_x,
            max_y,
        }
    }

    /// Converts a `gis_core::facade::GeoBounds` into [`GeoSceneBounds`].
    #[must_use]
    pub fn from_gis_bounds(bounds: GeoBounds) -> Self {
        Self {
            min_x: normalize_f64(bounds.min_x),
            min_y: normalize_f64(bounds.min_y),
            max_x: normalize_f64(bounds.max_x),
            max_y: normalize_f64(bounds.max_y),
        }
    }
}

/// Terrain and print-map export configuration flags for a Geo Studio scene.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GeoTerrainExportFlags {
    pub export_svg: bool,
    pub export_png: bool,
    pub export_game_terrain: bool,
    pub include_contours: bool,
    pub include_vector_overlays: bool,
}

/// Validated summary metadata for an imported or configured vector overlay layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeoVectorLayerMeta {
    pub name: String,
    pub kind: String,
    pub feature_count: usize,
    pub visible: bool,
}

/// Optional validated DEM and vector-layer metadata associated with a Geo Studio scene.
#[derive(Debug, Clone, PartialEq)]
pub struct GeoLayerMetadata {
    /// CRS EPSG code (e.g. `"EPSG:32610"`) or single-line ASCII WKT label (no control chars).
    pub crs_label: String,
    /// Optional axis-aligned spatial bounds in CRS coordinates (`min_x < max_x`, `min_y < max_y`).
    pub bounds: Option<GeoSceneBounds>,
    /// Optional contour interval in meters (finite, strictly positive).
    pub contour_interval_m: Option<f64>,
    /// Terrain and cartographic export flags.
    pub terrain_export: GeoTerrainExportFlags,
    /// Ordered vector overlay layer summaries.
    pub vector_layers: Vec<GeoVectorLayerMeta>,
}

impl GeoLayerMetadata {
    /// Builds validated [`GeoLayerMetadata`] from an imported [`GeoRealDataset`] and
    /// [`PrintMapOptions`].
    pub fn from_real_dataset(
        dataset: &GeoRealDataset,
        print_opts: &PrintMapOptions,
        terrain_export: GeoTerrainExportFlags,
    ) -> Result<Self, String> {
        // Bounds belong to the resulting raster, including after a requested
        // warp. Keep its authority code or the actual WKT for a custom CRS.
        let crs_label = dataset.raster.crs_definition().to_owned();

        let mut layer_counts: BTreeMap<(String, String), usize> = BTreeMap::new();
        for feat in &dataset.overlays {
            let key = (feat.layer.clone(), feat.kind.as_str().to_owned());
            *layer_counts.entry(key).or_insert(0) += 1;
        }
        let vector_layers = layer_counts
            .into_iter()
            .map(|((name, kind), feature_count)| GeoVectorLayerMeta {
                name,
                kind,
                feature_count,
                visible: true,
            })
            .collect();

        let meta = Self {
            crs_label,
            bounds: Some(GeoSceneBounds::from_gis_bounds(dataset.bounds)),
            contour_interval_m: print_opts.contour_interval_m.map(normalize_f64),
            terrain_export,
            vector_layers,
        };
        validate_layer_metadata(&meta)?;
        Ok(meta)
    }
}

/// Fully validated Geo Studio interactive state and optional DEM/vector layer
/// metadata ready for infallible installation into [`DesktopStudioApp`].
#[derive(Debug, Clone)]
pub struct PreparedGeoScene {
    geo: GeoStudioState,
    layer_metadata: Option<GeoLayerMetadata>,
    encoded_layer_metadata: Option<String>,
}

impl PreparedGeoScene {
    /// Returns the validated Geo Studio interactive state.
    #[must_use]
    pub fn geo_state(&self) -> &GeoStudioState {
        &self.geo
    }

    /// Returns the validated optional DEM/vector layer metadata, if present.
    #[must_use]
    pub fn layer_metadata(&self) -> Option<&GeoLayerMetadata> {
        self.layer_metadata.as_ref()
    }
}

/// Reads and strictly validates optional [`GeoLayerMetadata`] stored on `app`.
pub fn layer_metadata(app: &DesktopStudioApp) -> Result<Option<GeoLayerMetadata>, String> {
    let Some(record) = app.workspace.context.doc.db.get_by_uri(LAYER_METADATA_URI) else {
        return Ok(None);
    };
    let text = std::str::from_utf8(&record.payload)
        .map_err(|e| format!("geo_scene stored layer metadata is not valid UTF-8: {e}"))?;
    if text.is_empty() || text.len() > MAX_PAYLOAD_BYTES {
        return Err(format!(
            "geo_scene stored layer metadata size ({} bytes) out of bounds",
            text.len()
        ));
    }
    let val = parse_json_with_options(text, strict_json_options())
        .map_err(|e| format!("malformed geo_scene stored layer metadata JSON: {e}"))?;
    parse_layer_metadata(&val).map(Some)
}

/// Validates and stores (or clears) optional [`GeoLayerMetadata`] on `app`.
pub fn set_layer_metadata(
    app: &mut DesktopStudioApp,
    metadata: Option<&GeoLayerMetadata>,
) -> Result<(), String> {
    match metadata {
        Some(meta) => {
            validate_layer_metadata(meta)?;
            let encoded = encode_layer_metadata_json(meta)?;
            let mut db_meta = BTreeMap::new();
            db_meta.insert(
                "format".to_owned(),
                "geo_scene_layer_metadata_v1".to_owned(),
            );
            db_meta.insert("crs".to_owned(), meta.crs_label.clone());
            app.workspace.context.doc.db.upsert(
                LAYER_METADATA_URI,
                AssetKind::Generic,
                encoded.into_bytes(),
                db_meta,
            );
            Ok(())
        }
        None => {
            let _ = app
                .workspace
                .context
                .doc
                .db
                .remove_by_uri(LAYER_METADATA_URI);
            Ok(())
        }
    }
}

/// Captures `app.workspace.interactive.geo` and optional DEM/vector layer
/// metadata into deterministic canonical JSON.
///
/// Returns `Ok(None)` when Geo Studio interactive state is at its untouched
/// default and no DEM/vector layer metadata is attached.
pub fn capture(app: &DesktopStudioApp) -> Result<Option<String>, String> {
    let geo = &app.workspace.interactive.geo;
    validate_geo_state(geo)?;
    let meta = layer_metadata(app)?;
    if meta.is_none() && geo_state_is_default(geo) {
        return Ok(None);
    }
    let encoded = encode_geo_scene(geo, meta.as_ref())?;
    Ok(Some(encoded))
}

/// Pure, fail-closed parser and validator for `"geo_scene"` payloads.
/// Performs zero mutation of [`DesktopStudioApp`].
pub fn prepare(payload: &str) -> Result<PreparedGeoScene, String> {
    if payload.is_empty() {
        return Err("geo_scene payload is empty".into());
    }
    if payload.len() > MAX_PAYLOAD_BYTES {
        return Err(format!(
            "geo_scene payload ({} bytes) exceeds limit ({MAX_PAYLOAD_BYTES} bytes)",
            payload.len()
        ));
    }

    let root = parse_json_with_options(payload, strict_json_options())
        .map_err(|e| format!("malformed geo_scene JSON: {e}"))?;
    let root_obj = require_exact_object(&root, ROOT_KEYS, "root")?;

    let format = root_obj
        .get("format")
        .and_then(JsonValue::as_str)
        .ok_or("geo_scene missing string `format`")?;
    if format != FORMAT_TAG {
        return Err(format!(
            "unsupported geo_scene format `{format}` (expected `{FORMAT_TAG}`)"
        ));
    }

    let version = root_obj
        .get("version")
        .and_then(JsonValue::as_u64)
        .ok_or("geo_scene missing integer `version`")?;
    if version != FORMAT_VERSION {
        return Err(format!(
            "unsupported geo_scene version {version} (expected {FORMAT_VERSION})"
        ));
    }

    let geo = parse_interactive(
        root_obj
            .get("interactive")
            .ok_or("geo_scene missing `interactive`")?,
    )?;

    let (layer_metadata, encoded_layer_metadata) = match root_obj
        .get("layer_metadata")
        .ok_or("geo_scene missing `layer_metadata`")?
    {
        JsonValue::Null => (None, None),
        other => {
            let parsed = parse_layer_metadata(other)?;
            let encoded = encode_layer_metadata_json(&parsed)?;
            (Some(parsed), Some(encoded))
        }
    };

    Ok(PreparedGeoScene {
        geo,
        layer_metadata,
        encoded_layer_metadata,
    })
}

/// Infallibly installs a validated [`PreparedGeoScene`] into [`DesktopStudioApp`].
pub fn install(app: &mut DesktopStudioApp, doc: PreparedGeoScene) {
    app.workspace.interactive.geo = doc.geo;
    match (doc.layer_metadata, doc.encoded_layer_metadata) {
        (Some(meta), Some(encoded)) => {
            let mut db_meta = BTreeMap::new();
            db_meta.insert(
                "format".to_owned(),
                "geo_scene_layer_metadata_v1".to_owned(),
            );
            db_meta.insert("crs".to_owned(), meta.crs_label);
            app.workspace.context.doc.db.upsert(
                LAYER_METADATA_URI,
                AssetKind::Generic,
                encoded.into_bytes(),
                db_meta,
            );
        }
        _ => {
            let _ = app
                .workspace
                .context
                .doc
                .db
                .remove_by_uri(LAYER_METADATA_URI);
        }
    }
}

/// Infallibly resets Geo Studio interactive state and layer metadata to clean defaults.
pub fn reset(app: &mut DesktopStudioApp) {
    app.workspace.interactive.geo = GeoStudioState::default();
    let _ = app
        .workspace
        .context
        .doc
        .db
        .remove_by_uri(LAYER_METADATA_URI);
}

/// Computes a deterministic lowercase 64-character SHA-256 hex digest of all
/// persisted Geo Studio state, returning `Ok(None)` when untouched at default.
pub fn dirty_digest(app: &DesktopStudioApp) -> Result<Option<String>, String> {
    let geo = &app.workspace.interactive.geo;
    validate_geo_state(geo)?;
    let meta = layer_metadata(app)?;
    if meta.is_none() && geo_state_is_default(geo) {
        return Ok(None);
    }

    let mut bytes = Vec::with_capacity(128 + geo.loaded_dem_name.len());
    bytes.extend_from_slice(b"broadsword.geo_scene.v1\0");
    bytes.extend_from_slice(&(geo.preset_idx as u64).to_le_bytes());
    bytes.extend_from_slice(&geo.elevation_scale.to_bits().to_le_bytes());
    bytes.extend_from_slice(&geo.seed.to_le_bytes());
    write_len_prefixed(&mut bytes, geo.loaded_dem_name.as_bytes());
    bytes.extend_from_slice(&(geo.last_dem_dims.0 as u64).to_le_bytes());
    bytes.extend_from_slice(&(geo.last_dem_dims.1 as u64).to_le_bytes());
    bytes.extend_from_slice(&(geo.last_svg_bytes as u64).to_le_bytes());

    match &meta {
        None => bytes.push(0),
        Some(layer) => {
            bytes.push(1);
            write_len_prefixed(&mut bytes, layer.crs_label.as_bytes());
            match &layer.bounds {
                None => bytes.push(0),
                Some(b) => {
                    bytes.push(1);
                    bytes.extend_from_slice(&normalize_f64(b.min_x).to_bits().to_le_bytes());
                    bytes.extend_from_slice(&normalize_f64(b.min_y).to_bits().to_le_bytes());
                    bytes.extend_from_slice(&normalize_f64(b.max_x).to_bits().to_le_bytes());
                    bytes.extend_from_slice(&normalize_f64(b.max_y).to_bits().to_le_bytes());
                }
            }
            match layer.contour_interval_m {
                None => bytes.push(0),
                Some(iv) => {
                    bytes.push(1);
                    bytes.extend_from_slice(&normalize_f64(iv).to_bits().to_le_bytes());
                }
            }
            bytes.push(u8::from(layer.terrain_export.export_svg));
            bytes.push(u8::from(layer.terrain_export.export_png));
            bytes.push(u8::from(layer.terrain_export.export_game_terrain));
            bytes.push(u8::from(layer.terrain_export.include_contours));
            bytes.push(u8::from(layer.terrain_export.include_vector_overlays));
            bytes.extend_from_slice(&(layer.vector_layers.len() as u64).to_le_bytes());
            for vl in &layer.vector_layers {
                write_len_prefixed(&mut bytes, vl.name.as_bytes());
                write_len_prefixed(&mut bytes, vl.kind.as_bytes());
                bytes.extend_from_slice(&(vl.feature_count as u64).to_le_bytes());
                bytes.push(u8::from(vl.visible));
            }
        }
    }

    Ok(Some(sha256_hex(&bytes)))
}

fn strict_json_options() -> JsonOptions {
    JsonOptions {
        max_bytes: MAX_PAYLOAD_BYTES,
        max_depth: MAX_JSON_DEPTH,
        reject_duplicate_keys: true,
        overflow_int_to_float: false,
    }
}

fn normalize_f64(value: f64) -> f64 {
    if value == 0.0 { 0.0 } else { value }
}

fn write_len_prefixed(out: &mut Vec<u8>, data: &[u8]) {
    out.extend_from_slice(&(data.len() as u64).to_le_bytes());
    out.extend_from_slice(data);
}

fn preset_name_for_idx(preset_idx: usize) -> Result<&'static str, String> {
    GEO_PRESET_NAMES.get(preset_idx).copied().ok_or_else(|| {
        format!(
            "geo_scene `preset_idx` {preset_idx} out of range (expected 0..{})",
            GEO_PRESET_NAMES.len()
        )
    })
}

fn geo_state_is_default(geo: &GeoStudioState) -> bool {
    let def = GeoStudioState::default();
    geo.preset_idx == def.preset_idx
        && geo.elevation_scale.to_bits() == def.elevation_scale.to_bits()
        && geo.seed == def.seed
        && geo.loaded_dem_name == def.loaded_dem_name
        && geo.last_dem_dims == def.last_dem_dims
        && geo.last_svg_bytes == def.last_svg_bytes
}

fn validate_non_control_string(value: &str, name: &str, max_bytes: usize) -> Result<(), String> {
    if value.trim().is_empty() {
        return Err(format!("geo_scene `{name}` must not be empty"));
    }
    if value.len() > max_bytes {
        return Err(format!(
            "geo_scene `{name}` length {} exceeds limit {max_bytes}",
            value.len()
        ));
    }
    if value.chars().any(char::is_control) {
        return Err(format!(
            "geo_scene `{name}` contains forbidden control character"
        ));
    }
    Ok(())
}

fn validate_crs_label(crs: &str) -> Result<(), String> {
    validate_non_control_string(crs, "crs_label", MAX_CRS_BYTES)?;
    if crs.trim() != crs {
        return Err("geo_scene `crs_label` must not have leading or trailing whitespace".into());
    }
    if let Some(code_str) = crs
        .get(..5)
        .filter(|prefix| prefix.eq_ignore_ascii_case("EPSG:"))
        .and_then(|_| crs.get(5..))
    {
        if code_str.is_empty() || !code_str.bytes().all(|b| b.is_ascii_digit()) {
            return Err(format!(
                "geo_scene `crs_label` has invalid EPSG code `{crs}`"
            ));
        }
        let code = code_str
            .parse::<u32>()
            .map_err(|_| format!("geo_scene `crs_label` EPSG code overflows u32: `{crs}`"))?;
        if code == 0 {
            return Err("geo_scene `crs_label` EPSG code must be > 0".into());
        }
    }
    if !crs.is_ascii() {
        return Err(format!(
            "geo_scene `crs_label` must contain only ASCII characters: `{crs}`"
        ));
    }
    Ok(())
}

fn validate_elevation_scale(value: f32) -> Result<(), String> {
    if !value.is_finite() || !(MIN_ELEVATION_SCALE..=MAX_ELEVATION_SCALE).contains(&value) {
        return Err(format!(
            "geo_scene `elevation_scale` ({value}) out of bounds (expected finite {MIN_ELEVATION_SCALE}..={MAX_ELEVATION_SCALE})"
        ));
    }
    Ok(())
}

fn validate_dem_dims(dims: (usize, usize)) -> Result<(), String> {
    match dims {
        (0, 0) => Ok(()),
        (w, h) if (1..=MAX_DEM_DIM).contains(&w) && (1..=MAX_DEM_DIM).contains(&h) => Ok(()),
        (w, h) => Err(format!(
            "geo_scene `last_dem_dims` ({w}x{h}) invalid (expected 0x0 or 1..={MAX_DEM_DIM} per axis)"
        )),
    }
}

fn validate_geo_state(geo: &GeoStudioState) -> Result<(), String> {
    let _ = preset_name_for_idx(geo.preset_idx)?;
    validate_elevation_scale(geo.elevation_scale)?;
    let _ = i64::try_from(geo.seed).map_err(|_| {
        format!(
            "geo_scene `seed` ({}) exceeds signed 64-bit JSON range",
            geo.seed
        )
    })?;
    validate_non_control_string(&geo.loaded_dem_name, "loaded_dem_name", MAX_NAME_BYTES)?;
    validate_dem_dims(geo.last_dem_dims)?;
    if geo.last_svg_bytes > MAX_SVG_BYTES {
        return Err(format!(
            "geo_scene `last_svg_bytes` ({}) exceeds limit {MAX_SVG_BYTES}",
            geo.last_svg_bytes
        ));
    }
    Ok(())
}

fn validate_bounds(bounds: &GeoSceneBounds, crs_label: &str) -> Result<(), String> {
    for (label, val) in [
        ("min_x", bounds.min_x),
        ("min_y", bounds.min_y),
        ("max_x", bounds.max_x),
        ("max_y", bounds.max_y),
    ] {
        if !val.is_finite() || val.abs() > MAX_BOUND_ABS {
            return Err(format!(
                "geo_scene bounds `{label}` ({val}) must be finite and within +/-{MAX_BOUND_ABS}"
            ));
        }
    }
    if !(bounds.min_x < bounds.max_x && bounds.min_y < bounds.max_y) {
        return Err(format!(
            "geo_scene bounds must satisfy min_x < max_x and min_y < max_y (got [{}, {}]..[{}, {}])",
            bounds.min_x, bounds.min_y, bounds.max_x, bounds.max_y
        ));
    }
    if !(bounds.max_x - bounds.min_x).is_finite() || !(bounds.max_y - bounds.min_y).is_finite() {
        return Err("geo_scene bounds extent overflows finite f64".into());
    }
    if crs_label.eq_ignore_ascii_case("EPSG:4326")
        && (bounds.min_x < -360.0
            || bounds.max_x > 360.0
            || bounds.min_y < -90.0
            || bounds.max_y > 90.0)
    {
        return Err(format!(
            "geo_scene EPSG:4326 bounds [{}, {}]..[{}, {}] exceed geographic limits",
            bounds.min_x, bounds.min_y, bounds.max_x, bounds.max_y
        ));
    }
    Ok(())
}

fn validate_contour_interval(interval: f64) -> Result<(), String> {
    if !interval.is_finite() || interval <= 0.0 || interval > MAX_CONTOUR_INTERVAL_M {
        return Err(format!(
            "geo_scene `contour_interval_m` ({interval}) must be finite and in (0, {MAX_CONTOUR_INTERVAL_M}]"
        ));
    }
    Ok(())
}

fn validate_layer_metadata(meta: &GeoLayerMetadata) -> Result<(), String> {
    validate_crs_label(&meta.crs_label)?;
    if let Some(bounds) = &meta.bounds {
        validate_bounds(bounds, &meta.crs_label)?;
    }
    if let Some(interval) = meta.contour_interval_m {
        validate_contour_interval(interval)?;
    }
    if meta.vector_layers.len() > MAX_VECTOR_LAYERS {
        return Err(format!(
            "geo_scene `vector_layers` count ({}) exceeds limit {MAX_VECTOR_LAYERS}",
            meta.vector_layers.len()
        ));
    }
    for (idx, layer) in meta.vector_layers.iter().enumerate() {
        validate_non_control_string(
            &layer.name,
            &format!("vector_layers[{idx}].name"),
            MAX_LAYER_NAME_BYTES,
        )?;
        validate_non_control_string(
            &layer.kind,
            &format!("vector_layers[{idx}].kind"),
            MAX_LAYER_NAME_BYTES,
        )?;
        if !ALLOWED_VECTOR_KINDS.contains(&layer.kind.as_str()) {
            return Err(format!(
                "geo_scene `vector_layers[{idx}].kind` (`{}`) is not a recognized overlay kind",
                layer.kind
            ));
        }
        if layer.feature_count > MAX_FEATURE_COUNT {
            return Err(format!(
                "geo_scene `vector_layers[{idx}].feature_count` ({}) exceeds limit {MAX_FEATURE_COUNT}",
                layer.feature_count
            ));
        }
    }
    Ok(())
}

fn layer_metadata_to_json_value(meta: &GeoLayerMetadata) -> Result<JsonValue, String> {
    validate_layer_metadata(meta)?;

    let bounds_val = match &meta.bounds {
        None => JsonValue::Null,
        Some(b) => {
            let mut obj = BTreeMap::new();
            obj.insert("min_x".to_owned(), JsonValue::Float(normalize_f64(b.min_x)));
            obj.insert("min_y".to_owned(), JsonValue::Float(normalize_f64(b.min_y)));
            obj.insert("max_x".to_owned(), JsonValue::Float(normalize_f64(b.max_x)));
            obj.insert("max_y".to_owned(), JsonValue::Float(normalize_f64(b.max_y)));
            JsonValue::Object(obj)
        }
    };

    let contour_val = match meta.contour_interval_m {
        None => JsonValue::Null,
        Some(iv) => JsonValue::Float(normalize_f64(iv)),
    };

    let mut export_obj = BTreeMap::new();
    export_obj.insert(
        "export_svg".to_owned(),
        JsonValue::Bool(meta.terrain_export.export_svg),
    );
    export_obj.insert(
        "export_png".to_owned(),
        JsonValue::Bool(meta.terrain_export.export_png),
    );
    export_obj.insert(
        "export_game_terrain".to_owned(),
        JsonValue::Bool(meta.terrain_export.export_game_terrain),
    );
    export_obj.insert(
        "include_contours".to_owned(),
        JsonValue::Bool(meta.terrain_export.include_contours),
    );
    export_obj.insert(
        "include_vector_overlays".to_owned(),
        JsonValue::Bool(meta.terrain_export.include_vector_overlays),
    );

    let mut layers_arr = Vec::with_capacity(meta.vector_layers.len());
    for layer in &meta.vector_layers {
        let mut obj = BTreeMap::new();
        obj.insert("name".to_owned(), JsonValue::String(layer.name.clone()));
        obj.insert("kind".to_owned(), JsonValue::String(layer.kind.clone()));
        obj.insert(
            "feature_count".to_owned(),
            JsonValue::Int(i64::try_from(layer.feature_count).map_err(|_| {
                format!(
                    "geo_scene `feature_count` ({}) overflows i64",
                    layer.feature_count
                )
            })?),
        );
        obj.insert("visible".to_owned(), JsonValue::Bool(layer.visible));
        layers_arr.push(JsonValue::Object(obj));
    }

    let mut root = BTreeMap::new();
    root.insert(
        "crs_label".to_owned(),
        JsonValue::String(meta.crs_label.clone()),
    );
    root.insert("bounds".to_owned(), bounds_val);
    root.insert("contour_interval_m".to_owned(), contour_val);
    root.insert("terrain_export".to_owned(), JsonValue::Object(export_obj));
    root.insert("vector_layers".to_owned(), JsonValue::Array(layers_arr));
    Ok(JsonValue::Object(root))
}

fn encode_layer_metadata_json(meta: &GeoLayerMetadata) -> Result<String, String> {
    let val = layer_metadata_to_json_value(meta)?;
    let encoded = to_json_canonical(&val)
        .map_err(|e| format!("failed to encode geo_scene layer metadata JSON: {e}"))?;
    if encoded.len() > MAX_PAYLOAD_BYTES {
        return Err(format!(
            "encoded geo_scene layer metadata ({} bytes) exceeds limit ({MAX_PAYLOAD_BYTES} bytes)",
            encoded.len()
        ));
    }
    Ok(encoded)
}

fn encode_geo_scene(
    geo: &GeoStudioState,
    meta: Option<&GeoLayerMetadata>,
) -> Result<String, String> {
    validate_geo_state(geo)?;
    let preset_name = preset_name_for_idx(geo.preset_idx)?;

    let mut interactive_obj = BTreeMap::new();
    interactive_obj.insert(
        "preset_idx".to_owned(),
        JsonValue::Int(i64::try_from(geo.preset_idx).map_err(|_| "preset_idx overflow")?),
    );
    interactive_obj.insert(
        "preset_name".to_owned(),
        JsonValue::String(preset_name.to_owned()),
    );
    interactive_obj.insert(
        "elevation_scale".to_owned(),
        JsonValue::Float(f64::from(geo.elevation_scale)),
    );
    interactive_obj.insert(
        "seed".to_owned(),
        JsonValue::Int(i64::try_from(geo.seed).map_err(|_| "seed overflow")?),
    );
    interactive_obj.insert(
        "loaded_dem_name".to_owned(),
        JsonValue::String(geo.loaded_dem_name.clone()),
    );
    interactive_obj.insert(
        "last_dem_dims".to_owned(),
        JsonValue::Array(vec![
            JsonValue::Int(
                i64::try_from(geo.last_dem_dims.0).map_err(|_| "last_dem_dims.0 overflow")?,
            ),
            JsonValue::Int(
                i64::try_from(geo.last_dem_dims.1).map_err(|_| "last_dem_dims.1 overflow")?,
            ),
        ]),
    );
    interactive_obj.insert(
        "last_svg_bytes".to_owned(),
        JsonValue::Int(i64::try_from(geo.last_svg_bytes).map_err(|_| "last_svg_bytes overflow")?),
    );

    let layer_val = match meta {
        Some(layer) => layer_metadata_to_json_value(layer)?,
        None => JsonValue::Null,
    };

    let mut root = BTreeMap::new();
    root.insert(
        "format".to_owned(),
        JsonValue::String(FORMAT_TAG.to_owned()),
    );
    root.insert(
        "version".to_owned(),
        JsonValue::Int(i64::try_from(FORMAT_VERSION).map_err(|_| "version overflow")?),
    );
    root.insert("interactive".to_owned(), JsonValue::Object(interactive_obj));
    root.insert("layer_metadata".to_owned(), layer_val);

    let encoded = to_json_canonical(&JsonValue::Object(root))
        .map_err(|e| format!("failed to encode geo_scene JSON: {e}"))?;
    if encoded.len() > MAX_PAYLOAD_BYTES {
        return Err(format!(
            "encoded geo_scene payload ({} bytes) exceeds limit ({MAX_PAYLOAD_BYTES} bytes)",
            encoded.len()
        ));
    }
    Ok(encoded)
}

fn require_exact_object<'a>(
    val: &'a JsonValue,
    expected_keys: &[&str],
    context: &str,
) -> Result<&'a BTreeMap<String, JsonValue>, String> {
    let map = val
        .as_object()
        .ok_or_else(|| format!("geo_scene `{context}` must be a JSON object"))?;
    for &key in expected_keys {
        if !map.contains_key(key) {
            return Err(format!(
                "geo_scene `{context}` missing required field `{key}`"
            ));
        }
    }
    for key in map.keys() {
        if !expected_keys.contains(&key.as_str()) {
            return Err(format!(
                "geo_scene `{context}` contains unknown field `{key}`"
            ));
        }
    }
    Ok(map)
}

fn require_strict_usize(
    map: &BTreeMap<String, JsonValue>,
    key: &str,
    max: usize,
) -> Result<usize, String> {
    let raw = map
        .get(key)
        .and_then(JsonValue::as_u64)
        .ok_or_else(|| format!("geo_scene field `{key}` must be a non-negative integer"))?;
    let val = usize::try_from(raw)
        .map_err(|_| format!("geo_scene field `{key}` value {raw} overflows usize"))?;
    if val > max {
        return Err(format!(
            "geo_scene field `{key}` value {val} exceeds limit {max}"
        ));
    }
    Ok(val)
}

fn require_strict_u64(map: &BTreeMap<String, JsonValue>, key: &str) -> Result<u64, String> {
    map.get(key)
        .and_then(JsonValue::as_u64)
        .ok_or_else(|| format!("geo_scene field `{key}` must be a non-negative integer"))
}

fn require_bool(map: &BTreeMap<String, JsonValue>, key: &str) -> Result<bool, String> {
    map.get(key)
        .and_then(JsonValue::as_bool)
        .ok_or_else(|| format!("geo_scene field `{key}` must be a boolean"))
}

fn require_finite_f64(map: &BTreeMap<String, JsonValue>, key: &str) -> Result<f64, String> {
    let raw = map
        .get(key)
        .and_then(JsonValue::as_f64)
        .ok_or_else(|| format!("geo_scene field `{key}` must be a finite number"))?;
    if !raw.is_finite() {
        return Err(format!("geo_scene field `{key}` must be finite"));
    }
    Ok(normalize_f64(raw))
}

fn require_string<'a>(
    map: &'a BTreeMap<String, JsonValue>,
    key: &str,
    max_bytes: usize,
) -> Result<&'a str, String> {
    let value = map
        .get(key)
        .and_then(JsonValue::as_str)
        .ok_or_else(|| format!("geo_scene field `{key}` must be a string"))?;
    validate_non_control_string(value, key, max_bytes)?;
    Ok(value)
}

fn parse_interactive(val: &JsonValue) -> Result<GeoStudioState, String> {
    let map = require_exact_object(val, INTERACTIVE_KEYS, "interactive")?;

    let preset_idx = require_strict_usize(map, "preset_idx", GEO_PRESET_NAMES.len() - 1)?;
    let expected_preset = preset_name_for_idx(preset_idx)?;
    let preset_name = require_string(map, "preset_name", MAX_NAME_BYTES)?;
    if preset_name != expected_preset {
        return Err(format!(
            "geo_scene `preset_name` (`{preset_name}`) does not match `preset_idx` {preset_idx} (`{expected_preset}`)"
        ));
    }

    let elev_raw = require_finite_f64(map, "elevation_scale")?;
    if !(f64::from(MIN_ELEVATION_SCALE)..=f64::from(MAX_ELEVATION_SCALE)).contains(&elev_raw) {
        return Err(format!(
            "geo_scene `elevation_scale` ({elev_raw}) out of bounds (expected {MIN_ELEVATION_SCALE}..={MAX_ELEVATION_SCALE})"
        ));
    }
    let elevation_scale = elev_raw as f32;
    validate_elevation_scale(elevation_scale)?;

    let seed = require_strict_u64(map, "seed")?;
    let loaded_dem_name = require_string(map, "loaded_dem_name", MAX_NAME_BYTES)?.to_owned();

    let dims_arr = map
        .get("last_dem_dims")
        .and_then(JsonValue::as_array)
        .ok_or("geo_scene `last_dem_dims` must be a 2-element integer array")?;
    if dims_arr.len() != 2 {
        return Err(format!(
            "geo_scene `last_dem_dims` expected 2 elements, got {}",
            dims_arr.len()
        ));
    }
    let dim_w_raw = dims_arr[0]
        .as_u64()
        .ok_or("geo_scene `last_dem_dims[0]` must be a non-negative integer")?;
    let dim_h_raw = dims_arr[1]
        .as_u64()
        .ok_or("geo_scene `last_dem_dims[1]` must be a non-negative integer")?;
    let dim_w = usize::try_from(dim_w_raw)
        .map_err(|_| format!("geo_scene `last_dem_dims[0]` ({dim_w_raw}) overflows usize"))?;
    let dim_h = usize::try_from(dim_h_raw)
        .map_err(|_| format!("geo_scene `last_dem_dims[1]` ({dim_h_raw}) overflows usize"))?;
    let last_dem_dims = (dim_w, dim_h);
    validate_dem_dims(last_dem_dims)?;

    let last_svg_bytes = require_strict_usize(map, "last_svg_bytes", MAX_SVG_BYTES)?;

    let geo = GeoStudioState {
        preset_idx,
        elevation_scale,
        seed,
        loaded_dem_name,
        last_dem_dims,
        last_svg_bytes,
    };
    validate_geo_state(&geo)?;
    Ok(geo)
}

fn parse_layer_metadata(val: &JsonValue) -> Result<GeoLayerMetadata, String> {
    let map = require_exact_object(val, LAYER_METADATA_KEYS, "layer_metadata")?;

    let crs_label = require_string(map, "crs_label", MAX_CRS_BYTES)?.to_owned();
    validate_crs_label(&crs_label)?;

    let bounds = match map
        .get("bounds")
        .ok_or("geo_scene `layer_metadata` missing `bounds`")?
    {
        JsonValue::Null => None,
        other => {
            let bmap = require_exact_object(other, BOUNDS_KEYS, "layer_metadata.bounds")?;
            let b = GeoSceneBounds {
                min_x: require_finite_f64(bmap, "min_x")?,
                min_y: require_finite_f64(bmap, "min_y")?,
                max_x: require_finite_f64(bmap, "max_x")?,
                max_y: require_finite_f64(bmap, "max_y")?,
            };
            validate_bounds(&b, &crs_label)?;
            Some(b)
        }
    };

    let contour_interval_m = match map
        .get("contour_interval_m")
        .ok_or("geo_scene `layer_metadata` missing `contour_interval_m`")?
    {
        JsonValue::Null => None,
        other => {
            let raw = other
                .as_f64()
                .ok_or("geo_scene `contour_interval_m` must be a finite number or null")?;
            let iv = normalize_f64(raw);
            validate_contour_interval(iv)?;
            Some(iv)
        }
    };

    let export_map = require_exact_object(
        map.get("terrain_export")
            .ok_or("geo_scene `layer_metadata` missing `terrain_export`")?,
        TERRAIN_EXPORT_KEYS,
        "layer_metadata.terrain_export",
    )?;
    let terrain_export = GeoTerrainExportFlags {
        export_svg: require_bool(export_map, "export_svg")?,
        export_png: require_bool(export_map, "export_png")?,
        export_game_terrain: require_bool(export_map, "export_game_terrain")?,
        include_contours: require_bool(export_map, "include_contours")?,
        include_vector_overlays: require_bool(export_map, "include_vector_overlays")?,
    };

    let layers_arr = map
        .get("vector_layers")
        .and_then(JsonValue::as_array)
        .ok_or("geo_scene `vector_layers` must be an array")?;
    if layers_arr.len() > MAX_VECTOR_LAYERS {
        return Err(format!(
            "geo_scene `vector_layers` count ({}) exceeds limit {MAX_VECTOR_LAYERS}",
            layers_arr.len()
        ));
    }
    let mut vector_layers = Vec::with_capacity(layers_arr.len());
    for (idx, item) in layers_arr.iter().enumerate() {
        let lmap = require_exact_object(
            item,
            VECTOR_LAYER_KEYS,
            &format!("layer_metadata.vector_layers[{idx}]"),
        )?;
        let name = require_string(lmap, "name", MAX_LAYER_NAME_BYTES)?.to_owned();
        let kind = require_string(lmap, "kind", MAX_LAYER_NAME_BYTES)?.to_owned();
        let feature_count = require_strict_usize(lmap, "feature_count", MAX_FEATURE_COUNT)?;
        let visible = require_bool(lmap, "visible")?;
        vector_layers.push(GeoVectorLayerMeta {
            name,
            kind,
            feature_count,
            visible,
        });
    }

    let meta = GeoLayerMetadata {
        crs_label,
        bounds,
        contour_interval_m,
        terrain_export,
        vector_layers,
    };
    validate_layer_metadata(&meta)?;
    Ok(meta)
}
