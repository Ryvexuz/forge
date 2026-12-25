//! Live viewport picks, inspector edits and materials belong to source
//! subjects. GPU object IDs and material slots are positional.
use crate::scratch;

use adaptive_geom::{ClusterDag, DagScene, SourceMesh};
use desktop_studio::{
    DesktopStudioApp as App, VisBufferSceneSource,
    dcc_lookdev::LookdevMeshInput,
    live_viewport::{
        LiveViewportEngine,
        user_scene::{ScalarMap, USER_OBJECT_ID_BASE as FIRST, UserMaterial, UserScene},
    },
    studio_shell::StudioId,
    win32_host::HostEvent,
};
use editor_shell::viewport_state::ViewportQualityMode::{PathTraced, Preview};
use mediaio::exr::{
    ExrBounds, ExrChannel, ExrCompression, ExrImage, ExrLayer, ExrLayout, ExrSamples, encode_exr,
};
use std::{fs, path::PathBuf};

const SECOND: u64 = FIRST + 1;

fn app() -> App {
    let mut app = App::new();
    app.paused = true;
    app.hero_anim_playing = false;
    app.select_studio(StudioId::Dcc);
    app
}

fn balls(radius: f32, placements: &[(u64, [f32; 3])]) -> DagScene {
    let mut scene = DagScene::new();
    let mesh = scene.add_mesh("ball", ClusterDag::build(&SourceMesh::icosphere(1, radius)));
    for &(id, at) in placements {
        scene
            .add_instance_trs(id, mesh, at, 0., 1., [1.; 3])
            .unwrap();
    }
    scene
}

fn pair() -> DagScene {
    balls(1., &[(42, [-2., 0., 0.]), (17, [2., 0., 0.])])
}

fn live(app: &App) -> &LiveViewportEngine {
    app.live_viewport.as_ref().unwrap()
}

fn trace(app: &mut App, scene: DagScene) {
    app.load_instanced_scene_to_visbuffer(scene);
    app.set_viewport_quality_mode(PathTraced).unwrap();
}

fn mapped() -> UserMaterial {
    UserMaterial::default()
        .with_base_color([0.34, 0.06, 0.81])
        .with_roughness_map(ScalarMap::new(2, 2, vec![0.3, 0.8, 0.4, 0.9]).unwrap())
}

fn report(app: &mut App) -> String {
    app.run_script_text("query viewport")
        .unwrap()
        .queries
        .pop()
        .unwrap()
        .1
}

fn render(app: &mut App, expected: u32) {
    app.step_and_render().unwrap();
    assert_eq!(
        app.viewport_inspector.quality_mode, PathTraced,
        "{}",
        app.mode_status
    );
    assert_eq!(app.viewport_inspector.accum.accumulated_spp, expected);
}

#[test]
fn first_click_after_replacement_and_reset_uses_the_new_camera() {
    let mut a = app();
    trace(&mut a, balls(1., &[(41, [-73., -61., 51.])]));
    render(&mut a, 1);
    render(&mut a, 2);
    let target = [91., 60., -37.];
    a.load_instanced_scene_to_visbuffer(balls(1., &[(96, target)]));
    for reset in [false, true] {
        if reset {
            a.handle_event(HostEvent::ResetViewportCamera).unwrap();
        }
        // No intervening render may be needed to reframe before a click.
        assert_eq!(
            a.pick_viewport_object_at_norm(0.5, 0.5).unwrap(),
            Some(FIRST)
        );
        assert_eq!(a.viewport_inspector.selected_object_id, Some(FIRST));
        let selected = a.viewport_inspector.selected_transform.as_ref().unwrap();
        assert_eq!(selected.translation, target);
        assert_eq!(selected.object_id, FIRST);
        assert_eq!(
            a.viewport_inspector.camera.target,
            live(&a).user_scene_focus().unwrap().0
        );
        assert_eq!(a.viewport_inspector.accum.accumulated_spp, 0);
        render(&mut a, 1);
    }
    assert_eq!(
        a.pick_viewport_object_at_norm(0.5, 0.5).unwrap(),
        Some(FIRST)
    );
    assert_eq!(a.viewport_inspector.accum.accumulated_spp, 1);

    // A transform changes the ray-query structure even before the next frame.
    assert!(
        a.transform_selected_object([0., 50., 0.], [0.; 3], [0.; 3])
            .unwrap()
    );
    assert!(a.viewport_inspector.scene_tlas_dirty);
    assert_eq!(a.pick_viewport_object_at_norm(0.5, 0.5).unwrap(), None);
    assert!(!a.viewport_inspector.scene_tlas_dirty);
    assert_eq!(a.viewport_inspector.accum.accumulated_spp, 0);
}

#[test]
fn a_failed_refresh_preserves_the_selection_and_retry_follows_the_source_instance() {
    let mut a = app();
    trace(&mut a, pair());
    a.select_viewport_object(Some(SECOND));
    a.ensure_live_viewport()
        .unwrap()
        .set_user_material(Some(SECOND), mapped())
        .unwrap();
    assert!(
        a.transform_selected_object([0., 0.5, 0.], [0., 0., 0.2], [0.25; 3])
            .unwrap()
    );
    assert!(
        a.set_selected_material_properties(None, Some(0.23), None, None)
            .unwrap()
    );
    render(&mut a, 1);
    let camera = a.viewport_inspector.camera.clone();
    let original = a.viewport_inspector.selected_transform.clone();
    let material = a.viewport_inspector.selected_material.clone();
    let next = balls(1., &[(17, [7., 0., 0.]), (42, [-2., 0., 0.])]);
    a.load_instanced_scene_to_visbuffer(next);
    // Preview was uploaded correctly. Damage only the pending trace input,
    // then restore the exact reference before retrying the edit.
    a.active_instanced_scene.as_mut().unwrap().instances[0].mesh_id = 5;
    let error = a.pick_viewport_object_at_norm(0.5, 0.5).unwrap_err();
    assert!(error.contains("no mesh 5"), "{error}");
    assert!(
        a.transform_selected_object([7.; 3], [0.; 3], [0.; 3])
            .is_err()
    );
    assert_eq!(a.viewport_inspector.selected_object_id, Some(SECOND));
    assert_eq!(a.viewport_inspector.selected_transform, original);
    assert_eq!(a.viewport_inspector.selected_material, material);
    assert_eq!(a.viewport_inspector.camera, camera);
    assert_eq!(live(&a).user_material(SECOND), Some(&mapped()));
    assert!(live(&a).needs_user_scene());

    a.active_instanced_scene.as_mut().unwrap().instances[0].mesh_id = 0;
    assert!(
        a.transform_selected_object([0., 0.25, 0.], [0.; 3], [0.; 3])
            .unwrap()
    );
    assert!(!live(&a).needs_user_scene());
    assert_eq!(a.viewport_inspector.selected_object_id, Some(FIRST));
    let selected = a.viewport_inspector.selected_transform.as_ref().unwrap();
    assert_eq!(selected.translation, [7., 0.75, 0.]);
    assert_eq!(selected.scale, [1.25; 3]);
    assert_eq!(selected.rotation_euler[2], 0.2);
    assert_eq!(selected.material_id, 0);
    assert_eq!(
        a.viewport_inspector
            .selected_material
            .as_ref()
            .unwrap()
            .roughness,
        0.23
    );
    assert_eq!(live(&a).user_material(FIRST), Some(&mapped()));
    assert_eq!(live(&a).user_material(SECOND), None);
    assert_eq!(
        live(&a).find_object(SECOND).unwrap().transform.translation,
        [-2., 0., 0.]
    );
    assert_eq!(a.viewport_inspector.accum.accumulated_spp, 0);
    render(&mut a, 1);
    a.load_instanced_scene_to_visbuffer(pair());
    assert!(
        a.set_selected_material_properties(None, None, Some(0.7), None)
            .unwrap()
    );
    assert_eq!(a.viewport_inspector.selected_object_id, Some(SECOND));
    assert_eq!(live(&a).rt_scene.materials[1].metallic, 0.7);
    assert_eq!(live(&a).rt_scene.materials[0].metallic, 0.);
    assert_eq!(live(&a).user_material(SECOND), Some(&mapped()));
    assert!(report(&mut a).ends_with("material=project"));
}

#[test]
fn a_new_subject_in_the_same_slot_does_not_inherit_inspector_edits_or_selection() {
    let mut a = app();
    trace(&mut a, pair());
    let mut replacement = pair();
    replacement.instances[1].id = 97;
    for (edit_first, next) in [
        (false, replacement),
        // The replacement reuses the same IDs and name for a different mesh.
        (true, balls(1.4, &[(42, [-2., 0., 0.]), (97, [2., 0., 0.])])),
    ] {
        a.select_viewport_object(Some(SECOND));
        a.ensure_live_viewport()
            .unwrap()
            .set_user_material(Some(SECOND), mapped())
            .unwrap();
        assert!(
            a.transform_selected_object([0., 0.5, 0.], [0.; 3], [0.; 3])
                .unwrap()
        );
        assert!(
            a.set_selected_material_properties(None, None, Some(0.71), None)
                .unwrap()
        );
        a.load_instanced_scene_to_visbuffer(next);
        if edit_first {
            assert!(
                !a.set_selected_material_properties(None, None, Some(0.53), None)
                    .unwrap()
            );
        } else {
            a.set_viewport_quality_mode(PathTraced).unwrap();
        }
        assert_eq!(a.viewport_inspector.selected_object_id, None);
        assert!(a.viewport_inspector.selected_transform.is_none());
        assert!(a.viewport_inspector.selected_material.is_none());
        assert!(
            !a.set_selected_material_properties(None, Some(0.19), None, None)
                .unwrap()
        );
        assert_eq!(live(&a).user_material(SECOND), None);
        assert_eq!(live(&a).rt_scene.materials[1].metallic, 0.);
        assert_eq!(
            live(&a).find_object(SECOND).unwrap().transform.translation,
            [2., 0., 0.]
        );
    }
}

#[test]
fn reordered_sources_keep_their_own_maps_and_honor_explicit_default() {
    let mut engine = LiveViewportEngine::new(None).unwrap();
    let mut source = pair();
    engine
        .show_user_scene(
            UserScene::from_instances("Scene", &source, 1000).unwrap(),
            false,
        )
        .unwrap();
    let plain = engine.rt_scene.materials[0];
    engine.set_user_material(None, mapped()).unwrap();
    engine.rt_scene.materials[0].ior = 1.7;
    engine.rt_scene.materials[1].ior = 1.8;
    engine.scene_objects[0].transform.translation[1] = 0.25;
    engine.scene_objects[1].transform.translation[1] = 0.75;
    source.instances.clear();
    source
        .add_instance_trs(17, 0, [2., 0., 0.], 0.45, 1.5, [1.; 3])
        .unwrap();
    source
        .add_instance_trs(42, 0, [-2., 0., 0.], 0., 1., [1.; 3])
        .unwrap();
    let mut next = UserScene::from_instances("Scene", &source, 1000).unwrap();
    let placement = next.objects[0].transform.clone();
    next.set_object_material(0, None).unwrap();
    engine.show_user_scene(next, true).unwrap();
    assert_eq!(engine.user_material(FIRST), None);
    assert_eq!(engine.rt_scene.materials[0], plain);
    assert_eq!(engine.user_material(SECOND), Some(&mapped()));
    assert_eq!(engine.rt_scene.materials[1].ior, 1.7);
    // New source placement applies where no inspector edit was made.
    assert_eq!(
        engine.scene_objects[0].transform.rotation_euler,
        placement.rotation_euler
    );
    assert_eq!(engine.scene_objects[0].transform.scale, placement.scale);
    assert_eq!(
        engine.find_object(FIRST).unwrap().transform.translation,
        [2., 0.75, 0.]
    );
    assert_eq!(
        engine.find_object(SECOND).unwrap().transform.translation,
        [-2., 0.25, 0.]
    );

    // Duplicate source IDs are legal but cannot identify a unique edit owner.
    source.instances[0].id = 42;
    engine
        .show_user_scene(
            UserScene::from_instances("Scene", &source, 1000).unwrap(),
            true,
        )
        .unwrap();
    for id in [FIRST, SECOND] {
        assert_eq!(engine.user_material(id), None);
        assert_eq!(engine.find_object(id).unwrap().transform.translation[1], 0.);
    }
    // Generated pick IDs count empty source instances. The uploaded mesh
    // slots do not. Moving an empty instance leaves the visible subject intact.
    let mut sparse = pair();
    let empty = sparse.add_mesh(
        "empty",
        ClusterDag::build(&SourceMesh {
            positions: Vec::new(),
            normals: Vec::new(),
            colors: Vec::new(),
            indices: Vec::new(),
            is_foliage: false,
        }),
    );
    sparse
        .add_instance_trs(77, empty, [0.; 3], 0., 1., [1.; 3])
        .unwrap();
    sparse.instances.rotate_right(1);
    engine
        .show_user_scene(
            UserScene::from_instances("Scene", &sparse, 1000).unwrap(),
            false,
        )
        .unwrap();
    assert_eq!(engine.scene_objects[0].transform.object_id, SECOND);
    engine.set_user_material(Some(SECOND), mapped()).unwrap();
    sparse.instances.rotate_left(1);
    engine
        .show_user_scene(
            UserScene::from_instances("Scene", &sparse, 1000).unwrap(),
            true,
        )
        .unwrap();
    assert_eq!(engine.user_material(FIRST), Some(&mapped()));
    assert_eq!(engine.user_material(SECOND), None);
}

#[test]
fn rejected_picker_upload_leaves_the_previous_scene_pickable_and_retryable() {
    let mut a = app();
    trace(&mut a, balls(1., &[(41, [31., 12., -8.])]));
    let camera = a.viewport_inspector.camera.clone();
    let previous = a.viewport_inspector.selected_transform.clone();
    let mut replacement = UserScene::from_instances("Scene", &pair(), 1000).unwrap();
    replacement.objects[1].mesh_id = 77;
    let engine = a.ensure_live_viewport().unwrap();
    engine.set_user_material(Some(FIRST), mapped()).unwrap();
    let error = engine.show_user_scene(replacement, true).unwrap_err();
    assert!(
        error.contains("RayQueryService upload failed") && error.contains("mesh_id 77"),
        "{error}"
    );
    assert_eq!(engine.scene_objects.len(), 1);
    assert_eq!(engine.user_material(FIRST), Some(&mapped()));
    assert_eq!(
        engine.pick_object_at_norm(&camera, 1., 0.5, 0.5).unwrap().0,
        Some(FIRST)
    );
    assert_eq!(a.viewport_inspector.selected_transform, previous);
    assert_eq!(a.viewport_inspector.camera, camera);
    trace(&mut a, pair());
    assert_eq!(live(&a).scene_objects.len(), 2);
    assert_eq!(live(&a).user_material(FIRST), None);
}

#[test]
fn preview_reports_only_the_current_source_after_terrain_restore() {
    let mut a = app();
    trace(&mut a, pair());
    a.ensure_live_viewport()
        .unwrap()
        .set_user_material(None, mapped())
        .unwrap();
    a.set_viewport_quality_mode(Preview).unwrap();
    assert_eq!(
        report(&mut a),
        "path_traced=false;scene=Scene;environment=default;material=project"
    );
    a.restore_terrain_to_visbuffer();
    assert_eq!(a.vis_scene_source, VisBufferSceneSource::Terrain);
    assert_eq!(
        report(&mut a),
        "path_traced=false;scene=none;environment=default;material=default"
    );
    // Querying Preview must not re-upload the cached trace scene.
    assert_eq!(live(&a).user_scene_label(), Some("Scene"));
    // Restoring terrain closes the subject. A fresh project can use the
    // exact same instance IDs and geometry without owning the old overrides.
    trace(&mut a, pair());
    assert_eq!(live(&a).user_material(FIRST), None);
    assert_eq!(live(&a).user_material(SECOND), None);
    assert_eq!(a.viewport_inspector.selected_object_id, None);
    a.restore_terrain_to_visbuffer();
    a.set_viewport_quality_mode(PathTraced).unwrap();
    assert_eq!(live(&a).user_scene_label(), None);
    assert_eq!(a.viewport_inspector.selected_object_id, Some(2));
}

struct Sky(PathBuf);
impl Drop for Sky {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn exr(value: f32) -> Vec<u8> {
    let (width, height) = (16, 8);
    let channels = ["R", "G", "B"]
        .into_iter()
        .map(|name| ExrChannel {
            name: name.into(),
            samples: ExrSamples::F32Bits(vec![value.to_bits(); (width * height) as usize]),
        })
        .collect();
    encode_exr(&ExrImage {
        display_window: ExrBounds {
            min_x: 0,
            min_y: 0,
            width,
            height,
        },
        layers: vec![ExrLayer {
            name: None,
            data_position: (0, 0),
            width,
            height,
            compression: ExrCompression::None,
            layout: ExrLayout::Scanlines,
            channels,
        }],
    })
    .unwrap()
}

#[test]
fn changed_exr_and_representative_material_restart_sampling_and_disclose_scope() {
    let dir = Sky(scratch::create_dir(
        foundation::native::resolve_scratch_dir(None),
        "pick",
    ));
    let path = dir.0.join("sky light.exr");
    let load = format!("viewport_env '{}'", path.display());
    let mut a = app();
    trace(&mut a, pair());
    render(&mut a, 1);
    fs::write(&path, exr(0.25)).unwrap();
    a.run_script_text(&load).unwrap();
    let low = live(&a).captured_env().unwrap().mean_luminance;
    assert_eq!(a.viewport_inspector.accum.accumulated_spp, 0);
    render(&mut a, 1);
    fs::write(&path, exr(4.)).unwrap();
    a.run_script_text(&load).unwrap();
    let high = live(&a).captured_env().unwrap().mean_luminance;
    assert!(high > low * 10.);
    assert_eq!(a.viewport_inspector.accum.accumulated_spp, 0);
    render(&mut a, 1);
    fs::write(&path, b"truncated").unwrap();
    assert!(a.run_script_text(&load).is_err());
    assert_eq!(live(&a).captured_env().unwrap().mean_luminance, high);
    assert_eq!(a.viewport_inspector.accum.accumulated_spp, 1);

    let geometry = a
        .workspace
        .interactive
        .dcc
        .ensure_session()
        .unwrap()
        .active_lookdev_geometry()
        .unwrap();
    let model = LookdevMeshInput::from_stage_geometry(&geometry);
    let part = model
        .submeshes
        .iter()
        .max_by_key(|part| part.indices.len())
        .unwrap();
    let representative = UserMaterial::from_lookdev_material(&part.material).unwrap();
    a.run_script_text("viewport_material lookdev").unwrap();
    assert!(
        a.mode_status.contains("largest submesh")
            && a.mode_status.contains(&part.name)
            && a.mode_status.contains("entire scene"),
        "{}",
        a.mode_status
    );
    for id in [FIRST, SECOND] {
        assert_eq!(live(&a).user_material(id), Some(&representative));
    }
    assert!(report(&mut a).contains("environment=sky light.exr;material=project"));
    assert_eq!(a.viewport_inspector.accum.accumulated_spp, 0);
    assert_eq!(
        a.viewport_inspector
            .selected_material
            .as_ref()
            .unwrap()
            .roughness,
        live(&a).rt_scene.materials[0].roughness
    );
    render(&mut a, 1);
    a.run_script_text("viewport_material default").unwrap();
    assert_eq!(a.mode_status, "Viewport material: default");
    assert_eq!(a.viewport_inspector.accum.accumulated_spp, 0);
    for id in [FIRST, SECOND] {
        assert_eq!(live(&a).user_material(id), None);
    }
    assert_eq!(
        a.viewport_inspector
            .selected_material
            .as_ref()
            .unwrap()
            .roughness,
        live(&a).rt_scene.materials[0].roughness
    );
}
