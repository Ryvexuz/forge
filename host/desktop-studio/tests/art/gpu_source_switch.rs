//! A failed GPU submission must show the same subject through the same camera.
use adaptive_geom::{ClusterDag, DagScene, SourceMesh};
use desktop_studio::{
    DesktopStudioApp as App,
    studio_shell::StudioId,
    viewport::{AdaptiveVizMode, VIEWPORT_RECT},
};
use gpu::visbuffer::GpuVisBufferRenderer;

const RED: [f32; 3] = [1., 0., 0.];
const BLUE: [f32; 3] = [0., 0., 1.];

fn sphere(subdiv: u32, rgb: [f32; 3]) -> ClusterDag {
    let mut mesh = SourceMesh::icosphere(subdiv, 1.);
    mesh.colors.fill(rgb);
    ClusterDag::build(&mesh)
}

fn subject(tint: [f32; 3]) -> DagScene {
    let mut scene = DagScene::new();
    let slot = scene.add_mesh("white", sphere(2, [1.; 3]));
    scene
        .add_instance_trs(7, slot, [2., 3., 4.], 0.55, 1.75, tint)
        .unwrap();
    scene
}

fn setup(mut app: App) -> App {
    app.paused = true;
    app.hero_anim_playing = false;
    app.select_studio(StudioId::Dcc);
    app.orbit_yaw = 0.37;
    app.orbit_pitch = 0.30;
    app.camera_zoom = 0.75;
    app.camera_pan_offset = [0.; 3];
    app
}

fn pixels(app: &App, w: usize, h: usize) -> Vec<u32> {
    let (left, top, width, height) = VIEWPORT_RECT;
    let (x, y) = ((left + width / 2) as usize, (top + height / 2) as usize);
    let fb = app.framebuffer();
    (y - h..y + h)
        .flat_map(|row| {
            let mid = row * fb.width() + x;
            fb.pixels()[mid - w..mid + w].iter().copied()
        })
        .collect()
}

fn frame(app: &mut App) -> Vec<u32> {
    app.step_and_render().unwrap();
    pixels(app, 16, 16)
}

fn reference(tint: [f32; 3]) -> Vec<u32> {
    let mut app = setup(App::new_cpu_preview());
    app.load_instanced_scene_to_visbuffer(subject(tint));
    frame(&mut app)
}

fn check_cut(app: &App) {
    let scene = app.active_instanced_scene.as_ref().unwrap();
    let cut = scene.select_cut(&app.compute_camera_view(), &app.cut_config);
    assert_eq!(cut.visible_instances, scene.instances.len());
    assert!(cut.active_tris > 0);
    assert_eq!(app.last_cut.active_tris, cut.active_tris);
    assert!(app.last_cut.hw_clusters.is_empty());
    assert!(app.last_cut.sw_clusters.is_empty());
    assert!(app.last_cut.voxel_bricks.is_empty());
}

#[test]
fn cpu_preview_shows_instance_color_after_hero_and_restores_terrain() {
    let red = reference(RED);
    let blue = reference(BLUE);
    let switched = red
        .iter()
        .zip(&blue)
        .filter(|&(&r, &b)| {
            (r >> 16) & 255 > 20 && r & 255 == 0 && (b >> 16) & 255 == 0 && b & 255 > 20
        })
        .count();
    assert!(
        switched > red.len() / 2,
        "only {switched} tinted subject pixels"
    );

    let mut app = setup(App::new_cpu_preview());
    let level = app.export_playable_level("restore");
    let terrain = frame(&mut app);
    let normals = app.mutable_grid.mesh.normals.clone();
    let colors = app.mutable_grid.mesh.colors.clone();
    app.load_hero_mesh_to_visbuffer().unwrap();
    assert!(frame(&mut app) != red);
    app.load_instanced_scene_to_visbuffer(subject(RED));
    assert!(frame(&mut app) == red);
    check_cut(&app);
    app.apply_playable_level(&level).unwrap();
    assert!(app.active_instanced_scene.is_none());
    assert!(app.mutable_grid.mesh.normals == normals);
    assert!(app.mutable_grid.mesh.colors == colors);
    assert!(frame(&mut app) == terrain);
}

#[test]
fn cpu_reloading_sculpt_strokes_preserves_normals_outside_and_inside_the_brush() {
    let mut app = App::new_cpu_preview();
    app.camera_zoom = 0.65;
    let original = app.mutable_grid.mesh.normals.clone();
    app.set_brush(3., 0.5);
    assert!(app.apply_sculpt_brush(0.5, 0.5, true));
    let level = app.export_playable_level("edited");
    assert_eq!(level.sculpt_stamps.len(), 1);
    let edited = &app.mutable_grid.mesh;
    assert!(edited.normals != original);
    assert_eq!(edited.normals[0], original[0]);

    let mut reopened = App::new_cpu_preview();
    reopened.apply_playable_level(&level).unwrap();
    let mesh = &reopened.mutable_grid.mesh;
    assert!(mesh.positions == edited.positions);
    assert!(mesh.normals == edited.normals);
}

#[test]
fn cpu_instance_debug_shading_uses_the_selected_sun_direction() {
    let mut app = setup(App::new_cpu_preview());
    app.load_instanced_scene_to_visbuffer(subject(RED));
    // Cluster IDs are shaded with the direct sun alone. A change in terrain
    // bounce cannot disguise a stale light direction in this view.
    app.adaptive_viz = AdaptiveVizMode::ClusterIds;
    let morning = frame(&mut app);
    check_cut(&app);
    app.cycle_sun_angle();
    let noon = frame(&mut app);
    check_cut(&app);
    assert!(noon != morning);
    for _ in 0..3 {
        app.cycle_sun_angle();
    }
    assert!(frame(&mut app) == morning);
}

#[test]
fn cpu_projects_each_mesh_with_its_own_transform_and_color() {
    let mut app = setup(App::new_cpu_preview());
    app.orbit_yaw = 0.;
    app.orbit_pitch = 0.;
    let mut scene = DagScene::new();
    let big = scene.add_mesh("blue", sphere(2, BLUE));
    let small = scene.add_mesh("red", sphere(1, RED));
    scene
        .add_instance_trs(1, small, [-1.1, 0., 0.], 0.45, 0.52, [1.; 3])
        .unwrap();
    scene
        .add_instance_trs(2, big, [1.1, 0., 0.], -0.6, 0.95, [1.; 3])
        .unwrap();
    app.load_instanced_scene_to_visbuffer(scene);
    app.step_and_render().unwrap();
    check_cut(&app);
    let mut left_red = 0;
    let mut right_blue = 0;
    for row in pixels(&app, 180, 80).as_chunks::<360>().0 {
        left_red += row[..180]
            .iter()
            .filter(|&&p| (p >> 16) & 255 > 16 && p & 65535 == 0)
            .count();
        right_blue += row[180..]
            .iter()
            .filter(|&&p| p & 255 > 16 && p & 0xffff00 == 0)
            .count();
    }
    assert!(
        left_red > 100 && right_blue > left_red * 2,
        "red={left_red} blue={right_blue}"
    );
}

#[test]
fn debug_colors_identify_instances_for_both_cluster_and_voxel_cuts() {
    let mut app = setup(App::new_cpu_preview());
    app.orbit_yaw = 0.;
    app.orbit_pitch = 0.;
    let mut scene = DagScene::new();
    let slot = scene.add_mesh("shared", sphere(1, [1.; 3]));
    for (id, x) in [(12, -1.55), (23, 1.55)] {
        scene
            .add_instance_trs(id, slot, [x, 0., 0.], 0.25, 0.7, RED)
            .unwrap();
    }
    let mut reversed = scene.clone();
    reversed.instances.swap(0, 1);
    let draw = |app: &mut App, scene: &DagScene, mode| {
        app.adaptive_viz = mode;
        app.load_instanced_scene_to_visbuffer(scene.clone());
        app.step_and_render().unwrap();
        let cut = scene.select_cut(&app.compute_camera_view(), &app.cut_config);
        assert_eq!(cut.visible_instances, 2);
        if app.cut_config.voxel_crossover_px > 0. {
            assert!(!cut.voxel_items.is_empty());
            assert_eq!(cut.active_tris, 0);
        } else {
            assert!(cut.voxel_items.is_empty());
            assert!(cut.active_tris > 0);
        }
        pixels(app, 240, 72)
    };
    for threshold in [0., 10_000.] {
        app.cut_config.voxel_crossover_px = threshold;
        let lit = draw(&mut app, &scene, AdaptiveVizMode::LitGi);
        assert!(lit == draw(&mut app, &reversed, AdaptiveVizMode::LitGi));
        let ids = draw(&mut app, &scene, AdaptiveVizMode::ClusterIds);
        let other = draw(&mut app, &reversed, AdaptiveVizMode::ClusterIds);
        let changed = ids.iter().zip(other).filter(|(a, b)| **a != *b).count();
        assert!(changed > 100, "changed={changed} threshold={threshold}");
    }
}

// Recreate the renderer on the actual device before any upload. The GPU API
// rejects the call itself, so this exercises its real failure and recovery path.
fn lose_upload(app: &mut App) {
    let ctx = app.gpu_vis.as_ref().unwrap().context().clone();
    app.gpu_vis = Some(GpuVisBufferRenderer::with_context(ctx).unwrap());
}

#[test]
fn relighting_retires_gpu_pixels_and_preserves_the_visible_instance_cut() {
    let mut app = setup(App::new());
    app.load_instanced_scene_to_visbuffer(subject(BLUE));
    let alpine = frame(&mut app);
    assert!(app.last_gpu_cut_stats.is_some());
    check_cut(&app);
    app.cycle_biome();
    assert!(app.last_gpu_cut_stats.is_none());
    check_cut(&app);
    let forest = frame(&mut app);
    assert!(forest != alpine);
    assert!(app.last_gpu_cut_stats.is_some());
    app.cycle_sun_angle();
    assert!(app.last_gpu_cut_stats.is_none());
    check_cut(&app);
    lose_upload(&mut app);
    let fallback = frame(&mut app);
    assert!(app.preview_warning.as_deref().unwrap().contains("CPU"));
    let mut expected = setup(App::new_cpu_preview());
    expected.cycle_sun_angle();
    expected.cycle_biome();
    expected.load_instanced_scene_to_visbuffer(subject(BLUE));
    assert!(fallback == frame(&mut expected));
    check_cut(&app);
}

#[test]
fn failed_two_pass_uses_instance_cpu_cut_and_recovers_on_upload() {
    let mut app = setup(App::new());
    eprintln!("adapter={}", app.gpu_adapter_name());
    let blue = reference(BLUE);
    app.load_instanced_scene_to_visbuffer(subject(BLUE));
    frame(&mut app);
    assert!(app.last_gpu_cut_stats.is_some());
    let camera = app.compute_camera_view();
    app.mode_status = "Pending save needs a destination".into();
    lose_upload(&mut app);
    let fallback = frame(&mut app);
    assert!(app.last_gpu_cut_stats.is_none());
    let warning = app.preview_warning.as_deref().unwrap();
    assert!(
        warning.contains("CPU") && warning.contains("two-pass"),
        "{warning}"
    );
    assert!(warning.contains("before upload_instanced_scene"));
    assert_eq!(app.mode_status, "Pending save needs a destination");
    assert_eq!(app.compute_camera_view().eye, camera.eye);
    assert_eq!(app.compute_camera_view().forward, camera.forward);
    check_cut(&app);
    assert!(fallback == blue, "wrong instance fallback pixels");
    app.load_instanced_scene_to_visbuffer(subject(BLUE));
    frame(&mut app);
    assert!(app.last_gpu_cut_stats.is_some());
    assert!(app.preview_warning.is_none());
}

#[test]
fn unavailable_device_and_disabled_two_pass_keep_the_current_instances() {
    let mut app = setup(App::new());
    let red = reference(RED);
    app.load_instanced_scene_to_visbuffer(subject(RED));
    frame(&mut app);
    assert!(app.last_gpu_cut_stats.is_some());
    app.use_gpu_two_pass = false;
    assert!(frame(&mut app) == red);
    assert!(app.last_gpu_cut_stats.is_none());
    check_cut(&app);
    assert!(app.preview_warning.is_none());
    let warning_area = |app: &App| {
        let (x, y, _, h) = VIEWPORT_RECT;
        let fb = app.framebuffer();
        let mut pixels = vec![];
        for row in y + h - 52..y + h - 32 {
            let start = row as usize * fb.width() + x as usize + 10;
            pixels.extend_from_slice(&fb.pixels()[start..start + 240]);
        }
        pixels
    };
    let before = warning_area(&app);
    app.use_gpu_visbuffer = false;
    assert!(frame(&mut app) == red);
    assert_ne!(warning_area(&app), before);
    app.use_gpu_visbuffer = true;
    app.use_gpu_two_pass = true;
    app.gpu_vis.take();
    assert!(frame(&mut app) == red);
    let warning = app.preview_warning.as_deref().unwrap();
    assert!(warning.contains("unavailable"), "{warning}");
    assert_ne!(warning_area(&app), before);
    assert!(app.last_gpu_cut_stats.is_none());
    check_cut(&app);
}

#[test]
fn unuploaded_terrain_reports_both_failed_passes_and_matches_software() {
    let mut app = setup(App::new());
    let terrain = frame(&mut setup(App::new_cpu_preview()));
    app.load_instanced_scene_to_visbuffer(subject(RED));
    frame(&mut app);
    assert!(app.last_gpu_cut_stats.is_some());
    app.restore_terrain_to_visbuffer();
    assert!(app.last_gpu_cut_stats.is_none());
    let camera = app.compute_camera_view();
    lose_upload(&mut app);
    assert!(frame(&mut app) == terrain);
    assert!(app.last_gpu_cut_stats.is_none());
    let warning = app.preview_warning.as_deref().unwrap();
    assert!(
        warning.contains("CPU") && warning.contains("two-pass") && warning.contains("single-pass"),
        "{warning}"
    );
    assert_eq!(app.compute_camera_view().eye, camera.eye);
    assert_eq!(app.compute_camera_view().forward, camera.forward);
}
