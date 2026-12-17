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
