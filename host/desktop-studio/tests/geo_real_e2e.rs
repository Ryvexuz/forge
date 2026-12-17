//! Real E2E verification for Geo Studio GAP-12 (Nodes 3.24 / 4.11):
//! - Real GeoTIFF DEM + GeoJSON/GPKG import via `gis_core::facade` (`gdal_native` + `proj_native`)
//! - Print-ready cartographic SVG + PNG export (`platform/vector2d`) with hillshade, contours,
//!   OSM/GeoJSON overlays, graticule, metric scale bar, and `AssetDb` publishing
//! - Real DEM heightfield handoff into `game-runtime` (`PlayableGame::terrain_height_at` matching
//!   source GeoTIFF elevation within `< 0.1 m`)
//! - Negative / sensitivity checks (perturbation caught, corrupt/missing files fail closed)

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use desktop_studio::DesktopStudioApp;
use desktop_studio::geo_real_import::{
    GeoImportConfig, PrintMapOptions, VectorOverlayKind, build_game_terrain_handoff,
    create_game_runtime_session, default_fixture_config, export_print_map,
    export_print_map_and_publish, import_geo_dataset, verify_terrain_elevation_accuracy,
};
use desktop_studio::studio_shell::{StudioAction, StudioWorkspace, apply_studio_action};
use game_runtime::play::PlayableGame;
use live_link::LiveDocument;
use live_link::level::PlayableLevel;
use vector2d::png::decode_png;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn forge_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("desktop-studio sits under <forge_root>/host/desktop-studio")
        .to_path_buf()
}

fn fixture_dir() -> PathBuf {
    forge_root().join("domains/geo/gis-core/test_data")
}

fn unique_temp_path(name: &str) -> PathBuf {
    let id = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "broadsword_geo_real_e2e_{}_{id}_{name}",
        std::process::id()
    ))
}

#[test]
fn geo_real_e2e_import_print_map_and_game_runtime_terrain() {
    let data_dir = fixture_dir();
    let provenance = data_dir.join("PROVENANCE.md");
    assert!(
        provenance.is_file(),
        "expected provenance note at {}",
        provenance.display()
    );
    let prov_text = std::fs::read_to_string(&provenance).expect("read PROVENANCE.md");
    assert!(
        prov_text.len() > 80,
        "PROVENANCE.md should document fixture origin and license"
    );

    let cfg = default_fixture_config(&forge_root())
        .expect("default Mt. Rainier GeoTIFF + GeoJSON fixture must exist");
    assert!(
        !cfg.vector_paths.is_empty(),
        "expected GeoJSON overlay fixture alongside GeoTIFF"
    );

    // 1. Real GeoTIFF + GeoJSON import via gis_core::facade (gdal_native + proj_native).
    let dataset = import_geo_dataset(&cfg).expect("import real GeoTIFF + GeoJSON");
    assert!(
        dataset.raster.width() >= 32 && dataset.raster.height() >= 32,
        "unexpected DEM dims {}x{}",
        dataset.raster.width(),
        dataset.raster.height()
    );
    assert_eq!(
        dataset.raster.crs().epsg(),
        Some(32610),
        "expected UTM 10N EPSG:32610 DEM CRS, got {:?}",
        dataset.raster.crs()
    );
    assert!(
        dataset.max_elevation_m - dataset.min_elevation_m > 200.0,
        "expected genuine alpine relief > 200 m, got {}..{}",
        dataset.min_elevation_m,
        dataset.max_elevation_m
    );
    assert!(
        dataset.ground_width_m > 500.0 && dataset.ground_height_m > 500.0,
        "expected metric ground extent > 500 m, got {:.1}x{:.1} m",
        dataset.ground_width_m,
        dataset.ground_height_m
    );
    assert!(
        dataset.mean_slope_deg > 1.0,
        "expected non-flat real terrain slope, got {:.3} deg",
        dataset.mean_slope_deg
    );
    assert!(
        dataset.reprojected_feature_count > 0,
        "expected EPSG:4326 GeoJSON features to undergo PROJ reprojection into EPSG:32610"
    );
    assert!(
        dataset.overlay_count(VectorOverlayKind::Road) > 0,
        "expected at least one OSM/GeoJSON road overlay"
    );
    assert!(
        dataset.overlay_count(VectorOverlayKind::Waterway) > 0,
        "expected at least one OSM/GeoJSON waterway overlay"
    );

    // 2. Print-ready SVG + PNG export via platform/vector2d + AssetDb publish.
    let mut doc = LiveDocument::new();
    let opts = PrintMapOptions::default();
    let map = export_print_map_and_publish(&dataset, &opts, &mut doc)
        .expect("export print-ready SVG + PNG");

    assert_eq!((map.width, map.height), (opts.width, opts.height));
    assert!(
        map.contour_segment_count > 50,
        "expected rich elevation contours, got {} segments",
        map.contour_segment_count
    );
    assert!(
        map.graticule_line_count >= 4,
        "expected >= 4 graticule lines, got {}",
        map.graticule_line_count
    );
    assert!(
        map.scale_bar_meters >= 50.0,
        "expected real metric scale bar, got {} m",
        map.scale_bar_meters
    );

    // Verify SVG semantic elements: hillshade, contours, OSM overlays, graticule, scale bar.
    assert!(map.svg_text.starts_with("<svg "));
    assert!(map.svg_text.trim_end().ends_with("</svg>"));
    assert!(map.svg_text.contains("<g id=\"hillshade\""));
    assert!(map.svg_text.contains("fill=\"rgb("));
    assert!(map.svg_text.contains("<g id=\"contours\""));
    assert!(map.svg_text.contains("<g id=\"contours-major\""));
    assert!(map.svg_text.contains("data-elevation-m=\""));
    assert!(map.svg_text.contains("<g id=\"osm-overlays\""));
    assert!(map.svg_text.contains("data-kind=\"road\""));
    assert!(map.svg_text.contains("data-kind=\"waterway\""));
    assert!(map.svg_text.contains("<g id=\"graticule\""));
    assert!(map.svg_text.contains("data-graticule=\"meridian\""));
    assert!(map.svg_text.contains("data-graticule=\"parallel\""));
    assert!(map.svg_text.contains("<g id=\"scale-bar\""));
    assert!(map.svg_text.contains("0 m"));
    assert!(map.svg_text.contains("SCALE ~ 1:"));

    // Verify AssetDb records for SVG & PNG.
    let svg_uri = map.svg_uri.as_deref().expect("SVG AssetDb URI");
    let png_uri = map.png_uri.as_deref().expect("PNG AssetDb URI");
    let svg_rec = doc
        .db
        .get_by_uri(svg_uri)
        .expect("SVG print map published to AssetDb");
    let png_rec = doc
        .db
        .get_by_uri(png_uri)
        .expect("PNG print map published to AssetDb");
    assert_eq!(svg_rec.payload.as_slice(), map.svg_text.as_bytes());
    assert_eq!(png_rec.payload.as_slice(), map.png_bytes.as_slice());
    assert_eq!(
        png_rec.metadata.get("engine").map(String::as_str),
        Some("gis-core::facade+vector2d")
    );

    // Decode PNG with vector2d::png::decode_png and verify non-blank hillshade + overlays.
    let decoded =
        decode_png(&map.png_bytes, 16_000_000).expect("PNG must decode cleanly via vector2d::png");
    assert_eq!((decoded.width, decoded.height), (opts.width, opts.height));
    let mut distinct_rgb: BTreeSet<(u8, u8, u8)> = BTreeSet::new();
    let mut min_luma = 255u32;
    let mut max_luma = 0u32;
    let mut warm_road_px = 0usize;
    let mut blue_water_px = 0usize;
    for y in 60..(decoded.height - 90) {
        for x in 75..(decoded.width - 210) {
            let [r, g, b, a] = decoded.pixel(x, y);
            assert_eq!(a, 255, "opaque print map pixel expected");
            distinct_rgb.insert((r / 4, g / 4, b / 4));
            let luma = (u32::from(r) * 299 + u32::from(g) * 587 + u32::from(b) * 114) / 1000;
            min_luma = min_luma.min(luma);
            max_luma = max_luma.max(luma);
            if r > 200 && g > 110 && b < 130 {
                warm_road_px += 1;
            }
            if b > 140 && b > r.saturating_add(40) {
                blue_water_px += 1;
            }
        }
    }
    assert!(
        distinct_rgb.len() > 60,
        "expected rich hillshade+overlay pixel variety, got {} quantized colors",
        distinct_rgb.len()
    );
    assert!(
        max_luma - min_luma > 80,
        "expected clear relief/overlay luminance contrast, got {min_luma}..{max_luma}"
    );
    assert!(
        warm_road_px > 20,
        "expected visible road overlay pixels in PNG, found {warm_road_px}"
    );
    assert!(
        blue_water_px > 20,
        "expected visible waterway overlay pixels in PNG, found {blue_water_px}"
    );

    // Compare against overlay-free render to confirm vector2d overlays visibly contribute pixels.
    let mut no_overlay_dataset = dataset.clone();
    no_overlay_dataset.overlays.clear();
    let bare_map = export_print_map(&no_overlay_dataset, &opts).expect("export bare relief map");
    let decoded_bare = decode_png(&bare_map.png_bytes, 16_000_000).expect("decode bare PNG");
    let diff_pixels = decoded
        .data
        .as_chunks::<4>()
        .0
        .iter()
        .zip(decoded_bare.data.as_chunks::<4>().0.iter())
        .filter(|(a, b)| a != b)
        .count();
    assert!(
        diff_pixels > 500,
        "expected OSM overlays to visibly alter > 500 PNG pixels, got {diff_pixels}"
    );

    // 3. Real DEM heightfield handoff into game-runtime (< 0.1 m accuracy).
    let handoff =
        build_game_terrain_handoff(&dataset, &mut doc).expect("build game-runtime terrain handoff");
    let level_rec = doc
        .db
        .get_by_uri(&handoff.level_uri)
        .expect("BSLEVEL published in AssetDb");
    let level_text = std::str::from_utf8(&level_rec.payload).expect("UTF-8 BSLEVEL text");
    let roundtripped = PlayableLevel::from_text(level_text).expect("roundtrip BSLEVEL");
    assert_eq!(
        roundtripped
            .heightfield
            .as_ref()
            .map(|hf| (hf.ncols, hf.nrows)),
        Some((65, 65))
    );

    let session = PlayableGame::from_level(Some(&roundtripped), false);
    let report = verify_terrain_elevation_accuracy(&dataset, &handoff, &session, 17, 0.1)
        .expect("game-runtime terrain queries must match GeoTIFF within < 0.1 m");
    assert_eq!(report.samples_checked, 17 * 17);
    assert!(
        report.max_abs_err_m < 0.1,
        "expected max error < 0.1 m, got {:.4} m",
        report.max_abs_err_m
    );

    // Also verify end-to-end PROJ WGS84 -> UTM -> game-runtime terrain height queries at interior points.
    let b84 = dataset.bounds_wgs84;
    for &(fu, fv) in &[(0.25, 0.25), (0.50, 0.50), (0.75, 0.35), (0.40, 0.72)] {
        let lon = b84.min_x + fu * (b84.max_x - b84.min_x);
        let lat = b84.min_y + fv * (b84.max_y - b84.min_y);
        let expected_m = dataset
            .raster
            .sample_wgs84(lon, lat)
            .expect("PROJ WGS84 DEM sample")
            .expect("interior WGS84 sample inside DEM bounds");
        let (wx, wz) = handoff
            .mapping
            .wgs84_to_world(lon, lat)
            .expect("PROJ WGS84->world")
            .expect("interior WGS84 point inside terrain");
        let runtime_m = f64::from(session.terrain_height_at(wx, wz));
        let err = (runtime_m - expected_m).abs();
        assert!(
            err < 0.1,
            "WGS84 ({lon:.5}, {lat:.5}) -> game-runtime error {err:.4} m >= 0.1 m (runtime={runtime_m:.3}, dem={expected_m:.3})"
        );
    }

    // Verify DesktopStudioApp thin wiring & additive StudioAction path work end-to-end.
    let mut app = DesktopStudioApp::new_cpu_preview();
    let summary = app
        .import_real_geo_and_export_map(&cfg)
        .expect("DesktopStudioApp::import_real_geo_and_export_map");
    assert!(summary.max_terrain_err_m < 0.1);
    assert!(app.loaded_heightfield.is_some());
    assert!(
        app.workspace
            .context
            .doc
            .db
            .get_by_uri(&summary.svg_uri)
            .is_some()
    );
    assert!(
        app.workspace
            .context
            .doc
            .db
            .get_by_uri(&summary.png_uri)
            .is_some()
    );
    assert!(
        app.workspace
            .context
            .doc
            .db
            .get_by_uri(&summary.level_uri)
            .is_some()
    );

    let mut ws = StudioWorkspace::default();
    let real_uri = apply_studio_action(&mut ws, StudioAction::GeoImportRealPrintMap)
        .expect("StudioAction::GeoImportRealPrintMap");
    assert!(real_uri.ends_with("_print.svg"));
    assert!(ws.context.doc.db.get_by_uri(&real_uri).is_some());
}

#[test]
fn geo_real_e2e_gpkg_overlay_and_crs_warp() {
    let data_dir = fixture_dir();
    let dem = data_dir.join("mt_rainier_patch_utm10n.tif");
    let gpkg = data_dir.join("mt_rainier_patch_features.gpkg");
    assert!(
        gpkg.is_file(),
        "expected GPKG fixture at {}",
        gpkg.display()
    );

    // Load GeoPackage overlays AND warp the DEM into Web Mercator EPSG:3857 via real GDAL/PROJ.
    let mut cfg = GeoImportConfig::new(&dem, vec![gpkg]);
    cfg.name = "mt_rainier_gpkg_3857".to_string();
    cfg.target_crs = Some("EPSG:3857".to_string());

    let dataset = import_geo_dataset(&cfg).expect("import GeoTIFF warped to EPSG:3857 + GPKG");
    assert_eq!(dataset.raster.crs().epsg(), Some(3857));
    assert!(
        !dataset.overlays.is_empty(),
        "expected GeoPackage vector overlays to load"
    );
    assert!(
        dataset.reprojected_feature_count > 0,
        "expected GeoPackage features reprojected into EPSG:3857"
    );

    let map = export_print_map(
        &dataset,
        &PrintMapOptions {
            width: 640,
            height: 480,
            ..PrintMapOptions::default()
        },
    )
    .expect("export print map in EPSG:3857");
    let decoded = decode_png(&map.png_bytes, 16_000_000).expect("decode 640x480 PNG");
    assert_eq!((decoded.width, decoded.height), (640, 480));
    assert!(map.svg_text.contains("EPSG:3857"));

    let mut doc = LiveDocument::new();
    let handoff = build_game_terrain_handoff(&dataset, &mut doc).expect("handoff EPSG:3857 DEM");
    let session = create_game_runtime_session(&handoff);
    let report = verify_terrain_elevation_accuracy(&dataset, &handoff, &session, 17, 0.1)
        .expect("EPSG:3857 DEM terrain accuracy < 0.1 m");
    assert!(
        report.samples_checked >= 200,
        "expected >= 200 valid warped DEM samples checked, got {}",
        report.samples_checked
    );
    assert!(report.max_abs_err_m < 0.1);
}

#[test]
fn geo_real_e2e_negative_sensitivity_and_fail_closed() {
    let cfg = default_fixture_config(&forge_root()).expect("fixture config");
    let dataset = import_geo_dataset(&cfg).expect("import real fixture");
    let mut doc = LiveDocument::new();
    let mut handoff = build_game_terrain_handoff(&dataset, &mut doc).expect("handoff");

    // 1. Sensitivity check: perturbing one heightfield vertex by +0.5 m MUST be caught by < 0.1 m gate.
    let hf = handoff
        .level
        .heightfield
        .as_mut()
        .expect("heightfield present");
    let center_idx = 32 * hf.ncols + 32;
    hf.heights[center_idx] += 0.5;
    let perturbed_session = create_game_runtime_session(&handoff);
    let err = verify_terrain_elevation_accuracy(&dataset, &handoff, &perturbed_session, 17, 0.1)
        .expect_err("0.5 m perturbation MUST fail the < 0.1 m terrain elevation check");
    assert!(
        err.contains("tolerance"),
        "expected clear tolerance failure message, got: {err}"
    );

    // 2. Corrupt GeoTIFF file MUST fail closed (never fabricate synthetic terrain).
    let corrupt_tif = unique_temp_path("corrupt.tif");
    std::fs::write(&corrupt_tif, b"NOT_A_VALID_GEOTIFF_HEADER_0123456789").unwrap();
    let corrupt_cfg = GeoImportConfig::new(&corrupt_tif, Vec::new());
    let tif_err = import_geo_dataset(&corrupt_cfg)
        .expect_err("corrupt GeoTIFF must fail closed instead of fabricating terrain");
    let _ = std::fs::remove_file(&corrupt_tif);
    assert!(!tif_err.is_empty());

    // 3. Missing GeoTIFF path MUST fail closed.
    let missing_cfg = GeoImportConfig::new(unique_temp_path("does_not_exist.tif"), Vec::new());
    assert!(import_geo_dataset(&missing_cfg).is_err());

    // 4. Corrupt GeoJSON overlay file MUST fail closed.
    let corrupt_geojson = unique_temp_path("corrupt.geojson");
    std::fs::write(&corrupt_geojson, b"{not valid geojson!!!").unwrap();
    let bad_vec_cfg = GeoImportConfig::new(&cfg.dem_path, vec![corrupt_geojson.clone()]);
    let vec_err =
        import_geo_dataset(&bad_vec_cfg).expect_err("corrupt GeoJSON overlay must fail closed");
    let _ = std::fs::remove_file(&corrupt_geojson);
    assert!(!vec_err.is_empty());

    // 5. Additive check: existing synthetic 33x33 GeoStudioState path remains 100% intact.
    let mut ws = StudioWorkspace::default();
    let synth_svg_uri = apply_studio_action(&mut ws, StudioAction::GeoExportContourSvg)
        .expect("existing synthetic GeoExportContourSvg must stay intact");
    assert_eq!(synth_svg_uri, "geo://maps/alpine_ridge.svg");
    assert_eq!(ws.interactive.geo.last_dem_dims, (33, 33));
}

#[test]
fn geo_panel_preserves_44_char_status_line_and_non_overlapping_real_geotiff_button() {
    use desktop_studio::modes_ui::{
        GEO_APPLY_TERRAIN_BTN, GEO_BIOME_BTN, GEO_CYCLE_BTN, GEO_ELEV_DEC_BTN, GEO_ELEV_INC_BTN,
        GEO_EXPORT_SVG_BTN, GEO_IMPORT_REAL_BTN, GEO_PKG_GAME_BTN, UiRect,
    };
    use desktop_studio::studio_shell::StudioId;
    use desktop_studio::viewport::StudioFramebuffer;

    let overlaps = |a: UiRect, b: UiRect| {
        a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
    };
    for other in [
        GEO_CYCLE_BTN,
        GEO_ELEV_DEC_BTN,
        GEO_ELEV_INC_BTN,
        GEO_APPLY_TERRAIN_BTN,
        GEO_EXPORT_SVG_BTN,
        GEO_BIOME_BTN,
        GEO_PKG_GAME_BTN,
    ] {
        assert!(
            !overlaps(GEO_IMPORT_REAL_BTN, other),
            "GEO_IMPORT_REAL_BTN {GEO_IMPORT_REAL_BTN:?} overlaps {other:?}"
        );
    }
    // Must not overlap the status row at y = 318..330 or GEO_ELEV_DEC_BTN.
    const {
        assert!(
            GEO_IMPORT_REAL_BTN.y + GEO_IMPORT_REAL_BTN.h <= 310,
            "GEO_IMPORT_REAL_BTN must stay clear of the status row"
        );
        assert!(
            GEO_IMPORT_REAL_BTN.x + GEO_IMPORT_REAL_BTN.w + 2 <= GEO_ELEV_DEC_BTN.x,
            "GEO_IMPORT_REAL_BTN overlaps GEO_ELEV_DEC_BTN"
        );
    }

    let mut fb_measure = StudioFramebuffer::new(1280, 720);
    let elev_w = fb_measure.measure_text_w("ELEV SCALE: 80.0m", 1);
    let btn_label_w = fb_measure.measure_text_w("REAL GEOTIFF", 1);
    assert!(
        32 + elev_w + 2 <= GEO_IMPORT_REAL_BTN.x,
        "ELEV SCALE label (32 + {elev_w}) overlaps GEO_IMPORT_REAL_BTN.x={}",
        GEO_IMPORT_REAL_BTN.x
    );
    assert!(
        btn_label_w + 4 <= GEO_IMPORT_REAL_BTN.w,
        "REAL GEOTIFF label ({btn_label_w}px) exceeds GEO_IMPORT_REAL_BTN.w={}",
        GEO_IMPORT_REAL_BTN.w
    );

    let mut app_short = DesktopStudioApp::new_cpu_preview();
    app_short.select_studio(StudioId::Geo);
    app_short.mode_status = "01234567890123456789012345".to_string(); // 26 chars

    let mut app_full = DesktopStudioApp::new_cpu_preview();
    app_full.select_studio(StudioId::Geo);
    app_full.mode_status = "01234567890123456789012345678901234567890123".to_string(); // 44 chars

    app_short.step_and_render().expect("render short Geo frame");
    app_full.step_and_render().expect("render full Geo frame");

    // Status row at y = 318 must render characters 27..44 without truncation or overlap.
    let fb_short = app_short.framebuffer();
    let fb_full = app_full.framebuffer();
    let stride = fb_short.width();
    let mut changed = 0usize;
    for y in 314..332 {
        for x in 170..310 {
            if fb_short.pixels()[y * stride + x] != fb_full.pixels()[y * stride + x] {
                changed += 1;
            }
        }
    }
    assert!(
        changed > 20,
        "Geo status line must render full 44 chars without truncation/overlap (changed={changed} px)"
    );
}
