//! Bounded-memory windowed and tiled GeoTIFF streaming over native GDAL (`GAP18-03`).
//!
//! [`TiledGeoRaster`] keeps only dataset metadata (dimensions, CRS, geotransform, NODATA, and
//! band calibration) in memory. Pixel data is read on demand through windowed
//! `GDALRasterIO` calls, either as an explicit [`PixelWindow`], a CRS-space [`GeoBounds`]
//! query, a decimated overview, or a deterministic row-major sequence of [`RasterTile`]s whose
//! size never exceeds `tile_width * tile_height` pixels.

use std::path::{Path, PathBuf};

use crate::gdal_native::{GdalDataType, GdalOpenFlags, GdalRasterBand, GdalRuntime};

use super::{BandCalibration, CrsInfo, GeoBounds, GeoRaster, GisError};

/// Rectangular pixel window `[col_off, col_off + width) x [row_off, row_off + height)`.
///
/// `row = 0` is the top edge of the raster, matching [`GeoRaster::values`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PixelWindow {
    pub col_off: usize,
    pub row_off: usize,
    pub width: usize,
    pub height: usize,
}

impl PixelWindow {
    pub const fn new(col_off: usize, row_off: usize, width: usize, height: usize) -> Self {
        Self {
            col_off,
            row_off,
            width,
            height,
        }
    }

    /// Exclusive end column (`col_off + width`), or `None` on overflow.
    pub fn col_end(&self) -> Option<usize> {
        self.col_off.checked_add(self.width)
    }

    /// Exclusive end row (`row_off + height`), or `None` on overflow.
    pub fn row_end(&self) -> Option<usize> {
        self.row_off.checked_add(self.height)
    }

    /// Number of pixels covered by the window, or `None` on overflow.
    pub fn pixel_count(&self) -> Option<usize> {
        self.width.checked_mul(self.height)
    }

    /// Returns `true` if the window has zero width or height.
    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }
}

/// One streamed tile of raw (uncalibrated) band samples.
#[derive(Debug, Clone, PartialEq)]
pub struct RasterTile {
    /// Pixel window of this tile within the full raster.
    pub window: PixelWindow,
    /// Axis-aligned CRS bounds of the tile footprint.
    pub bounds: GeoBounds,
    /// Row-major top-to-bottom raw samples (`window.width * window.height` values).
    pub values: Vec<f64>,
}

/// Single-pass streaming statistics over valid raster samples (Welford recurrence).
///
/// `variance` is the population variance (`M2 / n`) and `std_dev = sqrt(variance)`. When
/// `valid_count == 0`, `min`, `max`, `mean`, `variance`, and `std_dev` are `NaN`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StreamingRasterStats {
    /// Number of finite, non-NODATA samples included in the statistics.
    pub valid_count: u64,
    /// Number of NODATA, NaN/infinite, or non-finite-after-calibration samples skipped.
    pub nodata_count: u64,
    pub min: f64,
    pub max: f64,
    pub mean: f64,
    pub variance: f64,
    pub std_dev: f64,
}

/// Welford single-pass accumulator.
#[derive(Debug, Clone, Copy)]
struct Welford {
    n: u64,
    skipped: u64,
    mean: f64,
    m2: f64,
    min: f64,
    max: f64,
}

impl Welford {
    const fn new() -> Self {
        Self {
            n: 0,
            skipped: 0,
            mean: 0.0,
            m2: 0.0,
            min: f64::INFINITY,
            max: f64::NEG_INFINITY,
        }
    }

    fn push(&mut self, x: f64) {
        self.n += 1;
        let delta = x - self.mean;
        self.mean += delta / self.n as f64;
        self.m2 += delta * (x - self.mean);
        self.min = self.min.min(x);
        self.max = self.max.max(x);
    }

    fn finish(self) -> StreamingRasterStats {
        if self.n == 0 {
            return StreamingRasterStats {
                valid_count: 0,
                nodata_count: self.skipped,
                min: f64::NAN,
                max: f64::NAN,
                mean: f64::NAN,
                variance: f64::NAN,
                std_dev: f64::NAN,
            };
        }
        let variance = (self.m2 / self.n as f64).max(0.0);
        StreamingRasterStats {
            valid_count: self.n,
            nodata_count: self.skipped,
            min: self.min,
            max: self.max,
            mean: self.mean,
            variance,
            std_dev: variance.sqrt(),
        }
    }
}

/// Metadata-only handle to one band of a GDAL raster, read lazily through pixel windows.
///
/// No pixel buffer is held between calls; each read reopens the dataset, so the handle is
/// `Send + Sync` and cheap to clone.
#[derive(Debug, Clone, PartialEq)]
pub struct TiledGeoRaster {
    path: PathBuf,
    band_index: i32,
    width: usize,
    height: usize,
    geo_transform: [f64; 6],
    crs: CrsInfo,
    nodata: Option<f64>,
    source_data_type: GdalDataType,
    calibration: BandCalibration,
    tile_width: usize,
    tile_height: usize,
}

impl TiledGeoRaster {
    /// Opens the 1-based `band_index` of `path` and records its metadata without reading pixels.
    ///
    /// Rejects zero tile dimensions, out-of-range bands, invalid raster dimensions, singular
    /// geotransforms, and rasters without a CRS.
    pub fn open(
        path: impl AsRef<Path>,
        band_index: i32,
        tile_width: usize,
        tile_height: usize,
    ) -> Result<Self, GisError> {
        let path = path.as_ref();
        if tile_width == 0 || tile_height == 0 {
            return Err(GisError::InvalidInput(format!(
                "tile size must be positive, got {tile_width}x{tile_height}"
            )));
        }
        if tile_width.checked_mul(tile_height).is_none() {
            return Err(GisError::InvalidInput(format!(
                "tile size {tile_width}x{tile_height} overflows"
            )));
        }
        if !path.is_file() {
            return Err(GisError::Io(format!(
                "raster file does not exist: {}",
                path.display()
            )));
        }
        let rt = GdalRuntime::global()?;
        let ds = rt.open(path, GdalOpenFlags::RASTER_READONLY)?;
        let band_count = ds.raster_count();
        if band_index < 1 || band_index > band_count {
            return Err(GisError::InvalidInput(format!(
                "band index {band_index} out of range 1..={band_count} for {}",
                path.display()
            )));
        }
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
        let calibration = BandCalibration::new(band.scale()?, band.offset()?, band.unit_type()?)?;
        Ok(Self {
            path: path.to_path_buf(),
            band_index,
            width: w_i32 as usize,
            height: h_i32 as usize,
            geo_transform,
            crs,
            nodata: band.nodata_value(),
            source_data_type: band.data_type(),
            calibration,
            tile_width,
            tile_height,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn band_index(&self) -> i32 {
        self.band_index
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
    }

    /// Returns `(width, height)` of the full raster in pixels.
    pub fn dims(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    pub fn geo_transform(&self) -> [f64; 6] {
        self.geo_transform
    }

    pub fn crs(&self) -> &CrsInfo {
        &self.crs
    }

    pub fn nodata(&self) -> Option<f64> {
        self.nodata
    }

    pub fn source_data_type(&self) -> GdalDataType {
        self.source_data_type
    }

    /// Band scale/offset/unit metadata read at [`Self::open`].
    pub fn calibration(&self) -> &BandCalibration {
        &self.calibration
    }

    /// Returns `(tile_width, tile_height)` in pixels.
    pub fn tile_size(&self) -> (usize, usize) {
        (self.tile_width, self.tile_height)
    }

    /// Returns `(tiles_across, tiles_down)` covering the raster.
    pub fn tile_grid(&self) -> (usize, usize) {
        (
            self.width.div_ceil(self.tile_width),
            self.height.div_ceil(self.tile_height),
        )
    }

    /// Deterministic row-major tile windows; edge tiles are clipped to the raster extent.
    pub fn tile_windows(&self) -> Vec<PixelWindow> {
        let (across, down) = self.tile_grid();
        let mut out = Vec::with_capacity(across.saturating_mul(down));
        for ty in 0..down {
            let row_off = ty * self.tile_height;
            let height = self.tile_height.min(self.height - row_off);
            for tx in 0..across {
                let col_off = tx * self.tile_width;
                let width = self.tile_width.min(self.width - col_off);
                out.push(PixelWindow::new(col_off, row_off, width, height));
            }
        }
        out
    }

    /// Maps pixel-edge coordinates `(px_col, px_row)` to CRS coordinates `(x, y)`.
    pub fn pixel_to_crs(&self, px_col: f64, px_row: f64) -> (f64, f64) {
        let gt = self.geo_transform;
        (
            gt[0] + px_col * gt[1] + px_row * gt[2],
            gt[3] + px_col * gt[4] + px_row * gt[5],
        )
    }

    /// Maps CRS coordinates `(x, y)` to fractional pixel-edge coordinates `(px_col, px_row)`.
    pub fn crs_to_pixel(&self, x: f64, y: f64) -> (f64, f64) {
        let gt = self.geo_transform;
        let det = gt[1] * gt[5] - gt[2] * gt[4];
        let dx = x - gt[0];
        let dy = y - gt[3];
        (
            (dx * gt[5] - dy * gt[2]) / det,
            (gt[1] * dy - gt[4] * dx) / det,
        )
    }

    /// Axis-aligned CRS bounds of the full raster.
    pub fn bounds(&self) -> GeoBounds {
        self.window_bounds(PixelWindow::new(0, 0, self.width, self.height))
    }

    /// Axis-aligned CRS bounds of `window`'s pixel-edge footprint (no bounds checking).
    pub fn window_bounds(&self, window: PixelWindow) -> GeoBounds {
        let c0 = window.col_off as f64;
        let r0 = window.row_off as f64;
        let c1 = c0 + window.width as f64;
        let r1 = r0 + window.height as f64;
        let (x, y) = self.pixel_to_crs(c0, r0);
        let mut b = GeoBounds::from_point(x, y);
        for (pc, pr) in [(c1, r0), (c0, r1), (c1, r1)] {
            let (x, y) = self.pixel_to_crs(pc, pr);
            b.expand_point(x, y);
        }
        b
    }

    /// Reads `window` at full resolution into an in-memory [`GeoRaster`] whose geotransform
    /// origin is shifted to `(col_off, row_off)`.
    pub fn read_window(&self, window: PixelWindow) -> Result<GeoRaster, GisError> {
        self.read_scaled(window, window.width, window.height)
    }

    /// Reads the smallest pixel-aligned window covering `bounds` (in the raster's CRS), clamped
    /// to the raster extent.
    ///
    /// Rejects non-finite or inverted bounds and bounds that do not overlap any pixel.
    pub fn read_bounds(&self, bounds: GeoBounds) -> Result<GeoRaster, GisError> {
        let window = self.window_for_bounds(bounds)?;
        self.read_window(window)
    }

    /// Computes the clamped pixel window covering `bounds` without reading pixels.
    pub fn window_for_bounds(&self, bounds: GeoBounds) -> Result<PixelWindow, GisError> {
        let GeoBounds {
            min_x,
            min_y,
            max_x,
            max_y,
        } = bounds;
        if !(min_x.is_finite() && min_y.is_finite() && max_x.is_finite() && max_y.is_finite()) {
            return Err(GisError::InvalidInput(format!(
                "bounds must be finite, got {bounds:?}"
            )));
        }
        if min_x > max_x || min_y > max_y {
            return Err(GisError::InvalidInput(format!(
                "bounds are inverted: {bounds:?}"
            )));
        }
        let mut px_min = (f64::INFINITY, f64::INFINITY);
        let mut px_max = (f64::NEG_INFINITY, f64::NEG_INFINITY);
        for (x, y) in [
            (min_x, min_y),
            (max_x, min_y),
            (min_x, max_y),
            (max_x, max_y),
        ] {
            let (c, r) = self.crs_to_pixel(x, y);
            px_min = (px_min.0.min(c), px_min.1.min(r));
            px_max = (px_max.0.max(c), px_max.1.max(r));
        }
        // Tolerate float round-off on pixel-aligned bounds so they map to the exact window.
        const EPS: f64 = 1e-9;
        let w = self.width as f64;
        let h = self.height as f64;
        let c0 = (px_min.0 + EPS).floor().clamp(0.0, w);
        let r0 = (px_min.1 + EPS).floor().clamp(0.0, h);
        let c1 = (px_max.0 - EPS).ceil().clamp(0.0, w);
        let r1 = (px_max.1 - EPS).ceil().clamp(0.0, h);
        if !(c0.is_finite() && r0.is_finite() && c1.is_finite() && r1.is_finite())
            || c1 <= c0
            || r1 <= r0
        {
            return Err(GisError::InvalidInput(format!(
                "bounds {bounds:?} do not overlap raster extent {:?}",
                self.bounds()
            )));
        }
        Ok(PixelWindow::new(
            c0 as usize,
            r0 as usize,
            (c1 - c0) as usize,
            (r1 - r0) as usize,
        ))
    }

    /// Reads `window` resampled by GDAL (nearest neighbour) to `out_width x out_height`
    /// pixels, using internal overviews when available.
    ///
    /// The returned geotransform keeps the window origin and scales pixel spacing by
    /// `window.width / out_width` and `window.height / out_height`.
    pub fn read_overview(
        &self,
        window: PixelWindow,
        out_width: usize,
        out_height: usize,
    ) -> Result<GeoRaster, GisError> {
        self.read_scaled(window, out_width, out_height)
    }

    /// Streams deterministic row-major tiles of raw samples to `f`, holding at most one
    /// `tile_width * tile_height` buffer at a time. Returns the number of tiles visited.
    ///
    /// Stops at and returns the first error produced by GDAL or `f`.
    pub fn stream_tiles<F>(&self, mut f: F) -> Result<usize, GisError>
    where
        F: FnMut(RasterTile) -> Result<(), GisError>,
    {
        let rt = GdalRuntime::global()?;
        let ds = rt.open(&self.path, GdalOpenFlags::RASTER_READONLY)?;
        let band = ds.band(self.band_index)?;
        self.check_band_dims(&band)?;
        let mut count = 0usize;
        for window in self.tile_windows() {
            let values = read_band_window(&band, window, window.width, window.height)?;
            f(RasterTile {
                window,
                bounds: self.window_bounds(window),
                values,
            })?;
            count += 1;
        }
        Ok(count)
    }

    /// Computes single-pass Welford statistics over every valid sample by streaming tiles.
    ///
    /// NODATA is tested in raw pixel space (with the same Float32 tolerance as
    /// [`GeoRaster`]); NaN/infinite samples are skipped. With `apply_calibration`, valid raw
    /// samples are mapped through [`BandCalibration::apply`] once, and samples whose calibrated
    /// value is non-finite are counted as skipped.
    pub fn compute_streaming_stats(
        &self,
        apply_calibration: bool,
    ) -> Result<StreamingRasterStats, GisError> {
        let mut acc = Welford::new();
        self.stream_tiles(|tile| {
            for &raw in &tile.values {
                if !raw.is_finite() || self.is_nodata(raw) {
                    acc.skipped += 1;
                    continue;
                }
                let v = if apply_calibration {
                    match self.calibration.apply(raw) {
                        Some(v) => v,
                        None => {
                            acc.skipped += 1;
                            continue;
                        }
                    }
                } else {
                    raw
                };
                acc.push(v);
            }
            Ok(())
        })?;
        Ok(acc.finish())
    }

    fn read_scaled(
        &self,
        window: PixelWindow,
        out_width: usize,
        out_height: usize,
    ) -> Result<GeoRaster, GisError> {
        self.validate_window(window)?;
        if out_width == 0 || out_height == 0 {
            return Err(GisError::InvalidInput(format!(
                "output size must be positive, got {out_width}x{out_height}"
            )));
        }
        let rt = GdalRuntime::global()?;
        let ds = rt.open(&self.path, GdalOpenFlags::RASTER_READONLY)?;
        let band = ds.band(self.band_index)?;
        self.check_band_dims(&band)?;
        let values = read_band_window(&band, window, out_width, out_height)?;

        let gt = self.geo_transform;
        let sx = window.width as f64 / out_width as f64;
        let sy = window.height as f64 / out_height as f64;
        let (ox, oy) = self.pixel_to_crs(window.col_off as f64, window.row_off as f64);
        let geo_transform = [ox, gt[1] * sx, gt[2] * sy, oy, gt[4] * sx, gt[5] * sy];
        Ok(GeoRaster {
            width: out_width,
            height: out_height,
            geo_transform,
            crs: self.crs.clone(),
            nodata: self.nodata,
            source_data_type: self.source_data_type,
            values,
        })
    }

    fn validate_window(&self, window: PixelWindow) -> Result<(), GisError> {
        let in_bounds = !window.is_empty()
            && window.col_end().is_some_and(|end| end <= self.width)
            && window.row_end().is_some_and(|end| end <= self.height);
        if in_bounds {
            Ok(())
        } else {
            Err(GisError::InvalidInput(format!(
                "pixel window {window:?} is empty or outside raster {}x{}",
                self.width, self.height
            )))
        }
    }

    fn check_band_dims(&self, band: &GdalRasterBand<'_>) -> Result<(), GisError> {
        let (bw, bh) = (band.x_size(), band.y_size());
        if usize::try_from(bw).ok() != Some(self.width)
            || usize::try_from(bh).ok() != Some(self.height)
        {
            return Err(GisError::Io(format!(
                "raster {} changed size since open: {bw}x{bh} vs {}x{}",
                self.path.display(),
                self.width,
                self.height
            )));
        }
        Ok(())
    }

    fn is_nodata(&self, value: f64) -> bool {
        let Some(nd) = self.nodata else {
            return false;
        };
        if nd.is_nan() {
            return value.is_nan();
        }
        // Same Float32 tolerance as `GeoRaster::is_nodata`.
        let tol = (nd.abs() * 1e-6).max(1e-9);
        (value - nd).abs() <= tol
    }
}

fn to_i32(v: usize, what: &str) -> Result<i32, GisError> {
    i32::try_from(v).map_err(|_| GisError::InvalidInput(format!("{what} {v} exceeds i32")))
}

fn read_band_window(
    band: &GdalRasterBand<'_>,
    window: PixelWindow,
    out_width: usize,
    out_height: usize,
) -> Result<Vec<f64>, GisError> {
    Ok(band.read_f64(
        to_i32(window.col_off, "window col_off")?,
        to_i32(window.row_off, "window row_off")?,
        to_i32(window.width, "window width")?,
        to_i32(window.height, "window height")?,
        to_i32(out_width, "output width")?,
        to_i32(out_height, "output height")?,
    )?)
}
