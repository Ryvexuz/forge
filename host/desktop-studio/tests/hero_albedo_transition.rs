//! Compare identical subjects before and after a brightly painted hero. No CPU fallback.
use adaptive_geom::{ClusterDag, DagScene, SourceMesh};
use desktop_studio::{
    DesktopStudioApp as App, modes_ui::ModeUiAction, studio_shell::StudioId,
    viewport::VIEWPORT_RECT, win32_host::HostEvent,
};

fn preview(app: &mut App) -> Vec<u32> {
    app.orbit_yaw = 0.37;
    app.orbit_pitch = 0.85;
    app.camera_zoom = 1.;
    app.camera_pan_offset = [0.; 3];
    assert!(app.use_gpu_visbuffer && app.use_gpu_two_pass);
    assert!(app.last_gpu_cut_stats.is_none());
    app.step_and_render().unwrap();
    let cut = app
        .last_gpu_cut_stats
        .expect("a current two-pass GPU frame");
    assert!(cut.hw_clusters + cut.sw_clusters > 0, "{cut:?}");
    center_pixels(app)
}

fn center_pixels(app: &App) -> Vec<u32> {
    let (vx, vy, w, h) = VIEWPORT_RECT;
    let x = (vx + w / 2) as usize;
    let y = (vy + h / 2) as usize;
    let fb = app.framebuffer();
    (y - 12..y + 12)
        .flat_map(|row| {
            let mid = row * fb.width() + x;
            fb.pixels()[mid - 12..mid + 12].iter().copied()
        })
        .collect()
}

fn check_replacement(mut replace: impl FnMut(&mut App)) {
    let mut app = App::new();
    app.paused = true;
    app.hero_anim_playing = false;
    app.select_studio(StudioId::Dcc);
    eprintln!(
        "preview adapter={}",
        app.gpu_vis.as_ref().unwrap().backend_label()
    );
    replace(&mut app);
    let before = preview(&mut app);
    replace(&mut app);
    assert!(before == preview(&mut app), "unstable unpainted control");

    app.select_studio(StudioId::ImageTexture);
    let paint = &mut app.workspace.interactive.paint;
    paint.brush_radius = 32.;
    paint.brush_color = [255, 0, 0, 255];
    for u in [0.25, 0.75] {
        for v in [0.25, 0.75] {
            app.execute_mode_ui_action(ModeUiAction::ImagePaintStart { u, v })
                .unwrap();
            app.handle_event(HostEvent::ViewportPointerUp).unwrap();
        }
    }
    assert!(app.workspace.interactive.paint.stroke_count > 0);
    app.select_studio(StudioId::Dcc);
    app.load_hero_mesh_to_visbuffer().unwrap();
    assert!(app.hero_mesh_active);
    let hero = preview(&mut app);
    assert!(hero != before);
    let mut invalid = app.export_playable_level("rejected");
    invalid.terrain_world_size = 0.;
    assert!(app.apply_playable_level(&invalid).is_err());
    assert!(app.hero_mesh_active);
    app.step_and_render().unwrap();
    assert!(
        center_pixels(&app) == hero,
        "a rejected level stripped the paint"
    );

    replace(&mut app);
    assert!(!app.hero_mesh_active);
    let after = preview(&mut app);
    let changed = before.iter().zip(&after).filter(|(a, b)| a != b).count();
    assert_eq!(
        changed, 0,
        "paint leaked to a different subject, first pixel {:#x} -> {:#x}",
        before[0], after[0]
    );
}

#[test]
fn gpu_instance_replacement_clears_the_hero_albedo() {
    let mut scene = DagScene::new();
    let mut mesh = SourceMesh::icosphere(2, 1.);
    mesh.colors.fill([0., 0., 1.]);
    let slot = scene.add_mesh("blue", ClusterDag::build(&mesh));
    scene
        .add_instance_trs(7, slot, [0.; 3], 0., 1., [1.; 3])
        .unwrap();
    check_replacement(|app| app.load_instanced_scene_to_visbuffer(scene.clone()));
}

#[test]
fn gpu_level_replacement_clears_the_hero_albedo() {
    let level = App::new_cpu_preview().export_playable_level("albedo-check");
    check_replacement(|app| app.apply_playable_level(&level).unwrap());
}
