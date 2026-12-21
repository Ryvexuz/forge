//! Integration tests for IW5-B `project_docs::geo_scene` fail-closed,
//! two-phase atomic Geo Studio project-document persistence.

use desktop_studio::project_docs::geo_scene;

use std::collections::BTreeMap;
use std::path::PathBuf;

use asset_db::AssetKind;
use desktop_studio::geo_real_import::{
    PrintMapOptions, default_fixture_config, import_geo_dataset,
};
use desktop_studio::studio_shell::GeoStudioState;
use desktop_studio::{DesktopStudioApp, StudioSessionData};
use geo_scene::{
    DOC_KEY, FORMAT_TAG, FORMAT_VERSION, GeoLayerMetadata, GeoSceneBounds, GeoTerrainExportFlags,
    GeoVectorLayerMeta, LAYER_METADATA_URI, MAX_PAYLOAD_BYTES, capture, dirty_digest, install,
    layer_metadata, prepare, reset, set_layer_metadata,
};

fn assert_geo_eq(actual: &GeoStudioState, expected: &GeoStudioState) {
    assert_eq!(actual.preset_idx, expected.preset_idx);
    assert_eq!(
        actual.elevation_scale.to_bits(),
        expected.elevation_scale.to_bits()
    );
    assert_eq!(actual.seed, expected.seed);
    assert_eq!(actual.loaded_dem_name, expected.loaded_dem_name);
    assert_eq!(actual.last_dem_dims, expected.last_dem_dims);
    assert_eq!(actual.last_svg_bytes, expected.last_svg_bytes);
}

fn sample_layer_metadata() -> GeoLayerMetadata {
    GeoLayerMetadata {
        crs_label: "EPSG:32610".to_owned(),
        bounds: Some(GeoSceneBounds::new(
            592_000.0,
            5_185_000.0,
            597_000.0,
            5_190_000.0,
        )),
        contour_interval_m: Some(25.5),
        terrain_export: GeoTerrainExportFlags {
            export_svg: true,
            export_png: true,
            export_game_terrain: true,
            include_contours: true,
            include_vector_overlays: true,
        },
        vector_layers: vec![
            GeoVectorLayerMeta {
                name: "osm_roads".to_owned(),
                kind: "road".to_owned(),
                feature_count: 14,
                visible: true,
            },
            GeoVectorLayerMeta {
                name: "glacial_streams".to_owned(),
                kind: "waterway".to_owned(),
                feature_count: 6,
                visible: false,
            },
        ],
    }
}

fn make_authored_app() -> DesktopStudioApp {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.workspace.interactive.geo.cycle_preset(); // volcanic_caldera (1)
    app.workspace.interactive.geo.adjust_elevation(13.375); // 27.375
    app.workspace.interactive.geo.seed = 98_765_432;
    app.workspace.interactive.geo.loaded_dem_name = "mt_rainier_patch".to_owned();
    app.workspace.interactive.geo.last_dem_dims = (65, 65);
    app.workspace.interactive.geo.last_svg_bytes = 48_192;
    set_layer_metadata(&mut app, Some(&sample_layer_metadata())).expect("set layer metadata");
    app
}

fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[test]
fn constants_and_default_app_capture_none() {
    assert_eq!(DOC_KEY, "geo_scene");
    assert_eq!(FORMAT_TAG, "broadsword.geo_scene");
    assert_eq!(FORMAT_VERSION, 1);
    assert_eq!(MAX_PAYLOAD_BYTES, 2 * 1024 * 1024);

    let app = DesktopStudioApp::new_cpu_preview();
    assert_eq!(layer_metadata(&app).expect("default metadata"), None);
    assert_eq!(capture(&app).expect("capture default"), None);
    assert_eq!(dirty_digest(&app).expect("digest default"), None);
}

#[test]
fn full_roundtrip_through_studio_session_data() {
    let app = make_authored_app();
    let expected_geo = app.workspace.interactive.geo.clone();
    let expected_meta = sample_layer_metadata();

    let payload = capture(&app)
        .expect("capture authored geo scene")
        .expect("authored geo scene must capture Some");
    let payload_repeat = capture(&app)
        .expect("repeat capture")
        .expect("repeat must capture Some");
    assert_eq!(payload, payload_repeat, "capture must be deterministic");

    let orig_digest = dirty_digest(&app)
        .expect("orig digest")
        .expect("authored geo scene must produce digest");
    assert!(
        is_sha256_hex(&orig_digest),
        "dirty_digest must be 64-char lowercase hex, got `{orig_digest}`"
    );

    // Roundtrip through StudioSessionData BSSESSION 6 envelope.
    let mut session = app.capture_session();
    session
        .set_studio_doc(DOC_KEY, payload.clone())
        .expect("set_studio_doc geo_scene");
    let encoded_session = session.to_text();
    let decoded_session =
        StudioSessionData::from_text(&encoded_session).expect("decode BSSESSION 6");
    let stored_payload = decoded_session
        .studio_doc(DOC_KEY)
        .expect("geo_scene doc must survive StudioSessionData roundtrip");
    assert_eq!(stored_payload, payload);

    // Phase 1: Pure prepare without mutating target app.
    let prepared = prepare(stored_payload).expect("prepare roundtripped geo_scene");
    assert_geo_eq(prepared.geo_state(), &expected_geo);
    assert_eq!(prepared.layer_metadata(), Some(&expected_meta));

    // Phase 2: Infallible install into fresh DesktopStudioApp.
    let mut reopened = DesktopStudioApp::new_cpu_preview();
    install(&mut reopened, prepared);

    assert_geo_eq(&reopened.workspace.interactive.geo, &expected_geo);
    assert_eq!(
        layer_metadata(&reopened).expect("reopened metadata"),
        Some(expected_meta)
    );
    assert_eq!(
        capture(&reopened).expect("re-capture").as_deref(),
        Some(payload.as_str())
    );
    assert_eq!(
        dirty_digest(&reopened).expect("reopened digest"),
        Some(orig_digest)
    );
}

#[test]
fn interactive_only_and_metadata_only_roundtrips() {
    // 1. Interactive-only edit (no layer metadata).
    let mut app_interactive = DesktopStudioApp::new_cpu_preview();
    app_interactive.workspace.interactive.geo.cycle_preset();
    app_interactive.workspace.interactive.geo.cycle_preset(); // river_canyon (2)
    app_interactive.workspace.interactive.geo.elevation_scale = 42.5;
    app_interactive.workspace.interactive.geo.seed = 777;
    app_interactive.workspace.interactive.geo.last_dem_dims = (33, 33);
    app_interactive.workspace.interactive.geo.last_svg_bytes = 9_001;
    let expected_geo = app_interactive.workspace.interactive.geo.clone();

    let payload = capture(&app_interactive)
        .expect("capture interactive-only")
        .expect("must capture Some");
    let prepared = prepare(&payload).expect("prepare interactive-only");
    assert!(prepared.layer_metadata().is_none());

    // Installing into an app that previously had layer metadata clears stale metadata.
    let mut target = make_authored_app();
    install(&mut target, prepared);
    assert_geo_eq(&target.workspace.interactive.geo, &expected_geo);
    assert_eq!(layer_metadata(&target).expect("cleared metadata"), None);
    assert_eq!(
        capture(&target)
            .expect("re-capture interactive-only")
            .as_deref(),
        Some(payload.as_str())
    );

    // 2. Layer-metadata-only edit (default GeoStudioState, WKT CRS + EPSG:4326 check).
    let mut app_meta_only = DesktopStudioApp::new_cpu_preview();
    let wkt_meta = GeoLayerMetadata {
        crs_label: r#"GEOGCS["WGS 84",DATUM["WGS_1984",SPHEROID["WGS 84",6378137,298.257223563]]]"#
            .to_owned(),
        bounds: Some(GeoSceneBounds::new(-121.9, 46.7, -121.5, 47.0)),
        contour_interval_m: None,
        terrain_export: GeoTerrainExportFlags {
            export_svg: true,
            export_png: false,
            export_game_terrain: false,
            include_contours: true,
            include_vector_overlays: false,
        },
        vector_layers: Vec::new(),
    };
    set_layer_metadata(&mut app_meta_only, Some(&wkt_meta)).expect("set WKT metadata");

    let meta_payload = capture(&app_meta_only)
        .expect("capture metadata-only")
        .expect("metadata-only must capture Some");
    let meta_prepared = prepare(&meta_payload).expect("prepare metadata-only");
    let mut reopened = DesktopStudioApp::new_cpu_preview();
    install(&mut reopened, meta_prepared);
    assert_geo_eq(
        &reopened.workspace.interactive.geo,
        &GeoStudioState::default(),
    );
    assert_eq!(
        layer_metadata(&reopened).expect("restored WKT metadata"),
        Some(wkt_meta)
    );
}

#[test]
fn real_geotiff_fixture_builds_and_roundtrips_layer_metadata() {
    let forge_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("forge root")
        .to_path_buf();
    let cfg = default_fixture_config(&forge_root)
        .expect("Mt. Rainier GeoTIFF + GeoJSON fixture must exist");
    let dataset = import_geo_dataset(&cfg).expect("import real GeoTIFF fixture");

    let opts = PrintMapOptions {
        contour_interval_m: Some(50.0),
        ..PrintMapOptions::default()
    };
    let flags = GeoTerrainExportFlags {
        export_svg: true,
        export_png: true,
        export_game_terrain: true,
        include_contours: true,
        include_vector_overlays: true,
    };
    let meta = GeoLayerMetadata::from_real_dataset(&dataset, &opts, flags)
        .expect("build GeoLayerMetadata from real dataset");
    assert_eq!(meta.crs_label, "EPSG:32610");
    assert_eq!(
        meta.bounds,
        Some(GeoSceneBounds::from_gis_bounds(dataset.bounds))
    );
    assert_eq!(meta.contour_interval_m, Some(50.0));
    assert!(!meta.vector_layers.is_empty());

    let mut app = DesktopStudioApp::new_cpu_preview();
    app.workspace.interactive.geo.loaded_dem_name = dataset.name.clone();
    app.workspace.interactive.geo.last_dem_dims = (dataset.raster.width(), dataset.raster.height());
    set_layer_metadata(&mut app, Some(&meta)).expect("store real dataset metadata");

    let payload = capture(&app)
        .expect("capture real dataset scene")
        .expect("must capture Some");
    let prepared = prepare(&payload).expect("prepare real dataset scene");
    assert_eq!(prepared.layer_metadata(), Some(&meta));

    let mut reopened = DesktopStudioApp::new_cpu_preview();
    install(&mut reopened, prepared);
    assert_eq!(
        layer_metadata(&reopened).expect("reopened real meta"),
        Some(meta)
    );
    assert_eq!(
        dirty_digest(&reopened).expect("reopened real digest"),
        dirty_digest(&app).expect("orig real digest")
    );
}

#[test]
fn reset_restores_clean_defaults_and_clears_metadata() {
    let mut app = make_authored_app();
    assert!(capture(&app).expect("capture dirty").is_some());
    assert!(dirty_digest(&app).expect("digest dirty").is_some());
    assert!(layer_metadata(&app).expect("dirty metadata").is_some());

    reset(&mut app);

    assert_geo_eq(&app.workspace.interactive.geo, &GeoStudioState::default());
    assert_eq!(layer_metadata(&app).expect("metadata after reset"), None);
    assert_eq!(capture(&app).expect("capture after reset"), None);
    assert_eq!(dirty_digest(&app).expect("digest after reset"), None);
}

#[test]
fn dirty_digest_is_deterministic_and_tracks_every_field() {
    let mut app = DesktopStudioApp::new_cpu_preview();
    assert_eq!(dirty_digest(&app).expect("default"), None);

    app.workspace.interactive.geo.elevation_scale = 20.0;
    let d1 = dirty_digest(&app).expect("d1").expect("some");
    assert!(is_sha256_hex(&d1));
    assert_eq!(dirty_digest(&app).expect("d1 repeat"), Some(d1.clone()));

    app.workspace.interactive.geo.preset_idx = 1;
    let d2 = dirty_digest(&app).expect("d2").expect("some");
    assert_ne!(d1, d2);

    app.workspace.interactive.geo.seed = 1234;
    let d3 = dirty_digest(&app).expect("d3").expect("some");
    assert_ne!(d2, d3);

    app.workspace.interactive.geo.loaded_dem_name = "custom_dem".to_owned();
    let d4 = dirty_digest(&app).expect("d4").expect("some");
    assert_ne!(d3, d4);

    app.workspace.interactive.geo.last_dem_dims = (64, 64);
    let d5 = dirty_digest(&app).expect("d5").expect("some");
    assert_ne!(d4, d5);

    app.workspace.interactive.geo.last_svg_bytes = 1024;
    let d6 = dirty_digest(&app).expect("d6").expect("some");
    assert_ne!(d5, d6);

    let mut meta = sample_layer_metadata();
    set_layer_metadata(&mut app, Some(&meta)).expect("set meta");
    let d7 = dirty_digest(&app).expect("d7").expect("some");
    assert_ne!(d6, d7);

    // Negative zero normalization in bounds must yield identical digest.
    let mut meta_pos_zero = meta.clone();
    meta_pos_zero.bounds = Some(GeoSceneBounds::new(0.0, 0.0, 100.0, 100.0));
    set_layer_metadata(&mut app, Some(&meta_pos_zero)).expect("set +0.0 bounds");
    let d_pos_zero = dirty_digest(&app).expect("+0.0 digest").expect("some");

    let mut meta_neg_zero = meta.clone();
    meta_neg_zero.bounds = Some(GeoSceneBounds::new(-0.0, -0.0, 100.0, 100.0));
    set_layer_metadata(&mut app, Some(&meta_neg_zero)).expect("set -0.0 bounds");
    let d_neg_zero = dirty_digest(&app).expect("-0.0 digest").expect("some");
    assert_eq!(d_pos_zero, d_neg_zero);

    // Mutating export flag changes digest.
    meta.terrain_export.export_png = false;
    set_layer_metadata(&mut app, Some(&meta)).expect("toggle export_png");
    let d8 = dirty_digest(&app).expect("d8").expect("some");
    assert_ne!(d7, d8);

    // Clearing layer metadata restores d6.
    set_layer_metadata(&mut app, None).expect("clear layer metadata");
    assert_eq!(dirty_digest(&app).expect("restored d6"), Some(d6));
}

#[test]
fn prepare_fails_closed_on_malformed_unknown_version_float_and_control_char_payloads() {
    let sentinel = make_authored_app();
    let valid = capture(&sentinel)
        .expect("capture valid")
        .expect("valid payload");
    let before_geo = sentinel.workspace.interactive.geo.clone();
    let before_meta = layer_metadata(&sentinel).expect("before meta");
    let before_digest = dirty_digest(&sentinel).expect("before digest");

    assert!(prepare(&valid).is_ok());

    // Malformed, empty, non-object, truncated, trailing data, duplicate keys.
    for bad in [
        "",
        "   \n\t ",
        "not json at all",
        "{",
        "[]",
        "null",
        "123",
        "\"geo_scene\"",
        &format!("{valid} trailing"),
        &format!("{valid}{valid}"),
        r#"{"format":"broadsword.geo_scene","format":"broadsword.geo_scene"}"#,
    ] {
        assert!(prepare(bad).is_err(), "expected rejection for {bad:?}");
    }

    for cut in [1, 10, valid.len() / 3, valid.len() / 2, valid.len() - 1] {
        assert!(
            prepare(&valid[..cut]).is_err(),
            "truncated payload (len={cut}) must fail closed"
        );
    }

    // Oversized payload and deep nesting cap.
    let oversized = " ".repeat(MAX_PAYLOAD_BYTES + 1);
    let err = prepare(&oversized).expect_err("oversized payload must fail");
    assert!(err.contains("exceeds limit"), "unexpected error: {err}");

    let deep = format!("{}{}", "[".repeat(32), "]".repeat(32));
    assert!(prepare(&deep).is_err(), "excessive JSON depth must fail");

    let must_reject = |label: &str, mutated: String| {
        assert_ne!(
            mutated, valid,
            "mutation `{label}` must actually modify payload"
        );
        assert!(
            prepare(&mutated).is_err(),
            "mutation `{label}` must fail closed: {mutated}"
        );
    };

    // Format and version rejections.
    must_reject(
        "wrong_format",
        valid.replace(FORMAT_TAG, "broadsword.other"),
    );
    must_reject("version_0", valid.replace("\"version\":1", "\"version\":0"));
    must_reject("version_2", valid.replace("\"version\":1", "\"version\":2"));
    must_reject(
        "version_float",
        valid.replace("\"version\":1", "\"version\":1.0"),
    );
    must_reject(
        "version_str",
        valid.replace("\"version\":1", "\"version\":\"1\""),
    );
    must_reject(
        "version_neg",
        valid.replace("\"version\":1", "\"version\":-1"),
    );

    // Unknown keys at every nesting level.
    must_reject(
        "unknown_root_key",
        valid.replace("\"version\":1", "\"version\":1,\"extra\":true"),
    );
    must_reject(
        "unknown_interactive_key",
        valid.replace("\"seed\":98765432", "\"seed\":98765432,\"rogue\":1"),
    );
    must_reject(
        "unknown_layer_metadata_key",
        valid.replace(
            "\"crs_label\":\"EPSG:32610\"",
            "\"crs_label\":\"EPSG:32610\",\"rogue\":false",
        ),
    );
    must_reject(
        "unknown_bounds_key",
        valid.replace("\"max_y\":5190000.0", "\"max_y\":5190000.0,\"z\":0.0"),
    );
    must_reject(
        "unknown_export_key",
        valid.replace("\"export_svg\":true", "\"export_svg\":true,\"extra\":false"),
    );
    must_reject(
        "unknown_vector_layer_key",
        valid.replace("\"visible\":true", "\"visible\":true,\"extra\":0"),
    );

    // Missing required keys.
    must_reject("missing_seed", valid.replace(",\"seed\":98765432", ""));
    must_reject(
        "missing_crs_label",
        valid.replace(",\"crs_label\":\"EPSG:32610\"", ""),
    );

    // Invalid floats / NaN / Infinity / out-of-bounds elevation & contour & bounds.
    must_reject(
        "elev_nan",
        valid.replace("\"elevation_scale\":27.375", "\"elevation_scale\":NaN"),
    );
    must_reject(
        "elev_inf",
        valid.replace("\"elevation_scale\":27.375", "\"elevation_scale\":Infinity"),
    );
    must_reject(
        "elev_neg_inf",
        valid.replace(
            "\"elevation_scale\":27.375",
            "\"elevation_scale\":-Infinity",
        ),
    );
    must_reject(
        "elev_overflow",
        valid.replace("\"elevation_scale\":27.375", "\"elevation_scale\":1e309"),
    );
    must_reject(
        "elev_zero",
        valid.replace("\"elevation_scale\":27.375", "\"elevation_scale\":0.0"),
    );
    must_reject(
        "elev_below_min",
        valid.replace("\"elevation_scale\":27.375", "\"elevation_scale\":0.5"),
    );
    must_reject(
        "elev_above_max",
        valid.replace("\"elevation_scale\":27.375", "\"elevation_scale\":80.5"),
    );
    must_reject(
        "contour_zero",
        valid.replace("\"contour_interval_m\":25.5", "\"contour_interval_m\":0.0"),
    );
    must_reject(
        "contour_neg",
        valid.replace("\"contour_interval_m\":25.5", "\"contour_interval_m\":-5.0"),
    );
    must_reject(
        "contour_nan",
        valid.replace("\"contour_interval_m\":25.5", "\"contour_interval_m\":NaN"),
    );
    must_reject(
        "contour_huge",
        valid.replace(
            "\"contour_interval_m\":25.5",
            "\"contour_interval_m\":250000.0",
        ),
    );
    must_reject(
        "bounds_inverted_x",
        valid.replace("\"min_x\":592000.0", "\"min_x\":599000.0"),
    );
    must_reject(
        "bounds_equal_y",
        valid.replace("\"min_y\":5185000.0", "\"min_y\":5190000.0"),
    );
    must_reject(
        "bounds_nan",
        valid.replace("\"max_x\":597000.0", "\"max_x\":NaN"),
    );
    must_reject(
        "bounds_epsg4326_bad_lat",
        valid.replace(
            "\"crs_label\":\"EPSG:32610\"",
            "\"crs_label\":\"EPSG:4326\"",
        ),
    );

    // Preset / dims / integer checks.
    must_reject(
        "preset_idx_oob",
        valid.replace("\"preset_idx\":1", "\"preset_idx\":3"),
    );
    must_reject(
        "preset_name_mismatch",
        valid.replace(
            "\"preset_name\":\"volcanic_caldera\"",
            "\"preset_name\":\"alpine_ridge\"",
        ),
    );
    must_reject(
        "dims_partial_zero",
        valid.replace("\"last_dem_dims\":[65,65]", "\"last_dem_dims\":[65,0]"),
    );
    must_reject(
        "dims_wrong_len",
        valid.replace("\"last_dem_dims\":[65,65]", "\"last_dem_dims\":[65]"),
    );
    must_reject(
        "seed_negative",
        valid.replace("\"seed\":98765432", "\"seed\":-42"),
    );

    // Control characters and invalid CRS / preset / layer strings.
    must_reject(
        "dem_name_nul",
        valid.replace(
            "\"loaded_dem_name\":\"mt_rainier_patch\"",
            "\"loaded_dem_name\":\"mt\\u0000rainier\"",
        ),
    );
    must_reject(
        "dem_name_newline",
        valid.replace(
            "\"loaded_dem_name\":\"mt_rainier_patch\"",
            "\"loaded_dem_name\":\"mt\\nrainier\"",
        ),
    );
    must_reject(
        "dem_name_empty",
        valid.replace(
            "\"loaded_dem_name\":\"mt_rainier_patch\"",
            "\"loaded_dem_name\":\"   \"",
        ),
    );
    must_reject(
        "crs_control_char",
        valid.replace(
            "\"crs_label\":\"EPSG:32610\"",
            "\"crs_label\":\"EPSG:32610\\t\"",
        ),
    );
    must_reject(
        "crs_bad_epsg_alpha",
        valid.replace("\"crs_label\":\"EPSG:32610\"", "\"crs_label\":\"EPSG:abc\""),
    );
    must_reject(
        "crs_bad_epsg_zero",
        valid.replace("\"crs_label\":\"EPSG:32610\"", "\"crs_label\":\"EPSG:0\""),
    );
    must_reject(
        "crs_leading_space",
        valid.replace(
            "\"crs_label\":\"EPSG:32610\"",
            "\"crs_label\":\" EPSG:32610\"",
        ),
    );
    must_reject(
        "crs_non_ascii_byte5_boundary",
        valid.replace("\"crs_label\":\"EPSG:32610\"", "\"crs_label\":\"ABCDé\""),
    );
    must_reject(
        "crs_non_ascii_epsg_suffix",
        valid.replace(
            "\"crs_label\":\"EPSG:32610\"",
            "\"crs_label\":\"EPSG:4326é\"",
        ),
    );
    must_reject(
        "crs_non_ascii_multibyte",
        valid.replace("\"crs_label\":\"EPSG:32610\"", "\"crs_label\":\"ééé\""),
    );
    must_reject(
        "vector_layer_bad_kind",
        valid.replace("\"kind\":\"road\"", "\"kind\":\"unknown_kind\""),
    );
    must_reject(
        "vector_layer_control_name",
        valid.replace("\"name\":\"osm_roads\"", "\"name\":\"osm\\u001froads\""),
    );

    // Confirm sentinel app was completely unmutated.
    assert_geo_eq(&sentinel.workspace.interactive.geo, &before_geo);
    assert_eq!(layer_metadata(&sentinel).expect("after meta"), before_meta);
    assert_eq!(
        dirty_digest(&sentinel).expect("after digest"),
        before_digest
    );
}

#[test]
fn capture_and_dirty_digest_fail_closed_on_invalid_in_memory_state() {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.workspace.interactive.geo.elevation_scale = f32::NAN;
    assert!(capture(&app).is_err());
    assert!(dirty_digest(&app).is_err());

    app.workspace.interactive.geo = GeoStudioState::default();
    app.workspace.interactive.geo.elevation_scale = f32::INFINITY;
    assert!(capture(&app).is_err());
    assert!(dirty_digest(&app).is_err());

    app.workspace.interactive.geo = GeoStudioState::default();
    app.workspace.interactive.geo.preset_idx = 9;
    assert!(capture(&app).is_err());
    assert!(dirty_digest(&app).is_err());

    app.workspace.interactive.geo = GeoStudioState::default();
    app.workspace.interactive.geo.loaded_dem_name = "bad\nname".to_owned();
    assert!(capture(&app).is_err());
    assert!(dirty_digest(&app).is_err());

    app.workspace.interactive.geo = GeoStudioState::default();
    app.workspace.interactive.geo.last_dem_dims = (0, 33);
    assert!(capture(&app).is_err());
    assert!(dirty_digest(&app).is_err());

    // Invalid metadata rejected by set_layer_metadata before storage.
    let mut bad_meta = sample_layer_metadata();
    bad_meta.contour_interval_m = Some(f64::NAN);
    assert!(set_layer_metadata(&mut app, Some(&bad_meta)).is_err());

    // Corrupted stored AssetDb metadata fails closed during capture & dirty_digest.
    app.workspace.interactive.geo = GeoStudioState::default();
    app.workspace.context.doc.db.upsert(
        LAYER_METADATA_URI,
        AssetKind::Generic,
        b"{not valid json".to_vec(),
        BTreeMap::new(),
    );
    assert!(layer_metadata(&app).is_err());
    assert!(capture(&app).is_err());
    assert!(dirty_digest(&app).is_err());

    // Non-ASCII CRS label splitting byte 5 must fail closed (no UTF-8 slice panic)
    // via set_layer_metadata and via corrupted stored AssetDb metadata.
    let mut bad_crs_meta = sample_layer_metadata();
    bad_crs_meta.crs_label = "ABCDé".to_owned();
    assert!(set_layer_metadata(&mut app, Some(&bad_crs_meta)).is_err());

    let corrupted_crs_json = r#"{"bounds":null,"contour_interval_m":null,"crs_label":"ABCDé","terrain_export":{"export_game_terrain":false,"export_png":false,"export_svg":true,"include_contours":true,"include_vector_overlays":false},"vector_layers":[]}"#;
    app.workspace.context.doc.db.upsert(
        LAYER_METADATA_URI,
        AssetKind::Generic,
        corrupted_crs_json.as_bytes().to_vec(),
        BTreeMap::new(),
    );
    let err = layer_metadata(&app).expect_err("non-ASCII stored crs_label must fail");
    assert!(err.contains("crs_label"), "unexpected error: {err}");
    assert!(capture(&app).is_err());
    assert!(dirty_digest(&app).is_err());
}
