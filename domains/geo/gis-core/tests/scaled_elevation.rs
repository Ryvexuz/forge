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

mod osm_way_profile {
    use std::fmt::Write as _;
    use std::fs;
    use std::path::Path;

    use foundation::json::JsonValue;
    use gis_core::gdal_native::{GdalDataType, GdalRuntime, RasterSpec};
    use gis_core::proj_native::{ProjContext, ProjLibrary};
    use gis_core::{
        BandCalibration, CalibratedGeoRaster, CrsTransform, GeoRaster, GisError, LonLat,
        OsmDataset, WayProfile, WayProfileSample,
    };

    use super::{
        Int16FixtureSpec, TempDir, gdalinfo_band, run_staged_gdalinfo_json, test_data_dir,
        write_projected_i16_geotiff,
    };

    /// Explicitly verifies that real native PROJ 9+ and GDAL runtimes are loaded (no fallback).
    fn assert_real_native_proj_and_gdal() -> GdalRuntime {
        let proj_lib = ProjLibrary::global().expect("load native PROJ library");
        let proj_info = proj_lib.info();
        assert!(
            proj_info.major >= 9,
            "expected native PROJ >= 9, got {}.{}.{} ({})",
            proj_info.major,
            proj_info.minor,
            proj_info.patch,
            proj_info.version
        );
        let proj_ctx = ProjContext::new().expect("create native ProjContext");
        let db_path = proj_ctx
            .database_path()
            .expect("native PROJ proj.db path must be configured");
        assert!(
            Path::new(&db_path).is_file(),
            "native PROJ database missing at {db_path}"
        );

        let rt = GdalRuntime::global().expect("load native GDAL runtime");
        let gdal_version = rt.version_name();
        assert!(
            !gdal_version.is_empty(),
            "native GDAL version string must be non-empty"
        );
        let (proj_data, gdal_data) = rt.configured_data_dirs();
        assert!(
            Path::new(&proj_data).is_dir(),
            "native PROJ_DATA dir missing: {proj_data}"
        );
        assert!(
            Path::new(&gdal_data).is_dir(),
            "native GDAL_DATA dir missing: {gdal_data}"
        );
        let gdalinfo = rt
            .find_staged_tool("gdalinfo")
            .expect("staged native gdalinfo binary must exist under FORGE_NATIVE_ROOT");
        assert!(
            gdalinfo.is_file(),
            "staged gdalinfo missing at {}",
            gdalinfo.display()
        );
        rt
    }

    /// Independent WGS84 ellipsoidal geodesic inverse distance (Vincenty, 1975) in metres.
    ///
    /// Implemented independently in the integration test rather than calling `gis_core`'s
    /// geodesic helpers or PROJ `proj_geod`.
    fn independent_wgs84_vincenty_m(a: LonLat, b: LonLat) -> f64 {
        const WGS84_A: f64 = 6_378_137.0;
        const WGS84_F: f64 = 1.0 / 298.257_223_563;
        const WGS84_B: f64 = WGS84_A * (1.0 - WGS84_F);

        if (a.lon_deg - b.lon_deg).abs() == 0.0 && (a.lat_deg - b.lat_deg).abs() == 0.0 {
            return 0.0;
        }

        let phi1 = a.lat_deg.to_radians();
        let phi2 = b.lat_deg.to_radians();
        let u1 = ((1.0 - WGS84_F) * phi1.tan()).atan();
        let u2 = ((1.0 - WGS84_F) * phi2.tan()).atan();
        let (sin_u1, cos_u1) = u1.sin_cos();
        let (sin_u2, cos_u2) = u2.sin_cos();

        let l_rad = (b.lon_deg - a.lon_deg).to_radians();
        let mut lambda = l_rad;

        let mut sin_sigma = 0.0;
        let mut cos_sigma = 0.0;
        let mut sigma = 0.0;
        let mut cos_sq_alpha = 0.0;
        let mut cos_2sigma_m = 0.0;
        let mut converged = false;

        for _ in 0..200 {
            let (sin_lambda, cos_lambda) = lambda.sin_cos();
            let t1 = cos_u2 * sin_lambda;
            let t2 = cos_u1 * sin_u2 - sin_u1 * cos_u2 * cos_lambda;
            sin_sigma = t1.hypot(t2);
            if sin_sigma == 0.0 {
                return 0.0;
            }
            cos_sigma = sin_u1 * sin_u2 + cos_u1 * cos_u2 * cos_lambda;
            sigma = sin_sigma.atan2(cos_sigma);
            let sin_alpha = (cos_u1 * cos_u2 * sin_lambda) / sin_sigma;
            cos_sq_alpha = 1.0 - sin_alpha * sin_alpha;
            cos_2sigma_m = if cos_sq_alpha != 0.0 {
                cos_sigma - (2.0 * sin_u1 * sin_u2) / cos_sq_alpha
            } else {
                0.0
            };
            let c = (WGS84_F / 16.0) * cos_sq_alpha * (4.0 + WGS84_F * (4.0 - 3.0 * cos_sq_alpha));
            let prev_lambda = lambda;
            lambda = l_rad
                + (1.0 - c)
                    * WGS84_F
                    * sin_alpha
                    * (sigma
                        + c * sin_sigma
                            * (cos_2sigma_m
                                + c * cos_sigma * (-1.0 + 2.0 * cos_2sigma_m * cos_2sigma_m)));
            if (lambda - prev_lambda).abs() < 1e-12 {
                converged = true;
                break;
            }
        }
        assert!(
            converged,
            "independent Vincenty inverse failed to converge for {a:?} -> {b:?}"
        );

        let u_sq = cos_sq_alpha * (WGS84_A * WGS84_A - WGS84_B * WGS84_B) / (WGS84_B * WGS84_B);
        let big_a =
            1.0 + (u_sq / 16384.0) * (4096.0 + u_sq * (-768.0 + u_sq * (320.0 - 175.0 * u_sq)));
        let big_b = (u_sq / 1024.0) * (256.0 + u_sq * (-128.0 + u_sq * (74.0 - 47.0 * u_sq)));
        let delta_sigma = big_b
            * sin_sigma
            * (cos_2sigma_m
                + 0.25
                    * big_b
                    * (cos_sigma * (-1.0 + 2.0 * cos_2sigma_m * cos_2sigma_m)
                        - (big_b / 6.0)
                            * cos_2sigma_m
                            * (-3.0 + 4.0 * sin_sigma * sin_sigma)
                            * (-3.0 + 4.0 * cos_2sigma_m * cos_2sigma_m)));
        WGS84_B * big_a * (sigma - delta_sigma)
    }

    fn independent_cumulative_vincenty_m(coords: &[LonLat]) -> Vec<f64> {
        let mut out = Vec::with_capacity(coords.len());
        let mut acc = 0.0;
        for (i, &c) in coords.iter().enumerate() {
            if i > 0 {
                acc += independent_wgs84_vincenty_m(coords[i - 1], c);
            }
            out.push(acc);
        }
        out
    }

    fn assert_cumulative_distances_match_vincenty(
        profile: &WayProfile,
        osm: &OsmDataset,
        tol_m: f64,
    ) -> f64 {
        let coords: Vec<LonLat> = profile
            .samples()
            .iter()
            .map(|s| {
                osm.nodes
                    .iter()
                    .find(|n| n.id == s.node_id)
                    .expect("node exists in OSM")
                    .coord
            })
            .collect();
        let expected = independent_cumulative_vincenty_m(&coords);
        assert_eq!(profile.len(), expected.len());
        let mut max_delta = 0.0_f64;
        for (i, (sample, &exp_d)) in profile.samples().iter().zip(expected.iter()).enumerate() {
            if i == 0 {
                assert_eq!(
                    sample.distance_m, 0.0,
                    "first vertex cumulative distance must be 0.0"
                );
            } else {
                assert!(
                    sample.distance_m >= profile.samples()[i - 1].distance_m,
                    "cumulative distance must be non-decreasing at vertex {i}: {} < {}",
                    sample.distance_m,
                    profile.samples()[i - 1].distance_m
                );
            }
            let delta = (sample.distance_m - exp_d).abs();
            max_delta = max_delta.max(delta);
            assert!(
                delta <= tol_m,
                "vertex {i} (node {}) PROJ vs independent Vincenty delta {delta:.6} m exceeds {tol_m} m (proj={}, vincenty={exp_d})",
                sample.node_id,
                sample.distance_m
            );
        }
        let expected_total = profile.samples().last().map_or(0.0, |s| s.distance_m);
        assert_eq!(profile.total_distance_m(), expected_total);
        max_delta
    }

    fn build_osm_xml(nodes: &[(u64, f64, f64)], ways: &[(u64, &[u64])]) -> String {
        let mut xml =
            String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<osm version=\"0.6\">\n");
        for &(id, lat, lon) in nodes {
            writeln!(
                xml,
                "  <node id=\"{id}\" version=\"1\" lat=\"{lat:.7}\" lon=\"{lon:.7}\"/>"
            )
            .expect("write node xml");
        }
        for &(way_id, refs) in ways {
            writeln!(xml, "  <way id=\"{way_id}\" version=\"1\">").expect("write way open");
            for &nd in refs {
                writeln!(xml, "    <nd ref=\"{nd}\"/>").expect("write nd ref");
            }
            writeln!(xml, "  </way>").expect("write way close");
        }
        xml.push_str("</osm>\n");
        xml
    }

    #[test]
    fn rainier_osm_way_2001_profile_xy_values_unit_and_vincenty_parity() {
        let rt = assert_real_native_proj_and_gdal();

        let osm_path = test_data_dir().join("mt_rainier_patch_features.osm");
        let tif_path = test_data_dir().join("mt_rainier_patch_utm10n.tif");
        let osm_xml = fs::read_to_string(&osm_path).expect("read committed Rainier .osm");
        let osm = OsmDataset::from_xml(&osm_xml).expect("parse committed Rainier .osm");
        let calibrated =
            CalibratedGeoRaster::open(&tif_path).expect("open committed Rainier UTM10N GeoTIFF");

        // Cross-check band unit absence against native gdalinfo -json.
        let info = run_staged_gdalinfo_json(rt, &tif_path);
        let band1 = gdalinfo_band(&info, 0);
        let gdal_unit = band1
            .get("unit")
            .and_then(JsonValue::as_str)
            .filter(|u| !u.is_empty());
        assert_eq!(gdal_unit, None, "Rainier fixture should have absent unit");

        let profile = calibrated
            .profile_osm_way(&osm, 2001)
            .expect("profile Rainier OSM way 2001");
        assert_eq!(profile.way_id, 2001);
        assert!(!profile.is_empty());
        assert_eq!(profile.len(), 6);
        assert_eq!(profile.samples(), profile.samples.as_slice());

        // Band unit carried once on profile (absent unit case).
        assert_eq!(profile.unit_type, None);
        assert_eq!(profile.unit_type(), None);

        // Node IDs must be 1001..=1006 in exact traversal order.
        let node_ids: Vec<u64> = profile.samples().iter().map(|s| s.node_id).collect();
        assert_eq!(node_ids, vec![1001, 1002, 1003, 1004, 1005, 1006]);

        // First XY (595756, 5181479) and last XY (597316, 5181401) within 0.02 m.
        let first_xy = profile.samples()[0].raster_xy;
        let last_xy = profile.samples()[5].raster_xy;
        let first_err_m = (first_xy.0 - 595_756.0).hypot(first_xy.1 - 5_181_479.0);
        let last_err_m = (last_xy.0 - 597_316.0).hypot(last_xy.1 - 5_181_401.0);
        assert!(
            first_err_m <= 0.02,
            "first XY {first_xy:?} differs from (595756, 5181479) by {first_err_m:.6} m (> 0.02 m)"
        );
        assert!(
            last_err_m <= 0.02,
            "last XY {last_xy:?} differs from (597316, 5181401) by {last_err_m:.6} m (> 0.02 m)"
        );

        // Expected elevations within 0.03 each, matching original-vertex bilinear sampling.
        let expected_vals = [1559.621, 1599.948, 1664.368, 1602.838, 1401.154, 1507.705];
        let mut measured_vals = Vec::with_capacity(6);
        for (i, (sample, &exp_v)) in profile
            .samples()
            .iter()
            .zip(expected_vals.iter())
            .enumerate()
        {
            let val = sample
                .value
                .unwrap_or_else(|| panic!("vertex {i} (node {}) missing value", sample.node_id));
            measured_vals.push(val);
            let diff = (val - exp_v).abs();
            assert!(
                diff <= 0.03,
                "vertex {i} (node {}) elevation {val:.6} differs from expected {exp_v:.3} by {diff:.6} (> 0.03)",
                sample.node_id
            );
            let direct = calibrated
                .sample_bilinear(sample.raster_xy.0, sample.raster_xy.1)
                .expect("direct bilinear sample at vertex XY");
            assert!(
                (val - direct).abs() < 1e-12,
                "vertex {i} value {val} != direct sample_bilinear {direct}"
            );
        }

        // Cumulative PROJ geodesic distance vs independent Vincenty within 0.01 m at every vertex.
        let max_vincenty_delta = assert_cumulative_distances_match_vincenty(&profile, &osm, 0.01);

        // Present-unit case on the same raster: unit carried once on profile, samples identical.
        let with_unit = CalibratedGeoRaster::from_raw(
            calibrated.raw_raster().clone(),
            BandCalibration::new(None, None, Some("metre".into())).expect("unit-only calibration"),
        )
        .expect("wrap Rainier raster with unit");
        let profile_with_unit = with_unit
            .profile_osm_way(&osm, 2001)
            .expect("profile Rainier way 2001 with explicit unit");
        assert_eq!(profile_with_unit.unit_type.as_deref(), Some("metre"));
        assert_eq!(profile_with_unit.unit_type(), Some("metre"));
        assert_eq!(profile_with_unit.samples, profile.samples);

        // Closed polygon way 2006 ("Paradise Inn") in committed Rainier OSM preserves closing node.
        let closed = calibrated
            .profile_osm_way(&osm, 2006)
            .expect("profile Rainier closed way 2006");
        let closed_ids: Vec<u64> = closed.samples().iter().map(|s| s.node_id).collect();
        assert_eq!(closed_ids, vec![1028, 1029, 1030, 1031, 1028]);
        assert_eq!(closed.samples()[0].raster_xy, closed.samples()[4].raster_xy);
        assert_eq!(closed.samples()[0].value, closed.samples()[4].value);
        let closed_max_delta = assert_cumulative_distances_match_vincenty(&closed, &osm, 0.01);

        println!(
            "GAP7-02 Rainier way 2001: first_xy=({:.4}, {:.4}) err={first_err_m:.5}m, last_xy=({:.4}, {:.4}) err={last_err_m:.5}m, vals={measured_vals:?}, total_dist={:.4}m, max_vincenty_delta={max_vincenty_delta:.6}m, closed_way_2006_delta={closed_max_delta:.6}m",
            first_xy.0,
            first_xy.1,
            last_xy.0,
            last_xy.1,
            profile.total_distance_m()
        );
    }

    #[test]
    fn int16_scaled_geotiff_way_profile_calibration_unit_and_nodata() {
        let rt = assert_real_native_proj_and_gdal();
        let tmp = TempDir::new("way_profile_int16");

        // 4x4 projected Int16 GeoTIFF in EPSG:32610 (30 m cells), scale=0.25, offset=-100, nodata=-9999.
        //   row 0: [400, 440,   480,  520] -> calibrated: [  0.0,  10.0,  20.0,  30.0]
        //   row 1: [560, 600,   640,  680] -> calibrated: [ 40.0,  50.0,  60.0,  70.0]
        //   row 2: [720, 760, -9999,  840] -> calibrated: [ 80.0,  90.0,  None, 110.0]
        //   row 3: [880, 920,   960, 1000] -> calibrated: [120.0, 130.0, 140.0, 150.0]
        let gt = [595_600.0, 30.0, 0.0, 5_183_000.0, 0.0, -30.0];
        let raw_pixels: [i16; 16] = [
            400, 440, 480, 520, // row 0
            560, 600, 640, 680, // row 1
            720, 760, -9999, 840, // row 2 (col=2 is nodata)
            880, 920, 960, 1000, // row 3
        ];

        let metre_tif = tmp.path().join("scaled_i16_metre.tif");
        write_projected_i16_geotiff(
            rt,
            &metre_tif,
            Int16FixtureSpec {
                width: 4,
                height: 4,
                geo_transform: gt,
                epsg: 32610,
                nodata: Some(-9999.0),
                scale: Some(0.25),
                offset: Some(-100.0),
                unit_type: Some("metre"),
                pixels: &raw_pixels,
            },
        );

        let info = run_staged_gdalinfo_json(rt, &metre_tif);
        let band1 = gdalinfo_band(&info, 0);
        assert_eq!(band1.get("type").and_then(JsonValue::as_str), Some("Int16"));
        assert_eq!(band1.get("scale").and_then(JsonValue::as_f64), Some(0.25));
        assert_eq!(
            band1.get("offset").and_then(JsonValue::as_f64),
            Some(-100.0)
        );
        assert_eq!(
            band1.get("noDataValue").and_then(JsonValue::as_f64),
            Some(-9999.0)
        );
        assert_eq!(band1.get("unit").and_then(JsonValue::as_str), Some("metre"));

        let calibrated =
            CalibratedGeoRaster::open(&metre_tif).expect("open Int16 scaled GeoTIFF (metre)");
        assert_eq!(calibrated.unit_type(), Some("metre"));

        // Place OSM vertices at exact cell centers and an interior midpoint (away from nodata
        // neighbors so 7-decimal-place OSM rounding never touches the nodata cell for valid nodes).
        let c00 = calibrated.cell_center(0, 0);
        let c10 = calibrated.cell_center(1, 0);
        let mid_00_10 = (0.5 * (c00.0 + c10.0), 0.5 * (c00.1 + c10.1));
        let c22_nd = calibrated.cell_center(2, 2);
        let c03 = calibrated.cell_center(0, 3);
        let c30 = calibrated.cell_center(3, 0);
        let utm_targets = [
            (1_u64, c00, Some(0.0_f64)),
            (2_u64, mid_00_10, Some(5.0_f64)),
            (3_u64, c22_nd, None),
            (4_u64, c03, Some(120.0_f64)),
            (5_u64, c30, Some(30.0_f64)),
        ];

        let utm_to_wgs = CrsTransform::new("EPSG:32610", "EPSG:4326").expect("32610 -> 4326");
        let osm_nodes: Vec<(u64, f64, f64)> = utm_targets
            .iter()
            .map(|&(id, (x, y), _)| {
                let (lon, lat) = utm_to_wgs.forward(x, y).expect("UTM -> WGS84");
                (id, lat, lon)
            })
            .collect();
        let osm_xml = build_osm_xml(&osm_nodes, &[(3001, &[1, 2, 3, 4, 5])]);
        let osm = OsmDataset::from_xml(&osm_xml).expect("parse Int16 test OSM");

        let profile = calibrated
            .profile_osm_way(&osm, 3001)
            .expect("profile way 3001 on Int16 scaled raster");
        assert_eq!(profile.way_id, 3001);
        assert_eq!(profile.unit_type.as_deref(), Some("metre"));
        assert_eq!(profile.unit_type(), Some("metre"));
        assert_eq!(profile.len(), 5);

        for (sample, &(exp_id, (exp_x, exp_y), exp_val)) in
            profile.samples().iter().zip(utm_targets.iter())
        {
            assert_eq!(sample.node_id, exp_id);
            let xy_err = (sample.raster_xy.0 - exp_x).hypot(sample.raster_xy.1 - exp_y);
            assert!(
                xy_err <= 0.02,
                "node {exp_id} XY {:?} drifted {xy_err:.6} m from ({exp_x}, {exp_y})",
                sample.raster_xy
            );
            match exp_val {
                Some(ev) => {
                    let av = sample.value.unwrap_or_else(|| {
                        panic!("node {exp_id} expected calibrated {ev}, got None")
                    });
                    assert!(
                        (av - ev).abs() <= 0.02,
                        "node {exp_id} calibrated value {av} != expected {ev}"
                    );
                }
                None => {
                    assert_eq!(
                        sample.value, None,
                        "node {exp_id} at raw nodata -9999 must yield None"
                    );
                }
            }
        }
        // Cumulative distance passes continuously through nodata node 3.
        assert!(profile.samples()[1].distance_m < profile.samples()[2].distance_m);
        assert!(profile.samples()[2].distance_m < profile.samples()[3].distance_m);
        let max_delta = assert_cumulative_distances_match_vincenty(&profile, &osm, 0.01);

        // Raw raster must remain completely untouched (never double-scaled).
        assert_eq!(calibrated.raw_raster().elev_at(0, 0), Some(400.0));
        assert_eq!(calibrated.raw_raster().elev_at(2, 2), None);
        assert_eq!(calibrated.raw_raster().elev_at(3, 3), Some(1000.0));

        // Repeat with absent unit_type (None) and non-metre unit ("foot").
        let no_unit_tif = tmp.path().join("scaled_i16_no_unit.tif");
        write_projected_i16_geotiff(
            rt,
            &no_unit_tif,
            Int16FixtureSpec {
                width: 4,
                height: 4,
                geo_transform: gt,
                epsg: 32610,
                nodata: Some(-9999.0),
                scale: Some(0.25),
                offset: Some(-100.0),
                unit_type: None,
                pixels: &raw_pixels,
            },
        );
        let cal_no_unit =
            CalibratedGeoRaster::open(&no_unit_tif).expect("open Int16 scaled GeoTIFF (no unit)");
        let prof_no_unit = cal_no_unit
            .profile_osm_way(&osm, 3001)
            .expect("profile way 3001 without unit");
        assert_eq!(prof_no_unit.unit_type, None);
        assert_eq!(prof_no_unit.unit_type(), None);
        assert_eq!(prof_no_unit.samples, profile.samples);

        let foot_tif = tmp.path().join("scaled_i16_foot.tif");
        write_projected_i16_geotiff(
            rt,
            &foot_tif,
            Int16FixtureSpec {
                width: 4,
                height: 4,
                geo_transform: gt,
                epsg: 32610,
                nodata: Some(-9999.0),
                scale: Some(0.25),
                offset: Some(-100.0),
                unit_type: Some("foot"),
                pixels: &raw_pixels,
            },
        );
        let cal_foot =
            CalibratedGeoRaster::open(&foot_tif).expect("open Int16 scaled GeoTIFF (foot)");
        let prof_foot = cal_foot
            .profile_osm_way(&osm, 3001)
            .expect("profile way 3001 in feet");
        assert_eq!(prof_foot.unit_type.as_deref(), Some("foot"));
        assert_eq!(prof_foot.unit_type(), Some("foot"));
        // Values stay in declared band units without unit conversion.
        assert_eq!(prof_foot.samples, profile.samples);

        println!(
            "GAP7-02 Int16 scaled way 3001: unit={:?}, vals={:?}, total_dist={:.4}m, max_vincenty_delta={max_delta:.6}m",
            profile.unit_type(),
            profile
                .samples()
                .iter()
                .map(|s| s.value)
                .collect::<Vec<_>>(),
            profile.total_distance_m()
        );
    }

    #[test]
    fn way_profile_duplicate_nodata_outside_raster_and_geographic_crs() {
        let rt = assert_real_native_proj_and_gdal();
        let tmp = TempDir::new("way_profile_edges");

        // 4x4 projected Int16 GeoTIFF (30 m cells) with nodata at (2, 2), surrounded by valid cells
        // so valid test vertices at (0, 0), (3, 0), and (0, 3) have all-valid bilinear neighbors.
        let gt = [595_600.0, 30.0, 0.0, 5_183_000.0, 0.0, -30.0];
        let pixels: [i16; 16] = [
            400, 440, 480, 520, // row 0 -> [0, 10, 20, 30]
            560, 600, 640, 680, // row 1 -> [40, 50, 60, 70]
            720, 760, -9999, 840, // row 2 -> [80, 90, None, 110]
            880, 920, 960, 1000, // row 3 -> [120, 130, 140, 150]
        ];
        let tif_path = tmp.path().join("edges_i16_utm10n.tif");
        write_projected_i16_geotiff(
            rt,
            &tif_path,
            Int16FixtureSpec {
                width: 4,
                height: 4,
                geo_transform: gt,
                epsg: 32610,
                nodata: Some(-9999.0),
                scale: Some(0.25),
                offset: Some(-100.0),
                unit_type: Some("metre"),
                pixels: &pixels,
            },
        );
        let calibrated = CalibratedGeoRaster::open(&tif_path).expect("open edge-case GeoTIFF");
        let bounds = calibrated.bounds();

        let p_valid_a = calibrated.cell_center(0, 0); // 0.0
        let p_valid_b = calibrated.cell_center(3, 0); // 30.0
        let p_nodata = calibrated.cell_center(2, 2); // None
        let p_outside = (bounds.max_x + 150.0, bounds.center().1); // outside raster east
        let p_valid_c = calibrated.cell_center(0, 3); // 120.0

        let utm_to_wgs = CrsTransform::new("EPSG:32610", "EPSG:4326").expect("32610 -> 4326");
        let to_node = |id: u64, xy: (f64, f64)| -> (u64, f64, f64) {
            let (lon, lat) = utm_to_wgs.forward(xy.0, xy.1).expect("UTM -> WGS84");
            (id, lat, lon)
        };
        let osm_nodes = [
            to_node(10, p_valid_a),
            to_node(11, p_valid_b),
            to_node(12, p_nodata),
            to_node(13, p_outside),
            to_node(14, p_valid_c),
        ];
        let osm_xml = build_osm_xml(
            &osm_nodes,
            &[
                (4001, &[10, 11, 11, 14, 10]), // consecutive duplicate + revisited start
                (4002, &[10, 12, 14]),         // nodata between valid points
                (4003, &[10, 13, 14]),         // outside-raster vertex between valid points
                (4004, &[13, 10, 13]),         // outside-raster start and end
                (4005, &[]),                   // empty way
                (4006, &[10]),                 // single-vertex way
            ],
        );
        let osm = OsmDataset::from_xml(&osm_xml).expect("parse edge-case OSM");

        // (a) Duplicate vertex (consecutive repeat + non-consecutive revisit).
        let dup = calibrated
            .profile_osm_way(&osm, 4001)
            .expect("profile duplicate-vertex way 4001");
        let dup_ids: Vec<u64> = dup.samples().iter().map(|s| s.node_id).collect();
        assert_eq!(dup_ids, vec![10, 11, 11, 14, 10]);
        assert_eq!(
            dup.samples()[2].distance_m,
            dup.samples()[1].distance_m,
            "consecutive duplicate node must add 0.0 m"
        );
        assert_eq!(dup.samples()[2].raster_xy, dup.samples()[1].raster_xy);
        assert_eq!(dup.samples()[2].value, dup.samples()[1].value);
        assert!(dup.samples()[3].distance_m > dup.samples()[2].distance_m);
        assert!(dup.samples()[4].distance_m > dup.samples()[3].distance_m);
        assert_eq!(dup.samples()[4].raster_xy, dup.samples()[0].raster_xy);
        assert_eq!(dup.samples()[4].value, dup.samples()[0].value);
        assert_cumulative_distances_match_vincenty(&dup, &osm, 0.01);

        // (b) Missing/nodata sample between valid points.
        let nd = calibrated
            .profile_osm_way(&osm, 4002)
            .expect("profile nodata-middle way 4002");
        assert_eq!(nd.len(), 3);
        assert_eq!(nd.samples()[0].node_id, 10);
        assert_eq!(nd.samples()[1].node_id, 12);
        assert_eq!(nd.samples()[2].node_id, 14);
        assert!(nd.samples()[0].value.is_some());
        assert_eq!(nd.samples()[1].value, None);
        assert!(nd.samples()[2].value.is_some());
        let nd_xy_err = (nd.samples()[1].raster_xy.0 - p_nodata.0)
            .hypot(nd.samples()[1].raster_xy.1 - p_nodata.1);
        assert!(
            nd_xy_err <= 0.02,
            "nodata vertex XY drifted {nd_xy_err:.6} m"
        );
        assert!(nd.samples()[0].distance_m < nd.samples()[1].distance_m);
        assert!(nd.samples()[1].distance_m < nd.samples()[2].distance_m);
        assert_cumulative_distances_match_vincenty(&nd, &osm, 0.01);

        // (c) Outside-raster vertex between valid points and at endpoints.
        let out_mid = calibrated
            .profile_osm_way(&osm, 4003)
            .expect("profile outside-middle way 4003");
        assert_eq!(out_mid.len(), 3);
        assert_eq!(out_mid.samples()[1].node_id, 13);
        assert!(out_mid.samples()[0].value.is_some());
        assert_eq!(out_mid.samples()[1].value, None);
        assert!(out_mid.samples()[2].value.is_some());
        assert!(
            !bounds.contains(
                out_mid.samples()[1].raster_xy.0,
                out_mid.samples()[1].raster_xy.1
            ),
            "outside vertex XY {:?} must lie outside raster bounds {bounds:?}",
            out_mid.samples()[1].raster_xy
        );
        let out_xy_err = (out_mid.samples()[1].raster_xy.0 - p_outside.0)
            .hypot(out_mid.samples()[1].raster_xy.1 - p_outside.1);
        assert!(
            out_xy_err <= 0.02,
            "outside vertex XY drifted {out_xy_err:.6} m"
        );
        assert!(out_mid.samples()[0].distance_m < out_mid.samples()[1].distance_m);
        assert!(out_mid.samples()[1].distance_m < out_mid.samples()[2].distance_m);
        assert_cumulative_distances_match_vincenty(&out_mid, &osm, 0.01);

        let out_ends = calibrated
            .profile_osm_way(&osm, 4004)
            .expect("profile outside-endpoints way 4004");
        assert_eq!(out_ends.samples()[0].value, None);
        assert!(out_ends.samples()[1].value.is_some());
        assert_eq!(out_ends.samples()[2].value, None);
        assert_cumulative_distances_match_vincenty(&out_ends, &osm, 0.01);

        // Empty and single-vertex ways.
        let empty = calibrated
            .profile_osm_way(&osm, 4005)
            .expect("profile empty way 4005");
        assert!(empty.is_empty());
        assert_eq!(empty.len(), 0);
        assert_eq!(empty.total_distance_m(), 0.0);
        assert_eq!(empty.unit_type(), Some("metre"));

        let single = calibrated
            .profile_osm_way(&osm, 4006)
            .expect("profile single-vertex way 4006");
        assert_eq!(single.len(), 1);
        assert_eq!(single.samples()[0].distance_m, 0.0);
        assert_eq!(single.total_distance_m(), 0.0);
        assert!(single.samples()[0].value.is_some());

        // Geographic EPSG:4326 calibrated raster (no CRS transform created; XY == (lon, lat)).
        // Use a 4x4 grid with nodata at (2, 2) so valid vertices at (0, 0) and (0, 3) have
        // all-valid bilinear neighbors regardless of floating-point ULP rounding.
        let wgs_tif = tmp.path().join("geo_wgs84_i16.tif");
        let wgs_gt = [-121.75, 0.001, 0.0, 46.79, 0.0, -0.001];
        write_projected_i16_geotiff(
            rt,
            &wgs_tif,
            Int16FixtureSpec {
                width: 4,
                height: 4,
                geo_transform: wgs_gt,
                epsg: 4326,
                nodata: Some(-9999.0),
                scale: Some(0.25),
                offset: Some(-100.0),
                unit_type: Some("metre"),
                pixels: &pixels,
            },
        );
        let wgs_cal = CalibratedGeoRaster::open(&wgs_tif).expect("open EPSG:4326 Int16 GeoTIFF");
        assert_eq!(wgs_cal.crs().epsg(), Some(4326));
        let (lon0, lat0) = wgs_cal.cell_center(0, 0); // 0.0
        let (lon1, lat1) = wgs_cal.cell_center(2, 2); // None (nodata)
        let (lon2, lat2) = wgs_cal.cell_center(0, 3); // 120.0
        let wgs_osm = OsmDataset::from_xml(&build_osm_xml(
            &[(1, lat0, lon0), (2, lat1, lon1), (3, lat2, lon2)],
            &[(4010, &[1, 2, 3])],
        ))
        .expect("parse WGS84 OSM");
        let wgs_prof = wgs_cal
            .profile_osm_way(&wgs_osm, 4010)
            .expect("profile way on EPSG:4326 calibrated raster");
        assert_eq!(wgs_prof.unit_type(), Some("metre"));
        assert_eq!(wgs_prof.len(), 3);
        let expected_wgs: [WayProfileSample; 3] = [
            WayProfileSample {
                node_id: 1,
                distance_m: wgs_prof.samples()[0].distance_m,
                raster_xy: (lon0, lat0),
                value: Some(0.0),
            },
            WayProfileSample {
                node_id: 2,
                distance_m: wgs_prof.samples()[1].distance_m,
                raster_xy: (lon1, lat1),
                value: None,
            },
            WayProfileSample {
                node_id: 3,
                distance_m: wgs_prof.samples()[2].distance_m,
                raster_xy: (lon2, lat2),
                value: Some(120.0),
            },
        ];
        for (actual, expected) in wgs_prof.samples().iter().zip(expected_wgs.iter()) {
            assert_eq!(actual.node_id, expected.node_id);
            assert!((actual.raster_xy.0 - expected.raster_xy.0).abs() < 1e-7);
            assert!((actual.raster_xy.1 - expected.raster_xy.1).abs() < 1e-7);
            match (actual.value, expected.value) {
                (Some(a), Some(e)) => assert!((a - e).abs() < 1e-3, "got {a}, expected {e}"),
                (None, None) => {}
                other => panic!("unexpected WGS84 sample value pair: {other:?}"),
            }
        }
        assert_cumulative_distances_match_vincenty(&wgs_prof, &wgs_osm, 0.01);
    }

    #[test]
    fn way_profile_rejects_missing_way_unresolved_nodes_and_invalid_coords() {
        let rt = assert_real_native_proj_and_gdal();
        let rainier_tif = test_data_dir().join("mt_rainier_patch_utm10n.tif");
        let rainier_osm_path = test_data_dir().join("mt_rainier_patch_features.osm");
        let calibrated =
            CalibratedGeoRaster::open(&rainier_tif).expect("open Rainier calibrated raster");
        let rainier_osm =
            OsmDataset::from_xml(&fs::read_to_string(&rainier_osm_path).expect("read Rainier OSM"))
                .expect("parse Rainier OSM");

        // 1. Missing way ID -> explicit error.
        let missing_way_err = calibrated
            .profile_osm_way(&rainier_osm, 999_999)
            .expect_err("missing way ID must return an explicit error");
        assert!(
            matches!(missing_way_err, GisError::InvalidInput(_)),
            "expected GisError::InvalidInput for missing way, got {missing_way_err:?}"
        );

        // 2. Unresolved node reference in a way -> explicit error.
        let unresolved_xml = build_osm_xml(
            &[
                (1001, 46.7799847, -121.7456103),
                (1002, 46.7804718, -121.7420227),
            ],
            &[(5001, &[1001, 999_999, 1002]), (5002, &[888_888])],
        );
        let unresolved_osm =
            OsmDataset::from_xml(&unresolved_xml).expect("parse OSM with unresolved nd ref");
        for bad_way in [5001, 5002] {
            let err = calibrated
                .profile_osm_way(&unresolved_osm, bad_way)
                .expect_err("unresolved node ref must return an explicit error");
            assert!(
                matches!(err, GisError::InvalidInput(_)),
                "expected GisError::InvalidInput for unresolved node in way {bad_way}, got {err:?}"
            );
        }

        // 3. Invalid coordinates (NaN, +/-Inf, out-of-range lat/lon) -> explicit error on both
        //    projected (EPSG:32610) and geographic (EPSG:4326) calibrated rasters.
        let tmp = TempDir::new("way_profile_invalid_coords");
        let wgs_tif = tmp.path().join("invalid_coords_wgs84.tif");
        write_projected_i16_geotiff(
            rt,
            &wgs_tif,
            Int16FixtureSpec {
                width: 2,
                height: 2,
                geo_transform: [-121.75, 0.001, 0.0, 46.79, 0.0, -0.001],
                epsg: 4326,
                nodata: None,
                scale: None,
                offset: None,
                unit_type: None,
                pixels: &[10, 20, 30, 40],
            },
        );
        let wgs_cal = CalibratedGeoRaster::open(&wgs_tif).expect("open WGS84 raster");
        let raw_rainier = GeoRaster::open(&rainier_tif).expect("open raw Rainier");
        assert_eq!(calibrated.raw_raster(), &raw_rainier);

        let base_xml = build_osm_xml(
            &[
                (1001, 46.7799847, -121.7456103),
                (1002, 46.7804718, -121.7420227),
            ],
            &[(6001, &[1001, 1002])],
        );
        let invalid_coords = [
            LonLat::new(f64::NAN, 46.78),
            LonLat::new(-121.74, f64::NAN),
            LonLat::new(f64::INFINITY, 46.78),
            LonLat::new(-121.74, f64::NEG_INFINITY),
            LonLat::new(-121.74, 90.0001),
            LonLat::new(-121.74, -90.0001),
            LonLat::new(180.0001, 46.78),
            LonLat::new(-180.0001, 46.78),
        ];

        for bad_coord in invalid_coords {
            for target_node_idx in [0_usize, 1_usize] {
                let mut bad_osm = OsmDataset::from_xml(&base_xml).expect("parse base OSM");
                bad_osm.nodes[target_node_idx].coord = bad_coord;

                let err_utm = calibrated
                    .profile_osm_way(&bad_osm, 6001)
                    .expect_err("invalid coord must fail on projected raster");
                assert!(
                    matches!(err_utm, GisError::InvalidInput(_)),
                    "expected GisError::InvalidInput on UTM10N for {bad_coord:?} at idx {target_node_idx}, got {err_utm:?}"
                );

                let err_wgs = wgs_cal
                    .profile_osm_way(&bad_osm, 6001)
                    .expect_err("invalid coord must fail on WGS84 raster");
                assert!(
                    matches!(err_wgs, GisError::InvalidInput(_)),
                    "expected GisError::InvalidInput on WGS84 for {bad_coord:?} at idx {target_node_idx}, got {err_wgs:?}"
                );
            }
        }
    }

    #[test]
    fn way_profile_reprojects_custom_projected_geotiff_inheriting_geogcs_authority() {
        let rt = assert_real_native_proj_and_gdal();
        let tmp = TempDir::new("way_profile_custom_proj");

        // 4x4 Int16 scaled GeoTIFF in a custom Transverse Mercator CRS on WGS84 with no PROJCS
        // EPSG authority code. GDAL writes GeographicTypeGeoKey=4326 and ProjectedCSTypeGeoKey
        // user-defined, so on reopen CrsInfo has is_geographic=false while authority_pair() falls
        // back to GEOGCS -> Some("EPSG:4326").
        // With lon_0=-123, lat_0=0, x_0=500123, y_0=0:
        //   WGS84 (-123, 0) projects to (500123, 0) == cell_center(1, 1).
        let gt = [500_048.0, 50.0, 0.0, 75.0, 0.0, -50.0];
        let pixels: [i16; 16] = [
            100, 120, 140, 160, // row 0 -> [150, 160, 170, 180]
            200, 220, 240, 260, // row 1 -> [200, 210, 220, 230]
            300, 320, 340, 360, // row 2 -> [250, 260, 270, 280]
            400, 420, 440, 460, // row 3 -> [300, 310, 320, 330]
        ];

        let custom_wgs84_wkt = concat!(
            r#"PROJCS["Custom_TM_WGS84","#,
            r#"GEOGCS["WGS 84","#,
            r#"DATUM["WGS_1984","#,
            r#"SPHEROID["WGS 84",6378137,298.257223563,AUTHORITY["EPSG","7030"]],"#,
            r#"AUTHORITY["EPSG","6326"]],"#,
            r#"PRIMEM["Greenwich",0,AUTHORITY["EPSG","8901"]],"#,
            r#"UNIT["degree",0.0174532925199433,AUTHORITY["EPSG","9122"]],"#,
            r#"AUTHORITY["EPSG","4326"]],"#,
            r#"PROJECTION["Transverse_Mercator"],"#,
            r#"PARAMETER["latitude_of_origin",0],"#,
            r#"PARAMETER["central_meridian",-123],"#,
            r#"PARAMETER["scale_factor",1],"#,
            r#"PARAMETER["false_easting",500123],"#,
            r#"PARAMETER["false_northing",0],"#,
            r#"UNIT["metre",1,AUTHORITY["EPSG","9001"]],"#,
            r#"AXIS["Easting",EAST],AXIS["Northing",NORTH]]"#,
        );
        let custom_wgs84_tif = tmp.path().join("custom_tmerc_wgs84.tif");
        {
            let mut ds = rt
                .create_raster(
                    "GTiff",
                    &custom_wgs84_tif,
                    RasterSpec {
                        width: 4,
                        height: 4,
                        bands: 1,
                        data_type: GdalDataType::Int16,
                    },
                    &["COMPRESS=NONE"],
                )
                .expect("create custom projected GeoTIFF");
            let srs = rt
                .srs_from_wkt(custom_wgs84_wkt)
                .expect("parse custom WGS84 projected WKT");
            ds.set_spatial_ref(&srs).expect("set custom projected SRS");
            ds.set_geo_transform(&gt).expect("set geotransform");
            {
                let mut band = ds.band(1).expect("band 1");
                band.set_nodata_value(-9999.0).expect("set nodata");
                band.set_scale(0.5).expect("set scale");
                band.set_offset(100.0).expect("set offset");
                band.set_unit_type("metre").expect("set unit type");
                band.write_i16(0, 0, 4, 4, &pixels)
                    .expect("write Int16 pixels");
            }
            ds.flush_cache().expect("flush custom projected GeoTIFF");
            ds.close().expect("close custom projected GeoTIFF");
        }

        let calibrated =
            CalibratedGeoRaster::open(&custom_wgs84_tif).expect("open custom projected GeoTIFF");
        assert!(
            !calibrated.crs().is_geographic,
            "custom projected GeoTIFF must report is_geographic == false"
        );
        assert_eq!(
            calibrated.crs().epsg(),
            Some(4326),
            "regression precondition: custom projected GeoTIFF inherits GEOGCS EPSG:4326 authority"
        );
        assert!(!calibrated.crs_wkt().is_empty());

        let c11 = calibrated.cell_center(1, 1);
        let c21 = calibrated.cell_center(2, 1);
        let c22 = calibrated.cell_center(2, 2);
        assert!((c11.0 - 500_123.0).abs() < 1e-9 && c11.1.abs() < 1e-9);

        let inv = CrsTransform::new(calibrated.crs_wkt(), "EPSG:4326")
            .expect("custom projected WKT -> EPSG:4326");
        let (lon_c21, lat_c21) = inv.forward(c21.0, c21.1).expect("c21 -> WGS84");
        let (lon_c22, lat_c22) = inv.forward(c22.0, c22.1).expect("c22 -> WGS84");

        let osm_xml = build_osm_xml(
            &[
                (1, 0.0, -123.0),      // exact origin -> (500123, 0) -> value 210.0
                (2, lat_c21, lon_c21), // (500173, 0) -> value 220.0
                (3, lat_c22, lon_c22), // (500173, -50) -> value 270.0
            ],
            &[(7001, &[1, 2, 3])],
        );
        let osm = OsmDataset::from_xml(&osm_xml).expect("parse custom proj OSM");

        let profile = calibrated
            .profile_osm_way(&osm, 7001)
            .expect("profile way on custom projected GeoTIFF");
        assert_eq!(profile.way_id, 7001);
        assert_eq!(profile.unit_type(), Some("metre"));
        assert_eq!(profile.len(), 3);

        // Vertex 0 must reproject (-123, 0) -> (500123, 0) and recover valid elevation 210.0.
        let s0 = profile.samples()[0];
        assert_eq!(s0.node_id, 1);
        assert!(
            (s0.raster_xy.0 - 500_123.0).abs() <= 1e-3 && s0.raster_xy.1.abs() <= 1e-3,
            "expected projected (500123, 0) instead of raw lon/lat, got {:?}",
            s0.raster_xy
        );
        let v0 = s0
            .value
            .expect("vertex 0 must sample valid calibrated elevation");
        assert!((v0 - 210.0).abs() <= 1e-3, "expected 210.0, got {v0}");

        let s1 = profile.samples()[1];
        assert_eq!(s1.node_id, 2);
        assert!(
            (s1.raster_xy.0 - c21.0).hypot(s1.raster_xy.1 - c21.1) <= 0.02,
            "vertex 1 XY {:?} drifted from {c21:?}",
            s1.raster_xy
        );
        let v1 = s1.value.expect("vertex 1 must sample valid elevation");
        assert!((v1 - 220.0).abs() <= 0.02, "expected 220.0, got {v1}");

        let s2 = profile.samples()[2];
        assert_eq!(s2.node_id, 3);
        assert!(
            (s2.raster_xy.0 - c22.0).hypot(s2.raster_xy.1 - c22.1) <= 0.02,
            "vertex 2 XY {:?} drifted from {c22:?}",
            s2.raster_xy
        );
        let v2 = s2.value.expect("vertex 2 must sample valid elevation");
        assert!((v2 - 270.0).abs() <= 0.02, "expected 270.0, got {v2}");

        assert_cumulative_distances_match_vincenty(&profile, &osm, 0.01);

        // Also verify a custom projected GeoTIFF whose inherited GEOGCS authority is NOT 4326
        // (NAD83 EPSG:4269): must still use the full projected WKT rather than "EPSG:4269".
        let custom_nad83_wkt = concat!(
            r#"PROJCS["Custom_TM_NAD83","#,
            r#"GEOGCS["NAD83","#,
            r#"DATUM["North_American_Datum_1983","#,
            r#"SPHEROID["GRS 1980",6378137,298.257222101,AUTHORITY["EPSG","7019"]],"#,
            r#"AUTHORITY["EPSG","6269"]],"#,
            r#"PRIMEM["Greenwich",0,AUTHORITY["EPSG","8901"]],"#,
            r#"UNIT["degree",0.0174532925199433,AUTHORITY["EPSG","9122"]],"#,
            r#"AUTHORITY["EPSG","4269"]],"#,
            r#"PROJECTION["Transverse_Mercator"],"#,
            r#"PARAMETER["latitude_of_origin",0],"#,
            r#"PARAMETER["central_meridian",-123],"#,
            r#"PARAMETER["scale_factor",1],"#,
            r#"PARAMETER["false_easting",500123],"#,
            r#"PARAMETER["false_northing",0],"#,
            r#"UNIT["metre",1,AUTHORITY["EPSG","9001"]],"#,
            r#"AXIS["Easting",EAST],AXIS["Northing",NORTH]]"#,
        );
        let custom_nad83_tif = tmp.path().join("custom_tmerc_nad83.tif");
        {
            let mut ds = rt
                .create_raster(
                    "GTiff",
                    &custom_nad83_tif,
                    RasterSpec {
                        width: 4,
                        height: 4,
                        bands: 1,
                        data_type: GdalDataType::Int16,
                    },
                    &["COMPRESS=NONE"],
                )
                .expect("create custom NAD83 projected GeoTIFF");
            let srs = rt
                .srs_from_wkt(custom_nad83_wkt)
                .expect("parse custom NAD83 projected WKT");
            ds.set_spatial_ref(&srs)
                .expect("set custom NAD83 projected SRS");
            ds.set_geo_transform(&gt).expect("set geotransform");
            {
                let mut band = ds.band(1).expect("band 1");
                band.set_scale(0.5).expect("set scale");
                band.set_offset(100.0).expect("set offset");
                band.set_unit_type("metre").expect("set unit type");
                band.write_i16(0, 0, 4, 4, &pixels)
                    .expect("write Int16 pixels");
            }
            ds.flush_cache().expect("flush custom NAD83 GeoTIFF");
            ds.close().expect("close custom NAD83 GeoTIFF");
        }
        let cal_nad83 = CalibratedGeoRaster::open(&custom_nad83_tif)
            .expect("open custom NAD83 projected GeoTIFF");
        assert!(!cal_nad83.crs().is_geographic);
        assert_eq!(cal_nad83.crs().epsg(), Some(4269));
        let prof_nad83 = cal_nad83
            .profile_osm_way(&osm, 7001)
            .expect("profile way on custom NAD83 projected GeoTIFF");
        let n0 = prof_nad83.samples()[0];
        assert!(
            (n0.raster_xy.0 - 500_123.0).abs() <= 2.0 && n0.raster_xy.1.abs() <= 2.0,
            "expected NAD83 custom projected XY near (500123, 0), got {:?}",
            n0.raster_xy
        );
        assert!(
            n0.value.is_some(),
            "custom NAD83 projected vertex 0 must sample valid calibrated elevation"
        );
    }

    #[test]
    fn way_profile_handles_mutated_osm_dataset_vectors_without_panics_or_mislabeling() {
        let _rt = assert_real_native_proj_and_gdal();
        let rainier_tif = test_data_dir().join("mt_rainier_patch_utm10n.tif");
        let rainier_osm_path = test_data_dir().join("mt_rainier_patch_features.osm");
        let calibrated =
            CalibratedGeoRaster::open(&rainier_tif).expect("open Rainier calibrated raster");
        let rainier_xml = fs::read_to_string(&rainier_osm_path).expect("read Rainier OSM");
        let base_osm = OsmDataset::from_xml(&rainier_xml).expect("parse Rainier OSM");

        let baseline = calibrated
            .profile_osm_way(&base_osm, 2001)
            .expect("baseline Rainier way 2001 profile");
        assert_eq!(baseline.len(), 6);

        // 1. Clearing `ways` invalidates `way_index` -> must return InvalidInput, never panic.
        let mut cleared_ways = base_osm.clone();
        cleared_ways.ways.clear();
        assert!(matches!(
            calibrated.profile_osm_way(&cleared_ways, 2001),
            Err(GisError::InvalidInput(_))
        ));

        // 2. Clearing `nodes` invalidates `node_index` -> must return InvalidInput, never panic.
        let mut cleared_nodes = base_osm.clone();
        cleared_nodes.nodes.clear();
        assert!(matches!(
            calibrated.profile_osm_way(&cleared_nodes, 2001),
            Err(GisError::InvalidInput(_))
        ));

        // 3. Removing a referenced node shifts subsequent indices into its slot -> must return
        //    InvalidInput rather than silently mislabeling node 1001 with node 1002's coordinates.
        let mut missing_first_node = base_osm.clone();
        let idx_1001 = missing_first_node
            .nodes
            .iter()
            .position(|n| n.id == 1001)
            .expect("node 1001 present");
        missing_first_node.nodes.remove(idx_1001);
        assert!(matches!(
            calibrated.profile_osm_way(&missing_first_node, 2001),
            Err(GisError::InvalidInput(_))
        ));

        // 4. Removing the target way while another way shifts into index 0 -> must return
        //    InvalidInput rather than silently profiling another way under way_id 2001.
        let mut removed_target_way = base_osm.clone();
        let idx_2001 = removed_target_way
            .ways
            .iter()
            .position(|w| w.id == 2001)
            .expect("way 2001 present");
        assert!(removed_target_way.ways.len() > idx_2001 + 1);
        removed_target_way.ways.remove(idx_2001);
        assert!(matches!(
            calibrated.profile_osm_way(&removed_target_way, 2001),
            Err(GisError::InvalidInput(_))
        ));

        // 5. Removing an earlier unreferenced node AND an earlier unreferenced way shifts EVERY
        //    remaining vector index out of sync with private caches -> must still produce the
        //    exact baseline profile with zero mislabeling and zero panic.
        let shifted_xml = build_osm_xml(
            &[
                (900_001, 46.7800, -121.7400), // unreferenced prefix node at index 0
                (
                    1001,
                    base_osm.node(1001).unwrap().coord.lat_deg,
                    base_osm.node(1001).unwrap().coord.lon_deg,
                ),
                (
                    1002,
                    base_osm.node(1002).unwrap().coord.lat_deg,
                    base_osm.node(1002).unwrap().coord.lon_deg,
                ),
                (
                    1003,
                    base_osm.node(1003).unwrap().coord.lat_deg,
                    base_osm.node(1003).unwrap().coord.lon_deg,
                ),
                (
                    1004,
                    base_osm.node(1004).unwrap().coord.lat_deg,
                    base_osm.node(1004).unwrap().coord.lon_deg,
                ),
                (
                    1005,
                    base_osm.node(1005).unwrap().coord.lat_deg,
                    base_osm.node(1005).unwrap().coord.lon_deg,
                ),
                (
                    1006,
                    base_osm.node(1006).unwrap().coord.lat_deg,
                    base_osm.node(1006).unwrap().coord.lon_deg,
                ),
            ],
            &[
                (900_100, &[900_001]), // unreferenced prefix way at index 0
                (2001, &[1001, 1002, 1003, 1004, 1005, 1006]),
            ],
        );
        let mut shifted_osm = OsmDataset::from_xml(&shifted_xml).expect("parse shifted OSM");
        shifted_osm.nodes.remove(0);
        shifted_osm.ways.remove(0);
        let shifted_prof = calibrated
            .profile_osm_way(&shifted_osm, 2001)
            .expect("shifted vectors must still resolve by validated ID");
        assert_eq!(shifted_prof, baseline);

        // 6. Reordering both `nodes` and `ways` -> still resolves every vertex identically.
        let mut reversed_osm = base_osm.clone();
        reversed_osm.nodes.reverse();
        reversed_osm.ways.reverse();
        let reversed_prof = calibrated
            .profile_osm_way(&reversed_osm, 2001)
            .expect("reversed vectors must still resolve identically");
        assert_eq!(reversed_prof, baseline);

        // 7. Mutating a referenced node ID or way ID in place -> fails with InvalidInput.
        let mut mutated_node_id = base_osm.clone();
        mutated_node_id
            .nodes
            .iter_mut()
            .find(|n| n.id == 1003)
            .unwrap()
            .id = 999_003;
        assert!(matches!(
            calibrated.profile_osm_way(&mutated_node_id, 2001),
            Err(GisError::InvalidInput(_))
        ));

        let mut mutated_way_id = base_osm.clone();
        mutated_way_id
            .ways
            .iter_mut()
            .find(|w| w.id == 2001)
            .unwrap()
            .id = 999_2001;
        assert!(matches!(
            calibrated.profile_osm_way(&mutated_way_id, 2001),
            Err(GisError::InvalidInput(_))
        ));

        // 8. Duplicate way ID or duplicate referenced node ID -> fails with InvalidInput.
        let mut dup_way = base_osm.clone();
        let cloned_way = dup_way.ways.iter().find(|w| w.id == 2001).unwrap().clone();
        dup_way.ways.push(cloned_way);
        assert!(matches!(
            calibrated.profile_osm_way(&dup_way, 2001),
            Err(GisError::InvalidInput(_))
        ));

        let mut dup_node = base_osm.clone();
        let cloned_node = dup_node
            .nodes
            .iter()
            .find(|n| n.id == 1002)
            .unwrap()
            .clone();
        dup_node.nodes.push(cloned_node);
        assert!(matches!(
            calibrated.profile_osm_way(&dup_node, 2001),
            Err(GisError::InvalidInput(_))
        ));

        // 9. Manually populated OsmDataset::default() (empty private indices) -> works cleanly.
        let mut manual_osm = OsmDataset::default();
        manual_osm.nodes.extend(base_osm.nodes.iter().cloned());
        manual_osm.ways.extend(base_osm.ways.iter().cloned());
        let manual_prof = calibrated
            .profile_osm_way(&manual_osm, 2001)
            .expect("manually populated OsmDataset must profile identically");
        assert_eq!(manual_prof, baseline);
    }
}
