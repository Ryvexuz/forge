use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use foundation::vec::{DVec2, DVec3};
use gis_core::gdal_native::{
    GdalDataType, GdalGeometry, GdalOpenFlags, GdalRuntime, OgrFieldType, OgrWkbGeometryType,
    RasterSpec, dem_cell_dvec3,
};
use gis_core::proj_native::{PjCoord, ProjContext, ProjDirection, ProjLibrary};
use gis_core::{
    DemGrid, LonLat, MercatorPoint, vincenty_distance_m, wgs84_to_utm_in_zone,
    wgs84_to_web_mercator,
};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "gis_core_native_{prefix}_{}_{}",
            std::process::id(),
            seq
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn proj_official_epsg_benchmarks_and_geodesic_vs_vincenty() {
    let lib = ProjLibrary::global().expect("load PROJ library via NativeLocator");
    let info = lib.info();
    assert!(
        info.major >= 9,
        "expected PROJ major >= 9, got {}.{}.{} ({})",
        info.major,
        info.minor,
        info.patch,
        info.version
    );

    let ctx = ProjContext::new().expect("create ProjContext with proj.db");
    let db_path = ctx.database_path().expect("proj_context_get_database_path");
    assert!(
        Path::new(&db_path).is_file(),
        "expected existing proj.db at {db_path}"
    );

    // 1. EPSG:4326 <-> EPSG:32618 (UTM 18N - New York City)
    let nyc = LonLat::new(-74.0060, 40.7128);
    let xform_18n = ctx
        .create_transform("EPSG:4326", "EPSG:32618")
        .expect("EPSG:4326 -> EPSG:32618");
    let (e18, n18) = xform_18n.forward_lonlat(nyc).expect("forward NYC UTM 18N");
    let pure_utm18 = wgs84_to_utm_in_zone(nyc, 18, true);
    let diff_18_m = ((e18 - pure_utm18.easting_m).powi(2) + (n18 - pure_utm18.northing_m).powi(2)).sqrt();
    assert!(
        diff_18_m < 1e-3,
        "PROJ vs pure-Rust UTM 18N drift: {diff_18_m} m (proj=({e18},{n18}), pure=({},{}))",
        pure_utm18.easting_m,
        pure_utm18.northing_m
    );
    let nyc_rt = xform_18n.inverse_to_lonlat(e18, n18).expect("inverse UTM 18N");
    assert!(
        (nyc_rt.lon_deg - nyc.lon_deg).abs() < 1e-9 && (nyc_rt.lat_deg - nyc.lat_deg).abs() < 1e-9,
        "EPSG:32618 roundtrip drift: {nyc_rt:?}"
    );

    // 2. EPSG:4326 <-> EPSG:32615 (UTM 15N - Minneapolis)
    let msp = LonLat::new(-93.2650, 44.9778);
    let xform_15n = ctx
        .create_transform("EPSG:4326", "EPSG:32615")
        .expect("EPSG:4326 -> EPSG:32615");
    let (e15, n15) = xform_15n.forward_lonlat(msp).expect("forward MSP UTM 15N");
    let pure_utm15 = wgs84_to_utm_in_zone(msp, 15, true);
    let diff_15_m = ((e15 - pure_utm15.easting_m).powi(2) + (n15 - pure_utm15.northing_m).powi(2)).sqrt();
    assert!(
        diff_15_m < 1e-3,
        "PROJ vs pure-Rust UTM 15N drift: {diff_15_m} m"
    );
    let msp_rt = xform_15n.inverse_to_lonlat(e15, n15).expect("inverse UTM 15N");
    assert!(
        (msp_rt.lon_deg - msp.lon_deg).abs() < 1e-9 && (msp_rt.lat_deg - msp.lat_deg).abs() < 1e-9
    );

    // 3. EPSG:4326 <-> EPSG:3857 (WebMercator)
    let xform_3857 = ctx
        .create_transform("EPSG:4326", "EPSG:3857")
        .expect("EPSG:4326 -> EPSG:3857");
    let (mx, my) = xform_3857.forward_lonlat(nyc).expect("forward EPSG:3857");
    let pure_merc: MercatorPoint = wgs84_to_web_mercator(nyc);
    assert!(
        (mx - pure_merc.x_m).abs() < 1e-4 && (my - pure_merc.y_m).abs() < 1e-4,
        "EPSG:3857 mismatch: proj=({mx},{my}), pure=({},{})",
        pure_merc.x_m,
        pure_merc.y_m
    );
    let merc_rt = xform_3857.inverse_to_lonlat(mx, my).expect("inverse EPSG:3857");
    assert!(
        (merc_rt.lon_deg - nyc.lon_deg).abs() < 1e-9
            && (merc_rt.lat_deg - nyc.lat_deg).abs() < 1e-9
    );

    // 4. EPSG:4269 (NAD83) <-> EPSG:4326 (WGS84) and EPSG:4258 (ETRS89)
    let xform_4269_4326 = ctx
        .create_transform("EPSG:4269", "EPSG:4326")
        .expect("EPSG:4269 -> EPSG:4326");
    let (wgs_lon, wgs_lat) = xform_4269_4326
        .transform_2d(nyc.lon_deg, nyc.lat_deg, ProjDirection::Forward)
        .expect("NAD83 -> WGS84");
    assert!(
        (wgs_lon - nyc.lon_deg).abs() < 0.01 && (wgs_lat - nyc.lat_deg).abs() < 0.01,
        "unexpected NAD83->WGS84 shift: ({wgs_lon}, {wgs_lat})"
    );
    let (nad_lon_rt, nad_lat_rt) = xform_4269_4326
        .transform_2d(wgs_lon, wgs_lat, ProjDirection::Inverse)
        .expect("WGS84 -> NAD83");
    assert!(
        (nad_lon_rt - nyc.lon_deg).abs() < 1e-8 && (nad_lat_rt - nyc.lat_deg).abs() < 1e-8
    );

    let berlin = LonLat::new(13.404954, 52.520008);
    let xform_4269_4258 = ctx
        .create_transform("EPSG:4269", "EPSG:4258")
        .expect("EPSG:4269 -> EPSG:4258");
    let (etrs_lon, etrs_lat) = xform_4269_4258
        .transform_2d(berlin.lon_deg, berlin.lat_deg, ProjDirection::Forward)
        .expect("NAD83 -> ETRS89");
    let (etrs_rt_lon, etrs_rt_lat) = xform_4269_4258
        .transform_2d(etrs_lon, etrs_lat, ProjDirection::Inverse)
        .expect("ETRS89 -> NAD83");
    assert!(
        (etrs_rt_lon - berlin.lon_deg).abs() < 1e-8
            && (etrs_rt_lat - berlin.lat_deg).abs() < 1e-8
    );

    // 5. proj_geod inverse distance vs pure-Rust vincenty_distance_m
    let london = LonLat::new(-0.1276, 51.5072);
    let sydney = LonLat::new(151.2093, -33.8688);
    let tokyo = LonLat::new(139.6917, 35.6895);
    let eq_a = LonLat::new(0.0, 0.0);
    let eq_b = LonLat::new(1.0, 0.0);

    for (label, a, b) in [
        ("NYC-London", nyc, london),
        ("Tokyo-Sydney", tokyo, sydney),
        ("Equator-1deg", eq_a, eq_b),
    ] {
        let geod = ctx.geodesic_wgs84(a, b).expect("proj_geod");
        let vinc = vincenty_distance_m(a, b);
        let delta_m = (geod.distance_m - vinc).abs();
        println!(
            "geodesic {label}: proj_geod={:.6} m (az1={:.6}, az2={:.6}), vincenty={:.6} m, delta={:.9} m",
            geod.distance_m, geod.forward_azimuth_deg, geod.reverse_azimuth_deg, vinc, delta_m
        );
        assert!(
            delta_m < 0.05,
            "geodesic delta too large for {label}: {delta_m} m"
        );
    }
    let eq_geod = ctx.geodesic_wgs84(eq_a, eq_b).expect("proj_geod eq");
    assert!(
        (eq_geod.forward_azimuth_deg - 90.0).abs() < 1e-6,
        "expected 90 deg east azimuth on equator, got {}",
        eq_geod.forward_azimuth_deg
    );

    // 6. Batch DVec2 + PjCoord transforms
    let mut dvecs = vec![
        DVec2::new(nyc.lon_deg, nyc.lat_deg),
        DVec2::new(-73.9857, 40.7484),
        DVec2::new(-74.0445, 40.6892),
    ];
    xform_18n
        .transform_dvec2_batch(&mut dvecs, ProjDirection::Forward)
        .expect("batch DVec2 forward");
    for (i, d) in dvecs.iter().enumerate() {
        assert!(
            d.x > 500_000.0 && d.x < 700_000.0 && d.y > 4_400_000.0 && d.y < 4_600_000.0,
            "unexpected NYC UTM coordinate at {i}: {d:?}"
        );
    }
    xform_18n
        .transform_dvec2_batch(&mut dvecs, ProjDirection::Inverse)
        .expect("batch DVec2 inverse");
    assert!((dvecs[0].x - nyc.lon_deg).abs() < 1e-9);
    assert!((dvecs[0].y - nyc.lat_deg).abs() < 1e-9);

    let mut coords = vec![PjCoord::xy(nyc.lon_deg, nyc.lat_deg)];
    xform_18n
        .transform_coords(&mut coords, ProjDirection::Forward)
        .expect("PjCoord batch");
    assert!((coords[0].v[0] - e18).abs() < 1e-9 && (coords[0].v[1] - n18).abs() < 1e-9);
}

#[test]
fn gdal_multiband_geotiff_warp_and_dem_grid_bridge() {
    let rt = GdalRuntime::global().expect("init GDAL runtime");
    let version = rt.version_name();
    assert!(!version.is_empty(), "GDALVersionInfo empty");
    let (proj_data, gdal_data) = rt.configured_data_dirs();
    assert!(Path::new(&proj_data).is_dir(), "PROJ_DATA missing: {proj_data}");
    assert!(Path::new(&gdal_data).is_dir(), "GDAL_DATA missing: {gdal_data}");

    let tmp = TempDir::new("geotiff_warp");
    let src_path = tmp.path().join("dem_wgs84_2band.tif");
    let dst_path = tmp.path().join("dem_utm18n_warped.tif");

    let ncols = 64_usize;
    let nrows = 64_usize;
    let nodata = -9999.0_f64;
    let lon0 = -74.02_f64;
    let lat_top = 40.74_f64;
    let deg_step = 0.0005_f64; // ~42-55 m cells near NYC
    let yll = lat_top - (nrows as f64) * deg_step;

    // Planar elevation ramp in degrees: elev = 120 + 2500*(lon - lon0) + 1800*(lat - yll)
    let mut elev_data = Vec::with_capacity(ncols * nrows);
    let mut aux_band = Vec::with_capacity(ncols * nrows);
    for r in 0..nrows {
        let cy = lat_top - (r as f64 + 0.5) * deg_step;
        for c in 0..ncols {
            let cx = lon0 + (c as f64 + 0.5) * deg_step;
            if r == 0 && c == 0 {
                elev_data.push(nodata);
                aux_band.push(nodata as f32);
            } else {
                let z = 120.0 + 2500.0 * (cx - lon0) + 1800.0 * (cy - yll);
                elev_data.push(z);
                aux_band.push((r * ncols + c) as f32 * 0.25);
            }
        }
    }

    let dem_src = DemGrid {
        ncols,
        nrows,
        xllcorner: lon0,
        yllcorner: yll,
        cellsize: deg_step,
        nodata,
        data: elev_data,
    };

    let srs_4326 = rt.srs_from_epsg(4326).expect("EPSG:4326 SRS");
    let wkt_4326 = srs_4326.to_wkt().expect("export EPSG:4326 WKT");

    let mut ds_src = rt
        .create_raster(
            "GTiff",
            &src_path,
            RasterSpec {
                width: ncols as i32,
                height: nrows as i32,
                bands: 2,
                data_type: GdalDataType::Float32,
            },
            &["COMPRESS=NONE"],
        )
        .expect("create 2-band Float32 GeoTIFF");
    ds_src.set_projection_wkt(&wkt_4326).expect("set EPSG:4326 WKT");
    ds_src.write_dem_grid(1, &dem_src).expect("write DEM band 1");
    {
        let mut b2 = ds_src.band(2).expect("band 2");
        b2.set_nodata_value(nodata).expect("set band 2 nodata");
        b2.write_f32(0, 0, ncols as i32, nrows as i32, &aux_band)
            .expect("write band 2 Float32");
    }
    ds_src.flush_cache().expect("flush source GeoTIFF");

    // Reproject 2-band Float32 GeoTIFF from EPSG:4326 to EPSG:32618 with square 40m pixels
    let warped_ds = ds_src
        .warp_to_file(
            &dst_path,
            &[
                "-t_srs",
                "EPSG:32618",
                "-r",
                "bilinear",
                "-tr",
                "40",
                "40",
                "-tap",
                "-srcnodata",
                "-9999",
                "-dstnodata",
                "-9999",
                "-of",
                "GTiff",
            ],
        )
        .expect("GDALWarp to EPSG:32618");
    warped_ds.close().expect("close warped GeoTIFF");
    ds_src.close().expect("close source GeoTIFF");

    // Re-open warped GeoTIFF and verify metadata, pixels, NODATA, CRS, DemGrid bridge & slope/aspect
    let reopened = rt
        .open(&dst_path, GdalOpenFlags::RASTER_READONLY)
        .expect("reopen warped GeoTIFF");
    let (rw, rh) = reopened.raster_size();
    assert!(rw > 20 && rh > 20, "unexpected warped size {rw}x{rh}");
    assert_eq!(reopened.raster_count(), 2);

    let warped_srs = reopened.spatial_ref().expect("warped dataset SRS");
    assert_eq!(
        warped_srs.authority_code(Some("PROJCS")).as_deref(),
        Some("32618")
    );
    let expected_utm = rt.srs_from_epsg(32618).expect("EPSG:32618");
    assert!(warped_srs.is_same(&expected_utm), "expected EPSG:32618 CRS");

    let gt = reopened.geo_transform().expect("warped geotransform");
    assert!((gt[1] - 40.0).abs() < 1e-9 && (gt[5] + 40.0).abs() < 1e-9);
    assert!(gt[0] > 500_000.0 && gt[0] < 650_000.0);
    assert!(gt[3] > 4_400_000.0 && gt[3] < 4_600_000.0);

    let b1 = reopened.band(1).expect("reopened band 1");
    assert_eq!(b1.data_type(), GdalDataType::Float32);
    assert_eq!(b1.nodata_value(), Some(-9999.0));

    let dem_warped = b1.to_dem_grid(&gt).expect("bridge warped band 1 -> DemGrid");
    assert_eq!(dem_warped.ncols, rw as usize);
    assert_eq!(dem_warped.nrows, rh as usize);
    assert!((dem_warped.cellsize - 40.0).abs() < 1e-9);

    // Interior cell check: valid elevation, DVec3 bridge, and slope/aspect gradient
    let mid_col = dem_warped.ncols / 2;
    let mid_row = dem_warped.nrows / 2;
    let dvec = dem_cell_dvec3(&dem_warped, mid_col, mid_row).expect("valid interior cell DVec3");
    assert!(
        dvec.z > 120.0 && dvec.z < 350.0,
        "unexpected warped DEM elevation {} m",
        dvec.z
    );
    let (slope_rad, aspect_rad) = dem_warped
        .slope_aspect_rad(dvec.x, dvec.y)
        .expect("warped DemGrid slope_aspect_rad");
    assert!(
        slope_rad > 0.01 && slope_rad < 0.25,
        "unexpected warped terrain slope {slope_rad} rad"
    );
    assert!(aspect_rad.is_finite() && (0.0..std::f64::consts::TAU).contains(&aspect_rad));

    // Also verify band 2 pixels survived reprojection cleanly
    let b2 = reopened.band(2).expect("reopened band 2");
    let b2_pixels = b2.read_f32(0, 0, rw, rh, rw, rh).expect("read band 2");
    let valid_b2 = b2_pixels
        .iter()
        .filter(|&&v| (v as f64 - nodata).abs() > 1e-3 && v.is_finite())
        .count();
    assert!(valid_b2 > (rw as usize * rh as usize) / 2);
}

#[test]
fn gdal_ogr_multilayer_gpkg_geojson_and_transform_roundtrip() {
    let rt = GdalRuntime::global().expect("init GDAL runtime");
    let tmp = TempDir::new("ogr_vector");
    let gpkg_path = tmp.path().join("multi_layer.gpkg");
    let geojson_path = tmp.path().join("transformed.geojson");

    let srs_wgs84 = rt.srs_from_epsg(4326).expect("EPSG:4326");
    let srs_utm18 = rt.srs_from_epsg(32618).expect("EPSG:32618");
    let ct_fwd = rt
        .create_coord_transform(&srs_wgs84, &srs_utm18)
        .expect("4326 -> 32618 OGR transform");
    let ct_inv = rt
        .create_coord_transform(&srs_utm18, &srs_wgs84)
        .expect("32618 -> 4326 OGR transform");

    // 1. Create multi-layer GeoPackage (stations: Point, corridors: LineString, parcels: Polygon)
    let nyc_pt = (-74.0060_f64, 40.7128_f64);
    let mut ds_gpkg = rt
        .create_vector("GPKG", &gpkg_path, &[])
        .expect("create GPKG");

    {
        let mut lyr_pts = ds_gpkg
            .create_layer("stations", Some(&srs_utm18), OgrWkbGeometryType::Point, &[])
            .expect("create stations layer");
        lyr_pts
            .create_field("name", OgrFieldType::String)
            .expect("name field");
        lyr_pts
            .create_field("elev_m", OgrFieldType::Real)
            .expect("elev_m field");
        lyr_pts
            .create_field("rank", OgrFieldType::Integer)
            .expect("rank field");

        let mut geom = GdalGeometry::point_2d(rt, nyc_pt.0, nyc_pt.1).expect("point_2d");
        geom.transform(&ct_fwd).expect("OGR_G_Transform point -> UTM18");

        let mut feat = lyr_pts.new_feature().expect("new station feature");
        feat.set_geometry(&geom).expect("set point geom");
        feat.set_field_str("name", "Manhattan Hub").expect("set name");
        feat.set_field_f64("elev_m", 12.5).expect("set elev");
        feat.set_field_i32("rank", 7).expect("set rank");
        lyr_pts.create_feature(&feat).expect("write station feature");
    }

    {
        let mut lyr_lines = ds_gpkg
            .create_layer(
                "corridors",
                Some(&srs_utm18),
                OgrWkbGeometryType::LineString,
                &[],
            )
            .expect("create corridors layer");
        lyr_lines
            .create_field("route_id", OgrFieldType::Integer64)
            .expect("route_id field");

        let mut line = GdalGeometry::linestring_2d(
            rt,
            &[(-74.010, 40.710), (-74.000, 40.720), (-73.990, 40.725)],
        )
        .expect("linestring_2d");
        line.transform(&ct_fwd).expect("OGR_G_Transform line -> UTM18");

        let mut feat = lyr_lines.new_feature().expect("new corridor feature");
        feat.set_geometry(&line).expect("set line geom");
        feat.set_field_i64("route_id", 9_000_000_042)
            .expect("set route_id");
        lyr_lines.create_feature(&feat).expect("write corridor feature");
    }

    {
        let mut lyr_poly = ds_gpkg
            .create_layer("parcels", Some(&srs_wgs84), OgrWkbGeometryType::Polygon, &[])
            .expect("create parcels layer");
        lyr_poly
            .create_field("parcel_code", OgrFieldType::String)
            .expect("parcel_code field");
        let poly = GdalGeometry::polygon_2d(
            rt,
            &[
                (-74.01, 40.70),
                (-74.00, 40.70),
                (-74.00, 40.71),
                (-74.01, 40.71),
                (-74.01, 40.70),
            ],
        )
        .expect("polygon_2d");
        let mut feat = lyr_poly.new_feature().expect("new parcel feature");
        feat.set_geometry(&poly).expect("set poly geom");
        feat.set_field_str("parcel_code", "P-101").expect("set code");
        lyr_poly.create_feature(&feat).expect("write parcel feature");
    }

    ds_gpkg.close().expect("close GPKG");

    // Re-open GPKG and verify 3 layers, feature counts, coordinates, round-trip transform, attributes
    let ds_read = rt
        .open(&gpkg_path, GdalOpenFlags::VECTOR_READONLY)
        .expect("reopen GPKG");
    assert_eq!(ds_read.layer_count(), 3);

    let lyr_pts = ds_read.layer_by_name("stations").expect("stations layer");
    assert_eq!(lyr_pts.feature_count(true), 1);
    assert_eq!(lyr_pts.geom_type(), OgrWkbGeometryType::Point);
    lyr_pts.reset_reading();
    let f_pt = lyr_pts.next_feature().expect("station feature");
    assert!(f_pt.fid() >= 1);
    assert_eq!(f_pt.field_str("name").unwrap().as_deref(), Some("Manhattan Hub"));
    assert_eq!(f_pt.field_i32("rank").unwrap(), Some(7));
    assert!((f_pt.field_f64("elev_m").unwrap().unwrap() - 12.5).abs() < 1e-9);
    let utm_pts = f_pt.geometry_points_2d();
    assert_eq!(utm_pts.len(), 1);
    let mut rt_pt = GdalGeometry::point_2d(rt, utm_pts[0].0, utm_pts[0].1).expect("rt point");
    rt_pt.transform(&ct_inv).expect("OGR_G_Transform inverse");
    let wkt_rt = rt_pt.to_wkt().expect("point wkt");
    assert!(wkt_rt.starts_with("POINT"), "unexpected WKT {wkt_rt}");
    // Re-verify exact coordinate round-trip using PROJ/OGR
    let proj_ctx = ProjContext::new().expect("ProjContext");
    let proj_utm18 = proj_ctx
        .create_transform("EPSG:4326", "EPSG:32618")
        .expect("proj transform");
    let rt_lonlat = proj_utm18
        .inverse_to_lonlat(utm_pts[0].0, utm_pts[0].1)
        .expect("proj inverse");
    assert!(
        (rt_lonlat.lon_deg - nyc_pt.0).abs() < 1e-8 && (rt_lonlat.lat_deg - nyc_pt.1).abs() < 1e-8
    );

    let lyr_lines = ds_read.layer_by_name("corridors").expect("corridors layer");
    assert_eq!(lyr_lines.feature_count(true), 1);
    let f_line = lyr_lines.next_feature().expect("corridor feature");
    assert_eq!(f_line.field_i64("route_id").unwrap(), Some(9_000_000_042));
    assert_eq!(f_line.geometry_points_2d().len(), 3);

    let lyr_poly = ds_read.layer_by_name("parcels").expect("parcels layer");
    assert_eq!(lyr_poly.feature_count(true), 1);
    let f_poly = lyr_poly.next_feature().expect("parcel feature");
    assert_eq!(f_poly.field_str("parcel_code").unwrap().as_deref(), Some("P-101"));
    assert_eq!(f_poly.geometry_points_2d().len(), 5);

    // 2. GeoJSON round-trip with OGR_G_Transform (UTM18 -> WGS84) + 3D DVec3 point check
    let mut g3d = GdalGeometry::point_3d(rt, DVec3::new(utm_pts[0].0, utm_pts[0].1, 42.25))
        .expect("3D UTM point");
    g3d.transform(&ct_inv).expect("3D OGR_G_Transform");

    let mut ds_json = rt
        .create_vector("GeoJSON", &geojson_path, &[])
        .expect("create GeoJSON");
    {
        let mut lyr = ds_json
            .create_layer("markers", Some(&srs_wgs84), OgrWkbGeometryType::Point, &[])
            .expect("create GeoJSON layer");
        lyr.create_field("label", OgrFieldType::String)
            .expect("label field");
        let mut feat = lyr.new_feature().expect("new GeoJSON feature");
        feat.set_geometry(&g3d).expect("set geom");
        feat.set_field_str("label", "RoundTrip").expect("set label");
        lyr.create_feature(&feat).expect("write GeoJSON feature");
    }
    ds_json.close().expect("close GeoJSON");

    let ds_json_read = rt
        .open(&geojson_path, GdalOpenFlags::VECTOR_READONLY)
        .expect("reopen GeoJSON");
    assert_eq!(ds_json_read.layer_count(), 1);
    let lyr_json = ds_json_read.layer(0).expect("layer 0");
    assert_eq!(lyr_json.feature_count(true), 1);
    let feat_json = lyr_json.next_feature().expect("GeoJSON feature");
    assert_eq!(
        feat_json.field_str("label").unwrap().as_deref(),
        Some("RoundTrip")
    );
    let pts_json = feat_json.geometry_points_3d();
    assert_eq!(pts_json.len(), 1);
    assert!(
        (pts_json[0].x - nyc_pt.0).abs() < 1e-7
            && (pts_json[0].y - nyc_pt.1).abs() < 1e-7
            && (pts_json[0].z - 42.25).abs() < 1e-6,
        "GeoJSON round-trip 3D coordinate drift: {:?}",
        pts_json[0]
    );
}

#[test]
fn proj_multithread_scaling_and_gdal_warp_throughput_benchmarks() {
    // 1. Multi-thread PROJ scaling benchmark: 100,000 coords across 4 threads with per-thread ProjContext
    const TOTAL_COORDS: usize = 100_000;
    const NUM_THREADS: usize = 4;
    const CHUNK: usize = TOTAL_COORDS / NUM_THREADS;

    let mut source_points = Vec::with_capacity(TOTAL_COORDS);
    for i in 0..TOTAL_COORDS {
        let frac = (i as f64) / (TOTAL_COORDS as f64);
        source_points.push(DVec2::new(-74.5 + frac * 1.0, 40.4 + frac * 0.6));
    }

    // Single-thread baseline
    let t1_start = Instant::now();
    {
        let ctx = ProjContext::new().expect("1-thread ProjContext");
        let xform = ctx
            .create_transform("EPSG:4326", "EPSG:32618")
            .expect("1-thread transform");
        let mut buf = source_points.clone();
        xform
            .transform_dvec2_batch(&mut buf, ProjDirection::Forward)
            .expect("1-thread batch");
    }
    let t1_elapsed = t1_start.elapsed();

    // 4-thread parallel benchmark with per-thread ProjContext
    let t4_start = Instant::now();
    let results: Vec<Vec<DVec2>> = std::thread::scope(|s| {
        let mut handles = Vec::with_capacity(NUM_THREADS);
        for tid in 0..NUM_THREADS {
            let slice = &source_points[tid * CHUNK..(tid + 1) * CHUNK];
            handles.push(s.spawn(move || {
                let ctx = ProjContext::new().expect("per-thread ProjContext");
                let xform = ctx
                    .create_transform("EPSG:4326", "EPSG:32618")
                    .expect("per-thread transform");
                let mut local = slice.to_vec();
                xform
                    .transform_dvec2_batch(&mut local, ProjDirection::Forward)
                    .expect("per-thread forward batch");
                xform
                    .transform_dvec2_batch(&mut local, ProjDirection::Inverse)
                    .expect("per-thread inverse batch");
                local
            }));
        }
        handles
            .into_iter()
            .map(|h| h.join().expect("thread join"))
            .collect()
    });
    let t4_elapsed = t4_start.elapsed();

    for (tid, chunk) in results.iter().enumerate() {
        assert_eq!(chunk.len(), CHUNK);
        let base = tid * CHUNK;
        for (j, pt) in chunk.iter().enumerate() {
            let orig = source_points[base + j];
            assert!(
                (pt.x - orig.x).abs() < 1e-8 && (pt.y - orig.y).abs() < 1e-8,
                "thread {tid} idx {j} roundtrip drift: {pt:?} vs {orig:?}"
            );
        }
    }

    let t1_mcoords_s = (TOTAL_COORDS as f64) / t1_elapsed.as_secs_f64() / 1e6;
    let t4_mcoords_s = ((TOTAL_COORDS * 2) as f64) / t4_elapsed.as_secs_f64() / 1e6;
    println!(
        "PROJ benchmark: 1T_fwd={:.2}ms ({:.3} Mcoords/s), 4T_fwd+inv={:.2}ms ({:.3} Mcoords/s)",
        t1_elapsed.as_secs_f64() * 1e3,
        t1_mcoords_s,
        t4_elapsed.as_secs_f64() * 1e3,
        t4_mcoords_s
    );

    // 2. GDALWarp throughput benchmark (1024x1024 Float32 GeoTIFF -> EPSG:32618)
    let rt = GdalRuntime::global().expect("GDAL runtime");
    let tmp = TempDir::new("warp_bench");
    let src_path = tmp.path().join("bench_src.tif");
    let dst_path = tmp.path().join("bench_dst.tif");

    let w = 1024_i32;
    let h = 1024_i32;
    let total_pixels = (w as usize) * (h as usize);
    let mut pixels = vec![0.0_f32; total_pixels];
    for r in 0..h as usize {
        for c in 0..w as usize {
            pixels[r * (w as usize) + c] = 50.0 + (r as f32) * 0.1 + (c as f32) * 0.05;
        }
    }

    let srs_4326 = rt.srs_from_epsg(4326).expect("EPSG:4326");
    let wkt_4326 = srs_4326.to_wkt().expect("WKT");
    let ds_src = {
        let mut ds = rt
            .create_raster(
                "GTiff",
                &src_path,
                RasterSpec {
                    width: w,
                    height: h,
                    bands: 1,
                    data_type: GdalDataType::Float32,
                },
                &[],
            )
            .expect("create 1024x1024 GeoTIFF");
        ds.set_projection_wkt(&wkt_4326).expect("set WKT");
        ds.set_geo_transform(&[-74.2, 0.0002, 0.0, 40.9, 0.0, -0.0002])
            .expect("set geotransform");
        let mut b = ds.band(1).expect("band 1");
        b.set_nodata_value(-9999.0).expect("set nodata");
        b.write_f32(0, 0, w, h, &pixels).expect("write pixels");
        ds.flush_cache().expect("flush");
        ds
    };

    let warp_start = Instant::now();
    let warped = ds_src
        .warp_to_file(
            &dst_path,
            &[
                "-t_srs",
                "EPSG:32618",
                "-r",
                "bilinear",
                "-ts",
                "1024",
                "1024",
                "-of",
                "GTiff",
            ],
        )
        .expect("GDALWarp 1024x1024");
    let (ww, wh) = warped.raster_size();
    warped.close().expect("close warped");
    let warp_elapsed = warp_start.elapsed();
    ds_src.close().expect("close src");

    assert_eq!((ww, wh), (1024, 1024));
    let mpix_s = (total_pixels as f64 / 1e6) / warp_elapsed.as_secs_f64();
    println!(
        "GDALWarp benchmark (1024x1024 Float32 bilinear 4326->32618): {:.2} ms ({:.2} MPix/s)",
        warp_elapsed.as_secs_f64() * 1e3,
        mpix_s
    );
}

#[test]
fn proj_and_gdal_error_paths_fail_loudly_without_aborting() {
    // 1. Invalid PROJ CRS
    let ctx = ProjContext::new().expect("ProjContext");
    let bad_proj = ctx.create_transform("EPSG:99999999", "EPSG:4326");
    assert!(bad_proj.is_err(), "expected invalid EPSG error from PROJ");

    // Out-of-domain latitude in PROJ
    let merc = ctx
        .create_transform("EPSG:4326", "EPSG:3857")
        .expect("EPSG:4326 -> 3857");
    let bad_lat = merc.transform_2d(0.0, 95.0, ProjDirection::Forward);
    assert!(bad_lat.is_err(), "expected out-of-domain latitude error");

    // 2. GDAL invalid EPSG, missing file, and corrupt buffer
    let rt = GdalRuntime::global().expect("GDAL runtime");
    let bad_srs = rt.srs_from_epsg(99_999_999);
    assert!(bad_srs.is_err(), "expected invalid EPSG error from GDAL");

    let tmp = TempDir::new("errors");
    let missing_file = tmp.path().join("does_not_exist.tif");
    let open_missing = rt.open(&missing_file, GdalOpenFlags::RASTER_READONLY);
    assert!(open_missing.is_err(), "expected missing file error");

    let corrupt_tif = tmp.path().join("corrupt.tif");
    fs::write(&corrupt_tif, b"not a valid geotiff or gpkg header 1234567890")
        .expect("write corrupt buffer");
    let open_corrupt = rt.open(&corrupt_tif, GdalOpenFlags::RASTER_READONLY);
    assert!(
        open_corrupt.is_err(),
        "expected corrupt raster buffer error from GDAL"
    );

    let bad_wkt = rt.srs_from_wkt("NOT_VALID_WKT((((");
    assert!(bad_wkt.is_err(), "expected invalid WKT error");

    let bad_driver = rt.create_raster(
        "NO_SUCH_DRIVER_XYZ",
        &tmp.path().join("x.dat"),
        RasterSpec {
            width: 4,
            height: 4,
            bands: 1,
            data_type: GdalDataType::Float32,
        },
        &[],
    );
    assert!(bad_driver.is_err(), "expected unknown driver error");

    let valid_tif = tmp.path().join("bounds_check.tif");
    let ds_small = rt
        .create_raster(
            "GTiff",
            &valid_tif,
            RasterSpec {
                width: 4,
                height: 4,
                bands: 1,
                data_type: GdalDataType::Float32,
            },
            &[],
        )
        .expect("create 4x4 tif");
    let band = ds_small.band(1).expect("band 1");
    assert!(
        band.read_f32(2, 2, 4, 4, 4, 4).is_err(),
        "expected out-of-bounds raster IO error"
    );
}
