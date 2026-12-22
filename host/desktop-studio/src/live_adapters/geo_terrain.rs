//! Adapts imported terrain data to the geo terrain bridge.
//!
//! Both entry points, [`terrain_from_raster`] (the raster of an imported
//! dataset, e.g. `GeoRealDataset::raster`) and [`terrain_from_geotiff_path`],
//! produce an [`ImportedTerrain`]. [`geo_terrain_spec!`] turns that into the
//! bridge's `GeoTerrainSpec` with an explicit elevation grid.
//!
//! Nothing is resampled, reprojected or filled: the grid carries the source
//! raster's origin, cell size, CRS and raw band samples as they are. A raster
//! the bridge cannot represent that way (too large, rotated, non-square
//! pixels, NODATA holes, geographic CRS) is refused. This adapter writes no
//! files; the bridge refuses a non-metric projected CRS before it writes any.
//!
//! This module only uses public workspace APIs so it can be compiled
//! standalone (zero `crate::` imports), which is why the spec is built by a
//! macro that takes the bridge module's path from its caller.

#![allow(dead_code)]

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

/// Validated terrain grid taken unchanged from an imported raster.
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
#[allow(unused_macros)]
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
#[allow(unused_imports)]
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

/// Reads a GeoTIFF DEM, naming the asset after the file stem.
pub fn terrain_from_geotiff_path(path: &Path) -> Result<ImportedTerrain, GeoTerrainAdapterError> {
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
    let raster = GeoRaster::open(path).map_err(|e| Format(format!("{shown}: {e}")))?;
    let asset_name = asset_name_from_path(path)?;
    terrain_from_raster(&asset_name, &raster)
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
