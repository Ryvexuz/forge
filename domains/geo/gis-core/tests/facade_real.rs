use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use foundation::vec::{DVec2, DVec3};
use gis_core::facade::{CrsTransform, GeoBounds, GeoGeometry, GeoRaster, GeoVector};
use gis_core::{DemGrid, LonLat, OsmDataset, vincenty_distance_m};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "gis_core_facade_{tag}_{}_{seq}",
            std::process::id()
        ));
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

fn test_data_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("test_data")
}

#[test]
fn geo_raster_loads_real_geotiff_samples_bilinear_and_bridges_dem_grid() {
    let tif = test_data_dir().join("mt_rainier_patch_utm10n.tif");
    let raster = GeoRaster::open(&tif).expect("open real GeoTIFF DEM");

    assert_eq!(raster.dims(), (65, 65));
    assert_eq!(raster.crs_code(), Some("EPSG:32610"));
    assert_eq!(raster.crs().epsg(), Some(32610));
    assert!(!raster.crs().is_geographic);
    assert!(!raster.crs_wkt().is_empty());
    assert_eq!(raster.nodata(), Some(-9999.0));

    let (px_w, px_h) = raster.pixel_size();
    assert!((px_w - 30.0).abs() < 1e-9 && (px_h - 30.0).abs() < 1e-9);

    let bounds = raster.bounds();
    assert!((bounds.min_x - 595_600.0).abs() < 1e-6);
    assert!((bounds.max_x - 597_550.0).abs() < 1e-6);
    assert!((bounds.min_y - 5_181_050.0).abs() < 1e-6);
    assert!((bounds.max_y - 5_183_000.0).abs() < 1e-6);

    let (min_z, max_z) = raster.min_max_elevation().expect("valid min/max elevation");
    assert!(
        min_z > 1300.0 && min_z < 1350.0 && max_z > 2100.0 && max_z < 2160.0,
        "unexpected DEM elevation range: {min_z}..{max_z}"
    );

    // Exact match at cell centers
    for &(col, row) in &[(0, 0), (32, 32), (64, 64), (17, 41), (50, 12)] {
        let (cx, cy) = raster.cell_center(col, row);
        let raw = raster.elev_at(col, row).expect("valid cell elevation");
        let sampled = raster
            .sample_bilinear(cx, cy)
            .expect("bilinear sample at cell center");
        assert!(
            (sampled - raw).abs() < 1e-9,
            "cell ({col},{row}) center mismatch: sampled={sampled} raw={raw}"
        );
    }

    // Midpoint between 4 cell centers equals their arithmetic mean
    let (c0x, c0y) = raster.cell_center(20, 25);
    let (c1x, c1y) = raster.cell_center(21, 26);
    let mid_x = 0.5 * (c0x + c1x);
    let mid_y = 0.5 * (c0y + c1y);
    let expected_mid = 0.25
        * (raster.elev_at(20, 25).unwrap()
            + raster.elev_at(21, 25).unwrap()
            + raster.elev_at(20, 26).unwrap()
            + raster.elev_at(21, 26).unwrap());
    let actual_mid = raster
        .sample_bilinear(mid_x, mid_y)
        .expect("midpoint bilinear sample");
    assert!(
        (actual_mid - expected_mid).abs() < 1e-9,
        "midpoint mismatch: actual={actual_mid} expected={expected_mid}"
    );

    // Out-of-bounds queries return None
    assert!(
        raster
            .sample_bilinear(bounds.min_x - 1.0, bounds.center().1)
            .is_none()
    );
    assert!(
        raster
            .sample_bilinear(bounds.center().0, bounds.max_y + 1.0)
            .is_none()
    );

    // WGS84 bounds and point query match native PROJ transform
    let wgs_bounds = raster.bounds_wgs84().expect("bounds_wgs84");
    assert!(wgs_bounds.min_x < -121.74 && wgs_bounds.max_x > -121.73);
    assert!(wgs_bounds.min_y > 46.77 && wgs_bounds.max_y < 46.80);

    let (center_x, center_y) = bounds.center();
    let utm_to_wgs = CrsTransform::new("EPSG:32610", "EPSG:4326").expect("UTM10N -> WGS84");
    let (center_lon, center_lat) = utm_to_wgs
        .transform_point(center_x, center_y)
        .expect("transform center");
    let z_utm = raster
        .sample_bilinear(center_x, center_y)
        .expect("center UTM");
    let z_wgs = raster
        .sample_wgs84(center_lon, center_lat)
        .expect("sample_wgs84")
        .expect("center inside raster");
    assert!(
        (z_utm - z_wgs).abs() < 1e-5,
        "UTM vs WGS84 sample drift: {z_utm} vs {z_wgs}"
    );

    // Slope/aspect gradient check
    let (slope_rad, aspect_rad) = raster
        .slope_aspect_rad(center_x, center_y)
        .expect("slope_aspect_rad");
    assert!(
        slope_rad > 0.01 && slope_rad < 1.2,
        "unexpected slope_rad={slope_rad}"
    );
    assert!(aspect_rad.is_finite() && (0.0..std::f64::consts::TAU).contains(&aspect_rad));

    // DemGrid bridge parity & GeoTIFF write/reload roundtrip
    let dem = raster.to_dem_grid().expect("GeoRaster -> DemGrid");
    assert_eq!((dem.ncols, dem.nrows), (65, 65));
    for step_y in 1..8 {
        for step_x in 1..8 {
            let x = bounds.min_x + bounds.width() * (step_x as f64 / 8.0);
            let y = bounds.min_y + bounds.height() * (step_y as f64 / 8.0);
            let zr = raster.sample_bilinear(x, y).expect("GeoRaster sample");
            let zd = dem.sample_bilinear(x, y).expect("DemGrid sample");
            assert!(
                (zr - zd).abs() < 1e-9,
                "GeoRaster vs DemGrid drift at ({x},{y}): {zr} vs {zd}"
            );
        }
    }

    let tmp = TempDir::new("roundtrip");
    let rt_path = tmp.path().join("roundtrip_utm10n.tif");
    let rebuilt = GeoRaster::from_dem_grid(&dem, "EPSG:32610").expect("from_dem_grid");
    rebuilt.write_geotiff(&rt_path).expect("write_geotiff");
    let reloaded = GeoRaster::open(&rt_path).expect("reopen written GeoTIFF");
    assert_eq!(reloaded.dims(), raster.dims());
    assert_eq!(reloaded.crs().epsg(), Some(32610));
    for row in 0..65 {
        for col in 0..65 {
            let a = raster.elev_at(col, row).unwrap();
            let b = reloaded.elev_at(col, row).unwrap();
            assert!(
                (a - b).abs() < 1e-3,
                "GeoTIFF roundtrip mismatch at ({col},{row}): {a} vs {b}"
            );
        }
    }
}

#[test]
fn geo_raster_nodata_handling_and_gdal_warp_reprojection() {
    let tmp = TempDir::new("nodata_warp");

    // 1. Nodata isolation test: one interior NODATA cell returns None without poisoning far cells
    let mut data = vec![500.0_f64; 16];
    for r in 0..4 {
        for c in 0..4 {
            data[r * 4 + c] = 500.0 + (c as f64) * 10.0 + (r as f64) * 20.0;
        }
    }
    data[5] = -9999.0; // NODATA at (col=1, row=1) in 4x4 grid
    let dem = DemGrid {
        ncols: 4,
        nrows: 4,
        xllcorner: 500_000.0,
        yllcorner: 5_000_000.0,
        cellsize: 25.0,
        nodata: -9999.0,
        data,
    };
    let nodata_tif = tmp.path().join("nodata_patch.tif");
    GeoRaster::from_dem_grid(&dem, "EPSG:32610")
        .expect("from_dem_grid")
        .write_geotiff(&nodata_tif)
        .expect("write nodata tif");
    let loaded = GeoRaster::open(&nodata_tif).expect("open nodata tif");
    assert!(loaded.elev_at(1, 1).is_none());
    let (nd_x, nd_y) = loaded.cell_center(1, 1);
    assert!(loaded.sample_bilinear(nd_x, nd_y).is_none());
    let (ok_x, ok_y) = loaded.cell_center(3, 3);
    let ok_z = loaded.sample_bilinear(ok_x, ok_y).expect("valid far cell");
    assert!((ok_z - (500.0 + 30.0 + 60.0)).abs() < 1e-3);

    // 2. Real GDALWarp reprojection of the Mount Rainier patch (EPSG:32610 -> EPSG:4326)
    let src_tif = test_data_dir().join("mt_rainier_patch_utm10n.tif");
    let src = GeoRaster::open(&src_tif).expect("open source DEM");
    let warped_tif = tmp.path().join("mt_rainier_wgs84.tif");
    let warped = GeoRaster::reproject_file(&src_tif, &warped_tif, "EPSG:4326", None)
        .expect("GDALWarp to EPSG:4326");
    assert_eq!(warped.crs().epsg(), Some(4326));
    assert!(warped.crs().is_geographic);

    // Sample 9 interior points in WGS84 and verify warped DEM matches source UTM10N DEM closely
    let src_bounds = src.bounds();
    let xf = CrsTransform::new("EPSG:32610", "EPSG:4326").expect("32610 -> 4326");
    for iy in 2..=4 {
        for ix in 2..=4 {
            let ux = src_bounds.min_x + src_bounds.width() * (ix as f64 / 6.0);
            let uy = src_bounds.min_y + src_bounds.height() * (iy as f64 / 6.0);
            let (lon, lat) = xf.transform_point(ux, uy).expect("transform point");
            let z_src = src.sample_bilinear(ux, uy).expect("src elevation");
            let z_warp = warped.sample_bilinear(lon, lat).expect("warped elevation");
            assert!(
                (z_src - z_warp).abs() < 2.0,
                "warped DEM drift at ({lon},{lat}): src={z_src} warped={z_warp}"
            );
        }
    }
}

#[test]
fn geo_vector_loads_geojson_gpkg_and_osm_and_reprojects_into_dem_bounds() {
    let dem =
        GeoRaster::open(&test_data_dir().join("mt_rainier_patch_utm10n.tif")).expect("open DEM");
    let dem_bounds = dem.bounds();

    // 1. GeoJSON in EPSG:4326 -> inspect native & reprojected into EPSG:32610
    let gj_path = test_data_dir().join("mt_rainier_patch_features.geojson");
    let gj_raw = GeoVector::open(&gj_path).expect("open GeoJSON");
    assert_eq!(gj_raw.layers.len(), 1);
    assert_eq!(gj_raw.feature_count(), 9);
    assert_eq!(gj_raw.layers[0].crs_code(), Some("EPSG:4326"));

    let gj_utm = GeoVector::open_reprojected(&gj_path, "EPSG:32610")
        .expect("open_reprojected GeoJSON -> UTM10N");
    assert_eq!(gj_utm.feature_count(), 9);
    assert_eq!(gj_utm.layers[0].crs_code(), Some("EPSG:32610"));

    let mut highway_count = 0;
    let mut waterway_count = 0;
    let mut building_count = 0;
    let mut saw_point = false;
    let mut saw_line = false;
    let mut saw_polygon = false;
    let mut panorama_pt: Option<(f64, f64)> = None;

    for feat in gj_utm.all_features() {
        let fb = feat.bounds().expect("feature bounds");
        assert!(
            dem_bounds.contains(fb.min_x, fb.min_y) && dem_bounds.contains(fb.max_x, fb.max_y),
            "reprojected feature {:?} bounds {fb:?} outside DEM {dem_bounds:?}",
            feat.name()
        );
        if feat.highway().is_some() {
            highway_count += 1;
        }
        if feat.waterway().is_some() {
            waterway_count += 1;
        }
        if feat.building().is_some() {
            building_count += 1;
        }
        match &feat.geometry {
            GeoGeometry::Point(pt) => {
                saw_point = true;
                if feat.name() == Some("Panorama Point") {
                    panorama_pt = Some(*pt);
                }
            }
            GeoGeometry::LineString(pts) => {
                assert!(pts.len() >= 2);
                saw_line = true;
            }
            GeoGeometry::Polygon { exterior, .. } => {
                assert!(exterior.len() >= 4);
                saw_polygon = true;
            }
            _ => {}
        }
    }
    assert_eq!(highway_count, 3);
    assert_eq!(waterway_count, 3); // Edith Creek, Paradise River, Myrtle Falls
    assert_eq!(building_count, 1); // Paradise Inn
    assert!(saw_point && saw_line && saw_polygon);

    let (px, py) = panorama_pt.expect("Panorama Point present");
    let peak_elev = dem.sample_bilinear(px, py).expect("DEM elevation at peak");
    assert!(
        peak_elev > 2050.0,
        "expected Panorama Point peak > 2050 m, got {peak_elev}"
    );

    // 2. Multi-layer GeoPackage (.gpkg) reprojected into EPSG:32610
    let gpkg_path = test_data_dir().join("mt_rainier_patch_features.gpkg");
    let gpkg = GeoVector::open_reprojected(&gpkg_path, "EPSG:32610")
        .expect("open_reprojected GPKG -> UTM10N");
    assert_eq!(gpkg.layers.len(), 3);
    assert_eq!(gpkg.layer("roads").expect("roads layer").features.len(), 3);
    assert_eq!(
        gpkg.layer("waterways")
            .expect("waterways layer")
            .features
            .len(),
        2
    );
    assert_eq!(
        gpkg.layer("landmarks")
            .expect("landmarks layer")
            .features
            .len(),
        4
    );
    let gpkg_bounds = gpkg.bounds().expect("GPKG bounds");
    assert!(
        dem_bounds.contains(gpkg_bounds.min_x, gpkg_bounds.min_y)
            && dem_bounds.contains(gpkg_bounds.max_x, gpkg_bounds.max_y),
        "GPKG bounds {gpkg_bounds:?} outside DEM {dem_bounds:?}"
    );

    // 3. OpenStreetMap XML (.osm) via GDAL OGR OSM driver AND pure-Rust OsmDataset
    let osm_path = test_data_dir().join("mt_rainier_patch_features.osm");
    let osm_vec = GeoVector::open_reprojected(&osm_path, "EPSG:32610")
        .expect("open_reprojected OSM -> UTM10N");
    let osm_names: Vec<&str> = osm_vec.all_features().filter_map(|f| f.name()).collect();
    assert!(
        osm_names.contains(&"Paradise Valley Rd"),
        "missing road in OGR OSM features: {osm_names:?}"
    );
    assert!(
        osm_names.contains(&"Edith Creek"),
        "missing waterway in OGR OSM features: {osm_names:?}"
    );
    assert!(
        osm_names.contains(&"Paradise Inn"),
        "missing building in OGR OSM features: {osm_names:?}"
    );
    assert!(
        osm_names.contains(&"Panorama Point"),
        "missing peak POI in OGR OSM features: {osm_names:?}"
    );
    let peak_feat = osm_vec
        .all_features()
        .find(|f| f.name() == Some("Panorama Point"))
        .expect("Panorama Point in OSM");
    assert_eq!(
        peak_feat.natural(),
        Some("peak"),
        "expected other_tags HSTORE natural=peak parsed: {:?}",
        peak_feat.properties
    );

    let osm_xml = fs::read_to_string(&osm_path).expect("read .osm XML");
    let osm_ds = OsmDataset::from_xml(&osm_xml).expect("parse .osm via OsmDataset");
    assert!(!osm_ds.nodes.is_empty() && osm_ds.ways.len() >= 7);
}

#[test]
fn crs_transform_points_bounds_batches_and_error_paths() {
    let xf = CrsTransform::new("EPSG:4326", "EPSG:32610").expect("4326 -> 32610");
    assert_eq!(xf.source_crs(), "EPSG:4326");
    assert_eq!(xf.target_crs(), "EPSG:32610");

    let paradise = LonLat::new(-121.7347, 46.7866);
    let (e, n) = xf.forward_lonlat(paradise).expect("forward_lonlat");
    assert!(e > 595_000.0 && e < 598_000.0 && n > 5_180_000.0 && n < 5_184_000.0);
    let rt = xf.inverse_to_lonlat(e, n).expect("inverse_to_lonlat");
    assert!(
        (rt.lon_deg - paradise.lon_deg).abs() < 1e-8
            && (rt.lat_deg - paradise.lat_deg).abs() < 1e-8
    );

    // 3D transform preserves elevation Z
    let p3 = xf
        .forward_3d(DVec3::new(paradise.lon_deg, paradise.lat_deg, 1650.25))
        .expect("forward_3d");
    assert!((p3.z - 1650.25).abs() < 1e-6);
    let p3_rt = xf.inverse_3d(p3).expect("inverse_3d");
    assert!((p3_rt.x - paradise.lon_deg).abs() < 1e-8 && (p3_rt.z - 1650.25).abs() < 1e-6);

    // Bounds transform & roundtrip containment
    let wgs_box = GeoBounds::new(-121.75, 46.77, -121.72, 46.80);
    let utm_box = xf.transform_bounds(wgs_box).expect("transform_bounds");
    assert!(utm_box.width() > 2000.0 && utm_box.height() > 3000.0);
    let wgs_rt = xf.inverse_bounds(utm_box).expect("inverse_bounds");
    assert!(wgs_rt.min_x <= wgs_box.min_x + 1e-5 && wgs_rt.max_x >= wgs_box.max_x - 1e-5);
    assert!(wgs_rt.min_y <= wgs_box.min_y + 1e-5 && wgs_rt.max_y >= wgs_box.max_y - 1e-5);

    // Batch DVec2 in-place roundtrip
    let mut pts = vec![DVec2::new(-121.74, 46.78), DVec2::new(-121.73, 46.79)];
    let orig = pts.clone();
    xf.forward_dvec2_in_place(&mut pts).expect("forward_dvec2");
    xf.inverse_dvec2_in_place(&mut pts).expect("inverse_dvec2");
    for (a, b) in pts.iter().zip(orig.iter()) {
        assert!((a.x - b.x).abs() < 1e-8 && (a.y - b.y).abs() < 1e-8);
    }

    // Geodesic parity against pure-Rust Vincenty
    let seattle = LonLat::new(-122.3321, 47.6062);
    let geod = CrsTransform::geodesic_wgs84(paradise, seattle).expect("geodesic_wgs84");
    let vinc = vincenty_distance_m(paradise, seattle);
    assert!((geod.distance_m - vinc).abs() < 0.05);

    // Negative / fail-closed error paths
    assert!(CrsTransform::new("EPSG:99999999", "EPSG:4326").is_err());

    let tmp = TempDir::new("neg");
    assert!(GeoRaster::open(&tmp.path().join("missing.tif")).is_err());
    assert!(GeoVector::open(&tmp.path().join("missing.geojson")).is_err());

    let bad_tif = tmp.path().join("corrupt.tif");
    fs::write(&bad_tif, b"corrupt non-geotiff bytes").expect("write bad tif");
    assert!(GeoRaster::open(&bad_tif).is_err());

    let bad_gj = tmp.path().join("corrupt.geojson");
    fs::write(&bad_gj, b"{ not valid geojson").expect("write bad geojson");
    assert!(GeoVector::open(&bad_gj).is_err());
}
