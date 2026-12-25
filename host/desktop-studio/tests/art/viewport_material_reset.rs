//! Explicit resets and geometry-only refreshes in the live path tracer.

use adaptive_geom::{ClusterDag, DagScene, SourceMesh};
use desktop_studio::DesktopStudioApp;
use desktop_studio::live_viewport::LiveViewportEngine;
use desktop_studio::live_viewport::user_scene::{
    ScalarMap, USER_OBJECT_ID_BASE, UserMaterial, UserScene,
};
use desktop_studio::modes_ui::{ModeUiAction, ViewportAction, ViewportMaterial};
use editor_shell::viewport_state::{OrbitCameraState, ViewportQualityMode};
use gpu::rt_types::{GpuRtMaterial, INVALID_ID};

fn sphere() -> ClusterDag {
    let mut mesh = SourceMesh::icosphere(2, 1.0);
    mesh.colors.fill([0.65; 3]);
    ClusterDag::build(&mesh)
}

fn mapped() -> UserMaterial {
    UserMaterial::default()
        .with_base_color([0.8, 0.08, 0.02])
        .with_roughness_map(ScalarMap::new(4, 4, vec![0.15; 16]).unwrap())
}

fn render(engine: &mut LiveViewportEngine) -> Vec<u8> {
    let mut camera = OrbitCameraState::default();
    camera.target = [0.0; 3];
    camera.target_goal = camera.target;
    camera.yaw = 0.0;
    camera.yaw_goal = 0.0;
    camera.pitch = 0.0;
    camera.pitch_goal = 0.0;
    camera.distance = 3.0;
    camera.distance_goal = camera.distance;
    camera.focus_distance = camera.distance;
    // Start each comparison at sample zero, with no retained accumulation.
    engine
        .render_benchmark_pass(&camera, 48, 48, 4, true, 0, false)
        .expect("offscreen render")
        .display_rgba8
}

fn assert_default(engine: &LiveViewportEngine, index: usize, original: GpuRtMaterial) {
    let object_id = engine.scene_objects[index].transform.object_id;
    assert!(engine.user_material(object_id).is_none());
    assert_eq!(engine.rt_scene.materials[index], original);
    assert_eq!(engine.base_emissions[index], original.emission);
    assert_ne!(original.albedo_tex, INVALID_ID);
    assert_eq!(original.roughness_tex, INVALID_ID);
}

#[test]
fn same_hero_refresh_inherits_edits_until_explicit_default_restores_the_render() {
    let mut engine = LiveViewportEngine::new(None).unwrap();
    let hero = UserScene::from_dag("Hero", &sphere(), 10_000).unwrap();
    engine.show_user_scene(hero.clone(), false).unwrap();
    let original = engine.rt_scene.materials[0];
    let baseline = render(&mut engine);

    engine.set_user_material(None, mapped()).unwrap();
    engine.rt_scene.materials[0].ior = 1.8;
    engine.sync_materials_and_lighting(1.0).unwrap();
    let edited = render(&mut engine);
    assert!(edited != baseline, "map must visibly change the sphere");

    engine.show_user_scene(hero.clone(), true).unwrap();
    assert_eq!(engine.user_material(USER_OBJECT_ID_BASE), Some(&mapped()));
    assert_ne!(engine.rt_scene.materials[0].roughness_tex, INVALID_ID);
    assert_eq!(engine.rt_scene.materials[0].ior, 1.8);
    assert!(render(&mut engine) == edited);

    let reset = hero.clone().with_material(UserMaterial::default()).unwrap();
    engine.show_user_scene(reset, true).unwrap();
    assert_default(&engine, 0, original);
    assert!(
        render(&mut engine) == baseline,
        "reset must restore the palette"
    );
    engine.show_user_scene(hero, true).unwrap();
    assert_default(&engine, 0, original);
}

#[test]
fn scalar_only_clear_uploads_defaults_and_is_idempotent() {
    let mut engine = LiveViewportEngine::new(None).unwrap();
    let hero = UserScene::from_dag("Hero", &sphere(), 10_000).unwrap();
    engine.show_user_scene(hero.clone(), false).unwrap();
    let original = engine.rt_scene.materials[0];
    let baseline = render(&mut engine);
    let material = &mut engine.rt_scene.materials[0];
    material.base_color = [0.1, 0.9, 0.2];
    material.roughness = 0.21;
    material.metallic = 0.85;
    material.ior = 1.8;
    material.emission = [0.7, 0.1, 0.2];
    engine.base_emissions[0] = material.emission;
    engine.sync_materials_and_lighting(1.0).unwrap();
    assert!(engine.user_material(USER_OBJECT_ID_BASE).is_none());
    assert!(render(&mut engine) != baseline);

    assert!(
        engine
            .clear_user_material(Some(USER_OBJECT_ID_BASE))
            .unwrap()
    );
    assert_default(&engine, 0, original);
    assert!(render(&mut engine) == baseline);
    assert!(!engine.clear_user_material(None).unwrap());
    engine.show_user_scene(hero, true).unwrap();
    assert_default(&engine, 0, original);
}

#[test]
fn per_object_reset_keeps_transforms_and_other_materials() {
    let mut engine = LiveViewportEngine::new(None).unwrap();
    let mut scene = DagScene::new();
    let mesh = scene.add_mesh("sphere", sphere());
    for (id, x) in [(10, -1.5), (20, 1.5)] {
        scene
            .add_instance_trs(id, mesh, [x, 0.0, 0.0], 0.0, 1.0, [1.0; 3])
            .unwrap();
    }
    let pair = UserScene::from_instances("Pair", &scene, 10_000).unwrap();
    engine.show_user_scene(pair.clone(), false).unwrap();
    let original = engine.rt_scene.materials[0];
    engine.scene_objects[0].transform.translation[1] = 0.25;
    for clear in [Some(UserMaterial::default()), None] {
        engine.set_user_material(None, mapped()).unwrap();
        engine.rt_scene.materials[0].ior = 1.9;
        engine.rt_scene.materials[1].ior = 1.7;
        let mut refresh = pair.clone();
        refresh.set_object_material(0, clear).unwrap();
        engine.show_user_scene(refresh, true).unwrap();

        assert_default(&engine, 0, original);
        assert_eq!(engine.scene_objects[0].transform.translation[1], 0.25);
        assert_eq!(
            engine.user_material(USER_OBJECT_ID_BASE + 1),
            Some(&mapped())
        );
        assert_ne!(engine.rt_scene.materials[1].roughness_tex, INVALID_ID);
        assert_eq!(engine.rt_scene.materials[1].ior, 1.7);
    }
}

#[test]
fn new_identity_in_the_same_slot_does_not_inherit_edits() {
    let mut engine = LiveViewportEngine::new(None).unwrap();
    let mut scene = DagScene::new();
    let mesh = scene.add_mesh("sphere", sphere());
    scene
        .add_instance_trs(10, mesh, [0.0; 3], 0.0, 1.0, [1.0; 3])
        .unwrap();
    let first = UserScene::from_instances("Scene", &scene, 10_000).unwrap();
    scene.instances[0].id = 11;
    let replacement = UserScene::from_instances("Scene", &scene, 10_000).unwrap();
    let mut other_scene = first.clone();
    other_scene.label = "Another scene".into();
    let mut other_object = first.clone();
    other_object.objects[0].transform.object_id += 1;
    for next in [replacement, other_scene, other_object] {
        engine.show_user_scene(first.clone(), false).unwrap();
        let original = engine.rt_scene.materials[0];
        engine.set_user_material(None, mapped()).unwrap();
        engine.rt_scene.materials[0].metallic = 0.8;
        engine.scene_objects[0].transform.translation[0] = 0.5;
        engine.show_user_scene(next, true).unwrap();
        assert_default(&engine, 0, original);
        assert_eq!(engine.scene_objects[0].transform.translation, [0.0; 3]);
    }
}

#[test]
fn ui_default_clears_maps_and_scalar_only_edits_through_a_hero_resync() {
    let mut app = DesktopStudioApp::new();
    app.paused = true;
    app.hero_anim_playing = false;
    app.load_hero_mesh_to_visbuffer().unwrap();
    app.set_viewport_quality_mode(ViewportQualityMode::PathTraced)
        .unwrap();
    let original = app.ensure_live_viewport().unwrap().rt_scene.materials[0];
    for use_map in [true, false] {
        let engine = app.ensure_live_viewport().unwrap();
        if use_map {
            engine.set_user_material(None, mapped()).unwrap();
        }
        engine.rt_scene.materials[0].roughness = 0.07;
        app.execute_mode_ui_action(ModeUiAction::Viewport(ViewportAction::Material(
            ViewportMaterial::Default,
        )))
        .unwrap();
        assert_eq!(app.mode_status, "Viewport material: default");
        assert_default(app.ensure_live_viewport().unwrap(), 0, original);

        app.load_hero_mesh_to_visbuffer().unwrap();
        app.set_viewport_quality_mode(ViewportQualityMode::PathTraced)
            .unwrap();
        let engine = app.ensure_live_viewport().unwrap();
        assert_eq!(engine.user_scene_label(), Some("Hero"));
        assert_default(engine, 0, original);
    }
}
