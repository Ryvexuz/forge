#[path = "../src/live_adapters/geo_terrain.rs"]
mod geo_terrain;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use asset_db::AssetDb;
use desktop_studio::geo_real_import::{GeoImportConfig, import_geo_dataset};
use desktop_studio::geo_terrain_bridge as bridge;
use desktop_studio::geo_terrain_bridge::{TerrainDemSource, run_geo_terrain_bridge};
use geo_terrain::{
    GeoTerrainAdapterError, geo_terrain_spec, terrain_from_geotiff_with_unit, terrain_from_raster,
};
use gis_core::DemGrid;
use gis_core::facade::GeoRaster;

static DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let id = DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "forge_live_geo_terrain_{}_{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp test dir");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// 4x3 grid with exactly representable samples, asymmetric in both axes.
fn small_dem() -> DemGrid {
    DemGrid {
        ncols: 4,
        nrows: 3,
        xllcorner: 595_600.0,
        yllcorner: 5_181_050.0,
        cellsize: 30.0,
        nodata: -9999.0,
        data: vec![
            100.0, 101.5, 103.25, 107.0, //
            90.0, 92.5, 95.75, 99.0, //
            -12.5, 0.0, 4.125, 8.0,
        ],
    }
}

fn write_dem(path: &Path, dem: &DemGrid, crs: &str) {
    GeoRaster::from_dem_grid(dem, crs)
        .expect("raster")
        .write_geotiff(path)
        .expect("write GeoTIFF");
}

fn rainier_tif() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../domains/geo/gis-core/test_data/mt_rainier_patch_utm10n.tif")
}

#[test]
fn geotiff_bounds_and_elevations_match_the_source() {
    let tmp = TempDir::new();
    let path = tmp.0.join("small ridge.v2.tif");
    let dem = small_dem();
    write_dem(&path, &dem, "EPSG:32610");

    let (terrain, unit) = terrain_from_geotiff_with_unit(&path).expect("adapt");
    assert_eq!(terrain.asset_name, "small_ridge_v2");
    assert_eq!(terrain.crs, "EPSG:32610");
    assert_eq!((terrain.ncols, terrain.nrows), (4, 3));
    assert_eq!(terrain.xllcorner, dem.xllcorner);
    assert_eq!(terrain.yllcorner, dem.yllcorner);
    assert_eq!(terrain.cellsize_m, dem.cellsize);
    assert_eq!(terrain.elevations_m, dem.data);
    assert_eq!(
        terrain_from_geotiff_with_unit(&path).expect("again"),
        (terrain, unit)
    );
}

#[test]
fn spec_runs_the_bridge_on_the_real_fixture() {
    let path = rainier_tif();
    let source = GeoRaster::open(&path).expect("open fixture");
    let (terrain, _) = terrain_from_geotiff_with_unit(&path).expect("adapt");
    let spec = geo_terrain_spec!(bridge, terrain);
    let TerrainDemSource::ExplicitGrid { elevations_m, .. } = &spec.source else {
        panic!("expected an explicit grid");
    };
    assert_eq!(elevations_m.as_slice(), source.values());

    let tmp = TempDir::new();
    let mut db = AssetDb::new();
    let report = run_geo_terrain_bridge(&spec, &tmp.0.join("out"), &mut db).expect("bridge");
    assert_eq!((report.ncols, report.nrows), source.dims());
    assert_eq!(report.bounds, source.bounds());
    let (min, max) = source.min_max_elevation().expect("range");
    assert_eq!(report.elevation_stats.min_m, min);
    assert_eq!(report.elevation_stats.max_m, max);
}

#[test]
fn imported_dataset_and_path_entry_points_agree() {
    let path = rainier_tif();
    let dataset =
        import_geo_dataset(&GeoImportConfig::new(&path, Vec::new())).expect("import dataset");
    let from_dataset = terrain_from_raster(&dataset.name, &dataset.raster).expect("dataset");
    let (from_path, unit) = terrain_from_geotiff_with_unit(&path).expect("path");
    assert_eq!(dataset.raw_unit, unit);
    assert_eq!(from_dataset, from_path);
    assert_eq!(
        geo_terrain_spec!(bridge, from_dataset),
        geo_terrain_spec!(bridge, from_path)
    );
}

#[test]
fn missing_unreadable_and_unsupported_files_are_refused() {
    let tmp = TempDir::new();
    let missing = terrain_from_geotiff_with_unit(&tmp.0.join("absent.tif"));
    assert!(matches!(missing, Err(GeoTerrainAdapterError::Io(_))));
    let directory = terrain_from_geotiff_with_unit(&tmp.0);
    assert!(matches!(directory, Err(GeoTerrainAdapterError::Io(_))));

    for (name, bytes) in [
        ("empty.tif", &b""[..]),
        ("text.tif", &b"ncols 2\nnrows 2\n"[..]),
        ("truncated.tif", &b"II*\0\x08\0\0\0"[..]),
    ] {
        let path = tmp.0.join(name);
        fs::write(&path, bytes).expect("write input");
        let result = terrain_from_geotiff_with_unit(&path);
        assert!(
            matches!(result, Err(GeoTerrainAdapterError::Format(_))),
            "{name}: {result:?}"
        );
    }
}

#[test]
fn rasters_the_bridge_cannot_carry_unchanged_are_refused() {
    let mut hole = small_dem();
    hole.data[5] = hole.nodata;
    let mut too_high = small_dem();
    too_high.data[0] = 200_000.0;
    let mut too_thin = small_dem();
    too_thin.nrows = 1;
    too_thin.data.truncate(4);
    let too_wide = DemGrid {
        ncols: 257,
        nrows: 2,
        data: vec![1.0; 514],
        ..small_dem()
    };
    let geographic = DemGrid {
        xllcorner: -121.7,
        yllcorner: 46.7,
        cellsize: 0.001,
        ..small_dem()
    };

    for (label, dem, crs) in [
        ("NODATA", hole, "EPSG:32610"),
        ("elevation", too_high, "EPSG:32610"),
        ("one row", too_thin, "EPSG:32610"),
        ("too wide", too_wide, "EPSG:32610"),
        ("geographic", geographic, "EPSG:4326"),
    ] {
        let raster = GeoRaster::from_dem_grid(&dem, crs).expect("raster");
        let result = terrain_from_raster("dem", &raster);
        assert!(
            matches!(result, Err(GeoTerrainAdapterError::Raster(_))),
            "{label}: {result:?}"
        );
    }
}

#[test]
fn unsafe_asset_names_are_refused() {
    let raster = GeoRaster::from_dem_grid(&small_dem(), "EPSG:32610").expect("raster");
    let long = "a".repeat(65);
    for name in ["", "../up", "a.b", "-flag", "con", "LPT9", long.as_str()] {
        let result = terrain_from_raster(name, &raster);
        assert!(
            matches!(result, Err(GeoTerrainAdapterError::Name(_))),
            "{name:?}: {result:?}"
        );
    }
}

#[test]
fn limits_match_the_bridge() {
    assert_eq!(geo_terrain::MIN_GRID_DIM, bridge::MIN_GRID_DIM);
    assert_eq!(geo_terrain::MAX_GRID_DIM, bridge::MAX_GRID_DIM);
    assert_eq!(geo_terrain::MIN_CELL_SIZE_M, bridge::MIN_CELL_SIZE_M);
    assert_eq!(geo_terrain::MAX_CELL_SIZE_M, bridge::MAX_CELL_SIZE_M);
    assert_eq!(
        geo_terrain::MAX_ABS_ELEVATION_M,
        bridge::MAX_ABS_ELEVATION_M
    );
    assert_eq!(geo_terrain::MAX_ASSET_NAME_LEN, bridge::MAX_ASSET_NAME_LEN);
    assert_eq!(geo_terrain::MAX_CRS_LEN, bridge::MAX_CRS_LEN);
}
