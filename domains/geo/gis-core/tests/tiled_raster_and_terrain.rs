//! GAP18-03: windowed/tiled GeoTIFF streaming and pure-Rust terrain analysis.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use gis_core::gdal_native::{GdalDataType, GdalRuntime, RasterSpec};
use gis_core::{
    DemGrid, GeoBounds, GeoRaster, GisError, HillshadeParams, PixelWindow, TiledGeoRaster,
    compute_hillshade, line_of_sight,
};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("gis_core_tiled_{tag}_{}_{seq}", std::process::id()));
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("test_data/mt_rainier_patch_utm10n.tif")
}

const ORIGIN_X: f64 = 595_600.0;
const ORIGIN_Y: f64 = 5_183_000.0;
const PX: f64 = 30.0;

fn assert_bits_eq(a: &[f64], b: &[f64]) {
    assert_eq!(a.len(), b.len());
    for (i, (x, y)) in a.iter().zip(b).enumerate() {
        assert_eq!(x.to_bits(), y.to_bits(), "sample {i}: {x} != {y}");
    }
}

fn sub_window(full: &GeoRaster, w: PixelWindow) -> Vec<f64> {
    let mut out = Vec::with_capacity(w.width * w.height);
    for r in w.row_off..w.row_off + w.height {
        let start = r * full.width() + w.col_off;
        out.extend_from_slice(&full.values()[start..start + w.width]);
    }
    out
}

fn naive_stats(values: impl Iterator<Item = f64> + Clone) -> (u64, f64, f64, f64, f64) {
    let n = values.clone().count() as u64;
    let mean = values.clone().sum::<f64>() / n as f64;
    let var = values.clone().map(|v| (v - mean) * (v - mean)).sum::<f64>() / n as f64;
    let min = values.clone().fold(f64::INFINITY, f64::min);
    let max = values.fold(f64::NEG_INFINITY, f64::max);
    (n, mean, var, min, max)
}

// ---------------------------------------------------------------------------------------------
// TiledGeoRaster on the real fixture
// ---------------------------------------------------------------------------------------------

#[test]
fn open_records_metadata_without_pixels() {
    let full = GeoRaster::open(&fixture()).expect("open full raster");
    let tiled = TiledGeoRaster::open(fixture(), 1, 16, 16).expect("open tiled");
    assert_eq!(tiled.dims(), (65, 65));
    assert_eq!(tiled.geo_transform(), full.geo_transform());
    assert_eq!(tiled.crs(), full.crs());
    assert_eq!(tiled.crs().epsg(), Some(32610));
    assert_eq!(tiled.nodata(), full.nodata());
    assert_eq!(tiled.source_data_type(), full.source_data_type());
    assert_eq!(tiled.bounds(), full.bounds());
    assert_eq!(tiled.tile_size(), (16, 16));
    assert_eq!(tiled.tile_grid(), (5, 5));
    assert_eq!(tiled.band_index(), 1);
    assert_eq!(tiled.path(), fixture().as_path());
}

#[test]
fn open_rejects_invalid_tile_size_band_and_path() {
    for (tw, th) in [(0, 16), (16, 0), (0, 0)] {
        assert!(matches!(
            TiledGeoRaster::open(fixture(), 1, tw, th),
            Err(GisError::InvalidInput(_))
        ));
    }
    for band in [0, 2, -1] {
        assert!(matches!(
            TiledGeoRaster::open(fixture(), band, 16, 16),
            Err(GisError::InvalidInput(_))
        ));
    }
    assert!(matches!(
        TiledGeoRaster::open(fixture().with_extension("missing.tif"), 1, 16, 16),
        Err(GisError::Io(_))
    ));
}

#[test]
fn stream_tiles_reassembles_full_raster_bit_for_bit() {
    let full = GeoRaster::open(&fixture()).expect("open full raster");
    for (tw, th) in [(16, 16), (7, 13), (65, 1), (1, 65), (100, 100)] {
        let tiled = TiledGeoRaster::open(fixture(), 1, tw, th).expect("open tiled");
        let mut rebuilt = vec![f64::NAN; 65 * 65];
        let mut covered = vec![0u8; 65 * 65];
        let mut windows = Vec::new();
        let count = tiled
            .stream_tiles(|tile| {
                let w = tile.window;
                assert!(tile.values.len() <= tw * th, "tile exceeds memory bound");
                assert_eq!(tile.values.len(), w.pixel_count().unwrap());
                assert_eq!(tile.bounds, tiled.window_bounds(w));
                for r in 0..w.height {
                    for c in 0..w.width {
                        let idx = (w.row_off + r) * 65 + w.col_off + c;
                        rebuilt[idx] = tile.values[r * w.width + c];
                        covered[idx] += 1;
                    }
                }
                windows.push(w);
                Ok(())
            })
            .expect("stream tiles");
        let (across, down) = tiled.tile_grid();
        assert_eq!(count, across * down);
        assert_eq!(
            windows,
            tiled.tile_windows(),
            "row-major deterministic order"
        );
        assert!(
            covered.iter().all(|&c| c == 1),
            "tiles partition the raster"
        );
        assert_bits_eq(&rebuilt, full.values());
    }
}

#[test]
fn stream_tiles_propagates_callback_error_and_stops() {
    let tiled = TiledGeoRaster::open(fixture(), 1, 16, 16).expect("open tiled");
    let mut calls = 0;
    let err = tiled
        .stream_tiles(|_| {
            calls += 1;
            if calls == 3 {
                Err(GisError::InvalidInput("stop".into()))
            } else {
                Ok(())
            }
        })
        .expect_err("callback error must propagate");
    assert_eq!(err, GisError::InvalidInput("stop".into()));
    assert_eq!(calls, 3);
}

#[test]
fn read_window_matches_full_raster_and_shifts_geotransform() {
    let full = GeoRaster::open(&fixture()).expect("open full raster");
    let tiled = TiledGeoRaster::open(fixture(), 1, 16, 16).expect("open tiled");
    for w in [
        PixelWindow::new(0, 0, 65, 65),
        PixelWindow::new(10, 5, 20, 35),
        PixelWindow::new(64, 64, 1, 1),
        PixelWindow::new(3, 60, 62, 5),
    ] {
        let sub = tiled.read_window(w).expect("read window");
        assert_eq!(sub.dims(), (w.width, w.height));
        assert_eq!(
            sub.geo_transform(),
            [
                ORIGIN_X + PX * w.col_off as f64,
                PX,
                0.0,
                ORIGIN_Y - PX * w.row_off as f64,
                0.0,
                -PX
            ]
        );
        assert_eq!(sub.crs(), full.crs());
        assert_eq!(sub.nodata(), full.nodata());
        assert_bits_eq(sub.values(), &sub_window(&full, w));
        // Cell centers align with the full raster.
        let (x, y) = sub.cell_center(0, 0);
        assert_eq!((x, y), full.cell_center(w.col_off, w.row_off));
        assert_eq!(sub.elev_at(0, 0), full.elev_at(w.col_off, w.row_off));
    }
    for bad in [
        PixelWindow::new(0, 0, 0, 5),
        PixelWindow::new(0, 0, 5, 0),
        PixelWindow::new(60, 0, 6, 5),
        PixelWindow::new(0, 61, 5, 5),
        PixelWindow::new(usize::MAX, 0, 2, 2),
    ] {
        assert!(
            matches!(tiled.read_window(bad), Err(GisError::InvalidInput(_))),
            "{bad:?} must be rejected"
        );
    }
}

#[test]
fn read_bounds_maps_aligned_unaligned_and_clamped_extents() {
    let full = GeoRaster::open(&fixture()).expect("open full raster");
    let tiled = TiledGeoRaster::open(fixture(), 1, 16, 16).expect("open tiled");

    // Pixel-aligned bounds map to the exact window.
    let aligned = GeoBounds::new(
        ORIGIN_X + PX * 10.0,
        ORIGIN_Y - PX * 40.0,
        ORIGIN_X + PX * 30.0,
        ORIGIN_Y - PX * 5.0,
    );
    let expected = PixelWindow::new(10, 5, 20, 35);
    assert_eq!(tiled.window_for_bounds(aligned).unwrap(), expected);
    let sub = tiled.read_bounds(aligned).expect("read aligned bounds");
    assert_eq!(sub.bounds(), aligned);
    assert_eq!(sub.geo_transform()[0], aligned.min_x);
    assert_eq!(sub.geo_transform()[3], aligned.max_y);
    assert_bits_eq(sub.values(), &sub_window(&full, expected));

    // Unaligned bounds expand to the covering pixels.
    let unaligned = GeoBounds::new(
        ORIGIN_X + PX * 10.5,
        ORIGIN_Y - PX * 39.2,
        ORIGIN_X + PX * 29.1,
        ORIGIN_Y - PX * 5.9,
    );
    assert_eq!(tiled.window_for_bounds(unaligned).unwrap(), expected);

    // Bounds extending past the raster are clamped.
    let overhang = GeoBounds::new(
        ORIGIN_X - 1000.0,
        ORIGIN_Y - PX * 3.0,
        ORIGIN_X + PX * 2.0,
        ORIGIN_Y + 5000.0,
    );
    assert_eq!(
        tiled.window_for_bounds(overhang).unwrap(),
        PixelWindow::new(0, 0, 2, 3)
    );
    let everything = GeoBounds::new(0.0, 0.0, 1e7, 1e7);
    let all = tiled.read_bounds(everything).expect("clamped full read");
    assert_eq!(all.geo_transform(), full.geo_transform());
    assert_bits_eq(all.values(), full.values());

    // A point inside a pixel selects that pixel.
    let (cx, cy) = full.cell_center(7, 9);
    assert_eq!(
        tiled
            .window_for_bounds(GeoBounds::from_point(cx, cy))
            .unwrap(),
        PixelWindow::new(7, 9, 1, 1)
    );

    // Disjoint, edge-touching, inverted, and non-finite bounds are rejected.
    let fb = full.bounds();
    for bad in [
        GeoBounds::new(0.0, 0.0, 10.0, 10.0),
        GeoBounds::new(fb.max_x, fb.min_y, fb.max_x + 100.0, fb.max_y),
        GeoBounds::new(fb.min_x, fb.max_y, fb.max_x, fb.max_y + 50.0),
        GeoBounds::new(fb.max_x - 10.0, fb.min_y, fb.min_x + 10.0, fb.max_y),
        GeoBounds::new(f64::NAN, fb.min_y, fb.max_x, fb.max_y),
        GeoBounds::new(fb.min_x, fb.min_y, f64::INFINITY, fb.max_y),
    ] {
        assert!(
            matches!(tiled.read_bounds(bad), Err(GisError::InvalidInput(_))),
            "{bad:?} must be rejected"
        );
    }
}

#[test]
fn read_overview_scales_geotransform_and_decimates() {
    let full = GeoRaster::open(&fixture()).expect("open full raster");
    let tiled = TiledGeoRaster::open(fixture(), 1, 16, 16).expect("open tiled");

    // Identity-size overview equals the full window.
    let same = tiled
        .read_overview(PixelWindow::new(0, 0, 65, 65), 65, 65)
        .expect("identity overview");
    assert_eq!(same.geo_transform(), full.geo_transform());
    assert_bits_eq(same.values(), full.values());

    // 2x decimation of a 64x64 window offset by (1, 1).
    let w = PixelWindow::new(1, 1, 64, 64);
    let ov = tiled.read_overview(w, 32, 32).expect("2x overview");
    assert_eq!(ov.dims(), (32, 32));
    assert_eq!(
        ov.geo_transform(),
        [ORIGIN_X + PX, 2.0 * PX, 0.0, ORIGIN_Y - PX, 0.0, -2.0 * PX]
    );
    assert_eq!(ov.bounds(), tiled.window_bounds(w));
    // GDAL nearest-neighbour picks the source pixel containing each output cell center.
    for r in 0..32 {
        for c in 0..32 {
            let src = full.values()[(1 + 2 * r + 1) * 65 + 1 + 2 * c + 1];
            assert_eq!(
                ov.values()[r * 32 + c].to_bits(),
                src.to_bits(),
                "({c},{r})"
            );
        }
    }
    // Each output cell center lies on the corner shared by its 2x2 source block.
    assert_eq!(ov.cell_center(0, 0), full.pixel_to_crs(2.0, 2.0));

    // Anisotropic decimation.
    let aniso = tiled
        .read_overview(PixelWindow::new(0, 0, 65, 65), 13, 5)
        .expect("anisotropic overview");
    assert_eq!(
        aniso.geo_transform(),
        [ORIGIN_X, 5.0 * PX, 0.0, ORIGIN_Y, 0.0, -13.0 * PX]
    );
    assert_eq!(aniso.bounds(), full.bounds());

    assert!(matches!(
        tiled.read_overview(w, 0, 4),
        Err(GisError::InvalidInput(_))
    ));
    assert!(matches!(
        tiled.read_overview(PixelWindow::new(10, 10, 60, 4), 4, 4),
        Err(GisError::InvalidInput(_))
    ));
}

#[test]
fn streaming_stats_match_two_pass_on_fixture() {
    let full = GeoRaster::open(&fixture()).expect("open full raster");
    let valid: Vec<f64> = (0..65)
        .flat_map(|r| (0..65).map(move |c| (c, r)))
        .filter_map(|(c, r)| full.elev_at(c, r))
        .collect();
    let (n, mean, var, min, max) = naive_stats(valid.iter().copied());
    for (tw, th) in [(16, 16), (5, 9), (65, 65)] {
        let tiled = TiledGeoRaster::open(fixture(), 1, tw, th).expect("open tiled");
        for apply in [false, true] {
            let s = tiled.compute_streaming_stats(apply).expect("stats");
            assert_eq!(s.valid_count, n);
            assert_eq!(s.nodata_count, 65 * 65 - n);
            assert_eq!(s.min, min);
            assert_eq!(s.max, max);
            assert!(
                (s.mean - mean).abs() / mean.abs() < 1e-12,
                "{} vs {mean}",
                s.mean
            );
            assert!(
                (s.variance - var).abs() / var < 1e-12,
                "{} vs {var}",
                s.variance
            );
            assert!((s.std_dev - var.sqrt()).abs() / var.sqrt() < 1e-12);
            assert_eq!(full.min_max_elevation(), Some((s.min, s.max)));
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Synthetic tiled, multi-band, calibrated GeoTIFF with NODATA and NaN
// ---------------------------------------------------------------------------------------------

const SYN_W: usize = 37;
const SYN_H: usize = 23;
const SYN_NODATA: f64 = -9999.0;

fn syn_value(band: usize, c: usize, r: usize) -> f64 {
    if (c * 7 + r * 3).is_multiple_of(11) {
        SYN_NODATA
    } else if (c + 2 * r) % 17 == 5 {
        f64::NAN
    } else {
        1000.0 * band as f64 + (c as f64 * 0.37).sin() * 250.0 + r as f64 * 3.25
    }
}

fn write_synthetic(path: &Path) {
    let rt = GdalRuntime::global().expect("GDAL runtime");
    let mut ds = rt
        .create_raster(
            "GTiff",
            path,
            RasterSpec {
                width: SYN_W as i32,
                height: SYN_H as i32,
                bands: 2,
                data_type: GdalDataType::Float64,
            },
            &["TILED=YES", "BLOCKXSIZE=16", "BLOCKYSIZE=16"],
        )
        .expect("create tiled GeoTIFF");
    let srs = rt.srs_from_epsg(32610).expect("EPSG:32610");
    ds.set_spatial_ref(&srs).expect("set srs");
    ds.set_geo_transform(&[500_000.0, 10.0, 0.0, 5_000_000.0, 0.0, -10.0])
        .expect("set geotransform");
    for band_idx in 1..=2 {
        let mut band = ds.band(band_idx as i32).expect("band");
        band.set_nodata_value(SYN_NODATA).expect("nodata");
        band.set_scale(0.5).expect("scale");
        band.set_offset(100.0).expect("offset");
        let data: Vec<f64> = (0..SYN_H)
            .flat_map(|r| (0..SYN_W).map(move |c| syn_value(band_idx, c, r)))
            .collect();
        band.write_f64(0, 0, SYN_W as i32, SYN_H as i32, &data)
            .expect("write band");
    }
    ds.flush_cache().expect("flush");
    ds.close().expect("close");
}

#[test]
fn synthetic_tiled_multiband_stats_handle_nodata_nan_and_calibration() {
    let tmp = TempDir::new("synthetic");
    let path = tmp.path().join("synthetic_tiled.tif");
    write_synthetic(&path);

    for band in [1usize, 2] {
        let tiled = TiledGeoRaster::open(&path, band as i32, 10, 6).expect("open band");
        assert_eq!(tiled.dims(), (SYN_W, SYN_H));
        assert_eq!(tiled.nodata(), Some(SYN_NODATA));
        assert_eq!(tiled.calibration().scale(), Some(0.5));
        assert_eq!(tiled.calibration().offset(), Some(100.0));

        let full = GeoRaster::open_band(&path, band as i32).expect("full band");
        let mut rebuilt = vec![0.0; SYN_W * SYN_H];
        tiled
            .stream_tiles(|t| {
                let w = t.window;
                for r in 0..w.height {
                    let dst = (w.row_off + r) * SYN_W + w.col_off;
                    rebuilt[dst..dst + w.width]
                        .copy_from_slice(&t.values[r * w.width..(r + 1) * w.width]);
                }
                Ok(())
            })
            .expect("stream");
        assert_bits_eq(&rebuilt, full.values());

        let raw: Vec<f64> = (0..SYN_H)
            .flat_map(|r| (0..SYN_W).map(move |c| syn_value(band, c, r)))
            .filter(|v| v.is_finite() && *v != SYN_NODATA)
            .collect();
        let skipped = (SYN_W * SYN_H - raw.len()) as u64;
        assert!(skipped > 0 && raw.iter().all(|v| v.is_finite()));
        let nan_count = (0..SYN_H)
            .flat_map(|r| (0..SYN_W).map(move |c| syn_value(band, c, r)))
            .filter(|v| v.is_nan())
            .count();
        assert!(nan_count > 0, "fixture must contain NaN samples");

        let (n, mean, var, min, max) = naive_stats(raw.iter().copied());
        let s = tiled.compute_streaming_stats(false).expect("raw stats");
        assert_eq!((s.valid_count, s.nodata_count), (n, skipped));
        assert_eq!((s.min, s.max), (min, max));
        assert!((s.mean - mean).abs() / mean.abs() < 1e-12);
        assert!((s.variance - var).abs() / var < 1e-12);

        let (cn, cmean, cvar, cmin, cmax) = naive_stats(raw.iter().map(|v| v * 0.5 + 100.0));
        let cs = tiled
            .compute_streaming_stats(true)
            .expect("calibrated stats");
        assert_eq!((cs.valid_count, cs.nodata_count), (cn, skipped));
        assert_eq!((cs.min, cs.max), (cmin, cmax));
        assert!((cs.mean - cmean).abs() / cmean.abs() < 1e-12);
        assert!((cs.variance - cvar).abs() / cvar < 1e-12);
        assert!((cs.variance - 0.25 * s.variance).abs() / cs.variance < 1e-12);
    }
    assert!(matches!(
        TiledGeoRaster::open(&path, 3, 10, 6),
        Err(GisError::InvalidInput(_))
    ));
}

#[test]
fn all_nodata_raster_reports_nan_stats() {
    let tmp = TempDir::new("allnodata");
    let path = tmp.path().join("all_nodata.tif");
    let dem = DemGrid {
        ncols: 4,
        nrows: 3,
        xllcorner: 500_000.0,
        yllcorner: 4_000_000.0,
        cellsize: 10.0,
        nodata: -9999.0,
        data: vec![-9999.0; 12],
    };
    GeoRaster::from_dem_grid(&dem, "EPSG:32610")
        .expect("from dem")
        .write_geotiff(&path)
        .expect("write");
    let tiled = TiledGeoRaster::open(&path, 1, 3, 2).expect("open");
    let s = tiled.compute_streaming_stats(true).expect("stats");
    assert_eq!((s.valid_count, s.nodata_count), (0, 12));
    assert!(s.min.is_nan() && s.max.is_nan() && s.mean.is_nan());
    assert!(s.variance.is_nan() && s.std_dev.is_nan());
}

// ---------------------------------------------------------------------------------------------
// Pure-Rust terrain analysis
// ---------------------------------------------------------------------------------------------

fn plane_dem(ncols: usize, nrows: usize, cellsize: f64, a: f64, b: f64, c: f64) -> DemGrid {
    let xll = 1000.0;
    let yll = 2000.0;
    let mut data = Vec::with_capacity(ncols * nrows);
    for row in 0..nrows {
        let y = yll + ((nrows - 1 - row) as f64 + 0.5) * cellsize;
        for col in 0..ncols {
            let x = xll + (col as f64 + 0.5) * cellsize;
            data.push(a * x + b * y + c);
        }
    }
    DemGrid {
        ncols,
        nrows,
        xllcorner: xll,
        yllcorner: yll,
        cellsize,
        nodata: -9999.0,
        data,
    }
}

/// Independent reference: cross-product surface normal of `z = a x + b y` dotted with the sun.
fn analytic_plane_shade(a: f64, b: f64, z_factor: f64, az_deg: f64, alt_deg: f64) -> f64 {
    let tx = [1.0, 0.0, z_factor * a];
    let ty = [0.0, 1.0, z_factor * b];
    let n = [
        tx[1] * ty[2] - tx[2] * ty[1],
        tx[2] * ty[0] - tx[0] * ty[2],
        tx[0] * ty[1] - tx[1] * ty[0],
    ];
    let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
    let (az, alt) = (az_deg.to_radians(), alt_deg.to_radians());
    let sun = [az.sin() * alt.cos(), az.cos() * alt.cos(), alt.sin()];
    ((n[0] * sun[0] + n[1] * sun[1] + n[2] * sun[2]) / len).clamp(0.0, 1.0)
}

#[test]
fn hillshade_flat_plane_equals_sin_altitude_everywhere() {
    let dem = plane_dem(9, 7, 30.0, 0.0, 0.0, 1234.5);
    for (az, alt) in [(315.0, 45.0), (0.0, 90.0), (123.0, 17.5), (-45.0, 0.0)] {
        let p = HillshadeParams {
            azimuth_deg: az,
            altitude_deg: alt,
            z_factor: 2.5,
        };
        let shade = compute_hillshade(&dem, p).expect("hillshade");
        assert_eq!(shade.len(), 63);
        let expected = f64::to_radians(alt).sin();
        for (i, v) in shade.iter().enumerate() {
            let v = v.expect("flat plane has no NODATA");
            assert!((v - expected).abs() < 1e-15, "cell {i}: {v} vs {expected}");
        }
    }
}

#[test]
fn hillshade_tilted_plane_matches_analytic_normal() {
    let cases = [
        (0.1, -0.05, 1.0, 315.0, 45.0),
        (-0.3, 0.2, 1.0, 90.0, 30.0),
        (0.02, 0.04, 3.0, 200.0, 60.0),
        (0.5, 0.0, 1.0, 270.0, 10.0),
        (0.0, -0.7, 0.5, 180.0, 75.0),
    ];
    for (a, b, zf, az, alt) in cases {
        let dem = plane_dem(8, 6, 10.0, a, b, 500.0);
        let params = HillshadeParams {
            azimuth_deg: az,
            altitude_deg: alt,
            z_factor: zf,
        };
        let shade = compute_hillshade(&dem, params).expect("hillshade");
        let expected = analytic_plane_shade(a, b, zf, az, alt);
        for row in 1..dem.nrows - 1 {
            for col in 1..dem.ncols - 1 {
                let v = shade[row * dem.ncols + col].expect("valid cell");
                assert!(
                    (v - expected).abs() < 1e-10,
                    "a={a} b={b} az={az} alt={alt} ({col},{row}): {v} vs {expected}"
                );
            }
        }
        // Clamped edges stay valid and within [0, 1].
        assert!(
            shade
                .iter()
                .all(|v| v.is_some_and(|s| (0.0..=1.0).contains(&s)))
        );
    }
    // A slope facing directly away from a low sun is fully shadowed (clamped to 0).
    let dem = plane_dem(5, 5, 10.0, 2.0, 0.0, 0.0);
    let away = HillshadeParams {
        azimuth_deg: 90.0,
        altitude_deg: 5.0,
        z_factor: 1.0,
    };
    assert_eq!(compute_hillshade(&dem, away).unwrap()[12], Some(0.0));
}

#[test]
fn hillshade_propagates_nodata_through_3x3_neighbourhood() {
    let mut dem = plane_dem(10, 8, 30.0, 0.01, 0.02, 100.0);
    dem.data[5 * 10 + 4] = dem.nodata; // (col 4, row 5)
    dem.data[0] = f64::NAN; // (col 0, row 0)
    let shade = compute_hillshade(&dem, HillshadeParams::default()).expect("hillshade");
    for row in 0..8usize {
        for col in 0..10usize {
            let near_nodata = col.abs_diff(4) <= 1 && row.abs_diff(5) <= 1;
            let near_nan = col <= 1 && row <= 1;
            assert_eq!(
                shade[row * 10 + col].is_none(),
                near_nodata || near_nan,
                "({col},{row})"
            );
        }
    }
}

#[test]
fn hillshade_rejects_invalid_parameters_and_dem() {
    let dem = plane_dem(4, 4, 10.0, 0.0, 0.0, 0.0);
    let base = HillshadeParams::default();
    let bad = [
        HillshadeParams {
            altitude_deg: 90.5,
            ..base
        },
        HillshadeParams {
            altitude_deg: -0.1,
            ..base
        },
        HillshadeParams {
            altitude_deg: f64::NAN,
            ..base
        },
        HillshadeParams {
            azimuth_deg: f64::INFINITY,
            ..base
        },
        HillshadeParams {
            z_factor: 0.0,
            ..base
        },
        HillshadeParams {
            z_factor: -1.0,
            ..base
        },
        HillshadeParams {
            z_factor: f64::NAN,
            ..base
        },
    ];
    for p in bad {
        assert!(
            compute_hillshade(&dem, p).is_err(),
            "{p:?} must be rejected"
        );
        assert!(p.validate().is_err());
    }
    assert!(base.validate().is_ok());
    let mut short = dem.clone();
    short.data.pop();
    assert!(compute_hillshade(&short, base).is_err());
    let mut zero_cell = dem;
    zero_cell.cellsize = 0.0;
    assert!(compute_hillshade(&zero_cell, base).is_err());
}

/// 101x11 flat DEM at 10 m with an optional 100 m wall along column 50 (x center 505).
fn ridge_dem(wall: bool) -> DemGrid {
    let (ncols, nrows) = (101, 11);
    let mut data = vec![0.0; ncols * nrows];
    if wall {
        for row in 0..nrows {
            data[row * ncols + 50] = 100.0;
        }
    }
    DemGrid {
        ncols,
        nrows,
        xllcorner: 0.0,
        yllcorner: 0.0,
        cellsize: 10.0,
        nodata: -9999.0,
        data,
    }
}

#[test]
fn line_of_sight_clear_over_flat_terrain() {
    let dem = ridge_dem(false);
    let r = line_of_sight(&dem, [5.0, 55.0], 2.0, [1005.0, 55.0], 2.0, 10.0).expect("los");
    assert!(r.visible);
    assert_eq!(r.distance_m, 1000.0);
    assert_eq!(r.first_obstruction_t, None);
    assert_eq!(r.max_obstruction_m, 0.0);
    assert_eq!(r.sample_count, 99);

    // Ground-level sightline over flat ground is grazing, not obstructed.
    let g = line_of_sight(&dem, [5.0, 55.0], 0.0, [1005.0, 55.0], 0.0, 7.0).expect("los");
    assert!(g.visible);
    assert_eq!(g.sample_count, (1000.0_f64 / 7.0).ceil() as usize - 1);

    // Coincident endpoints are trivially visible.
    let same = line_of_sight(&dem, [300.0, 40.0], 1.5, [300.0, 40.0], 1.5, 5.0).expect("los");
    assert!(same.visible);
    assert_eq!((same.distance_m, same.sample_count), (0.0, 0));
}

#[test]
fn line_of_sight_blocked_by_ridge_and_cleared_by_tall_observer() {
    let dem = ridge_dem(true);
    let r = line_of_sight(&dem, [5.0, 55.0], 2.0, [1005.0, 55.0], 2.0, 10.0).expect("los");
    assert!(!r.visible);
    assert_eq!(r.first_obstruction_t, Some(0.5));
    assert!(
        (r.max_obstruction_m - 98.0).abs() < 1e-12,
        "{}",
        r.max_obstruction_m
    );
    assert_eq!(r.sample_count, 99);

    // Reverse direction is symmetric.
    let back = line_of_sight(&dem, [1005.0, 55.0], 2.0, [5.0, 55.0], 2.0, 10.0).expect("los");
    assert!(!back.visible);
    assert_eq!(back.first_obstruction_t, Some(0.5));

    // A 1000 m mast puts the sightline at ~501 m above the wall.
    let tall = line_of_sight(&dem, [5.0, 55.0], 1000.0, [1005.0, 55.0], 2.0, 10.0).expect("los");
    assert!(tall.visible);
    assert_eq!(tall.max_obstruction_m, 0.0);

    // Diagonal ray crossing the wall with sub-cell steps is still blocked.
    let diag = line_of_sight(&dem, [5.0, 5.0], 2.0, [1005.0, 105.0], 2.0, 2.5).expect("los");
    assert!(!diag.visible);
    let t = diag.first_obstruction_t.expect("obstructed");
    assert!(t > 0.45 && t < 0.5, "first obstruction t={t}");
}

#[test]
fn line_of_sight_rejects_invalid_inputs_and_nodata() {
    let dem = ridge_dem(true);
    let ok = |o: [f64; 2], t: [f64; 2], step: f64| line_of_sight(&dem, o, 2.0, t, 2.0, step);
    for step in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        assert!(
            ok([5.0, 55.0], [1005.0, 55.0], step).is_err(),
            "step {step}"
        );
    }
    assert!(ok([f64::NAN, 55.0], [1005.0, 55.0], 10.0).is_err());
    assert!(ok([5.0, 55.0], [1005.0, f64::INFINITY], 10.0).is_err());
    assert!(
        ok([-5.0, 55.0], [1005.0, 55.0], 10.0).is_err(),
        "observer outside"
    );
    assert!(
        ok([5.0, 55.0], [2000.0, 55.0], 10.0).is_err(),
        "target outside"
    );
    assert!(line_of_sight(&dem, [5.0, 55.0], f64::NAN, [1005.0, 55.0], 2.0, 10.0).is_err());

    let mut holey = ridge_dem(false);
    holey.data[5 * 101 + 30] = holey.nodata;
    // The wall DEM has no holes, so the same ray succeeds (blocked, not an error).
    assert!(!ok([5.0, 55.0], [1005.0, 55.0], 10.0).expect("los").visible);
    let err = line_of_sight(&holey, [5.0, 55.0], 2.0, [1005.0, 55.0], 2.0, 10.0)
        .expect_err("NODATA on ray");
    assert!(err.contains("NODATA"), "{err}");
    assert!(line_of_sight(&holey, [305.0, 55.0], 2.0, [1005.0, 55.0], 2.0, 10.0).is_err());
    // A ray that avoids the hole is fine.
    assert!(line_of_sight(&holey, [5.0, 5.0], 2.0, [1005.0, 5.0], 2.0, 10.0).is_ok());
}
