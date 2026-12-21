//! IW7-F: Image/Color Management <-> Vector2D Proof Sheet Bridge integration tests.

#[path = "../src/image_color_sheet_bridge.rs"]
mod image_color_sheet_bridge;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use asset_db::{AssetDb, AssetKind, sha256_hex};
use color::ocio::{ViewTransform, WorkingSpace};
use color::wcag_contrast::{Conformance, MAX_CONTRAST_RATIO, MIN_CONTRAST_RATIO, TextSize};
use foundation::json::{JsonValue, parse_json};
use image_color_sheet_bridge::{
    AUDIT_CSV_FILE_NAME, DeltaEMetric, ImageColorSheetError, ImageColorSheetReport,
    ImageColorSheetSpec, MAX_CELL_GAP_PX, MAX_COLUMNS, MAX_DELTA_E_THRESHOLD, MAX_EXPOSURE_STOPS,
    MAX_LINEAR_RGB, MAX_MARGIN_PX, MAX_RASTER_BRIGHTNESS, MAX_RASTER_CONTRAST, MAX_SHEET_DIM,
    MAX_SHEET_NAME_LEN, MAX_STROKE_WIDTH, MAX_SWATCH_NAME_LEN, MAX_SWATCHES, MIN_EXPOSURE_STOPS,
    MIN_LINEAR_RGB, MIN_MARGIN_PX, MIN_RASTER_BRIGHTNESS, MIN_SHEET_DIM, MIN_STROKE_WIDTH,
    OVERLAY_SVG_FILE_NAME, PROOF_PNG_FILE_NAME, REPORT_JSON_FILE_NAME, REPORT_SCHEMA,
    SheetArtifactKind, SwatchSpec, run_image_color_sheet_bridge, sheet_uri_prefix,
    validate_sheet_name, validate_spec,
};
use mediaio::limits::DecodeLimits;
use mediaio::png::decode_png as mediaio_decode_png;
use vector2d::png::decode_png as vector_decode_png;
use vector2d::render::render as render_vector_scene;
use vector2d::svg::parse_svg;

/// Fresh, empty per-test scratch directory under the system temp dir.
fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "forge_image_color_sheet_bridge_{}_{tag}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

fn cleanup(dir: &Path) {
    let _ = fs::remove_dir_all(dir);
}

fn run(spec: &ImageColorSheetSpec, tag: &str) -> (PathBuf, AssetDb, ImageColorSheetReport) {
    let dir = scratch(tag);
    let mut db = AssetDb::new();
    let report = run_image_color_sheet_bridge(spec, &dir, &mut db).expect("bridge run");
    (dir, db, report)
}

fn dir_entries(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in fs::read_dir(&d).expect("read dir") {
            let p = e.expect("dir entry").path();
            if p.is_dir() {
                stack.push(p.clone());
            }
            out.push(p);
        }
    }
    out.sort();
    out
}

fn names_in(dir: &Path) -> BTreeSet<String> {
    fs::read_dir(dir)
        .expect("read dir")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect()
}

fn expect_rejected(spec: &ImageColorSheetSpec, tag: &str) -> ImageColorSheetError {
    let dir = scratch(tag);
    let mut db = AssetDb::new();
    let err = run_image_color_sheet_bridge(spec, &dir, &mut db).expect_err("must be rejected");
    assert_eq!(validate_spec(spec).err().as_ref(), Some(&err));
    assert!(
        dir_entries(&dir).is_empty(),
        "{tag}: nothing written on rejection"
    );
    assert_eq!(
        db.asset_count(),
        0,
        "{tag}: nothing registered on rejection"
    );
    assert!(!err.to_string().is_empty());
    cleanup(&dir);
    err
}

#[test]
fn happy_path_writes_registers_and_verifies_all_artifacts() {
    let spec = ImageColorSheetSpec::default();
    let (dir, db, report) = run(&spec, "happy");

    assert_eq!(report.sheet_name, spec.sheet_name);
    assert_eq!((report.width, report.height), (320, 224));
    assert_eq!(report.sheet_dir, dir.join(&spec.sheet_name));
    assert_eq!(report.delta_e_metric, DeltaEMetric::Ciede2000);
    assert_eq!(report.swatches.len(), 8);
    assert!(report.compliance.all_compliant);
    assert_eq!(report.compliance.total_swatches, 8);
    assert_eq!(report.compliance.passed_swatches, 8);
    assert_eq!(report.compliance.failed_swatches, 0);
    assert_eq!(report.compliance.delta_e_pass_count, 8);
    assert_eq!(report.compliance.wcag_pass_count, 8);
    assert_eq!(report.compliance.in_gamut_count, 8);
    assert!(report.compliance.max_observed_delta_e < 1.0);
    assert!(report.compliance.min_observed_wcag_contrast >= 4.5);

    // Exactly the four artifacts on disk, no leftover staging files.
    let expected_files: BTreeSet<String> = [
        OVERLAY_SVG_FILE_NAME,
        PROOF_PNG_FILE_NAME,
        AUDIT_CSV_FILE_NAME,
        REPORT_JSON_FILE_NAME,
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    assert_eq!(names_in(&report.sheet_dir), expected_files);

    // AssetDb registration & dependency edges.
    let kinds: Vec<SheetArtifactKind> = report.artifacts.iter().map(|a| a.kind).collect();
    assert_eq!(kinds, SheetArtifactKind::ALL);

    let prefix = sheet_uri_prefix(&spec.sheet_name);
    assert_eq!(prefix, "color_sheet://proof/studio_proof_v1");
    assert_eq!(db.asset_count(), 4);

    let overlay_art = report.artifact(SheetArtifactKind::OverlaySvg).expect("svg");
    let proof_art = report.artifact(SheetArtifactKind::ProofPng).expect("png");
    let csv_art = report.artifact(SheetArtifactKind::AuditCsv).expect("csv");
    let json_art = report
        .artifact(SheetArtifactKind::ComplianceJson)
        .expect("json");

    for art in &report.artifacts {
        let on_disk = fs::read(&art.path).expect("read artifact");
        assert_eq!(on_disk.len(), art.byte_len);
        assert_eq!(sha256_hex(&on_disk), art.sha256);
        let rec = db.get(art.asset_id).expect("registered");
        assert_eq!(rec.uri, art.uri);
        assert_eq!(rec.kind, art.kind.asset_kind());
        assert_eq!(rec.version, 1);
        assert_eq!(rec.payload.as_slice(), on_disk.as_slice());
        assert_eq!(rec.metadata["sha256"], art.sha256);
        assert_eq!(rec.metadata["format"], art.kind.format());
        assert_eq!(rec.metadata["sheet_name"], spec.sheet_name);
    }

    assert_eq!(
        db.get(proof_art.asset_id).expect("png").kind,
        AssetKind::Texture
    );
    assert_eq!(
        db.get(overlay_art.asset_id).expect("svg").kind,
        AssetKind::Scene
    );
    assert_eq!(
        db.dependencies(proof_art.asset_id),
        vec![overlay_art.asset_id]
    );
    let report_deps: BTreeSet<_> = db.dependencies(json_art.asset_id).into_iter().collect();
    let expected_report_deps =
        BTreeSet::from([overlay_art.asset_id, proof_art.asset_id, csv_art.asset_id]);
    assert_eq!(report_deps, expected_report_deps);
    assert_eq!(db.dependents(csv_art.asset_id), vec![json_art.asset_id]);

    // Proof PNG decodes cleanly through both mediaio and vector2d PNG decoders.
    assert_eq!(&report.proof_png[..8], b"\x89PNG\r\n\x1a\n");
    let decoded_media =
        mediaio_decode_png(&report.proof_png, &DecodeLimits::standard_4k()).expect("mediaio png");
    assert_eq!((decoded_media.width, decoded_media.height), (320, 224));
    assert_eq!(decoded_media.channels, 4);
    assert_eq!(sha256_hex(&decoded_media.data), report.proof_pixel_sha256);

    let decoded_vec =
        vector_decode_png(&report.proof_png, (320 * 224) as u64).expect("vector2d png");
    assert_eq!((decoded_vec.width, decoded_vec.height), (320, 224));

    // Overlay SVG round-trips cleanly through vector2d::svg::parse_svg and render.
    let parsed_scene = parse_svg(&report.overlay_svg).expect("parse overlay svg");
    assert_eq!((parsed_scene.width, parsed_scene.height), (320, 224));
    assert!(!parsed_scene.commands.is_empty());
    let rendered_overlay = render_vector_scene(&parsed_scene, 320, 224).expect("render overlay");
    assert!(
        rendered_overlay
            .data
            .as_chunks::<4>()
            .0
            .iter()
            .any(|p| p[3] > 0),
        "vector overlay must draw visible pixels"
    );
    assert!(report.overlay_svg.contains("id=\"status_banner\""));
    assert!(report.overlay_svg.contains("fill=\"#22C55E\""));

    // Histogram stats are well-formed.
    let rh = report.raster_histogram;
    assert_eq!(rh.pixel_count, (320 * 224) as u64);
    for ch in [
        rh.luma,
        rh.red,
        rh.green,
        rh.blue,
        report.proof_luma_histogram,
    ] {
        assert!(ch.min <= ch.p05);
        assert!(ch.p05 <= ch.median);
        assert!(ch.median <= ch.p95);
        assert!(ch.p95 <= ch.max);
        assert!(ch.mean.is_finite() && (0.0..=255.0).contains(&ch.mean));
    }

    // CSV has header + 8 swatch rows with 27 columns each.
    let csv_lines: Vec<&str> = report.audit_csv.lines().collect();
    assert_eq!(csv_lines.len(), 9);
    assert!(csv_lines[0].starts_with("index,name,ref_r,ref_g,ref_b,"));
    for (idx, line) in csv_lines[1..].iter().enumerate() {
        let cols: Vec<&str> = line.split(',').collect();
        assert_eq!(cols.len(), 27, "row {idx}");
        assert_eq!(cols[0], idx.to_string());
        assert_eq!(cols[1], spec.swatches[idx].name);
        assert_eq!(cols[25], "true");
    }

    // Canonical JSON matches report values and has sorted top-level keys.
    let doc = parse_json(&report.report_json).expect("parse report json");
    assert_eq!(
        doc.get("schema").and_then(JsonValue::as_str),
        Some(REPORT_SCHEMA)
    );
    assert_eq!(
        doc.get("sheet_name").and_then(JsonValue::as_str),
        Some(spec.sheet_name.as_str())
    );
    assert_eq!(
        doc.get("compliance")
            .and_then(|c| c.get("all_compliant"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    let artifacts_obj = doc.get("artifacts").expect("artifacts json");
    for kind in [
        SheetArtifactKind::ProofPng,
        SheetArtifactKind::OverlaySvg,
        SheetArtifactKind::AuditCsv,
    ] {
        let entry = artifacts_obj.get(kind.as_str()).expect("artifact entry");
        let expected_art = report.artifact(kind).expect("report artifact");
        assert_eq!(
            entry.get("sha256").and_then(JsonValue::as_str),
            Some(expected_art.sha256.as_str())
        );
        assert_eq!(
            entry.get("file").and_then(JsonValue::as_str),
            Some(kind.file_name())
        );
    }
    let top_keys: Vec<&str> = doc
        .as_object()
        .expect("object")
        .keys()
        .map(String::as_str)
        .collect();
    let mut sorted_keys = top_keys.clone();
    sorted_keys.sort_unstable();
    assert_eq!(top_keys, sorted_keys);

    cleanup(&dir);
}

#[test]
fn delta_e_threshold_pass_and_fail_detection() {
    // 1. Measured override with large perceptual shift triggers Delta-E failure and split swatch.
    let mut spec = ImageColorSheetSpec {
        sheet_name: "delta_e_shift".to_owned(),
        max_delta_e: 2.0,
        min_wcag_contrast: 1.0,
        ..ImageColorSheetSpec::default()
    };
    spec.swatches[0].measured_srgb = Some([0.10, 0.70, 0.25]); // Shifted far from deep_crimson.
    let (dir_a, _db_a, report_a) = run(&spec, "de_fail_measured");
    assert!(!report_a.compliance.all_compliant);
    assert_eq!(report_a.compliance.failed_swatches, 1);
    assert_eq!(report_a.compliance.delta_e_pass_count, 7);
    assert!(!report_a.swatches[0].delta_e_pass);
    assert!(!report_a.swatches[0].compliant);
    assert!(report_a.swatches[0].used_measured_override);
    assert!(report_a.swatches[0].delta_e2000 > 20.0);
    assert!(report_a.swatches[0].delta_e76 > 20.0);
    assert!(report_a.swatches[0].delta_e94 > 20.0);
    // SVG reflects failure status banner (#EF4444) and split divider line for swatch 0.
    assert!(
        report_a
            .overlay_svg
            .contains("id=\"swatch_0_deep_crimson_fail\"")
    );
    assert!(report_a.overlay_svg.contains("id=\"split_0\""));
    assert!(report_a.overlay_svg.contains("fill=\"#EF4444\""));
    cleanup(&dir_a);

    // 2. Exposure / raster brightness shift through the color pipeline triggers Delta-E failure.
    let shifted = ImageColorSheetSpec {
        sheet_name: "exposure_shift".to_owned(),
        exposure_stops: 1.5,
        max_delta_e: 3.0,
        min_wcag_contrast: 1.0,
        ..ImageColorSheetSpec::default()
    };
    let (dir_b, _db_b, report_b) = run(&shifted, "de_fail_exposure");
    assert!(!report_b.compliance.all_compliant);
    assert!(report_b.compliance.max_observed_delta_e > 3.0);
    assert!(report_b.compliance.failed_swatches > 0);
    cleanup(&dir_b);

    // 3. Every DeltaEMetric selects the corresponding field as delta_e_primary.
    for (idx, metric) in [
        DeltaEMetric::Cie76,
        DeltaEMetric::Cie94Graphics,
        DeltaEMetric::Cie94Textiles,
        DeltaEMetric::Ciede2000,
    ]
    .into_iter()
    .enumerate()
    {
        let mut m_spec = spec.clone();
        m_spec.sheet_name = format!("metric_{idx}");
        m_spec.delta_e_metric = metric;
        let (dir_m, _db_m, rep_m) = run(&m_spec, &format!("de_metric_{idx}"));
        let sw = &rep_m.swatches[0];
        let expected = match metric {
            DeltaEMetric::Cie76 => sw.delta_e76,
            DeltaEMetric::Cie94Graphics | DeltaEMetric::Cie94Textiles => sw.delta_e94,
            DeltaEMetric::Ciede2000 => sw.delta_e2000,
        };
        assert!((sw.delta_e_primary - expected).abs() < 1e-12, "{metric:?}");
        cleanup(&dir_m);
    }
}

#[test]
fn wcag_contrast_threshold_pass_and_fail_detection() {
    let swatches = vec![
        SwatchSpec::from_hex("high_contrast_ink", "#111827").expect("hex"),
        SwatchSpec::from_hex("mid_slate", "#6B7280").expect("hex"),
        SwatchSpec::from_hex("low_contrast_pastel", "#E5E7EB").expect("hex"),
    ];
    let spec_normal = ImageColorSheetSpec {
        sheet_name: "wcag_normal".to_owned(),
        width: 240,
        height: 128,
        columns: 3,
        contrast_reference_srgb: [255, 255, 255],
        min_wcag_contrast: 4.5,
        wcag_text_size: TextSize::Normal,
        swatches: swatches.clone(),
        ..ImageColorSheetSpec::default()
    };
    let (dir_n, _db_n, rep_n) = run(&spec_normal, "wcag_normal");
    assert!(!rep_n.compliance.all_compliant);
    assert!(rep_n.swatches[0].wcag_pass);
    assert_eq!(rep_n.swatches[0].wcag_conformance, Conformance::Aaa);
    assert!(rep_n.swatches[1].wcag_pass);
    assert_eq!(rep_n.swatches[1].wcag_conformance, Conformance::Aa);
    assert!(!rep_n.swatches[2].wcag_pass);
    assert_eq!(rep_n.swatches[2].wcag_conformance, Conformance::Fail);
    assert_eq!(rep_n.compliance.wcag_pass_count, 2);
    assert_eq!(rep_n.compliance.failed_swatches, 1);
    cleanup(&dir_n);

    // Against dark background reference (#000000), the light pastel passes AAA while dark ink fails!
    let spec_dark = ImageColorSheetSpec {
        sheet_name: "wcag_dark".to_owned(),
        contrast_reference_srgb: [0, 0, 0],
        min_wcag_contrast: 3.0,
        wcag_text_size: TextSize::Large,
        ..spec_normal
    };
    let (dir_d, _db_d, rep_d) = run(&spec_dark, "wcag_dark");
    assert!(!rep_d.swatches[0].wcag_pass);
    assert_eq!(rep_d.swatches[0].wcag_conformance, Conformance::Fail);
    assert!(rep_d.swatches[2].wcag_pass);
    assert_eq!(rep_d.swatches[2].wcag_conformance, Conformance::Aaa);
    cleanup(&dir_d);
}

#[test]
fn wide_gamut_and_color_pipeline_view_transforms() {
    let hdr_out_of_gamut = SwatchSpec {
        name: "hdr_red".to_owned(),
        reference_linear_rgb: [1.4, 0.02, 0.01],
        measured_srgb: None,
    };
    let in_gamut_mid = SwatchSpec {
        name: "mid_gray".to_owned(),
        reference_linear_rgb: [0.18, 0.18, 0.18],
        measured_srgb: None,
    };
    let spec_strict = ImageColorSheetSpec {
        sheet_name: "gamut_strict".to_owned(),
        width: 192,
        height: 128,
        columns: 2,
        working_space: WorkingSpace::AcesCg,
        view_transform: ViewTransform::KhronosPbrNeutral,
        max_delta_e: 40.0,
        min_wcag_contrast: 1.0,
        require_in_gamut: true,
        swatches: vec![hdr_out_of_gamut.clone(), in_gamut_mid.clone()],
        ..ImageColorSheetSpec::default()
    };
    let (dir_s, _db_s, rep_s) = run(&spec_strict, "gamut_strict");
    assert!(!rep_s.swatches[0].in_srgb_gamut);
    assert!(rep_s.swatches[0].gamut_clip_distance > 0.5);
    assert!(!rep_s.swatches[0].compliant);
    assert!(rep_s.swatches[1].in_srgb_gamut);
    assert_eq!(rep_s.compliance.in_gamut_count, 1);
    assert!(!rep_s.compliance.all_compliant);
    cleanup(&dir_s);

    // Relaxing require_in_gamut allows compliance when Delta-E and WCAG pass.
    let spec_relaxed = ImageColorSheetSpec {
        sheet_name: "gamut_relaxed".to_owned(),
        view_transform: ViewTransform::AgxPunchy,
        require_in_gamut: false,
        raster_brightness: 0.05,
        raster_contrast: 1.1,
        ..spec_strict
    };
    let (dir_r, _db_r, rep_r) = run(&spec_relaxed, "gamut_relaxed");
    assert!(!rep_r.swatches[0].in_srgb_gamut);
    assert!(rep_r.compliance.all_compliant);
    cleanup(&dir_r);
}

#[test]
fn multi_tile_and_minimal_canvases_render_cleanly() {
    // Multi-tile canvas (> 256 in both axes) exercises raster::tile multi-tile composition.
    let large = ImageColorSheetSpec {
        sheet_name: "multi_tile".to_owned(),
        width: 384,
        height: 320,
        columns: 4,
        ..ImageColorSheetSpec::default()
    };
    let (dir_l, db_l, rep_l) = run(&large, "multi_tile");
    assert_eq!((rep_l.width, rep_l.height), (384, 320));
    assert_eq!(rep_l.raster_histogram.pixel_count, 384 * 320);
    assert!(rep_l.compliance.all_compliant);
    assert_eq!(db_l.asset_count(), 4);
    cleanup(&dir_l);

    // Minimal 64x64 single-swatch canvas.
    let tiny = ImageColorSheetSpec {
        sheet_name: "tiny_sheet".to_owned(),
        width: MIN_SHEET_DIM,
        height: MIN_SHEET_DIM,
        columns: 1,
        margin_px: MIN_MARGIN_PX,
        cell_gap_px: 0,
        swatches: vec![SwatchSpec::from_srgb8("only_one", 0x1D, 0x4E, 0x89)],
        ..ImageColorSheetSpec::default()
    };
    let (dir_t, _db_t, rep_t) = run(&tiny, "tiny");
    assert_eq!((rep_t.width, rep_t.height), (64, 64));
    assert!(rep_t.compliance.all_compliant);
    let parsed = parse_svg(&rep_t.overlay_svg).expect("tiny svg valid");
    assert_eq!((parsed.width, parsed.height), (64, 64));
    cleanup(&dir_t);
}

#[test]
fn deterministic_repeatability_and_idempotent_rerun() {
    let spec = ImageColorSheetSpec::default();
    let (dir_a, _db_a, a) = run(&spec, "det_a");
    let (dir_b, _db_b, b) = run(&spec, "det_b");

    assert_eq!(a.proof_png, b.proof_png);
    assert_eq!(a.proof_pixel_sha256, b.proof_pixel_sha256);
    assert_eq!(a.overlay_svg, b.overlay_svg);
    assert_eq!(a.audit_csv, b.audit_csv);
    assert_eq!(a.report_json, b.report_json);
    assert_eq!(a.pipeline_config_hash, b.pipeline_config_hash);
    assert_eq!(a.raster_histogram, b.raster_histogram);
    assert_eq!(a.proof_luma_histogram, b.proof_luma_histogram);
    assert_eq!(a.compliance, b.compliance);
    assert_eq!(a.swatches, b.swatches);
    for (aa, ab) in a.artifacts.iter().zip(&b.artifacts) {
        assert_eq!(aa.sha256, ab.sha256);
        assert_eq!(aa.uri, ab.uri);
        assert_eq!(
            fs::read(&aa.path).expect("a"),
            fs::read(&ab.path).expect("b")
        );
    }
    // Output directory path must not leak into any emitted artifact.
    assert!(!a.report_json.contains("det_a"));
    assert!(!a.overlay_svg.contains("det_a"));
    assert!(!a.audit_csv.contains("det_a"));
    cleanup(&dir_a);
    cleanup(&dir_b);

    // Idempotent rerun keeps versions at 1; changed spec bumps versions and leaves no staging files.
    let dir_r = scratch("rerun");
    let mut db = AssetDb::new();
    let first = run_image_color_sheet_bridge(&spec, &dir_r, &mut db).expect("first");
    let again = run_image_color_sheet_bridge(&spec, &dir_r, &mut db).expect("again");
    assert_eq!(db.asset_count(), 4);
    for (fa, aa) in first.artifacts.iter().zip(&again.artifacts) {
        assert_eq!(fa.asset_id, aa.asset_id);
        assert_eq!(db.get(aa.asset_id).expect("rec").version, 1);
    }

    let modified = ImageColorSheetSpec {
        exposure_stops: 0.75,
        ..spec
    };
    let updated = run_image_color_sheet_bridge(&modified, &dir_r, &mut db).expect("updated");
    assert_eq!(db.asset_count(), 4);
    let report_id = updated
        .artifact(SheetArtifactKind::ComplianceJson)
        .expect("json")
        .asset_id;
    assert_eq!(db.get(report_id).expect("rec").version, 2);
    assert_eq!(names_in(&updated.sheet_dir).len(), 4);
    cleanup(&dir_r);
}

#[test]
fn unsafe_sheet_names_and_swatch_names_are_rejected() {
    let long_sheet = "s".repeat(MAX_SHEET_NAME_LEN + 1);
    let mut bad_sheets: Vec<String> = [
        "",
        ".",
        "..",
        "../escape",
        "a/../../b",
        "a..b",
        "/abs",
        "a/b",
        "a\\b",
        "C:evil",
        ".hidden",
        "trailing.",
        "tab\tname",
        "nl\nname",
        "nul\0name",
        "space name",
        "caf\u{e9}",
        "\u{202e}rtl",
        long_sheet.as_str(),
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();

    for r in ["CON", "PRN", "AUX", "NUL", "COM1", "com9", "LPT1", "lpt9"] {
        bad_sheets.push(r.to_owned());
        bad_sheets.push(format!("{r}.v1"));
    }

    for (i, name) in bad_sheets.iter().enumerate() {
        assert!(validate_sheet_name(name).is_err(), "{name:?}");
        let spec = ImageColorSheetSpec {
            sheet_name: name.clone(),
            ..ImageColorSheetSpec::default()
        };
        let err = expect_rejected(&spec, &format!("sheet_name_{i}"));
        assert!(
            matches!(err, ImageColorSheetError::InvalidSheetName(_)),
            "{name:?}: {err:?}"
        );
    }

    // Valid edge sheet names pass.
    let max_ok = "z".repeat(MAX_SHEET_NAME_LEN);
    for ok in [
        "proof_01",
        "color-sheet.v2",
        "console",
        "com10",
        max_ok.as_str(),
    ] {
        validate_sheet_name(ok).expect(ok);
    }

    // Bad & duplicate swatch names are rejected.
    let long_swatch = "w".repeat(MAX_SWATCH_NAME_LEN + 1);
    for (i, bad_sw) in [
        "",
        "..",
        "a,b",
        "a\nb",
        "a/b",
        "bad name",
        long_swatch.as_str(),
    ]
    .into_iter()
    .enumerate()
    {
        let mut spec = ImageColorSheetSpec::default();
        spec.swatches[0].name = bad_sw.to_owned();
        let err = expect_rejected(&spec, &format!("sw_name_{i}"));
        assert!(
            matches!(
                err,
                ImageColorSheetError::InvalidSwatchName { index: 0, .. }
            ),
            "{bad_sw:?}: {err:?}"
        );
    }

    let mut dup = ImageColorSheetSpec::default();
    dup.swatches[1].name = dup.swatches[0].name.clone();
    let err = expect_rejected(&dup, "sw_dup");
    assert_eq!(
        err,
        ImageColorSheetError::DuplicateSwatchName(dup.swatches[0].name.clone())
    );
}

#[test]
fn invalid_dimensions_and_numeric_parameters_are_rejected() {
    for (i, (w, h, cols, margin, gap)) in [
        (0, 224, 4, 20, 8),
        (320, 0, 4, 20, 8),
        (MIN_SHEET_DIM - 1, 224, 4, 20, 8),
        (MAX_SHEET_DIM + 1, 224, 4, 20, 8),
        (64, 64, 4, 20, 8), // margin=20 -> inner=24, 4 cols with 8px gap -> negative/too small
        (96, 64, 4, 30, 4), // inner_h = 4 -> < MIN_CELL_PX
    ]
    .into_iter()
    .enumerate()
    {
        let spec = ImageColorSheetSpec {
            width: w,
            height: h,
            columns: cols,
            margin_px: margin,
            cell_gap_px: gap,
            ..ImageColorSheetSpec::default()
        };
        let err = expect_rejected(&spec, &format!("dim_{i}"));
        assert!(
            matches!(err, ImageColorSheetError::InvalidDimensions { .. }),
            "case {i}: {err:?}"
        );
    }

    type Mutator = fn(&mut ImageColorSheetSpec);
    let cases: Vec<(&str, Mutator)> = vec![
        ("margin_px", |s| s.margin_px = MIN_MARGIN_PX - 1),
        ("margin_px", |s| s.margin_px = MAX_MARGIN_PX + 1),
        ("cell_gap_px", |s| s.cell_gap_px = MAX_CELL_GAP_PX + 1),
        ("swatches", |s| s.swatches.clear()),
        ("swatches", |s| {
            s.swatches = (0..=MAX_SWATCHES)
                .map(|i| SwatchSpec::from_srgb8(format!("sw_{i}"), 32, 32, 32))
                .collect();
        }),
        ("columns", |s| s.columns = 0),
        ("columns", |s| s.columns = MAX_COLUMNS + 1),
        ("columns", |s| s.columns = 9), // > 8 swatches
        ("exposure_stops", |s| s.exposure_stops = f64::NAN),
        ("exposure_stops", |s| s.exposure_stops = f64::INFINITY),
        ("exposure_stops", |s| {
            s.exposure_stops = MIN_EXPOSURE_STOPS - 0.1
        }),
        ("exposure_stops", |s| {
            s.exposure_stops = MAX_EXPOSURE_STOPS + 0.1
        }),
        ("raster_brightness", |s| s.raster_brightness = f32::NAN),
        ("raster_brightness", |s| {
            s.raster_brightness = MIN_RASTER_BRIGHTNESS - 0.1
        }),
        ("raster_brightness", |s| {
            s.raster_brightness = MAX_RASTER_BRIGHTNESS + 0.1
        }),
        ("raster_contrast", |s| s.raster_contrast = -0.01),
        ("raster_contrast", |s| {
            s.raster_contrast = MAX_RASTER_CONTRAST + 0.1
        }),
        ("raster_contrast", |s| s.raster_contrast = f32::NEG_INFINITY),
        ("max_delta_e", |s| s.max_delta_e = 0.0),
        ("max_delta_e", |s| s.max_delta_e = -1.0),
        ("max_delta_e", |s| {
            s.max_delta_e = MAX_DELTA_E_THRESHOLD + 1.0
        }),
        ("max_delta_e", |s| s.max_delta_e = f64::NAN),
        ("min_wcag_contrast", |s| {
            s.min_wcag_contrast = MIN_CONTRAST_RATIO - 0.01
        }),
        ("min_wcag_contrast", |s| {
            s.min_wcag_contrast = MAX_CONTRAST_RATIO + 0.01
        }),
        ("min_wcag_contrast", |s| s.min_wcag_contrast = f64::INFINITY),
        ("overlay_stroke_width", |s| {
            s.overlay_stroke_width = MIN_STROKE_WIDTH - 0.1
        }),
        ("overlay_stroke_width", |s| {
            s.overlay_stroke_width = MAX_STROKE_WIDTH + 0.1
        }),
        ("overlay_stroke_width", |s| {
            s.overlay_stroke_width = f32::NAN
        }),
        ("swatches.reference_linear_rgb", |s| {
            s.swatches[0].reference_linear_rgb = [0.2, f32::NAN, 0.2];
        }),
        ("swatches.reference_linear_rgb", |s| {
            s.swatches[0].reference_linear_rgb = [MIN_LINEAR_RGB - 0.1, 0.2, 0.2];
        }),
        ("swatches.reference_linear_rgb", |s| {
            s.swatches[0].reference_linear_rgb = [0.2, MAX_LINEAR_RGB + 0.1, 0.2];
        }),
        ("swatches.measured_srgb", |s| {
            s.swatches[0].measured_srgb = Some([0.2, 0.2, f32::INFINITY]);
        }),
        ("swatches.measured_srgb", |s| {
            s.swatches[0].measured_srgb = Some([-0.01, 0.2, 0.2]);
        }),
        ("swatches.measured_srgb", |s| {
            s.swatches[0].measured_srgb = Some([0.2, 1.01, 0.2]);
        }),
    ];

    for (i, (expected_field, mutate)) in cases.into_iter().enumerate() {
        let mut spec = ImageColorSheetSpec::default();
        mutate(&mut spec);
        let err = expect_rejected(&spec, &format!("param_{i}"));
        match err {
            ImageColorSheetError::InvalidParameter { field, .. } => {
                assert_eq!(field, expected_field, "case {i}");
            }
            other => panic!("case {i} ({expected_field}): unexpected {other:?}"),
        }
    }
}

#[test]
fn dependency_cycle_is_refused_before_any_write() {
    let dir = scratch("cycle");
    let mut db = AssetDb::new();
    let spec = ImageColorSheetSpec::default();
    let prefix = sheet_uri_prefix(&spec.sheet_name);

    // Pre-seed reverse edge: overlay.svg depends on proof_sheet.png.
    let proof = db.upsert(
        format!("{prefix}/{PROOF_PNG_FILE_NAME}"),
        AssetKind::Texture,
        vec![1, 2, 3],
        BTreeMap::new(),
    );
    let overlay = db.upsert(
        format!("{prefix}/{OVERLAY_SVG_FILE_NAME}"),
        AssetKind::Scene,
        b"<svg/>".to_vec(),
        BTreeMap::new(),
    );
    db.add_dependency(overlay, proof)
        .expect("seed reverse edge");

    let err = run_image_color_sheet_bridge(&spec, &dir, &mut db).expect_err("cycle");
    assert!(matches!(err, ImageColorSheetError::AssetDb(_)), "{err:?}");
    assert!(err.to_string().contains("cycle"));
    assert!(dir_entries(&dir).is_empty());
    assert_eq!(db.asset_count(), 2);
    assert_eq!(db.get(proof).expect("rec").version, 1);
    cleanup(&dir);
}

#[test]
fn blocked_paths_and_empty_out_dir_fail_closed_without_partial_writes() {
    // 1. Empty out_dir rejected cleanly.
    let mut db_empty = AssetDb::new();
    let err_empty = run_image_color_sheet_bridge(
        &ImageColorSheetSpec::default(),
        Path::new(""),
        &mut db_empty,
    )
    .expect_err("empty out_dir");
    assert!(matches!(err_empty, ImageColorSheetError::Io(_)));
    assert_eq!(db_empty.asset_count(), 0);

    // 2. Regular file blocking sheet_dir.
    let dir = scratch("file_blocker");
    let spec = ImageColorSheetSpec::default();
    fs::write(dir.join(&spec.sheet_name), b"not a dir").expect("blocker");
    let mut db = AssetDb::new();
    let err = run_image_color_sheet_bridge(&spec, &dir, &mut db).expect_err("file blocker");
    assert!(matches!(err, ImageColorSheetError::Io(_)));
    assert_eq!(db.asset_count(), 0);
    cleanup(&dir);

    // 3. Directory blocking the final artifact (compliance_report.json) leaves zero partial files.
    let dir2 = scratch("dir_target");
    let sheet_dir = dir2.join(&spec.sheet_name);
    fs::create_dir_all(sheet_dir.join(REPORT_JSON_FILE_NAME)).expect("blocker dir");
    let mut db2 = AssetDb::new();
    let err2 = run_image_color_sheet_bridge(&spec, &dir2, &mut db2).expect_err("dir target");
    assert!(matches!(err2, ImageColorSheetError::Io(_)));
    assert!(err2.to_string().contains(REPORT_JSON_FILE_NAME));
    assert_eq!(
        names_in(&sheet_dir),
        BTreeSet::from([REPORT_JSON_FILE_NAME.to_owned()])
    );
    assert_eq!(db2.asset_count(), 0);
    cleanup(&dir2);
}

#[cfg(unix)]
#[test]
fn symlinked_dirs_and_target_files_are_rejected_without_writing_outside() {
    // 1. Symlinked out_dir.
    let parent = scratch("symlink_out");
    let outside = scratch("symlink_out_outside");
    let out_dir = parent.join("out");
    std::os::unix::fs::symlink(&outside, &out_dir).expect("symlink out");
    let mut db = AssetDb::new();
    let err = run_image_color_sheet_bridge(&ImageColorSheetSpec::default(), &out_dir, &mut db)
        .expect_err("symlink out_dir");
    assert!(matches!(err, ImageColorSheetError::Io(_)));
    assert!(err.to_string().contains("symlink"));
    assert!(dir_entries(&outside).is_empty());
    assert_eq!(db.asset_count(), 0);
    cleanup(&parent);
    cleanup(&outside);

    // 2. Symlinked sheet_dir.
    let dir = scratch("symlink_sheet");
    let outside2 = scratch("symlink_sheet_outside");
    let spec = ImageColorSheetSpec::default();
    std::os::unix::fs::symlink(&outside2, dir.join(&spec.sheet_name)).expect("symlink sheet");
    let mut db2 = AssetDb::new();
    let err2 = run_image_color_sheet_bridge(&spec, &dir, &mut db2).expect_err("symlink sheet_dir");
    assert!(matches!(err2, ImageColorSheetError::Io(_)));
    assert!(err2.to_string().contains("symlink"));
    assert!(dir_entries(&outside2).is_empty());
    assert_eq!(db2.asset_count(), 0);
    cleanup(&dir);
    cleanup(&outside2);

    // 3. Symlinked target file inside sheet_dir.
    let dir3 = scratch("symlink_target");
    let outside3 = scratch("symlink_target_outside");
    let victim = outside3.join("victim.csv");
    fs::write(&victim, b"precious").expect("victim");
    let sheet_dir = dir3.join(&spec.sheet_name);
    fs::create_dir_all(&sheet_dir).expect("sheet dir");
    let link = sheet_dir.join(AUDIT_CSV_FILE_NAME);
    std::os::unix::fs::symlink(&victim, &link).expect("symlink target");
    let mut db3 = AssetDb::new();
    let err3 =
        run_image_color_sheet_bridge(&spec, &dir3, &mut db3).expect_err("symlink target file");
    assert!(matches!(err3, ImageColorSheetError::Io(_)));
    assert!(err3.to_string().contains("symlink"));
    assert_eq!(fs::read(&victim).expect("victim"), b"precious");
    assert_eq!(
        names_in(&sheet_dir),
        BTreeSet::from([AUDIT_CSV_FILE_NAME.to_owned()])
    );
    assert_eq!(db3.asset_count(), 0);
    cleanup(&dir3);
    cleanup(&outside3);
}

#[test]
fn errors_display_distinct_human_readable_messages() {
    let cases = [
        ImageColorSheetError::InvalidSheetName("bad".into()),
        ImageColorSheetError::InvalidSwatchName {
            index: 2,
            reason: "empty".into(),
        },
        ImageColorSheetError::DuplicateSwatchName("dup".into()),
        ImageColorSheetError::InvalidDimensions {
            width: 10,
            height: 20,
            reason: "too small".into(),
        },
        ImageColorSheetError::InvalidParameter {
            field: "max_delta_e",
            reason: "nan".into(),
        },
        ImageColorSheetError::Raster("tile".into()),
        ImageColorSheetError::Color("lab".into()),
        ImageColorSheetError::Vector("svg".into()),
        ImageColorSheetError::Encode("png".into()),
        ImageColorSheetError::Report("json".into()),
        ImageColorSheetError::Io("disk".into()),
        ImageColorSheetError::AssetDb("cycle".into()),
    ];
    let texts: BTreeSet<String> = cases.iter().map(ToString::to_string).collect();
    assert_eq!(texts.len(), cases.len());
    assert!(cases[3].to_string().contains("10x20"));
    let boxed: Box<dyn std::error::Error> = Box::new(cases[0].clone());
    assert!(boxed.to_string().contains("sheet name"));
}
