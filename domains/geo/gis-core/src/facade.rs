//! Unified Broadsword GIS facade over native GDAL/OGR and PROJ (`Node 3.24`).
//!
//! Exposes high-level, idiomatic Rust types backed by [`crate::gdal_native`] and
//! [`crate::proj_native`]:
//! - [`GeoRaster`] for GeoTIFF / GDAL raster DEM loading, elevation/slope queries,
//!   reprojection (`GDALWarp`), export, and [`DemGrid`] interop.
//! - [`CalibratedGeoRaster`] and [`BandCalibration`] for opt-in GDAL band scale/offset/unit
//!   calibration without mutating raw [`GeoRaster`] samples, plus [`WayProfile`] /
//!   [`WayProfileSample`] for opt-in OSM way profiling.
//! - [`TiledGeoRaster`] for bounded-memory windowed, bounds, overview, and tiled streaming
//!   reads with [`StreamingRasterStats`].
//! - [`GeoVector`] for GeoJSON, GeoPackage (`.gpkg`), OpenStreetMap (`.osm`/`.pbf`),
//!   and other OGR vector formats with structured geometries and tag/property maps.
//! - [`CrsTransform`] for owned PROJ 9 coordinate and bounding-box transformations.

use core::fmt;
use std::collections::BTreeMap;
use std::path::Path;

use foundation::vec::{DVec2, DVec3};

use crate::gdal_native::{
    GdalDataType, GdalNativeError, GdalOpenFlags, GdalRuntime, GdalSpatialRef, OgrGeometry2D,
    RasterSpec,
};
use crate::proj::LonLat;
use crate::proj_native::{
    OwnedProjTransform, ProjContext, ProjDirection, ProjGeodesic, ProjNativeError,
};
use crate::raster::DemGrid;

mod tiled_raster;
mod vector_export;
mod way_profile;

pub use tiled_raster::{PixelWindow, RasterTile, StreamingRasterStats, TiledGeoRaster};
pub use way_profile::{WayProfile, WayProfileSample};

/// Unified error type for the Broadsword GIS facade.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GisError {
    Gdal(GdalNativeError),
    Proj(ProjNativeError),
    InvalidInput(String),
    Io(String),
}

impl fmt::Display for GisError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Gdal(err) => write!(f, "{err}"),
            Self::Proj(err) => write!(f, "{err}"),
            Self::InvalidInput(msg) => write!(f, "invalid GIS input: {msg}"),
            Self::Io(msg) => write!(f, "GIS I/O error: {msg}"),
        }
    }
}

impl std::error::Error for GisError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Gdal(err) => Some(err),
            Self::Proj(err) => Some(err),
            Self::InvalidInput(_) | Self::Io(_) => None,
        }
    }
}

impl From<GdalNativeError> for GisError {
    fn from(err: GdalNativeError) -> Self {
        Self::Gdal(err)
    }
}

impl From<ProjNativeError> for GisError {
    fn from(err: ProjNativeError) -> Self {
        Self::Proj(err)
    }
}

/// Axis-aligned 2D bounding box in a dataset's CRS units (degrees or meters).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GeoBounds {
    pub min_x: f64,
    pub min_y: f64,
    pub max_x: f64,
    pub max_y: f64,
}

impl GeoBounds {
    pub const fn new(min_x: f64, min_y: f64, max_x: f64, max_y: f64) -> Self {
        Self {
            min_x,
            min_y,
            max_x,
            max_y,
        }
    }

    pub fn from_point(x: f64, y: f64) -> Self {
        Self {
            min_x: x,
            min_y: y,
            max_x: x,
            max_y: y,
        }
    }

    pub fn width(&self) -> f64 {
        (self.max_x - self.min_x).max(0.0)
    }

    pub fn height(&self) -> f64 {
        (self.max_y - self.min_y).max(0.0)
    }

    pub fn center(&self) -> (f64, f64) {
        (
            0.5 * (self.min_x + self.max_x),
            0.5 * (self.min_y + self.max_y),
        )
    }

    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.min_x && x <= self.max_x && y >= self.min_y && y <= self.max_y
    }

    pub fn expand_point(&mut self, x: f64, y: f64) {
        if x < self.min_x {
            self.min_x = x;
        }
        if x > self.max_x {
            self.max_x = x;
        }
        if y < self.min_y {
            self.min_y = y;
        }
        if y > self.max_y {
            self.max_y = y;
        }
    }

    pub fn union(&self, other: Self) -> Self {
        Self {
            min_x: self.min_x.min(other.min_x),
            min_y: self.min_y.min(other.min_y),
            max_x: self.max_x.max(other.max_x),
            max_y: self.max_y.max(other.max_y),
        }
    }
}

/// Spatial reference metadata resolved via GDAL/OSR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrsInfo {
    /// Canonical authority code when available, e.g. `"EPSG:32610"` or `"EPSG:4326"`.
    pub code: Option<String>,
    /// Full WKT definition exported by GDAL/OSR.
    pub wkt: String,
    /// `true` if geographic (lon/lat degrees), `false` if projected (linear units).
    pub is_geographic: bool,
}

impl CrsInfo {
    /// Builds [`CrsInfo`] from a live [`GdalSpatialRef`].
    pub fn from_gdal_srs(srs: &GdalSpatialRef) -> Result<Self, GisError> {
        let wkt = srs.to_wkt()?;
        let code = srs
            .authority_pair()
            .map(|(auth, num)| format!("{auth}:{num}"));
        let is_geographic = srs.is_geographic() && !srs.is_projected();
        Ok(Self {
            code,
            wkt,
            is_geographic,
        })
    }

    /// Parses any CRS user input (`"EPSG:32610"`, WKT, PROJ string) via GDAL/OSR.
    pub fn from_definition(crs_definition: &str) -> Result<Self, GisError> {
        let rt = GdalRuntime::global()?;
        let srs = rt.srs_from_user_input(crs_definition)?;
        Self::from_gdal_srs(&srs)
    }

    /// Returns a CRS definition string suitable for [`CrsTransform::new`].
    ///
    /// Prefers canonical `AUTH:CODE` (e.g. `"EPSG:32610"`) when known, otherwise WKT.
    pub fn definition(&self) -> &str {
        self.code.as_deref().unwrap_or(self.wkt.as_str())
    }

    /// Returns the numeric EPSG code if this CRS carries an `"EPSG:..."` identifier.
    pub fn epsg(&self) -> Option<i32> {
        let code = self.code.as_deref()?;
        let num = code
            .strip_prefix("EPSG:")
            .or_else(|| code.strip_prefix("epsg:"))?;
        num.parse::<i32>().ok()
    }
}

/// Owned PROJ 9 coordinate transformation normalized to traditional GIS `(x/lon, y/lat)` order.
pub struct CrsTransform {
    source_crs: String,
    target_crs: String,
    inner: OwnedProjTransform,
}

impl CrsTransform {
    /// Creates a PROJ coordinate transformation from `source_crs` to `target_crs`.
    ///
    /// Accepts EPSG codes (`"EPSG:4326"`, `"EPSG:32610"`), WKT strings, or PROJ definitions.
    pub fn new(source_crs: &str, target_crs: &str) -> Result<Self, GisError> {
        let inner = OwnedProjTransform::new(source_crs, target_crs)?;
        Ok(Self {
            source_crs: source_crs.to_string(),
            target_crs: target_crs.to_string(),
            inner,
        })
    }

    pub fn source_crs(&self) -> &str {
        &self.source_crs
    }

    pub fn target_crs(&self) -> &str {
        &self.target_crs
    }

    /// Forward-transforms a 2D point `(x, y)` from `source_crs` to `target_crs`.
    pub fn forward(&self, x: f64, y: f64) -> Result<(f64, f64), GisError> {
        Ok(self.inner.transform_2d(x, y, ProjDirection::Forward)?)
    }

    /// Alias for [`Self::forward`].
    pub fn transform_point(&self, x: f64, y: f64) -> Result<(f64, f64), GisError> {
        self.forward(x, y)
    }

    /// Inverse-transforms a 2D point `(x, y)` from `target_crs` back to `source_crs`.
    pub fn inverse(&self, x: f64, y: f64) -> Result<(f64, f64), GisError> {
        Ok(self.inner.transform_2d(x, y, ProjDirection::Inverse)?)
    }

    /// Alias for [`Self::inverse`].
    pub fn inverse_point(&self, x: f64, y: f64) -> Result<(f64, f64), GisError> {
        self.inverse(x, y)
    }

    /// Forward-transforms a geographic [`LonLat`] point.
    pub fn forward_lonlat(&self, p: LonLat) -> Result<(f64, f64), GisError> {
        Ok(self.inner.forward_lonlat(p)?)
    }

    /// Inverse-transforms `(x, y)` back into a geographic [`LonLat`] point.
    pub fn inverse_to_lonlat(&self, x: f64, y: f64) -> Result<LonLat, GisError> {
        Ok(self.inner.inverse_to_lonlat(x, y)?)
    }

    /// Forward-transforms a 3D [`DVec3`] coordinate.
    pub fn forward_3d(&self, p: DVec3) -> Result<DVec3, GisError> {
        Ok(self.inner.transform_3d(p, ProjDirection::Forward)?)
    }

    /// Inverse-transforms a 3D [`DVec3`] coordinate.
    pub fn inverse_3d(&self, p: DVec3) -> Result<DVec3, GisError> {
        Ok(self.inner.transform_3d(p, ProjDirection::Inverse)?)
    }

    /// Batch forward-transforms a slice of `(x, y)` coordinates.
    pub fn forward_batch(&self, points: &[(f64, f64)]) -> Result<Vec<(f64, f64)>, GisError> {
        Ok(self.inner.transform_batch(points, ProjDirection::Forward)?)
    }

    /// Batch inverse-transforms a slice of `(x, y)` coordinates.
    pub fn inverse_batch(&self, points: &[(f64, f64)]) -> Result<Vec<(f64, f64)>, GisError> {
        Ok(self.inner.transform_batch(points, ProjDirection::Inverse)?)
    }

    /// Zero-copy in-place forward transform of `DVec2` points.
    pub fn forward_dvec2_in_place(&self, points: &mut [DVec2]) -> Result<(), GisError> {
        Ok(self
            .inner
            .transform_dvec2_batch(points, ProjDirection::Forward)?)
    }

    /// Zero-copy in-place inverse transform of `DVec2` points.
    pub fn inverse_dvec2_in_place(&self, points: &mut [DVec2]) -> Result<(), GisError> {
        Ok(self
            .inner
            .transform_dvec2_batch(points, ProjDirection::Inverse)?)
    }

    /// Forward-transforms a [`GeoBounds`] box, densifying edges to account for projection curvature.
    pub fn forward_bounds(&self, bounds: GeoBounds) -> Result<GeoBounds, GisError> {
        self.transform_bounds_dir(bounds, ProjDirection::Forward)
    }

    /// Alias for [`Self::forward_bounds`].
    pub fn transform_bounds(&self, bounds: GeoBounds) -> Result<GeoBounds, GisError> {
        self.forward_bounds(bounds)
    }

    /// Convenience helper accepting raw `(min_x, min_y, max_x, max_y)` bounds.
    pub fn transform_bounds_tuple(
        &self,
        min_x: f64,
        min_y: f64,
        max_x: f64,
        max_y: f64,
    ) -> Result<GeoBounds, GisError> {
        self.forward_bounds(GeoBounds::new(min_x, min_y, max_x, max_y))
    }

    /// Inverse-transforms a [`GeoBounds`] box, densifying edges to account for projection curvature.
    pub fn inverse_bounds(&self, bounds: GeoBounds) -> Result<GeoBounds, GisError> {
        self.transform_bounds_dir(bounds, ProjDirection::Inverse)
    }

    fn transform_bounds_dir(
        &self,
        bounds: GeoBounds,
        direction: ProjDirection,
    ) -> Result<GeoBounds, GisError> {
        if !bounds.min_x.is_finite()
            || !bounds.min_y.is_finite()
            || !bounds.max_x.is_finite()
            || !bounds.max_y.is_finite()
        {
            return Err(GisError::InvalidInput(
                "bounds coordinates must be finite".into(),
            ));
        }
        const STEPS: usize = 8;
        let mut samples = Vec::with_capacity((STEPS + 1) * 4);
        for i in 0..=STEPS {
            let t = i as f64 / STEPS as f64;
            let x = bounds.min_x + t * (bounds.max_x - bounds.min_x);
            let y = bounds.min_y + t * (bounds.max_y - bounds.min_y);
            samples.push((x, bounds.min_y));
            samples.push((x, bounds.max_y));
            samples.push((bounds.min_x, y));
            samples.push((bounds.max_x, y));
        }
        let transformed = self.inner.transform_batch(&samples, direction)?;
        let mut out: Option<GeoBounds> = None;
        for (x, y) in transformed {
            match &mut out {
                Some(b) => b.expand_point(x, y),
                None => out = Some(GeoBounds::from_point(x, y)),
            }
        }
        out.ok_or_else(|| GisError::InvalidInput("empty transformed bounds".into()))
    }

    /// Computes WGS84 ellipsoidal geodesic distance and azimuths via native PROJ (`proj_geod`).
    pub fn geodesic_wgs84(a: LonLat, b: LonLat) -> Result<ProjGeodesic, GisError> {
        let ctx = ProjContext::new()?;
        Ok(ctx.geodesic_wgs84(a, b)?)
    }
}

/// Georeferenced single-band raster elevation/scalar grid loaded via native GDAL.
#[derive(Debug, Clone, PartialEq)]
pub struct GeoRaster {
    width: usize,
    height: usize,
    geo_transform: [f64; 6],
    crs: CrsInfo,
    nodata: Option<f64>,
    source_data_type: GdalDataType,
    /// Row-major top-to-bottom (`row = 0` is top edge of the raster).
    values: Vec<f64>,
}

impl GeoRaster {
    /// Opens band 1 of a GDAL-supported raster file (e.g. GeoTIFF DEM).
    pub fn open(path: &Path) -> Result<Self, GisError> {
        Self::open_band(path, 1)
    }

    /// Opens a specific 1-based band of a GDAL-supported raster file.
    pub fn open_band(path: &Path, band_index: i32) -> Result<Self, GisError> {
        let (raster, _) = Self::open_band_inner(path, band_index, false)?;
        Ok(raster)
    }

    /// Opens band 1 of a GDAL-supported raster file as an opt-in [`CalibratedGeoRaster`].
    ///
    /// Raw samples on [`CalibratedGeoRaster::raw_raster`] remain untouched while calibrated queries
    /// apply GDAL band `scale` and `offset` once after checking NODATA in raw pixel space.
    pub fn open_calibrated(path: &Path) -> Result<CalibratedGeoRaster, GisError> {
        CalibratedGeoRaster::open(path)
    }

    /// Opens a specific 1-based band as an opt-in [`CalibratedGeoRaster`].
    pub fn open_band_calibrated(
        path: &Path,
        band_index: i32,
    ) -> Result<CalibratedGeoRaster, GisError> {
        CalibratedGeoRaster::open_band(path, band_index)
    }

    /// Wraps this raw [`GeoRaster`] in an opt-in [`CalibratedGeoRaster`] view using `calibration`.
    pub fn with_calibration(
        self,
        calibration: BandCalibration,
    ) -> Result<CalibratedGeoRaster, GisError> {
        CalibratedGeoRaster::from_raw(self, calibration)
    }

    fn open_band_inner(
        path: &Path,
        band_index: i32,
        read_calibration: bool,
    ) -> Result<(Self, Option<BandCalibration>), GisError> {
        if !path.is_file() {
            return Err(GisError::Io(format!(
                "raster file does not exist: {}",
                path.display()
            )));
        }
        let rt = GdalRuntime::global()?;
        let ds = rt.open(path, GdalOpenFlags::RASTER_READONLY)?;
        let (w_i32, h_i32) = ds.raster_size();
        if w_i32 <= 0 || h_i32 <= 0 {
            return Err(GisError::InvalidInput(format!(
                "raster {} has invalid dimensions {w_i32}x{h_i32}",
                path.display()
            )));
        }
        let geo_transform = ds.geo_transform()?;
        let det = geo_transform[1] * geo_transform[5] - geo_transform[2] * geo_transform[4];
        if !det.is_finite() || det.abs() < 1e-18 {
            return Err(GisError::InvalidInput(format!(
                "raster {} has singular geotransform {geo_transform:?}",
                path.display()
            )));
        }
        let crs = match ds.spatial_ref() {
            Some(srs) => CrsInfo::from_gdal_srs(&srs)?,
            None => {
                let wkt = ds.projection_wkt();
                if wkt.is_empty() {
                    return Err(GisError::InvalidInput(format!(
                        "raster {} has no spatial reference / CRS",
                        path.display()
                    )));
                }
                let srs = rt.srs_from_wkt(&wkt)?;
                CrsInfo::from_gdal_srs(&srs)?
            }
        };

        let band = ds.band(band_index)?;
        let source_data_type = band.data_type();
        let nodata = band.nodata_value();
        let calibration = if read_calibration {
            let scale = band.scale()?;
            let offset = band.offset()?;
            let unit_type = band.unit_type()?;
            Some(BandCalibration::new(scale, offset, unit_type)?)
        } else {
            None
        };
        let values = band.read_f64(0, 0, w_i32, h_i32, w_i32, h_i32)?;

        Ok((
            Self {
                width: w_i32 as usize,
                height: h_i32 as usize,
                geo_transform,
                crs,
                nodata,
                source_data_type,
                values,
            },
            calibration,
        ))
    }

    /// Constructs a [`GeoRaster`] in memory from an existing [`DemGrid`] and CRS definition.
    pub fn from_dem_grid(dem: &DemGrid, crs_definition: &str) -> Result<Self, GisError> {
        let expected = dem
            .ncols
            .checked_mul(dem.nrows)
            .ok_or_else(|| GisError::InvalidInput("DEM dimensions overflow".into()))?;
        if expected == 0 || dem.data.len() != expected {
            return Err(GisError::InvalidInput(format!(
                "DEM data length {} does not match {}x{}",
                dem.data.len(),
                dem.ncols,
                dem.nrows
            )));
        }
        if !dem.cellsize.is_finite() || dem.cellsize <= 0.0 {
            return Err(GisError::InvalidInput(
                "DEM cellsize must be finite and positive".into(),
            ));
        }
        let crs = CrsInfo::from_definition(crs_definition)?;
        let geo_transform = [
            dem.xllcorner,
            dem.cellsize,
            0.0,
            dem.yllcorner + (dem.nrows as f64) * dem.cellsize,
            0.0,
            -dem.cellsize,
        ];
        Ok(Self {
            width: dem.ncols,
            height: dem.nrows,
            geo_transform,
            crs,
            nodata: Some(dem.nodata),
            source_data_type: GdalDataType::Float64,
            values: dem.data.clone(),
        })
    }

    /// Reprojects a raster file to `target_crs` via native `GDALWarp` and loads the result.
    pub fn reproject_file(
        src_path: &Path,
        dst_path: &Path,
        target_crs: &str,
        pixel_size: Option<f64>,
    ) -> Result<Self, GisError> {
        if !src_path.is_file() {
            return Err(GisError::Io(format!(
                "source raster does not exist: {}",
                src_path.display()
            )));
        }
        let rt = GdalRuntime::global()?;
        let ds_src = rt.open(src_path, GdalOpenFlags::RASTER_READONLY)?;
        let src_nodata = ds_src.band(1)?.nodata_value();

        let mut args: Vec<String> = vec![
            "-t_srs".into(),
            target_crs.to_string(),
            "-r".into(),
            "bilinear".into(),
            "-of".into(),
            "GTiff".into(),
        ];
        if let Some(px) = pixel_size {
            if !px.is_finite() || px <= 0.0 {
                return Err(GisError::InvalidInput(
                    "target pixel_size must be finite and positive".into(),
                ));
            }
            args.push("-tr".into());
            args.push(px.to_string());
            args.push(px.to_string());
        }
        if let Some(nd) = src_nodata
            && nd.is_finite()
        {
            args.push("-srcnodata".into());
            args.push(nd.to_string());
            args.push("-dstnodata".into());
            args.push(nd.to_string());
        }
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let warped = ds_src.warp_to_file(dst_path, &arg_refs)?;
        warped.close()?;
        ds_src.close()?;
        Self::open(dst_path)
    }

    /// Writes this raster as a Float32 GeoTIFF with CRS, geotransform, and NODATA tags via GDAL.
    pub fn write_geotiff(&self, path: &Path) -> Result<(), GisError> {
        let w = i32::try_from(self.width)
            .map_err(|_| GisError::InvalidInput("raster width exceeds i32".into()))?;
        let h = i32::try_from(self.height)
            .map_err(|_| GisError::InvalidInput("raster height exceeds i32".into()))?;
        let rt = GdalRuntime::global()?;
        let mut ds = rt.create_raster(
            "GTiff",
            path,
            RasterSpec {
                width: w,
                height: h,
                bands: 1,
                data_type: GdalDataType::Float32,
            },
            &["COMPRESS=DEFLATE", "PREDICTOR=3"],
        )?;
        let srs = rt.srs_from_user_input(self.crs.definition())?;
        ds.set_spatial_ref(&srs)?;
        ds.set_geo_transform(&self.geo_transform)?;
        {
            let mut band = ds.band(1)?;
            if let Some(nd) = self.nodata {
                band.set_nodata_value(nd)?;
            }
            let f32_vals: Vec<f32> = self.values.iter().map(|&v| v as f32).collect();
            band.write_f32(0, 0, w, h, &f32_vals)?;
        }
        ds.flush_cache()?;
        ds.close()?;
        Ok(())
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
    }

    /// Returns `(width, height)` in pixels.
    pub fn dims(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    pub fn geo_transform(&self) -> [f64; 6] {
        self.geo_transform
    }

    /// Returns `(pixel_width, pixel_height_abs)` in CRS units.
    pub fn pixel_size(&self) -> (f64, f64) {
        let px_w = self.geo_transform[1].hypot(self.geo_transform[4]);
        let px_h = self.geo_transform[2].hypot(self.geo_transform[5]);
        (px_w, px_h)
    }

    pub fn crs(&self) -> &CrsInfo {
        &self.crs
    }

    pub fn crs_wkt(&self) -> &str {
        &self.crs.wkt
    }

    pub fn crs_code(&self) -> Option<&str> {
        self.crs.code.as_deref()
    }

    pub fn crs_definition(&self) -> &str {
        self.crs.definition()
    }

    pub fn nodata(&self) -> Option<f64> {
        self.nodata
    }

    pub fn source_data_type(&self) -> GdalDataType {
        self.source_data_type
    }

    /// Row-major elevation values (`row = 0` is the northernmost/top row).
    pub fn values(&self) -> &[f64] {
        &self.values
    }

    /// Maps pixel-edge coordinates `(px_col, px_row)` to raster CRS coordinates `(x, y)`.
    pub fn pixel_to_crs(&self, px_col: f64, px_row: f64) -> (f64, f64) {
        let gt = self.geo_transform;
        let x = gt[0] + px_col * gt[1] + px_row * gt[2];
        let y = gt[3] + px_col * gt[4] + px_row * gt[5];
        (x, y)
    }

    /// Returns the CRS coordinates `(x, y)` of cell `(col, row)` center.
    pub fn cell_center(&self, col: usize, row: usize) -> (f64, f64) {
        self.pixel_to_crs(col as f64 + 0.5, row as f64 + 0.5)
    }

    /// Returns the axis-aligned bounding box of the raster in its native CRS.
    pub fn bounds(&self) -> GeoBounds {
        let w = self.width as f64;
        let h = self.height as f64;
        let corners = [
            self.pixel_to_crs(0.0, 0.0),
            self.pixel_to_crs(w, 0.0),
            self.pixel_to_crs(0.0, h),
            self.pixel_to_crs(w, h),
        ];
        let mut b = GeoBounds::from_point(corners[0].0, corners[0].1);
        for &(x, y) in &corners[1..] {
            b.expand_point(x, y);
        }
        b
    }

    /// Returns the raster bounding box transformed to WGS84 (`EPSG:4326`) via PROJ.
    pub fn bounds_wgs84(&self) -> Result<GeoBounds, GisError> {
        let native = self.bounds();
        if self.crs.epsg() == Some(4326) {
            return Ok(native);
        }
        let xf = CrsTransform::new(self.crs.definition(), "EPSG:4326")?;
        xf.forward_bounds(native)
    }

    /// Returns the valid elevation at `(col, row)`, or `None` if out of bounds, non-finite, or NODATA.
    pub fn elev_at(&self, col: usize, row: usize) -> Option<f64> {
        if col >= self.width || row >= self.height {
            return None;
        }
        let v = *self
            .values
            .get(row.checked_mul(self.width)?.checked_add(col)?)?;
        if !v.is_finite() || self.is_nodata(v) {
            None
        } else {
            Some(v)
        }
    }

    /// Alias for [`Self::elev_at`].
    pub fn value_at(&self, col: usize, row: usize) -> Option<f64> {
        self.elev_at(col, row)
    }

    /// Returns `(min_elevation, max_elevation)` over all valid (non-NODATA, finite) cells.
    pub fn min_max_elevation(&self) -> Option<(f64, f64)> {
        let mut min_v = f64::INFINITY;
        let mut max_v = f64::NEG_INFINITY;
        let mut any = false;
        for &v in &self.values {
            if !v.is_finite() || self.is_nodata(v) {
                continue;
            }
            min_v = min_v.min(v);
            max_v = max_v.max(v);
            any = true;
        }
        any.then_some((min_v, max_v))
    }

    /// Bilinear elevation query at `(x, y)` in the raster's native CRS.
    ///
    /// Returns `None` outside the raster footprint or if any contributing neighbor is NODATA.
    pub fn sample_bilinear(&self, x: f64, y: f64) -> Option<f64> {
        let (c0, r0, c1, r1, tx, ty) = self.bilinear_stencil(x, y)?;

        let z00 = self.elev_at(c0, r0)?;
        let z10 = self.elev_at(c1, r0)?;
        let z01 = self.elev_at(c0, r1)?;
        let z11 = self.elev_at(c1, r1)?;

        let top = z00 * (1.0 - tx) + z10 * tx;
        let bot = z01 * (1.0 - tx) + z11 * tx;
        let z = top * (1.0 - ty) + bot * ty;
        z.is_finite().then_some(z)
    }

    fn bilinear_stencil(&self, x: f64, y: f64) -> Option<(usize, usize, usize, usize, f64, f64)> {
        if self.width == 0 || self.height == 0 || !x.is_finite() || !y.is_finite() {
            return None;
        }
        let gt = self.geo_transform;
        let det = gt[1] * gt[5] - gt[2] * gt[4];
        if !det.is_finite() || det.abs() < 1e-18 {
            return None;
        }
        let dx = x - gt[0];
        let dy = y - gt[3];
        let px_x = (dx * gt[5] - dy * gt[2]) / det;
        let px_y = (gt[1] * dy - gt[4] * dx) / det;
        let w_f = self.width as f64;
        let h_f = self.height as f64;
        if !px_x.is_finite()
            || !px_y.is_finite()
            || px_x < -1e-9
            || px_x > w_f + 1e-9
            || px_y < -1e-9
            || px_y > h_f + 1e-9
        {
            return None;
        }

        let snap_axis = |px: f64, limit: usize| -> f64 {
            let f = px - 0.5;
            let nearest = f.round();
            if nearest >= 0.0 && nearest < limit as f64 && (f - nearest).abs() < 1e-12 {
                nearest
            } else {
                f
            }
        };
        let fx = snap_axis(px_x.clamp(0.0, w_f), self.width);
        let fy = snap_axis(px_y.clamp(0.0, h_f), self.height);

        let c0 = fx.floor().clamp(0.0, (self.width - 1) as f64) as usize;
        let r0 = fy.floor().clamp(0.0, (self.height - 1) as f64) as usize;
        let tx = (fx - c0 as f64).clamp(0.0, 1.0);
        let ty = (fy - r0 as f64).clamp(0.0, 1.0);

        let c1 = if tx == 0.0 {
            c0
        } else {
            (c0 + 1).min(self.width - 1)
        };
        let r1 = if ty == 0.0 {
            r0
        } else {
            (r0 + 1).min(self.height - 1)
        };

        Some((c0, r0, c1, r1, tx, ty))
    }

    /// Bilinear elevation query at WGS84 `(lon_deg, lat_deg)`, reprojecting via PROJ if needed.
    pub fn sample_wgs84(&self, lon_deg: f64, lat_deg: f64) -> Result<Option<f64>, GisError> {
        if self.crs.epsg() == Some(4326) {
            return Ok(self.sample_bilinear(lon_deg, lat_deg));
        }
        let xf = CrsTransform::new("EPSG:4326", self.crs.definition())?;
        let (x, y) = xf.forward(lon_deg, lat_deg)?;
        Ok(self.sample_bilinear(x, y))
    }

    /// Finite-difference `(slope_rad, aspect_rad)` around `(x, y)` in raster CRS units.
    pub fn slope_aspect_rad(&self, x: f64, y: f64) -> Option<(f64, f64)> {
        let (px_w, px_h) = self.pixel_size();
        let hx = 0.25 * px_w;
        let hy = 0.25 * px_h;
        if hx <= 0.0 || hy <= 0.0 {
            return None;
        }
        let zx1 = self.sample_bilinear(x + hx, y)?;
        let zx0 = self.sample_bilinear(x - hx, y)?;
        let zy1 = self.sample_bilinear(x, y + hy)?;
        let zy0 = self.sample_bilinear(x, y - hy)?;
        let dz_dx = (zx1 - zx0) / (2.0 * hx);
        let dz_dy = (zy1 - zy0) / (2.0 * hy);
        if !dz_dx.is_finite() || !dz_dy.is_finite() {
            return None;
        }
        let slope = dz_dx.hypot(dz_dy).atan();
        let aspect = (-dz_dx).atan2(-dz_dy).rem_euclid(std::f64::consts::TAU);
        Some((slope, aspect))
    }

    /// Converts a north-up, square-pixel [`GeoRaster`] into a [`DemGrid`].
    pub fn to_dem_grid(&self) -> Result<DemGrid, GisError> {
        let gt = self.geo_transform;
        if gt[2].abs() > 1e-12 || gt[4].abs() > 1e-12 {
            return Err(GisError::InvalidInput(
                "rotated geotransforms cannot be represented directly in DemGrid".into(),
            ));
        }
        let px_w = gt[1];
        let px_h = gt[5];
        if px_w <= 0.0 || px_h >= 0.0 {
            return Err(GisError::InvalidInput(format!(
                "DemGrid requires north-up positive px_w and negative px_h (got {px_w}, {px_h})"
            )));
        }
        let cellsize = if ((px_w + px_h) / px_w).abs() < 1e-4 {
            px_w
        } else {
            return Err(GisError::InvalidInput(format!(
                "DemGrid requires square pixels (got px_w={px_w}, px_h={px_h})"
            )));
        };
        let nodata = self.nodata.unwrap_or(-9999.0);
        let xllcorner = gt[0];
        let yllcorner = gt[3] + (self.height as f64) * px_h;
        Ok(DemGrid {
            ncols: self.width,
            nrows: self.height,
            xllcorner,
            yllcorner,
            cellsize,
            nodata,
            data: self.values.clone(),
        })
    }

    fn is_nodata(&self, value: f64) -> bool {
        let Some(nd) = self.nodata else {
            return false;
        };
        if nd.is_nan() {
            return value.is_nan();
        }
        // Account for Float32 rounding when raster bands store f32 nodata values.
        let tol = (nd.abs() * 1e-6).max(1e-9);
        (value - nd).abs() <= tol
    }
}

/// Owned GDAL raster band linear calibration metadata (`calibrated = raw * scale + offset`).
///
/// Distinguishes absent band metadata (`None`) from explicit values (`Some(...)`), including
/// explicit identity metadata such as `scale = Some(1.0)` or `offset = Some(0.0)`. Calibrated
/// values remain in the band's declared [`Self::unit_type`] without automatic unit conversion.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct BandCalibration {
    /// Explicit GDAL band scale factor (`GDALGetRasterScale`), or `None` when absent.
    pub scale: Option<f64>,
    /// Explicit GDAL band offset (`GDALGetRasterOffset`), or `None` when absent.
    pub offset: Option<f64>,
    /// Explicit GDAL band unit label (`GDALGetRasterUnitType`), or `None` when absent/empty.
    pub unit_type: Option<String>,
}

impl BandCalibration {
    /// Constructs and validates owned band calibration metadata.
    ///
    /// Empty `unit_type` strings are normalized to `None`. Rejects non-finite `scale` or
    /// `offset` with [`GisError::InvalidInput`].
    pub fn new(
        scale: Option<f64>,
        offset: Option<f64>,
        unit_type: Option<String>,
    ) -> Result<Self, GisError> {
        let cal = Self {
            scale,
            offset,
            unit_type: unit_type.filter(|s| !s.is_empty()),
        };
        cal.validate()?;
        Ok(cal)
    }

    /// Validates that any explicit `scale` or `offset` is finite.
    pub fn validate(&self) -> Result<(), GisError> {
        if let Some(scale) = self.scale
            && !scale.is_finite()
        {
            return Err(GisError::InvalidInput(format!(
                "band calibration scale must be finite, got {scale}"
            )));
        }
        if let Some(offset) = self.offset
            && !offset.is_finite()
        {
            return Err(GisError::InvalidInput(format!(
                "band calibration offset must be finite, got {offset}"
            )));
        }
        Ok(())
    }

    /// Explicit GDAL band scale factor, or `None` when absent in band metadata.
    pub fn scale(&self) -> Option<f64> {
        self.scale
    }

    /// Explicit GDAL band offset, or `None` when absent in band metadata.
    pub fn offset(&self) -> Option<f64> {
        self.offset
    }

    /// Explicit GDAL band unit label, or `None` when absent or empty.
    pub fn unit_type(&self) -> Option<&str> {
        self.unit_type.as_deref().filter(|s| !s.is_empty())
    }

    /// Effective linear scale factor, defaulting to `1.0` when absent.
    pub fn effective_scale(&self) -> f64 {
        self.scale.unwrap_or(1.0)
    }

    /// Effective linear offset, defaulting to `0.0` when absent.
    pub fn effective_offset(&self) -> f64 {
        self.offset.unwrap_or(0.0)
    }

    /// Returns `true` if `scale` was explicitly present in band metadata.
    pub fn has_explicit_scale(&self) -> bool {
        self.scale.is_some()
    }

    /// Returns `true` if `offset` was explicitly present in band metadata.
    pub fn has_explicit_offset(&self) -> bool {
        self.offset.is_some()
    }

    /// Returns `true` if a non-empty `unit_type` was explicitly present in band metadata.
    pub fn has_explicit_unit_type(&self) -> bool {
        self.unit_type().is_some()
    }

    /// Returns `true` if either `scale` or `offset` was explicitly present in band metadata,
    /// even when equal to `1.0` or `0.0`.
    pub fn has_explicit_calibration(&self) -> bool {
        self.scale.is_some() || self.offset.is_some()
    }

    /// Returns `true` if any of `scale`, `offset`, or `unit_type` was explicitly present.
    pub fn has_explicit_metadata(&self) -> bool {
        self.has_explicit_calibration() || self.has_explicit_unit_type()
    }

    /// Returns `true` when the effective linear calibration differs from the identity transform
    /// (`effective_scale() != 1.0 || effective_offset() != 0.0`).
    pub fn is_calibrated(&self) -> bool {
        self.effective_scale() != 1.0 || self.effective_offset() != 0.0
    }

    /// Applies `raw_value * effective_scale() + effective_offset()` once, returning `None` if
    /// inputs, parameters, or the resulting calibrated value are non-finite.
    pub fn apply(&self, raw_value: f64) -> Option<f64> {
        if !raw_value.is_finite() {
            return None;
        }
        let scale = self.effective_scale();
        let offset = self.effective_offset();
        if !scale.is_finite() || !offset.is_finite() {
            return None;
        }
        let calibrated = raw_value * scale + offset;
        calibrated.is_finite().then_some(calibrated)
    }

    /// Checked variant of [`Self::apply`] that returns [`GisError::InvalidInput`] on non-finite
    /// parameters, raw inputs, or overflowed calibrated outputs.
    pub fn try_apply(&self, raw_value: f64) -> Result<f64, GisError> {
        self.validate()?;
        if !raw_value.is_finite() {
            return Err(GisError::InvalidInput(format!(
                "raw raster sample must be finite, got {raw_value}"
            )));
        }
        let scale = self.effective_scale();
        let offset = self.effective_offset();
        let calibrated = raw_value * scale + offset;
        if !calibrated.is_finite() {
            return Err(GisError::InvalidInput(format!(
                "calibrated raster sample is non-finite ({calibrated}) for raw={raw_value}, scale={scale}, offset={offset}"
            )));
        }
        Ok(calibrated)
    }
}

/// Opt-in calibrated view over a [`GeoRaster`] applying GDAL band scale and offset metadata.
///
/// The underlying [`GeoRaster`] keeps untouched raw pixel values so samples are never
/// double-scaled and remain directly inspectable via [`Self::raw_raster`]. NODATA is always
/// evaluated in raw pixel space before applying `raw * scale + offset` once. All calibrated
/// values are returned in the band's declared [`Self::unit_type`] without unit conversion.
#[derive(Debug, Clone, PartialEq)]
pub struct CalibratedGeoRaster {
    raw: GeoRaster,
    calibration: BandCalibration,
}

impl CalibratedGeoRaster {
    /// Opens band 1 of a GDAL-supported raster file together with its band calibration metadata.
    pub fn open(path: &Path) -> Result<Self, GisError> {
        Self::open_band(path, 1)
    }

    /// Opens a specific 1-based band of a GDAL-supported raster file together with its band
    /// calibration metadata.
    ///
    /// Rejects non-finite band `scale` or `offset` metadata with [`GisError::InvalidInput`].
    pub fn open_band(path: &Path, band_index: i32) -> Result<Self, GisError> {
        let (raw, calibration) = GeoRaster::open_band_inner(path, band_index, true)?;
        let calibration = calibration.unwrap_or_default();
        Ok(Self { raw, calibration })
    }

    /// Constructs a calibrated view from an existing raw [`GeoRaster`] and [`BandCalibration`].
    ///
    /// Rejects non-finite `scale` or `offset` with [`GisError::InvalidInput`].
    pub fn from_raw(raw: GeoRaster, calibration: BandCalibration) -> Result<Self, GisError> {
        let calibration =
            BandCalibration::new(calibration.scale, calibration.offset, calibration.unit_type)?;
        Ok(Self { raw, calibration })
    }

    /// Returns the untouched underlying raw [`GeoRaster`].
    pub fn raw_raster(&self) -> &GeoRaster {
        &self.raw
    }

    /// Consumes this calibrated view and returns the untouched underlying raw [`GeoRaster`].
    pub fn into_raw_raster(self) -> GeoRaster {
        self.raw
    }

    /// Returns the owned band calibration metadata (scale, offset, unit type).
    pub fn calibration(&self) -> &BandCalibration {
        &self.calibration
    }

    /// Returns the band's declared unit label (`GDALGetRasterUnitType`), if present.
    pub fn unit_type(&self) -> Option<&str> {
        self.calibration.unit_type()
    }

    pub fn width(&self) -> usize {
        self.raw.width()
    }

    pub fn height(&self) -> usize {
        self.raw.height()
    }

    /// Returns `(width, height)` in pixels.
    pub fn dims(&self) -> (usize, usize) {
        self.raw.dims()
    }

    pub fn geo_transform(&self) -> [f64; 6] {
        self.raw.geo_transform()
    }

    /// Returns `(pixel_width, pixel_height_abs)` in CRS units.
    pub fn pixel_size(&self) -> (f64, f64) {
        self.raw.pixel_size()
    }

    pub fn crs(&self) -> &CrsInfo {
        self.raw.crs()
    }

    pub fn crs_wkt(&self) -> &str {
        self.raw.crs_wkt()
    }

    pub fn crs_code(&self) -> Option<&str> {
        self.raw.crs_code()
    }

    pub fn crs_definition(&self) -> &str {
        self.raw.crs_definition()
    }

    /// Returns the band's raw NODATA sentinel (evaluated in raw pixel space before calibration).
    pub fn raw_nodata(&self) -> Option<f64> {
        self.raw.nodata()
    }

    pub fn source_data_type(&self) -> GdalDataType {
        self.raw.source_data_type()
    }

    /// Maps pixel-edge coordinates `(px_col, px_row)` to raster CRS coordinates `(x, y)`.
    pub fn pixel_to_crs(&self, px_col: f64, px_row: f64) -> (f64, f64) {
        self.raw.pixel_to_crs(px_col, px_row)
    }

    /// Returns the CRS coordinates `(x, y)` of cell `(col, row)` center.
    pub fn cell_center(&self, col: usize, row: usize) -> (f64, f64) {
        self.raw.cell_center(col, row)
    }

    /// Returns the axis-aligned bounding box of the raster in its native CRS.
    pub fn bounds(&self) -> GeoBounds {
        self.raw.bounds()
    }

    /// Returns the raster bounding box transformed to WGS84 (`EPSG:4326`) via PROJ.
    pub fn bounds_wgs84(&self) -> Result<GeoBounds, GisError> {
        self.raw.bounds_wgs84()
    }

    /// Returns the calibrated valid value at `(col, row)` in the band's declared units.
    ///
    /// Checks bounds, finiteness, and source-data-type-aware NODATA in raw pixel space before
    /// applying `raw * scale + offset` once. Returns `None` if out of bounds, raw NODATA, or if
    /// the raw or calibrated value is non-finite.
    pub fn value_at(&self, col: usize, row: usize) -> Option<f64> {
        let raw = self.raw_valid_at(col, row)?;
        self.calibration.apply(raw)
    }

    /// Alias for [`Self::value_at`].
    pub fn elev_at(&self, col: usize, row: usize) -> Option<f64> {
        self.value_at(col, row)
    }

    /// Returns `(min_value, max_value)` in calibrated band units (`min <= max`, including for
    /// negative scales) over all cells that are valid in raw space and finite after calibration.
    pub fn min_max_value(&self) -> Option<(f64, f64)> {
        let mut min_v = f64::INFINITY;
        let mut max_v = f64::NEG_INFINITY;
        let mut any = false;
        for &raw in &self.raw.values {
            if !raw.is_finite() || self.is_raw_nodata(raw) {
                continue;
            }
            let Some(v) = self.calibration.apply(raw) else {
                continue;
            };
            min_v = min_v.min(v);
            max_v = max_v.max(v);
            any = true;
        }
        any.then_some((min_v, max_v))
    }

    /// Alias for [`Self::min_max_value`].
    pub fn min_max_elevation(&self) -> Option<(f64, f64)> {
        self.min_max_value()
    }

    /// Bilinear calibrated query at `(x, y)` in the raster's native CRS.
    ///
    /// Interpolates calibrated valid cells and returns `None` outside the raster footprint or if
    /// any contributing neighbor is raw NODATA or produces a non-finite calibrated value.
    pub fn sample_bilinear(&self, x: f64, y: f64) -> Option<f64> {
        let (c0, r0, c1, r1, tx, ty) = self.raw.bilinear_stencil(x, y)?;

        let z00 = self.value_at(c0, r0)?;
        let z10 = self.value_at(c1, r0)?;
        let z01 = self.value_at(c0, r1)?;
        let z11 = self.value_at(c1, r1)?;

        let top = z00 * (1.0 - tx) + z10 * tx;
        let bot = z01 * (1.0 - tx) + z11 * tx;
        let z = top * (1.0 - ty) + bot * ty;
        z.is_finite().then_some(z)
    }

    /// Bilinear calibrated query at WGS84 `(lon_deg, lat_deg)`, reprojecting via PROJ if needed.
    pub fn sample_wgs84(&self, lon_deg: f64, lat_deg: f64) -> Result<Option<f64>, GisError> {
        if self.raw.crs.epsg() == Some(4326) {
            return Ok(self.sample_bilinear(lon_deg, lat_deg));
        }
        let xf = CrsTransform::new("EPSG:4326", self.raw.crs.definition())?;
        let (x, y) = xf.forward(lon_deg, lat_deg)?;
        Ok(self.sample_bilinear(x, y))
    }

    fn raw_valid_at(&self, col: usize, row: usize) -> Option<f64> {
        if col >= self.raw.width || row >= self.raw.height {
            return None;
        }
        let v = *self
            .raw
            .values
            .get(row.checked_mul(self.raw.width)?.checked_add(col)?)?;
        if !v.is_finite() || self.is_raw_nodata(v) {
            None
        } else {
            Some(v)
        }
    }

    fn is_raw_nodata(&self, value: f64) -> bool {
        let Some(nd) = self.raw.nodata else {
            return false;
        };
        if nd.is_nan() {
            return value.is_nan();
        }
        if !nd.is_finite() {
            return value == nd;
        }
        match self.raw.source_data_type {
            GdalDataType::UInt8
            | GdalDataType::Int8
            | GdalDataType::UInt16
            | GdalDataType::Int16
            | GdalDataType::UInt32
            | GdalDataType::Int32
            | GdalDataType::Float64
            | GdalDataType::Unknown => value == nd,
            GdalDataType::Float32 => {
                if value == nd {
                    return true;
                }
                let nd_f32 = nd as f32;
                if !nd_f32.is_finite() || (nd != 0.0 && nd_f32 == 0.0) {
                    return false;
                }
                value == f64::from(nd_f32)
            }
        }
    }
}

/// A 2D coordinate ring (`(x, y)` vertices).
pub type GeoRing = Vec<(f64, f64)>;

/// Exterior ring plus optional interior hole rings of a 2D polygon.
pub type GeoPolygonRings = (GeoRing, Vec<GeoRing>);

/// 2D vector geometry extracted from an OGR feature.
#[derive(Debug, Clone, PartialEq)]
pub enum GeoGeometry {
    Point((f64, f64)),
    LineString(GeoRing),
    Polygon {
        exterior: GeoRing,
        interiors: Vec<GeoRing>,
    },
    MultiPoint(GeoRing),
    MultiLineString(Vec<GeoRing>),
    MultiPolygon(Vec<GeoPolygonRings>),
}

impl GeoGeometry {
    fn from_ogr(ogr: OgrGeometry2D) -> Self {
        match ogr {
            OgrGeometry2D::Point(p) => Self::Point(p),
            OgrGeometry2D::LineString(pts) => Self::LineString(pts),
            OgrGeometry2D::Polygon {
                exterior,
                interiors,
            } => Self::Polygon {
                exterior,
                interiors,
            },
            OgrGeometry2D::MultiPoint(pts) => Self::MultiPoint(pts),
            OgrGeometry2D::MultiLineString(lines) => Self::MultiLineString(lines),
            OgrGeometry2D::MultiPolygon(polys) => Self::MultiPolygon(polys),
        }
    }

    /// Computes the axis-aligned bounding box of this geometry.
    pub fn bounds(&self) -> Option<GeoBounds> {
        let mut out: Option<GeoBounds> = None;
        let mut push = |x: f64, y: f64| match &mut out {
            Some(b) => b.expand_point(x, y),
            None => out = Some(GeoBounds::from_point(x, y)),
        };
        match self {
            Self::Point((x, y)) => push(*x, *y),
            Self::LineString(pts) | Self::MultiPoint(pts) => {
                for &(x, y) in pts {
                    push(x, y);
                }
            }
            Self::Polygon {
                exterior,
                interiors,
            } => {
                for &(x, y) in exterior {
                    push(x, y);
                }
                for ring in interiors {
                    for &(x, y) in ring {
                        push(x, y);
                    }
                }
            }
            Self::MultiLineString(lines) => {
                for line in lines {
                    for &(x, y) in line {
                        push(x, y);
                    }
                }
            }
            Self::MultiPolygon(polys) => {
                for (ext, ints) in polys {
                    for &(x, y) in ext {
                        push(x, y);
                    }
                    for ring in ints {
                        for &(x, y) in ring {
                            push(x, y);
                        }
                    }
                }
            }
        }
        out
    }

    /// Reprojects every vertex in this geometry using `transform`.
    pub fn reproject(&self, transform: &CrsTransform) -> Result<Self, GisError> {
        Ok(match self {
            Self::Point((x, y)) => Self::Point(transform.forward(*x, *y)?),
            Self::LineString(pts) => Self::LineString(transform.forward_batch(pts)?),
            Self::Polygon {
                exterior,
                interiors,
            } => {
                let ext = transform.forward_batch(exterior)?;
                let mut ints = Vec::with_capacity(interiors.len());
                for ring in interiors {
                    ints.push(transform.forward_batch(ring)?);
                }
                Self::Polygon {
                    exterior: ext,
                    interiors: ints,
                }
            }
            Self::MultiPoint(pts) => Self::MultiPoint(transform.forward_batch(pts)?),
            Self::MultiLineString(lines) => {
                let mut out = Vec::with_capacity(lines.len());
                for line in lines {
                    out.push(transform.forward_batch(line)?);
                }
                Self::MultiLineString(out)
            }
            Self::MultiPolygon(polys) => {
                let mut out = Vec::with_capacity(polys.len());
                for (ext, ints) in polys {
                    let new_ext = transform.forward_batch(ext)?;
                    let mut new_ints = Vec::with_capacity(ints.len());
                    for ring in ints {
                        new_ints.push(transform.forward_batch(ring)?);
                    }
                    out.push((new_ext, new_ints));
                }
                Self::MultiPolygon(out)
            }
        })
    }
}

/// A vector feature with geometry and key-value attribute/tag properties.
#[derive(Debug, Clone, PartialEq)]
pub struct GeoFeature {
    pub fid: i64,
    pub geometry: GeoGeometry,
    pub properties: BTreeMap<String, String>,
}

impl GeoFeature {
    pub fn property(&self, key: &str) -> Option<&str> {
        self.properties.get(key).map(String::as_str)
    }

    pub fn name(&self) -> Option<&str> {
        self.property("name")
    }

    pub fn highway(&self) -> Option<&str> {
        self.property("highway")
    }

    pub fn waterway(&self) -> Option<&str> {
        self.property("waterway")
    }

    pub fn building(&self) -> Option<&str> {
        self.property("building")
    }

    pub fn natural(&self) -> Option<&str> {
        self.property("natural")
    }

    pub fn bounds(&self) -> Option<GeoBounds> {
        self.geometry.bounds()
    }
}

/// A named vector layer inside a [`GeoVector`] dataset.
#[derive(Debug, Clone, PartialEq)]
pub struct GeoLayer {
    pub name: String,
    pub crs: Option<CrsInfo>,
    pub features: Vec<GeoFeature>,
    pub bounds: Option<GeoBounds>,
}

impl GeoLayer {
    pub fn crs_wkt(&self) -> Option<&str> {
        self.crs.as_ref().map(|c| c.wkt.as_str())
    }

    pub fn crs_code(&self) -> Option<&str> {
        self.crs.as_ref().and_then(|c| c.code.as_deref())
    }

    /// Returns this layer's CRS definition, defaulting to `"EPSG:4326"` when unspecified (RFC 7946/OSM).
    pub fn crs_definition(&self) -> &str {
        self.crs
            .as_ref()
            .map(CrsInfo::definition)
            .unwrap_or("EPSG:4326")
    }
}

/// Vector dataset (GeoJSON, GeoPackage, OpenStreetMap, Shapefile, etc.) loaded via native GDAL/OGR.
#[derive(Debug, Clone, PartialEq)]
pub struct GeoVector {
    pub layers: Vec<GeoLayer>,
}

impl GeoVector {
    /// Opens a GDAL/OGR vector file and reads all non-empty geometry features across all layers.
    pub fn open(path: &Path) -> Result<Self, GisError> {
        if !path.is_file() {
            return Err(GisError::Io(format!(
                "vector file does not exist: {}",
                path.display()
            )));
        }
        let rt = GdalRuntime::global()?;
        let ds = rt.open(path, GdalOpenFlags::VECTOR_READONLY)?;
        let n_layers = ds.layer_count();
        if n_layers <= 0 {
            return Err(GisError::InvalidInput(format!(
                "vector dataset {} contains no layers",
                path.display()
            )));
        }

        let mut layers = Vec::with_capacity(n_layers as usize);
        for idx in 0..n_layers {
            let lyr = ds.layer(idx)?;
            let name = lyr.name();
            let crs = match lyr.spatial_ref() {
                Some(srs) => Some(CrsInfo::from_gdal_srs(&srs)?),
                None => None,
            };
            lyr.reset_reading();

            let mut features = Vec::new();
            let mut layer_bounds: Option<GeoBounds> = None;
            while let Some(feat) = lyr.next_feature() {
                let Some(ogr_geom) = feat.structured_geometry_2d() else {
                    continue;
                };
                let geometry = GeoGeometry::from_ogr(ogr_geom);
                if let Some(fb) = geometry.bounds() {
                    layer_bounds = Some(match layer_bounds {
                        Some(acc) => acc.union(fb),
                        None => fb,
                    });
                }

                let mut properties = BTreeMap::new();
                for (k, v) in feat.all_fields_as_strings() {
                    if k == "other_tags" {
                        parse_osm_other_tags(&v, &mut properties);
                    } else if !v.is_empty() {
                        properties.insert(k, v);
                    }
                }

                features.push(GeoFeature {
                    fid: feat.fid(),
                    geometry,
                    properties,
                });
            }

            layers.push(GeoLayer {
                name,
                crs,
                features,
                bounds: layer_bounds,
            });
        }

        Ok(Self { layers })
    }

    /// Opens a vector dataset via GDAL/OGR and reprojects all geometries to `target_crs` via PROJ.
    pub fn open_reprojected(path: &Path, target_crs: &str) -> Result<Self, GisError> {
        let vec = Self::open(path)?;
        vec.reproject(target_crs)
    }

    /// Reprojects all layers and features in this vector dataset to `target_crs` via PROJ.
    pub fn reproject(&self, target_crs: &str) -> Result<Self, GisError> {
        let target_info = CrsInfo::from_definition(target_crs)?;
        let mut out_layers = Vec::with_capacity(self.layers.len());
        for layer in &self.layers {
            let src_def = layer.crs_definition();
            let same_crs = layer
                .crs
                .as_ref()
                .is_some_and(|c| c.definition() == target_info.definition());
            let xf = if same_crs {
                None
            } else {
                Some(CrsTransform::new(src_def, target_info.definition())?)
            };

            let mut features = Vec::with_capacity(layer.features.len());
            let mut bounds: Option<GeoBounds> = None;
            for feat in &layer.features {
                let geom = match &xf {
                    Some(t) => feat.geometry.reproject(t)?,
                    None => feat.geometry.clone(),
                };
                if let Some(fb) = geom.bounds() {
                    bounds = Some(match bounds {
                        Some(acc) => acc.union(fb),
                        None => fb,
                    });
                }
                features.push(GeoFeature {
                    fid: feat.fid,
                    geometry: geom,
                    properties: feat.properties.clone(),
                });
            }

            out_layers.push(GeoLayer {
                name: layer.name.clone(),
                crs: Some(target_info.clone()),
                features,
                bounds,
            });
        }
        Ok(Self { layers: out_layers })
    }

    pub fn layer(&self, name: &str) -> Option<&GeoLayer> {
        self.layers.iter().find(|l| l.name == name)
    }

    pub fn all_features(&self) -> impl Iterator<Item = &GeoFeature> {
        self.layers.iter().flat_map(|l| l.features.iter())
    }

    pub fn feature_count(&self) -> usize {
        self.layers.iter().map(|l| l.features.len()).sum()
    }

    pub fn bounds(&self) -> Option<GeoBounds> {
        let mut out: Option<GeoBounds> = None;
        for layer in &self.layers {
            if let Some(lb) = layer.bounds {
                out = Some(match out {
                    Some(acc) => acc.union(lb),
                    None => lb,
                });
            }
        }
        out
    }
}

/// Parses GDAL OGR OSM driver's `other_tags` HSTORE string (`"k"=>"v","k2"=>"v2"`) into `props`.
fn parse_osm_other_tags(hstore: &str, props: &mut BTreeMap<String, String>) {
    let bytes = hstore.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i] == b',' || bytes[i].is_ascii_whitespace()) {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'"' {
            break;
        }
        let Some((key, next)) = read_hstore_quoted(hstore, i) else {
            break;
        };
        i = next;
        if !hstore[i..].starts_with("=>") {
            break;
        }
        i += 2;
        if i >= bytes.len() || bytes[i] != b'"' {
            break;
        }
        let Some((val, next)) = read_hstore_quoted(hstore, i) else {
            break;
        };
        i = next;
        if !key.is_empty() && !val.is_empty() {
            props.entry(key).or_insert(val);
        }
    }
}

fn read_hstore_quoted(s: &str, start: usize) -> Option<(String, usize)> {
    let mut chars = s[start..].char_indices();
    let (_, first) = chars.next()?;
    if first != '"' {
        return None;
    }
    let mut out = String::new();
    let mut escaped = false;
    for (rel_idx, ch) in chars {
        if escaped {
            out.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '"' {
            return Some((out, start + rel_idx + 1));
        }
        out.push(ch);
    }
    None
}
