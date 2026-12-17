use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use foundation::json::{JsonValue, parse_json};
use gis_core::gdal_native::{GdalDataType, GdalRuntime, RasterSpec};
use gis_core::{BandCalibration, CalibratedGeoRaster, CrsTransform, GeoRaster, GisError};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "gis_core_scaled_elev_{tag}_{}_{seq}",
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

fn run_staged_gdalinfo_json(rt: GdalRuntime, path: &Path) -> JsonValue {
    let gdalinfo = rt
        .find_staged_tool("gdalinfo")
        .expect("staged gdalinfo executable must be present under FORGE_NATIVE_ROOT");
    let (proj_data, gdal_data) = rt.configured_data_dirs();
    let mut cmd = Command::new(&gdalinfo);
    cmd.arg("-json")
        .arg(path)
        .env("PROJ_DATA", &proj_data)
        .env("PROJ_LIB", &proj_data)
        .env("GDAL_DATA", &gdal_data);
    if cfg!(windows) {
        let mut paths = vec![rt.lib_dir().to_path_buf()];
        if let Some(existing) = std::env::var_os("PATH") {
            paths.extend(std::env::split_paths(&existing));
        }
        let joined = std::env::join_paths(paths).expect("join PATH for gdalinfo");
        cmd.env("PATH", joined);
    }
    let output = cmd
        .output()
        .unwrap_or_else(|e| panic!("failed to execute {}: {e}", gdalinfo.display()));
    assert!(
        output.status.success(),
        "gdalinfo -json failed on {} (status {:?}): stderr={}",
        path.display(),
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("gdalinfo -json stdout UTF-8");
    parse_json(&stdout)
        .unwrap_or_else(|e| panic!("failed to parse gdalinfo -json output ({e}): {stdout}"))
}

fn gdalinfo_band(doc: &JsonValue, index: usize) -> &JsonValue {
    doc.get("bands")
        .and_then(JsonValue::as_array)
        .and_then(|bands| bands.get(index))
        .unwrap_or_else(|| panic!("missing bands[{index}] in gdalinfo JSON: {doc:?}"))
}

struct Int16FixtureSpec<'a> {
    width: i32,
    height: i32,
    geo_transform: [f64; 6],
    epsg: i32,
    nodata: Option<f64>,
    scale: Option<f64>,
    offset: Option<f64>,
    unit_type: Option<&'a str>,
    pixels: &'a [i16],
}

fn write_projected_i16_geotiff(rt: GdalRuntime, path: &Path, spec: Int16FixtureSpec<'_>) {
    let mut ds = rt
        .create_raster(
            "GTiff",
            path,
            RasterSpec {
                width: spec.width,
                height: spec.height,
                bands: 1,
                data_type: GdalDataType::Int16,
            },
            &["COMPRESS=NONE"],
        )
        .expect("create Int16 GeoTIFF");
    let srs = rt.srs_from_epsg(spec.epsg).expect("create projected SRS");
    ds.set_spatial_ref(&srs).expect("set spatial ref");
    ds.set_geo_transform(&spec.geo_transform)
        .expect("set geotransform");
    {
        let mut band = ds.band(1).expect("band 1");
        if let Some(nd) = spec.nodata {
            band.set_nodata_value(nd).expect("set nodata");
        }
        if let Some(s) = spec.scale {
            band.set_scale(s).expect("set band scale");
        }
        if let Some(o) = spec.offset {
            band.set_offset(o).expect("set band offset");
        }
        if let Some(u) = spec.unit_type {
            band.set_unit_type(u).expect("set band unit type");
        }
        band.write_i16(0, 0, spec.width, spec.height, spec.pixels)
            .expect("write Int16 pixels");
    }
    ds.flush_cache().expect("flush GeoTIFF");
    ds.close().expect("close GeoTIFF");
}

#[test]
fn scaled_int16_geotiff_calibration_nodata_bilinear_and_gdalinfo_crosscheck() {
    let rt = GdalRuntime::global().expect("init staged GDAL runtime");
    let tmp = TempDir::new("int16_scaled");
    let tif_path = tmp.path().join("scaled_int16_utm10n.tif");

    // 2x2 projected Int16 GeoTIFF in EPSG:32610 (10 m cells):
    //   row 0: [ 400,   408 ]   -> calibrated: [ 0.0,  2.0 ]
    //   row 1: [ 400, -9999 ]   -> calibrated: [ 0.0, None ]
    let gt = [595_600.0, 10.0, 0.0, 5_183_000.0, 0.0, -10.0];
    let raw_pixels: [i16; 4] = [400, 408, 400, -9999];
    write_projected_i16_geotiff(
        rt,
        &tif_path,
        Int16FixtureSpec {
            width: 2,
            height: 2,
            geo_transform: gt,
            epsg: 32610,
            nodata: Some(-9999.0),
            scale: Some(0.25),
            offset: Some(-100.0),
            unit_type: Some("metre"),
            pixels: &raw_pixels,
        },
    );

    // Independent cross-check via staged `gdalinfo -json` executable.
    let info = run_staged_gdalinfo_json(rt, &tif_path);
    let band1 = gdalinfo_band(&info, 0);
    assert_eq!(band1.get("type").and_then(JsonValue::as_str), Some("Int16"));
    assert_eq!(
        band1.get("scale").and_then(JsonValue::as_f64),
        Some(0.25),
        "gdalinfo JSON band scale mismatch: {band1:?}"
    );
    assert_eq!(
        band1.get("offset").and_then(JsonValue::as_f64),
        Some(-100.0),
        "gdalinfo JSON band offset mismatch: {band1:?}"
    );
    assert_eq!(
        band1.get("unit").and_then(JsonValue::as_str),
        Some("metre"),
        "gdalinfo JSON band unit mismatch: {band1:?}"
    );
    assert_eq!(
        band1.get("noDataValue").and_then(JsonValue::as_f64),
        Some(-9999.0),
        "gdalinfo JSON band noDataValue mismatch: {band1:?}"
    );
    let wkt = info
        .get("coordinateSystem")
        .and_then(|cs| cs.get("wkt"))
        .and_then(JsonValue::as_str)
        .expect("gdalinfo JSON coordinateSystem.wkt");
    assert!(
        wkt.contains("32610"),
        "expected EPSG:32610 in gdalinfo WKT: {wkt}"
    );

    // Reopen through the opt-in calibrated facade AND the untouched raw facade.
    let calibrated = CalibratedGeoRaster::open(&tif_path).expect("open CalibratedGeoRaster");
    let calibrated_via_geo =
        GeoRaster::open_calibrated(&tif_path).expect("GeoRaster::open_calibrated");
    assert_eq!(calibrated, calibrated_via_geo);

    let raw_direct = GeoRaster::open(&tif_path).expect("open raw GeoRaster");
    assert_eq!(calibrated.raw_raster(), &raw_direct);
    assert_eq!(calibrated.dims(), (2, 2));
    assert_eq!(calibrated.source_data_type(), GdalDataType::Int16);
    assert_eq!(calibrated.crs_code(), Some("EPSG:32610"));
    assert_eq!(calibrated.raw_nodata(), Some(-9999.0));

    // Calibration metadata check.
    let cal = calibrated.calibration();
    assert_eq!(cal.scale, Some(0.25));
    assert_eq!(cal.offset, Some(-100.0));
    assert_eq!(cal.unit_type(), Some("metre"));
    assert_eq!(calibrated.unit_type(), Some("metre"));
    assert_eq!(cal.effective_scale(), 0.25);
    assert_eq!(cal.effective_offset(), -100.0);
    assert!(cal.has_explicit_scale());
    assert!(cal.has_explicit_offset());
    assert!(cal.has_explicit_unit_type());
    assert!(cal.has_explicit_calibration());
    assert!(cal.has_explicit_metadata());
    assert!(cal.is_calibrated());

    // Raw values remain untouched (never double-scaled).
    assert_eq!(
        calibrated.raw_raster().values(),
        &[400.0, 408.0, 400.0, -9999.0]
    );
    assert_eq!(calibrated.raw_raster().elev_at(0, 0), Some(400.0));
    assert_eq!(calibrated.raw_raster().elev_at(1, 0), Some(408.0));
    assert_eq!(calibrated.raw_raster().elev_at(0, 1), Some(400.0));
    assert_eq!(calibrated.raw_raster().elev_at(1, 1), None);
    assert_eq!(
        calibrated.raw_raster().min_max_elevation(),
        Some((400.0, 408.0))
    );

    // Calibrated cell values: raw 400 -> 0.0, raw 408 -> 2.0, raw -9999 -> None.
    assert_eq!(calibrated.value_at(0, 0), Some(0.0));
    assert_eq!(calibrated.elev_at(1, 0), Some(2.0));
    assert_eq!(calibrated.value_at(0, 1), Some(0.0));
    assert_eq!(calibrated.value_at(1, 1), None);
    assert_eq!(calibrated.value_at(2, 0), None);
    assert_eq!(calibrated.min_max_elevation(), Some((0.0, 2.0)));
    assert_eq!(calibrated.min_max_value(), Some((0.0, 2.0)));

    // Bilinear midpoint between raw 400 (0.0) and raw 408 (2.0) along row 0 yields 1.0.
    let (c00_x, c00_y) = calibrated.cell_center(0, 0);
    let (c10_x, c10_y) = calibrated.cell_center(1, 0);
    let mid_x = 0.5 * (c00_x + c10_x);
    let mid_y = 0.5 * (c00_y + c10_y);
    let mid_cal = calibrated
        .sample_bilinear(mid_x, mid_y)
        .expect("calibrated bilinear midpoint");
    assert!(
        (mid_cal - 1.0).abs() < 1e-12,
        "expected calibrated midpoint 1.0, got {mid_cal}"
    );
    let mid_raw = calibrated
        .raw_raster()
        .sample_bilinear(mid_x, mid_y)
        .expect("raw bilinear midpoint");
    assert!(
        (mid_raw - 404.0).abs() < 1e-12,
        "expected raw midpoint 404.0, got {mid_raw}"
    );

    // WGS84 sampling on projected calibrated raster matches native CRS calibrated midpoint.
    let xf = CrsTransform::new("EPSG:32610", "EPSG:4326").expect("32610 -> 4326");
    let (mid_lon, mid_lat) = xf.forward(mid_x, mid_y).expect("forward midpoint to WGS84");
    let mid_wgs = calibrated
        .sample_wgs84(mid_lon, mid_lat)
        .expect("sample_wgs84")
        .expect("midpoint inside raster");
    assert!(
        (mid_wgs - 1.0).abs() < 1e-6,
        "expected WGS84 calibrated midpoint ~1.0, got {mid_wgs}"
    );

    // Bilinear queries touching the raw -9999 nodata cell at (1, 1) must return None.
    let (nd_x, nd_y) = calibrated.cell_center(1, 1);
    assert_eq!(calibrated.sample_bilinear(nd_x, nd_y), None);
    let (c01_x, c01_y) = calibrated.cell_center(0, 1);
    assert_eq!(
        calibrated.sample_bilinear(0.5 * (c01_x + nd_x), 0.5 * (c01_y + nd_y)),
        None
    );
    assert_eq!(
        calibrated.sample_bilinear(0.5 * (c00_x + nd_x), 0.5 * (c00_y + nd_y)),
        None
    );
    // Exact center of valid cell (0, 0) is unaffected by the diagonal nodata cell.
    assert_eq!(calibrated.sample_bilinear(c00_x, c00_y), Some(0.0));
    // Repeated reads still do not mutate raw values or double-scale.
    assert_eq!(calibrated.value_at(1, 0), Some(2.0));
    assert_eq!(calibrated.raw_raster().value_at(1, 0), Some(408.0));
}

#[test]
fn raw_nodata_detection_precedes_calibration_and_never_rechecks_calibrated_value() {
    let rt = GdalRuntime::global().expect("init staged GDAL runtime");
    let tmp = TempDir::new("nodata_raw_space");
    let tif_path = tmp.path().join("nodata_collision_int16.tif");

    // nodata = -100 in raw space; scale = 0.25, offset = -100.0.
    // Raw 0 is VALID and calibrates to 0 * 0.25 - 100.0 = -100.0 (numerically equal to raw nodata!).
    // Raw -100 is NODATA in raw space (even though -100 * 0.25 - 100.0 = -125.0 != -100.0).
    let gt = [500_000.0, 10.0, 0.0, 5_000_000.0, 0.0, -10.0];
    write_projected_i16_geotiff(
        rt,
        &tif_path,
        Int16FixtureSpec {
            width: 2,
            height: 2,
            geo_transform: gt,
            epsg: 32610,
            nodata: Some(-100.0),
            scale: Some(0.25),
            offset: Some(-100.0),
            unit_type: Some("metre"),
            pixels: &[0, 400, -100, 800],
        },
    );

    let calibrated = CalibratedGeoRaster::open(&tif_path).expect("open nodata collision GeoTIFF");
    assert_eq!(calibrated.value_at(0, 0), Some(-100.0));
    assert_eq!(calibrated.value_at(1, 0), Some(0.0));
    assert_eq!(calibrated.value_at(0, 1), None);
    assert_eq!(calibrated.value_at(1, 1), Some(100.0));
    assert_eq!(calibrated.min_max_value(), Some((-100.0, 100.0)));
}

#[test]
fn negative_scale_extrema_and_bilinear_sampling_are_ordered_in_calibrated_units() {
    let rt = GdalRuntime::global().expect("init staged GDAL runtime");
    let tmp = TempDir::new("negative_scale");
    let tif_path = tmp.path().join("negative_scale_int16.tif");

    // Raw valid values: 400, 408, 420; raw nodata: -9999.
    // With scale = -0.25, offset = 100.0:
    //   400 ->  0.0 (calibrated MAX)
    //   408 -> -2.0
    //   420 -> -5.0 (calibrated MIN)
    let gt = [595_600.0, 20.0, 0.0, 5_183_000.0, 0.0, -20.0];
    write_projected_i16_geotiff(
        rt,
        &tif_path,
        Int16FixtureSpec {
            width: 2,
            height: 2,
            geo_transform: gt,
            epsg: 32610,
            nodata: Some(-9999.0),
            scale: Some(-0.25),
            offset: Some(100.0),
            unit_type: Some("metre"),
            pixels: &[400, 408, 420, -9999],
        },
    );

    let info = run_staged_gdalinfo_json(rt, &tif_path);
    let band1 = gdalinfo_band(&info, 0);
    assert_eq!(band1.get("scale").and_then(JsonValue::as_f64), Some(-0.25));
    assert_eq!(band1.get("offset").and_then(JsonValue::as_f64), Some(100.0));
    assert_eq!(band1.get("type").and_then(JsonValue::as_str), Some("Int16"));

    let calibrated = CalibratedGeoRaster::open(&tif_path).expect("open negative-scale GeoTIFF");
    assert_eq!(
        calibrated.raw_raster().min_max_elevation(),
        Some((400.0, 420.0))
    );

    let (cal_min, cal_max) = calibrated
        .min_max_elevation()
        .expect("calibrated min/max elevation");
    assert!(
        cal_min <= cal_max,
        "min ({cal_min}) must be <= max ({cal_max})"
    );
    assert_eq!((cal_min, cal_max), (-5.0, 0.0));
    assert_eq!(calibrated.value_at(0, 0), Some(0.0));
    assert_eq!(calibrated.value_at(1, 0), Some(-2.0));
    assert_eq!(calibrated.value_at(0, 1), Some(-5.0));
    assert_eq!(calibrated.value_at(1, 1), None);

    // Bilinear midpoint between raw 400 (0.0) and raw 408 (-2.0) yields -1.0.
    let (x0, y0) = calibrated.cell_center(0, 0);
    let (x1, y1) = calibrated.cell_center(1, 0);
    let mid = calibrated
        .sample_bilinear(0.5 * (x0 + x1), 0.5 * (y0 + y1))
        .expect("negative-scale midpoint");
    assert!((mid - (-1.0)).abs() < 1e-12, "expected -1.0, got {mid}");
}

#[test]
fn absent_vs_explicit_calibration_and_unit_metadata_and_multiband() {
    let rt = GdalRuntime::global().expect("init staged GDAL runtime");
    let tmp = TempDir::new("metadata_presence");
    let gt = [500_000.0, 10.0, 0.0, 5_000_000.0, 0.0, -10.0];

    // 1. Completely absent scale, offset, and unit metadata.
    let absent_path = tmp.path().join("absent_meta.tif");
    write_projected_i16_geotiff(
        rt,
        &absent_path,
        Int16FixtureSpec {
            width: 2,
            height: 2,
            geo_transform: gt,
            epsg: 32610,
            nodata: None,
            scale: None,
            offset: None,
            unit_type: None,
            pixels: &[10, 20, 30, 40],
        },
    );
    let absent_info = run_staged_gdalinfo_json(rt, &absent_path);
    let absent_band = gdalinfo_band(&absent_info, 0);
    assert!(
        absent_band.get("scale").is_none(),
        "expected absent scale in gdalinfo JSON: {absent_band:?}"
    );
    assert!(
        absent_band.get("offset").is_none(),
        "expected absent offset in gdalinfo JSON: {absent_band:?}"
    );
    assert!(
        absent_band
            .get("unit")
            .and_then(JsonValue::as_str)
            .is_none_or(str::is_empty),
        "expected absent/empty unit in gdalinfo JSON: {absent_band:?}"
    );

    let absent = CalibratedGeoRaster::open(&absent_path).expect("open absent-meta GeoTIFF");
    assert_eq!(absent.calibration().scale, None);
    assert_eq!(absent.calibration().offset, None);
    assert_eq!(absent.calibration().unit_type, None);
    assert_eq!(absent.unit_type(), None);
    assert_eq!(absent.calibration().effective_scale(), 1.0);
    assert_eq!(absent.calibration().effective_offset(), 0.0);
    assert!(!absent.calibration().has_explicit_scale());
    assert!(!absent.calibration().has_explicit_offset());
    assert!(!absent.calibration().has_explicit_unit_type());
    assert!(!absent.calibration().has_explicit_calibration());
    assert!(!absent.calibration().has_explicit_metadata());
    assert!(!absent.calibration().is_calibrated());
    assert_eq!(absent.value_at(0, 0), Some(10.0));
    assert_eq!(absent.min_max_value(), Some((10.0, 40.0)));

    // 2. Explicit identity calibration (scale = Some(1.0), offset = Some(0.0)) with absent unit
    //    type via a real GDAL VRT wrapping the Int16 GeoTIFF: GDAL's VRT driver preserves
    //    pbSuccess == 1 for explicit <Scale>1.0</Scale> and <Offset>0.0</Offset>, so the facade
    //    distinguishes explicit Some(1.0)/Some(0.0) from absent None/None.
    //    (Note: gdalinfo -json omits scale/offset keys when scale == 1.0 && offset == 0.0.)
    let explicit_id_vrt = tmp.path().join("explicit_identity.vrt");
    let vrt_xml = format!(
        r#"<VRTDataset rasterXSize="2" rasterYSize="2">
  <SRS dataAxisToSRSAxisMapping="1,2">EPSG:32610</SRS>
  <GeoTransform>500000.0, 10.0, 0.0, 5000000.0, 0.0, -10.0</GeoTransform>
  <VRTRasterBand dataType="Int16" band="1">
    <Scale>1.0</Scale>
    <Offset>0.0</Offset>
    <SimpleSource>
      <SourceFilename relativeToVRT="1">{}</SourceFilename>
      <SourceBand>1</SourceBand>
    </SimpleSource>
  </VRTRasterBand>
</VRTDataset>
"#,
        absent_path
            .file_name()
            .expect("absent filename")
            .to_string_lossy()
    );
    fs::write(&explicit_id_vrt, vrt_xml).expect("write explicit identity VRT");

    let explicit_id_info = run_staged_gdalinfo_json(rt, &explicit_id_vrt);
    let explicit_id_band = gdalinfo_band(&explicit_id_info, 0);
    assert_eq!(
        explicit_id_band.get("type").and_then(JsonValue::as_str),
        Some("Int16")
    );
    assert!(
        explicit_id_band
            .get("unit")
            .and_then(JsonValue::as_str)
            .is_none_or(str::is_empty),
        "expected absent unit in explicit-identity VRT: {explicit_id_band:?}"
    );

    let explicit_id =
        CalibratedGeoRaster::open(&explicit_id_vrt).expect("open explicit-identity VRT");
    assert_eq!(explicit_id.calibration().scale, Some(1.0));
    assert_eq!(explicit_id.calibration().offset, Some(0.0));
    assert_eq!(explicit_id.calibration().unit_type, None);
    assert!(explicit_id.calibration().has_explicit_scale());
    assert!(explicit_id.calibration().has_explicit_offset());
    assert!(!explicit_id.calibration().has_explicit_unit_type());
    assert!(explicit_id.calibration().has_explicit_calibration());
    assert!(explicit_id.calibration().has_explicit_metadata());
    assert!(!explicit_id.calibration().is_calibrated());
    assert_eq!(explicit_id.value_at(1, 1), Some(40.0));
    assert_ne!(absent.calibration(), explicit_id.calibration());

    // 2b. Partial explicit metadata on a real GeoTIFF: explicit offset=5.0 with absent unit,
    //     cross-checked via gdalinfo -json.
    let offset_only_path = tmp.path().join("explicit_offset_only.tif");
    write_projected_i16_geotiff(
        rt,
        &offset_only_path,
        Int16FixtureSpec {
            width: 2,
            height: 2,
            geo_transform: gt,
            epsg: 32610,
            nodata: None,
            scale: None,
            offset: Some(5.0),
            unit_type: None,
            pixels: &[10, 20, 30, 40],
        },
    );
    let offset_only_info = run_staged_gdalinfo_json(rt, &offset_only_path);
    let offset_only_band = gdalinfo_band(&offset_only_info, 0);
    assert_eq!(
        offset_only_band.get("offset").and_then(JsonValue::as_f64),
        Some(5.0),
        "expected offset=5.0 in gdalinfo JSON: {offset_only_band:?}"
    );
    assert!(
        offset_only_band
            .get("unit")
            .and_then(JsonValue::as_str)
            .is_none_or(str::is_empty)
    );
    let offset_only =
        CalibratedGeoRaster::open(&offset_only_path).expect("open offset-only GeoTIFF");
    assert_eq!(offset_only.calibration().offset, Some(5.0));
    assert_eq!(offset_only.calibration().effective_scale(), 1.0);
    assert_eq!(offset_only.unit_type(), None);
    assert!(offset_only.calibration().has_explicit_offset());
    assert!(offset_only.calibration().has_explicit_calibration());
    assert!(!offset_only.calibration().has_explicit_unit_type());
    assert!(offset_only.calibration().is_calibrated());
    assert_eq!(offset_only.value_at(0, 0), Some(15.0));
    assert_eq!(offset_only.min_max_value(), Some((15.0, 45.0)));

    // 3. Explicit non-metre unit ("foot"): stays in declared units without unit conversion.
    let foot_path = tmp.path().join("explicit_foot.tif");
    write_projected_i16_geotiff(
        rt,
        &foot_path,
        Int16FixtureSpec {
            width: 2,
            height: 2,
            geo_transform: gt,
            epsg: 32610,
            nodata: None,
            scale: Some(0.5),
            offset: Some(10.0),
            unit_type: Some("foot"),
            pixels: &[20, 40, 60, 80],
        },
    );
    let foot_info = run_staged_gdalinfo_json(rt, &foot_path);
    let foot_band = gdalinfo_band(&foot_info, 0);
    assert_eq!(
        foot_band.get("unit").and_then(JsonValue::as_str),
        Some("foot"),
        "expected unit='foot' in gdalinfo JSON: {foot_band:?}"
    );

    let foot = CalibratedGeoRaster::open(&foot_path).expect("open foot GeoTIFF");
    assert_eq!(foot.unit_type(), Some("foot"));
    assert!(foot.calibration().has_explicit_unit_type());
    assert!(foot.calibration().is_calibrated());
    // 20 * 0.5 + 10.0 = 20.0 ft (no implicit feet->metres conversion).
    assert_eq!(foot.value_at(0, 0), Some(20.0));
    assert_eq!(foot.min_max_value(), Some((20.0, 50.0)));

    // 4. Multi-band GeoTIFF: open_band_calibrated reads band 2's independent calibration.
    let multi_path = tmp.path().join("multiband_cal.tif");
    let mut ds = rt
        .create_raster(
            "GTiff",
            &multi_path,
            RasterSpec {
                width: 2,
                height: 2,
                bands: 2,
                data_type: GdalDataType::Int16,
            },
            &["COMPRESS=NONE"],
        )
        .expect("create 2-band Int16 GeoTIFF");
    let srs = rt.srs_from_epsg(32610).expect("EPSG:32610");
    ds.set_spatial_ref(&srs).expect("set srs");
    ds.set_geo_transform(&gt).expect("set gt");
    {
        let mut b1 = ds.band(1).expect("band 1");
        b1.set_scale(0.25).expect("b1 scale");
        b1.set_offset(-100.0).expect("b1 offset");
        b1.set_unit_type("metre").expect("b1 unit");
        b1.write_i16(0, 0, 2, 2, &[400, 408, 412, 416])
            .expect("write b1");
    }
    {
        let mut b2 = ds.band(2).expect("band 2");
        b2.set_scale(2.0).expect("b2 scale");
        b2.set_offset(5.0).expect("b2 offset");
        b2.set_unit_type("foot").expect("b2 unit");
        b2.write_i16(0, 0, 2, 2, &[10, 20, 30, 40])
            .expect("write b2");
    }
    ds.flush_cache().expect("flush multiband");
    ds.close().expect("close multiband");

    let b1 = GeoRaster::open_band_calibrated(&multi_path, 1).expect("open band 1 calibrated");
    let b2 = GeoRaster::open_band_calibrated(&multi_path, 2).expect("open band 2 calibrated");
    assert_eq!(b1.unit_type(), Some("metre"));
    assert_eq!(b1.value_at(0, 0), Some(0.0));
    assert_eq!(b2.unit_type(), Some("foot"));
    assert_eq!(b2.calibration().scale, Some(2.0));
    assert_eq!(b2.calibration().offset, Some(5.0));
    assert_eq!(b2.value_at(0, 0), Some(25.0));
    assert_eq!(b2.min_max_value(), Some((25.0, 85.0)));
}

#[test]
fn rejects_non_finite_scale_offset_and_non_finite_calibrated_results() {
    let rt = GdalRuntime::global().expect("init staged GDAL runtime");
    let tmp = TempDir::new("non_finite");
    let gt = [500_000.0, 10.0, 0.0, 5_000_000.0, 0.0, -10.0];

    // 1. BandCalibration::new rejects all non-finite scale/offset combinations.
    for (scale, offset) in [
        (Some(f64::NAN), None),
        (Some(f64::INFINITY), None),
        (Some(f64::NEG_INFINITY), None),
        (None, Some(f64::NAN)),
        (None, Some(f64::INFINITY)),
        (None, Some(f64::NEG_INFINITY)),
        (Some(f64::NAN), Some(f64::INFINITY)),
    ] {
        let err = BandCalibration::new(scale, offset, Some("metre".into()))
            .expect_err("non-finite calibration parameter must be rejected");
        assert!(
            matches!(err, GisError::InvalidInput(_)),
            "expected GisError::InvalidInput for ({scale:?}, {offset:?}), got {err:?}"
        );
    }

    // 2. CalibratedGeoRaster::from_raw / GeoRaster::with_calibration reject non-finite metadata.
    let base_tif = tmp.path().join("base_int16.tif");
    write_projected_i16_geotiff(
        rt,
        &base_tif,
        Int16FixtureSpec {
            width: 2,
            height: 2,
            geo_transform: gt,
            epsg: 32610,
            nodata: None,
            scale: None,
            offset: None,
            unit_type: None,
            pixels: &[10, 20, 30, 40],
        },
    );
    let raw = GeoRaster::open(&base_tif).expect("open base GeoTIFF");
    assert!(matches!(
        CalibratedGeoRaster::from_raw(
            raw.clone(),
            BandCalibration {
                scale: Some(f64::NAN),
                offset: Some(0.0),
                unit_type: None,
            }
        ),
        Err(GisError::InvalidInput(_))
    ));
    assert!(matches!(
        raw.clone().with_calibration(BandCalibration {
            scale: Some(1.0),
            offset: Some(f64::NEG_INFINITY),
            unit_type: None,
        }),
        Err(GisError::InvalidInput(_))
    ));

    // 3. Real GDAL VRT datasets carrying non-finite <Scale> / <Offset> metadata must be
    //    unconditionally rejected on CalibratedGeoRaster::open with GisError::InvalidInput.
    let base_name = base_tif
        .file_name()
        .expect("base filename")
        .to_string_lossy()
        .to_string();
    for (tag, scale_xml, offset_xml) in [
        ("nan_scale", "<Scale>nan</Scale>", "<Offset>0.0</Offset>"),
        ("inf_scale", "<Scale>inf</Scale>", "<Offset>0.0</Offset>"),
        ("nan_offset", "<Scale>1.0</Scale>", "<Offset>nan</Offset>"),
        (
            "neg_inf_offset",
            "<Scale>1.0</Scale>",
            "<Offset>-inf</Offset>",
        ),
    ] {
        let bad_vrt = tmp.path().join(format!("{tag}.vrt"));
        let xml = format!(
            r#"<VRTDataset rasterXSize="2" rasterYSize="2">
  <SRS dataAxisToSRSAxisMapping="1,2">EPSG:32610</SRS>
  <GeoTransform>500000.0, 10.0, 0.0, 5000000.0, 0.0, -10.0</GeoTransform>
  <VRTRasterBand dataType="Int16" band="1">
    {scale_xml}
    {offset_xml}
    <SimpleSource>
      <SourceFilename relativeToVRT="1">{base_name}</SourceFilename>
      <SourceBand>1</SourceBand>
    </SimpleSource>
  </VRTRasterBand>
</VRTDataset>
"#
        );
        fs::write(&bad_vrt, xml).expect("write non-finite VRT");
        let err = CalibratedGeoRaster::open(&bad_vrt)
            .expect_err("non-finite GDAL band calibration must fail closed on open");
        assert!(
            matches!(err, GisError::InvalidInput(_)),
            "expected GisError::InvalidInput for {tag}, got {err:?}"
        );
    }

    // 4. Real Float64 GeoTIFF with finite scale/offset where a cell overflows f64 on calibration.
    let overflow_tif = tmp.path().join("overflow_f64.tif");
    {
        let mut ds = rt
            .create_raster(
                "GTiff",
                &overflow_tif,
                RasterSpec {
                    width: 2,
                    height: 2,
                    bands: 1,
                    data_type: GdalDataType::Float64,
                },
                &["COMPRESS=NONE"],
            )
            .expect("create Float64 GeoTIFF");
        let srs = rt.srs_from_epsg(32610).expect("EPSG:32610");
        ds.set_spatial_ref(&srs).expect("set srs");
        ds.set_geo_transform(&gt).expect("set gt");
        {
            let mut band = ds.band(1).expect("band 1");
            band.set_scale(1.0e200).expect("set huge finite scale");
            band.set_offset(0.0).expect("set finite offset");
            band.write_f64(0, 0, 2, 2, &[1.0, 1.0e200, 1.0, 2.0])
                .expect("write Float64 pixels");
        }
        ds.flush_cache().expect("flush overflow GeoTIFF");
        ds.close().expect("close overflow GeoTIFF");
    }

    let overflow = CalibratedGeoRaster::open(&overflow_tif).expect("open finite-scale GeoTIFF");
    assert_eq!(overflow.calibration().scale, Some(1.0e200));
    // Raw pixel 1.0e200 is finite in raw space, but raw * 1.0e200 overflows to +Inf.
    assert_eq!(overflow.raw_raster().elev_at(1, 0), Some(1.0e200));
    assert_eq!(overflow.value_at(0, 0), Some(1.0e200));
    assert_eq!(overflow.value_at(1, 0), None);
    assert_eq!(overflow.value_at(0, 1), Some(1.0e200));
    assert_eq!(overflow.value_at(1, 1), Some(2.0e200));
    assert_eq!(overflow.min_max_value(), Some((1.0e200, 2.0e200)));

    // Bilinear sampling touching the overflowing neighbor (1, 0) must return None.
    let (c00_x, c00_y) = overflow.cell_center(0, 0);
    let (c10_x, c10_y) = overflow.cell_center(1, 0);
    assert_eq!(overflow.sample_bilinear(c00_x, c00_y), Some(1.0e200));
    assert_eq!(overflow.sample_bilinear(c10_x, c10_y), None);
    assert_eq!(
        overflow.sample_bilinear(0.5 * (c00_x + c10_x), 0.5 * (c00_y + c10_y)),
        None
    );

    // Direct BandCalibration::apply / try_apply reject overflow (both multiplicative and additive).
    assert_eq!(overflow.calibration().apply(1.0e200), None);
    assert!(matches!(
        overflow.calibration().try_apply(1.0e200),
        Err(GisError::InvalidInput(_))
    ));
    let add_overflow = BandCalibration::new(Some(1.0), Some(1.0e308), None).expect("finite cal");
    assert_eq!(add_overflow.apply(1.0e308), None);
    assert!(matches!(
        add_overflow.try_apply(1.0e308),
        Err(GisError::InvalidInput(_))
    ));

    // When every cell overflows calibration, min_max_value returns None.
    let all_overflow = raw
        .with_calibration(BandCalibration::new(Some(1.0e308), Some(0.0), None).expect("cal"))
        .expect("wrap all-overflow raster");
    assert_eq!(all_overflow.min_max_value(), None);
}

#[test]
fn existing_rainier_synthetic_fixture_regression_matches_raw_georaster() {
    // Regression coverage on the existing synthetic Mount Rainier UTM10N fixture
    // (see test_data/PROVENANCE.md — synthetic test fixture, not field validation).
    let rt = GdalRuntime::global().expect("init staged GDAL runtime");
    let rainier_path = test_data_dir().join("mt_rainier_patch_utm10n.tif");

    let raw = GeoRaster::open(&rainier_path).expect("open Rainier fixture raw");
    let calibrated =
        CalibratedGeoRaster::open(&rainier_path).expect("open Rainier fixture calibrated");

    assert_eq!(calibrated.raw_raster(), &raw);
    assert_eq!(calibrated.dims(), (65, 65));
    assert_eq!(calibrated.crs_code(), Some("EPSG:32610"));
    assert_eq!(calibrated.raw_nodata(), Some(-9999.0));

    // Cross-check calibration metadata against staged gdalinfo -json.
    let info = run_staged_gdalinfo_json(rt, &rainier_path);
    let band1 = gdalinfo_band(&info, 0);
    assert_eq!(
        calibrated.calibration().scale,
        band1.get("scale").and_then(JsonValue::as_f64)
    );
    assert_eq!(
        calibrated.calibration().offset,
        band1.get("offset").and_then(JsonValue::as_f64)
    );
    let expected_unit = band1
        .get("unit")
        .and_then(JsonValue::as_str)
        .filter(|s| !s.is_empty());
    assert_eq!(calibrated.unit_type(), expected_unit);

    // Since the fixture carries no non-identity scale/offset, calibrated queries match raw exactly.
    assert!(!calibrated.calibration().is_calibrated());
    assert_eq!(calibrated.min_max_elevation(), raw.min_max_elevation());
    for &(col, row) in &[(0, 0), (32, 32), (64, 64), (17, 41)] {
        assert_eq!(calibrated.value_at(col, row), raw.elev_at(col, row));
        let (cx, cy) = raw.cell_center(col, row);
        assert_eq!(
            calibrated.sample_bilinear(cx, cy),
            raw.sample_bilinear(cx, cy)
        );
    }
    let (center_x, center_y) = raw.bounds().center();
    let xf = CrsTransform::new("EPSG:32610", "EPSG:4326").expect("32610 -> 4326");
    let (lon, lat) = xf.forward(center_x, center_y).expect("forward center");
    assert_eq!(
        calibrated.sample_wgs84(lon, lat).expect("calibrated wgs84"),
        raw.sample_wgs84(lon, lat).expect("raw wgs84")
    );
}

struct TypedFixtureSpec<'a> {
    width: i32,
    height: i32,
    data_type: GdalDataType,
    geo_transform: [f64; 6],
    epsg: i32,
    nodata: Option<f64>,
    scale: Option<f64>,
    offset: Option<f64>,
    unit_type: Option<&'a str>,
    pixels_f64: &'a [f64],
}

fn write_projected_typed_geotiff(rt: GdalRuntime, path: &Path, spec: TypedFixtureSpec<'_>) {
    let mut ds = rt
        .create_raster(
            "GTiff",
            path,
            RasterSpec {
                width: spec.width,
                height: spec.height,
                bands: 1,
                data_type: spec.data_type,
            },
            &["COMPRESS=NONE"],
        )
        .expect("create typed GeoTIFF");
    let srs = rt.srs_from_epsg(spec.epsg).expect("create projected SRS");
    ds.set_spatial_ref(&srs).expect("set spatial ref");
    ds.set_geo_transform(&spec.geo_transform)
        .expect("set geotransform");
    {
        let mut band = ds.band(1).expect("band 1");
        if let Some(nd) = spec.nodata {
            band.set_nodata_value(nd).expect("set nodata");
        }
        if let Some(s) = spec.scale {
            band.set_scale(s).expect("set band scale");
        }
        if let Some(o) = spec.offset {
            band.set_offset(o).expect("set band offset");
        }
        if let Some(u) = spec.unit_type {
            band.set_unit_type(u).expect("set band unit type");
        }
        band.write_f64(0, 0, spec.width, spec.height, spec.pixels_f64)
            .expect("write pixels");
    }
    ds.flush_cache().expect("flush typed GeoTIFF");
    ds.close().expect("close typed GeoTIFF");
}

#[test]
fn calibrated_int32_and_uint32_adjacent_to_nodata_are_preserved_and_raw_stays_untouched() {
    let rt = GdalRuntime::global().expect("init staged GDAL runtime");
    let tmp = TempDir::new("int32_nodata_adj");
    let gt = [500_000.0, 10.0, 0.0, 5_000_000.0, 0.0, -10.0];

    // 1. Int32 GeoTIFF with nodata = i32::MAX (2147483647) and valid adjacent cells
    //    2147483644 and 2147483646. With raw tolerance (2147483647 * 1e-6 ~= 2147.48),
    //    raw GeoRaster::is_nodata discards 2147483646, whereas CalibratedGeoRaster uses
    //    exact integer nodata equality.
    let i32_tif = tmp.path().join("int32_adjacent_nodata.tif");
    let scale = 0.5;
    let offset = -1_073_741_820.0;
    write_projected_typed_geotiff(
        rt,
        &i32_tif,
        TypedFixtureSpec {
            width: 2,
            height: 2,
            data_type: GdalDataType::Int32,
            geo_transform: gt,
            epsg: 32610,
            nodata: Some(i32::MAX as f64),
            scale: Some(scale),
            offset: Some(offset),
            unit_type: Some("metre"),
            pixels_f64: &[
                (i32::MAX - 3) as f64, // 2147483644 -> 2.0
                (i32::MAX - 1) as f64, // 2147483646 -> 3.0
                (i32::MAX - 1) as f64, // 2147483646 -> 3.0
                i32::MAX as f64,       // 2147483647 -> None (exact nodata)
            ],
        },
    );

    let info = run_staged_gdalinfo_json(rt, &i32_tif);
    let band1 = gdalinfo_band(&info, 0);
    assert_eq!(band1.get("type").and_then(JsonValue::as_str), Some("Int32"));
    assert_eq!(
        band1.get("noDataValue").and_then(JsonValue::as_f64),
        Some(2_147_483_647.0)
    );

    let calibrated = CalibratedGeoRaster::open(&i32_tif).expect("open Int32 calibrated raster");
    assert_eq!(calibrated.source_data_type(), GdalDataType::Int32);
    assert_eq!(calibrated.raw_nodata(), Some(2_147_483_647.0));

    // Exact calibrated values preserved for adjacent valid Int32 cells; exact nodata rejected.
    assert_eq!(calibrated.value_at(0, 0), Some(2.0));
    assert_eq!(calibrated.value_at(1, 0), Some(3.0));
    assert_eq!(calibrated.value_at(0, 1), Some(3.0));
    assert_eq!(calibrated.value_at(1, 1), None);
    assert_eq!(calibrated.min_max_value(), Some((2.0, 3.0)));

    // Bilinear interpolation along valid row 0 (between 2147483644 -> 2.0 and 2147483646 -> 3.0).
    let (c00_x, c00_y) = calibrated.cell_center(0, 0);
    let (c10_x, c10_y) = calibrated.cell_center(1, 0);
    let mid = calibrated
        .sample_bilinear(0.5 * (c00_x + c10_x), 0.5 * (c00_y + c10_y))
        .expect("calibrated bilinear midpoint between adjacent Int32 cells");
    assert!((mid - 2.5).abs() < 1e-12, "expected 2.5, got {mid}");

    // Touching the exact nodata cell (1, 1) still poisons bilinear interpolation.
    let (nd_x, nd_y) = calibrated.cell_center(1, 1);
    assert_eq!(calibrated.sample_bilinear(nd_x, nd_y), None);
    assert_eq!(
        calibrated.sample_bilinear(0.5 * (c00_x + nd_x), 0.5 * (c00_y + nd_y)),
        None
    );

    // Existing raw GeoRaster behavior remains completely untouched.
    let raw_direct = GeoRaster::open(&i32_tif).expect("open Int32 raw raster");
    assert_eq!(calibrated.raw_raster(), &raw_direct);
    assert_eq!(raw_direct.elev_at(1, 0), None);
    assert_eq!(raw_direct.min_max_elevation(), None);

    // 2. UInt32 GeoTIFF with nodata = u32::MAX (4294967295) and valid adjacent 4294967294.
    let u32_tif = tmp.path().join("uint32_adjacent_nodata.tif");
    write_projected_typed_geotiff(
        rt,
        &u32_tif,
        TypedFixtureSpec {
            width: 2,
            height: 2,
            data_type: GdalDataType::UInt32,
            geo_transform: gt,
            epsg: 32610,
            nodata: Some(u32::MAX as f64),
            scale: Some(1.0),
            offset: Some(-4_294_967_290.0),
            unit_type: Some("metre"),
            pixels_f64: &[
                (u32::MAX - 3) as f64, // -> 2.0
                (u32::MAX - 1) as f64, // -> 4.0
                (u32::MAX - 2) as f64, // -> 3.0
                u32::MAX as f64,       // -> None
            ],
        },
    );
    let cal_u32 = CalibratedGeoRaster::open(&u32_tif).expect("open UInt32 calibrated raster");
    assert_eq!(cal_u32.source_data_type(), GdalDataType::UInt32);
    assert_eq!(cal_u32.value_at(0, 0), Some(2.0));
    assert_eq!(cal_u32.value_at(1, 0), Some(4.0));
    assert_eq!(cal_u32.value_at(0, 1), Some(3.0));
    assert_eq!(cal_u32.value_at(1, 1), None);
    assert_eq!(cal_u32.min_max_value(), Some((2.0, 4.0)));
}

#[test]
fn calibrated_infinite_and_nan_nodata_preserve_all_finite_cells() {
    let rt = GdalRuntime::global().expect("init staged GDAL runtime");
    let tmp = TempDir::new("inf_nodata");
    let gt = [500_000.0, 10.0, 0.0, 5_000_000.0, 0.0, -10.0];

    // 1. Float64 GeoTIFF with +inf nodata: finite cells must be preserved (previously rejected
    //    because tol = inf made (value - inf).abs() <= inf true for every finite value).
    let pos_inf_tif = tmp.path().join("f64_pos_inf_nodata.tif");
    write_projected_typed_geotiff(
        rt,
        &pos_inf_tif,
        TypedFixtureSpec {
            width: 2,
            height: 2,
            data_type: GdalDataType::Float64,
            geo_transform: gt,
            epsg: 32610,
            nodata: Some(f64::INFINITY),
            scale: Some(0.5),
            offset: Some(10.0),
            unit_type: Some("metre"),
            pixels_f64: &[10.0, 20.0, 30.0, f64::INFINITY],
        },
    );

    let cal_pos = CalibratedGeoRaster::open(&pos_inf_tif).expect("open +inf nodata Float64 raster");
    assert_eq!(cal_pos.raw_nodata(), Some(f64::INFINITY));
    assert_eq!(cal_pos.value_at(0, 0), Some(15.0));
    assert_eq!(cal_pos.value_at(1, 0), Some(20.0));
    assert_eq!(cal_pos.value_at(0, 1), Some(25.0));
    assert_eq!(cal_pos.value_at(1, 1), None);
    assert_eq!(cal_pos.min_max_value(), Some((15.0, 25.0)));

    let (c00_x, c00_y) = cal_pos.cell_center(0, 0);
    let (c10_x, c10_y) = cal_pos.cell_center(1, 0);
    let mid = cal_pos
        .sample_bilinear(0.5 * (c00_x + c10_x), 0.5 * (c00_y + c10_y))
        .expect("bilinear midpoint on finite cells with +inf nodata");
    assert!((mid - 17.5).abs() < 1e-12, "expected 17.5, got {mid}");
    let (nd_x, nd_y) = cal_pos.cell_center(1, 1);
    assert_eq!(cal_pos.sample_bilinear(nd_x, nd_y), None);

    // Existing raw GeoRaster behavior remains untouched.
    let raw_pos = GeoRaster::open(&pos_inf_tif).expect("open +inf nodata raw raster");
    assert_eq!(cal_pos.raw_raster(), &raw_pos);
    assert_eq!(raw_pos.elev_at(0, 0), None);
    assert_eq!(raw_pos.min_max_elevation(), None);

    // 2. Float32 GeoTIFF with -inf nodata: finite cells preserved, -inf rejected.
    let neg_inf_tif = tmp.path().join("f32_neg_inf_nodata.tif");
    write_projected_typed_geotiff(
        rt,
        &neg_inf_tif,
        TypedFixtureSpec {
            width: 2,
            height: 2,
            data_type: GdalDataType::Float32,
            geo_transform: gt,
            epsg: 32610,
            nodata: Some(f64::NEG_INFINITY),
            scale: Some(2.0),
            offset: Some(-5.0),
            unit_type: Some("metre"),
            pixels_f64: &[10.0, 20.0, 30.0, f64::NEG_INFINITY],
        },
    );
    let cal_neg = CalibratedGeoRaster::open(&neg_inf_tif).expect("open -inf nodata Float32 raster");
    assert_eq!(cal_neg.source_data_type(), GdalDataType::Float32);
    assert_eq!(cal_neg.raw_nodata(), Some(f64::NEG_INFINITY));
    assert_eq!(cal_neg.value_at(0, 0), Some(15.0));
    assert_eq!(cal_neg.value_at(1, 0), Some(35.0));
    assert_eq!(cal_neg.value_at(0, 1), Some(55.0));
    assert_eq!(cal_neg.value_at(1, 1), None);
    assert_eq!(cal_neg.min_max_value(), Some((15.0, 55.0)));

    // 3. Float64 GeoTIFF with NaN nodata: finite cells preserved, NaN cell returns None.
    let nan_tif = tmp.path().join("f64_nan_nodata.tif");
    write_projected_typed_geotiff(
        rt,
        &nan_tif,
        TypedFixtureSpec {
            width: 2,
            height: 2,
            data_type: GdalDataType::Float64,
            geo_transform: gt,
            epsg: 32610,
            nodata: Some(f64::NAN),
            scale: Some(1.0),
            offset: Some(5.0),
            unit_type: Some("metre"),
            pixels_f64: &[1.0, 3.0, 5.0, f64::NAN],
        },
    );
    let cal_nan = CalibratedGeoRaster::open(&nan_tif).expect("open NaN nodata Float64 raster");
    assert!(cal_nan.raw_nodata().is_some_and(f64::is_nan));
    assert_eq!(cal_nan.value_at(0, 0), Some(6.0));
    assert_eq!(cal_nan.value_at(1, 0), Some(8.0));
    assert_eq!(cal_nan.value_at(0, 1), Some(10.0));
    assert_eq!(cal_nan.value_at(1, 1), None);
    assert_eq!(cal_nan.min_max_value(), Some((6.0, 10.0)));
}

#[test]
fn calibrated_float64_and_float32_near_nodata_use_source_type_precision() {
    let rt = GdalRuntime::global().expect("init staged GDAL runtime");
    let tmp = TempDir::new("float_near_nodata");
    let gt = [500_000.0, 10.0, 0.0, 5_000_000.0, 0.0, -10.0];

    // 1. Float64 valid cells within raw's 1e-6 relative tolerance of nodata (-9999.0):
    //    |-9999.005 - (-9999.0)| = 0.005 <= 9999.0 * 1e-6 = 0.009999.
    let f64_rel_tif = tmp.path().join("f64_near_nodata_rel.tif");
    write_projected_typed_geotiff(
        rt,
        &f64_rel_tif,
        TypedFixtureSpec {
            width: 2,
            height: 2,
            data_type: GdalDataType::Float64,
            geo_transform: gt,
            epsg: 32610,
            nodata: Some(-9999.0),
            scale: Some(2.0),
            offset: Some(20_000.0),
            unit_type: Some("metre"),
            pixels_f64: &[-9999.005, -9998.995, -9998.5, -9999.0],
        },
    );
    let cal_f64_rel =
        CalibratedGeoRaster::open(&f64_rel_tif).expect("open Float64 relative near-nodata raster");
    let expected_c00 = -9999.005_f64 * 2.0 + 20_000.0;
    let expected_c10 = -9998.995_f64 * 2.0 + 20_000.0;
    let expected_c01 = -9998.5_f64 * 2.0 + 20_000.0;
    assert_eq!(cal_f64_rel.value_at(0, 0), Some(expected_c00));
    assert_eq!(cal_f64_rel.value_at(1, 0), Some(expected_c10));
    assert_eq!(cal_f64_rel.value_at(0, 1), Some(expected_c01));
    assert_eq!(cal_f64_rel.value_at(1, 1), None);
    assert_eq!(
        cal_f64_rel.min_max_value(),
        Some((expected_c00, expected_c01))
    );

    let (c00_x, c00_y) = cal_f64_rel.cell_center(0, 0);
    let (c10_x, c10_y) = cal_f64_rel.cell_center(1, 0);
    let mid_rel = cal_f64_rel
        .sample_bilinear(0.5 * (c00_x + c10_x), 0.5 * (c00_y + c10_y))
        .expect("Float64 near-nodata bilinear midpoint");
    assert!(
        (mid_rel - 0.5 * (expected_c00 + expected_c10)).abs() < 1e-12,
        "expected {}, got {mid_rel}",
        0.5 * (expected_c00 + expected_c10)
    );

    // 2. Float64 valid cell within raw's 1e-9 absolute floor of zero nodata (1e-10 vs 0.0).
    let f64_zero_tif = tmp.path().join("f64_zero_nodata.tif");
    write_projected_typed_geotiff(
        rt,
        &f64_zero_tif,
        TypedFixtureSpec {
            width: 2,
            height: 2,
            data_type: GdalDataType::Float64,
            geo_transform: gt,
            epsg: 32610,
            nodata: Some(0.0),
            scale: Some(1.0e10),
            offset: Some(0.0),
            unit_type: Some("metre"),
            pixels_f64: &[1.0e-10, 3.0e-10, 2.0e-10, 0.0],
        },
    );
    let cal_f64_zero =
        CalibratedGeoRaster::open(&f64_zero_tif).expect("open Float64 zero-nodata raster");
    assert!((cal_f64_zero.value_at(0, 0).expect("valid 1e-10") - 1.0).abs() < 1e-12);
    assert!((cal_f64_zero.value_at(1, 0).expect("valid 3e-10") - 3.0).abs() < 1e-12);
    assert!((cal_f64_zero.value_at(0, 1).expect("valid 2e-10") - 2.0).abs() < 1e-12);
    assert_eq!(cal_f64_zero.value_at(1, 1), None);
    let (zmin, zmax) = cal_f64_zero.min_max_value().expect("zero-nodata extrema");
    assert!((zmin - 1.0).abs() < 1e-12 && (zmax - 3.0).abs() < 1e-12);

    // 3. Float32 1-ULP adjacent-to-nodata cell (-9999.0009765625 vs -9999.0) and near-zero
    //    cell (1e-10_f32 vs 0.0) are preserved instead of discarded by the 1e-6/1e-9 raw tol.
    let f32_adj = f32::from_bits((-9999.0_f32).to_bits() + 1);
    let f32_tif = tmp.path().join("f32_1ulp_near_nodata.tif");
    write_projected_typed_geotiff(
        rt,
        &f32_tif,
        TypedFixtureSpec {
            width: 2,
            height: 2,
            data_type: GdalDataType::Float32,
            geo_transform: gt,
            epsg: 32610,
            nodata: Some(-9999.0),
            scale: Some(1.0),
            offset: Some(10_000.0),
            unit_type: Some("metre"),
            pixels_f64: &[f64::from(f32_adj), 1.0, 2.0, -9999.0],
        },
    );
    let cal_f32 = CalibratedGeoRaster::open(&f32_tif).expect("open Float32 1-ULP raster");
    assert_eq!(cal_f32.source_data_type(), GdalDataType::Float32);
    let expected_adj = f64::from(f32_adj) + 10_000.0;
    assert_eq!(cal_f32.value_at(0, 0), Some(expected_adj));
    assert_eq!(cal_f32.value_at(1, 0), Some(10_001.0));
    assert_eq!(cal_f32.value_at(0, 1), Some(10_002.0));
    assert_eq!(cal_f32.value_at(1, 1), None);
    assert_eq!(cal_f32.min_max_value(), Some((expected_adj, 10_002.0)));

    let f32_zero_tif = tmp.path().join("f32_zero_nodata.tif");
    let f32_tiny: f32 = 1.0e-10;
    write_projected_typed_geotiff(
        rt,
        &f32_zero_tif,
        TypedFixtureSpec {
            width: 2,
            height: 2,
            data_type: GdalDataType::Float32,
            geo_transform: gt,
            epsg: 32610,
            nodata: Some(0.0),
            scale: Some(1.0e10),
            offset: Some(0.0),
            unit_type: Some("metre"),
            pixels_f64: &[f64::from(f32_tiny), 1.0, 2.0, 0.0],
        },
    );
    let cal_f32_zero =
        CalibratedGeoRaster::open(&f32_zero_tif).expect("open Float32 zero-nodata raster");
    assert_eq!(
        cal_f32_zero.value_at(0, 0),
        Some(f64::from(f32_tiny) * 1.0e10)
    );
    assert_eq!(cal_f32_zero.value_at(1, 1), None);
    assert_eq!(
        cal_f32_zero.min_max_value(),
        Some((f64::from(f32_tiny) * 1.0e10, 2.0e10))
    );

    // 4. Float32 VRT with non-binary-exact decimal nodata (-9999.1) still masks -9999.1_f32
    //    while preserving its 1-ULP neighbor, and out-of-range / underflowing finite f64
    //    nodata sentinels (1e100, 1e-50) never discard finite Float32 cells (including 0.0).
    let f32_src = tmp.path().join("f32_vrt_source.tif");
    let f32_dec_nd: f32 = -9999.1;
    let f32_dec_adj = f32::from_bits(f32_dec_nd.to_bits() + 1);
    write_projected_typed_geotiff(
        rt,
        &f32_src,
        TypedFixtureSpec {
            width: 2,
            height: 2,
            data_type: GdalDataType::Float32,
            geo_transform: gt,
            epsg: 32610,
            nodata: None,
            scale: None,
            offset: None,
            unit_type: None,
            pixels_f64: &[f64::from(f32_dec_nd), f64::from(f32_dec_adj), 0.0, 20.0],
        },
    );
    let src_name = f32_src
        .file_name()
        .expect("f32_src filename")
        .to_string_lossy();

    let dec_vrt = tmp.path().join("f32_decimal_nodata.vrt");
    fs::write(
        &dec_vrt,
        format!(
            r#"<VRTDataset rasterXSize="2" rasterYSize="2">
  <SRS dataAxisToSRSAxisMapping="1,2">EPSG:32610</SRS>
  <GeoTransform>500000.0, 10.0, 0.0, 5000000.0, 0.0, -10.0</GeoTransform>
  <VRTRasterBand dataType="Float32" band="1">
    <NoDataValue>-9999.1</NoDataValue>
    <Scale>1.0</Scale>
    <Offset>0.0</Offset>
    <SimpleSource>
      <SourceFilename relativeToVRT="1">{src_name}</SourceFilename>
      <SourceBand>1</SourceBand>
    </SimpleSource>
  </VRTRasterBand>
</VRTDataset>
"#
        ),
    )
    .expect("write Float32 decimal-nodata VRT");
    let cal_dec = CalibratedGeoRaster::open(&dec_vrt).expect("open Float32 decimal-nodata VRT");
    assert_eq!(cal_dec.value_at(0, 0), None);
    assert_eq!(cal_dec.value_at(1, 0), Some(f64::from(f32_dec_adj)));
    assert_eq!(cal_dec.value_at(0, 1), Some(0.0));
    assert_eq!(cal_dec.value_at(1, 1), Some(20.0));

    for (tag, nd_xml) in [("overflow_f32_nd", "1e100"), ("underflow_f32_nd", "1e-50")] {
        let edge_vrt = tmp.path().join(format!("{tag}.vrt"));
        fs::write(
            &edge_vrt,
            format!(
                r#"<VRTDataset rasterXSize="2" rasterYSize="2">
  <SRS dataAxisToSRSAxisMapping="1,2">EPSG:32610</SRS>
  <GeoTransform>500000.0, 10.0, 0.0, 5000000.0, 0.0, -10.0</GeoTransform>
  <VRTRasterBand dataType="Float32" band="1">
    <NoDataValue>{nd_xml}</NoDataValue>
    <SimpleSource>
      <SourceFilename relativeToVRT="1">{src_name}</SourceFilename>
      <SourceBand>1</SourceBand>
    </SimpleSource>
  </VRTRasterBand>
</VRTDataset>
"#
            ),
        )
        .expect("write Float32 edge-nodata VRT");
        let cal_edge = CalibratedGeoRaster::open(&edge_vrt).expect("open Float32 edge-nodata VRT");
        assert_eq!(cal_edge.value_at(0, 0), Some(f64::from(f32_dec_nd)));
        assert_eq!(cal_edge.value_at(1, 0), Some(f64::from(f32_dec_adj)));
        assert_eq!(cal_edge.value_at(0, 1), Some(0.0));
        assert_eq!(cal_edge.value_at(1, 1), Some(20.0));
    }
}
