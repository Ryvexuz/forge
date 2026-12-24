//! Compare new live terrain to the generator in metres. Raster bounds span
//! all cells. The local mesh and default transect join the cell centres.

#[path = "../src/live_adapters/geo_terrain.rs"]
pub mod geo_terrain;
mod scratch;

use std::{fs, path::PathBuf};

use asset_db::AssetDb;
use desktop_studio::{DesktopStudioApp, geo_terrain_bridge as bridge, studio_shell::StudioId};
use foundation::json::{JsonValue, parse_json};
use geo_terrain::{
    PresetTerrain, decode_imported_terrain_grid, encode_imported_terrain_grid, geo_terrain_spec,
    terrain_from_preset,
};
use gis_core::{DemGrid, GeoRaster};
use live_link::generate_synthetic_dem_ascii;

const PRESETS: [&str; 3] = ["alpine_ridge", "volcanic_caldera", "river_canyon"];
const SYNTHETIC_X: f64 = 595_600.0;
const SYNTHETIC_Y: f64 = 5_181_050.0;
const CRS: &str = "EPSG:32610";

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        Self(scratch::create_dir(std::env::temp_dir(), "preset-extent"))
    }

    fn project(&self) -> DesktopStudioApp {
        let mut app = DesktopStudioApp::new_cpu_preview();
        app.select_studio(StudioId::Geo);
        app.save_project_as(&self.0.join("extent.bssession"))
            .unwrap();
        app
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn generated(name: &str, n: usize, seed: u64) -> DemGrid {
    let ascii = generate_synthetic_dem_ascii(name, n, seed).unwrap();
    let dem = DemGrid::from_ascii_grid(&ascii).unwrap();
    assert_eq!((dem.xllcorner, dem.yllcorner, dem.cellsize), (0., 0., 10.));
    dem
}

#[test]
fn adapter_takes_spacing_from_the_generator_and_scales_only_relief() {
    for name in PRESETS {
        for (n, scale) in [(2, 7.), (9, 14.), (33, 28.), (256, 21.)] {
            let source = generated(name, n, 7123);
            let terrain = terrain_from_preset(&PresetTerrain {
                asset_name: "sample".into(),
                preset_name: name.into(),
                seed: 7123,
                elevation_scale: scale,
                ncols: n,
                nrows: n,
            })
            .unwrap();
            assert_eq!((terrain.ncols, terrain.nrows), (source.ncols, source.nrows));
            assert_eq!(terrain.crs, CRS);
            assert_eq!(
                (terrain.xllcorner, terrain.yllcorner),
                (SYNTHETIC_X, SYNTHETIC_Y)
            );
            assert_eq!(terrain.cellsize_m, source.cellsize, "{name}, n={n}");
            let low = source.data.iter().copied().fold(f64::INFINITY, f64::min);
            assert_eq!(terrain.elevations_m.len(), n * n);
            for (&z, &original) in terrain.elevations_m.iter().zip(&source.data) {
                if scale == 14. {
                    assert_eq!(z.to_bits(), original.to_bits());
                } else {
                    assert!(((z - low) * 14. - (original - low) * scale).abs() < 1e-9);
                }
            }
            let bytes = encode_imported_terrain_grid(&terrain);
            assert_eq!(decode_imported_terrain_grid(&bytes).unwrap(), terrain);
        }
    }
}

/// Separable Horn stencil. Average three east and north differences with
/// weights 1:2:1 using the actual baseline on the outer edges.
fn slopes(dem: &DemGrid) -> [f64; 3] {
    let (mut low, mut high, mut total) = (f64::INFINITY, 0.0_f64, 0.0);
    let at = |x: usize, y: usize| dem.data[y * dem.ncols + x];
    for y in 0..dem.nrows {
        let (n, s) = (y.saturating_sub(1), (y + 1).min(dem.nrows - 1));
        for x in 0..dem.ncols {
            let (w, e) = (x.saturating_sub(1), (x + 1).min(dem.ncols - 1));
            let mut dx = 0.0;
            let mut dy = 0.0;
            for (col, row, weight) in [(w, n, 0.25), (x, y, 0.5), (e, s, 0.25)] {
                dx += weight * (at(e, row) - at(w, row)) / (e - w) as f64;
                dy += weight * (at(col, n) - at(col, s)) / (s - n) as f64;
            }
            let angle = dx.hypot(dy).atan2(dem.cellsize).to_degrees();
            low = low.min(angle);
            high = high.max(angle);
            total += angle;
        }
    }
    [low, high, total / dem.data.len() as f64]
}

fn number(value: &JsonValue, key: &str) -> f64 {
    value.get(key).and_then(JsonValue::as_f64).unwrap()
}

fn check_artifacts(db: &AssetDb, name: &str, source: &DemGrid) {
    let text = |file: &str| {
        let record = db
            .get_by_uri(&format!("geo://terrain/{name}/{file}"))
            .unwrap();
        std::str::from_utf8(&record.payload).unwrap()
    };
    let metadata = parse_json(text("metadata.json")).unwrap();
    let grid = metadata.get("grid").unwrap();
    let bounds = grid.get("bounds").unwrap();
    let step = source.cellsize;
    let (nx, ny) = (source.ncols, source.nrows);
    assert_eq!(number(grid, "cellsize_m"), step, "{name}");
    assert_eq!(number(grid, "vertical_exaggeration"), 1.);
    assert_eq!(
        metadata.get("crs").unwrap().get("code").unwrap().as_str(),
        Some(CRS)
    );
    assert_eq!(number(grid, "xllcorner"), SYNTHETIC_X);
    assert_eq!(number(grid, "yllcorner"), SYNTHETIC_Y);
    assert_eq!(number(bounds, "min_x"), SYNTHETIC_X);
    assert_eq!(number(bounds, "min_y"), SYNTHETIC_Y);
    assert_eq!(number(bounds, "max_x"), SYNTHETIC_X + nx as f64 * step);
    assert_eq!(number(bounds, "max_y"), SYNTHETIC_Y + ny as f64 * step);
    let span = ((nx - 1) as f64 * step).hypot((ny - 1) as f64 * step);
    let transect = metadata.get("transect").unwrap();
    assert!((number(transect, "total_distance_m") - span).abs() < 1e-6);
    let stats = metadata.get("slope_hillshade").unwrap();
    for (key, angle) in ["min_slope_deg", "max_slope_deg", "mean_slope_deg"]
        .into_iter()
        .zip(slopes(source))
    {
        let value = number(stats, key);
        assert!(
            (value - angle).abs() < 1e-9,
            "{name} {key} {value} vs {angle}"
        );
    }
    let mut vertices = text("terrain.obj")
        .lines()
        .filter_map(|s| s.strip_prefix("v "));
    for (i, &z) in source.data.iter().enumerate() {
        let mut xyz = vertices
            .next()
            .unwrap()
            .split_whitespace()
            .map(|v| v.parse::<f64>().unwrap());
        assert_eq!(xyz.next(), Some((i % nx) as f64 * step));
        assert_eq!(xyz.next(), Some((ny - 1 - i / nx) as f64 * step));
        assert!((xyz.next().unwrap() - z).abs() < 1e-6);
        assert_eq!(xyz.next(), None);
    }
    assert!(vertices.next().is_none());
}

#[test]
fn every_live_preset_matches_generated_extent_slopes_and_north_first_vertices() {
    let dir = Scratch::new();
    let mut app = dir.project();
    for preset in PRESETS {
        assert_eq!(app.workspace.interactive.geo.preset_name(), preset);
        let source = generated(preset, 33, app.workspace.interactive.geo.seed);
        for multiplier in [1., 2.] {
            let name = format!("{preset}_{multiplier}");
            app.workspace.interactive.geo.elevation_scale = (14. * multiplier) as f32;
            app.run_geo_live_terrain(&name, None).unwrap();
            let mut expected = source.clone();
            let low = source.data.iter().copied().fold(f64::INFINITY, f64::min);
            for z in &mut expected.data {
                *z = low + (*z - low) * multiplier;
            }
            check_artifacts(&app.workspace.context.doc.db, &name, &expected);
        }
        app.workspace.interactive.geo.cycle_preset();
    }
}

#[test]
fn preset_labels_its_synthetic_origin_in_the_live_reply_and_status() {
    let dir = Scratch::new();
    let mut app = dir.project();
    let reply = app.run_geo_live_terrain("ridge", None).unwrap();
    assert!(
        reply.contains("source=preset;preset=alpine_ridge"),
        "{reply}"
    );
    assert!(reply.contains("origin=synthetic"), "{reply}");
    assert!(
        reply.split(';').any(|field| field == "cellsize_m=10"),
        "{reply}"
    );
    assert!(
        app.mode_status.contains("synthetic origin"),
        "{}",
        app.mode_status
    );
    assert!(app.mode_status.contains("no imported terrain"));
}

#[test]
fn cached_30_m_grid_is_read_verbatim_even_with_a_preset_name_and_origin() {
    // A BSGEOG01 cache assembled independently of today's writer. Each
    // eastward step rises 30 m, yielding a 45 degree slope at 30 m spacing.
    let mut bytes = b"BSGEOG01\x0c\0\0\0alpine_ridge\x0a\0\0\0EPSG:32610".to_vec();
    bytes.extend_from_slice(&3_u32.to_le_bytes());
    bytes.extend_from_slice(&3_u32.to_le_bytes());
    let heights = [0., 30., 60., 0., 30., 60., 0., 30., 60.];
    for x in [SYNTHETIC_X, SYNTHETIC_Y, 30.].into_iter().chain(heights) {
        bytes.extend_from_slice(&x.to_le_bytes());
    }
    let old = decode_imported_terrain_grid(&bytes).unwrap();
    assert_eq!(old.cellsize_m, 30.);
    assert_eq!(old.elevations_m, heights);
    assert_eq!(encode_imported_terrain_grid(&old), bytes);
    let spec = geo_terrain_spec!(bridge, old);
    let dir = Scratch::new();
    let report = bridge::run_geo_terrain_bridge(&spec, &dir.0, &mut AssetDb::new()).unwrap();
    assert_eq!(report.cellsize_m, 30.);
    assert_eq!(report.bounds.max_x - report.bounds.min_x, 90.);
    assert_eq!(report.bounds.max_y - report.bounds.min_y, 90.);
    assert_eq!(report.mesh.aabb.max, [60., 60., 60.]);
    assert!((report.slope_hillshade.mean_slope_deg - 45.).abs() < 1e-9);
}

#[test]
fn explicit_geotiff_at_the_same_origin_keeps_its_declared_spacing() {
    let dir = Scratch::new();
    let mut app = dir.project();
    let mut dem = generated("river_canyon", 9, 38);
    dem.xllcorner = SYNTHETIC_X;
    dem.yllcorner = SYNTHETIC_Y;
    dem.cellsize = 30.;
    // The GeoTIFF writer stores a Float32 band. Compare the actual band
    // samples independently of the original ASCII decimal representation.
    for z in &mut dem.data {
        *z = f64::from(*z as f32);
    }
    let path = dir.0.join("river_canyon.tif");
    GeoRaster::from_dem_grid(&dem, CRS)
        .unwrap()
        .write_geotiff(&path)
        .unwrap();
    let reply = app.run_geo_live_terrain("survey", Some(&path)).unwrap();
    assert!(!reply.contains("origin=synthetic"));
    assert!(!app.mode_status.contains("synthetic origin"));
    check_artifacts(&app.workspace.context.doc.db, "survey", &dem);
}
