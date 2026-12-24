//! Adapts imported terrain data to the geo terrain bridge.
//!
//! Both entry points, [`terrain_from_raster`] (the raster of an imported
//! dataset, e.g. `GeoRealDataset::raster`) and [`terrain_from_geotiff_path`],
//! produce an [`ImportedTerrain`]. [`geo_terrain_spec!`] turns that into the
//! bridge's `GeoTerrainSpec` with an explicit elevation grid.
//!
//! The grid carries the source
//! raster's origin, cell size, CRS and raw band samples as they are. A raster
//! the bridge cannot represent that way (too large, rotated, non-square
//! pixels, NODATA holes, geographic CRS) is refused. This adapter writes no
//! files. The bridge refuses a non-metric projected CRS before it writes any.
//! GeoTIFF paths check calibration before using raw elevations as metres.
//!
//! This module only uses public workspace APIs so it can be compiled
//! standalone (zero `crate::` imports), which is why the spec is built by a
//! macro that takes the bridge module's path from its caller.

use std::fmt;
use std::fs::File;
use std::io::Read as _;
use std::path::Path;

use gis_core::facade::GeoRaster;

// The limits below mirror the bridge's; the integration test keeps them equal.
/// Smallest grid edge the bridge accepts.
pub const MIN_GRID_DIM: usize = 2;
/// Largest grid edge the bridge accepts.
pub const MAX_GRID_DIM: usize = 256;
/// Smallest cell size the bridge accepts, in metres.
pub const MIN_CELL_SIZE_M: f64 = 1e-3;
/// Largest cell size the bridge accepts, in metres.
pub const MAX_CELL_SIZE_M: f64 = 100_000.0;
/// Largest elevation magnitude the bridge accepts, in metres.
pub const MAX_ABS_ELEVATION_M: f64 = 100_000.0;
/// Longest asset name the bridge accepts, in bytes.
pub const MAX_ASSET_NAME_LEN: usize = 64;
/// Longest CRS definition the bridge accepts, in bytes.
pub const MAX_CRS_LEN: usize = 128;

/// Largest drift of the north edge tolerated from non-square pixels, in metres.
const MAX_EDGE_DRIFT_M: f64 = 1e-6;
/// Default grid edge used for Geo Studio procedural presets when no DEM was imported.
#[allow(dead_code)]
pub const DEFAULT_PRESET_GRID_DIM: usize = 33;
/// Default Geo Studio `elevation_scale` value (1x relief from `generate_synthetic_dem_ascii`).
#[allow(dead_code)]
pub const DEFAULT_PRESET_ELEVATION_SCALE: f64 = 14.0;
/// Synthetic placement of the generator's local (0, 0) in the bridge's
/// projected frame. This anchor conveys no surveyed location.
#[allow(dead_code)]
const PRESET_CRS: &str = "EPSG:32610";
#[allow(dead_code)]
const PRESET_XLLCORNER_M: f64 = 595_600.0;
#[allow(dead_code)]
const PRESET_YLLCORNER_M: f64 = 5_181_050.0;
/// Binary magic header for serialized [`ImportedTerrain`] grids.
#[allow(dead_code)]
const GRID_MAGIC: &[u8; 8] = b"BSGEOG01";

/// Why imported terrain could not be adapted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GeoTerrainAdapterError {
    /// The asset name (given or derived from the file name) is unusable.
    Name(String),
    /// The file is missing or cannot be read.
    Io(String),
    /// The file is not a TIFF, or GDAL cannot decode it as a georeferenced raster.
    Format(String),
    /// The raster decodes but cannot be carried by the bridge unchanged.
    Raster(String),
}

impl fmt::Display for GeoTerrainAdapterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Name(m) => write!(f, "invalid terrain asset name: {m}"),
            Self::Io(m) => write!(f, "cannot read terrain source: {m}"),
            Self::Format(m) => write!(f, "unsupported terrain source: {m}"),
            Self::Raster(m) => write!(f, "unusable terrain raster: {m}"),
        }
    }
}

impl std::error::Error for GeoTerrainAdapterError {}

/// Terrain grid from an imported raster or a generated Geo Studio preset.
#[derive(Debug, Clone, PartialEq)]
pub struct ImportedTerrain {
    pub asset_name: String,
    /// `AUTH:CODE` when the raster's CRS has one, otherwise its WKT.
    pub crs: String,
    pub ncols: usize,
    pub nrows: usize,
    pub xllcorner: f64,
    pub yllcorner: f64,
    pub cellsize_m: f64,
    /// Row-major, north row first.
    pub elevations_m: Vec<f64>,
}

/// Builds a `GeoTerrainSpec` from an [`ImportedTerrain`].
///
/// The first argument is the path of the terrain bridge module at the call
/// site. The spec uses no vertical exaggeration, default hillshade and preview
/// size, and no transect; callers may change those fields afterwards.
macro_rules! geo_terrain_spec {
    ($($bridge:ident)::+, $terrain:expr) => {{
        let terrain = $terrain;
        $($bridge)::+::GeoTerrainSpec {
            asset_name: terrain.asset_name,
            crs: terrain.crs,
            source: $($bridge)::+::TerrainDemSource::ExplicitGrid {
                ncols: terrain.ncols,
                nrows: terrain.nrows,
                xllcorner: terrain.xllcorner,
                yllcorner: terrain.yllcorner,
                cellsize_m: terrain.cellsize_m,
                elevations_m: terrain.elevations_m,
            },
            vertical_exaggeration: 1.0,
            hillshade: ::gis_core::HillshadeParams::default(),
            transect: None,
            preview_width: $($bridge)::+::DEFAULT_PREVIEW_SIZE,
            preview_height: $($bridge)::+::DEFAULT_PREVIEW_SIZE,
            draw_transect_overlay: true,
        }
    }};
}
pub(crate) use geo_terrain_spec;

/// Adapts an already imported raster under the given asset name.
pub fn terrain_from_raster(
    asset_name: &str,
    raster: &GeoRaster,
) -> Result<ImportedTerrain, GeoTerrainAdapterError> {
    use GeoTerrainAdapterError::Raster;

    validate_asset_name(asset_name)?;
    let (ncols, nrows) = raster.dims();
    let range = MIN_GRID_DIM..=MAX_GRID_DIM;
    if !range.contains(&ncols) || !range.contains(&nrows) {
        return Err(Raster(format!(
            "grid {ncols}x{nrows} is outside {MIN_GRID_DIM}..={MAX_GRID_DIM} per axis"
        )));
    }
    if raster.crs().is_geographic {
        return Err(Raster(
            "geographic (degree) CRS; reproject the DEM to a projected metric CRS".to_owned(),
        ));
    }
    let crs = raster.crs_definition();
    if crs.trim().is_empty() || crs.len() > MAX_CRS_LEN || crs.chars().any(|c| c.is_control()) {
        return Err(Raster(format!(
            "CRS definition must be 1..={MAX_CRS_LEN} printable bytes; assign an EPSG code"
        )));
    }

    let dem = raster.to_dem_grid().map_err(|e| Raster(e.to_string()))?;
    let gt = raster.geo_transform();
    let drift = (gt[1] + gt[5]).abs() * nrows as f64;
    if drift.is_nan() || drift > MAX_EDGE_DRIFT_M {
        return Err(Raster(format!(
            "pixels are not square ({} x {}), so bounds would not be preserved",
            gt[1], -gt[5]
        )));
    }
    if !(MIN_CELL_SIZE_M..=MAX_CELL_SIZE_M).contains(&dem.cellsize)
        || !dem.xllcorner.is_finite()
        || !dem.yllcorner.is_finite()
    {
        return Err(Raster(format!(
            "origin ({}, {}) or cell size {} is out of range",
            dem.xllcorner, dem.yllcorner, dem.cellsize
        )));
    }
    for row in 0..nrows {
        for col in 0..ncols {
            let z = raster
                .elev_at(col, row)
                .ok_or_else(|| Raster(format!("NODATA or non-finite cell at ({col}, {row})")))?;
            if z.abs() > MAX_ABS_ELEVATION_M {
                return Err(Raster(format!(
                    "elevation {z} m at ({col}, {row}) exceeds +/-{MAX_ABS_ELEVATION_M} m"
                )));
            }
        }
    }

    Ok(ImportedTerrain {
        asset_name: asset_name.to_owned(),
        crs: crs.to_owned(),
        ncols,
        nrows,
        xllcorner: dem.xllcorner,
        yllcorner: dem.yllcorner,
        cellsize_m: dem.cellsize,
        elevations_m: dem.data,
    })
}

/// Unit spellings for an unconverted metre band. An absent label keeps
/// the historical assumption and is reported separately from a declaration.
pub(crate) fn is_metre_unit(unit: &str) -> bool {
    matches!(
        unit.trim().to_ascii_lowercase().as_str(),
        "m" | "metre" | "metres" | "meter" | "meters"
    )
}

/// Inspect the actual source band before any warp can drop its metadata.
/// The raw and calibrated ranges are diagnostic only. The GIS view masks
/// raw NODATA before applying scale and offset and never converts units.
pub(crate) fn raw_elevation_band(
    path: &Path,
) -> Result<(GeoRaster, Option<String>), GeoTerrainAdapterError> {
    let view = GeoRaster::open_calibrated(path)
        .map_err(|e| GeoTerrainAdapterError::Format(format!("{}: {e}", path.display())))?;
    let band = view.calibration();
    let unit = band.unit_type().map(str::trim);
    if band.is_calibrated() || unit.is_some_and(|u| !is_metre_unit(u)) {
        let range = |values: Option<(f64, f64)>| {
            values.map_or_else(
                || "no valid samples".to_owned(),
                |(lo, hi)| format!("{lo}..{hi}"),
            )
        };
        return Err(GeoTerrainAdapterError::Raster(format!(
            "unsupported elevation calibration for {} ({}). Raw terrain requires metres. \
             raw={} calibrated={} unit={} scale={} offset={}. No vertical conversion applied.",
            path.display(),
            view.raw_raster().crs_definition(),
            range(view.raw_raster().min_max_elevation()),
            range(view.min_max_value()),
            unit.unwrap_or("unspecified").escape_default(),
            band.effective_scale(),
            band.effective_offset(),
        )));
    }
    let unit = unit.map(str::to_owned);
    Ok((view.into_raw_raster(), unit))
}

/// Reads a GeoTIFF DEM, naming the asset after the file stem.
pub fn terrain_from_geotiff_path(path: &Path) -> Result<ImportedTerrain, GeoTerrainAdapterError> {
    terrain_from_geotiff_with_unit(path).map(|(grid, _)| grid)
}

pub(crate) fn terrain_from_geotiff_with_unit(
    path: &Path,
) -> Result<(ImportedTerrain, Option<String>), GeoTerrainAdapterError> {
    use GeoTerrainAdapterError::{Format, Io};

    let shown = path.display();
    let meta = std::fs::metadata(path).map_err(|e| Io(format!("{shown}: {e}")))?;
    if !meta.is_file() {
        return Err(Io(format!("{shown} is not a regular file")));
    }
    let mut magic = Vec::with_capacity(4);
    File::open(path)
        .and_then(|file| file.take(4).read_to_end(&mut magic))
        .map_err(|e| Io(format!("{shown}: {e}")))?;
    // Classic TIFF and BigTIFF, little- and big-endian.
    if !matches!(magic.as_slice(), b"II*\0" | b"MM\0*" | b"II+\0" | b"MM\0+") {
        return Err(Format(format!("{shown} is empty or not a TIFF file")));
    }
    let (raster, unit) = raw_elevation_band(path)?;
    let asset_name = asset_name_from_path(path)?;
    Ok((terrain_from_raster(&asset_name, &raster)?, unit))
}

/// Derives an asset name from a file stem the way the importer names datasets.
fn asset_name_from_path(path: &Path) -> Result<String, GeoTerrainAdapterError> {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let mapped: String = stem
        .chars()
        .filter_map(|c| match c {
            c if c.is_ascii_alphanumeric() || c == '_' || c == '-' => Some(c),
            c if c.is_whitespace() || c == '.' => Some('_'),
            _ => None,
        })
        .take(MAX_ASSET_NAME_LEN)
        .collect();
    let name = mapped.trim_matches('_').to_owned();
    validate_asset_name(&name)?;
    Ok(name)
}

fn validate_asset_name(name: &str) -> Result<(), GeoTerrainAdapterError> {
    let upper = name.to_ascii_uppercase();
    let reserved = matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || matches!(
            upper.as_bytes(),
            [b'C', b'O', b'M', b'1'..=b'9'] | [b'L', b'P', b'T', b'1'..=b'9']
        );
    let safe = !name.is_empty()
        && name.len() <= MAX_ASSET_NAME_LEN
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if safe && !reserved {
        Ok(())
    } else {
        Err(GeoTerrainAdapterError::Name(format!(
            "'{name}' must be 1..={MAX_ASSET_NAME_LEN} bytes of [A-Za-z0-9_-], not start with '-' and not be a reserved device name"
        )))
    }
}

/// Validated Geo Studio preset parameters used by `geo_live_terrain` when no
/// real terrain has been imported yet.
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq)]
pub struct PresetTerrain {
    pub asset_name: String,
    pub preset_name: String,
    pub elevation_scale: f64,
    pub seed: u64,
    pub ncols: usize,
    pub nrows: usize,
}

/// Validates Geo Studio preset inputs before generating a synthetic DEM grid.
#[allow(dead_code)]
pub fn validate_preset_terrain(preset: &PresetTerrain) -> Result<(), GeoTerrainAdapterError> {
    validate_asset_name(&preset.asset_name)?;
    let preset_norm = preset.preset_name.trim().to_ascii_lowercase();
    if !matches!(
        preset_norm.as_str(),
        "alpine_ridge" | "volcanic_caldera" | "river_canyon"
    ) {
        return Err(GeoTerrainAdapterError::Raster(format!(
            "unknown Geo Studio terrain preset '{}'",
            preset.preset_name
        )));
    }
    let range = MIN_GRID_DIM..=MAX_GRID_DIM;
    if !range.contains(&preset.ncols) || !range.contains(&preset.nrows) {
        return Err(GeoTerrainAdapterError::Raster(format!(
            "preset grid {}x{} is outside {MIN_GRID_DIM}..={MAX_GRID_DIM} per axis",
            preset.ncols, preset.nrows
        )));
    }
    if preset.ncols != preset.nrows {
        return Err(GeoTerrainAdapterError::Raster(format!(
            "preset grid {}x{} must be square",
            preset.ncols, preset.nrows
        )));
    }
    if !preset.elevation_scale.is_finite() || preset.elevation_scale <= 0.0 {
        return Err(GeoTerrainAdapterError::Raster(format!(
            "preset elevation_scale {} must be finite and positive",
            preset.elevation_scale
        )));
    }
    Ok(())
}

/// Builds a validated [`ImportedTerrain`] from Geo Studio's synthetic DEM
/// generator (`live_link::generate_synthetic_dem_ascii`) so every preset
/// (`alpine_ridge`, `volcanic_caldera`, `river_canyon`) feeds its actual Studio
/// terrain shape through `TerrainDemSource::ExplicitGrid`.
/// The synthetic projected origin preserves the published placement. Keep
/// the generated horizontal spacing even when the relief is exaggerated.
#[allow(dead_code)]
pub fn terrain_from_preset(
    preset: &PresetTerrain,
) -> Result<ImportedTerrain, GeoTerrainAdapterError> {
    use GeoTerrainAdapterError::Raster;

    validate_preset_terrain(preset)?;
    let ascii =
        live_link::generate_synthetic_dem_ascii(&preset.preset_name, preset.ncols, preset.seed)
            .map_err(Raster)?;
    let dem = gis_core::DemGrid::from_ascii_grid(&ascii).map_err(Raster)?;
    if dem.ncols != preset.ncols || dem.nrows != preset.nrows {
        return Err(Raster(format!(
            "generated preset grid {}x{} did not match requested {}x{}",
            dem.ncols, dem.nrows, preset.ncols, preset.nrows
        )));
    }

    let mut min_z = f64::INFINITY;
    for &z in &dem.data {
        if !z.is_finite() || (z - dem.nodata).abs() < 1e-9 {
            return Err(Raster(
                "generated preset contains NODATA or non-finite cell".to_owned(),
            ));
        }
        min_z = min_z.min(z);
    }

    let scale = preset.elevation_scale / DEFAULT_PRESET_ELEVATION_SCALE;
    let elevations_m: Vec<f64> = if (scale - 1.0).abs() <= f64::EPSILON {
        dem.data
    } else {
        dem.data
            .into_iter()
            .map(|z| min_z + (z - min_z) * scale)
            .collect()
    };

    for &z in &elevations_m {
        if !z.is_finite() || z.abs() > MAX_ABS_ELEVATION_M {
            return Err(Raster(format!(
                "preset elevation {z} m exceeds +/-{MAX_ABS_ELEVATION_M} m"
            )));
        }
    }

    Ok(ImportedTerrain {
        asset_name: preset.asset_name.clone(),
        crs: PRESET_CRS.to_owned(),
        ncols: dem.ncols,
        nrows: dem.nrows,
        xllcorner: PRESET_XLLCORNER_M,
        yllcorner: PRESET_YLLCORNER_M,
        cellsize_m: dem.cellsize,
        elevations_m,
    })
}

/// Encodes an [`ImportedTerrain`] bit-exact into little-endian bytes for
/// in-session caching inside `AssetDb`.
#[allow(dead_code)]
pub fn encode_imported_terrain_grid(terrain: &ImportedTerrain) -> Vec<u8> {
    let name_bytes = terrain.asset_name.as_bytes();
    let crs_bytes = terrain.crs.as_bytes();
    let cap = GRID_MAGIC.len()
        + 4
        + name_bytes.len()
        + 4
        + crs_bytes.len()
        + 4
        + 4
        + 8 * 3
        + terrain.elevations_m.len() * 8;
    let mut out = Vec::with_capacity(cap);
    out.extend_from_slice(GRID_MAGIC);
    out.extend_from_slice(&(name_bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(name_bytes);
    out.extend_from_slice(&(crs_bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(crs_bytes);
    out.extend_from_slice(&(terrain.ncols as u32).to_le_bytes());
    out.extend_from_slice(&(terrain.nrows as u32).to_le_bytes());
    out.extend_from_slice(&terrain.xllcorner.to_le_bytes());
    out.extend_from_slice(&terrain.yllcorner.to_le_bytes());
    out.extend_from_slice(&terrain.cellsize_m.to_le_bytes());
    for &z in &terrain.elevations_m {
        out.extend_from_slice(&z.to_le_bytes());
    }
    out
}

/// Decodes and fail-closed validates an [`ImportedTerrain`] previously written
/// by [`encode_imported_terrain_grid`].
#[allow(dead_code)]
pub fn decode_imported_terrain_grid(
    bytes: &[u8],
) -> Result<ImportedTerrain, GeoTerrainAdapterError> {
    use GeoTerrainAdapterError::{Format, Raster};

    let mut rest = bytes
        .strip_prefix(GRID_MAGIC.as_slice())
        .ok_or_else(|| Format("cached imported terrain has bad header".to_owned()))?;

    let take_u32 = |buf: &mut &[u8]| -> Result<u32, GeoTerrainAdapterError> {
        let (head, tail) = buf
            .split_at_checked(4)
            .ok_or_else(|| Format("cached imported terrain is truncated".to_owned()))?;
        *buf = tail;
        Ok(u32::from_le_bytes(head.try_into().unwrap()))
    };
    let take_f64 = |buf: &mut &[u8]| -> Result<f64, GeoTerrainAdapterError> {
        let (head, tail) = buf
            .split_at_checked(8)
            .ok_or_else(|| Format("cached imported terrain is truncated".to_owned()))?;
        *buf = tail;
        Ok(f64::from_le_bytes(head.try_into().unwrap()))
    };
    let take_str = |buf: &mut &[u8], max_len: usize| -> Result<String, GeoTerrainAdapterError> {
        let len = take_u32(buf)? as usize;
        if len > max_len {
            return Err(Format(
                "cached imported terrain string exceeds limit".to_owned(),
            ));
        }
        let (head, tail) = buf
            .split_at_checked(len)
            .ok_or_else(|| Format("cached imported terrain is truncated".to_owned()))?;
        *buf = tail;
        std::str::from_utf8(head)
            .map(str::to_owned)
            .map_err(|e| Format(format!("cached imported terrain is not UTF-8: {e}")))
    };

    let asset_name = take_str(&mut rest, MAX_ASSET_NAME_LEN)?;
    validate_asset_name(&asset_name)?;
    let crs = take_str(&mut rest, MAX_CRS_LEN)?;
    if crs.trim().is_empty() || crs.chars().any(|c| c.is_control()) {
        return Err(Raster(format!(
            "CRS definition must be 1..={MAX_CRS_LEN} printable bytes"
        )));
    }

    let ncols = take_u32(&mut rest)? as usize;
    let nrows = take_u32(&mut rest)? as usize;
    let range = MIN_GRID_DIM..=MAX_GRID_DIM;
    if !range.contains(&ncols) || !range.contains(&nrows) {
        return Err(Raster(format!(
            "grid {ncols}x{nrows} is outside {MIN_GRID_DIM}..={MAX_GRID_DIM} per axis"
        )));
    }
    let xllcorner = take_f64(&mut rest)?;
    let yllcorner = take_f64(&mut rest)?;
    let cellsize_m = take_f64(&mut rest)?;
    if !(MIN_CELL_SIZE_M..=MAX_CELL_SIZE_M).contains(&cellsize_m)
        || !xllcorner.is_finite()
        || !yllcorner.is_finite()
    {
        return Err(Raster(format!(
            "origin ({xllcorner}, {yllcorner}) or cell size {cellsize_m} is out of range"
        )));
    }

    let count = ncols
        .checked_mul(nrows)
        .ok_or_else(|| Raster("grid cell count overflow".to_owned()))?;
    if rest.len() != count.saturating_mul(8) {
        return Err(Format(
            "cached imported terrain sample count does not match dimensions".to_owned(),
        ));
    }
    let mut elevations_m = Vec::with_capacity(count);
    for _ in 0..count {
        let z = take_f64(&mut rest)?;
        if !z.is_finite() || z.abs() > MAX_ABS_ELEVATION_M {
            return Err(Raster(format!(
                "elevation {z} m is non-finite or exceeds +/-{MAX_ABS_ELEVATION_M} m"
            )));
        }
        elevations_m.push(z);
    }

    Ok(ImportedTerrain {
        asset_name,
        crs,
        ncols,
        nrows,
        xllcorner,
        yllcorner,
        cellsize_m,
        elevations_m,
    })
}
