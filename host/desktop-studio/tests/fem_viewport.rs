use desktop_studio::DesktopStudioApp;
use desktop_studio::modes_ui::ModeUiAction;
use desktop_studio::studio_shell::StudioId;
use desktop_studio::viewport::VIEWPORT_RECT;

fn studio() -> DesktopStudioApp {
    let mut app = DesktopStudioApp::new();
    app.select_studio(StudioId::SimAnalysis);
    app.paused = true;
    app.orbit_yaw = 0.;
    app.orbit_pitch = 0.;
    app.camera_zoom = 1.;
    app
}

// Inspect the model only. Status text and the colour key are outside this band.
fn model(app: &mut DesktopStudioApp) -> Vec<u32> {
    app.step_and_render().unwrap();
    let fb = app.framebuffer();
    let (x, y, w, h) = VIEWPORT_RECT;
    (y + 80..y + h - 80)
        .flat_map(|row| {
            let start = row as usize * fb.width() + x as usize;
            fb.pixels()[start..start + w as usize].iter().copied()
        })
        .collect()
}

fn capture(app: &DesktopStudioApp, name: &str) {
    let Some(dir) = std::env::var_os("FORGE_SCRATCH_DIR") else {
        return;
    };
    let fb = app.framebuffer();
    let pixels: Vec<_> = fb
        .pixels()
        .iter()
        .flat_map(|p| {
            let [a, r, g, b] = p.to_be_bytes();
            [r, g, b, a]
        })
        .collect();
    let png =
        mediaio::export_rgba_png_bytes(fb.width() as u32, fb.height() as u32, &pixels).unwrap();
    std::fs::write(
        std::path::PathBuf::from(dir).join(format!("fem-{name}.png")),
        png,
    )
    .unwrap();
}

fn hot_centroid(image: &[u32]) -> f64 {
    let w = VIEWPORT_RECT.2 as usize;
    let mut count = 0;
    let mut sum = 0;
    for (i, &p) in image.iter().enumerate() {
        if p >> 16 & 255 > 225 && p >> 8 & 255 < 135 && p & 255 < 100 {
            count += 1;
            sum += i % w;
        }
    }
    println!(
        "hot pixels {count} centroid {:.6}",
        sum as f64 / (count * w) as f64
    );
    assert!(count > 50, "missing high-stress region, {count} pixels");
    sum as f64 / (count * w) as f64
}

#[test]
fn viewport_stress_moves_from_clamp_to_midspan_and_ignores_scene_toggles() {
    let mut app = studio();
    // Show the loaded face as well as the front. The largest vertex
    // stress may be at mid-width and hidden in a pure side elevation.
    app.orbit_pitch = 0.65;
    app.paused = false;
    let solves = app.workspace.interactive.sim.solve_count;
    let clamp = model(&mut app);
    let clamp_surface = app.workspace.interactive.sim.surface.clone();
    capture(&app, "clamp");
    assert!(hot_centroid(&clamp) < 0.3);
    app.adaptive_enabled = false;
    assert!(
        model(&mut app) == clamp,
        "scene toggle replaced the FEM surface"
    );
    assert_eq!(app.workspace.interactive.sim.solve_count, solves);
    app.execute_mode_ui_action(ModeUiAction::SimCyclePreset)
        .unwrap();
    let line = model(&mut app);
    capture(&app, "line");
    assert!((hot_centroid(&line) - 0.5).abs() < 0.05);
    // Inject the stale clamp while keeping the new support metadata. The
    // stress-location check must reject this frame as a midspan solution.
    let line_surface = std::mem::replace(&mut app.workspace.interactive.sim.surface, clamp_surface);
    let stale = model(&mut app);
    assert!(stale == clamp);
    assert!(hot_centroid(&stale) < 0.3);
    app.workspace.interactive.sim.surface = line_surface;
    app.execute_mode_ui_action(ModeUiAction::SimToggleFootprint)
        .unwrap();
    let strip = model(&mut app);
    capture(&app, "strip");
    assert!((hot_centroid(&strip) - 0.5).abs() < 0.05);
    assert!(line.iter().zip(&strip).filter(|(a, b)| a != b).count() > 500);
    app.execute_mode_ui_action(ModeUiAction::SimCheckMesh)
        .unwrap();
    assert!(model(&mut app) == strip, "refinement replaced base display");
    app.adaptive_enabled = true;
    app.sculpt_mode = true;
    let stamps = app.sculpt_stamps.len();
    app.handle_event(desktop_studio::win32_host::HostEvent::ViewportPointerDrag {
        x: 800,
        y: 380,
        dx: 40,
        dy: -10,
        right_button: false,
        shift: false,
    })
    .unwrap();
    assert_eq!(app.sculpt_stamps.len(), stamps);
    let rotated = model(&mut app);
    assert_ne!(app.orbit_yaw, 0.);
    assert!(rotated != strip);
    app.workspace.interactive.sim.solve_fem();
    assert!(app.workspace.interactive.sim.surface.is_none());
    let empty = model(&mut app);
    assert!(
        empty.iter().all(|p| *p == empty[0]),
        "stale surface in analytical mode"
    );
}

#[test]
fn cantilever_view_preserves_load_direction_and_zero_load() {
    let mut app = studio();
    let mut tip = |load: f32| {
        app.workspace.interactive.sim.load_kn = load;
        app.execute_mode_ui_action(ModeUiAction::SimSolveAndPublish)
            .unwrap();
        let pixels = model(&mut app);
        if load == 0. {
            assert!(
                pixels.iter().all(|&p| p >> 16 & 255 < 110),
                "stress colours at zero load"
            );
        }
        let w = VIEWPORT_RECT.2 as usize;
        let rows: Vec<_> = pixels
            .chunks_exact(w)
            .enumerate()
            .filter_map(|(row, scan)| {
                let p = scan[w * 4 / 5];
                (p & 255 > 170 && p >> 16 & 255 < 110).then_some(row as f64)
            })
            .collect();
        assert!(rows.len() > 20, "missing low-stress tip at {load} kN");
        rows.iter().sum::<f64>() / rows.len() as f64
    };
    let level = tip(0.);
    let down = tip(12.) - level;
    let up = level - tip(-12.);
    println!("tip pixels zero={level} down={down} up={up}");
    assert!(down > 30. && (down - up).abs() < 2., "down {down}, up {up}");
    assert!(((tip(6.) - level) / down - 0.5).abs() < 0.04);
}

#[test]
fn studio_renders_distinct_load_values_and_units() {
    use desktop_studio::viewport::StudioFramebuffer;
    let mut fb = StudioFramebuffer::new(320, 120);
    for scale in [1, 2] {
        let mut glyphs = std::collections::BTreeSet::new();
        for ch in "0123456789MPakNm%+-.x".chars() {
            fb.clear(0);
            fb.draw_text(1, 1, scale, &ch.to_string(), 0xffffffff);
            assert!(fb.pixels().iter().any(|&p| p != 0), "missing {ch}");
            assert!(glyphs.insert(fb.pixels().to_vec()), "indistinct glyph {ch}");
        }
    }
}
