use desktop_studio::DesktopStudioApp;
use desktop_studio::modes_ui::{
    IMG_CANVAS_RECT, IMG_COLOR_BTN, IMG_LAYER_ADD_BTN, IMG_LAYER_MODE_BTN, IMG_LAYER_NEXT_BTN,
    IMG_LAYER_PREV_BTN, IMG_LAYER_VIS_BTN, IMG_PBR_CHANNEL_BTN, IMG_SYNC_HABIT_BTN, ModeUiAction,
    UiRect,
};
use desktop_studio::studio_shell::{
    DEFAULT_IMAGE_DOC_DIM, ImagePreviewChannel, StudioId, TexturePaintCanvas,
};
use desktop_studio::viewport::{StudioFramebuffer, VIEWPORT_HEIGHT, VIEWPORT_WIDTH};
use desktop_studio::win32_host::{HostEvent, Placement, PresenterMode, Win32Window};
use raster::brush_engine::lag::LagError;
use window_input::latency::FakeClock;
use window_input::pen::{PenPhase, PenSample, PenTimeSource};

fn image_studio_app() -> DesktopStudioApp {
    let mut app = DesktopStudioApp::new();
    app.select_studio(StudioId::ImageTexture);
    app
}

fn click_rect(app: &mut DesktopStudioApp, rect: UiRect) {
    let x = rect.x + rect.w / 2;
    let y = rect.y + rect.h / 2;
    assert!(app.handle_event(HostEvent::Click { x, y }).unwrap());
    assert!(
        app.handle_event(HostEvent::ViewportPointerDown {
            x,
            y,
            right_button: false,
            shift: false,
        })
        .unwrap()
    );
    assert!(app.handle_event(HostEvent::ViewportPointerUp).unwrap());
}

fn pen_sample(
    id: u32,
    phase: PenPhase,
    pos: (i32, i32),
    pressure: f32,
    tilt: (i16, i16),
    rotation: u16,
    t0_us: u64,
) -> PenSample {
    PenSample {
        id,
        phase,
        x: pos.0,
        y: pos.1,
        pressure,
        tilt_x: tilt.0,
        tilt_y: tilt.1,
        rotation,
        t0_us,
        source: PenTimeSource::Synthetic,
    }
}

fn canvas_fb_snapshot(fb: &StudioFramebuffer) -> Vec<u32> {
    let fb_w = fb.width();
    let pixels = fb.pixels();
    let mut out = Vec::with_capacity((IMG_CANVAS_RECT.w * IMG_CANVAS_RECT.h) as usize);
    for dy in 0..IMG_CANVAS_RECT.h {
        let row = (IMG_CANVAS_RECT.y + dy) as usize * fb_w;
        for dx in 0..IMG_CANVAS_RECT.w {
            out.push(pixels[row + (IMG_CANVAS_RECT.x + dx) as usize]);
        }
    }
    out
}

fn diff_count_u32(a: &[u32], b: &[u32]) -> usize {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).filter(|(x, y)| x != y).count()
}

fn diff_count_rgba(a: &[[u8; 4]], b: &[[u8; 4]]) -> usize {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).filter(|(x, y)| x != y).count()
}

fn canvas_point(du: i32, dv: i32) -> (i32, i32) {
    (IMG_CANVAS_RECT.x + du, IMG_CANVAS_RECT.y + dv)
}

#[test]
fn live_interactive_pen_and_mouse_strokes_drive_image_doc_preview_and_headless_present() {
    let mut app = image_studio_app();
    assert!(!app.workspace.interactive.image_doc_active());

    // Toggle multi-layer Image Studio mode on via the live UI button.
    click_rect(&mut app, IMG_LAYER_MODE_BTN);
    assert!(app.workspace.interactive.image_doc_active());
    {
        let doc = app
            .workspace
            .interactive
            .image_doc
            .as_ref()
            .expect("multi-layer doc active");
        assert_eq!(
            (doc.width(), doc.height()),
            (DEFAULT_IMAGE_DOC_DIM, DEFAULT_IMAGE_DOC_DIM)
        );
        assert_eq!(doc.layer_count(), 1);
    }

    // Initial render populates the dirty-tile preview cache and draws into IMG_CANVAS_RECT.
    let _ = app.step_and_render().unwrap();
    let initial_cache_updates = app.workspace.interactive.image_preview_cache.update_count;
    assert_eq!(initial_cache_updates, 1);
    let baseline_fb = canvas_fb_snapshot(app.framebuffer());
    let baseline_cache = app
        .workspace
        .interactive
        .image_preview_cache
        .pixels()
        .to_vec();

    // Idle frame must not recomposite the document (OP-G07 Nit 1).
    let _ = app.step_and_render().unwrap();
    assert_eq!(
        app.workspace.interactive.image_preview_cache.update_count, initial_cache_updates,
        "idle step_and_render frame must do zero preview recompositing"
    );

    // Drive a real streaming pen stroke with pressure, tilt, and GAP-05 rotation in the top-left corner.
    let clock = FakeClock::new(1_200);
    let mut painted_samples = Vec::new();
    let pen_events = [
        pen_sample(
            11,
            PenPhase::Down,
            canvas_point(14, 14),
            0.75,
            (35, -20),
            45,
            1_000,
        ),
        pen_sample(
            11,
            PenPhase::Move,
            canvas_point(20, 18),
            0.90,
            (50, -25),
            90,
            1_300,
        ),
        pen_sample(
            11,
            PenPhase::Move,
            canvas_point(26, 22),
            1.0,
            (60, -30),
            135,
            1_600,
        ),
        pen_sample(
            11,
            PenPhase::Up,
            canvas_point(26, 22),
            0.0,
            (0, 0),
            135,
            1_900,
        ),
    ];

    for sample in pen_events {
        let (keep_running, painted) = app
            .handle_timed_event(HostEvent::Pen(sample), &clock)
            .unwrap();
        assert!(keep_running);
        if let Some(dab) = painted {
            painted_samples.push(dab);
        }
        clock.advance(300);
    }

    assert!(!app.pen_active);
    assert_eq!(painted_samples.len(), 3);
    assert!(
        !app.workspace
            .interactive
            .image_doc
            .as_ref()
            .unwrap()
            .has_active_stroke(),
        "PenPhase::Up must close the active streaming stroke"
    );

    // Record t0 -> t1 -> t2 lag on the ImageDocument and verify rejection of inverted present_us.
    assert_eq!(
        app.record_image_doc_present_lag(painted_samples[0], painted_samples[0].painted_us - 1),
        Err(LagError::PresentBeforeRaster {
            t1_us: painted_samples[0].painted_us,
            t2_us: painted_samples[0].painted_us - 1,
        })
    );
    for (idx, &painted) in painted_samples.iter().enumerate() {
        let present_us = painted.painted_us + 250 + idx as u64 * 50;
        assert!(
            app.record_image_doc_present_lag(painted, present_us)
                .unwrap()
                .is_some()
        );
    }
    let lag_stats = app
        .workspace
        .interactive
        .image_doc
        .as_ref()
        .unwrap()
        .lag_stats()
        .expect("recorded 3 valid lag samples");
    assert_eq!(lag_stats.count, 3);
    assert!(lag_stats.end_to_end.min_us >= 450);

    // Step and render: localized pen stroke must dirty a strict subset of the 16 tiles (4x4 @ 64px)
    // and produce visible pixel deltas in both the preview cache and the framebuffer.
    let _ = app.step_and_render().unwrap();
    let cache = &app.workspace.interactive.image_preview_cache;
    assert_eq!(cache.update_count, initial_cache_updates + 1);
    assert!(
        cache.last_dirty_tiles >= 1 && cache.last_dirty_tiles < 16,
        "localized corner stroke in 256x256 doc should dirty a strict subset of 16 tiles, got {}",
        cache.last_dirty_tiles
    );
    let after_pen_cache = cache.pixels().to_vec();
    let after_pen_fb = canvas_fb_snapshot(app.framebuffer());
    assert!(
        diff_count_rgba(&baseline_cache, &after_pen_cache) > 0,
        "pen stroke must produce non-zero pixel delta in ImageDocument preview cache"
    );
    assert!(
        diff_count_u32(&baseline_fb, &after_pen_fb) > 0,
        "pen stroke must produce visible pixel delta inside IMG_CANVAS_RECT on framebuffer"
    );
    assert_eq!(
        after_pen_cache,
        app.workspace
            .interactive
            .image_doc
            .as_ref()
            .unwrap()
            .composite_rgba8_pixels()
            .unwrap(),
        "incremental preview cache must match full composite bit-for-bit"
    );

    // Drive a real mouse drag stroke in the bottom-right corner and verify another distinct delta.
    let (mx0, my0) = canvas_point(104, 104);
    let (mx1, my1) = canvas_point(114, 114);
    app.handle_event(HostEvent::ViewportPointerDown {
        x: mx0,
        y: my0,
        right_button: false,
        shift: false,
    })
    .unwrap();
    app.handle_event(HostEvent::ViewportPointerDrag {
        x: mx1,
        y: my1,
        dx: mx1 - mx0,
        dy: my1 - my0,
        right_button: false,
        shift: false,
    })
    .unwrap();
    app.handle_event(HostEvent::ViewportPointerUp).unwrap();

    let _ = app.step_and_render().unwrap();
    let after_mouse_fb = canvas_fb_snapshot(app.framebuffer());
    assert!(
        diff_count_u32(&after_pen_fb, &after_mouse_fb) > 0,
        "mouse stroke must produce additional visible delta in IMG_CANVAS_RECT"
    );

    // Present headlessly through Win32Window::open(..., Placement::Headless) and verify readback
    // when a GPU adapter is available.
    let mut headless = Win32Window::open(
        "GAP-07w Image Studio Interactive Headless",
        VIEWPORT_WIDTH,
        VIEWPORT_HEIGHT,
        Placement::Headless,
    )
    .expect("open headless window");
    headless
        .present(app.framebuffer())
        .expect("present Image Studio framebuffer headlessly");
    if headless.presenter_mode() == PresenterMode::HeadlessGpu {
        let readback = headless
            .read_back_presented_rgba8()
            .expect("readback presented headless frame");
        let fb_pixels = app.framebuffer().pixels();
        assert_eq!(readback.len(), fb_pixels.len() * 4);
        // Spot-check painted IMG_CANVAS_RECT pixels in readback against StudioFramebuffer.
        let fb_w = app.framebuffer().width();
        for dy in (0..IMG_CANVAS_RECT.h).step_by(8) {
            for dx in (0..IMG_CANVAS_RECT.w).step_by(8) {
                let idx =
                    (IMG_CANVAS_RECT.y + dy) as usize * fb_w + (IMG_CANVAS_RECT.x + dx) as usize;
                let px = fb_pixels[idx];
                let expected = [
                    ((px >> 16) & 0xFF) as u8,
                    ((px >> 8) & 0xFF) as u8,
                    (px & 0xFF) as u8,
                    255_u8,
                ];
                let got = &readback[idx * 4..idx * 4 + 4];
                assert_eq!(
                    got, &expected,
                    "headless GPU readback mismatch at idx {idx}"
                );
            }
        }
    }

    // Undo / redo via live HostEvent::Undo and HostEvent::Redo updates the live framebuffer.
    app.handle_event(HostEvent::Undo).unwrap();
    let _ = app.step_and_render().unwrap();
    let after_undo_fb = canvas_fb_snapshot(app.framebuffer());
    assert_eq!(
        after_undo_fb, after_pen_fb,
        "undoing the mouse stroke must restore the post-pen framebuffer exactly"
    );

    app.handle_event(HostEvent::Redo).unwrap();
    let _ = app.step_and_render().unwrap();
    let after_redo_fb = canvas_fb_snapshot(app.framebuffer());
    assert_eq!(
        after_redo_fb, after_mouse_fb,
        "redoing the mouse stroke must restore the post-mouse framebuffer exactly"
    );
}

#[test]
fn interactive_layer_switching_visibility_and_isolation() {
    let mut app = image_studio_app();
    click_rect(&mut app, IMG_LAYER_MODE_BTN);
    assert_eq!(app.workspace.interactive.active_image_layer_index(), 0);
    let _ = app.step_and_render().unwrap();
    let blank_fb = canvas_fb_snapshot(app.framebuffer());

    // Paint an amber stroke in the top-left quadrant on layer 0.
    let (l0x, l0y) = canvas_point(28, 28);
    let clock = FakeClock::new(100);
    for sample in [
        pen_sample(1, PenPhase::Down, (l0x, l0y), 1.0, (20, 10), 0, 50),
        pen_sample(
            1,
            PenPhase::Move,
            (l0x + 10, l0y + 6),
            1.0,
            (25, 10),
            15,
            80,
        ),
        pen_sample(1, PenPhase::Up, (l0x + 10, l0y + 6), 0.0, (0, 0), 15, 110),
    ] {
        app.handle_timed_event(HostEvent::Pen(sample), &clock)
            .unwrap();
        clock.advance(50);
    }
    let _ = app.step_and_render().unwrap();
    let layer0_only_fb = canvas_fb_snapshot(app.framebuffer());
    assert!(diff_count_u32(&blank_fb, &layer0_only_fb) > 0);

    // Add layer 1 via the live +LYR button and cycle brush color to Glacier Cyan.
    click_rect(&mut app, IMG_LAYER_ADD_BTN);
    assert_eq!(
        app.workspace
            .interactive
            .image_doc
            .as_ref()
            .unwrap()
            .layer_count(),
        2
    );
    assert_eq!(app.workspace.interactive.active_image_layer_index(), 1);
    click_rect(&mut app, IMG_COLOR_BTN);

    // Paint a cyan stroke in the bottom-right quadrant on layer 1.
    let (l1x, l1y) = canvas_point(96, 96);
    for sample in [
        pen_sample(2, PenPhase::Down, (l1x, l1y), 1.0, (-30, 20), 60, 300),
        pen_sample(
            2,
            PenPhase::Move,
            (l1x + 10, l1y + 6),
            1.0,
            (-35, 25),
            90,
            340,
        ),
        pen_sample(2, PenPhase::Up, (l1x + 10, l1y + 6), 0.0, (0, 0), 90, 380),
    ] {
        app.handle_timed_event(HostEvent::Pen(sample), &clock)
            .unwrap();
        clock.advance(50);
    }
    let _ = app.step_and_render().unwrap();
    let both_layers_composite_fb = canvas_fb_snapshot(app.framebuffer());
    assert!(
        diff_count_u32(&layer0_only_fb, &both_layers_composite_fb) > 0,
        "painting layer 1 must change the composite framebuffer"
    );

    // Switch to ActiveLayer preview to verify layers 0 and 1 are strictly distinct.
    app.execute_mode_ui_action(ModeUiAction::ImageSetPbrChannel(
        ImagePreviewChannel::ActiveLayer,
    ))
    .unwrap();
    let _ = app.step_and_render().unwrap();
    let active_layer1_fb = canvas_fb_snapshot(app.framebuffer());
    let active_layer1_pixels = app
        .workspace
        .interactive
        .image_preview_cache
        .pixels()
        .to_vec();

    // Switch back to layer 0 via live `<` button (IMG_LAYER_PREV_BTN).
    click_rect(&mut app, IMG_LAYER_PREV_BTN);
    assert_eq!(app.workspace.interactive.active_image_layer_index(), 0);
    let _ = app.step_and_render().unwrap();
    let active_layer0_fb = canvas_fb_snapshot(app.framebuffer());
    let active_layer0_pixels = app
        .workspace
        .interactive
        .image_preview_cache
        .pixels()
        .to_vec();

    assert_ne!(
        active_layer0_fb, active_layer1_fb,
        "ActiveLayer preview for layer 0 and layer 1 must be visually distinct"
    );
    assert_ne!(active_layer0_pixels, active_layer1_pixels);

    // Switch back to layer 1 via live `>` button (IMG_LAYER_NEXT_BTN) and return to Composite.
    click_rect(&mut app, IMG_LAYER_NEXT_BTN);
    assert_eq!(app.workspace.interactive.active_image_layer_index(), 1);
    app.execute_mode_ui_action(ModeUiAction::ImageSetPbrChannel(
        ImagePreviewChannel::Composite,
    ))
    .unwrap();
    let _ = app.step_and_render().unwrap();
    assert_eq!(
        canvas_fb_snapshot(app.framebuffer()),
        both_layers_composite_fb
    );

    // Toggle layer 1 visibility OFF via live VIS button -> composite matches layer 0 alone.
    click_rect(&mut app, IMG_LAYER_VIS_BTN);
    assert!(
        !app.workspace
            .interactive
            .image_doc
            .as_ref()
            .unwrap()
            .layer(1)
            .unwrap()
            .visible
    );
    let _ = app.step_and_render().unwrap();
    assert_eq!(
        canvas_fb_snapshot(app.framebuffer()),
        layer0_only_fb,
        "hiding layer 1 must leave only layer 0 visible in the composite preview"
    );

    // Toggle layer 1 visibility back ON -> composite restores both layers identically.
    click_rect(&mut app, IMG_LAYER_VIS_BTN);
    assert!(
        app.workspace
            .interactive
            .image_doc
            .as_ref()
            .unwrap()
            .layer(1)
            .unwrap()
            .visible
    );
    let _ = app.step_and_render().unwrap();
    assert_eq!(
        canvas_fb_snapshot(app.framebuffer()),
        both_layers_composite_fb,
        "re-showing layer 1 must restore the exact multi-layer composite"
    );

    // Explicitly select layer 0 via ModeUiAction::ImageLayerSelect(0), paint on layer 0,
    // and verify layer 1's isolated pixels remain completely untouched.
    app.execute_mode_ui_action(ModeUiAction::ImageLayerSelect(0))
        .unwrap();
    assert_eq!(app.workspace.interactive.active_image_layer_index(), 0);
    let (l0b_x, l0b_y) = canvas_point(30, 96);
    app.handle_event(HostEvent::ViewportPointerDown {
        x: l0b_x,
        y: l0b_y,
        right_button: false,
        shift: false,
    })
    .unwrap();
    app.handle_event(HostEvent::ViewportPointerUp).unwrap();

    let layer1_after = app
        .workspace
        .interactive
        .image_doc
        .as_ref()
        .unwrap()
        .preview_rgba8_pixels(ImagePreviewChannel::ActiveLayer, 1)
        .unwrap();
    assert_eq!(
        layer1_after, active_layer1_pixels,
        "painting after switching back to layer 0 must not alter layer 1"
    );
}

#[test]
fn interactive_pbr_channel_preview_switching_updates_live_framebuffer() {
    let mut app = image_studio_app();
    click_rect(&mut app, IMG_LAYER_MODE_BTN);

    // Configure distinct PBR material properties across two layers:
    // layer 0 matte dielectric vs layer 1 shiny metallic.
    {
        let doc = app.workspace.interactive.image_doc.as_mut().unwrap();
        doc.set_layer_pbr_params(0, 0.82, 0.04).unwrap();
    }
    let (p0x, p0y) = canvas_point(36, 40);
    app.handle_event(HostEvent::ViewportPointerDown {
        x: p0x,
        y: p0y,
        right_button: false,
        shift: false,
    })
    .unwrap();
    app.handle_event(HostEvent::ViewportPointerDrag {
        x: p0x + 24,
        y: p0y + 16,
        dx: 24,
        dy: 16,
        right_button: false,
        shift: false,
    })
    .unwrap();
    app.handle_event(HostEvent::ViewportPointerUp).unwrap();

    click_rect(&mut app, IMG_LAYER_ADD_BTN);
    click_rect(&mut app, IMG_COLOR_BTN);
    {
        let doc = app.workspace.interactive.image_doc.as_mut().unwrap();
        doc.set_layer_pbr_params(1, 0.14, 0.92).unwrap();
    }
    let (p1x, p1y) = canvas_point(72, 76);
    app.handle_event(HostEvent::Pen(pen_sample(
        5,
        PenPhase::Down,
        (p1x, p1y),
        1.0,
        (40, -15),
        30,
        1_000,
    )))
    .unwrap();
    app.handle_event(HostEvent::Pen(pen_sample(
        5,
        PenPhase::Move,
        (p1x + 22, p1y + 14),
        1.0,
        (45, -20),
        60,
        1_200,
    )))
    .unwrap();
    app.handle_event(HostEvent::Pen(pen_sample(
        5,
        PenPhase::Up,
        (p1x + 22, p1y + 14),
        0.0,
        (0, 0),
        60,
        1_400,
    )))
    .unwrap();

    // 1. Composite (initial channel)
    assert_eq!(
        app.workspace.interactive.image_preview_channel,
        ImagePreviewChannel::Composite
    );
    let _ = app.step_and_render().unwrap();
    let composite_fb = canvas_fb_snapshot(app.framebuffer());

    // 2. Cycle via live CH button -> ActiveLayer
    click_rect(&mut app, IMG_PBR_CHANNEL_BTN);
    assert_eq!(
        app.workspace.interactive.image_preview_channel,
        ImagePreviewChannel::ActiveLayer
    );
    let _ = app.step_and_render().unwrap();
    let active_layer_fb = canvas_fb_snapshot(app.framebuffer());

    // 3. Cycle via live CH button -> Orm
    click_rect(&mut app, IMG_PBR_CHANNEL_BTN);
    assert_eq!(
        app.workspace.interactive.image_preview_channel,
        ImagePreviewChannel::Orm
    );
    let _ = app.step_and_render().unwrap();
    let orm_fb = canvas_fb_snapshot(app.framebuffer());
    let orm_pixels = app
        .workspace
        .interactive
        .image_preview_cache
        .pixels()
        .to_vec();

    // ORM preview must have real spatial variation across O, R, and M channels (cavity AO +
    // luminance-driven roughness/metallic contrast across painted strokes vs background).
    let channel_span = |ch: usize| -> u8 {
        let min = orm_pixels.iter().map(|px| px[ch]).min().unwrap_or(0);
        let max = orm_pixels.iter().map(|px| px[ch]).max().unwrap_or(0);
        max.saturating_sub(min)
    };
    let (ao_span, rough_span, metal_span) = (channel_span(0), channel_span(1), channel_span(2));
    assert!(
        ao_span >= 4 && rough_span >= 4 && metal_span >= 4,
        "ORM channel preview must be spatially non-flat across O/R/M: spans=({ao_span}, {rough_span}, {metal_span})"
    );

    // Updating layer PBR parameters must shift the live ORM preview (lower roughness G, higher metallic B).
    let mean_ch = |pixels: &[[u8; 4]], ch: usize| -> f64 {
        pixels.iter().map(|px| f64::from(px[ch])).sum::<f64>() / pixels.len().max(1) as f64
    };
    let mean_rough_before = mean_ch(&orm_pixels, 1);
    let mean_metal_before = mean_ch(&orm_pixels, 2);
    {
        let doc = app.workspace.interactive.image_doc.as_mut().unwrap();
        doc.set_layer_pbr_params(0, 0.12, 0.92).unwrap();
    }
    let _ = app.step_and_render().unwrap();
    let orm_after_pbr_edit = app
        .workspace
        .interactive
        .image_preview_cache
        .pixels()
        .to_vec();
    let orm_fb_after_pbr_edit = canvas_fb_snapshot(app.framebuffer());
    assert_ne!(
        orm_fb_after_pbr_edit, orm_fb,
        "changing layer PBR roughness/metallic must update the live ORM framebuffer preview"
    );
    assert!(
        mean_ch(&orm_after_pbr_edit, 1) < mean_rough_before - 20.0
            && mean_ch(&orm_after_pbr_edit, 2) > mean_metal_before + 20.0,
        "switching layer 0 to glossy metallic must decrease mean roughness and increase mean metallic in ORM preview"
    );
    // Restore original layer 0 PBR params before cycling to Normal.
    {
        let doc = app.workspace.interactive.image_doc.as_mut().unwrap();
        doc.set_layer_pbr_params(0, 0.82, 0.04).unwrap();
    }
    let _ = app.step_and_render().unwrap();

    // 4. Cycle via live CH button -> Normal
    click_rect(&mut app, IMG_PBR_CHANNEL_BTN);
    assert_eq!(
        app.workspace.interactive.image_preview_channel,
        ImagePreviewChannel::Normal
    );
    let _ = app.step_and_render().unwrap();
    let normal_fb = canvas_fb_snapshot(app.framebuffer());
    let normal_pixels = app
        .workspace
        .interactive
        .image_preview_cache
        .pixels()
        .to_vec();

    let has_flat_normal = normal_pixels
        .iter()
        .any(|px| px[0] == 128 && px[1] == 128 && px[2] >= 250);
    let has_sloped_normal = normal_pixels
        .iter()
        .any(|px| px[0].abs_diff(128) >= 4 || px[1].abs_diff(128) >= 4);
    assert!(
        has_flat_normal && has_sloped_normal,
        "Normal channel preview must show flat neutral background plus non-flat stroke edges"
    );

    // All four live framebuffer channel previews inside IMG_CANVAS_RECT must be pairwise distinct.
    let views = [&composite_fb, &active_layer_fb, &orm_fb, &normal_fb];
    for i in 0..views.len() {
        for j in (i + 1)..views.len() {
            assert_ne!(
                views[i], views[j],
                "PBR preview channels {i} and {j} must render distinct framebuffer pixels"
            );
        }
    }

    // 5. Cycle one more time -> wraps back to Composite and matches bit-for-bit.
    click_rect(&mut app, IMG_PBR_CHANNEL_BTN);
    assert_eq!(
        app.workspace.interactive.image_preview_channel,
        ImagePreviewChannel::Composite
    );
    let _ = app.step_and_render().unwrap();
    assert_eq!(canvas_fb_snapshot(app.framebuffer()), composite_fb);
}

#[test]
fn habit_64x64_canvas_preserved_by_default_and_synced_cleanly() {
    let mut app = image_studio_app();
    assert!(!app.workspace.interactive.image_doc_active());

    // Existing 64x64 Habit TexturePaintCanvas interactive path works untouched by default.
    app.workspace.interactive.paint.brush_radius = 0.5;
    let initial_habit = app.workspace.interactive.paint.pixels.clone();
    assert_eq!(initial_habit.len(), 64 * 64);

    // Mouse down on top-left texel (0, 0) paints directly into 64x64 TexturePaintCanvas.
    app.handle_event(HostEvent::ViewportPointerDown {
        x: IMG_CANVAS_RECT.x + 1,
        y: IMG_CANVAS_RECT.y + 1,
        right_button: false,
        shift: false,
    })
    .unwrap();
    app.handle_event(HostEvent::ViewportPointerUp).unwrap();

    assert_eq!(
        app.workspace.interactive.paint.pixels[0],
        app.workspace.interactive.paint.brush_color
    );
    assert_eq!(
        &app.workspace.interactive.paint.pixels[1..],
        &initial_habit[1..]
    );
    assert_eq!(app.workspace.interactive.paint.stroke_count, 1);
    let asset_before_multilayer = app
        .workspace
        .context
        .doc
        .db
        .get_by_uri("textures://hero/painted_albedo.png")
        .expect("Habit paint commits to AssetDb")
        .version;

    // Activate multi-layer mode and paint on the 256x256 ImageDocument:
    // the 64x64 Habit canvas must remain completely untouched until explicit sync/exit.
    let habit_before_ml = app.workspace.interactive.paint.pixels.clone();
    click_rect(&mut app, IMG_LAYER_MODE_BTN);
    assert!(app.workspace.interactive.image_doc_active());
    app.workspace.interactive.paint.brush_radius = 4.0;
    click_rect(&mut app, IMG_COLOR_BTN);
    let (cx, cy) = canvas_point(64, 64);
    app.handle_event(HostEvent::Pen(pen_sample(
        20,
        PenPhase::Down,
        (cx, cy),
        1.0,
        (15, -15),
        0,
        500,
    )))
    .unwrap();
    app.handle_event(HostEvent::Pen(pen_sample(
        20,
        PenPhase::Up,
        (cx, cy),
        0.0,
        (0, 0),
        0,
        700,
    )))
    .unwrap();
    let _ = app.step_and_render().unwrap();

    assert_eq!(
        app.workspace.interactive.paint.pixels, habit_before_ml,
        "painting in multi-layer ImageDocument mode must not clobber 64x64 Habit canvas before sync"
    );

    // Explicitly sync multi-layer document -> 64x64 Habit canvas + AssetDb via SYNC -> 64x64 button.
    click_rect(&mut app, IMG_SYNC_HABIT_BTN);
    assert_ne!(
        app.workspace.interactive.paint.pixels, habit_before_ml,
        "explicit sync must downsample multi-layer edits into 64x64 Habit canvas"
    );
    assert_ne!(
        app.workspace.interactive.paint.pixels,
        TexturePaintCanvas::default().pixels
    );
    let asset_after_sync = app
        .workspace
        .context
        .doc
        .db
        .get_by_uri("textures://hero/painted_albedo.png")
        .expect("synced Habit canvas commits to AssetDb")
        .version;
    assert!(asset_after_sync > asset_before_multilayer);

    // Toggle multi-layer mode OFF and verify 64x64 Habit interactive painting resumes directly.
    click_rect(&mut app, IMG_LAYER_MODE_BTN);
    assert!(!app.workspace.interactive.image_doc_active());
    let strokes_before_resume = app.workspace.interactive.paint.stroke_count;
    let pixels_before_resume = app.workspace.interactive.paint.pixels.clone();
    click_rect(&mut app, IMG_COLOR_BTN);
    app.handle_event(HostEvent::ViewportPointerDown {
        x: IMG_CANVAS_RECT.x + 20,
        y: IMG_CANVAS_RECT.y + 20,
        right_button: false,
        shift: false,
    })
    .unwrap();
    app.handle_event(HostEvent::ViewportPointerUp).unwrap();
    assert_eq!(
        app.workspace.interactive.paint.stroke_count,
        strokes_before_resume + 1
    );
    assert_ne!(app.workspace.interactive.paint.pixels, pixels_before_resume);
}

#[test]
fn pen_cancel_and_control_clicks_do_not_leak_strokes_into_image_doc() {
    let mut app = image_studio_app();
    click_rect(&mut app, IMG_LAYER_MODE_BTN);
    let _ = app.step_and_render().unwrap();

    // Clicking a UI control (COLOR) with a pen and dragging into the canvas must not start a stroke.
    let color_x = IMG_COLOR_BTN.x + IMG_COLOR_BTN.w / 2;
    let color_y = IMG_COLOR_BTN.y + IMG_COLOR_BTN.h / 2;
    let before_doc = app
        .workspace
        .interactive
        .image_doc
        .as_ref()
        .unwrap()
        .composite_rgba8_pixels()
        .unwrap();
    app.handle_event(HostEvent::Pen(pen_sample(
        30,
        PenPhase::Down,
        (color_x, color_y),
        0.8,
        (0, 0),
        0,
        100,
    )))
    .unwrap();
    let (cx, cy) = canvas_point(64, 64);
    app.handle_event(HostEvent::Pen(pen_sample(
        30,
        PenPhase::Move,
        (cx, cy),
        0.8,
        (0, 0),
        0,
        200,
    )))
    .unwrap();
    app.handle_event(HostEvent::Pen(pen_sample(
        30,
        PenPhase::Up,
        (cx, cy),
        0.0,
        (0, 0),
        0,
        300,
    )))
    .unwrap();
    assert_eq!(
        app.workspace
            .interactive
            .image_doc
            .as_ref()
            .unwrap()
            .composite_rgba8_pixels()
            .unwrap(),
        before_doc,
        "dragging from a UI button into IMG_CANVAS_RECT must not paint into ImageDocument"
    );

    // PenPhase::Cancel and HostEvent::PointerCancel must both close the active streaming stroke
    // and ignore stale PenPhase::Move events until a fresh PenPhase::Down arrives.
    for (idx, cancel_ev) in [
        HostEvent::Pen(pen_sample(
            40,
            PenPhase::Cancel,
            (cx, cy),
            0.0,
            (0, 0),
            0,
            600,
        )),
        HostEvent::PointerCancel,
    ]
    .into_iter()
    .enumerate()
    {
        let id = 40 + idx as u32;
        let (sx, sy) = canvas_point(40 + idx as i32 * 24, 40);
        app.handle_event(HostEvent::Pen(pen_sample(
            id,
            PenPhase::Down,
            (sx, sy),
            0.9,
            (10, 10),
            0,
            500,
        )))
        .unwrap();
        assert!(app.pen_active);
        assert!(
            app.workspace
                .interactive
                .image_doc
                .as_ref()
                .unwrap()
                .has_active_stroke()
        );

        let cancel = match cancel_ev {
            HostEvent::Pen(mut s) => {
                s.id = id;
                HostEvent::Pen(s)
            }
            other => other,
        };
        app.handle_event(cancel).unwrap();
        assert!(!app.pen_active);
        assert!(
            !app.workspace
                .interactive
                .image_doc
                .as_ref()
                .unwrap()
                .has_active_stroke()
        );

        let snapshot_after_cancel = app
            .workspace
            .interactive
            .image_doc
            .as_ref()
            .unwrap()
            .composite_rgba8_pixels()
            .unwrap();
        app.handle_event(HostEvent::Pen(pen_sample(
            id,
            PenPhase::Move,
            (sx + 16, sy + 16),
            1.0,
            (0, 0),
            0,
            700,
        )))
        .unwrap();
        assert_eq!(
            app.workspace
                .interactive
                .image_doc
                .as_ref()
                .unwrap()
                .composite_rgba8_pixels()
                .unwrap(),
            snapshot_after_cancel,
            "stale PenPhase::Move after cancel must not paint into ImageDocument"
        );
    }
}

fn setup_authored_proc_graph_image_app() -> DesktopStudioApp {
    let mut app = image_studio_app();
    let script = "graph_new
graph_add image.gradient 0 0
graph_add image.solid 0 80 0.25
graph_add image.blend 150 40 0.5
graph_connect 0 2 a
graph_connect 1 2 b
graph_assign 2 1";
    app.run_script_text(script)
        .expect("author and assign procedural material graph");
    app.select_studio(StudioId::ImageTexture);
    assert!(
        app.workspace
            .context
            .doc
            .db
            .get_by_uri("textures://hero/painted_albedo.png")
            .is_some(),
        "assigned procedural graph must publish hero source to AssetDb"
    );
    app
}

fn draw_pen_stroke(
    app: &mut DesktopStudioApp,
    id: u32,
    p0: (i32, i32),
    p1: (i32, i32),
    t0_us: u64,
) {
    let mid = ((p0.0 + p1.0) / 2, (p0.1 + p1.1) / 2);
    for sample in [
        pen_sample(id, PenPhase::Down, p0, 1.0, (20, -10), 15, t0_us),
        pen_sample(id, PenPhase::Move, mid, 1.0, (25, -15), 30, t0_us + 200),
        pen_sample(id, PenPhase::Move, p1, 1.0, (30, -20), 45, t0_us + 400),
        pen_sample(id, PenPhase::Up, p1, 0.0, (0, 0), 45, t0_us + 600),
    ] {
        app.handle_event(HostEvent::Pen(sample)).unwrap();
    }
}

#[test]
fn habit_64x64_pixels_survive_multilayer_toggle_on_off_and_sync_is_undoable() {
    let mut app = image_studio_app();
    assert!(!app.workspace.interactive.image_doc_active());

    // Paint two distinct texels in 64x64 Habit mode with different colors.
    app.workspace.interactive.paint.brush_radius = 0.5;
    let color0 = app.workspace.interactive.paint.brush_color;
    app.handle_event(HostEvent::ViewportPointerDown {
        x: IMG_CANVAS_RECT.x + 1,
        y: IMG_CANVAS_RECT.y + 1,
        right_button: false,
        shift: false,
    })
    .unwrap();
    app.handle_event(HostEvent::ViewportPointerUp).unwrap();
    assert_eq!(app.workspace.interactive.paint.pixels[0], color0);

    click_rect(&mut app, IMG_COLOR_BTN);
    let color1 = app.workspace.interactive.paint.brush_color;
    assert_ne!(color1, color0);
    let second_tx = 10usize;
    let second_ty = 8usize;
    let second_idx = second_ty * 64 + second_tx;
    app.execute_mode_ui_action(ModeUiAction::ImagePaintStart {
        u: second_tx as f32 / 63.0,
        v: second_ty as f32 / 63.0,
    })
    .unwrap();
    app.handle_event(HostEvent::ViewportPointerUp).unwrap();
    assert_eq!(app.workspace.interactive.paint.pixels[second_idx], color1);

    let habit_painted = app.workspace.interactive.paint.pixels.clone();
    let undo_depth_before = app.workspace.interactive.paint.undo_stack.len();

    // Toggle multi-layer mode ON and verify layer 0 was seeded by upsampling the 64x64 Habit pixels.
    click_rect(&mut app, IMG_LAYER_MODE_BTN);
    assert!(app.workspace.interactive.image_doc_active());
    {
        let doc = app
            .workspace
            .interactive
            .image_doc
            .as_ref()
            .expect("multi-layer doc active");
        assert_eq!(
            (doc.width(), doc.height()),
            (DEFAULT_IMAGE_DOC_DIM, DEFAULT_IMAGE_DOC_DIM)
        );
        let doc_pixels = doc.composite_rgba8_pixels().unwrap();
        let dim = DEFAULT_IMAGE_DOC_DIM as usize;
        assert_eq!(doc_pixels.len(), dim * dim);
        for dy in 0..dim {
            let sy = (dy * 64) / dim;
            for dx in 0..dim {
                let sx = (dx * 64) / dim;
                assert_eq!(
                    doc_pixels[dy * dim + dx],
                    habit_painted[sy * 64 + sx],
                    "layer 0 upsample mismatch at doc ({dx}, {dy}) <- habit ({sx}, {sy})"
                );
            }
        }
        // Spot-check the exact 4x4 upsampled blocks for both painted Habit texels.
        for dy in 0..4 {
            for dx in 0..4 {
                assert_eq!(doc_pixels[dy * dim + dx], color0);
                assert_eq!(
                    doc_pixels[(second_ty * 4 + dy) * dim + (second_tx * 4 + dx)],
                    color1
                );
            }
        }
    }

    // Toggle multi-layer mode OFF without drawing any strokes: exact Habit pixels must survive
    // bit-for-bit and no redundant undo snapshot should be pushed.
    click_rect(&mut app, IMG_LAYER_MODE_BTN);
    assert!(!app.workspace.interactive.image_doc_active());
    assert_eq!(
        app.workspace.interactive.paint.pixels, habit_painted,
        "toggling multi-layer mode on and off without strokes must preserve every 64x64 Habit texel"
    );
    assert_eq!(app.workspace.interactive.paint.pixels[0], color0);
    assert_eq!(app.workspace.interactive.paint.pixels[second_idx], color1);
    assert_eq!(
        app.workspace.interactive.paint.undo_stack.len(),
        undo_depth_before,
        "no-stroke exit must not push a spurious paint snapshot"
    );

    // Toggle ON, paint a stroke in the center away from the two Habit texels, then toggle OFF:
    // the exit sync must update the center, preserve the prior painted Habit texels, and be undoable.
    click_rect(&mut app, IMG_LAYER_MODE_BTN);
    app.workspace.interactive.paint.brush_radius = 4.0;
    click_rect(&mut app, IMG_COLOR_BTN);
    draw_pen_stroke(
        &mut app,
        101,
        canvas_point(60, 60),
        canvas_point(72, 72),
        1_000,
    );
    let _ = app.step_and_render().unwrap();

    click_rect(&mut app, IMG_LAYER_MODE_BTN);
    assert!(!app.workspace.interactive.image_doc_active());
    let habit_after_exit_sync = app.workspace.interactive.paint.pixels.clone();
    assert_ne!(
        habit_after_exit_sync, habit_painted,
        "toggling off after a multi-layer stroke must sync edits to the 64x64 Habit canvas"
    );
    assert_eq!(
        habit_after_exit_sync[0], color0,
        "earlier Habit texel (0, 0) must survive multi-layer stroke + exit sync"
    );
    assert_eq!(
        habit_after_exit_sync[second_idx], color1,
        "earlier Habit texel (10, 8) must survive multi-layer stroke + exit sync"
    );
    assert_eq!(
        app.workspace.interactive.paint.undo_stack.len(),
        undo_depth_before + 1,
        "exit sync must snapshot prior 64x64 Habit pixels before overwriting"
    );

    // Undo in 64x64 mode restores the exact pre-sync Habit canvas; Redo restores the synced result.
    app.handle_event(HostEvent::Undo).unwrap();
    assert_eq!(
        app.workspace.interactive.paint.pixels, habit_painted,
        "undoing multi-layer exit sync must restore exact prior 64x64 Habit pixels"
    );
    app.handle_event(HostEvent::Redo).unwrap();
    assert_eq!(
        app.workspace.interactive.paint.pixels, habit_after_exit_sync,
        "redoing multi-layer exit sync must restore exact synced 64x64 Habit pixels"
    );

    // Explicit sync (SYNC -> 64x64) is also undoable once back in 64x64 mode.
    click_rect(&mut app, IMG_LAYER_MODE_BTN);
    click_rect(&mut app, IMG_COLOR_BTN);
    draw_pen_stroke(
        &mut app,
        102,
        canvas_point(96, 96),
        canvas_point(108, 108),
        3_000,
    );
    click_rect(&mut app, IMG_SYNC_HABIT_BTN);
    let habit_after_explicit_sync = app.workspace.interactive.paint.pixels.clone();
    assert_ne!(habit_after_explicit_sync, habit_after_exit_sync);
    assert_eq!(habit_after_explicit_sync[0], color0);
    assert_eq!(habit_after_explicit_sync[second_idx], color1);

    // Toggle off (doc matches already-synced canvas, so no duplicate snapshot) and undo the sync.
    click_rect(&mut app, IMG_LAYER_MODE_BTN);
    assert!(!app.workspace.interactive.image_doc_active());
    app.execute_mode_ui_action(ModeUiAction::ImageUndo).unwrap();
    assert_eq!(
        app.workspace.interactive.paint.pixels, habit_after_exit_sync,
        "undoing explicit SYNC -> 64x64 must restore the exact pre-sync 64x64 Habit pixels"
    );
}

#[test]
fn proc_graph_multilayer_compat_and_override_bookkeeping_stay_consistent() {
    let mut app = setup_authored_proc_graph_image_app();
    let graph_base_pixels = app.workspace.interactive.paint.pixels.clone();

    // Toggling multi-layer mode on then off with no strokes must leave default 64x64 paint working.
    click_rect(&mut app, IMG_LAYER_MODE_BTN);
    assert!(app.workspace.interactive.image_doc_active());
    click_rect(&mut app, IMG_LAYER_MODE_BTN);
    assert!(!app.workspace.interactive.image_doc_active());
    app.execute_mode_ui_action(ModeUiAction::ImagePaintStart { u: 0.05, v: 0.05 })
        .expect("default 64x64 ImagePaintStart must succeed after no-stroke multi-layer toggle");
    app.execute_mode_ui_action(ModeUiAction::ImageUndo).unwrap();
    assert_eq!(app.workspace.interactive.paint.pixels, graph_base_pixels);

    // Exercise multi-layer mode across sync, commit, apply-to-hero-3D, and toggle-off.
    click_rect(&mut app, IMG_LAYER_MODE_BTN);
    app.workspace.interactive.paint.brush_radius = 4.0;
    click_rect(&mut app, IMG_COLOR_BTN);
    draw_pen_stroke(
        &mut app,
        201,
        canvas_point(58, 58),
        canvas_point(70, 70),
        1_000,
    );
    app.execute_mode_ui_action(ModeUiAction::ImageSyncToHabit)
        .expect("ImageSyncToHabit must succeed with authored proc graph");

    let synced_changed_indices: Vec<usize> = app
        .workspace
        .interactive
        .paint
        .pixels
        .iter()
        .zip(&graph_base_pixels)
        .enumerate()
        .filter_map(|(i, (after, before))| (after != before).then_some(i))
        .collect();
    assert!(
        !synced_changed_indices.is_empty(),
        "multi-layer sync must modify at least some 64x64 Habit texels"
    );

    click_rect(&mut app, IMG_COLOR_BTN);
    draw_pen_stroke(
        &mut app,
        202,
        canvas_point(80, 58),
        canvas_point(90, 68),
        2_000,
    );
    app.execute_mode_ui_action(ModeUiAction::ImageCommitAssetDb)
        .expect("ImageCommitAssetDb must succeed in doc mode with authored proc graph");

    draw_pen_stroke(
        &mut app,
        203,
        canvas_point(58, 82),
        canvas_point(68, 92),
        3_000,
    );
    app.execute_mode_ui_action(ModeUiAction::ImageApplyToHero3d)
        .expect("ImageApplyToHero3d must succeed in doc mode with authored proc graph");

    draw_pen_stroke(
        &mut app,
        204,
        canvas_point(82, 82),
        canvas_point(92, 92),
        4_000,
    );
    app.execute_mode_ui_action(ModeUiAction::ImageToggleLayerMode)
        .expect("toggling multi-layer mode off with pending strokes must commit cleanly");
    assert!(!app.workspace.interactive.image_doc_active());

    let pixels_after_multilayer = app.workspace.interactive.paint.pixels.clone();
    let all_ml_overridden: Vec<usize> = pixels_after_multilayer
        .iter()
        .zip(&graph_base_pixels)
        .enumerate()
        .filter_map(|(i, (after, before))| (after != before).then_some(i))
        .collect();
    assert!(all_ml_overridden.len() > synced_changed_indices.len());

    // Subsequent default 64x64 ImagePaintStart must succeed with NO false source-guard error.
    app.workspace.interactive.paint.brush_radius = 1.0;
    app.execute_mode_ui_action(ModeUiAction::ImagePaintStart { u: 0.05, v: 0.05 })
        .expect(
            "default 64x64 ImagePaintStart must succeed after multi-layer exit/sync/commit/apply",
        );
    app.handle_event(HostEvent::ViewportPointerUp).unwrap();

    let pixels_before_graph_edit = app.workspace.interactive.paint.pixels.clone();
    // Pick an untouched corner texel far from all strokes (bottom-right (63, 63)).
    let untouched_idx = 63 * 64 + 63;
    assert_eq!(
        pixels_before_graph_edit[untouched_idx], graph_base_pixels[untouched_idx],
        "corner texel (63, 63) should remain untouched by strokes"
    );

    // Mutate the procedural graph and verify mark_override bookkeeping:
    // - synced multi-layer stroke pixels stay preserved as overrides,
    // - untouched background pixels re-evaluate to the updated procedural graph output.
    app.run_script_text("graph_set 1 value 0.92")
        .expect("proc-graph parameter edit must succeed after multi-layer workflow");

    let pixels_after_graph_edit = &app.workspace.interactive.paint.pixels;
    for &idx in &all_ml_overridden {
        assert_eq!(
            pixels_after_graph_edit[idx], pixels_before_graph_edit[idx],
            "multi-layer synced pixel at idx {idx} must remain overridden across graph rebase"
        );
    }
    assert_ne!(
        pixels_after_graph_edit[untouched_idx], pixels_before_graph_edit[untouched_idx],
        "untouched texel (63, 63) must update when proc graph changes (not falsely marked override)"
    );

    // One more default 64x64 stroke after graph rebase must also succeed cleanly.
    app.execute_mode_ui_action(ModeUiAction::ImagePaintStart { u: 0.12, v: 0.05 })
        .expect("default 64x64 ImagePaintStart must still succeed after graph rebase");
}

#[test]
fn proc_graph_source_guard_rejects_tampered_hero_source_on_guarded_actions() {
    let mut app = setup_authored_proc_graph_image_app();
    click_rect(&mut app, IMG_LAYER_MODE_BTN);
    assert!(app.workspace.interactive.image_doc_active());

    // Paint a stroke in doc mode so doc has pending sync changes.
    click_rect(&mut app, IMG_COLOR_BTN);
    draw_pen_stroke(
        &mut app,
        301,
        canvas_point(56, 56),
        canvas_point(72, 72),
        1_000,
    );

    // Externally tamper with the committed hero source in AssetDb.
    let source_uri = "textures://hero/painted_albedo.png";
    {
        let db = &mut app.workspace.context.doc.db;
        let source = db
            .get_by_uri(source_uri)
            .expect("authored proc graph commits hero source")
            .clone();
        let mut tampered_payload = source.payload.to_vec();
        tampered_payload[0] ^= 0x01;
        db.upsert(
            source_uri,
            source.kind,
            tampered_payload,
            source.metadata.clone(),
        );
    }
    let tampered_record = app
        .workspace
        .context
        .doc
        .db
        .get_by_uri(source_uri)
        .unwrap()
        .clone();
    let paint_before = app.workspace.interactive.paint.pixels.clone();

    // Every guarded action must reject the externally modified source without mutating DB or paint.
    for (label, action) in [
        ("ImageCommitAssetDb", ModeUiAction::ImageCommitAssetDb),
        ("ImageSyncToHabit", ModeUiAction::ImageSyncToHabit),
        ("ImageApplyToHero3d", ModeUiAction::ImageApplyToHero3d),
        ("ImageExportPng", ModeUiAction::ImageExportPng),
        (
            "ImageToggleLayerMode (pending sync)",
            ModeUiAction::ImageToggleLayerMode,
        ),
    ] {
        let Err(err) = app.execute_mode_ui_action(action) else {
            panic!("{label} must reject tampered hero source");
        };
        assert!(
            err.contains("hero source changed outside the graph"),
            "{label} returned unexpected error: {err}"
        );
        assert!(
            app.workspace.interactive.image_doc_active(),
            "{label} rejection must keep multi-layer doc active without discarding edits"
        );
        assert_eq!(
            app.workspace.context.doc.db.get_by_uri(source_uri),
            Some(&tampered_record),
            "{label} must not overwrite tampered AssetDb record"
        );
        assert_eq!(
            app.workspace.interactive.paint.pixels, paint_before,
            "{label} must not mutate 64x64 Habit canvas after guard rejection"
        );
    }
}

#[test]
fn image_export_png_in_doc_mode_succeeds_when_hero_source_already_exists() {
    // Scenario A: Habit 64x64 hero source already committed in AssetDb (no proc graph).
    {
        let mut app = image_studio_app();
        app.workspace.interactive.paint.brush_radius = 1.0;
        app.execute_mode_ui_action(ModeUiAction::ImagePaintStart { u: 0.1, v: 0.1 })
            .unwrap();
        app.handle_event(HostEvent::ViewportPointerUp).unwrap();
        assert!(
            app.workspace
                .context
                .doc
                .db
                .get_by_uri("textures://hero/painted_albedo.png")
                .is_some(),
            "Habit paint must commit hero source before entering doc mode"
        );
        let habit_before_ml = app.workspace.interactive.paint.pixels.clone();

        click_rect(&mut app, IMG_LAYER_MODE_BTN);
        app.workspace.interactive.paint.brush_radius = 4.0;
        click_rect(&mut app, IMG_COLOR_BTN);
        draw_pen_stroke(
            &mut app,
            401,
            canvas_point(56, 56),
            canvas_point(72, 72),
            1_000,
        );

        app.execute_mode_ui_action(ModeUiAction::ImageExportPng)
            .expect(
                "ImageExportPng in doc mode must succeed when Habit hero source already exists",
            );

        let exported = app
            .workspace
            .context
            .doc
            .db
            .get_by_uri("exports://hero/painted_albedo.png")
            .expect("exported PNG published to AssetDb");
        let decoded = mediaio::png::decode_png_raw(
            &exported.payload,
            &mediaio::limits::DecodeLimits::standard_4k(),
        )
        .expect("decode exported PNG");
        assert_eq!((decoded.width, decoded.height), (64, 64));
        assert_eq!(
            decoded.data.as_slice(),
            app.workspace.interactive.paint.pixels.as_flattened(),
            "exported PNG pixels must match synced 64x64 Habit canvas bit-for-bit"
        );
        assert_ne!(
            app.workspace.interactive.paint.pixels, habit_before_ml,
            "exported PNG must reflect the new multi-layer stroke"
        );
    }

    // Scenario B: Authored proc-graph hero source already committed in AssetDb.
    {
        let mut app = setup_authored_proc_graph_image_app();
        let before_ml = app.workspace.interactive.paint.pixels.clone();

        click_rect(&mut app, IMG_LAYER_MODE_BTN);
        app.workspace.interactive.paint.brush_radius = 4.0;
        click_rect(&mut app, IMG_COLOR_BTN);
        draw_pen_stroke(
            &mut app,
            402,
            canvas_point(56, 56),
            canvas_point(74, 70),
            2_000,
        );

        app.execute_mode_ui_action(ModeUiAction::ImageExportPng)
            .expect("ImageExportPng in doc mode must succeed with authored proc-graph hero source");

        let exported = app
            .workspace
            .context
            .doc
            .db
            .get_by_uri("exports://hero/painted_albedo.png")
            .expect("exported PNG published to AssetDb");
        let decoded = mediaio::png::decode_png_raw(
            &exported.payload,
            &mediaio::limits::DecodeLimits::standard_4k(),
        )
        .expect("decode exported PNG");
        assert_eq!((decoded.width, decoded.height), (64, 64));
        assert_eq!(
            decoded.data.as_slice(),
            app.workspace.interactive.paint.pixels.as_flattened(),
            "exported PNG pixels must match synced proc-graph Habit canvas bit-for-bit"
        );
        assert_ne!(app.workspace.interactive.paint.pixels, before_ml);

        // Exiting doc mode and resuming default 64x64 paint must succeed without source-guard errors.
        click_rect(&mut app, IMG_LAYER_MODE_BTN);
        assert!(!app.workspace.interactive.image_doc_active());
        app.execute_mode_ui_action(ModeUiAction::ImagePaintStart { u: 0.2, v: 0.2 })
            .expect("default 64x64 ImagePaintStart must succeed after doc-mode ImageExportPng");
    }
}

#[test]
fn orm_preview_cache_refreshes_without_stale_tiles_after_adding_layer() {
    let mut app = image_studio_app();
    click_rect(&mut app, IMG_LAYER_MODE_BTN);

    // Give layer 0 PBR parameters far from the new-layer default (0.55 / 0.05) so adding an empty
    // layer materially shifts effective_layer_pbr_defaults() across the entire ORM canvas.
    {
        let doc = app.workspace.interactive.image_doc.as_mut().unwrap();
        doc.set_layer_pbr_params(0, 0.90, 0.02).unwrap();
    }
    draw_pen_stroke(
        &mut app,
        501,
        canvas_point(24, 24),
        canvas_point(44, 40),
        1_000,
    );

    // Cycle preview channel to ORM via live CH button (Composite -> ActiveLayer -> Orm).
    click_rect(&mut app, IMG_PBR_CHANNEL_BTN);
    click_rect(&mut app, IMG_PBR_CHANNEL_BTN);
    assert_eq!(
        app.workspace.interactive.image_preview_channel,
        ImagePreviewChannel::Orm
    );
    let _ = app.step_and_render().unwrap();
    let orm_before_add = app
        .workspace
        .interactive
        .image_preview_cache
        .pixels()
        .to_vec();
    let fb_before_add = canvas_fb_snapshot(app.framebuffer());
    {
        let doc = app.workspace.interactive.image_doc.as_ref().unwrap();
        let active = app.workspace.interactive.active_image_layer_index();
        assert_eq!(
            orm_before_add,
            doc.preview_rgba8_pixels(ImagePreviewChannel::Orm, active)
                .unwrap()
        );
    }

    // Add a new layer (+LYR) while ORM channel is displayed and refresh.
    click_rect(&mut app, IMG_LAYER_ADD_BTN);
    assert_eq!(
        app.workspace
            .interactive
            .image_doc
            .as_ref()
            .unwrap()
            .layer_count(),
        2
    );
    assert_eq!(app.workspace.interactive.active_image_layer_index(), 1);
    let _ = app.step_and_render().unwrap();

    let orm_after_add = app
        .workspace
        .interactive
        .image_preview_cache
        .pixels()
        .to_vec();
    let fb_after_add = canvas_fb_snapshot(app.framebuffer());
    let expected_orm_after_add = {
        let doc = app.workspace.interactive.image_doc.as_ref().unwrap();
        let active = app.workspace.interactive.active_image_layer_index();
        doc.preview_rgba8_pixels(ImagePreviewChannel::Orm, active)
            .unwrap()
    };
    assert_ne!(
        orm_after_add, orm_before_add,
        "adding a layer with different default PBR roughness/metallic must shift ORM preview"
    );
    assert_ne!(
        fb_after_add, fb_before_add,
        "ORM framebuffer must visibly update immediately after +LYR"
    );
    assert_eq!(
        orm_after_add, expected_orm_after_add,
        "ORM preview cache after +LYR must match preview_rgba8_pixels(Orm, ..) bit-for-bit"
    );

    // Paint a localized stroke in the bottom-right corner on layer 1: incremental tile updates
    // must leave zero stale-tile seams against untouched tiles.
    click_rect(&mut app, IMG_COLOR_BTN);
    draw_pen_stroke(
        &mut app,
        502,
        canvas_point(96, 96),
        canvas_point(112, 112),
        2_000,
    );
    let _ = app.step_and_render().unwrap();

    let orm_after_stroke = app
        .workspace
        .interactive
        .image_preview_cache
        .pixels()
        .to_vec();
    let expected_orm_after_stroke = {
        let doc = app.workspace.interactive.image_doc.as_ref().unwrap();
        let active = app.workspace.interactive.active_image_layer_index();
        doc.preview_rgba8_pixels(ImagePreviewChannel::Orm, active)
            .unwrap()
    };
    assert_eq!(
        orm_after_stroke, expected_orm_after_stroke,
        "ORM preview cache after localized stroke on new layer must match full ORM preview bit-for-bit"
    );
}
