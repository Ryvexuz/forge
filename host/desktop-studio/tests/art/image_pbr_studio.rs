use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use asset_db::AssetDb;
use desktop_studio::live_viewport::LiveViewportEngine;
use desktop_studio::modes_ui::{IMG_CANVAS_RECT, render_image_doc_preview};
use desktop_studio::pen_input::{
    PaintedSample, normalize_pen_tilt_degrees, painted_sample_to_lag, pen_sample_to_stylus_dab,
};
use desktop_studio::studio_shell::{
    DEFAULT_VIEWPORT_PBR_TARGETS, ImageDocument, PbrAuthoringConfig, TexturePaintCanvas,
};
use desktop_studio::viewport::{StudioFramebuffer, rgb};
use editor_shell::viewport_state::{ViewportAovMode, ViewportInspectorState};
use raster::brush_engine::lag::LagError;
use raster::layer::BlendMode;
use raster::paint::{BrushOptions, StylusDab};
use texture_author::decode_rgba8_png;
use window_input::pen::{PenPhase, PenSample, PenTimeSource};

fn unique_temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system time after epoch")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("bs-gap07-{label}-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

/// Builds a 512x512 multi-layer document with Normal base + Multiply tint + mask,
/// painted with tilted stabilized brush strokes and a cross-boundary smudge stroke.
fn build_512_multilayer_document() -> ImageDocument {
    let mut doc =
        ImageDocument::with_background_srgb(512, 512, [216, 198, 174, 255]).expect("512x512 doc");

    // Paint tilted + stabilized amber stroke on the Normal base layer (layer 0).
    let mut base_dabs = Vec::new();
    for i in 0..24 {
        let t = i as f64 / 23.0;
        let x = 64.0 + t * 360.0;
        let jitter = if i % 2 == 0 { 2.5 } else { -2.5 };
        let y = 140.0 + (t * std::f64::consts::PI).sin() * 64.0 + jitter;
        base_dabs.push(StylusDab::new([x, y], 0.85, 50.0, 20.0, 15.0));
    }
    let opts = BrushOptions {
        size_scale: 0.9,
        hardness: 0.55,
        opacity_scale: 0.95,
        stabilize: true,
    };
    let base_change = doc
        .paint_stylus_stroke(0, &base_dabs, [232, 92, 44, 255], opts)
        .expect("paint base stroke");
    assert!(
        !base_change.tiles.is_empty(),
        "base stroke must dirty raster tiles"
    );

    // Paint a second high-contrast cyan band on layer 0, then smudge across the boundary.
    let mut cyan_dabs = Vec::new();
    for i in 0..16 {
        let x = 100.0 + (i as f64) * 16.0;
        cyan_dabs.push(StylusDab::new([x, 340.0], 0.9, -45.0, 25.0, 0.0));
    }
    doc.paint_stylus_stroke(
        0,
        &cyan_dabs,
        [36, 168, 224, 255],
        BrushOptions {
            size_scale: 1.0,
            hardness: 0.85,
            opacity_scale: 1.0,
            stabilize: false,
        },
    )
    .expect("paint cyan band");

    let smudge_centers: Vec<[f64; 2]> = (0..18)
        .map(|i| [140.0 + (i as f64) * 4.0, 316.0 + (i as f64) * 3.0])
        .collect();
    let smudge_change = doc
        .smudge_stroke(0, &smudge_centers, 28.0, 0.4, 0.85, true)
        .expect("smudge across boundary");
    assert!(
        !smudge_change.tiles.is_empty(),
        "smudge stroke must modify tiles"
    );

    // Layer 1: Multiply shading layer with a half-canvas mask (left half = 1.0, right half = 0.0).
    let mul_idx = doc
        .add_solid_layer_srgb(
            "MultiplyTint",
            BlendMode::Multiply,
            0.85,
            [92, 118, 196, 255],
            0.32,
            0.45,
        )
        .expect("add multiply layer");
    assert_eq!(mul_idx, 1);
    doc.set_layer_mask_rect(mul_idx, 0, 0, 256, 512, 1.0, 0.0)
        .expect("apply left-half mask");

    // Layer 2: Normal highlight detail layer painted interactively via StrokeStabilizer.
    let hi_idx = doc
        .add_layer("Highlights", BlendMode::Normal, 0.9)
        .expect("add highlight layer");
    doc.set_layer_pbr_params(hi_idx, 0.22, 0.78)
        .expect("set highlight pbr params");
    doc.begin_interactive_stroke(
        hi_idx,
        [248, 238, 172, 255],
        BrushOptions {
            size_scale: 0.65,
            hardness: 0.6,
            opacity_scale: 0.9,
            stabilize: true,
        },
    )
    .expect("begin interactive stroke");
    for i in 0..12 {
        let t = i as f64 / 11.0;
        let _ = doc
            .push_interactive_dab(StylusDab::new(
                [180.0 + t * 220.0, 220.0 + t * 140.0],
                0.75,
                35.0,
                -30.0,
                10.0,
            ))
            .expect("push interactive dab");
    }
    let _ = doc
        .finish_interactive_stroke()
        .expect("finish interactive stroke");

    doc
}

#[test]
fn multilayer_512_normal_multiply_mask_dirty_tiles_and_lag() {
    let mut doc = build_512_multilayer_document();
    assert_eq!((doc.width(), doc.height()), (512, 512));
    assert_eq!(doc.layer_count(), 3);

    // 1. Verify W3C Multiply blend + mask behavior mathematically on unstroked corners.
    // Top-left (10, 10) is inside the Multiply mask (x < 256); top-right (500, 10) is outside (x >= 256).
    let pixels = doc.composite_rgba8_pixels().expect("composite 512x512");
    assert_eq!(pixels.len(), 512 * 512);
    let inside = pixels[10 * 512 + 10];
    let outside = pixels[10 * 512 + 500];
    assert_eq!(
        outside,
        [216, 198, 174, 255],
        "outside Multiply mask (mask=0) must preserve exact Normal base color"
    );
    assert!(
        inside[0] < outside[0] && inside[1] < outside[1],
        "inside Multiply mask (mask=1) must darken warm base with cool blue tint: inside={inside:?} outside={outside:?}"
    );
    // Blue channel multiplies with higher tint (196/255) than red (92/255), so inside is visibly cooler.
    assert!(
        inside[2] > inside[0],
        "Multiply with cool blue tint [92,118,196] should shift warm base cooler: {inside:?}"
    );

    // Toggling the Multiply layer visibility must change composite checksum deterministically.
    let checksum_with_mul = doc.composite_checksum().expect("checksum with mul");
    doc.set_layer_visible(1, false).expect("hide multiply");
    let checksum_without_mul = doc.composite_checksum().expect("checksum without mul");
    assert_ne!(checksum_with_mul, checksum_without_mul);
    let inside_unmultiplied = doc.composite_rgba8_pixels().unwrap()[10 * 512 + 10];
    assert_eq!(inside_unmultiplied, [216, 198, 174, 255]);
    doc.set_layer_visible(1, true).expect("restore multiply");
    assert_eq!(
        doc.composite_checksum().expect("restored checksum"),
        checksum_with_mul
    );

    // 2. Verify dirty-tile tracking is localized (not whole-canvas) after clearing.
    let _ = doc.take_dirty_tiles();
    assert!(doc.dirty_tiles().is_empty());
    let local_dab = [StylusDab::new([480.0, 480.0], 0.4, 20.0, 10.0, 0.0)];
    let before_local = doc.composite_checksum().unwrap();
    doc.paint_stylus_stroke(0, &local_dab, [250, 40, 40, 255], BrushOptions::new(0.7))
        .expect("local stroke");
    let after_local = doc.composite_checksum().unwrap();
    assert_ne!(before_local, after_local);
    let dirty = doc.take_dirty_tiles();
    assert!(
        !dirty.is_empty() && dirty.len() < 64,
        "localized stroke in 512x512 doc should dirty a strict subset of 64 tiles, got {}",
        dirty.len()
    );
    assert!(doc.dirty_tiles().is_empty());

    // Undo / redo restores exact checksums.
    assert!(doc.undo().is_some());
    assert_eq!(doc.composite_checksum().unwrap(), before_local);
    assert!(doc.redo().is_some());
    assert_eq!(doc.composite_checksum().unwrap(), after_local);

    // 3. Verify pen_input -> StylusDab mapping & tilt clamping + lag recorder stats/rejections.
    let (tx, ty) = normalize_pen_tilt_degrees(90, 90);
    assert!(
        (f64::from(tx).hypot(f64::from(ty)) - 90.0).abs() < 1e-4,
        "diagonal (90,90) tilt must clamp radially to 90 deg disk"
    );
    let pen = PenSample {
        id: 1,
        phase: PenPhase::Move,
        x: IMG_CANVAS_RECT.x + 64,
        y: IMG_CANVAS_RECT.y + 64,
        pressure: 0.75,
        tilt_x: 60,
        tilt_y: -30,
        rotation: 0,
        t0_us: 1_000,
        source: PenTimeSource::Synthetic,
    };
    let mapped = pen_sample_to_stylus_dab(pen, IMG_CANVAS_RECT, 512, 512, 45.0)
        .expect("in-rect pen sample maps to StylusDab");
    assert!((mapped.center[0] - 256.0).abs() < 5.0);
    assert!((mapped.center[1] - 256.0).abs() < 5.0);
    assert_eq!(mapped.pressure, 0.75);

    let painted = PaintedSample {
        sample: pen,
        painted_us: 1_450,
    };
    assert_eq!(
        painted_sample_to_lag(painted, 1_400),
        Err(LagError::PresentBeforeRaster {
            t1_us: 1_450,
            t2_us: 1_400
        })
    );
    assert_eq!(
        doc.record_lag(2_000, 1_900, 2_500),
        Err(LagError::RasterBeforeInput {
            t0_us: 2_000,
            t1_us: 1_900
        })
    );
    doc.record_painted_lag(painted, 2_150).expect("valid lag 1");
    doc.record_lag(3_000, 3_600, 4_500).expect("valid lag 2");
    doc.record_lag(5_000, 5_300, 6_000).expect("valid lag 3");
    let stats = doc.lag_stats().expect("lag stats");
    assert_eq!(stats.count, 3);
    assert_eq!(stats.input_to_raster.min_us, 300);
    assert_eq!(stats.input_to_raster.max_us, 600);
    assert_eq!(stats.end_to_end.min_us, 1_000);
    assert_eq!(stats.end_to_end.max_us, 1_500);

    // 4. Verify additive UI preview blitting into StudioFramebuffer.
    let mut fb = StudioFramebuffer::new(320, 320);
    let before_fb_hash = fb.fnv1a_hash();
    render_image_doc_preview(&mut fb, IMG_CANVAS_RECT, &doc, rgb(232, 92, 148))
        .expect("render preview");
    assert_ne!(
        fb.fnv1a_hash(),
        before_fb_hash,
        "render_image_doc_preview must draw non-blank pixels into StudioFramebuffer"
    );
}

#[test]
fn pbr_bundle_export_and_live_viewport_checksums() {
    let mut doc = build_512_multilayer_document();
    let out_dir_a = unique_temp_dir("pbr-a");
    let out_dir_b = unique_temp_dir("pbr-b");

    let cfg = PbrAuthoringConfig::default();
    let export_a = doc
        .export_pbr_bundle(&out_dir_a, "gap07_pass_a", &cfg)
        .expect("export 512x512 PBR bundle");

    // 1. Verify exported files exist on disk, decode cleanly, and match 512x512 dimensions.
    for file in [
        "albedo.png",
        "orm.png",
        "normal.png",
        "material_manifest.json",
    ] {
        let path = out_dir_a.join(file);
        assert!(
            path.is_file(),
            "expected exported PBR file {}",
            path.display()
        );
        assert!(
            fs::metadata(&path).expect("metadata").len() > 0,
            "exported file {file} must be non-empty"
        );
    }
    let decoded = export_a
        .decode_verified()
        .expect("manifest checksums + PNG color space tags must verify");
    assert_eq!((decoded.width, decoded.height), (512, 512));
    assert_eq!(decoded.albedo.len(), 512 * 512 * 4);
    assert_eq!(decoded.orm.len(), 512 * 512 * 4);
    assert_eq!(decoded.normal.len(), 512 * 512 * 4);

    // Independently decode each PNG via texture_author::decode_rgba8_png.
    for (name, bytes) in [
        ("albedo", &export_a.albedo_png),
        ("orm", &export_a.orm_png),
        ("normal", &export_a.normal_png),
    ] {
        let (pw, ph, px) = decode_rgba8_png(bytes).expect("decode PNG");
        assert_eq!((pw, ph), (512, 512), "{name} PNG dimensions");
        assert_eq!(px.len(), 512 * 512);
    }

    // 2. Assert REAL non-flat normal AND non-flat ORM channels (spatial variance, not constant/blank).
    let stats = export_a.channel_stats().expect("channel stats");
    assert!(
        stats.all_non_flat(),
        "normal and ORM channels must all be non-flat: {stats:?}"
    );
    assert!(
        stats.normal_x.std_dev > 5.0
            && stats.normal_y.std_dev > 5.0
            && stats.normal_z.std_dev > 1.0,
        "tangent normal map must encode real sculpted relief slopes: {stats:?}"
    );
    assert!(
        stats.occlusion.std_dev > 1.0
            && stats.roughness.std_dev > 2.0
            && stats.metallic.std_dev > 2.0,
        "ORM map must have genuine variance across occlusion, roughness, and metallic: {stats:?}"
    );

    // 3. Sync into live_viewport and verify deterministic, non-blank pixel checksums.
    let mut engine = LiveViewportEngine::new(None).expect("init LiveViewportEngine");
    let mut inspector = ViewportInspectorState {
        aov_mode: ViewportAovMode::Beauty,
        ..ViewportInspectorState::default()
    };

    // First verify direct albedo sync is deterministic and non-blank.
    let albedo_sync_1 = doc
        .sync_albedo_to_live_viewport(&mut engine, &mut inspector, 96, 72)
        .expect("sync albedo pass 1");
    let albedo_sync_2 = doc
        .sync_albedo_to_live_viewport(&mut engine, &mut inspector, 96, 72)
        .expect("sync albedo pass 2");
    assert!(albedo_sync_1.non_black_pixels > 0);
    assert_ne!(albedo_sync_1.viewport_checksum, 0);
    assert_eq!(
        albedo_sync_1.viewport_checksum, albedo_sync_2.viewport_checksum,
        "identical ImageDocument state must produce deterministic live_viewport checksum"
    );

    // Next sync the FULL PBR bundle (albedo + ORM + normal) via add_wear_material.
    let pbr_sync_1 = export_a
        .sync_to_live_viewport(
            &mut engine,
            &mut inspector,
            &DEFAULT_VIEWPORT_PBR_TARGETS,
            96,
            72,
        )
        .expect("sync PBR bundle pass 1");
    let pbr_sync_2 = export_a
        .sync_to_live_viewport(
            &mut engine,
            &mut inspector,
            &DEFAULT_VIEWPORT_PBR_TARGETS,
            96,
            72,
        )
        .expect("sync PBR bundle pass 2");
    assert!(pbr_sync_1.non_black_pixels > 0);
    assert_ne!(pbr_sync_1.viewport_checksum, 0);
    assert_eq!(
        pbr_sync_1.viewport_checksum, pbr_sync_2.viewport_checksum,
        "identical PBR bundle must produce deterministic live_viewport checksum"
    );

    // 4. Edit layers/mask/strokes, re-export PBR, re-sync -> live_viewport checksum MUST change!
    doc.set_layer_mask_rect(1, 256, 0, 256, 512, 1.0, 0.0)
        .expect("flip Multiply mask to right half");
    let mut edit_dabs = Vec::new();
    for i in 0..20 {
        let t = i as f64 / 19.0;
        edit_dabs.push(StylusDab::new(
            [64.0 + t * 384.0, 64.0 + t * 384.0],
            1.0,
            40.0,
            -25.0,
            30.0,
        ));
    }
    doc.paint_stylus_stroke(
        2,
        &edit_dabs,
        [28, 236, 132, 255],
        BrushOptions {
            size_scale: 1.4,
            hardness: 0.75,
            opacity_scale: 1.0,
            stabilize: true,
        },
    )
    .expect("paint bright green diagonal edit");

    let export_b = doc
        .export_pbr_bundle(&out_dir_b, "gap07_pass_b", &cfg)
        .expect("export updated PBR bundle");
    assert_ne!(
        export_a.manifest.albedo_hash, export_b.manifest.albedo_hash,
        "edited layers/mask must change exported albedo hash"
    );

    let pbr_sync_b = export_b
        .sync_to_live_viewport(
            &mut engine,
            &mut inspector,
            &DEFAULT_VIEWPORT_PBR_TARGETS,
            96,
            72,
        )
        .expect("sync updated PBR bundle");
    assert!(pbr_sync_b.non_black_pixels > 0);
    assert_ne!(
        pbr_sync_1.viewport_checksum, pbr_sync_b.viewport_checksum,
        "edited layers/mask/strokes must change live_viewport rendered pixel checksum"
    );

    let _ = fs::remove_dir_all(&out_dir_a);
    let _ = fs::remove_dir_all(&out_dir_b);
}

#[test]
fn habit_64x64_texture_paint_canvas_round_trip_and_downsample_compat() {
    // 1. Existing 64x64 Habit TexturePaintCanvas workflow round-trips 1:1 through ImageDocument.
    let mut habit = TexturePaintCanvas::default();
    habit.begin_stroke();
    habit.paint_dab_with_pressure(0.2, 0.3, 0.9);
    habit.paint_dab_with_pressure(0.7, 0.8, 0.45);
    let original_pixels = habit.pixels.clone();

    let doc64 = ImageDocument::from_habit_canvas(&habit).expect("import 64x64 habit canvas");
    assert_eq!((doc64.width(), doc64.height()), (64, 64));
    let mut restored = TexturePaintCanvas::default();
    doc64
        .sync_to_habit_canvas(&mut restored)
        .expect("sync back to 64x64 habit canvas");
    assert_eq!(
        restored.pixels, original_pixels,
        "64x64 Habit canvas round-trip must preserve every RGBA8 pixel"
    );

    // 2. High-resolution 512x512 multi-layer document syncs cleanly into a 64x64 Habit canvas
    //    and publishes through the existing AssetDb PNG path untouched.
    let doc512 = build_512_multilayer_document();
    let mut downsampled = doc512
        .to_habit_canvas()
        .expect("downsample 512x512 doc to 64x64 habit canvas");
    assert_eq!((downsampled.width, downsampled.height), (64, 64));
    assert_eq!(downsampled.pixels.len(), 64 * 64);
    assert_ne!(
        downsampled.pixels,
        TexturePaintCanvas::default().pixels,
        "downsampled Habit canvas must carry the painted 512x512 multi-layer image"
    );

    // Left corner (inside Multiply mask) must be darker/cooler than right corner (outside mask).
    let left_corner = downsampled.pixels[64 + 1];
    let right_corner = downsampled.pixels[64 + 62];
    assert!(
        left_corner[0] < right_corner[0] && left_corner[2] > left_corner[0],
        "downsampled Habit canvas must preserve Multiply+mask contrast: left={left_corner:?} right={right_corner:?}"
    );

    let mut db = AssetDb::new();
    let rev = downsampled
        .commit_to_asset_db(&mut db)
        .expect("commit synced 64x64 Habit canvas to AssetDb");
    assert!(rev >= 1);
    let png = downsampled
        .export_png_and_publish(&mut db)
        .expect("export PNG from synced 64x64 Habit canvas");
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
}
