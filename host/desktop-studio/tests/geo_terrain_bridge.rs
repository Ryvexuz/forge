//! IW6-B integration tests for the Geo Studio <-> CAD/Sim/Game Terrain Bridge.
//!
//! Loaded standalone via `#[path = "../src/geo_terrain_bridge.rs"]` so this
//! test target compiles and passes independently prior to `IW6-wire`.

#[path = "../src/geo_terrain_bridge.rs"]
mod geo_terrain_bridge;

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use asset_db::{AssetDb, AssetKind, sha256_hex};
use foundation::json::parse_json;
use geo_terrain_bridge::{
    DEFAULT_CRS, DEFAULT_PREVIEW_SIZE, GEO_TERRAIN_SCHEMA, GeoTerrainError, GeoTerrainReport,
    GeoTerrainSpec, MAX_ABS_ELEVATION_M, MAX_CELL_SIZE_M, MAX_GRID_DIM, MAX_PREVIEW_DIM,
    MAX_SIGHTLINE_CLEARANCE_M, MAX_TRANSECT_SAMPLES, MAX_VERTICAL_EXAGGERATION, MIN_CELL_SIZE_M,
    MIN_GRID_DIM, MIN_PREVIEW_DIM, TerrainDemSource, TerrainProfile, TransectCoordSpace,
    TransectSpec, TransectWaypoint, run_geo_terrain_bridge, terrain_uri_prefix,
};
use gis_core::{DemGrid, GeoRaster, HillshadeParams};
use mediaio::limits::DecodeLimits;
use mediaio::png::{PngColorType, decode_png_raw};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "forge_iw6_b_geo_terrain_{tag}_{}_{seq}",
            std::process::id()
        ));
        if dir.exists() {
            let _ = fs::remove_dir_all(&dir);
        }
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

fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn assert_obj_valid(obj_text: &str, report: &GeoTerrainReport) {
    let mut v_count = 0usize;
    let mut vn_count = 0usize;
    let mut f_count = 0usize;
    let mut min_v = [f64::INFINITY; 3];
    let mut max_v = [f64::NEG_INFINITY; 3];

    for line in obj_text.lines() {
        if let Some(rest) = line.strip_prefix("v ") {
            let coords: Vec<f64> = rest
                .split_whitespace()
                .map(|s| s.parse::<f64>().expect("valid OBJ vertex float"))
                .collect();
            assert_eq!(coords.len(), 3);
            for axis in 0..3 {
                assert!(coords[axis].is_finite());
                min_v[axis] = min_v[axis].min(coords[axis]);
                max_v[axis] = max_v[axis].max(coords[axis]);
            }
            v_count += 1;
        } else if let Some(rest) = line.strip_prefix("vn ") {
            let n: Vec<f64> = rest
                .split_whitespace()
                .map(|s| s.parse::<f64>().expect("valid OBJ normal float"))
                .collect();
            assert_eq!(n.len(), 3);
            let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
            assert!((len - 1.0).abs() < 1e-4, "OBJ normal not unit: len={len}");
            assert!(n[2] > 0.0, "terrain normal must point upward (+Z): {n:?}");
            vn_count += 1;
        } else if let Some(rest) = line.strip_prefix("f ") {
            let verts: Vec<&str> = rest.split_whitespace().collect();
            assert_eq!(verts.len(), 3, "OBJ face must be triangulated");
            let mut idx = [0usize; 3];
            for (k, tok) in verts.iter().enumerate() {
                let (v_s, vn_s) = tok.split_once("//").expect("f v//vn syntax");
                assert_eq!(v_s, vn_s);
                let one_based: usize = v_s.parse().expect("1-based OBJ index");
                assert!(one_based >= 1 && one_based <= report.mesh.vertex_count);
                idx[k] = one_based;
            }
            assert!(idx[0] != idx[1] && idx[1] != idx[2] && idx[2] != idx[0]);
            f_count += 1;
        }
    }

    assert_eq!(v_count, report.mesh.vertex_count);
    assert_eq!(vn_count, report.mesh.vertex_count);
    assert_eq!(f_count, report.mesh.triangle_count);
    for axis in 0..3 {
        assert!(
            (min_v[axis] - report.mesh.aabb.min[axis]).abs() < 1e-5,
            "AABB min axis {axis}: obj={} report={}",
            min_v[axis],
            report.mesh.aabb.min[axis]
        );
        assert!(
            (max_v[axis] - report.mesh.aabb.max[axis]).abs() < 1e-5,
            "AABB max axis {axis}: obj={} report={}",
            max_v[axis],
            report.mesh.aabb.max[axis]
        );
    }
}

fn assert_all_artifacts_consistent(
    report: &GeoTerrainReport,
    db: &AssetDb,
    expect_varied_png: bool,
) {
    let art = &report.artifacts;
    let prefix = terrain_uri_prefix(&report.asset_name);
    assert_eq!(art.dem_uri, format!("{prefix}/dem.asc"));
    assert_eq!(art.mesh_uri, format!("{prefix}/terrain.obj"));
    assert_eq!(art.png_uri, format!("{prefix}/relief.png"));
    assert_eq!(art.csv_uri, format!("{prefix}/profile.csv"));
    assert_eq!(art.metadata_uri, format!("{prefix}/metadata.json"));

    for digest in [
        &art.dem_sha256,
        &art.mesh_sha256,
        &art.png_sha256,
        &art.csv_sha256,
        &art.metadata_sha256,
        &report.mesh.mesh_kernel_sha256,
    ] {
        assert!(is_sha256_hex(digest), "invalid sha256 digest: {digest}");
    }

    // Disk files match AssetDb payloads and SHA-256 digests byte-for-byte.
    let mesh_bytes = fs::read(&art.mesh_path).expect("read OBJ");
    let png_bytes = fs::read(&art.png_path).expect("read PNG");
    let csv_bytes = fs::read(&art.csv_path).expect("read CSV");
    let json_bytes = fs::read(&art.metadata_path).expect("read JSON");

    assert_eq!(sha256_hex(&mesh_bytes), art.mesh_sha256);
    assert_eq!(sha256_hex(&png_bytes), art.png_sha256);
    assert_eq!(sha256_hex(&csv_bytes), art.csv_sha256);
    assert_eq!(sha256_hex(&json_bytes), art.metadata_sha256);

    let dem_rec = db.get_by_uri(&art.dem_uri).expect("dem in AssetDb");
    let mesh_rec = db.get_by_uri(&art.mesh_uri).expect("mesh in AssetDb");
    let png_rec = db.get_by_uri(&art.png_uri).expect("png in AssetDb");
    let csv_rec = db.get_by_uri(&art.csv_uri).expect("csv in AssetDb");
    let meta_rec = db
        .get_by_uri(&art.metadata_uri)
        .expect("metadata in AssetDb");

    assert_eq!(dem_rec.id, art.dem_asset_id);
    assert_eq!(dem_rec.kind, AssetKind::Generic);
    assert_eq!(sha256_hex(&dem_rec.payload), art.dem_sha256);

    assert_eq!(mesh_rec.id, art.mesh_asset_id);
    assert_eq!(mesh_rec.kind, AssetKind::Mesh);
    assert_eq!(mesh_rec.payload.as_slice(), mesh_bytes.as_slice());

    assert_eq!(png_rec.id, art.png_asset_id);
    assert_eq!(png_rec.kind, AssetKind::Texture);
    assert_eq!(png_rec.payload.as_slice(), png_bytes.as_slice());

    assert_eq!(csv_rec.id, art.csv_asset_id);
    assert_eq!(csv_rec.kind, AssetKind::Generic);
    assert_eq!(csv_rec.payload.as_slice(), csv_bytes.as_slice());

    assert_eq!(meta_rec.id, art.metadata_asset_id);
    assert_eq!(meta_rec.kind, AssetKind::Generic);
    assert_eq!(meta_rec.payload.as_slice(), json_bytes.as_slice());

    // Dependency DAG invariants.
    assert_eq!(db.dependencies(art.dem_asset_id), Vec::new());
    assert_eq!(db.dependencies(art.mesh_asset_id), vec![art.dem_asset_id]);
    assert_eq!(db.dependencies(art.png_asset_id), vec![art.dem_asset_id]);
    assert_eq!(db.dependencies(art.csv_asset_id), vec![art.dem_asset_id]);

    let mut expected_meta_deps = vec![
        art.dem_asset_id,
        art.mesh_asset_id,
        art.png_asset_id,
        art.csv_asset_id,
    ];
    expected_meta_deps.sort_unstable();
    assert_eq!(db.dependencies(art.metadata_asset_id), expected_meta_deps);

    let mut expected_dem_dependents = vec![
        art.mesh_asset_id,
        art.png_asset_id,
        art.csv_asset_id,
        art.metadata_asset_id,
    ];
    expected_dem_dependents.sort_unstable();
    assert_eq!(
        db.transitive_dependents(art.dem_asset_id),
        expected_dem_dependents
    );

    // OBJ validation.
    let obj_text = std::str::from_utf8(&mesh_bytes).expect("OBJ utf-8");
    assert_obj_valid(obj_text, report);

    // PNG validation via mediaio decoder.
    let decoded = decode_png_raw(&png_bytes, &DecodeLimits::standard_4k()).expect("PNG decodes");
    assert_eq!(
        (decoded.width, decoded.height),
        (report.preview_width, report.preview_height)
    );
    assert_eq!(decoded.bit_depth, 8);
    assert_eq!(decoded.color_type, PngColorType::Rgba);
    let pixels = decoded.data.as_chunks::<4>().0;
    assert!(
        pixels.iter().all(|p| p[3] == 255),
        "relief PNG must be opaque"
    );
    if expect_varied_png {
        let distinct: BTreeSet<[u8; 4]> = pixels.iter().copied().collect();
        assert!(
            distinct.len() >= 24,
            "relief PNG has too few distinct colors: {}",
            distinct.len()
        );
    }

    // CSV validation.
    let csv_text = std::str::from_utf8(&csv_bytes).expect("CSV utf-8");
    let lines: Vec<&str> = csv_text.lines().collect();
    assert_eq!(
        lines[0],
        "sample_index,distance_m,x,y,elevation_m,slope_deg,aspect_deg,grade_pct"
    );
    assert_eq!(lines.len(), report.transect.samples.len() + 1);
    for (line, sample) in lines[1..].iter().zip(&report.transect.samples) {
        let cols: Vec<&str> = line.split(',').collect();
        assert_eq!(cols.len(), 8);
        assert_eq!(cols[0].parse::<usize>().unwrap(), sample.sample_index);
        assert_eq!(cols[1].parse::<f64>().unwrap(), sample.distance_m);
        assert_eq!(cols[2].parse::<f64>().unwrap(), sample.x);
        assert_eq!(cols[3].parse::<f64>().unwrap(), sample.y);
        assert_eq!(cols[4].parse::<f64>().unwrap(), sample.elevation_m);
        assert_eq!(cols[5].parse::<f64>().unwrap(), sample.slope_deg);
        assert_eq!(cols[6].parse::<f64>().unwrap(), sample.aspect_deg);
        assert_eq!(cols[7].parse::<f64>().unwrap(), sample.grade_pct);
    }

    // JSON metadata validation.
    let json_text = std::str::from_utf8(&json_bytes).expect("JSON utf-8");
    let parsed = parse_json(json_text).expect("valid RFC-8259 JSON metadata");
    assert_eq!(
        parsed.get("schema").and_then(|v| v.as_str()),
        Some(GEO_TERRAIN_SCHEMA)
    );
    assert_eq!(
        parsed.get("asset_name").and_then(|v| v.as_str()),
        Some(report.asset_name.as_str())
    );
    assert_eq!(
        parsed
            .get("mesh")
            .and_then(|m| m.get("vertex_count"))
            .and_then(|v| v.as_usize()),
        Some(report.mesh.vertex_count)
    );
    assert_eq!(
        parsed
            .get("mesh")
            .and_then(|m| m.get("triangle_count"))
            .and_then(|v| v.as_usize()),
        Some(report.mesh.triangle_count)
    );
    assert_eq!(
        parsed
            .get("mesh")
            .and_then(|m| m.get("is_manifold"))
            .and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(
        parsed
            .get("artifacts")
            .and_then(|a| a.get("mesh_sha256"))
            .and_then(|v| v.as_str()),
        Some(art.mesh_sha256.as_str())
    );
    assert_eq!(
        parsed
            .get("artifacts")
            .and_then(|a| a.get("png_sha256"))
            .and_then(|v| v.as_str()),
        Some(art.png_sha256.as_str())
    );
    assert_eq!(
        parsed
            .get("artifacts")
            .and_then(|a| a.get("csv_sha256"))
            .and_then(|v| v.as_str()),
        Some(art.csv_sha256.as_str())
    );
}

#[test]
fn happy_path_procedural_alpine_builds_manifold_mesh_relief_png_csv_json_and_asset_dag() {
    let tmp = TempDir::new("alpine");
    let spec = GeoTerrainSpec::procedural_alpine("alpine_ridge_01", 33, 25);
    let mut db = AssetDb::new();

    let report = run_geo_terrain_bridge(&spec, tmp.path(), &mut db).expect("bridge succeeds");

    assert_eq!(report.schema, GEO_TERRAIN_SCHEMA);
    assert_eq!(report.asset_name, "alpine_ridge_01");
    assert_eq!(report.crs_code.as_deref(), Some(DEFAULT_CRS));
    assert_eq!((report.ncols, report.nrows), (33, 25));
    assert_eq!(report.cellsize_m, 30.0);
    assert_eq!(
        (report.preview_width, report.preview_height),
        (DEFAULT_PREVIEW_SIZE, DEFAULT_PREVIEW_SIZE)
    );

    // Manifold grid mesh counts and Euler characteristic.
    assert_eq!(report.mesh.vertex_count, 33 * 25);
    assert_eq!(report.mesh.triangle_count, 2 * 32 * 24);
    assert_eq!(report.mesh.boundary_edge_count, 2 * 32 + 2 * 24);
    assert_eq!(report.mesh.euler_characteristic, 1);
    assert!(report.mesh.is_manifold);
    assert!((report.mesh.aabb.min[0] - 0.0).abs() < 1e-12);
    assert!((report.mesh.aabb.max[0] - 32.0 * 30.0).abs() < 1e-9);
    assert!((report.mesh.aabb.min[1] - 0.0).abs() < 1e-12);
    assert!((report.mesh.aabb.max[1] - 24.0 * 30.0).abs() < 1e-9);
    assert!((report.mesh.aabb.min[2] - report.elevation_stats.min_m).abs() < 1e-9);
    assert!((report.mesh.aabb.max[2] - report.elevation_stats.max_m).abs() < 1e-9);

    // Elevation & slope invariants on varied alpine terrain.
    assert!(report.elevation_stats.relief_m > 300.0);
    assert!(report.elevation_stats.std_dev_m > 0.0);
    assert!(report.elevation_stats.min_m < report.elevation_stats.mean_m);
    assert!(report.elevation_stats.mean_m < report.elevation_stats.max_m);
    assert!(report.slope_hillshade.max_slope_deg > 5.0);
    assert!(
        report.slope_hillshade.min_hillshade >= 0.0 && report.slope_hillshade.max_hillshade <= 1.0
    );
    assert!(report.slope_hillshade.max_hillshade > report.slope_hillshade.min_hillshade);

    // Default diagonal transect spans SW to NE cell centers.
    let expected_diag = (32.0_f64 * 30.0).hypot(24.0 * 30.0);
    assert!((report.transect.total_distance_m - expected_diag).abs() < 1e-6);
    assert_eq!(report.transect.samples.len(), 33);
    assert_eq!(report.transect.samples[0].distance_m, 0.0);
    assert!((report.transect.samples.last().unwrap().distance_m - expected_diag).abs() < 1e-6);
    assert_eq!(db.asset_count(), 5);

    assert_all_artifacts_consistent(&report, &db, true);
}

#[test]
fn deterministic_outputs_and_idempotent_asset_db_re_registration() {
    let dir_a = TempDir::new("det_a");
    let dir_b = TempDir::new("det_b");
    let spec = GeoTerrainSpec {
        asset_name: "volcano_det".to_owned(),
        crs: DEFAULT_CRS.to_owned(),
        source: TerrainDemSource::Procedural {
            ncols: 21,
            nrows: 21,
            xllcorner: 500_000.0,
            yllcorner: 4_500_000.0,
            cellsize_m: 25.0,
            profile: TerrainProfile::VolcanicCaldera {
                base_elevation_m: 800.0,
                peak_height_m: 1_100.0,
                crater_depth_m: 380.0,
            },
        },
        vertical_exaggeration: 1.5,
        hillshade: HillshadeParams {
            azimuth_deg: 295.0,
            altitude_deg: 38.0,
            z_factor: 1.25,
        },
        transect: Some(TransectSpec {
            coord_space: TransectCoordSpace::Normalized,
            waypoints: vec![
                TransectWaypoint {
                    label: "west_foot".to_owned(),
                    x: 0.05,
                    y: 0.50,
                },
                TransectWaypoint {
                    label: "crater_center".to_owned(),
                    x: 0.50,
                    y: 0.50,
                },
                TransectWaypoint {
                    label: "east_foot".to_owned(),
                    x: 0.95,
                    y: 0.50,
                },
            ],
            sample_count: 41,
            sightline_clearance_m: 1.5,
        }),
        preview_width: 128,
        preview_height: 128,
        draw_transect_overlay: false,
    };

    let mut db_a = AssetDb::new();
    let mut db_b = AssetDb::new();

    let rep_a = run_geo_terrain_bridge(&spec, dir_a.path(), &mut db_a).expect("run A");
    let rep_b = run_geo_terrain_bridge(&spec, dir_b.path(), &mut db_b).expect("run B");

    // Vertical exaggeration scales mesh Z AABB by 1.5x without altering raw elevation stats.
    assert!((rep_a.mesh.aabb.min[2] - 1.5 * rep_a.elevation_stats.min_m).abs() < 1e-9);
    assert!((rep_a.mesh.aabb.max[2] - 1.5 * rep_a.elevation_stats.max_m).abs() < 1e-9);

    // Byte-for-byte determinism across independent runs and output directories.
    assert_eq!(rep_a.artifacts.dem_sha256, rep_b.artifacts.dem_sha256);
    assert_eq!(rep_a.artifacts.mesh_sha256, rep_b.artifacts.mesh_sha256);
    assert_eq!(rep_a.artifacts.png_sha256, rep_b.artifacts.png_sha256);
    assert_eq!(rep_a.artifacts.csv_sha256, rep_b.artifacts.csv_sha256);
    assert_eq!(
        rep_a.artifacts.metadata_sha256,
        rep_b.artifacts.metadata_sha256
    );
    assert_eq!(rep_a.mesh.mesh_kernel_sha256, rep_b.mesh.mesh_kernel_sha256);

    assert_eq!(
        fs::read(&rep_a.artifacts.mesh_path).unwrap(),
        fs::read(&rep_b.artifacts.mesh_path).unwrap()
    );
    assert_eq!(
        fs::read(&rep_a.artifacts.png_path).unwrap(),
        fs::read(&rep_b.artifacts.png_path).unwrap()
    );
    assert_eq!(
        fs::read(&rep_a.artifacts.csv_path).unwrap(),
        fs::read(&rep_b.artifacts.csv_path).unwrap()
    );
    assert_eq!(
        fs::read(&rep_a.artifacts.metadata_path).unwrap(),
        fs::read(&rep_b.artifacts.metadata_path).unwrap()
    );

    // Idempotent re-run into the same AssetDb preserves AssetIds and version == 1.
    let rep_a2 = run_geo_terrain_bridge(&spec, dir_a.path(), &mut db_a).expect("re-run A");
    assert_eq!(rep_a2.artifacts.dem_asset_id, rep_a.artifacts.dem_asset_id);
    assert_eq!(
        rep_a2.artifacts.mesh_asset_id,
        rep_a.artifacts.mesh_asset_id
    );
    assert_eq!(rep_a2.artifacts.png_asset_id, rep_a.artifacts.png_asset_id);
    assert_eq!(rep_a2.artifacts.csv_asset_id, rep_a.artifacts.csv_asset_id);
    assert_eq!(
        rep_a2.artifacts.metadata_asset_id,
        rep_a.artifacts.metadata_asset_id
    );
    for uri in [
        &rep_a.artifacts.dem_uri,
        &rep_a.artifacts.mesh_uri,
        &rep_a.artifacts.png_uri,
        &rep_a.artifacts.csv_uri,
        &rep_a.artifacts.metadata_uri,
    ] {
        assert_eq!(
            db_a.get_by_uri(uri).unwrap().version,
            1,
            "{uri} bumped version"
        );
    }

    assert_all_artifacts_consistent(&rep_a, &db_a, true);
}

#[test]
fn elevation_slope_hillshade_and_line_of_sight_mathematical_invariants() {
    // 1. Flat horizontal plane: zero slope everywhere, exact hillshade = sin(altitude).
    {
        let tmp = TempDir::new("flat_plane");
        let alt_deg = 30.0;
        let spec = GeoTerrainSpec {
            asset_name: "flat_datum".to_owned(),
            crs: DEFAULT_CRS.to_owned(),
            source: TerrainDemSource::Procedural {
                ncols: 9,
                nrows: 9,
                xllcorner: 1_000.0,
                yllcorner: 2_000.0,
                cellsize_m: 10.0,
                profile: TerrainProfile::InclinedPlane {
                    base_elevation_m: 500.0,
                    slope_x: 0.0,
                    slope_y: 0.0,
                },
            },
            vertical_exaggeration: 1.0,
            hillshade: HillshadeParams {
                azimuth_deg: 315.0,
                altitude_deg: alt_deg,
                z_factor: 1.0,
            },
            transect: None,
            preview_width: 64,
            preview_height: 64,
            draw_transect_overlay: false,
        };
        let mut db = AssetDb::new();
        let report = run_geo_terrain_bridge(&spec, tmp.path(), &mut db).expect("flat plane");
        assert_eq!(report.elevation_stats.min_m, 500.0);
        assert_eq!(report.elevation_stats.max_m, 500.0);
        assert_eq!(report.elevation_stats.mean_m, 500.0);
        assert_eq!(report.elevation_stats.relief_m, 0.0);
        assert_eq!(report.elevation_stats.std_dev_m, 0.0);
        assert_eq!(report.slope_hillshade.min_slope_deg, 0.0);
        assert_eq!(report.slope_hillshade.max_slope_deg, 0.0);
        assert_eq!(report.slope_hillshade.mean_slope_deg, 0.0);
        let expected_hs = alt_deg.to_radians().sin();
        assert!((report.slope_hillshade.min_hillshade - expected_hs).abs() < 1e-12);
        assert!((report.slope_hillshade.max_hillshade - expected_hs).abs() < 1e-12);
        assert!(report.transect.line_of_sight.visible);
        assert_eq!(report.transect.elevation_gain_m, 0.0);
        assert_eq!(report.transect.elevation_loss_m, 0.0);
        assert_all_artifacts_consistent(&report, &db, false);
    }

    // 2. Inclined plane z = 100 + 0.3*dx + 0.4*dy => exact slope atan(0.5) everywhere.
    {
        let tmp = TempDir::new("inclined_plane");
        let slope_x: f64 = 0.3;
        let slope_y: f64 = 0.4;
        let expected_slope_deg = slope_x.hypot(slope_y).atan().to_degrees();
        let spec = GeoTerrainSpec {
            asset_name: "inclined_ramp".to_owned(),
            crs: DEFAULT_CRS.to_owned(),
            source: TerrainDemSource::Procedural {
                ncols: 13,
                nrows: 11,
                xllcorner: 2_000.0,
                yllcorner: 3_000.0,
                cellsize_m: 10.0,
                profile: TerrainProfile::InclinedPlane {
                    base_elevation_m: 100.0,
                    slope_x,
                    slope_y,
                },
            },
            vertical_exaggeration: 1.0,
            hillshade: HillshadeParams::default(),
            transect: Some(TransectSpec {
                coord_space: TransectCoordSpace::Normalized,
                waypoints: vec![
                    TransectWaypoint {
                        label: "low_sw".to_owned(),
                        x: 0.0,
                        y: 0.0,
                    },
                    TransectWaypoint {
                        label: "high_ne".to_owned(),
                        x: 1.0,
                        y: 1.0,
                    },
                ],
                sample_count: 17,
                sightline_clearance_m: 0.5,
            }),
            preview_width: 64,
            preview_height: 64,
            draw_transect_overlay: true,
        };
        let mut db = AssetDb::new();
        let report = run_geo_terrain_bridge(&spec, tmp.path(), &mut db).expect("inclined plane");

        assert!(
            (report.slope_hillshade.min_slope_deg - expected_slope_deg).abs() < 1e-10,
            "min_slope={} expected={expected_slope_deg}",
            report.slope_hillshade.min_slope_deg
        );
        assert!(
            (report.slope_hillshade.max_slope_deg - expected_slope_deg).abs() < 1e-10,
            "max_slope={} expected={expected_slope_deg}",
            report.slope_hillshade.max_slope_deg
        );
        assert!((report.slope_hillshade.mean_slope_deg - expected_slope_deg).abs() < 1e-10);

        // Exact elevation rise from SW cell center (0,0) to NE cell center (120m, 100m):
        // dz = 0.3 * 120 + 0.4 * 100 = 36 + 40 = 76 m.
        let expected_rise = 0.3 * 120.0 + 0.4 * 100.0;
        assert!((report.elevation_stats.min_m - 100.0).abs() < 1e-10);
        assert!((report.elevation_stats.max_m - (100.0 + expected_rise)).abs() < 1e-10);
        assert!((report.transect.elevation_gain_m - expected_rise).abs() < 1e-9);
        assert!(report.transect.elevation_loss_m.abs() < 1e-12);
        assert!(report.transect.line_of_sight.visible);

        // Every transect sample matches analytic plane elevation and constant grade.
        let x0 = 2_000.0 + 5.0;
        let y0 = 3_000.0 + 5.0;
        let expected_grade_pct = 100.0 * expected_rise / 120.0_f64.hypot(100.0);
        for s in &report.transect.samples {
            let z_analytic = 100.0 + slope_x * (s.x - x0) + slope_y * (s.y - y0);
            assert!(
                (s.elevation_m - z_analytic).abs() < 1e-9,
                "sample {}: elev={} analytic={z_analytic}",
                s.sample_index,
                s.elevation_m
            );
            assert!((s.slope_deg - expected_slope_deg).abs() < 1e-6);
            if s.sample_index > 0 {
                assert!(
                    (s.grade_pct - expected_grade_pct).abs() < 1e-6,
                    "sample {}: grade={} expected={expected_grade_pct}",
                    s.sample_index,
                    s.grade_pct
                );
            }
        }
    }

    // 3. Explicit grid with a central barrier ridge: low clearance is obstructed, high clearance is visible.
    {
        let ncols = 11;
        let nrows = 5;
        let mut elevs = Vec::with_capacity(ncols * nrows);
        for _row in 0..nrows {
            for col in 0..ncols {
                let z = if col == 5 { 200.0 } else { 100.0 };
                elevs.push(z);
            }
        }
        let make_spec = |name: &str, clearance_m: f64| GeoTerrainSpec {
            asset_name: name.to_owned(),
            crs: DEFAULT_CRS.to_owned(),
            source: TerrainDemSource::ExplicitGrid {
                ncols,
                nrows,
                xllcorner: 0.0,
                yllcorner: 0.0,
                cellsize_m: 10.0,
                elevations_m: elevs.clone(),
            },
            vertical_exaggeration: 1.0,
            hillshade: HillshadeParams::default(),
            transect: Some(TransectSpec {
                coord_space: TransectCoordSpace::Normalized,
                waypoints: vec![
                    TransectWaypoint {
                        label: "west_obs".to_owned(),
                        x: 0.0,
                        y: 0.5,
                    },
                    TransectWaypoint {
                        label: "east_tgt".to_owned(),
                        x: 1.0,
                        y: 0.5,
                    },
                ],
                sample_count: 21,
                sightline_clearance_m: clearance_m,
            }),
            preview_width: 64,
            preview_height: 32,
            draw_transect_overlay: true,
        };

        let tmp = TempDir::new("ridge_los");
        let mut db = AssetDb::new();
        let blocked = run_geo_terrain_bridge(&make_spec("ridge_low", 5.0), tmp.path(), &mut db)
            .expect("blocked ridge");
        assert!(!blocked.transect.line_of_sight.visible);
        assert!(blocked.transect.line_of_sight.first_obstruction_t.is_some());
        assert!(
            blocked.transect.line_of_sight.max_obstruction_m > 90.0,
            "expected ~95m obstruction, got {}",
            blocked.transect.line_of_sight.max_obstruction_m
        );
        assert!(blocked.transect.elevation_gain_m > 95.0);
        assert!(blocked.transect.elevation_loss_m > 95.0);

        let cleared = run_geo_terrain_bridge(&make_spec("ridge_high", 120.0), tmp.path(), &mut db)
            .expect("cleared ridge");
        assert!(cleared.transect.line_of_sight.visible);
        assert_eq!(cleared.transect.line_of_sight.first_obstruction_t, None);
        assert_eq!(cleared.transect.line_of_sight.max_obstruction_m, 0.0);
    }
}

#[test]
fn real_geotiff_dem_ingestion_with_crs_transect() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let tif_path =
        manifest_dir.join("../../domains/geo/gis-core/test_data/mt_rainier_patch_utm10n.tif");
    assert!(
        tif_path.is_file(),
        "expected Mt. Rainier GeoTIFF fixture at {}",
        tif_path.display()
    );
    let tif_canonical = fs::canonicalize(&tif_path).expect("canonicalize fixture");

    let tmp = TempDir::new("mt_rainier");
    let spec = GeoTerrainSpec {
        asset_name: "mt_rainier_patch".to_owned(),
        crs: DEFAULT_CRS.to_owned(),
        source: TerrainDemSource::GeoTiffPath(tif_canonical),
        vertical_exaggeration: 1.0,
        hillshade: HillshadeParams::default(),
        transect: Some(TransectSpec {
            coord_space: TransectCoordSpace::Crs,
            waypoints: vec![
                TransectWaypoint {
                    label: "base_camp".to_owned(),
                    x: 595_800.0,
                    y: 5_181_250.0,
                },
                TransectWaypoint {
                    label: "mid_ridge".to_owned(),
                    x: 596_550.0,
                    y: 5_182_000.0,
                },
                TransectWaypoint {
                    label: "upper_saddle".to_owned(),
                    x: 597_350.0,
                    y: 5_182_800.0,
                },
            ],
            sample_count: 51,
            sightline_clearance_m: 3.0,
        }),
        preview_width: 192,
        preview_height: 192,
        draw_transect_overlay: true,
    };

    let mut db = AssetDb::new();
    let report = run_geo_terrain_bridge(&spec, tmp.path(), &mut db).expect("GeoTIFF bridge");

    assert_eq!((report.ncols, report.nrows), (65, 65));
    assert_eq!(report.crs_code.as_deref(), Some("EPSG:32610"));
    assert!((report.cellsize_m - 30.0).abs() < 1e-9);
    assert!(report.elevation_stats.min_m > 1_300.0 && report.elevation_stats.max_m < 2_200.0);
    assert_eq!(report.mesh.vertex_count, 65 * 65);
    assert_eq!(report.mesh.triangle_count, 2 * 64 * 64);
    assert!(report.mesh.is_manifold);
    assert_eq!(report.transect.samples.len(), 51);
    assert_eq!(
        report.transect.waypoint_labels,
        vec!["base_camp", "mid_ridge", "upper_saddle"]
    );
    assert!(report.transect.total_distance_m > 2_000.0);

    assert_all_artifacts_consistent(&report, &db, true);
}

#[test]
fn fail_closed_validation_rejects_bad_inputs_with_zero_side_effects() {
    let tmp = TempDir::new("fail_closed");
    let out_dir = tmp.path().join("must_not_be_created");
    let mut db = AssetDb::new();

    let assert_rejected = |label: &str,
                           spec: &GeoTerrainSpec,
                           dir: &Path,
                           db: &mut AssetDb,
                           check: &dyn Fn(&GeoTerrainError) -> bool| {
        let err = run_geo_terrain_bridge(spec, dir, db)
            .expect_err(&format!("{label}: expected fail-closed error"));
        assert!(
            check(&err),
            "{label}: unexpected error variant/message: {err:?} ({err})"
        );
        assert!(!err.to_string().is_empty(), "{label}: empty Display");
    };

    // 1. Unsafe asset names (traversal, separators, dots, control chars, reserved Windows names).
    let long_name = "a".repeat(65);
    for bad_name in [
        "",
        long_name.as_str(),
        "../escape",
        "/etc/passwd",
        "C:\\temp\\escape",
        "dir/sub",
        "dir\\sub",
        ".hidden",
        "-leading_dash",
        "has space",
        "has.dot",
        "bad\0null",
        "CON",
        "nul",
    ] {
        let mut s = GeoTerrainSpec::procedural_alpine(bad_name, 4, 4);
        s.asset_name = bad_name.to_owned();
        assert_rejected(
            &format!("asset_name={bad_name:?}"),
            &s,
            &out_dir,
            &mut db,
            &|e| matches!(e, GeoTerrainError::InvalidAssetName(_)),
        );
    }

    // 2. Grid dimension bounds & mismatched elevation count.
    for (ncols, nrows) in [
        (0, 4),
        (1, 4),
        (4, MIN_GRID_DIM - 1),
        (MAX_GRID_DIM + 1, 4),
        (4, MAX_GRID_DIM + 1),
    ] {
        let s = GeoTerrainSpec::procedural_alpine("bad_dims", ncols, nrows);
        assert_rejected(
            &format!("dims {ncols}x{nrows}"),
            &s,
            &out_dir,
            &mut db,
            &|e| matches!(e, GeoTerrainError::InvalidGrid(_)),
        );
    }
    {
        let mut s = GeoTerrainSpec::procedural_alpine("bad_len", 4, 4);
        s.source = TerrainDemSource::ExplicitGrid {
            ncols: 4,
            nrows: 4,
            xllcorner: 0.0,
            yllcorner: 0.0,
            cellsize_m: 10.0,
            elevations_m: vec![10.0; 15],
        };
        assert_rejected("mismatched elevations len", &s, &out_dir, &mut db, &|e| {
            matches!(e, GeoTerrainError::InvalidGrid(_))
        });
    }

    // 3. Non-finite & out-of-bounds elevations.
    for bad_z in [
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        MAX_ABS_ELEVATION_M + 1.0,
        -(MAX_ABS_ELEVATION_M + 1.0),
    ] {
        let mut s = GeoTerrainSpec::procedural_alpine("bad_elev", 3, 3);
        let mut elevs = vec![100.0; 9];
        elevs[4] = bad_z;
        s.source = TerrainDemSource::ExplicitGrid {
            ncols: 3,
            nrows: 3,
            xllcorner: 0.0,
            yllcorner: 0.0,
            cellsize_m: 10.0,
            elevations_m: elevs,
        };
        assert_rejected(&format!("elev={bad_z}"), &s, &out_dir, &mut db, &|e| {
            matches!(e, GeoTerrainError::InvalidElevation(_))
        });
    }

    // 4. Invalid spacing and vertical exaggeration.
    for bad_cell in [
        0.0,
        -5.0,
        f64::NAN,
        f64::INFINITY,
        MIN_CELL_SIZE_M * 0.1,
        MAX_CELL_SIZE_M * 2.0,
    ] {
        let mut s = GeoTerrainSpec::procedural_alpine("bad_cell", 4, 4);
        s.source = TerrainDemSource::ExplicitGrid {
            ncols: 4,
            nrows: 4,
            xllcorner: 0.0,
            yllcorner: 0.0,
            cellsize_m: bad_cell,
            elevations_m: vec![100.0; 16],
        };
        assert_rejected(
            &format!("cellsize={bad_cell}"),
            &s,
            &out_dir,
            &mut db,
            &|e| matches!(e, GeoTerrainError::InvalidSpacing(_)),
        );
    }
    for bad_z_scale in [0.0, -1.0, f64::NAN, MAX_VERTICAL_EXAGGERATION + 0.1] {
        let mut s = GeoTerrainSpec::procedural_alpine("bad_zscale", 4, 4);
        s.vertical_exaggeration = bad_z_scale;
        assert_rejected(
            &format!("z_scale={bad_z_scale}"),
            &s,
            &out_dir,
            &mut db,
            &|e| matches!(e, GeoTerrainError::InvalidSpacing(_)),
        );
    }

    // 5. Invalid CRS.
    for bad_crs in ["", "   ", "EPSG:32610\n", "NOT_A_VALID_CRS_999999"] {
        let mut s = GeoTerrainSpec::procedural_alpine("bad_crs", 4, 4);
        s.crs = bad_crs.to_owned();
        assert_rejected(&format!("crs={bad_crs:?}"), &s, &out_dir, &mut db, &|e| {
            matches!(e, GeoTerrainError::InvalidCrs(_))
        });
    }

    // 6. Invalid hillshade parameters.
    for bad_hs in [
        HillshadeParams {
            azimuth_deg: f64::NAN,
            altitude_deg: 45.0,
            z_factor: 1.0,
        },
        HillshadeParams {
            azimuth_deg: 315.0,
            altitude_deg: 95.0,
            z_factor: 1.0,
        },
        HillshadeParams {
            azimuth_deg: 315.0,
            altitude_deg: 45.0,
            z_factor: 0.0,
        },
        HillshadeParams {
            azimuth_deg: 315.0,
            altitude_deg: 45.0,
            z_factor: MAX_VERTICAL_EXAGGERATION + 1.0,
        },
    ] {
        let mut s = GeoTerrainSpec::procedural_alpine("bad_hs", 4, 4);
        s.hillshade = bad_hs;
        assert_rejected("bad hillshade", &s, &out_dir, &mut db, &|e| {
            matches!(e, GeoTerrainError::InvalidHillshade(_))
        });
    }

    // 7. Invalid preview dimensions.
    for (w, h) in [
        (0, 64),
        (MIN_PREVIEW_DIM - 1, 64),
        (64, MAX_PREVIEW_DIM + 1),
    ] {
        let mut s = GeoTerrainSpec::procedural_alpine("bad_preview", 4, 4);
        s.preview_width = w;
        s.preview_height = h;
        assert_rejected(&format!("preview {w}x{h}"), &s, &out_dir, &mut db, &|e| {
            matches!(e, GeoTerrainError::InvalidPreview(_))
        });
    }

    // 8. Invalid transects.
    let bad_transects = vec![
        (
            "single waypoint",
            TransectSpec {
                coord_space: TransectCoordSpace::Normalized,
                waypoints: vec![TransectWaypoint {
                    label: "only_one".to_owned(),
                    x: 0.5,
                    y: 0.5,
                }],
                sample_count: 10,
                sightline_clearance_m: 1.0,
            },
        ),
        (
            "duplicate labels",
            TransectSpec {
                coord_space: TransectCoordSpace::Normalized,
                waypoints: vec![
                    TransectWaypoint {
                        label: "dup".to_owned(),
                        x: 0.0,
                        y: 0.0,
                    },
                    TransectWaypoint {
                        label: "dup".to_owned(),
                        x: 1.0,
                        y: 1.0,
                    },
                ],
                sample_count: 10,
                sightline_clearance_m: 1.0,
            },
        ),
        (
            "normalized out of bounds",
            TransectSpec {
                coord_space: TransectCoordSpace::Normalized,
                waypoints: vec![
                    TransectWaypoint {
                        label: "a".to_owned(),
                        x: -0.1,
                        y: 0.0,
                    },
                    TransectWaypoint {
                        label: "b".to_owned(),
                        x: 1.0,
                        y: 1.0,
                    },
                ],
                sample_count: 10,
                sightline_clearance_m: 1.0,
            },
        ),
        (
            "crs out of bounds",
            TransectSpec {
                coord_space: TransectCoordSpace::Crs,
                waypoints: vec![
                    TransectWaypoint {
                        label: "a".to_owned(),
                        x: 0.0,
                        y: 0.0,
                    },
                    TransectWaypoint {
                        label: "b".to_owned(),
                        x: 100.0,
                        y: 100.0,
                    },
                ],
                sample_count: 10,
                sightline_clearance_m: 1.0,
            },
        ),
        (
            "zero-length degenerate transect",
            TransectSpec {
                coord_space: TransectCoordSpace::Normalized,
                waypoints: vec![
                    TransectWaypoint {
                        label: "a".to_owned(),
                        x: 0.5,
                        y: 0.5,
                    },
                    TransectWaypoint {
                        label: "b".to_owned(),
                        x: 0.5,
                        y: 0.5,
                    },
                ],
                sample_count: 10,
                sightline_clearance_m: 1.0,
            },
        ),
        (
            "sample_count too small",
            TransectSpec {
                coord_space: TransectCoordSpace::Normalized,
                waypoints: vec![
                    TransectWaypoint {
                        label: "a".to_owned(),
                        x: 0.0,
                        y: 0.0,
                    },
                    TransectWaypoint {
                        label: "b".to_owned(),
                        x: 1.0,
                        y: 1.0,
                    },
                ],
                sample_count: 1,
                sightline_clearance_m: 1.0,
            },
        ),
        (
            "sample_count too large",
            TransectSpec {
                coord_space: TransectCoordSpace::Normalized,
                waypoints: vec![
                    TransectWaypoint {
                        label: "a".to_owned(),
                        x: 0.0,
                        y: 0.0,
                    },
                    TransectWaypoint {
                        label: "b".to_owned(),
                        x: 1.0,
                        y: 1.0,
                    },
                ],
                sample_count: MAX_TRANSECT_SAMPLES + 1,
                sightline_clearance_m: 1.0,
            },
        ),
        (
            "negative clearance",
            TransectSpec {
                coord_space: TransectCoordSpace::Normalized,
                waypoints: vec![
                    TransectWaypoint {
                        label: "a".to_owned(),
                        x: 0.0,
                        y: 0.0,
                    },
                    TransectWaypoint {
                        label: "b".to_owned(),
                        x: 1.0,
                        y: 1.0,
                    },
                ],
                sample_count: 10,
                sightline_clearance_m: -1.0,
            },
        ),
        (
            "excessive clearance",
            TransectSpec {
                coord_space: TransectCoordSpace::Normalized,
                waypoints: vec![
                    TransectWaypoint {
                        label: "a".to_owned(),
                        x: 0.0,
                        y: 0.0,
                    },
                    TransectWaypoint {
                        label: "b".to_owned(),
                        x: 1.0,
                        y: 1.0,
                    },
                ],
                sample_count: 10,
                sightline_clearance_m: MAX_SIGHTLINE_CLEARANCE_M + 1.0,
            },
        ),
    ];
    for (label, tr) in bad_transects {
        let mut s = GeoTerrainSpec::procedural_alpine("bad_transect", 5, 5);
        s.transect = Some(tr);
        assert_rejected(label, &s, &out_dir, &mut db, &|e| {
            matches!(e, GeoTerrainError::InvalidTransect(_))
        });
    }

    // 9. Invalid output directory (empty, traversal, existing regular file).
    let valid_spec = GeoTerrainSpec::procedural_alpine("valid_name", 4, 4);
    assert_rejected("empty out_dir", &valid_spec, Path::new(""), &mut db, &|e| {
        matches!(e, GeoTerrainError::InvalidOutputDir(_))
    });
    assert_rejected(
        "traversal out_dir",
        &valid_spec,
        &tmp.path().join("../escape"),
        &mut db,
        &|e| matches!(e, GeoTerrainError::InvalidOutputDir(_)),
    );
    fs::create_dir_all(tmp.path()).expect("create tmp root");
    let blocker_file = tmp.path().join("blocker_file");
    fs::write(&blocker_file, b"not a directory").expect("write blocker");
    assert_rejected(
        "file as out_dir",
        &valid_spec,
        &blocker_file,
        &mut db,
        &|e| matches!(e, GeoTerrainError::InvalidOutputDir(_)),
    );

    // 10. Unsafe GeoTIFF paths (traversal, control chars) and GeoTIFF containing NODATA must fail closed.
    for bad_tif in [
        PathBuf::from("../escape.tif"),
        PathBuf::from("bad\npath.tif"),
    ] {
        let mut s = GeoTerrainSpec::procedural_alpine("bad_tif_path", 4, 4);
        s.source = TerrainDemSource::GeoTiffPath(bad_tif);
        assert_rejected("unsafe GeoTIFF path", &s, &out_dir, &mut db, &|e| {
            matches!(e, GeoTerrainError::Io(_))
        });
    }

    let nodata_tif = tmp.path().join("nodata_dem.tif");
    let mut nodata_cells = vec![250.0; 16];
    nodata_cells[5] = -9999.0;
    let nodata_dem = DemGrid {
        ncols: 4,
        nrows: 4,
        xllcorner: 500_000.0,
        yllcorner: 4_500_000.0,
        cellsize: 10.0,
        nodata: -9999.0,
        data: nodata_cells,
    };
    GeoRaster::from_dem_grid(&nodata_dem, DEFAULT_CRS)
        .expect("build nodata GeoRaster")
        .write_geotiff(&nodata_tif)
        .expect("write nodata GeoTIFF");

    let mut nodata_spec = GeoTerrainSpec::procedural_alpine("nodata_test", 4, 4);
    nodata_spec.source = TerrainDemSource::GeoTiffPath(nodata_tif);
    assert_rejected("nodata GeoTIFF", &nodata_spec, &out_dir, &mut db, &|e| {
        matches!(e, GeoTerrainError::InvalidElevation(_))
    });

    // Zero side effects: `out_dir` was never created and `AssetDb` remains completely empty.
    assert!(!out_dir.exists(), "failed runs must not create out_dir");
    assert_eq!(db.asset_count(), 0, "failed runs must not populate AssetDb");
}

#[test]
fn rejects_geographic_and_non_metric_crs_dems_fail_closed() {
    let tmp = TempDir::new("geographic_crs");
    let fixture_dir = tmp.path().join("fixtures");
    fs::create_dir_all(&fixture_dir).expect("create fixture dir");
    let out_dir = tmp.path().join("must_not_be_created");
    let mut db = AssetDb::new();

    // 1. Geographic CRS GeoTIFFs (both coarse 0.01 deg that would pass numeric cellsize
    // bounds and 1-arc-second 1/3600 deg) must fail up front with InvalidCrs.
    for (tag, cellsize_deg) in [("coarse_deg", 0.01_f64), ("one_arcsec", 1.0_f64 / 3600.0)] {
        let tif_path = fixture_dir.join(format!("wgs84_{tag}.tif"));
        let dem = DemGrid {
            ncols: 5,
            nrows: 5,
            xllcorner: -122.0,
            yllcorner: 46.5,
            cellsize: cellsize_deg,
            nodata: -9999.0,
            data: vec![1_200.0; 25],
        };
        GeoRaster::from_dem_grid(&dem, "EPSG:4326")
            .expect("build geographic GeoRaster")
            .write_geotiff(&tif_path)
            .expect("write geographic GeoTIFF");

        let mut spec = GeoTerrainSpec::procedural_alpine(format!("geo_tif_{tag}"), 5, 5);
        spec.source = TerrainDemSource::GeoTiffPath(tif_path);
        let err = run_geo_terrain_bridge(&spec, &out_dir, &mut db)
            .expect_err("geographic CRS GeoTIFF must be rejected");
        assert!(
            matches!(err, GeoTerrainError::InvalidCrs(_)),
            "{tag}: expected InvalidCrs, got {err:?} ({err})"
        );
        let msg = err.to_string().to_ascii_lowercase();
        assert!(
            msg.contains("geographic") || msg.contains("degree"),
            "{tag}: error message should explain geographic/degree rejection: {err}"
        );
    }

    // 2. ExplicitGrid and Procedural DEMs with geographic CRS definitions must fail closed.
    for geo_crs in [
        "EPSG:4326",
        "EPSG:4269",
        "+proj=longlat +datum=WGS84 +no_defs",
    ] {
        let mut proc_spec = GeoTerrainSpec::procedural_alpine("geo_proc", 4, 4);
        proc_spec.crs = geo_crs.to_owned();
        let err = run_geo_terrain_bridge(&proc_spec, &out_dir, &mut db)
            .expect_err("procedural geographic CRS must be rejected");
        assert!(
            matches!(err, GeoTerrainError::InvalidCrs(_)),
            "procedural {geo_crs}: expected InvalidCrs, got {err:?}"
        );

        let mut grid_spec = GeoTerrainSpec::procedural_alpine("geo_grid", 4, 4);
        grid_spec.crs = geo_crs.to_owned();
        grid_spec.source = TerrainDemSource::ExplicitGrid {
            ncols: 4,
            nrows: 4,
            xllcorner: -122.0,
            yllcorner: 46.5,
            cellsize_m: 1.0 / 3600.0,
            elevations_m: vec![500.0; 16],
        };
        let err = run_geo_terrain_bridge(&grid_spec, &out_dir, &mut db)
            .expect_err("explicit grid geographic CRS must be rejected");
        assert!(
            matches!(err, GeoTerrainError::InvalidCrs(_)),
            "explicit {geo_crs}: expected InvalidCrs, got {err:?}"
        );
    }

    // 3. Non-metric projected CRS (feet) and geocentric CRS must also fail closed.
    for non_metric_crs in [
        "+proj=utm +zone=10 +datum=WGS84 +units=ft +no_defs",
        "EPSG:4978",
    ] {
        let mut spec = GeoTerrainSpec::procedural_alpine("non_metric", 4, 4);
        spec.crs = non_metric_crs.to_owned();
        let err = run_geo_terrain_bridge(&spec, &out_dir, &mut db)
            .expect_err("non-metric/non-planar CRS must be rejected");
        assert!(
            matches!(err, GeoTerrainError::InvalidCrs(_)),
            "{non_metric_crs}: expected InvalidCrs, got {err:?}"
        );
    }

    assert!(
        !out_dir.exists(),
        "rejected CRS runs must not create out_dir"
    );
    assert_eq!(
        db.asset_count(),
        0,
        "rejected CRS runs must not touch AssetDb"
    );
}

#[cfg(unix)]
#[test]
fn rejects_symlinked_out_dir_parents_and_artifact_targets_without_external_writes() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new("symlink_escape");
    let root = tmp.path();
    let outside_dir = root.join("outside_sandbox");
    fs::create_dir_all(&outside_dir).expect("create outside dir");

    let spec = GeoTerrainSpec::procedural_alpine("symlink_guard", 5, 5);
    let mut db = AssetDb::new();

    // 1. `out_dir` itself is a symlink to an existing outside directory.
    let linked_out_dir = root.join("linked_out");
    symlink(&outside_dir, &linked_out_dir).expect("create out_dir symlink");
    let err = run_geo_terrain_bridge(&spec, &linked_out_dir, &mut db)
        .expect_err("symlinked out_dir must be rejected");
    assert!(
        matches!(err, GeoTerrainError::InvalidOutputDir(_)),
        "expected InvalidOutputDir for symlinked out_dir, got {err:?}"
    );
    assert_eq!(
        fs::read_dir(&outside_dir).unwrap().count(),
        0,
        "symlinked out_dir must not write anything into outside_dir"
    );

    // 2. `out_dir` is a dangling symlink pointing outside.
    let dangling_target = outside_dir.join("dangling_dir");
    let dangling_out_dir = root.join("dangling_out");
    symlink(&dangling_target, &dangling_out_dir).expect("create dangling out_dir symlink");
    let err = run_geo_terrain_bridge(&spec, &dangling_out_dir, &mut db)
        .expect_err("dangling symlink out_dir must be rejected");
    assert!(
        matches!(err, GeoTerrainError::InvalidOutputDir(_)),
        "expected InvalidOutputDir for dangling out_dir, got {err:?}"
    );
    assert!(!dangling_target.exists());

    // 3. An existing parent component of `out_dir` is a symlink.
    let nested_under_link = linked_out_dir.join("nested").join("artifacts");
    let err = run_geo_terrain_bridge(&spec, &nested_under_link, &mut db)
        .expect_err("symlinked parent component of out_dir must be rejected");
    assert!(
        matches!(err, GeoTerrainError::InvalidOutputDir(_)),
        "expected InvalidOutputDir for symlinked parent component, got {err:?}"
    );
    assert!(!outside_dir.join("nested").exists());

    // 4. `out_dir` is a real directory, but target artifact paths (including the 4th artifact
    // `metadata.json` and a dangling `relief.png`) are symlinks pointing outside `out_dir`.
    let real_out_dir = root.join("real_out");
    fs::create_dir_all(&real_out_dir).expect("create real out_dir");

    let sentinel_path = outside_dir.join("sentinel.txt");
    let sentinel_bytes = b"DO_NOT_OVERWRITE_EXTERNAL_FILE";
    fs::write(&sentinel_path, sentinel_bytes).expect("write outside sentinel");

    for artifact_name in ["symlink_guard_terrain.obj", "symlink_guard_metadata.json"] {
        let link_path = real_out_dir.join(artifact_name);
        symlink(&sentinel_path, &link_path).expect("create artifact symlink");

        let err = run_geo_terrain_bridge(&spec, &real_out_dir, &mut db)
            .expect_err("symlinked artifact target must be rejected");
        assert!(
            matches!(err, GeoTerrainError::Io(_)),
            "{artifact_name}: expected Io error, got {err:?}"
        );
        assert_eq!(
            fs::read(&sentinel_path).expect("read sentinel"),
            sentinel_bytes,
            "{artifact_name}: external symlink target must remain unmodified"
        );
        // No sibling artifacts should have been partially written either.
        let entries: Vec<_> = fs::read_dir(&real_out_dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(
            entries.len(),
            1,
            "{artifact_name}: failed run must not leave partial sibling artifacts: {entries:?}"
        );
        fs::remove_file(&link_path).expect("cleanup artifact symlink");
    }

    // 5. Dangling symlink at an artifact target must not create a file outside `out_dir`.
    let dangling_external_png = outside_dir.join("must_not_be_created.png");
    let dangling_png_link = real_out_dir.join("symlink_guard_relief.png");
    symlink(&dangling_external_png, &dangling_png_link).expect("create dangling png symlink");
    let err = run_geo_terrain_bridge(&spec, &real_out_dir, &mut db)
        .expect_err("dangling artifact symlink must be rejected");
    assert!(
        matches!(err, GeoTerrainError::Io(_)),
        "dangling png symlink: expected Io error, got {err:?}"
    );
    assert!(
        !dangling_external_png.exists(),
        "dangling artifact symlink must not create target outside out_dir"
    );
    assert_eq!(
        db.asset_count(),
        0,
        "symlink-rejected runs must not populate AssetDb"
    );
}
