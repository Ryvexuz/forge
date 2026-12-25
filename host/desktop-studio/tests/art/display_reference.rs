//! Cross-mode checks against the native OCIO capture, including transparent RGB.
use color::reference::{GPU_CODE_TOLERANCE, LUT_SIZE, PATCHES, Patch};
use desktop_studio::{
    CapabilityPipeline, DesktopStudioApp,
    live_viewport::{LiveViewportEngine, decode_ppm_rgba8, load_or_bake_aces_lut3d},
    modes_ui::IMG_CANVAS_RECT,
    resolve_studio_ffmpeg,
    studio_shell::StudioId,
    viewport::{VIEWPORT_HEIGHT, VIEWPORT_WIDTH},
};
use editor_shell::viewport_state::ViewportInspectorState;
use gpu::rt_types::RtEnvironment;
use mediaio::{
    limits::DecodeLimits,
    png::{PngColorType, decode_png_raw},
};

use crate::fixture;

fn expected(patch: Patch) -> [u8; 4] {
    let [r, g, b] = patch.display_codes();
    [r, g, b, (patch.alpha * 255.).round() as u8]
}

fn decode(bytes: &[u8], width: u32, height: u32) -> Vec<u8> {
    let png = decode_png_raw(bytes, &DecodeLimits::standard_4k()).unwrap();
    assert_eq!(
        (png.width, png.height, png.bit_depth, png.color_type),
        (width, height, 8, PngColorType::Rgba)
    );
    png.data
}

#[test]
fn physics_still_encodes_the_view_once_with_straight_alpha() {
    let input = PATCHES.map(Patch::input);
    let png = CapabilityPipeline::export_aces_png(4, 3, input.as_flattened()).unwrap();
    let actual = decode(&png, 4, 3);
    println!("still={actual:?}");
    assert_eq!(actual, PATCHES.map(expected).as_flattened());
}

#[test]
fn malformed_stills_are_rejected_before_conversion() {
    for bad in [
        &[0.; 5][..],
        &[0.; 3],
        &[f32::NAN, 0., 0., 1.],
        &[1., f32::INFINITY, 0., 0.],
        &[0., 0., 0., 1.01],
        &[0., 0., 0., -0.1],
    ] {
        assert!(
            CapabilityPipeline::export_aces_png(1, 1, bad).is_err(),
            "{bad:?}"
        );
    }
    assert!(CapabilityPipeline::export_aces_png(u32::MAX, u32::MAX, &[]).is_err());
    assert!(CapabilityPipeline::export_aces_png(0, 0, &[]).is_err());
}

#[test]
fn live_beauty_uses_the_pinned_view_and_caches_the_correct_lut() {
    let mut cache = asset_db::DerivedCache::open(fixture::scratch()).unwrap();
    let (cold, hit) = load_or_bake_aces_lut3d(Some(&mut cache)).unwrap();
    assert!(!hit);
    let mut engine = LiveViewportEngine::new(Some(&mut cache)).unwrap();
    assert!(engine.aces_lut_cache_hit);
    let tracer = &engine.path_tracer;
    println!(
        "ADAPTER={} software={} backend={:?} mode={:?}",
        tracer.adapter_name(),
        tracer.is_software_fallback(),
        tracer.backend(),
        engine.active_rt_backend()
    );
    assert!(engine.aces_lut.entries == cold.entries);
    check_albedo_import(&mut engine);
    let mut view = ViewportInspectorState::default();
    // Entire frustum is above the scene, so the Beauty pass sees only the constant sky.
    view.camera.target = [0., 100., 0.];
    view.camera.pitch = -1.2;
    view.camera.fov_y_rad = 0.25;
    view.lighting.exposure_ev = 0.;
    view.lighting.white_balance_k = 6500.;
    let mut peak = 0;
    let mut wrong = 0;
    for (i, patch) in PATCHES.into_iter().enumerate() {
        engine.env = RtEnvironment {
            enabled: true,
            zenith: patch.linear_rgb,
            horizon: patch.linear_rgb,
            ..RtEnvironment::default()
        };
        view.lighting.aces_ocio_enabled = true;
        view.accum_dirty = true;
        let (w, h, rgba) = engine.render_step(&mut view, 64, 64).unwrap();
        assert_eq!((w, h, rgba.len()), (64, 64, 64 * 64 * 4));
        let reference = patch.display_codes();
        let mut error = 0;
        for pixel in rgba.as_chunks::<4>().0 {
            for c in 0..3 {
                error = error.max(pixel[c].abs_diff(reference[c]));
            }
            assert_eq!(pixel[3], 255); // Sky is opaque.
        }
        println!(
            "patch {i} expected={reference:?} observed={:?} peak={error}",
            &rgba[..4]
        );
        peak = peak.max(error);
        view.lighting.aces_ocio_enabled = false;
        let (_, _, alternate) = engine.render_step(&mut view, 64, 64).unwrap();
        if alternate
            .as_chunks::<4>()
            .0
            .iter()
            .all(|p| (0..3).any(|c| p[c].abs_diff(reference[c]) > GPU_CODE_TOLERANCE))
        {
            wrong += 1;
        }
    }
    println!(
        "lut={} peak={peak} alternate_mismatches={wrong}",
        engine.aces_lut.size
    );
    assert!(wrong > 0);
    assert!(peak <= GPU_CODE_TOLERANCE);
    assert_eq!(engine.aces_lut.size, LUT_SIZE);
}

// PPM stores opaque display codes, not linear radiance. Sample the actual uploaded
// atlas at texel centers before any lighting, comparing with the color crate's sRGB decoder.
fn check_albedo_import(engine: &mut LiveViewportEngine) {
    let mut ppm = b"P6\n4 3\n255\n".to_vec();
    for patch in PATCHES {
        ppm.extend_from_slice(&patch.display_codes());
    }
    let (w, h, rgba) = decode_ppm_rgba8(&ppm).unwrap();
    assert_eq!((w, h), (4, 3));
    for (actual, patch) in rgba.as_chunks::<4>().0.iter().zip(PATCHES) {
        assert_eq!(actual[..3], patch.display_codes());
        assert_eq!(actual[3], 255);
    }
    engine.reload_albedo_texture_rgba8(w, h, &rgba).unwrap();
    let reference = color::ocio_lut::srgb_rgba8_to_linear_rgba32f(&rgba).unwrap();
    for (i, expected) in reference.iter().enumerate() {
        let uv = [(i % 4) as f32 / 4. + 0.125, ((i / 4) as f32 + 0.5) / 3.];
        let sample = engine
            .rt_scene
            .texture_atlas
            .sample_rgba(engine.albedo_tex_id, uv, 0.);
        for c in 0..4 {
            assert!(
                (sample[c] - expected[c]).abs() <= color::reference::NATIVE_TOLERANCE,
                "{i} {sample:?} != {expected:?}"
            );
        }
    }
}

#[test]
fn ppm_range_and_header_cannot_contaminate_display_codes() {
    let expected = vec![255, 128, 0, 255];
    for bytes in [
        &b"P3\n1 1\n10\n10 # 2\n5 0"[..],
        b"P6\n1 1\n10\n\x0A\x05\x00",
        b"P6\r\n1 1\r\n10\r\n\x0A\x05\x00",
    ] {
        assert_eq!(decode_ppm_rgba8(bytes).unwrap(), (1, 1, expected.clone()));
    }
    assert!(decode_ppm_rgba8(b"P6\n4294967295 4294967295\n255\n").is_err());
    assert_eq!(
        decode_ppm_rgba8(b"P6\n1 1\n255\r\n# ").unwrap().2,
        [10, 35, 32, 255]
    );
    for bad in [
        &b"P3\n1 1\n10\n12 2 3"[..],
        b"P6\n1 1\n10\n\x00\x0B\x00",
        b"P6\n1 1\n255\n\x01\x02",
        b"P3\n1 1\n255\n1 2 invalid 3",
        b"P3\n1 1\n255\n1 2 3 4",
        b"P6\n1 1\n255\r\nabc\n",
    ] {
        assert!(decode_ppm_rgba8(bad).is_err(), "{bad:?}");
    }
}

fn chart() -> DesktopStudioApp {
    let mut app = DesktopStudioApp::new();
    app.paused = true;
    app.select_studio(StudioId::ImageTexture);
    let paint = &mut app.workspace.interactive.paint;
    assert_eq!((paint.width, paint.height), (64, 64));
    // 4×3 grid of 16-pixel swatches. Repeat the first row in the extra space.
    for (y, row) in paint.pixels.as_chunks_mut::<64>().0.iter_mut().enumerate() {
        for (x, px) in row.iter_mut().enumerate() {
            *px = expected(PATCHES[(y / 16 * 4 + x / 16) % PATCHES.len()]);
        }
    }
    paint
        .commit_to_asset_db(&mut app.workspace.context.doc.db)
        .unwrap();
    app
}

#[test]
fn texture_png_and_dcc_material_keep_straight_codes() {
    let mut app = chart();
    let source = fixture::canvas(&app).to_vec();
    // Other tests in this program export to the default scratch name.
    let path = fixture::scratch().join("chart.png");
    app.export_image_png_to_path(&path).unwrap();
    fixture::compare(&source, &decode(&std::fs::read(path).unwrap(), 64, 64)).unwrap();
    app.select_studio(StudioId::Dcc);
    app.run_active_preset().unwrap();
    let preview = app
        .workspace
        .context
        .doc
        .db
        .get_by_uri("dcc://hero/albedo_preview")
        .unwrap();
    fixture::compare(&source, &preview.payload).unwrap();
    let path = fixture::scratch().join("patches.glb");
    fixture::compare(&source, &fixture::export(&mut app, &path).unwrap()).unwrap();
}

#[test]
fn paint_panel_and_video_show_the_same_rgb_swatches() {
    let mut app = chart();
    app.step_and_render().unwrap();
    let video = fixture::scratch().join("paint.mp4");
    app.export_media_mp4(&video, 1).unwrap();
    let frame = std::process::Command::new(resolve_studio_ffmpeg().unwrap())
        .args(["-v", "error", "-xerror", "-i"])
        .arg(video)
        .args([
            "-map",
            "0:v:0",
            "-frames:v",
            "1",
            "-pix_fmt",
            "rgba",
            "-f",
            "rawvideo",
            "pipe:1",
        ])
        .output()
        .unwrap();
    assert!(
        frame.status.success(),
        "{}",
        String::from_utf8_lossy(&frame.stderr)
    );
    assert_eq!(frame.stdout.len(), VIEWPORT_WIDTH * VIEWPORT_HEIGHT * 4);
    let mut peak = 0;
    let mut interior_peak = 0;
    let mut interior_losses = 0;
    for (i, patch) in PATCHES.into_iter().enumerate() {
        let x = IMG_CANVAS_RECT.x as usize + (i % 4) * 32 + 16;
        let y = IMG_CANVAS_RECT.y as usize + (i / 4) * 32 + 16;
        let index = y * VIEWPORT_WIDTH + x;
        let [b, g, r, _] = app.framebuffer().pixels()[index].to_le_bytes();
        let rgb = patch.display_codes();
        assert_eq!([r, g, b], rgb, "paint {i}");
        let decoded = &frame.stdout[index * 4..index * 4 + 4];
        println!("paint {i} {rgb:?} video={decoded:?}");
        assert_eq!(decoded[3], 255);
        for c in 0..3 {
            peak = peak.max(rgb[c].abs_diff(decoded[c]));
        }
        // The lossy MP4 may vary even away from the swatch boundaries. Report
        // every 13×13 interior in addition to gating the twelve chart centers.
        for row in y - 6..=y + 6 {
            for col in x - 6..=x + 6 {
                let start = 4 * (row * VIEWPORT_WIDTH + col);
                let error = (0..3)
                    .map(|c| rgb[c].abs_diff(frame.stdout[start + c]))
                    .max()
                    .unwrap();
                interior_losses += usize::from(error > GPU_CODE_TOLERANCE);
                interior_peak = interior_peak.max(error);
            }
        }
    }
    println!("video peak={peak} interior_peak={interior_peak} outside_budget={interior_losses}");
    assert!(peak <= GPU_CODE_TOLERANCE);
}
