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
    assert!(map.svg_text.contains("SCALE 1:"));
    assert!(map.svg_text.contains("<g id=\"legend\""));
    assert!(map.svg_text.contains("<g id=\"north-arrow\""));
    assert!(map.svg_text.contains("<g id=\"data-credit\""));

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

fn click_ui_rect(app: &mut DesktopStudioApp, r: desktop_studio::modes_ui::UiRect) {
    use desktop_studio::win32_host::HostEvent;
    let x = r.x + r.w / 2;
    let y = r.y + r.h / 2;
    app.handle_event(HostEvent::ViewportPointerDown {
        x,
        y,
        right_button: false,
        shift: false,
    })
    .unwrap();
    app.handle_event(HostEvent::ViewportPointerUp).unwrap();
}

fn replace_prompt_text(app: &mut DesktopStudioApp, text: &str) {
    use desktop_studio::win32_host::HostEvent;
    let current_len = app.path_requests.text().map_or(0, |s| s.chars().count());
    for _ in 0..current_len {
        app.handle_event(HostEvent::TextBackspace).unwrap();
    }
    for ch in text.chars() {
        app.handle_event(HostEvent::TextChar(ch)).unwrap();
    }
}

fn parse_attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let needle = format!(" {name}=\"");
    let start = tag.find(&needle)? + needle.len();
    let rest = &tag[start..];
    let end = rest.find('"')?;
    Some(&rest[..end])
}

fn parse_bbox_mm(tag: &str) -> Option<(f64, f64, f64, f64)> {
    let raw = parse_attr(tag, "data-bbox-mm")?;
    let mut parts = raw.split(',');
    Some((
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    ))
}

fn parse_png_phys_dpi(png: &[u8]) -> Option<f64> {
    if png.len() < 8 {
        return None;
    }
    let mut pos = 8usize;
    while pos + 12 <= png.len() {
        let len = u32::from_be_bytes(png[pos..pos + 4].try_into().ok()?) as usize;
        let kind = &png[pos + 4..pos + 8];
        let data_start = pos + 8;
        let data_end = data_start + len;
        if data_end + 4 > png.len() {
            break;
        }
        if kind == b"pHYs" && len == 9 && png[data_start + 8] == 1 {
            let ppm_x = u32::from_be_bytes(png[data_start..data_start + 4].try_into().ok()?);
            return Some(f64::from(ppm_x) * 0.0254);
        }
        pos = data_end + 4;
    }
    None
}

fn ring_contains_pt(ring: &[(f64, f64)], px: f64, py: f64) -> bool {
    let n = ring.len();
    if n < 3 {
        return false;
    }
    let mut inside = false;
    let mut j = n - 1;
    for i in 0..n {
        let (xi, yi) = ring[i];
        let (xj, yj) = ring[j];
        if ((yi > py) != (yj > py)) && (px < (xj - xi) * (py - yi) / (yj - yi) + xi) {
            inside = !inside;
        }
        j = i;
    }
    inside
}

#[test]
fn geo_window_journey_import_overlay_print_map_svg_scale_and_png() {
    use desktop_studio::modes_ui::{GEO_EXPORT_SVG_BTN, document_buttons};
    use desktop_studio::path_requests::{AuthoringPathKind, PathRequestKind};
    use desktop_studio::studio_shell::StudioId;
    use desktop_studio::win32_host::HostEvent;
    use gis_core::LonLat;
    use gis_core::facade::CrsTransform;

    let data_dir = fixture_dir();
    let dem_path = data_dir.join("mt_rainier_patch_utm10n.tif");
    let osm_path = data_dir.join("mt_rainier_patch_features.osm");
    let gpkg_path = data_dir.join("mt_rainier_patch_features.gpkg");
    let out_dir = unique_temp_path("window_journey");
    std::fs::create_dir_all(&out_dir).unwrap();
    let export_svg = out_dir.join("rainier_sheet.svg");
    let export_png = out_dir.join("rainier_sheet.png");

    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::Geo);

    let geo_btn = |label: &str| {
        document_buttons(StudioId::Geo)
            .iter()
            .find(|b| b.label == label)
            .unwrap_or_else(|| panic!("missing Geo document button {label}"))
            .rect
    };

    // 1. Click IMPORT in the Geo window, type GeoTIFF path, press Enter.
    click_ui_rect(&mut app, geo_btn("IMPORT"));
    assert_eq!(app.path_requests.kind(), Some(PathRequestKind::ImportDem));
    replace_prompt_text(&mut app, &dem_path.display().to_string());
    app.handle_event(HostEvent::TextEnter).unwrap();
    assert!(
        !app.path_requests.is_active(),
        "DEM import failed: {:?}",
        app.path_requests.error()
    );
    assert!(app.has_imported_geo_dataset());
    assert_eq!(
        app.imported_geo_dataset().unwrap().overlays.len(),
        0,
        "initial DEM import starts with no overlays"
    );

    // 2. Click OVERLAY in the Geo window, add OSM 0.6 XML overlay via the same file-choosing route.
    click_ui_rect(&mut app, geo_btn("OVERLAY"));
    assert_eq!(
        app.path_requests.path_kind(),
        Some(AuthoringPathKind::ImportGeoOverlay.into())
    );
    replace_prompt_text(&mut app, &osm_path.display().to_string());
    app.handle_event(HostEvent::TextEnter).unwrap();
    assert!(
        !app.path_requests.is_active(),
        "OSM overlay import failed: {:?}",
        app.path_requests.error()
    );
    let after_osm = app.imported_geo_dataset().unwrap().overlays.len();
    assert!(
        after_osm >= 4,
        "expected OSM overlay features on imported terrain, got {after_osm}"
    );

    // Also verify GeoPackage loads cleanly through the same OVERLAY route and deduplicates
    // identical features already loaded from OSM (counts must match what is really drawn).
    click_ui_rect(&mut app, geo_btn("OVERLAY"));
    replace_prompt_text(&mut app, &gpkg_path.display().to_string());
    app.handle_event(HostEvent::TextEnter).unwrap();
    assert!(
        !app.path_requests.is_active(),
        "GPKG overlay import failed: {:?}",
        app.path_requests.error()
    );
    let dataset = app.imported_geo_dataset().unwrap().clone();
    assert_eq!(
        dataset.overlays.len(),
        after_osm,
        "identical GPKG copies of OSM features must be merged rather than double-counted"
    );
    assert_eq!(dataset.overlay_count(VectorOverlayKind::Road), 3);
    assert_eq!(dataset.overlay_count(VectorOverlayKind::Waterway), 2);
    assert_eq!(dataset.overlay_count(VectorOverlayKind::Building), 1);
    assert_eq!(dataset.overlay_count(VectorOverlayKind::Feature), 1);
    assert_eq!(dataset.overlay_count(VectorOverlayKind::Landmark), 2);

    // 3. Click EXPORT CONTOUR/PRINT MAP with imported terrain open -> opens path prompt.
    click_ui_rect(&mut app, GEO_EXPORT_SVG_BTN);
    assert_eq!(
        app.path_requests.kind(),
        Some(PathRequestKind::ExportGeoSvg),
        "EXPORT PRINT MAP with imported terrain open must ask for output path"
    );
    replace_prompt_text(&mut app, &export_svg.display().to_string());
    app.handle_event(HostEvent::TextEnter).unwrap();
    assert!(
        !app.path_requests.is_active(),
        "print map export failed: {:?}",
        app.path_requests.error()
    );
    assert!(export_svg.is_file(), "expected exported SVG file");
    assert!(export_png.is_file(), "expected exported companion PNG file");

    // 4. Parse exported SVG and verify paper size, true 1:N scale, scale bar, known ground
    //    distance in page millimetres, legend, grid, north arrow, and data credit line.
    let svg = std::fs::read_to_string(&export_svg).unwrap();
    let svg_tag = svg.lines().next().expect("SVG root tag");
    let width_mm: f64 = parse_attr(svg_tag, "width")
        .expect("svg width")
        .strip_suffix("mm")
        .expect("SVG width must be in mm")
        .parse()
        .unwrap();
    let height_mm: f64 = parse_attr(svg_tag, "height")
        .expect("svg height")
        .strip_suffix("mm")
        .expect("SVG height must be in mm")
        .parse()
        .unwrap();
    assert!((width_mm - 297.0).abs() < 1e-3, "expected A4 width 297 mm");
    assert!((height_mm - 210.0).abs() < 1e-3, "expected A4 height 210 mm");
    assert_eq!(parse_attr(svg_tag, "data-paper"), Some("A4 Landscape"));
    assert_eq!(parse_attr(svg_tag, "data-dpi"), Some("300"));
    assert_eq!(parse_attr(svg_tag, "data-font"), Some("Inter"));
    assert_eq!(parse_attr(svg_tag, "data-text-mode"), Some("outlines"));
    assert!(
        !svg.contains("<text "),
        "SVG must emit lettering as vector outlines rather than system-dependent <text> elements"
    );
    assert!(
        svg.contains("data-label=\"1\"") && svg.contains(" Q"),
        "SVG outlined labels must contain real Inter quadratic/cubic curve outlines"
    );
    let scale_denom: f64 = parse_attr(svg_tag, "data-scale-denominator")
        .expect("data-scale-denominator")
        .parse()
        .unwrap();
    assert!(scale_denom >= 100.0);
    assert!(svg.contains(&format!("SCALE 1:{}", scale_denom as u64)));
    // Title must be humanized (never the raw underscored file name).
    let chrome_start = svg.find("<g id=\"map-chrome\">").expect("map-chrome group");
    let chrome_end = chrome_start + svg[chrome_start..].find("</g>").expect("map-chrome end");
    let chrome_block = &svg[chrome_start..chrome_end];
    assert!(
        chrome_block.contains("data-text=\"Mt. Rainier Patch\""),
        "default map title should be humanized 'Mt. Rainier Patch', got: {chrome_block}"
    );
    assert!(
        !chrome_block.contains("mt_rainier_patch_utm10n"),
        "map title must not show raw underscored filename"
    );
    assert!(svg.contains("<g id=\"legend\">"));
    assert!(svg.contains("<g id=\"graticule\">"));
    assert!(svg.contains("<g id=\"north-arrow\">"));
    assert!(svg.contains("<g id=\"data-credit\">"));
    assert!(svg.contains("<g id=\"contour-labels\""));
    assert!(svg.contains("mt_rainier_patch_utm10n.tif"));
    assert!(svg.contains("mt_rainier_patch_features.osm"));

    // Item 1: sidebar feature counts match deduplicated drawn counts.
    assert!(svg.contains("ROADS: 3   WATER: 2"));
    assert!(svg.contains("BLDGS: 1  AREAS: 1  POIS: 2"));

    // Item 2: data credit lines stay strictly inside the left footer column (left of sidebar_x = 214 mm).
    let credit_start = svg.find("<g id=\"data-credit\">").expect("data-credit group");
    let credit_end = credit_start + svg[credit_start..].find("</g>").expect("data-credit end");
    let credit_block = &svg[credit_start..credit_end];
    let mut credit_lines = 0usize;
    for line in credit_block.lines() {
        if line.contains("data-label=\"1\"") {
            let x: f64 = parse_attr(line, "data-x-mm").unwrap().parse().unwrap();
            let w: f64 = parse_attr(line, "data-width-mm").unwrap().parse().unwrap();
            assert!(
                x + w < 212.0,
                "data credit line crosses sidebar divider (x={x:.2}, right={:.2} mm): {line}",
                x + w
            );
            credit_lines += 1;
        }
    }
    assert!(credit_lines >= 1, "expected at least one data credit line");

    // Item 3: legend lists every drawn class including Meadow / open area.
    let legend_start = svg.find("<g id=\"legend\">").expect("legend group");
    let legend_end = legend_start + svg[legend_start..].find("</g>").expect("legend end");
    let legend_block = &svg[legend_start..legend_end];
    for expected_entry in [
        "Major contour",
        "Minor contour",
        "Primary road",
        "Minor road / trail",
        "Waterway",
        "Building",
        "Meadow / open area",
        "Landmark / POI",
        "WGS84 grid",
    ] {
        assert!(
            legend_block.contains(expected_entry),
            "expected drawn class {expected_entry:?} in legend"
        );
    }

    // Item 4: major contour elevation labels exist, are upright, have a cream halo, and carve a gap.
    let cl_start = svg
        .find("<g id=\"contour-labels\"")
        .expect("contour-labels group");
    let cl_end = cl_start
        + svg[cl_start..]
            .find("\n</g>")
            .expect("contour-labels end");
    let cl_block = &svg[cl_start..cl_end];
    let mut contour_label_centers: Vec<(f64, f64)> = Vec::new();
    let mut all_map_label_boxes: Vec<(String, (f64, f64, f64, f64))> = Vec::new();
    for line in cl_block.lines() {
        if line.contains("data-contour-label=\"1\"") {
            let angle: f64 = parse_attr(line, "data-angle-deg").unwrap().parse().unwrap();
            assert!(
                (-90.0..=90.0).contains(&angle),
                "contour label must be upright, got angle {angle} deg"
            );
            assert!(
                line.contains("stroke=\"#f8f4ea\""),
                "contour label must carry a light halo"
            );
            let xform = parse_attr(line, "transform").unwrap();
            let tr_start = xform.find("translate(").unwrap() + "translate(".len();
            let tr_end = tr_start + xform[tr_start..].find(')').unwrap();
            let mut coords = xform[tr_start..tr_end].split_whitespace();
            let cx: f64 = coords.next().unwrap().parse().unwrap();
            let cy: f64 = coords.next().unwrap().parse().unwrap();
            contour_label_centers.push((cx, cy));
            let text = parse_attr(line, "data-text").unwrap_or("").to_string();
            let bbox = parse_bbox_mm(line).expect("contour label must record data-bbox-mm");
            all_map_label_boxes.push((text, bbox));
        }
    }
    assert!(
        contour_label_centers.len() >= 2,
        "expected major contour elevation labels on Mt. Rainier map, got {}",
        contour_label_centers.len()
    );
    // Verify the carved gap: no major contour segment passes near the exact center of a contour label.
    let maj_start = svg.find("<g id=\"contours-major\"").expect("contours-major");
    let maj_end = maj_start + svg[maj_start..].find("</g>").expect("contours-major end");
    let maj_block = &svg[maj_start..maj_end];
    for line in maj_block.lines() {
        if let Some(d) = parse_attr(line, "d") {
            let tokens: Vec<&str> = d.split_whitespace().collect();
            let mut idx = 0;
            while idx + 3 < tokens.len() {
                if let (Some(x0s), Some(x1s)) = (
                    tokens[idx].strip_prefix('M'),
                    tokens[idx + 2].strip_prefix('L'),
                ) {
                    let x0: f64 = x0s.parse().unwrap();
                    let y0: f64 = tokens[idx + 1].parse().unwrap();
                    let x1: f64 = x1s.parse().unwrap();
                    let y1: f64 = tokens[idx + 3].parse().unwrap();
                    let mx = 0.5 * (x0 + x1);
                    let my = 0.5 * (y0 + y1);
                    for &(cx, cy) in &contour_label_centers {
                        assert!(
                            (mx - cx).hypot(my - cy) > 0.75,
                            "major contour segment ({x0:.2},{y0:.2})-({x1:.2},{y1:.2}) was not gapped behind contour label at ({cx:.2},{cy:.2})"
                        );
                    }
                    idx += 4;
                } else {
                    idx += 1;
                }
            }
        }
    }

    // Item 5: never emit internal wording "raw m assumed"; state unit note once in data credit.
    assert!(
        !svg.contains("raw m assumed") && !svg.contains("raw m declared"),
        "printed map must not contain internal 'raw m assumed/declared' wording"
    );
    assert_eq!(
        svg.matches("data-text=\"DATA CREDIT:").count(),
        1,
        "expected one DATA CREDIT line"
    );
    assert!(
        credit_block.contains("metres (unit not stated in file)"),
        "elevation unit note must appear in <g id=\"data-credit\">"
    );
    // Ensure the unit note does not appear outside <g id="data-credit">.
    let outside_credit = format!("{}{}", &svg[..credit_start], &svg[credit_end..]);
    assert!(
        !outside_credit.contains("unit not stated in file"),
        "elevation unit note must appear only in data credit"
    );

    // Collect all place/area labels from <g id="osm-overlays"> and verify:
    // - No two label boxes overlap across the entire map interior
    // - No label box crosses the map neatline
    // - Paradise Alpine Meadow label fits strictly inside its polygon outline
    let ovl_start = svg.find("<g id=\"osm-overlays\"").expect("osm-overlays group");
    let ovl_end = ovl_start + svg[ovl_start..].find("</g>").expect("osm-overlays end");
    let ovl_block = &svg[ovl_start..ovl_end];
    let mut meadow_ring_mm: Vec<(f64, f64)> = Vec::new();
    let mut meadow_label_boxes: Vec<(String, (f64, f64, f64, f64))> = Vec::new();
    let mut marker_centers: Vec<(f64, f64)> = Vec::new();
    for line in ovl_block.lines() {
        if line.contains("data-kind=\"feature\"") && line.contains("Paradise Alpine Meadow") {
            if let Some(d) = parse_attr(line, "d") {
                let toks: Vec<&str> = d.split_whitespace().collect();
                let mut i = 0;
                while i + 1 < toks.len() {
                    if let Some(xs) = toks[i]
                        .strip_prefix('M')
                        .or_else(|| toks[i].strip_prefix('L'))
                    {
                        if let (Ok(x), Ok(y)) = (xs.parse::<f64>(), toks[i + 1].parse::<f64>()) {
                            meadow_ring_mm.push((x, y));
                        }
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
            }
        }
        if line.contains("data-kind=\"landmark\"") && line.contains("<polygon ") {
            let cx: f64 = parse_attr(line, "data-cx-mm").unwrap().parse().unwrap();
            let cy: f64 = parse_attr(line, "data-cy-mm").unwrap().parse().unwrap();
            marker_centers.push((cx, cy));
        }
        if line.contains("data-label=\"1\"") {
            let text = parse_attr(line, "data-text").unwrap_or("").to_string();
            let bbox = parse_bbox_mm(line).expect("map-interior label must record data-bbox-mm");
            if text.contains("Paradise") || text.contains("Alpine") || text.contains("Meadow") {
                meadow_label_boxes.push((text.clone(), bbox));
            }
            all_map_label_boxes.push((text, bbox));
        }
    }
    assert!(
        !meadow_ring_mm.is_empty() && !meadow_label_boxes.is_empty(),
        "expected Paradise Alpine Meadow polygon and wrapped label inside SVG"
    );
    for (text, (x0, y0, x1, y1)) in &meadow_label_boxes {
        for &(cx, cy) in &[(*x0, *y0), (*x1, *y0), (*x1, *y1), (*x0, *y1)] {
            assert!(
                ring_contains_pt(&meadow_ring_mm, cx, cy),
                "area label '{text}' corner ({cx:.2}, {cy:.2}) crossed outside Paradise Alpine Meadow polygon"
            );
        }
    }

    // Measure neatline frame and verify every map-interior label box lies strictly inside it
    // and no two map-interior label boxes overlap (or overlap a marker diamond).
    let neatline = svg
        .lines()
        .find(|l| l.contains("id=\"map-neatline\""))
        .expect("map-neatline rect");
    let neat_x_mm: f64 = parse_attr(neatline, "x").unwrap().parse().unwrap();
    let neat_y_mm: f64 = parse_attr(neatline, "y").unwrap().parse().unwrap();
    let neat_w_mm: f64 = parse_attr(neatline, "width").unwrap().parse().unwrap();
    let neat_h_mm: f64 = parse_attr(neatline, "height").unwrap().parse().unwrap();

    for (name, (x0, y0, x1, y1)) in &all_map_label_boxes {
        assert!(
            *x0 >= neat_x_mm && *x1 <= neat_x_mm + neat_w_mm && *y0 >= neat_y_mm && *y1 <= neat_y_mm + neat_h_mm,
            "map label '{name}' bbox ({x0:.2},{y0:.2},{x1:.2},{y1:.2}) crosses map frame ({neat_x_mm:.2},{neat_y_mm:.2},{:.2},{:.2})",
            neat_x_mm + neat_w_mm,
            neat_y_mm + neat_h_mm
        );
        for &(mx, my) in &marker_centers {
            let overlaps_marker = *x0 < mx + 1.4 && mx - 1.4 < *x1 && *y0 < my + 1.4 && my - 1.4 < *y1;
            assert!(
                !overlaps_marker,
                "map label '{name}' overlaps landmark marker at ({mx:.2}, {my:.2})"
            );
        }
    }
    for i in 0..all_map_label_boxes.len() {
        for j in (i + 1)..all_map_label_boxes.len() {
            let (na, a) = &all_map_label_boxes[i];
            let (nb, b) = &all_map_label_boxes[j];
            let overlaps = a.0 < b.2 && b.0 < a.2 && a.1 < b.3 && b.1 < a.3;
            assert!(
                !overlaps,
                "map labels '{na}' {a:?} and '{nb}' {b:?} overlap"
            );
        }
    }

    // Measure drawn scale bar rectangles directly from <g id="scale-bar">.
    let sb_start = svg.find("<g id=\"scale-bar\"").expect("scale-bar group");
    let sb_end = sb_start + svg[sb_start..].find("</g>").expect("scale-bar end");
    let sb_block = &svg[sb_start..sb_end];
    let sb_header = sb_block.lines().next().unwrap();
    let sb_meters: f64 = parse_attr(sb_header, "data-meters").unwrap().parse().unwrap();
    let mut sb_min_x = f64::INFINITY;
    let mut sb_max_x = f64::NEG_INFINITY;
    let mut sb_rects = 0usize;
    for line in sb_block.lines() {
        if line.trim_start().starts_with("<rect ") {
            let x: f64 = parse_attr(line, "x").unwrap().parse().unwrap();
            let w: f64 = parse_attr(line, "width").unwrap().parse().unwrap();
            sb_min_x = sb_min_x.min(x);
            sb_max_x = sb_max_x.max(x + w);
            sb_rects += 1;
        }
    }
    assert_eq!(sb_rects, 4, "expected 4 alternating scale bar segments");
    let drawn_sb_mm = sb_max_x - sb_min_x;
    let expected_sb_mm = sb_meters * 1000.0 / scale_denom;
    assert!(
        (drawn_sb_mm - expected_sb_mm).abs() < 0.05,
        "scale bar drawn {drawn_sb_mm:.3} mm != true scale {expected_sb_mm:.3} mm (1:{scale_denom})"
    );

    assert!(
        (neat_w_mm - dataset.ground_width_m * 1000.0 / scale_denom).abs() < 0.05,
        "neatline width {neat_w_mm:.3} mm != true scale {:.3} mm",
        dataset.ground_width_m * 1000.0 / scale_denom
    );
    assert!(
        (neat_h_mm - dataset.ground_height_m * 1000.0 / scale_denom).abs() < 0.05,
        "neatline height {neat_h_mm:.3} mm != true scale {:.3} mm",
        dataset.ground_height_m * 1000.0 / scale_denom
    );

    // Measure a known ground distance between two distinct drawn OSM landmarks in SVG mm!
    let mut panorama_mm = None;
    let mut myrtle_mm = None;
    for line in svg.lines() {
        if line.contains("data-kind=\"landmark\"") && line.contains("<polygon ") {
            let name = parse_attr(line, "data-name").unwrap_or("");
            let cx: f64 = parse_attr(line, "data-cx-mm").unwrap().parse().unwrap();
            let cy: f64 = parse_attr(line, "data-cy-mm").unwrap().parse().unwrap();
            if name == "Panorama Point" && panorama_mm.is_none() {
                panorama_mm = Some((cx, cy));
            } else if name == "Myrtle Falls" && myrtle_mm.is_none() {
                myrtle_mm = Some((cx, cy));
            }
        }
    }
    let (p1, p2) = (
        panorama_mm.expect("Panorama Point landmark in SVG"),
        myrtle_mm.expect("Myrtle Falls landmark in SVG"),
    );
    let measured_mm = ((p2.0 - p1.0).powi(2) + (p2.1 - p1.1).powi(2)).sqrt();
    let find_landmark_geo = |target: &str| {
        dataset
            .overlays
            .iter()
            .find(|f| f.label.as_deref() == Some(target))
            .and_then(|f| match f.geometry {
                gis_core::facade::GeoGeometry::Point(pt) => Some(pt),
                _ => None,
            })
            .unwrap()
    };
    let g1 = find_landmark_geo("Panorama Point");
    let g2 = find_landmark_geo("Myrtle Falls");
    let utm_to_wgs = CrsTransform::new("EPSG:32610", "EPSG:4326").unwrap();
    let (lon1, lat1) = utm_to_wgs.forward(g1.0, g1.1).unwrap();
    let (lon2, lat2) = utm_to_wgs.forward(g2.0, g2.1).unwrap();
    let true_ground_m =
        CrsTransform::geodesic_wgs84(LonLat::new(lon1, lat1), LonLat::new(lon2, lat2))
            .unwrap()
            .distance_m;
    let expected_landmark_mm = true_ground_m * 1000.0 / scale_denom;
    assert!(
        (measured_mm - expected_landmark_mm).abs() < 0.25,
        "Panorama Point -> Myrtle Falls measured {measured_mm:.3} mm vs true scale {expected_landmark_mm:.3} mm ({true_ground_m:.1} m at 1:{scale_denom})"
    );

    // 5. Decode exported PNG and verify non-blank content with overlays and labels.
    let png_bytes = std::fs::read(&export_png).unwrap();
    if let Ok(preview_dir) = std::env::var("W33_GEOMAP_IMAGE_DIR") {
        let dir = PathBuf::from(preview_dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("mt_rainier_print_map.png"), &png_bytes).unwrap();
        std::fs::write(dir.join("mt_rainier_print_map.svg"), svg.as_bytes()).unwrap();
    }
    let decoded = decode_png(&png_bytes, 16_000_000).expect("decode exported PNG");
    assert_eq!(
        (decoded.width, decoded.height),
        (3508, 2480),
        "default A4 Landscape export must be exact 300 dpi (3508x2480)"
    );
    let phys_dpi = parse_png_phys_dpi(&png_bytes).expect("PNG must carry pHYs DPI metadata");
    assert!(
        (phys_dpi - 300.0).abs() < 0.5,
        "expected PNG pHYs DPI ~300, got {phys_dpi:.2}"
    );
    // Verify anti-aliased Inter lettering in header band (both dark ink pixels AND smooth intermediate blended pixels).
    let mut dark_header_px = 0usize;
    let mut aa_header_px = 0usize;
    for y in 120..300 {
        for x in 140..1400 {
            let [r, g, b, _] = decoded.pixel(x, y);
            let luma = (u32::from(r) * 299 + u32::from(g) * 587 + u32::from(b) * 114) / 1000;
            if luma < 70 {
                dark_header_px += 1;
            } else if (80..225).contains(&luma) {
                aa_header_px += 1;
            }
        }
    }
    assert!(
        dark_header_px > 4_000 && aa_header_px > 1_000,
        "expected anti-aliased Inter lettering in 300 dpi PNG (dark={dark_header_px}, aa={aa_header_px})"
    );

    // 6. Test SHEET window button: set custom title, subtitle, credit, and chosen 150 dpi.
    click_ui_rect(&mut app, geo_btn("SHEET"));
    assert_eq!(
        app.project_prompt().map(|(t, _, _)| t),
        Some("Print Map Sheet Setup")
    );
    // First test invalid DPI fails closed and keeps prompt open.
    let bad_sheet = "title=Bad | dpi=9999";
    let existing_len = app
        .project_prompt()
        .map_or(0, |(_, txt, _)| txt.chars().count());
    for _ in 0..existing_len {
        app.handle_event(HostEvent::TextBackspace).unwrap();
    }
    for ch in bad_sheet.chars() {
        app.handle_event(HostEvent::TextChar(ch)).unwrap();
    }
    app.handle_event(HostEvent::TextEnter).unwrap();
    assert!(
        app.project_prompt().and_then(|(_, _, err)| err).is_some(),
        "invalid DPI must report error in SHEET prompt"
    );

    // Now enter valid custom title, subtitle, credit, and 150 dpi.
    let custom_sheet = "title=Paradise Sector Sheet | subtitle=Cascade Alpine Topographic Study | credit=Broadsword Field Survey 2026 | dpi=150";
    let cur_len = app
        .project_prompt()
        .map_or(0, |(_, txt, _)| txt.chars().count());
    for _ in 0..cur_len {
        app.handle_event(HostEvent::TextBackspace).unwrap();
    }
    for ch in custom_sheet.chars() {
        app.handle_event(HostEvent::TextChar(ch)).unwrap();
    }
    app.handle_event(HostEvent::TextEnter).unwrap();
    assert!(app.project_prompt().is_none(), "valid SHEET entry must close prompt");

    let custom_svg_path = out_dir.join("custom_150dpi.svg");
    let custom_png_path = out_dir.join("custom_150dpi.png");
    click_ui_rect(&mut app, GEO_EXPORT_SVG_BTN);
    replace_prompt_text(&mut app, &custom_svg_path.display().to_string());
    app.handle_event(HostEvent::TextEnter).unwrap();
    assert!(!app.path_requests.is_active());
    let custom_svg = std::fs::read_to_string(&custom_svg_path).unwrap();
    let custom_png = std::fs::read(&custom_png_path).unwrap();
    let custom_decoded = decode_png(&custom_png, 16_000_000).expect("decode 150 dpi PNG");
    assert_eq!(
        (custom_decoded.width, custom_decoded.height),
        (1754, 1240),
        "150 dpi A4 Landscape must be 1754x1240"
    );
    let custom_dpi = parse_png_phys_dpi(&custom_png).expect("150 dpi PNG pHYs");
    assert!((custom_dpi - 150.0).abs() < 0.5);
    assert!(custom_svg.contains("data-dpi=\"150\""));
    assert!(custom_svg.contains("data-text=\"Paradise Sector Sheet\""));
    assert!(custom_svg.contains("data-text=\"Cascade Alpine Topographic Study\""));
    assert!(custom_svg.contains("data-text=\"Broadsword Field Survey 2026\""));
    if let Ok(preview_dir) = std::env::var("W33_GEOMAP_IMAGE_DIR") {
        let dir = PathBuf::from(preview_dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("mt_rainier_custom_sheet_150dpi.png"), &custom_png).unwrap();
    }

    let _ = std::fs::remove_dir_all(&out_dir);
}

#[test]
fn geo_print_map_dynamic_legend_distinct_overlay_and_long_filename_credit() {
    use desktop_studio::geo_real_import::append_vector_overlay;

    let data_dir = fixture_dir();
    let dem_src = data_dir.join("mt_rainier_patch_utm10n.tif");
    let osm_src = data_dir.join("mt_rainier_patch_features.osm");
    let tmp_dir = unique_temp_path("legend_and_long_credit");
    std::fs::create_dir_all(&tmp_dir).unwrap();

    // 1. Bare DEM with NO overlays: legend must omit undrawn classes.
    let bare_cfg = GeoImportConfig::new(&dem_src, Vec::new());
    let bare_ds = import_geo_dataset(&bare_cfg).expect("import bare DEM");
    let bare_map = export_print_map(&bare_ds, &PrintMapOptions::default()).expect("bare print map");
    let legend_start = bare_map.svg_text.find("<g id=\"legend\">").unwrap();
    let legend_end = legend_start + bare_map.svg_text[legend_start..].find("</g>").unwrap();
    let bare_legend = &bare_map.svg_text[legend_start..legend_end];
    for drawn in ["Major contour", "Minor contour", "WGS84 grid"] {
        assert!(
            bare_legend.contains(drawn),
            "bare DEM legend must include {drawn:?}"
        );
    }
    for undrawn in [
        "Primary road",
        "Minor road / trail",
        "Waterway",
        "Building",
        "Meadow / open area",
        "Boundary / path",
        "Landmark / POI",
    ] {
        assert!(
            !bare_legend.contains(undrawn),
            "bare DEM legend must omit undrawn class {undrawn:?}"
        );
    }
    assert!(bare_legend.contains("OVERLAYS: none"));

    // 2. Adding a distinct new feature increments counts, while re-adding the same file adds 0.
    let (with_osm, added_osm) = append_vector_overlay(&bare_ds, &osm_src).unwrap();
    assert_eq!(added_osm, 9);
    let (with_osm_again, added_dup) = append_vector_overlay(&with_osm, &osm_src).unwrap();
    assert_eq!(added_dup, 0);
    assert_eq!(with_osm_again.overlays.len(), 9);

    let extra_geojson = tmp_dir.join(
        "very_long_openstreetmap_extract_mt_rainier_national_park_paradise_ridge_additional_viewpoint_features_v2026_final.geojson",
    );
    std::fs::write(
        &extra_geojson,
        r#"{"type":"FeatureCollection","features":[{"type":"Feature","properties":{"name":"Alta Vista"},"geometry":{"type":"Point","coordinates":[-121.7375,46.7865]}}]}"#,
    )
    .unwrap();
    let (with_extra, added_extra) = append_vector_overlay(&with_osm_again, &extra_geojson).unwrap();
    assert_eq!(added_extra, 1);
    assert_eq!(with_extra.overlay_count(VectorOverlayKind::Landmark), 3);

    // 3. Long DEM and overlay filenames: data credit must wrap/shorten and never cross sidebar_x (214 mm).
    let long_dem = tmp_dir.join(
        "very_long_survey_name_pacific_northwest_cascade_range_mt_rainier_paradise_sector_usgs_3dep_1m_utm10n_2026_clipped.tif",
    );
    std::fs::copy(&dem_src, &long_dem).unwrap();
    let long_cfg = GeoImportConfig::new(&long_dem, vec![osm_src.clone(), extra_geojson.clone()]);
    let long_ds = import_geo_dataset(&long_cfg).expect("import long-filename dataset");
    let long_map = export_print_map(&long_ds, &PrintMapOptions::default()).expect("long-filename map");

    let credit_start = long_map.svg_text.find("<g id=\"data-credit\">").unwrap();
    let credit_end = credit_start + long_map.svg_text[credit_start..].find("</g>").unwrap();
    let credit_block = &long_map.svg_text[credit_start..credit_end];
    let mut line_count = 0usize;
    for line in credit_block.lines() {
        if line.contains("data-label=\"1\"") {
            let x: f64 = parse_attr(line, "data-x-mm").unwrap().parse().unwrap();
            let y: f64 = parse_attr(line, "data-y-mm").unwrap().parse().unwrap();
            let w: f64 = parse_attr(line, "data-width-mm").unwrap().parse().unwrap();
            assert!(
                x + w < 212.0,
                "long-filename credit line crosses sidebar divider (right={:.2} mm): {line}",
                x + w
            );
            assert!(
                y > 185.0 && y < 201.0,
                "credit line y={y:.2} mm must stay inside footer box (185..201 mm)"
            );
            line_count += 1;
        }
    }
    assert!(
        (1..=3).contains(&line_count),
        "expected 1..=3 wrapped credit lines, got {line_count}"
    );
    assert!(
        credit_block.contains("metres (unit not stated in file)"),
        "long-filename credit must retain elevation unit note"
    );
    assert!(!long_map.svg_text.contains("raw m assumed"));

    // 4. Open project name becomes default map title when no custom title is set.
    let mut proj_app = DesktopStudioApp::new_cpu_preview();
    let proj_path = tmp_dir.join("cascade_field_survey.bssession");
    proj_app.save_project_as(&proj_path).unwrap();
    proj_app.import_dem_from_path(&dem_src).unwrap();
    let proj_opts = proj_app.geo_print_options();
    assert_eq!(proj_opts.title.as_deref(), Some("Cascade Field Survey"));
    assert_eq!(proj_opts.dpi, 300);

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn geo_rectangular_dem_preserves_aspect_ratio_heights_and_legacy_levels() {
    use desktop_studio::modes_ui::document_buttons;
    use desktop_studio::studio_shell::StudioId;
    use desktop_studio::win32_host::HostEvent;
    use gis_core::DemGrid;
    use gis_core::facade::GeoRaster;

    let tmp_dir = unique_temp_path("rect_dem");
    std::fs::create_dir_all(&tmp_dir).unwrap();

    // Test both wide (2:1) and tall (1:2) rectangular DEMs.
    for &(label, ncols, nrows) in &[("wide_2to1", 97usize, 49usize), ("tall_1to2", 49usize, 97usize)] {
        let mut data = Vec::with_capacity(ncols * nrows);
        for r in 0..nrows {
            let v = r as f64 / (nrows - 1) as f64;
            for c in 0..ncols {
                let u = c as f64 / (ncols - 1) as f64;
                let elev = 1200.0
                    + 260.0 * (u * std::f64::consts::PI).sin() * (v * std::f64::consts::PI).sin()
                    + 85.0 * u
                    + 45.0 * v;
                data.push(elev);
            }
        }
        let grid = DemGrid {
            ncols,
            nrows,
            xllcorner: 595_600.0,
            yllcorner: 5_181_050.0,
            cellsize: 30.0,
            nodata: -9999.0,
            data,
        };
        let tif_path = tmp_dir.join(format!("{label}.tif"));
        GeoRaster::from_dem_grid(&grid, "EPSG:32610")
            .unwrap()
            .write_geotiff(&tif_path)
            .unwrap();

        let mut app = DesktopStudioApp::new_cpu_preview();
        app.select_studio(StudioId::Geo);
        let import_btn = document_buttons(StudioId::Geo)
            .iter()
            .find(|b| b.label == "IMPORT")
            .unwrap()
            .rect;
        click_ui_rect(&mut app, import_btn);
        replace_prompt_text(&mut app, &tif_path.display().to_string());
        app.handle_event(HostEvent::TextEnter).unwrap();
        assert!(
            !app.path_requests.is_active(),
            "{label} import failed: {:?}",
            app.path_requests.error()
        );

        let dataset = app.imported_geo_dataset().unwrap().clone();
        let expected_aspect = dataset.ground_width_m / dataset.ground_height_m;
        let exported_lvl = app.export_playable_level(label);
        let (wx, wz) = exported_lvl.terrain_world_extent();
        let actual_aspect = f64::from(wx) / f64::from(wz);
        assert!(
            (actual_aspect - expected_aspect).abs() < 0.01,
            "{label}: world extent ({wx} x {wz}) aspect {actual_aspect:.4} != DEM aspect {expected_aspect:.4}"
        );
        assert!(
            (wx.max(wz) - 96.0).abs() < 1e-3,
            "{label}: longest axis should be 96 m, got ({wx}, {wz})"
        );
        assert!(exported_lvl.terrain_world_size_z.is_some());

        // Round-trip BSLEVEL 1 text and verify PlayableGame proportions + < 0.1 m elevation accuracy.
        let level_text = exported_lvl.to_text().unwrap();
        assert!(level_text.contains("world_size_z,"));
        let reloaded = PlayableLevel::from_text(&level_text).unwrap();
        assert_eq!(reloaded.terrain_world_extent(), (wx, wz));

        let game = PlayableGame::from_level(Some(&reloaded), false);
        assert_eq!(game.terrain_world_extent(), (wx, wz));
        assert_eq!(game.terrain_field().world_extent(), (wx, wz));

        let mut doc = LiveDocument::new();
        let handoff = build_game_terrain_handoff(&dataset, &mut doc).unwrap();
        assert_eq!(handoff.mapping.world_extent(), (wx, wz));
        let report = verify_terrain_elevation_accuracy(&dataset, &handoff, &game, 17, 0.1)
            .expect("rectangular DEM game-runtime elevation accuracy < 0.1 m");
        assert!(
            report.max_abs_err_m < 0.1,
            "{label}: max terrain err {:.4} m >= 0.1 m",
            report.max_abs_err_m
        );
    }

    // Verify older saved BSLEVEL 1 files (without world_size_z) still open identically unchanged.
    let legacy_text = "\
BSLEVEL 1
world,legacy_ridge,96.000000,10.000000,0.000000,12.000000,0.000000
heightfield,3,3
hf_row,0,10.000000,11.000000,12.000000
hf_row,1,11.000000,14.000000,13.000000
hf_row,2,12.000000,13.000000,15.000000
entity,1,spawn,entry,0.000000,14.000000,0.000000,0.000000,0.000000
";
    let legacy = PlayableLevel::from_text(legacy_text).expect("open legacy BSLEVEL 1");
    assert_eq!(legacy.terrain_world_size, 96.0);
    assert_eq!(legacy.terrain_world_size_z, None);
    assert_eq!(legacy.terrain_world_extent(), (96.0, 96.0));
    let reserialized = legacy.to_text().unwrap();
    assert!(
        !reserialized.contains("world_size_z"),
        "legacy square level must not emit world_size_z"
    );
    let legacy_game = PlayableGame::from_level(Some(&legacy), false);
    assert_eq!(legacy_game.terrain_world_extent(), (96.0, 96.0));
    assert!((legacy_game.terrain_height_at(0.0, 0.0) - 14.0).abs() < 1e-3);

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn geo_overlay_and_export_errors_leave_open_map_unchanged() {
    use desktop_studio::modes_ui::{GEO_EXPORT_SVG_BTN, document_buttons};
    use desktop_studio::studio_shell::StudioId;
    use desktop_studio::win32_host::HostEvent;

    let data_dir = fixture_dir();
    let dem_path = data_dir.join("mt_rainier_patch_utm10n.tif");
    let valid_geojson = data_dir.join("mt_rainier_patch_features.geojson");
    let tmp_dir = unique_temp_path("geo_errors");
    std::fs::create_dir_all(&tmp_dir).unwrap();

    let geo_btn = |label: &str| {
        document_buttons(StudioId::Geo)
            .iter()
            .find(|b| b.label == label)
            .unwrap()
            .rect
    };

    // 1. Clicking OVERLAY before importing a DEM reports a clear error and opens no prompt.
    let mut fresh = DesktopStudioApp::new_cpu_preview();
    fresh.select_studio(StudioId::Geo);
    click_ui_rect(&mut fresh, geo_btn("OVERLAY"));
    assert!(
        fresh.mode_status.contains("Import a GeoTIFF DEM first"),
        "expected status error, got: {}",
        fresh.mode_status
    );
    assert!(!fresh.path_requests.is_active());

    // 2. Import DEM + valid GeoJSON overlay, then snapshot state.
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::Geo);
    click_ui_rect(&mut app, geo_btn("IMPORT"));
    replace_prompt_text(&mut app, &dem_path.display().to_string());
    app.handle_event(HostEvent::TextEnter).unwrap();
    click_ui_rect(&mut app, geo_btn("OVERLAY"));
    replace_prompt_text(&mut app, &valid_geojson.display().to_string());
    app.handle_event(HostEvent::TextEnter).unwrap();
    assert!(!app.path_requests.is_active());

    let before_overlays = app.imported_geo_dataset().unwrap().overlays.len();
    let before_svg = app
        .workspace
        .context
        .doc
        .db
        .get_by_uri("geo://maps/mt_rainier_patch_utm10n_print.svg")
        .unwrap()
        .payload
        .clone();
    let before_level = app.export_playable_level("snap");

    // 3. Corrupt overlay file -> reports error and leaves open map unchanged.
    let corrupt_path = tmp_dir.join("corrupt.geojson");
    std::fs::write(&corrupt_path, b"{not valid json!!!").unwrap();
    click_ui_rect(&mut app, geo_btn("OVERLAY"));
    replace_prompt_text(&mut app, &corrupt_path.display().to_string());
    app.handle_event(HostEvent::TextEnter).unwrap();
    assert!(app.path_requests.is_active());
    assert!(app.path_requests.error().is_some());
    app.handle_event(HostEvent::TextEscape).unwrap();
    assert_eq!(
        app.imported_geo_dataset().unwrap().overlays.len(),
        before_overlays
    );
    assert_eq!(app.export_playable_level("snap"), before_level);
    assert_eq!(
        app.workspace
            .context
            .doc
            .db
            .get_by_uri("geo://maps/mt_rainier_patch_utm10n_print.svg")
            .unwrap()
            .payload,
        before_svg
    );

    // 4. Valid GeoJSON far outside DEM bounds (non-overlapping) -> reports error, map unchanged.
    let far_geojson = tmp_dir.join("paris_far.geojson");
    std::fs::write(
        &far_geojson,
        r#"{"type":"FeatureCollection","features":[{"type":"Feature","properties":{"name":"Paris"},"geometry":{"type":"Point","coordinates":[2.3522,48.8566]}}]}"#,
    )
    .unwrap();
    click_ui_rect(&mut app, geo_btn("OVERLAY"));
    replace_prompt_text(&mut app, &far_geojson.display().to_string());
    app.handle_event(HostEvent::TextEnter).unwrap();
    assert!(app.path_requests.is_active());
    let overlap_err = app
        .path_requests
        .error()
        .expect("non-overlapping overlay must show error")
        .to_owned();
    assert!(overlap_err.contains("does not overlap"), "{overlap_err}");
    app.handle_event(HostEvent::TextEscape).unwrap();
    assert_eq!(
        app.imported_geo_dataset().unwrap().overlays.len(),
        before_overlays
    );
    assert_eq!(app.export_playable_level("snap"), before_level);

    // 5. Empty GeoJSON -> reports error, map unchanged.
    let empty_geojson = tmp_dir.join("empty.geojson");
    std::fs::write(
        &empty_geojson,
        r#"{"type":"FeatureCollection","features":[]}"#,
    )
    .unwrap();
    let empty_err = app
        .add_geo_overlay_from_path(&empty_geojson)
        .expect_err("empty overlay must fail");
    assert!(empty_err.contains("no valid features"), "{empty_err}");
    assert_eq!(
        app.imported_geo_dataset().unwrap().overlays.len(),
        before_overlays
    );

    // 6. Export to a location whose companion .png target is a directory -> error reported,
    //    no SVG left behind, open map unchanged.
    let blocked_svg = tmp_dir.join("blocked_sheet.svg");
    let blocked_png_dir = tmp_dir.join("blocked_sheet.png");
    std::fs::create_dir(&blocked_png_dir).unwrap();
    click_ui_rect(&mut app, GEO_EXPORT_SVG_BTN);
    replace_prompt_text(&mut app, &blocked_svg.display().to_string());
    app.handle_event(HostEvent::TextEnter).unwrap();
    assert!(app.path_requests.is_active());
    let export_err = app
        .path_requests
        .error()
        .expect("blocked PNG target must report error")
        .to_owned();
    assert!(export_err.contains("directory"), "{export_err}");
    assert!(!blocked_svg.exists(), "must not leave partial SVG behind");
    app.handle_event(HostEvent::TextEscape).unwrap();
    assert_eq!(
        app.imported_geo_dataset().unwrap().overlays.len(),
        before_overlays
    );

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn geo_scratch_write_failure_is_reported_not_ignored() {
    const CHILD_VAR: &str = "GEO_REAL_E2E_SCRATCH_FAIL_CHILD";
    if std::env::var_os(CHILD_VAR).is_none() {
        let dir = unique_temp_path("scratch_fail");
        std::fs::create_dir_all(&dir).unwrap();
        let blocker = dir.join("regular-file");
        std::fs::write(&blocker, b"block").unwrap();
        let blocked = blocker.join("scratch");
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "geo_scratch_write_failure_is_reported_not_ignored",
                "--nocapture",
            ])
            .env(CHILD_VAR, "1")
            .env("FORGE_SCRATCH_DIR", &blocked)
            .output()
            .unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            output.status.success(),
            "child test failed:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let dem_path = fixture_dir().join("mt_rainier_patch_utm10n.tif");
    let mut app = DesktopStudioApp::new_cpu_preview();
    let err = app
        .import_dem_from_path(&dem_path)
        .expect_err("scratch write failure must be reported instead of ignored");
    assert!(
        err.contains("scratch") || err.contains("failed to write"),
        "unexpected error: {err}"
    );
    assert!(
        !app.has_imported_geo_dataset(),
        "failed import must not leave open imported dataset"
    );
}
