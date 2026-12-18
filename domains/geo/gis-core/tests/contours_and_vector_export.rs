use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use gis_core::gdal_native::{
    GdalDataType, GdalGeometry, GdalNativeError, GdalRuntime, OgrWkbGeometryType, RasterSpec,
};
use gis_core::{
    CalibratedGeoRaster, CrsInfo, GeoBounds, GeoFeature, GeoGeometry, GeoLayer, GeoVector, GisError,
};

const COORD_TOL: f64 = 1e-9;
const PLANE_ELEV_TOL: f64 = 1e-3;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "gis_core_contours_export_{tag}_{}_{seq}",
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

fn dir_entry_names(dir: &Path) -> BTreeSet<String> {
    fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("read_dir {}: {e}", dir.display()))
        .map(|entry| {
            entry
                .expect("read dir entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect()
}

fn assert_point_close(actual: (f64, f64), expected: (f64, f64), tol: f64, ctx: &str) {
    assert!(
        actual.0.is_finite() && actual.1.is_finite(),
        "{ctx}: non-finite actual coordinate {actual:?}"
    );
    let dx = (actual.0 - expected.0).abs();
    let dy = (actual.1 - expected.1).abs();
    assert!(
        dx < tol && dy < tol,
        "{ctx}: coordinate mismatch actual={actual:?} expected={expected:?} (dx={dx:e}, dy={dy:e}, tol={tol:e})"
    );
}

fn assert_ring_close(actual: &[(f64, f64)], expected: &[(f64, f64)], tol: f64, ctx: &str) {
    assert_eq!(
        actual.len(),
        expected.len(),
        "{ctx}: vertex count mismatch (actual={}, expected={})",
        actual.len(),
        expected.len()
    );
    for (idx, (&a, &e)) in actual.iter().zip(expected.iter()).enumerate() {
        assert_point_close(a, e, tol, &format!("{ctx}[{idx}]"));
    }
}

fn assert_geometry_parity(actual: &GeoGeometry, expected: &GeoGeometry, tol: f64, ctx: &str) {
    match (actual, expected) {
        (GeoGeometry::Point(a), GeoGeometry::Point(e)) => {
            assert_point_close(*a, *e, tol, &format!("{ctx}.Point"));
        }
        (GeoGeometry::LineString(a), GeoGeometry::LineString(e)) => {
            assert_ring_close(a, e, tol, &format!("{ctx}.LineString"));
        }
        (
            GeoGeometry::Polygon {
                exterior: a_ext,
                interiors: a_int,
            },
            GeoGeometry::Polygon {
                exterior: e_ext,
                interiors: e_int,
            },
        ) => {
            assert_ring_close(a_ext, e_ext, tol, &format!("{ctx}.Polygon.exterior"));
            assert_eq!(
                a_int.len(),
                e_int.len(),
                "{ctx}.Polygon interior ring count mismatch (actual={}, expected={})",
                a_int.len(),
                e_int.len()
            );
            for (i, (ar, er)) in a_int.iter().zip(e_int.iter()).enumerate() {
                assert_ring_close(ar, er, tol, &format!("{ctx}.Polygon.interior[{i}]"));
            }
        }
        (GeoGeometry::MultiPoint(a), GeoGeometry::MultiPoint(e)) => {
            assert_ring_close(a, e, tol, &format!("{ctx}.MultiPoint"));
        }
        (GeoGeometry::MultiLineString(a), GeoGeometry::MultiLineString(e)) => {
            assert_eq!(
                a.len(),
                e.len(),
                "{ctx}.MultiLineString part count mismatch (actual={}, expected={})",
                a.len(),
                e.len()
            );
            for (i, (al, el)) in a.iter().zip(e.iter()).enumerate() {
                assert_ring_close(al, el, tol, &format!("{ctx}.MultiLineString[{i}]"));
            }
        }
        (GeoGeometry::MultiPolygon(a), GeoGeometry::MultiPolygon(e)) => {
            assert_eq!(
                a.len(),
                e.len(),
                "{ctx}.MultiPolygon part count mismatch (actual={}, expected={})",
                a.len(),
                e.len()
            );
            for (i, ((a_ext, a_int), (e_ext, e_int))) in a.iter().zip(e.iter()).enumerate() {
                assert_ring_close(
                    a_ext,
                    e_ext,
                    tol,
                    &format!("{ctx}.MultiPolygon[{i}].exterior"),
                );
                assert_eq!(
                    a_int.len(),
                    e_int.len(),
                    "{ctx}.MultiPolygon[{i}] interior ring count mismatch (actual={}, expected={})",
                    a_int.len(),
                    e_int.len()
                );
                for (j, (ar, er)) in a_int.iter().zip(e_int.iter()).enumerate() {
                    assert_ring_close(
                        ar,
                        er,
                        tol,
                        &format!("{ctx}.MultiPolygon[{i}].interior[{j}]"),
                    );
                }
            }
        }
        _ => panic!(
            "{ctx}: geometry variant mismatch:\n  actual:   {actual:?}\n  expected: {expected:?}"
        ),
    }
}

fn assert_bounds_close(
    actual: Option<GeoBounds>,
    expected: Option<GeoBounds>,
    tol: f64,
    ctx: &str,
) {
    match (actual, expected) {
        (Some(a), Some(e)) => {
            assert_point_close(
                (a.min_x, a.min_y),
                (e.min_x, e.min_y),
                tol,
                &format!("{ctx}.min"),
            );
            assert_point_close(
                (a.max_x, a.max_y),
                (e.max_x, e.max_y),
                tol,
                &format!("{ctx}.max"),
            );
        }
        (None, None) => {}
        _ => panic!("{ctx}: bounds presence mismatch actual={actual:?} expected={expected:?}"),
    }
}

fn assert_crs_preserved(actual: &Option<CrsInfo>, expected: &Option<CrsInfo>, ctx: &str) {
    let exp = expected
        .as_ref()
        .unwrap_or_else(|| panic!("{ctx}: expected CRS to be present"));
    let act = actual
        .as_ref()
        .unwrap_or_else(|| panic!("{ctx}: actual CRS missing after round-trip"));
    assert!(
        !act.wkt.is_empty(),
        "{ctx}: actual CRS WKT must not be empty"
    );
    assert_eq!(
        act.is_geographic, exp.is_geographic,
        "{ctx}: CRS is_geographic mismatch (actual={act:?}, expected={exp:?})"
    );
    if let Some(exp_epsg) = exp.epsg() {
        assert_eq!(
            act.epsg(),
            Some(exp_epsg),
            "{ctx}: CRS EPSG mismatch (actual={act:?}, expected={exp:?})"
        );
    } else if let Some(exp_code) = exp.code.as_deref() {
        assert_eq!(
            act.code.as_deref(),
            Some(exp_code),
            "{ctx}: CRS code mismatch (actual={act:?}, expected={exp:?})"
        );
    }
}

fn assert_layer_parity(actual: &GeoLayer, expected: &GeoLayer, tol: f64, ctx: &str) {
    assert_eq!(actual.name, expected.name, "{ctx}: layer name mismatch");
    assert_crs_preserved(
        &actual.crs,
        &expected.crs,
        &format!("{ctx}[{}]", expected.name),
    );
    assert_eq!(
        actual.features.len(),
        expected.features.len(),
        "{ctx}[{}]: feature count mismatch",
        expected.name
    );
    for (idx, (af, ef)) in actual
        .features
        .iter()
        .zip(expected.features.iter())
        .enumerate()
    {
        let fctx = format!("{ctx}[{}].feature[{idx}]", expected.name);
        assert_eq!(
            af.properties, ef.properties,
            "{fctx}: attribute map mismatch"
        );
        assert_geometry_parity(&af.geometry, &ef.geometry, tol, &fctx);
    }
    assert_bounds_close(
        actual.bounds,
        expected.bounds,
        tol,
        &format!("{ctx}[{}].bounds", expected.name),
    );
}

fn assert_vector_parity(actual: &GeoVector, expected: &GeoVector, tol: f64, ctx: &str) {
    assert_eq!(
        actual.layers.len(),
        expected.layers.len(),
        "{ctx}: layer count mismatch"
    );
    for (al, el) in actual.layers.iter().zip(expected.layers.iter()) {
        assert_layer_parity(al, el, tol, ctx);
    }
    assert_bounds_close(
        actual.bounds(),
        expected.bounds(),
        tol,
        &format!("{ctx}.bounds"),
    );
}

fn props(entries: &[(&str, &str)]) -> BTreeMap<String, String> {
    entries
        .iter()
        .map(|&(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn compute_layer_bounds(features: &[GeoFeature]) -> Option<GeoBounds> {
    let mut bounds: Option<GeoBounds> = None;
    for feat in features {
        if let Some(fb) = feat.bounds() {
            bounds = Some(match bounds {
                Some(acc) => acc.union(fb),
                None => fb,
            });
        }
    }
    bounds
}

/// Builds a single-layer `EPSG:4326` `GeoVector` covering all six `GeoGeometry` variants:
/// `Point`, `LineString`, `Polygon` (with an interior hole), `MultiPoint`, `MultiLineString`,
/// and `MultiPolygon` (two parts, first part with an interior hole). Coordinates carry >10
/// fractional digits so `< 1e-9` coordinate parity genuinely validates double precision.
fn build_all_six_variants_vector() -> GeoVector {
    let crs = CrsInfo::from_definition("EPSG:4326").expect("resolve EPSG:4326");

    // Polygon exterior ring is CCW and interior hole ring is CW (valid RFC 7946 & OGC).
    let poly_exterior = vec![
        (-121.74412345678, 46.78012345678),
        (-121.73412345678, 46.78012345678),
        (-121.73412345678, 46.79012345678),
        (-121.74412345678, 46.79012345678),
        (-121.74412345678, 46.78012345678),
    ];
    let poly_hole = vec![
        (-121.74198765432, 46.78298765432),
        (-121.74198765432, 46.78798765432),
        (-121.73698765432, 46.78798765432),
        (-121.73698765432, 46.78298765432),
        (-121.74198765432, 46.78298765432),
    ];

    let mp_ext_1 = vec![
        (-121.73211111111, 46.78022222222),
        (-121.72611111111, 46.78022222222),
        (-121.72611111111, 46.78622222222),
        (-121.73211111111, 46.78622222222),
        (-121.73211111111, 46.78022222222),
    ];
    let mp_hole_1 = vec![
        (-121.73033333333, 46.78244444444),
        (-121.73033333333, 46.78444444444),
        (-121.72833333333, 46.78444444444),
        (-121.72833333333, 46.78244444444),
        (-121.73033333333, 46.78244444444),
    ];
    let mp_ext_2 = vec![
        (-121.72555555555, 46.78766666666),
        (-121.72255555555, 46.78766666666),
        (-121.72255555555, 46.79066666666),
        (-121.72555555555, 46.79066666666),
        (-121.72555555555, 46.78766666666),
    ];

    let features = vec![
        GeoFeature {
            fid: 1,
            geometry: GeoGeometry::Point((-121.735123456789, 46.785987654321)),
            properties: props(&[
                ("name", "Summit Marker"),
                ("kind", "point"),
                ("note", "high-precision café"),
            ]),
        },
        GeoFeature {
            fid: 2,
            geometry: GeoGeometry::LineString(vec![
                (-121.745012345678, 46.779123456789),
                (-121.738765432109, 46.782345678901),
                (-121.731234567891, 46.786789012345),
            ]),
            properties: props(&[("name", "Ridge Traverse"), ("kind", "linestring")]),
        },
        GeoFeature {
            fid: 3,
            geometry: GeoGeometry::Polygon {
                exterior: poly_exterior,
                interiors: vec![poly_hole],
            },
            properties: props(&[
                ("name", "Caldera Rim"),
                ("kind", "polygon_with_hole"),
                ("zone", "alpine"),
            ]),
        },
        GeoFeature {
            fid: 4,
            geometry: GeoGeometry::MultiPoint(vec![
                (-121.740111222333, 46.778444555666),
                (-121.737777888999, 46.779111222333),
                (-121.733444555666, 46.777777888999),
            ]),
            properties: props(&[("name", "Survey Stations"), ("kind", "multipoint")]),
        },
        GeoFeature {
            fid: 5,
            geometry: GeoGeometry::MultiLineString(vec![
                vec![
                    (-121.743210987654, 46.791234567891),
                    (-121.739876543219, 46.792345678912),
                ],
                vec![
                    (-121.735432109876, 46.791876543211),
                    (-121.731098765432, 46.792987654322),
                    (-121.727654321098, 46.791543210987),
                ],
            ]),
            properties: props(&[
                ("name", "Braided Channels"),
                ("kind", "multilinestring"),
                ("waterway", "stream"),
            ]),
        },
        GeoFeature {
            fid: 6,
            geometry: GeoGeometry::MultiPolygon(vec![
                (mp_ext_1, vec![mp_hole_1]),
                (mp_ext_2, vec![]),
            ]),
            properties: props(&[
                ("name", "Glacier Patches"),
                ("kind", "multipolygon_with_hole"),
                ("natural", "glacier"),
            ]),
        },
    ];

    let bounds = compute_layer_bounds(&features);
    GeoVector {
        layers: vec![GeoLayer {
            name: "all_geometries".to_string(),
            crs: Some(crs),
            features,
            bounds,
        }],
    }
}

/// Returns `true` if closed segment `p0 -> p1` intersects closed AABB `[min_x, max_x] x [min_y, max_y]`.
fn segment_intersects_aabb(
    p0: (f64, f64),
    p1: (f64, f64),
    min_x: f64,
    min_y: f64,
    max_x: f64,
    max_y: f64,
) -> bool {
    let mut t_min = 0.0_f64;
    let mut t_max = 1.0_f64;

    for (start, end, lo, hi) in [(p0.0, p1.0, min_x, max_x), (p0.1, p1.1, min_y, max_y)] {
        let d = end - start;
        if d.abs() < 1e-15 {
            if start < lo || start > hi {
                return false;
            }
        } else {
            let mut t1 = (lo - start) / d;
            let mut t2 = (hi - start) / d;
            if t1 > t2 {
                std::mem::swap(&mut t1, &mut t2);
            }
            t_min = t_min.max(t1);
            t_max = t_max.min(t2);
            if t_min > t_max {
                return false;
            }
        }
    }
    true
}

#[test]
fn multi_layer_gpkg_reproject_roundtrip_and_geojson_rejection() {
    let gpkg_src = test_data_dir().join("mt_rainier_patch_features.gpkg");
    let orig = GeoVector::open(&gpkg_src).expect("open 3-layer Rainier GeoPackage");
    assert_eq!(orig.layers.len(), 3);
    assert_eq!(orig.layer("roads").expect("roads layer").features.len(), 3);
    assert_eq!(
        orig.layer("waterways")
            .expect("waterways layer")
            .features
            .len(),
        2
    );
    assert_eq!(
        orig.layer("landmarks")
            .expect("landmarks layer")
            .features
            .len(),
        4
    );

    let reprojected = orig
        .reproject("EPSG:4326")
        .expect("reproject 3-layer GeoPackage to EPSG:4326");
    assert_eq!(reprojected.layers.len(), 3);
    for layer in &reprojected.layers {
        assert_eq!(layer.crs_code(), Some("EPSG:4326"));
        assert!(layer.crs.as_ref().expect("layer crs").is_geographic);
    }

    let tmp = TempDir::new("multilayer_gpkg");
    let out_gpkg = tmp.path().join("rainier_4326.gpkg");
    reprojected
        .write_geopackage(&out_gpkg)
        .expect("write reprojected 3-layer GeoPackage");

    // Verify clean atomic staging: only the destination .gpkg exists in tmp.
    assert_eq!(
        dir_entry_names(tmp.path()),
        BTreeSet::from(["rainier_4326.gpkg".to_string()])
    );

    let reopened = GeoVector::open(&out_gpkg).expect("reopen written 3-layer GeoPackage");
    assert_vector_parity(&reopened, &reprojected, COORD_TOL, "rainier_4326.gpkg");

    // Also verify projected (EPSG:32610) multi-layer .gpkg round-trip preserves projected CRS.
    let utm = orig
        .reproject("EPSG:32610")
        .expect("reproject 3-layer GeoPackage to EPSG:32610");
    let utm_gpkg = tmp.path().join("rainier_32610.gpkg");
    utm.write_geopackage(&utm_gpkg)
        .expect("write EPSG:32610 3-layer GeoPackage");
    let reopened_utm = GeoVector::open(&utm_gpkg).expect("reopen EPSG:32610 GeoPackage");
    assert_vector_parity(&reopened_utm, &utm, COORD_TOL, "rainier_32610.gpkg");

    // Multi-layer GeoVector MUST be rejected by write_geojson with GisError::InvalidInput
    // and leave no output or stray temp files behind.
    let before = dir_entry_names(tmp.path());
    let out_geojson = tmp.path().join("should_not_exist.geojson");
    let err = reprojected
        .write_geojson(&out_geojson)
        .expect_err("write_geojson must reject 3-layer GeoVector");
    assert!(
        matches!(err, GisError::InvalidInput(_)),
        "expected GisError::InvalidInput for multi-layer GeoJSON write, got {err:?}"
    );
    assert!(
        !out_geojson.exists(),
        "rejected GeoJSON must not be created"
    );
    assert_eq!(
        dir_entry_names(tmp.path()),
        before,
        "rejected multi-layer GeoJSON write left stray files behind"
    );
}

#[test]
fn single_layer_rainier_geojson_and_all_six_geometry_variants_roundtrip_both_formats() {
    // 1. Real single-layer fixture: test_data/mt_rainier_patch_features.geojson
    let gj_src = test_data_dir().join("mt_rainier_patch_features.geojson");
    let rainier_gj = GeoVector::open(&gj_src).expect("open Rainier GeoJSON fixture");
    assert_eq!(rainier_gj.layers.len(), 1);
    assert_eq!(rainier_gj.feature_count(), 9);
    assert_eq!(rainier_gj.layers[0].crs_code(), Some("EPSG:4326"));

    {
        let tmp = TempDir::new("rainier_single_gpkg");
        let out_gpkg = tmp.path().join("rainier_single.gpkg");
        rainier_gj
            .write_geopackage(&out_gpkg)
            .expect("write Rainier single-layer to .gpkg");
        assert_eq!(
            dir_entry_names(tmp.path()),
            BTreeSet::from(["rainier_single.gpkg".to_string()])
        );
        let reopened = GeoVector::open(&out_gpkg).expect("reopen Rainier single-layer .gpkg");
        assert_vector_parity(&reopened, &rainier_gj, COORD_TOL, "rainier_single.gpkg");
    }

    {
        let tmp = TempDir::new("rainier_single_geojson");
        let out_gj = tmp.path().join("rainier_single.geojson");
        rainier_gj
            .write_geojson(&out_gj)
            .expect("write Rainier single-layer to .geojson");
        assert_eq!(
            dir_entry_names(tmp.path()),
            BTreeSet::from(["rainier_single.geojson".to_string()])
        );
        let reopened = GeoVector::open(&out_gj).expect("reopen Rainier single-layer .geojson");
        assert_vector_parity(&reopened, &rainier_gj, COORD_TOL, "rainier_single.geojson");
    }

    // 2. Single-layer fixture covering all six GeoGeometry variants, multi-part geometries,
    //    and polygons with interior holes.
    let all_six = build_all_six_variants_vector();
    assert_eq!(all_six.layers.len(), 1);
    assert_eq!(all_six.feature_count(), 6);

    {
        let tmp = TempDir::new("all_six_gpkg");
        let out_gpkg = tmp.path().join("all_six.gpkg");
        all_six
            .write_geopackage(&out_gpkg)
            .expect("write all-six variants to .gpkg");
        assert_eq!(
            dir_entry_names(tmp.path()),
            BTreeSet::from(["all_six.gpkg".to_string()])
        );
        let reopened = GeoVector::open(&out_gpkg).expect("reopen all-six .gpkg");
        assert_vector_parity(&reopened, &all_six, COORD_TOL, "all_six.gpkg");

        // Explicitly confirm polygon interior hole and multipolygon hole survived.
        match &reopened.layers[0].features[2].geometry {
            GeoGeometry::Polygon { interiors, .. } => assert_eq!(interiors.len(), 1),
            other => panic!("expected Polygon with hole, got {other:?}"),
        }
        match &reopened.layers[0].features[5].geometry {
            GeoGeometry::MultiPolygon(parts) => {
                assert_eq!(parts.len(), 2);
                assert_eq!(parts[0].1.len(), 1);
                assert_eq!(parts[1].1.len(), 0);
            }
            other => panic!("expected MultiPolygon with 2 parts, got {other:?}"),
        }
    }

    {
        let tmp = TempDir::new("all_six_geojson");
        let out_gj = tmp.path().join("all_six.geojson");
        all_six
            .write_geojson(&out_gj)
            .expect("write all-six variants to .geojson");
        assert_eq!(
            dir_entry_names(tmp.path()),
            BTreeSet::from(["all_six.geojson".to_string()])
        );
        let reopened = GeoVector::open(&out_gj).expect("reopen all-six .geojson");
        assert_vector_parity(&reopened, &all_six, COORD_TOL, "all_six.geojson");

        // Explicitly confirm polygon interior hole and multipolygon hole survived.
        match &reopened.layers[0].features[2].geometry {
            GeoGeometry::Polygon { interiors, .. } => assert_eq!(interiors.len(), 1),
            other => panic!("expected Polygon with hole in GeoJSON, got {other:?}"),
        }
        match &reopened.layers[0].features[5].geometry {
            GeoGeometry::MultiPolygon(parts) => {
                assert_eq!(parts.len(), 2);
                assert_eq!(parts[0].1.len(), 1);
                assert_eq!(parts[1].1.len(), 0);
            }
            other => panic!("expected MultiPolygon with 2 parts in GeoJSON, got {other:?}"),
        }
    }
}

#[test]
fn extract_contours_from_real_rainier_dem_and_roundtrip_gpkg() {
    let tif = test_data_dir().join("mt_rainier_patch_utm10n.tif");
    let dem = CalibratedGeoRaster::open(&tif).expect("open Rainier calibrated DEM");
    let (min_z, max_z) = dem.min_max_elevation().expect("Rainier min/max elevation");
    let dem_bounds = dem.bounds();

    let interval = 100.0;
    let base = 0.0;
    let contours = dem
        .extract_contours(interval, base)
        .expect("extract 100m contours from Rainier DEM");

    assert_eq!(contours.layers.len(), 1, "expected single contour layer");
    let layer = &contours.layers[0];
    assert_eq!(
        layer.name, "contours",
        "expected contour layer name 'contours'"
    );
    assert!(
        !layer.features.is_empty(),
        "expected non-empty Rainier contours"
    );
    assert_eq!(
        layer.crs_code(),
        Some("EPSG:32610"),
        "contour CRS must match Rainier DEM EPSG:32610"
    );
    assert!(
        !layer.crs.as_ref().expect("contour CRS").is_geographic,
        "EPSG:32610 contour CRS must be projected"
    );

    let mut levels = BTreeSet::<i64>::new();
    for (idx, feat) in layer.features.iter().enumerate() {
        let id_str = feat
            .property("id")
            .unwrap_or_else(|| panic!("contour feature[{idx}] missing 'id' attribute"));
        let _id: i64 = id_str.parse().unwrap_or_else(|e| {
            panic!("contour feature[{idx}] invalid integer 'id'={id_str:?}: {e}")
        });

        let elev_str = feat
            .property("elev_m")
            .unwrap_or_else(|| panic!("contour feature[{idx}] missing 'elev_m' attribute"));
        let elev_m: f64 = elev_str.parse().unwrap_or_else(|e| {
            panic!("contour feature[{idx}] invalid float 'elev_m'={elev_str:?}: {e}")
        });
        assert!(
            elev_m.is_finite() && elev_m >= min_z - 1e-6 && elev_m <= max_z + 1e-6,
            "contour feature[{idx}] elev_m={elev_m} outside DEM range [{min_z}, {max_z}]"
        );
        let step_idx = ((elev_m - base) / interval).round();
        assert!(
            (elev_m - (base + step_idx * interval)).abs() < 1e-6,
            "contour feature[{idx}] elev_m={elev_m} is not on interval={interval}, base={base}"
        );
        levels.insert(elev_m.round() as i64);

        let pts = match &feat.geometry {
            GeoGeometry::LineString(pts) => pts,
            other => panic!("expected LineString contour geometry, got {other:?}"),
        };
        assert!(
            pts.len() >= 2,
            "contour feature[{idx}] must have at least 2 vertices"
        );
        for &(x, y) in pts {
            assert!(x.is_finite() && y.is_finite(), "non-finite contour vertex");
            assert!(
                x >= dem_bounds.min_x - 1e-6
                    && x <= dem_bounds.max_x + 1e-6
                    && y >= dem_bounds.min_y - 1e-6
                    && y <= dem_bounds.max_y + 1e-6,
                "contour vertex ({x}, {y}) outside DEM bounds {dem_bounds:?}"
            );
        }
    }

    // Rainier patch spans ~1315 m to ~2145 m, so 100 m contours cover 1400..=2100 (8 levels).
    assert!(
        levels.len() >= 6,
        "expected >= 6 distinct 100m contour levels on Rainier, got {levels:?}"
    );
    for expected_level in [1400_i64, 1500, 1600, 1700, 1800, 1900, 2000] {
        assert!(
            levels.contains(&expected_level),
            "missing expected {expected_level} m contour level in {levels:?}"
        );
    }

    // Also verify non-zero base shifts extracted levels cleanly (base = 50.0 -> 1350, 1450, ...).
    let shifted = dem
        .extract_contours(100.0, 50.0)
        .expect("extract base-50m contours from Rainier DEM");
    assert!(!shifted.layers[0].features.is_empty());
    for feat in &shifted.layers[0].features {
        let elev_m: f64 = feat
            .property("elev_m")
            .expect("shifted contour elev_m")
            .parse()
            .expect("parse shifted elev_m");
        let k = ((elev_m - 50.0) / 100.0).round();
        assert!(
            (elev_m - (50.0 + k * 100.0)).abs() < 1e-6,
            "shifted contour elev_m={elev_m} does not match 50 + 100*k"
        );
    }

    // Contour GeoVector must survive .gpkg write and reopen with full parity.
    let tmp = TempDir::new("rainier_contours_gpkg");
    let out_gpkg = tmp.path().join("rainier_contours.gpkg");
    contours
        .write_geopackage(&out_gpkg)
        .expect("write Rainier contours to .gpkg");
    assert_eq!(
        dir_entry_names(tmp.path()),
        BTreeSet::from(["rainier_contours.gpkg".to_string()])
    );
    let reopened = GeoVector::open(&out_gpkg).expect("reopen Rainier contours .gpkg");
    assert_vector_parity(&reopened, &contours, COORD_TOL, "rainier_contours.gpkg");
}

struct ScaledInt16Spec<'a> {
    width: i32,
    height: i32,
    gt: [f64; 6],
    nodata_i16: i16,
    scale: f64,
    offset: f64,
    pixels: &'a [i16],
}

fn write_scaled_int16_geotiff(rt: GdalRuntime, path: &Path, spec: &ScaledInt16Spec<'_>) {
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
        .expect("create synthetic planar Int16 GeoTIFF");
    let srs = rt.srs_from_epsg(32610).expect("EPSG:32610 SRS");
    ds.set_spatial_ref(&srs).expect("set SRS");
    ds.set_geo_transform(&spec.gt).expect("set geotransform");
    {
        let mut band = ds.band(1).expect("band 1");
        band.set_nodata_value(f64::from(spec.nodata_i16))
            .expect("set nodata");
        band.set_scale(spec.scale).expect("set scale");
        band.set_offset(spec.offset).expect("set offset");
        band.set_unit_type("metre").expect("set unit_type");
        band.write_i16(0, 0, spec.width, spec.height, spec.pixels)
            .expect("write Int16 pixels");
    }
    ds.flush_cache().expect("flush synthetic GeoTIFF");
    ds.close().expect("close synthetic GeoTIFF");
}

#[test]
fn extract_contours_synthetic_scaled_int16_plane_with_nodata_void_and_gpkg_roundtrip() {
    let rt = GdalRuntime::global().expect("init staged GDAL runtime");
    let tmp = TempDir::new("synthetic_plane_contours");

    // 1. Planar Int16 GeoTIFF in EPSG:32610, 10 m pixels, scale = 0.25, offset = -100.0,
    //    nodata = -9999, with an explicit 11x11 NoData void (col in 15..=25, row in 15..=25).
    //    Analytical plane: z(x, y) = 102.5 + 0.25 * (x - x_ref), exact in Int16 raw space:
    //      z(col, row) = 102.5 + 2.5 * col -> raw = 810 + 10 * col.
    //    Contours at 110..=200 (10 levels; 140, 150, 160 cross the void) terminate on horizontal
    //    edges where dz/dy == 0, so EVERY SINGLE contour vertex satisfies |z(x, y) - elev_m| < 1e-3.
    let width: i32 = 41;
    let height: i32 = 41;
    let x0 = 595_600.0_f64;
    let y_top = 5_183_000.0_f64;
    let cell = 10.0_f64;
    let gt = [x0, cell, 0.0, y_top, 0.0, -cell];
    let x_ref = x0 + 0.5 * cell;
    let y_ref = y_top - 0.5 * cell;
    let plane_x_z = |x: f64, _y: f64| 102.5 + 0.25 * (x - x_ref);

    let void_lo: usize = 15;
    let void_hi: usize = 25;
    let nodata_i16: i16 = -9999;

    let mut pixels_1d = Vec::with_capacity((width * height) as usize);
    for row in 0..(height as usize) {
        for col in 0..(width as usize) {
            if (void_lo..=void_hi).contains(&col) && (void_lo..=void_hi).contains(&row) {
                pixels_1d.push(nodata_i16);
            } else {
                pixels_1d.push(810_i16 + 10 * col as i16);
            }
        }
    }

    let tif_1d = tmp.path().join("planar_scaled_int16_void.tif");
    write_scaled_int16_geotiff(
        rt,
        &tif_1d,
        &ScaledInt16Spec {
            width,
            height,
            gt,
            nodata_i16,
            scale: 0.25,
            offset: -100.0,
            pixels: &pixels_1d,
        },
    );

    let calibrated =
        CalibratedGeoRaster::open(&tif_1d).expect("open synthetic scaled Int16 raster");
    assert_eq!(calibrated.source_data_type(), GdalDataType::Int16);
    assert_eq!(calibrated.calibration().scale, Some(0.25));
    assert_eq!(calibrated.calibration().offset, Some(-100.0));
    assert_eq!(calibrated.raw_nodata(), Some(-9999.0));
    assert_eq!(calibrated.value_at(0, 0), Some(102.5));
    assert_eq!(calibrated.value_at(40, 40), Some(202.5));
    assert_eq!(calibrated.value_at(20, 20), None);

    let interval = 10.0;
    let base = 0.0;
    let contours = calibrated
        .extract_contours(interval, base)
        .expect("extract contours from synthetic planar DEM");

    assert_eq!(contours.layers.len(), 1);
    let layer = &contours.layers[0];
    assert_eq!(layer.name, "contours");
    assert_eq!(layer.crs_code(), Some("EPSG:32610"));
    assert!(
        !layer.features.is_empty(),
        "expected non-empty contours on synthetic plane"
    );

    // Bounding box of NoData cell centers (strictly inside the void pixel footprint):
    // no contour vertex or segment may enter or cross it.
    let (void_min_x, void_max_y) = calibrated.cell_center(void_lo, void_lo);
    let (void_max_x, void_min_y) = calibrated.cell_center(void_hi, void_hi);

    let mut seen_levels = BTreeSet::<i64>::new();
    let mut total_vertices: usize = 0;

    for (idx, feat) in layer.features.iter().enumerate() {
        let _id: i64 = feat
            .property("id")
            .unwrap_or_else(|| panic!("contour[{idx}] missing 'id'"))
            .parse()
            .expect("parse contour id");
        let elev_m: f64 = feat
            .property("elev_m")
            .unwrap_or_else(|| panic!("contour[{idx}] missing 'elev_m'"))
            .parse()
            .expect("parse contour elev_m");

        assert!(
            (102.5..=202.5).contains(&elev_m),
            "spurious contour elevation {elev_m} outside calibrated plane [102.5, 202.5] (possible unmasked NoData)"
        );
        let k = ((elev_m - base) / interval).round();
        assert!(
            (elev_m - (base + k * interval)).abs() < 1e-6,
            "contour[{idx}] elev_m={elev_m} not aligned to interval={interval}, base={base}"
        );
        seen_levels.insert(elev_m.round() as i64);

        let pts = match &feat.geometry {
            GeoGeometry::LineString(pts) => pts,
            other => panic!("expected LineString for planar contour[{idx}], got {other:?}"),
        };
        assert!(pts.len() >= 2, "contour[{idx}] has < 2 vertices");

        for (v_idx, &(x, y)) in pts.iter().enumerate() {
            total_vertices += 1;
            let expected_z = plane_x_z(x, y);
            let err = (expected_z - elev_m).abs();
            assert!(
                err < PLANE_ELEV_TOL,
                "contour[{idx}] vertex[{v_idx}] ({x}, {y}) deviates from analytical plane: \
                 z_plane={expected_z}, elev_m={elev_m}, |err|={err:e} >= {PLANE_ELEV_TOL:e}"
            );
            assert!(
                !(x >= void_min_x && x <= void_max_x && y >= void_min_y && y <= void_max_y),
                "spurious contour[{idx}] vertex[{v_idx}] ({x}, {y}) fell inside NoData void \
                 [{void_min_x}, {void_max_x}] x [{void_min_y}, {void_max_y}]"
            );
        }

        for (s_idx, seg) in pts.windows(2).enumerate() {
            assert!(
                !segment_intersects_aabb(
                    seg[0], seg[1], void_min_x, void_min_y, void_max_x, void_max_y,
                ),
                "contour[{idx}] segment[{s_idx}] ({:?} -> {:?}) bridged/entered NoData void \
                 [{void_min_x}, {void_max_x}] x [{void_min_y}, {void_max_y}]",
                seg[0],
                seg[1]
            );
        }
    }

    assert!(
        total_vertices >= 40,
        "unexpectedly few contour vertices: {total_vertices}"
    );
    // All 10 interior levels 110..=200 (including 140, 150, 160 split by the NoData void) must exist.
    let expected_levels: BTreeSet<i64> = (11..=20).map(|k| k * 10).collect();
    for lvl in &expected_levels {
        assert!(
            seen_levels.contains(lvl),
            "missing expected planar contour level {lvl} in {seen_levels:?}"
        );
    }

    // Write extracted contours to .gpkg and reopen with full parity.
    let gpkg_dir = TempDir::new("synthetic_plane_contours_gpkg");
    let out_gpkg = gpkg_dir.path().join("planar_contours.gpkg");
    contours
        .write_geopackage(&out_gpkg)
        .expect("write planar contours to .gpkg");
    assert_eq!(
        dir_entry_names(gpkg_dir.path()),
        BTreeSet::from(["planar_contours.gpkg".to_string()])
    );
    let reopened = GeoVector::open(&out_gpkg).expect("reopen planar contours .gpkg");
    assert_vector_parity(&reopened, &contours, COORD_TOL, "planar_contours.gpkg");

    // 2. Also validate a 2D diagonally tilted plane z(x, y) = 100 + 0.25*(x-x_ref) + 0.125*(y_ref-y)
    //    with scale = 0.25, offset = -100.0, nodata = -9999 and an 11x11 NoData void.
    //    Every contour vertex inside the valid bilinear domain (away from GDAL's 0.5-pixel
    //    clamped boundary stubs) must satisfy |z_diag(x, y) - elev_m| < 1e-3, and zero contour
    //    vertices or segments may enter the NoData void.
    let plane_diag_z = |x: f64, y: f64| 100.0 + 0.25 * (x - x_ref) + 0.125 * (y_ref - y);
    let mut pixels_2d = Vec::with_capacity((width * height) as usize);
    for row in 0..(height as usize) {
        for col in 0..(width as usize) {
            if (void_lo..=void_hi).contains(&col) && (void_lo..=void_hi).contains(&row) {
                pixels_2d.push(nodata_i16);
            } else {
                pixels_2d.push(800_i16 + 10 * col as i16 + 5 * row as i16);
            }
        }
    }
    let tif_2d = tmp.path().join("planar_diag_int16_void.tif");
    write_scaled_int16_geotiff(
        rt,
        &tif_2d,
        &ScaledInt16Spec {
            width,
            height,
            gt,
            nodata_i16,
            scale: 0.25,
            offset: -100.0,
            pixels: &pixels_2d,
        },
    );

    let cal_2d = CalibratedGeoRaster::open(&tif_2d).expect("open 2D tilted plane raster");
    let (cx_min, cy_max) = cal_2d.cell_center(0, 0);
    let (cx_max, cy_min) = cal_2d.cell_center((width - 1) as usize, (height - 1) as usize);
    let contours_2d = cal_2d
        .extract_contours(10.0, 0.0)
        .expect("extract contours from 2D tilted plane");
    assert_eq!(contours_2d.layers.len(), 1);

    let mut diag_interior_verts: usize = 0;
    for (idx, feat) in contours_2d.layers[0].features.iter().enumerate() {
        let elev_m: f64 = feat
            .property("elev_m")
            .expect("2D contour elev_m")
            .parse()
            .expect("parse 2D contour elev_m");
        assert!(
            (100.0..=250.0).contains(&elev_m),
            "spurious 2D contour elevation {elev_m} outside [100, 250]"
        );
        let pts = match &feat.geometry {
            GeoGeometry::LineString(pts) => pts,
            other => panic!("expected LineString for 2D contour[{idx}], got {other:?}"),
        };
        for (v_idx, &(x, y)) in pts.iter().enumerate() {
            assert!(
                !(x >= void_min_x && x <= void_max_x && y >= void_min_y && y <= void_max_y),
                "spurious 2D contour[{idx}] vertex[{v_idx}] ({x}, {y}) inside NoData void"
            );
            // Any vertex where all 4 bilinear stencil neighbors are valid and inside cell-center
            // bounds lies in the linear-interpolation interior (not on a clamped boundary stub).
            if x >= cx_min
                && x <= cx_max
                && y >= cy_min
                && y <= cy_max
                && let Some(sampled_z) = cal_2d.sample_bilinear(x, y)
            {
                diag_interior_verts += 1;
                let err = (plane_diag_z(x, y) - elev_m).abs();
                assert!(
                    err < PLANE_ELEV_TOL,
                    "2D contour[{idx}] interior vertex[{v_idx}] ({x}, {y}) plane error {err:e} >= {PLANE_ELEV_TOL:e}"
                );
                let samp_err = (sampled_z - elev_m).abs();
                assert!(
                    samp_err < PLANE_ELEV_TOL,
                    "2D contour[{idx}] interior vertex[{v_idx}] ({x}, {y}) bilinear error {samp_err:e} >= {PLANE_ELEV_TOL:e}"
                );
            }
        }
        for (s_idx, seg) in pts.windows(2).enumerate() {
            assert!(
                !segment_intersects_aabb(
                    seg[0], seg[1], void_min_x, void_min_y, void_max_x, void_max_y,
                ),
                "2D contour[{idx}] segment[{s_idx}] entered NoData void"
            );
        }
    }
    assert!(
        diag_interior_verts >= 100,
        "expected >= 100 interior vertices on 2D tilted plane, got {diag_interior_verts}"
    );
}

#[test]
fn rejects_invalid_contour_params_and_invalid_vector_writes_cleanly() {
    // 1. Contour extraction invalid interval and base parameters.
    let dem = CalibratedGeoRaster::open(&test_data_dir().join("mt_rainier_patch_utm10n.tif"))
        .expect("open Rainier calibrated DEM");

    for (interval, base) in [
        (0.0, 0.0),
        (-10.0, 0.0),
        (-0.001, 0.0),
        (f64::NAN, 0.0),
        (f64::INFINITY, 0.0),
        (f64::NEG_INFINITY, 0.0),
        (10.0, f64::NAN),
        (10.0, f64::INFINITY),
        (10.0, f64::NEG_INFINITY),
    ] {
        let err = dem
            .extract_contours(interval, base)
            .expect_err("invalid contour parameters must fail");
        assert!(
            matches!(err, GisError::InvalidInput(_)),
            "expected GisError::InvalidInput for interval={interval}, base={base}, got {err:?}"
        );
    }

    let crs = CrsInfo::from_definition("EPSG:4326").expect("EPSG:4326");
    let tmp = TempDir::new("invalid_writes");

    // 2. Empty GeoVector rejected by both write_geojson and write_geopackage.
    let empty_vec = GeoVector { layers: Vec::new() };
    let empty_gj = tmp.path().join("empty.geojson");
    let empty_gpkg = tmp.path().join("empty.gpkg");
    assert!(matches!(
        empty_vec.write_geojson(&empty_gj),
        Err(GisError::InvalidInput(_))
    ));
    assert!(matches!(
        empty_vec.write_geopackage(&empty_gpkg),
        Err(GisError::InvalidInput(_))
    ));
    assert!(dir_entry_names(tmp.path()).is_empty());

    // 3. Empty layer name rejected by both write_geojson and write_geopackage.
    let empty_name_vec = GeoVector {
        layers: vec![GeoLayer {
            name: String::new(),
            crs: Some(crs.clone()),
            features: vec![GeoFeature {
                fid: 1,
                geometry: GeoGeometry::Point((-121.73, 46.78)),
                properties: props(&[("name", "ok")]),
            }],
            bounds: Some(GeoBounds::from_point(-121.73, 46.78)),
        }],
    };
    let bad_name_gj = tmp.path().join("bad_name.geojson");
    let bad_name_gpkg = tmp.path().join("bad_name.gpkg");
    assert!(matches!(
        empty_name_vec.write_geojson(&bad_name_gj),
        Err(GisError::InvalidInput(_))
    ));
    assert!(matches!(
        empty_name_vec.write_geopackage(&bad_name_gpkg),
        Err(GisError::InvalidInput(_))
    ));
    assert!(dir_entry_names(tmp.path()).is_empty());

    // 4. Multi-layer GeoVector rejected by write_geojson.
    let two_layer_vec = GeoVector {
        layers: vec![
            GeoLayer {
                name: "layer_a".to_string(),
                crs: Some(crs.clone()),
                features: vec![GeoFeature {
                    fid: 1,
                    geometry: GeoGeometry::Point((-121.73, 46.78)),
                    properties: BTreeMap::new(),
                }],
                bounds: Some(GeoBounds::from_point(-121.73, 46.78)),
            },
            GeoLayer {
                name: "layer_b".to_string(),
                crs: Some(crs.clone()),
                features: vec![GeoFeature {
                    fid: 1,
                    geometry: GeoGeometry::Point((-121.74, 46.79)),
                    properties: BTreeMap::new(),
                }],
                bounds: Some(GeoBounds::from_point(-121.74, 46.79)),
            },
        ],
    };
    assert!(matches!(
        two_layer_vec.write_geojson(&tmp.path().join("two_layers.geojson")),
        Err(GisError::InvalidInput(_))
    ));
    assert!(dir_entry_names(tmp.path()).is_empty());

    // 5. Non-finite coordinates (NaN, +Inf, -Inf) across geometry variants rejected by both writers.
    let bad_geoms = vec![
        ("nan_point", GeoGeometry::Point((f64::NAN, 46.78))),
        ("inf_point", GeoGeometry::Point((-121.73, f64::INFINITY))),
        (
            "neg_inf_line",
            GeoGeometry::LineString(vec![(-121.73, 46.78), (-121.72, f64::NEG_INFINITY)]),
        ),
        (
            "nan_hole",
            GeoGeometry::Polygon {
                exterior: vec![
                    (-121.74, 46.78),
                    (-121.73, 46.78),
                    (-121.73, 46.79),
                    (-121.74, 46.79),
                    (-121.74, 46.78),
                ],
                interiors: vec![vec![
                    (-121.738, 46.782),
                    (-121.738, f64::NAN),
                    (-121.732, 46.788),
                    (-121.732, 46.782),
                    (-121.738, 46.782),
                ]],
            },
        ),
        (
            "inf_multipolygon",
            GeoGeometry::MultiPolygon(vec![(
                vec![
                    (-121.74, 46.78),
                    (-121.73, 46.78),
                    (-121.73, f64::INFINITY),
                    (-121.74, 46.78),
                ],
                vec![],
            )]),
        ),
    ];

    for (tag, geom) in bad_geoms {
        let bad_vec = GeoVector {
            layers: vec![GeoLayer {
                name: "bad_coords".to_string(),
                crs: Some(crs.clone()),
                features: vec![GeoFeature {
                    fid: 1,
                    geometry: geom,
                    properties: props(&[("tag", tag)]),
                }],
                bounds: None,
            }],
        };
        let out_gpkg = tmp.path().join(format!("{tag}.gpkg"));
        let out_gj = tmp.path().join(format!("{tag}.geojson"));
        let err_gpkg = bad_vec
            .write_geopackage(&out_gpkg)
            .expect_err("non-finite coordinates must be rejected by write_geopackage");
        assert!(
            matches!(err_gpkg, GisError::InvalidInput(_)),
            "expected InvalidInput for {tag} .gpkg, got {err_gpkg:?}"
        );
        let err_gj = bad_vec
            .write_geojson(&out_gj)
            .expect_err("non-finite coordinates must be rejected by write_geojson");
        assert!(
            matches!(err_gj, GisError::InvalidInput(_)),
            "expected InvalidInput for {tag} .geojson, got {err_gj:?}"
        );
        assert!(
            dir_entry_names(tmp.path()).is_empty(),
            "non-finite write rejection for {tag} left stray files behind"
        );
    }

    // 6. Parent-directory (`..`) path traversal rejected cleanly with no files created.
    let sub = tmp.path().join("sub");
    fs::create_dir_all(&sub).expect("create subdir");
    let valid_vec = build_all_six_variants_vector();

    let traversal_gpkg = sub.join("..").join("escaped.gpkg");
    let traversal_gj = sub.join("..").join("escaped.geojson");
    assert!(matches!(
        valid_vec.write_geopackage(&traversal_gpkg),
        Err(GisError::InvalidInput(_))
    ));
    assert!(matches!(
        valid_vec.write_geojson(&traversal_gj),
        Err(GisError::InvalidInput(_))
    ));
    assert!(!tmp.path().join("escaped.gpkg").exists());
    assert!(!tmp.path().join("escaped.geojson").exists());
    assert_eq!(
        dir_entry_names(tmp.path()),
        BTreeSet::from(["sub".to_string()])
    );
    assert!(dir_entry_names(&sub).is_empty());
}

#[cfg(unix)]
#[test]
fn rejects_symlinked_destinations_and_parent_dirs_without_touching_targets() {
    use std::os::unix::fs::symlink;

    let valid_vec = build_all_six_variants_vector();
    let tmp = TempDir::new("symlink_rejection");
    let sentinel = b"DO_NOT_OVERWRITE_SENTINEL_BYTES";

    // 1. Symlink to existing target file (.gpkg and .geojson): target remains byte-identical.
    let victim_gpkg = tmp.path().join("victim.gpkg");
    let victim_gj = tmp.path().join("victim.geojson");
    fs::write(&victim_gpkg, sentinel).expect("write victim.gpkg");
    fs::write(&victim_gj, sentinel).expect("write victim.geojson");

    let link_gpkg = tmp.path().join("link.gpkg");
    let link_gj = tmp.path().join("link.geojson");
    symlink(&victim_gpkg, &link_gpkg).expect("create symlink link.gpkg");
    symlink(&victim_gj, &link_gj).expect("create symlink link.geojson");

    let before = dir_entry_names(tmp.path());
    assert!(
        valid_vec.write_geopackage(&link_gpkg).is_err(),
        "write_geopackage must reject symlink destination"
    );
    assert!(
        valid_vec.write_geojson(&link_gj).is_err(),
        "write_geojson must reject symlink destination"
    );
    assert_eq!(
        fs::read(&victim_gpkg).expect("read victim.gpkg"),
        sentinel,
        "symlink target victim.gpkg was modified!"
    );
    assert_eq!(
        fs::read(&victim_gj).expect("read victim.geojson"),
        sentinel,
        "symlink target victim.geojson was modified!"
    );
    assert_eq!(
        dir_entry_names(tmp.path()),
        before,
        "symlink rejection left stray temp files behind"
    );

    // 2. Dangling symlink destination: target is not created and no stray temp files left.
    let dangling_target_gpkg = tmp.path().join("dangling_target.gpkg");
    let dangling_target_gj = tmp.path().join("dangling_target.geojson");
    let dangling_link_gpkg = tmp.path().join("dangling.gpkg");
    let dangling_link_gj = tmp.path().join("dangling.geojson");
    symlink(&dangling_target_gpkg, &dangling_link_gpkg).expect("create dangling .gpkg symlink");
    symlink(&dangling_target_gj, &dangling_link_gj).expect("create dangling .geojson symlink");

    let before_dangling = dir_entry_names(tmp.path());
    assert!(
        valid_vec.write_geopackage(&dangling_link_gpkg).is_err(),
        "write_geopackage must reject dangling symlink destination"
    );
    assert!(
        valid_vec.write_geojson(&dangling_link_gj).is_err(),
        "write_geojson must reject dangling symlink destination"
    );
    assert!(!dangling_target_gpkg.exists());
    assert!(!dangling_target_gj.exists());
    assert_eq!(
        dir_entry_names(tmp.path()),
        before_dangling,
        "dangling symlink rejection left stray temp files behind"
    );

    // 3. Symlinked parent directory: rejected without writing into real target directory.
    let real_dir = tmp.path().join("real_out_dir");
    fs::create_dir_all(&real_dir).expect("create real_out_dir");
    let link_dir = tmp.path().join("link_out_dir");
    symlink(&real_dir, &link_dir).expect("create symlinked parent dir");

    let before_parent = dir_entry_names(tmp.path());
    assert!(
        valid_vec
            .write_geopackage(&link_dir.join("out.gpkg"))
            .is_err(),
        "write_geopackage must reject symlinked parent directory"
    );
    assert!(
        valid_vec
            .write_geojson(&link_dir.join("out.geojson"))
            .is_err(),
        "write_geojson must reject symlinked parent directory"
    );
    assert!(
        dir_entry_names(&real_dir).is_empty(),
        "write through symlinked parent dir polluted target directory"
    );
    assert_eq!(
        dir_entry_names(tmp.path()),
        before_parent,
        "symlinked parent rejection left stray temp files behind"
    );
}

#[test]
fn add_geometry_rejects_incompatible_child_types_without_double_free() {
    let rt = GdalRuntime::global().expect("init staged GDAL runtime");

    // 1. Adding a Point to a Polygon must return Err without crashing or double-freeing.
    let mut poly = rt
        .create_geometry(OgrWkbGeometryType::Polygon)
        .expect("create Polygon");
    for i in 0..8 {
        let pt = GdalGeometry::point_2d(rt, -121.735 + f64::from(i) * 0.001, 46.785)
            .expect("create Point");
        let err = poly
            .add_geometry(pt)
            .expect_err("adding Point to Polygon must fail");
        assert!(
            matches!(err, GdalNativeError::InvalidInput(_)),
            "expected InvalidInput for Point -> Polygon, got {err:?}"
        );
    }

    // 2. Adding a non-ring LineString to a Polygon must also fail (even though GDAL's
    //    OGRLinearRing inherits OGRLineString::getGeometryType() == wkbLineString).
    let non_ring_line = GdalGeometry::linestring_2d(
        rt,
        &[(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0), (0.0, 0.0)],
    )
    .expect("create LineString");
    let err = poly
        .add_geometry(non_ring_line)
        .expect_err("adding non-ring LineString to Polygon must fail");
    assert!(
        matches!(err, GdalNativeError::InvalidInput(_)),
        "expected InvalidInput for LineString -> Polygon, got {err:?}"
    );

    // 3. Other incompatible container/child and non-container combinations must fail cleanly.
    let mut mls = rt
        .create_geometry(OgrWkbGeometryType::MultiLineString)
        .expect("create MultiLineString");
    let pt_for_mls = GdalGeometry::point_2d(rt, 1.0, 2.0).expect("create Point");
    assert!(matches!(
        mls.add_geometry(pt_for_mls),
        Err(GdalNativeError::InvalidInput(_))
    ));
    let ring_for_mls = rt
        .create_geometry(OgrWkbGeometryType::LinearRing)
        .expect("create LinearRing");
    assert!(matches!(
        mls.add_geometry(ring_for_mls),
        Err(GdalNativeError::InvalidInput(_))
    ));

    let mut mpt = rt
        .create_geometry(OgrWkbGeometryType::MultiPoint)
        .expect("create MultiPoint");
    let line_for_mpt =
        GdalGeometry::linestring_2d(rt, &[(0.0, 0.0), (1.0, 1.0)]).expect("create LineString");
    assert!(matches!(
        mpt.add_geometry(line_for_mpt),
        Err(GdalNativeError::InvalidInput(_))
    ));

    let mut mpoly = rt
        .create_geometry(OgrWkbGeometryType::MultiPolygon)
        .expect("create MultiPolygon");
    let pt_for_mpoly = GdalGeometry::point_2d(rt, 3.0, 4.0).expect("create Point");
    assert!(matches!(
        mpoly.add_geometry(pt_for_mpoly),
        Err(GdalNativeError::InvalidInput(_))
    ));

    let mut gc = rt
        .create_geometry(OgrWkbGeometryType::GeometryCollection)
        .expect("create GeometryCollection");
    let ring_for_gc = rt
        .create_geometry(OgrWkbGeometryType::LinearRing)
        .expect("create LinearRing");
    assert!(matches!(
        gc.add_geometry(ring_for_gc),
        Err(GdalNativeError::InvalidInput(_))
    ));

    let mut leaf_pt = GdalGeometry::point_2d(rt, 0.0, 0.0).expect("create leaf Point");
    let child_pt = GdalGeometry::point_2d(rt, 1.0, 1.0).expect("create child Point");
    assert!(matches!(
        leaf_pt.add_geometry(child_pt),
        Err(GdalNativeError::InvalidInput(_))
    ));

    let mut leaf_line =
        GdalGeometry::linestring_2d(rt, &[(0.0, 0.0), (1.0, 1.0)]).expect("create leaf LineString");
    let child_pt2 = GdalGeometry::point_2d(rt, 2.0, 2.0).expect("create child Point");
    assert!(matches!(
        leaf_line.add_geometry(child_pt2),
        Err(GdalNativeError::InvalidInput(_))
    ));

    let mut leaf_ring = rt
        .create_geometry(OgrWkbGeometryType::LinearRing)
        .expect("create leaf LinearRing");
    let child_pt3 = GdalGeometry::point_2d(rt, 3.0, 3.0).expect("create child Point");
    assert!(matches!(
        leaf_ring.add_geometry(child_pt3),
        Err(GdalNativeError::InvalidInput(_))
    ));

    // 4. Valid additions into the same containers still succeed and serialize cleanly.
    let mut ring = rt
        .create_geometry(OgrWkbGeometryType::LinearRing)
        .expect("create LinearRing");
    for &(x, y) in &[
        (0.0, 0.0),
        (10.0, 0.0),
        (10.0, 10.0),
        (0.0, 10.0),
        (0.0, 0.0),
    ] {
        ring.add_point_2d(x, y).expect("add ring vertex");
    }
    poly.add_geometry(ring)
        .expect("adding LinearRing to Polygon must succeed");
    assert!(
        poly.to_wkt()
            .expect("Polygon WKT")
            .starts_with("POLYGON ((")
    );

    let ok_pt = GdalGeometry::point_2d(rt, 1.0, 2.0).expect("create Point");
    mpt.add_geometry(ok_pt)
        .expect("adding Point to MultiPoint must succeed");
    assert!(
        mpt.to_wkt()
            .expect("MultiPoint WKT")
            .starts_with("MULTIPOINT (")
    );

    let ok_ls =
        GdalGeometry::linestring_2d(rt, &[(0.0, 0.0), (2.0, 3.0)]).expect("create LineString");
    mls.add_geometry(ok_ls)
        .expect("adding LineString to MultiLineString must succeed");
    assert!(
        mls.to_wkt()
            .expect("MultiLineString WKT")
            .starts_with("MULTILINESTRING (")
    );

    mpoly
        .add_geometry(poly)
        .expect("adding Polygon to MultiPolygon must succeed");
    assert!(
        mpoly
            .to_wkt()
            .expect("MultiPolygon WKT")
            .starts_with("MULTIPOLYGON (")
    );

    let gc_pt = GdalGeometry::point_2d(rt, 5.0, 6.0).expect("create GC Point");
    let gc_ls =
        GdalGeometry::linestring_2d(rt, &[(0.0, 0.0), (5.0, 6.0)]).expect("create GC LineString");
    gc.add_geometry(gc_pt)
        .expect("adding Point to GeometryCollection must succeed");
    gc.add_geometry(gc_ls)
        .expect("adding LineString to GeometryCollection must succeed");
    assert!(
        gc.to_wkt()
            .expect("GeometryCollection WKT")
            .starts_with("GEOMETRYCOLLECTION (")
    );
}
