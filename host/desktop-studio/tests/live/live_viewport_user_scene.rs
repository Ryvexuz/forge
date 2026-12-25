//! The live path tracer shows the project's mesh, hero, model or instanced scene.
use crate::scratch;

use adaptive_geom::{ClusterDag, DagScene, SourceMesh};
use desktop_studio::DesktopStudioApp;
use desktop_studio::live_viewport::LiveViewportEngine;
use desktop_studio::live_viewport::user_scene::{
    MAX_USER_TRIANGLES, USER_OBJECT_ID_BASE, UserScene,
};
use desktop_studio::viewport::VIEWPORT_RECT;
use desktop_studio::win32_host::HostEvent;
use editor_shell::viewport_state::ViewportQualityMode::{PathTraced, Preview};
use editor_shell::viewport_state::{ViewportAovMode, ViewportInspectorState};
use gpu::rt_types::GpuRtTriangle;

type Bounds = ([f32; 3], [f32; 3]);

const SHOWCASE_NAMES: [&str; 7] = [
    "StudioFloor",
    "GoldSphere",
    "GlassSphere",
    "SkinBust",
    "ClothBanner",
    "Pedestal",
    "KeySoftbox",
];

fn studio() -> DesktopStudioApp {
    let mut app = DesktopStudioApp::new();
    app.paused = true;
    app.hero_anim_playing = false;
    app
}

fn engine(app: &DesktopStudioApp) -> &LiveViewportEngine {
    app.live_viewport.as_ref().expect("live viewport")
}

fn names(app: &DesktopStudioApp) -> Vec<&str> {
    engine(app)
        .scene_objects
        .iter()
        .map(|o| o.transform.name.as_str())
        .collect()
}

fn spp(app: &DesktopStudioApp) -> u32 {
    app.viewport_inspector.accum.accumulated_spp
}

fn viewport_pixels(app: &DesktopStudioApp) -> Vec<u32> {
    let fb = app.framebuffer();
    let (x, y, w, h) = VIEWPORT_RECT;
    let (x, y, w, h) = (x as usize, y as usize + 40, w as usize, h as usize - 80);
    (y..y + h)
        .flat_map(|row| fb.pixels()[row * fb.width() + x..][..w].iter().copied())
        .collect()
}

fn bounds(points: impl IntoIterator<Item = [f32; 3]>) -> Bounds {
    points.into_iter().fold(
        ([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]),
        |(min, max), p| {
            (
                std::array::from_fn(|k| min[k].min(p[k])),
                std::array::from_fn(|k| max[k].max(p[k])),
            )
        },
    )
}

fn traced_bounds(tris: &[GpuRtTriangle]) -> Bounds {
    bounds(tris.iter().flat_map(|t| {
        [
            t.p0,
            std::array::from_fn(|k| t.p0[k] + t.e1[k]),
            std::array::from_fn(|k| t.p0[k] + t.e2[k]),
        ]
    }))
}

/// Bounds of the finest level of the mesh shown in Preview.
fn preview_bounds(dag: &ClusterDag) -> Bounds {
    bounds(dag.levels[0].cluster_ids.iter().flat_map(|&id| {
        let c = &dag.clusters[id];
        (0..c.verts_q.len()).map(|i| c.decode_vertex_pos(i))
    }))
}

fn assert_bounds(actual: Bounds, expected: Bounds) {
    let size = (0..3)
        .map(|k| expected.1[k] - expected.0[k])
        .fold(0.0, f32::max);
    for k in 0..3 {
        for (a, e) in [(actual.0[k], expected.0[k]), (actual.1[k], expected.1[k])] {
            assert!((a - e).abs() <= size * 1e-4, "{actual:?} != {expected:?}");
        }
    }
}

fn moved_x((mut min, mut max): Bounds, dx: f32) -> Bounds {
    min[0] += dx;
    max[0] += dx;
    (min, max)
}

/// An off-center box, 2 x 3 x 4 units at (10, 20, 30).
const BOX_OBJ: &str = "v 10 20 30\nv 12 20 30\nv 12 23 30\nv 10 23 30\n\
    v 10 20 34\nv 12 20 34\nv 12 23 34\nv 10 23 34\n\
    f 1 4 3\nf 1 3 2\nf 5 6 7\nf 5 7 8\nf 1 2 6\nf 1 6 5\n\
    f 4 8 7\nf 4 7 3\nf 1 5 8\nf 1 8 4\nf 2 3 7\nf 2 7 6\n";
const TETRA_OBJ: &str = "v 0 0 0\nv 1 0 0\nv 0 1 0\nv 0 0 1\n\
    f 1 3 2\nf 1 2 4\nf 1 4 3\nf 2 3 4\n";

fn load_obj(app: &mut DesktopStudioApp, text: &str) {
    let dir = scratch::create_dir(std::env::temp_dir(), "live-user-scene");
    let path = dir.join("mesh.obj");
    std::fs::write(&path, text).unwrap();
    app.load_obj_from_path(&path).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A small mesh placed often enough to pass the limit without a large allocation.
fn oversized_scene() -> (DagScene, usize) {
    let mesh = SourceMesh::icosphere(4, 0.5);
    let per_copy = mesh.indices.len();
    let copies = MAX_USER_TRIANGLES / per_copy + 1;
    let mut scene = DagScene::new();
    let id = scene.add_mesh("ball", ClusterDag::build(&mesh));
    for i in 0..copies {
        scene
            .add_instance_trs(i as u64, id, [i as f32, 0., 0.], 0., 1., [1.; 3])
            .unwrap();
    }
    (scene, per_copy * copies)
}

#[test]
fn imported_mesh_is_traced_with_its_own_triangles_bounds_and_framing() {
    let mut app = studio();
    load_obj(&mut app, BOX_OBJ);
    app.handle_event(HostEvent::TogglePathTraced).unwrap();
    assert_eq!(app.viewport_inspector.quality_mode, PathTraced);
    assert!(
        app.mode_status.contains("PATHTRACED Mesh"),
        "{}",
        app.mode_status
    );
    assert_eq!(engine(&app).user_scene_label(), Some("Mesh"));
    assert_eq!(names(&app), ["Mesh"]);

    let tris = &engine(&app).rt_scene.triangles;
    assert_eq!(tris.len(), 12);
    assert_bounds(traced_bounds(tris), ([10., 20., 30.], [12., 23., 34.]));

    // The gizmo and its pivot are at the mesh center.
    let selected = app.viewport_inspector.selected_transform.as_ref().unwrap();
    assert_eq!(selected.translation, [11., 21.5, 32.]);

    // The camera frames the mesh, so the center ray hits it and the mesh is visible.
    assert_eq!(app.viewport_inspector.camera.target, [11., 21.5, 32.]);
    app.step_and_render().unwrap();
    let picked = app.pick_viewport_object_at_norm(0.5, 0.5).unwrap();
    assert_eq!(picked, Some(USER_OBJECT_ID_BASE));
    let missed = app.pick_viewport_object_at_norm(0.01, 0.01).unwrap();
    assert_eq!(missed, None);

    // Reset View returns to the mesh, not to the showcase position.
    app.handle_event(HostEvent::PanDelta { dx: 90., dy: 40. })
        .unwrap();
    app.handle_event(HostEvent::ResetViewportCamera).unwrap();
    app.step_and_render().unwrap();
    assert_eq!(app.viewport_inspector.camera.target, [11., 21.5, 32.]);
}

#[test]
fn hero_and_model_match_the_preview_geometry() {
    let mut app = studio();
    let hero_tris = app.load_hero_mesh_to_visbuffer().unwrap();
    app.set_viewport_quality_mode(PathTraced).unwrap();
    assert_eq!(engine(&app).user_scene_label(), Some("Hero"));
    assert_eq!(engine(&app).rt_scene.triangles.len(), hero_tris);
    assert_bounds(
        traced_bounds(&engine(&app).rt_scene.triangles),
        preview_bounds(app.dag()),
    );
    app.step_and_render().unwrap();

    app.run_script_text("model_new").unwrap();
    let mut widths = Vec::new();
    for edit in [
        "model_set width 5",
        "model_set width 6.5",
        "model_set floors 4",
    ] {
        app.run_script_text(edit).unwrap();
        app.set_viewport_quality_mode(PathTraced).unwrap();
        assert_eq!(engine(&app).user_scene_label(), Some("Model"));
        let tris = &engine(&app).rt_scene.triangles;
        assert_eq!(tris.len(), app.dag().source_tri_count, "{edit}");
        let traced = traced_bounds(tris);
        assert_bounds(traced, preview_bounds(app.dag()));
        widths.push(traced.1[0] - traced.0[0]);
        app.step_and_render().unwrap();
        assert_eq!(spp(&app), 1, "{edit}");
        // Models are edited in Preview.
        app.set_viewport_quality_mode(Preview).unwrap();
    }
    assert!(widths[1] > widths[0] + 1., "{widths:?}");
}

#[test]
fn vertex_colors_reach_the_traced_surface() {
    let colors = [[0.9, 0.1, 0.2], [0.05, 0.6, 0.3]];
    let mut mesh = SourceMesh {
        positions: Vec::new(),
        normals: Vec::new(),
        colors: Vec::new(),
        indices: Vec::new(),
        is_foliage: false,
    };
    for (i, color) in colors.into_iter().enumerate() {
        let x = i as f32 * 3.;
        let base = mesh.positions.len() as u32;
        mesh.positions
            .extend([[x, 0., 0.], [x + 1., 0., 0.], [x, 1., 0.]]);
        mesh.normals.extend([[0., 0., 1.]; 3]);
        mesh.colors.extend([color; 3]);
        mesh.indices.push([base, base + 1, base + 2]);
    }
    let dag = ClusterDag::build(&mesh);
    let mut live = LiveViewportEngine::new(None).unwrap();
    live.show_user_scene(UserScene::from_dag("Mesh", &dag, 2).unwrap(), false)
        .unwrap();
    assert_eq!(live.rt_scene.triangles.len(), 2);
    for tri in &live.rt_scene.triangles {
        let material = &live.rt_scene.materials[tri.material_id as usize];
        let texel = live
            .rt_scene
            .texture_atlas
            .sample_rgba(material.albedo_tex, tri.uv0, 0.);
        let expected = colors[usize::from(tri.p0[0] >= 2.)];
        for k in 0..3 {
            let traced = material.base_color[k] * texel[k];
            assert!((traced - expected[k]).abs() < 1e-5, "{texel:?}");
        }
    }

    // The GPU shows the same colors: look straight at each face in the albedo view.
    let mut inspector = ViewportInspectorState {
        aov_mode: ViewportAovMode::Albedo,
        ..Default::default()
    };
    inspector.camera.yaw = 0.;
    inspector.camera.pitch = 0.;
    for (x, color) in [(0.3, colors[0]), (3.3, colors[1])] {
        inspector.camera.target = [x, 0.3, 0.];
        inspector.reset_accumulation();
        let (w, h, rgba) = live.render_step(&mut inspector, 96, 96).unwrap();
        let center = &rgba[((h / 2 * w + w / 2) * 4) as usize..][..3];
        for k in 0..3 {
            let srgb = 1.055 * color[k].powf(1. / 2.4) - 0.055;
            let shown = f32::from(center[k]) / 255.;
            assert!((shown - srgb).abs() < 0.01, "{center:?} is not {color:?}");
        }
    }
}

#[test]
fn instances_keep_their_placement_and_are_picked_separately() {
    let mesh = SourceMesh::icosphere(1, 0.5);
    let per_copy = mesh.indices.len();
    let mut scene = DagScene::new();
    let id = scene.add_mesh("ball", ClusterDag::build(&mesh));
    let mut placed = Vec::new();
    for (i, (offset, yaw, scale)) in [([-4., 1., 0.], 0.7, 1.), ([5., 0., 2.], -2.1, 2.)]
        .into_iter()
        .enumerate()
    {
        scene
            .add_instance_trs(i as u64, id, offset, yaw, scale, [1.; 3])
            .unwrap();
        let m = scene.instances[i].model_matrix;
        placed.extend(mesh.positions.iter().map(|p| -> [f32; 3] {
            std::array::from_fn(|k| m[0][k] * p[0] + m[1][k] * p[1] + m[2][k] * p[2] + m[3][k])
        }));
    }
    let mut app = studio();
    app.load_instanced_scene_to_visbuffer(scene);
    app.set_viewport_quality_mode(PathTraced).unwrap();
    let live = engine(&app);
    assert_eq!(live.rt_scene.triangles.len(), per_copy * 2);
    assert_bounds(traced_bounds(&live.rt_scene.triangles), bounds(placed));
    let ids: Vec<_> = live
        .scene_objects
        .iter()
        .map(|o| o.transform.object_id)
        .collect();
    assert_eq!(ids, [USER_OBJECT_ID_BASE, USER_OBJECT_ID_BASE + 1]);
}

#[test]
fn scene_edits_restart_accumulation_and_idle_frames_do_not() {
    let mut app = studio();
    load_obj(&mut app, BOX_OBJ);
    app.set_viewport_quality_mode(PathTraced).unwrap();
    for expected in 1..=3 {
        app.step_and_render().unwrap();
        assert_eq!(spp(&app), expected);
    }
    let box_pixels = viewport_pixels(&app);

    // Loading while path tracing replaces the scene on the next frame.
    load_obj(&mut app, TETRA_OBJ);
    app.step_and_render().unwrap();
    assert_eq!(app.viewport_inspector.quality_mode, PathTraced);
    assert_eq!(spp(&app), 1);
    assert_eq!(engine(&app).rt_scene.triangles.len(), 4);
    assert_bounds(
        traced_bounds(&engine(&app).rt_scene.triangles),
        ([0.; 3], [1.; 3]),
    );
    assert_ne!(viewport_pixels(&app), box_pixels);
    app.step_and_render().unwrap();
    assert_eq!(spp(&app), 2);

    // A new hero pose is an edit too. It keeps what the user did in the viewport.
    app.load_hero_mesh_to_visbuffer().unwrap();
    app.step_and_render().unwrap();
    assert!(
        app.transform_selected_object([0.5, 0., 0.], [0.; 3], [0.; 3])
            .unwrap()
    );
    app.set_selected_material_properties(None, Some(0.2), None, None)
        .unwrap();
    app.step_and_render().unwrap();
    app.step_and_render().unwrap();
    assert_eq!(spp(&app), 2);
    let camera = app.viewport_inspector.camera.target;
    let unmoved = preview_bounds(app.dag());
    assert_bounds(
        traced_bounds(&engine(&app).rt_scene.triangles),
        moved_x(unmoved, 0.5),
    );
    app.hero_anim_phase = 1.2;
    app.load_hero_mesh_to_visbuffer().unwrap();
    app.step_and_render().unwrap();
    assert_eq!(spp(&app), 1);
    let live = engine(&app);
    let posed = preview_bounds(app.dag());
    assert_ne!(posed, unmoved);
    assert_bounds(traced_bounds(&live.rt_scene.triangles), moved_x(posed, 0.5));
    assert_eq!(live.rt_scene.materials[0].roughness, 0.2);
    assert_eq!(app.viewport_inspector.camera.target, camera);
}

#[test]
fn oversized_scenes_report_the_limit_and_leave_preview_running() {
    let (scene, total) = oversized_scene();
    let mut app = studio();
    app.load_instanced_scene_to_visbuffer(scene.clone());
    let error = app.set_viewport_quality_mode(PathTraced).unwrap_err();
    let counts = format!("Too large to path trace: {total} triangles");
    assert!(error.starts_with(&counts), "{error}");
    assert!(error.contains(&MAX_USER_TRIANGLES.to_string()), "{error}");
    assert_eq!(app.viewport_inspector.quality_mode, Preview);
    app.step_and_render().unwrap();

    // Loaded while already path tracing: the frame loop must survive.
    load_obj(&mut app, BOX_OBJ);
    app.set_viewport_quality_mode(PathTraced).unwrap();
    app.step_and_render().unwrap();
    app.load_instanced_scene_to_visbuffer(scene);
    app.step_and_render().unwrap();
    assert_eq!(app.viewport_inspector.quality_mode, Preview);
    assert!(app.mode_status.starts_with(&counts), "{}", app.mode_status);

    // A scene that fits works again.
    load_obj(&mut app, TETRA_OBJ);
    app.set_viewport_quality_mode(PathTraced).unwrap();
    app.step_and_render().unwrap();
    assert_eq!(engine(&app).rt_scene.triangles.len(), 4);
}

#[test]
fn size_limit_is_exact_and_empty_meshes_are_refused() {
    let mesh = SourceMesh::icosphere(1, 1.);
    let count = mesh.indices.len();
    let dag = ClusterDag::build(&mesh);
    let scene = UserScene::from_dag("Mesh", &dag, count).unwrap();
    assert_eq!(scene.triangle_count, count);
    assert!(UserScene::from_dag("Mesh", &dag, count - 1).is_err());

    let empty = ClusterDag::build(&SourceMesh {
        positions: Vec::new(),
        normals: Vec::new(),
        colors: Vec::new(),
        indices: Vec::new(),
        is_foliage: false,
    });
    let error = UserScene::from_dag("Mesh", &empty, count).unwrap_err();
    assert!(error.contains("empty"), "{error}");
    assert!(UserScene::from_instances("Scene", &DagScene::new(), count).is_err());
}

#[test]
fn empty_project_shows_the_showcase_and_gets_it_back_with_its_edits() {
    let mut app = studio();
    app.set_viewport_quality_mode(PathTraced).unwrap();
    assert_eq!(names(&app), SHOWCASE_NAMES);
    assert_eq!(engine(&app).user_scene_label(), None);
    assert_eq!(app.viewport_inspector.selected_object_id, Some(2));
    app.set_selected_material_properties(None, Some(0.61), None, None)
        .unwrap();
    app.step_and_render().unwrap();
    let showcase_tris = engine(&app).rt_scene.triangles.len();

    load_obj(&mut app, BOX_OBJ);
    app.step_and_render().unwrap();
    assert_eq!(names(&app), ["Mesh"]);
    assert_eq!(
        app.viewport_inspector.selected_object_id,
        Some(USER_OBJECT_ID_BASE)
    );
    // A watched texture belongs to the showcase floor, not to the mesh colors.
    let palette = engine(&app).rt_scene.texture_atlas.desc(0).copied();
    app.live_viewport
        .as_mut()
        .unwrap()
        .reload_albedo_texture_rgba8(2, 2, &[90; 16])
        .unwrap();
    assert_eq!(
        engine(&app).rt_scene.texture_atlas.desc(0).copied(),
        palette
    );

    app.restore_terrain_to_visbuffer();
    app.step_and_render().unwrap();
    assert_eq!(app.viewport_inspector.quality_mode, PathTraced);
    assert_eq!(spp(&app), 1);
    assert_eq!(names(&app), SHOWCASE_NAMES);
    let live = engine(&app);
    assert_eq!(live.rt_scene.triangles.len(), showcase_tris);
    assert_eq!(live.rt_scene.materials[1].roughness, 0.61);
    let floor = live.rt_scene.texture_atlas.desc(live.albedo_tex_id);
    assert_eq!(floor.unwrap().width, 2);
    assert_eq!(app.viewport_inspector.selected_object_id, Some(2));
    assert_eq!(app.viewport_inspector.camera.target, [0., 0.9, 0.]);
}

#[test]
fn cpu_preview_session_refuses_without_opening_a_gpu() {
    let mut app = DesktopStudioApp::new_cpu_preview();
    load_obj(&mut app, TETRA_OBJ);
    let error = app.set_viewport_quality_mode(PathTraced).unwrap_err();
    assert!(error.contains("needs the GPU viewport"), "{error}");
    assert_eq!(app.viewport_inspector.quality_mode, Preview);
    assert!(app.live_viewport.is_none());
}
