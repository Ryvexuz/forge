#[path = "../src/lookdev_turntable.rs"]
mod lookdev_turntable;

use std::time::Instant;

use asset_db::{AssetDb, AssetKind, sha256_hex};
use foundation::json::parse_json;
use mediaio::limits::DecodeLimits;
use mediaio::png::{PngColorType, decode_png_raw};

use lookdev_turntable::{
    MANIFEST_SCHEMA, TurntableConfig, contact_sheet_grid, render_lookdev_turntable,
};

#[test]
fn four_angle_turntable_renders_valid_pngs_stitched_sheet_and_publishes_asset_db() {
    let cfg = TurntableConfig {
        asset_name: "hero_shaderball".to_owned(),
        frame_width: 64,
        frame_height: 64,
        angles: 4,
        samples_per_pixel: 2,
        exposure: 1.0,
        base_color: [0.64, 0.38, 0.28],
        roughness: 0.40,
        metallic: 0.15,
    };

    let mut db = AssetDb::new();
    let t0 = Instant::now();
    let out = render_lookdev_turntable(&cfg, &mut db).expect("4-angle turntable render succeeds");
    let elapsed = t0.elapsed();
    assert!(
        elapsed.as_secs_f64() < 10.0,
        "64x64 4-angle turntable took too long: {elapsed:?}"
    );

    assert_eq!(out.asset_name, "hero_shaderball");
    assert_eq!(out.frames.len(), 4);
    assert_eq!(out.unique_angle_hashes, 4);
    assert!(out.all_angles_distinct);

    let limits = DecodeLimits::standard_4k();
    for (idx, frame) in out.frames.iter().enumerate() {
        assert_eq!(frame.index, idx);
        assert_eq!(frame.width, 64);
        assert_eq!(frame.height, 64);
        assert!(frame.telemetry.is_non_blank);
        assert!(frame.telemetry.mean_luminance.is_finite() && frame.telemetry.mean_luminance > 0.0);
        assert!(
            frame.telemetry.luminance_std_dev.is_finite()
                && frame.telemetry.luminance_std_dev > 0.004
        );
        assert!(frame.telemetry.foreground_fraction > 0.05);

        let decoded = decode_png_raw(&frame.png_bytes, &limits)
            .unwrap_or_else(|e| panic!("angle {idx} PNG decode failed: {e}"));
        assert_eq!(decoded.width, 64);
        assert_eq!(decoded.height, 64);
        assert_eq!(decoded.bit_depth, 8);
        assert_eq!(decoded.color_type, PngColorType::Rgba);
        assert_eq!(decoded.data, frame.rgba);
        assert_eq!(sha256_hex(&decoded.data), frame.pixel_sha256);
        assert_eq!(sha256_hex(&frame.png_bytes), frame.png_sha256);
    }

    let (expected_cols, expected_rows) = contact_sheet_grid(4);
    assert_eq!((expected_cols, expected_rows), (2, 2));
    assert_eq!(out.grid_cols, expected_cols);
    assert_eq!(out.grid_rows, expected_rows);
    assert_eq!(out.contact_sheet_width, cfg.frame_width * expected_cols);
    assert_eq!(out.contact_sheet_height, cfg.frame_height * expected_rows);

    let decoded_sheet =
        decode_png_raw(&out.contact_sheet_png, &limits).expect("contact sheet PNG decodes");
    assert_eq!(decoded_sheet.width, 128);
    assert_eq!(decoded_sheet.height, 128);
    assert_eq!(decoded_sheet.bit_depth, 8);
    assert_eq!(decoded_sheet.color_type, PngColorType::Rgba);
    assert_eq!(decoded_sheet.data, out.contact_sheet_rgba);

    // Verify each cell of the stitched contact sheet matches its source angle frame exactly.
    let fw = cfg.frame_width as usize;
    let fh = cfg.frame_height as usize;
    let sw = out.contact_sheet_width as usize;
    for (idx, frame) in out.frames.iter().enumerate() {
        let col = idx % (out.grid_cols as usize);
        let row = idx / (out.grid_cols as usize);
        for y in 0..fh {
            let src_off = y * fw * 4;
            let dst_off = ((row * fh + y) * sw + col * fw) * 4;
            assert_eq!(
                &decoded_sheet.data[dst_off..dst_off + fw * 4],
                &frame.rgba[src_off..src_off + fw * 4],
                "contact sheet cell {idx} row {y} mismatch"
            );
        }
    }

    // Verify AssetDb published entries and dependency link.
    let sheet_uri = "render://lookdev/hero_shaderball/contact_sheet.png";
    let manifest_uri = "render://lookdev/hero_shaderball/manifest.json";
    assert_eq!(out.contact_sheet_uri, sheet_uri);
    assert_eq!(out.manifest_uri, manifest_uri);

    let sheet_rec = db
        .get_by_uri(sheet_uri)
        .expect("contact_sheet.png exists in AssetDb");
    assert_eq!(sheet_rec.id, out.contact_sheet_asset_id);
    assert_eq!(sheet_rec.kind, AssetKind::Texture);
    assert_eq!(
        sheet_rec.payload.as_slice(),
        out.contact_sheet_png.as_slice()
    );
    assert_eq!(
        sheet_rec.metadata.get("sha256").map(String::as_str),
        Some(out.contact_sheet_png_sha256.as_str())
    );

    let manifest_rec = db
        .get_by_uri(manifest_uri)
        .expect("manifest.json exists in AssetDb");
    assert_eq!(manifest_rec.id, out.manifest_asset_id);
    assert_eq!(manifest_rec.kind, AssetKind::Generic);
    assert_eq!(
        manifest_rec.payload.as_slice(),
        out.manifest_json.as_bytes()
    );
    assert_eq!(
        db.dependencies(manifest_rec.id),
        vec![out.contact_sheet_asset_id]
    );

    let parsed = parse_json(&out.manifest_json).expect("manifest is valid canonical JSON");
    assert_eq!(
        parsed.get("schema").and_then(|v| v.as_str()),
        Some(MANIFEST_SCHEMA)
    );
    assert_eq!(
        parsed.get("asset_name").and_then(|v| v.as_str()),
        Some("hero_shaderball")
    );
    assert_eq!(
        parsed
            .get("frames")
            .and_then(|v| v.as_array())
            .map(<[_]>::len),
        Some(4)
    );
    assert_eq!(
        parsed
            .get("contact_sheet")
            .and_then(|v| v.get("png_sha256"))
            .and_then(|v| v.as_str()),
        Some(out.contact_sheet_png_sha256.as_str())
    );
}

#[test]
fn turntable_produces_deterministic_sha256_across_runs() {
    let cfg = TurntableConfig {
        asset_name: "determinism_check".to_owned(),
        frame_width: 48,
        frame_height: 48,
        angles: 4,
        samples_per_pixel: 2,
        exposure: 1.0,
        base_color: [0.45, 0.55, 0.72],
        roughness: 0.35,
        metallic: 0.50,
    };

    let mut db_a = AssetDb::new();
    let mut db_b = AssetDb::new();
    let run_a = render_lookdev_turntable(&cfg, &mut db_a).expect("run A");
    let run_b = render_lookdev_turntable(&cfg, &mut db_b).expect("run B");

    assert_eq!(
        run_a.contact_sheet_png_sha256,
        run_b.contact_sheet_png_sha256
    );
    assert_eq!(
        run_a.contact_sheet_rgba_sha256,
        run_b.contact_sheet_rgba_sha256
    );
    assert_eq!(run_a.manifest_sha256, run_b.manifest_sha256);
    assert_eq!(run_a.manifest_json, run_b.manifest_json);
    assert_eq!(run_a.frames.len(), run_b.frames.len());
    for (fa, fb) in run_a.frames.iter().zip(run_b.frames.iter()) {
        assert_eq!(fa.pixel_sha256, fb.pixel_sha256);
        assert_eq!(fa.png_sha256, fb.png_sha256);
    }
}

#[test]
fn rejects_invalid_config_fail_closed_without_mutating_asset_db() {
    let base = TurntableConfig::default();
    let invalid_cases: Vec<(&str, TurntableConfig)> = vec![
        (
            "width=0",
            TurntableConfig {
                frame_width: 0,
                ..base.clone()
            },
        ),
        (
            "width=15",
            TurntableConfig {
                frame_width: 15,
                ..base.clone()
            },
        ),
        (
            "width=513",
            TurntableConfig {
                frame_width: 513,
                ..base.clone()
            },
        ),
        (
            "height=0",
            TurntableConfig {
                frame_height: 0,
                ..base.clone()
            },
        ),
        (
            "height=513",
            TurntableConfig {
                frame_height: 513,
                ..base.clone()
            },
        ),
        (
            "angles=0",
            TurntableConfig {
                angles: 0,
                ..base.clone()
            },
        ),
        (
            "angles=1",
            TurntableConfig {
                angles: 1,
                ..base.clone()
            },
        ),
        (
            "angles=17",
            TurntableConfig {
                angles: 17,
                ..base.clone()
            },
        ),
        (
            "spp=0",
            TurntableConfig {
                samples_per_pixel: 0,
                ..base.clone()
            },
        ),
        (
            "spp=65",
            TurntableConfig {
                samples_per_pixel: 65,
                ..base.clone()
            },
        ),
        (
            "exposure=NaN",
            TurntableConfig {
                exposure: f32::NAN,
                ..base.clone()
            },
        ),
        (
            "exposure=Inf",
            TurntableConfig {
                exposure: f32::INFINITY,
                ..base.clone()
            },
        ),
        (
            "exposure=0.0",
            TurntableConfig {
                exposure: 0.0,
                ..base.clone()
            },
        ),
        (
            "exposure=-1.0",
            TurntableConfig {
                exposure: -1.0,
                ..base.clone()
            },
        ),
        (
            "roughness>1.0",
            TurntableConfig {
                roughness: 1.25,
                ..base.clone()
            },
        ),
        (
            "roughness<0.0",
            TurntableConfig {
                roughness: -0.05,
                ..base.clone()
            },
        ),
        (
            "roughness=NaN",
            TurntableConfig {
                roughness: f32::NAN,
                ..base.clone()
            },
        ),
        (
            "metallic>1.0",
            TurntableConfig {
                metallic: 1.1,
                ..base.clone()
            },
        ),
        (
            "base_color>1.0",
            TurntableConfig {
                base_color: [1.2, 0.5, 0.5],
                ..base.clone()
            },
        ),
        (
            "base_color=NaN",
            TurntableConfig {
                base_color: [0.5, f32::NAN, 0.5],
                ..base.clone()
            },
        ),
        (
            "empty asset_name",
            TurntableConfig {
                asset_name: String::new(),
                ..base.clone()
            },
        ),
        (
            "traversal asset_name",
            TurntableConfig {
                asset_name: "../escape".to_owned(),
                ..base.clone()
            },
        ),
    ];

    let mut db = AssetDb::new();
    for (label, cfg) in invalid_cases {
        let res = render_lookdev_turntable(&cfg, &mut db);
        assert!(
            res.is_err(),
            "expected fail-closed rejection for invalid config `{label}`, got Ok"
        );
    }
    assert_eq!(
        db.asset_count(),
        0,
        "invalid configs must not publish any assets into AssetDb"
    );
}

#[test]
fn six_angle_rectangular_grid_and_material_change_produce_distinct_output() {
    let clay_cfg = TurntableConfig {
        asset_name: "six_angle_clay".to_owned(),
        frame_width: 32,
        frame_height: 32,
        angles: 6,
        samples_per_pixel: 2,
        exposure: 1.0,
        base_color: [0.72, 0.25, 0.20],
        roughness: 0.70,
        metallic: 0.0,
    };
    let chrome_cfg = TurntableConfig {
        asset_name: "six_angle_chrome".to_owned(),
        base_color: [0.85, 0.88, 0.92],
        roughness: 0.15,
        metallic: 1.0,
        ..clay_cfg.clone()
    };

    let mut db = AssetDb::new();
    let clay_out = render_lookdev_turntable(&clay_cfg, &mut db).expect("clay 6-angle");
    let chrome_out = render_lookdev_turntable(&chrome_cfg, &mut db).expect("chrome 6-angle");

    assert_eq!((clay_out.grid_cols, clay_out.grid_rows), (3, 2));
    assert_eq!(
        (clay_out.contact_sheet_width, clay_out.contact_sheet_height),
        (96, 64)
    );
    assert_eq!(clay_out.unique_angle_hashes, 6);
    assert!(clay_out.all_angles_distinct);

    let decoded = decode_png_raw(&clay_out.contact_sheet_png, &DecodeLimits::standard_4k())
        .expect("decode 6-angle sheet");
    assert_eq!((decoded.width, decoded.height), (96, 64));

    assert_ne!(
        clay_out.contact_sheet_png_sha256, chrome_out.contact_sheet_png_sha256,
        "distinct PBR materials must produce distinct contact sheet outputs"
    );
    assert!(db.get_by_uri(&clay_out.contact_sheet_uri).is_some());
    assert!(db.get_by_uri(&chrome_out.contact_sheet_uri).is_some());
}
