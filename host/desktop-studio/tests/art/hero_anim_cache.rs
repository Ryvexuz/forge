//! The hero pose cache must be invisible in the pixels, reuse poses while the
//! walk cycle loops, drop them on paint edits and stay bounded.
//!
//! The cache is per thread and each test runs on its own thread, so counters
//! are not shared between tests.
use desktop_studio::{
    DesktopStudioApp as App,
    modes_ui::{IMG_CANVAS_RECT, hit_test_mode_ui},
    studio_shell::StudioId,
};

/// A hero with a frozen camera, so only the pose and paint can change the viewport.
fn hero_app() -> App {
    let mut app = App::new();
    app.paused = true;
    app.camera_zoom = 0.7;
    app.select_studio(StudioId::ImageTexture);
    app.load_hero_mesh_to_visbuffer().unwrap();
    assert!(app.hero_mesh_active);
    app
}

/// Loads the pose and returns the pixels of the 3D view around the hero. The
/// surrounding UI shows frame counters and is left out.
fn draw(app: &mut App, phase: f32) -> Vec<u32> {
    app.hero_anim_phase = phase;
    app.load_hero_mesh_to_visbuffer().unwrap();
    app.step_and_render().unwrap();
    viewport(app)
}

fn viewport(app: &App) -> Vec<u32> {
    let fb = app.framebuffer();
    (230..530)
        .flat_map(|y| {
            let row = y * fb.width();
            fb.pixels()[row + 660..row + 950].iter().copied()
        })
        .collect()
}

fn paint_center(app: &mut App) {
    let action = hit_test_mode_ui(
        StudioId::ImageTexture,
        IMG_CANVAS_RECT.x + IMG_CANVAS_RECT.w / 2,
        IMG_CANVAS_RECT.y + IMG_CANVAS_RECT.h / 2,
        false,
    )
    .expect("canvas hit");
    app.execute_mode_ui_action(action).unwrap();
}

#[test]
fn cached_pose_renders_the_same_pixels_as_a_fresh_build() {
    let mut app = hero_app();
    for painted in [false, true] {
        if painted {
            paint_center(&mut app);
        }
        for phase in [0.0, 0.7, 2.5] {
            app.clear_hero_pose_cache();
            let start = app.hero_pose_cache_stats();
            let fresh = draw(&mut app, phase);
            let built = app.hero_pose_cache_stats();
            assert_eq!(built.builds, start.builds + 1);

            let fresh_dag = format!("{:?}", app.dag());
            let cached = draw(&mut app, phase);
            let reused = app.hero_pose_cache_stats();
            assert_eq!(reused.builds, built.builds);
            assert_eq!(reused.hits, built.hits + 1);
            assert_eq!(format!("{:?}", app.dag()), fresh_dag);
            assert!(cached == fresh, "cached pose {phase} changed the image");

            app.clear_hero_pose_cache();
            let rebuilt = draw(&mut app, phase);
            assert_eq!(app.hero_pose_cache_stats().builds, reused.builds + 1);
            assert!(rebuilt == cached, "fresh pose {phase} differs from cache");
        }
    }
}

#[test]
fn pose_changes_render_and_returning_reuses_the_cached_pose() {
    let mut app = hero_app();
    let a = draw(&mut app, 0.0);
    let b = draw(&mut app, 1.2);
    assert!(a != b, "a new pose must change the image");
    let before = app.hero_pose_cache_stats();
    let again = draw(&mut app, 0.0);
    let after = app.hero_pose_cache_stats();
    assert!(again == a);
    assert_eq!(after.builds, before.builds);
    assert_eq!(after.hits, before.hits + 1);
}

#[test]
fn looping_playback_stops_building_after_one_cycle() {
    let mut app = hero_app();
    app.paused = false;
    app.hero_anim_playing = true;
    let mut phases = Vec::new();
    // One step past the cycle returns to the first animated phase.
    loop {
        app.step_and_render().unwrap();
        let phase = app.hero_anim_phase.to_bits();
        if phases.first() == Some(&phase) {
            break;
        }
        assert!(!phases.contains(&phase), "phase repeated inside the cycle");
        phases.push(phase);
        assert!(phases.len() <= 64, "playback never loops");
    }
    let before = app.hero_pose_cache_stats();
    assert_eq!(before.builds, phases.len() as u64);
    for i in 1..=phases.len() {
        app.step_and_render().unwrap();
        assert_eq!(
            app.hero_anim_phase.to_bits(),
            phases[i % phases.len()],
            "second loop left the cycle"
        );
    }
    let after = app.hero_pose_cache_stats();
    assert_eq!(after.builds, before.builds, "second loop rebuilt a pose");
    assert_eq!(after.hits, before.hits + phases.len() as u64);
}

#[test]
fn paint_edit_invalidates_cached_poses_on_the_next_frame() {
    let mut app = hero_app();
    let clean = draw(&mut app, 0.7);
    draw(&mut app, 0.0);
    draw(&mut app, 0.7);
    let before = app.hero_pose_cache_stats();
    assert_eq!(before.len, 2);

    // The paint action itself refreshes the hero; no explicit reload here.
    paint_center(&mut app);
    app.step_and_render().unwrap();
    let painted = viewport(&app);
    let after = app.hero_pose_cache_stats();
    assert!(painted != clean, "the stroke must show on the next frame");
    assert!(after.builds > before.builds);
    assert_eq!(after.len, 1, "poses with the old paint must be dropped");

    app.clear_hero_pose_cache();
    assert!(draw(&mut app, 0.7) == painted);

    // An edit that bypasses the UI must be caught too.
    app.workspace
        .interactive
        .paint
        .pixels
        .fill([255, 0, 0, 255]);
    assert!(draw(&mut app, 0.7) != painted);
}

#[test]
fn cache_is_bounded_and_evicts_the_least_recently_used_pose() {
    let mut app = hero_app();
    let capacity = app.hero_pose_cache_stats().capacity;
    app.clear_hero_pose_cache();
    let load = |app: &mut App, i: usize| {
        app.hero_anim_phase = i as f32 * 0.01;
        app.load_hero_mesh_to_visbuffer().unwrap();
        let stats = app.hero_pose_cache_stats();
        assert!(stats.len <= capacity);
        stats
    };
    for i in 0..capacity {
        assert_eq!(load(&mut app, i).len, i + 1);
    }
    // Touch pose 0, so pose 1 is the oldest when the cache overflows.
    load(&mut app, 0);
    let full = load(&mut app, capacity);
    assert_eq!(full.len, capacity);
    assert_eq!(load(&mut app, 0).builds, full.builds, "pose 0 was recent");
    assert_eq!(load(&mut app, 1).builds, full.builds + 1, "pose 1 evicted");
    for i in 0..capacity {
        load(&mut app, 1000 + i);
    }
    assert_eq!(app.hero_pose_cache_stats().len, capacity);
}
