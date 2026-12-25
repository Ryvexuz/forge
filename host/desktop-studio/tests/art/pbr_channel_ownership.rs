//! Exercise native painted maps and the publication check through the Studio host.
use crate::scratch;

use desktop_studio::{
    DesktopStudioApp as App,
    image_import::default_decode_limits,
    modes_ui::ModeUiAction as Action,
    studio_shell::{ImageDocument, StudioId},
};
use foundation::json::{JsonValue, parse_json};
use mediaio::png::decode_png;
use raster::{
    layer::BlendMode,
    paint::{BrushOptions, StylusDab},
};
use std::{
    fs,
    path::PathBuf,
    time::{Duration, Instant},
};

struct Project(PathBuf);

impl Project {
    fn new() -> Self {
        Self(scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "pbr-ownership",
        ))
    }

    fn app(&self) -> App {
        let mut app = App::new_cpu_preview();
        app.select_studio(StudioId::ImageTexture);
        let mut doc = ImageDocument::with_background_srgb(16, 8, [44, 122, 205, 133]).unwrap();
        for (name, rgba, opacity) in [
            ("Roughness_detail", [210, 210, 210, 128], 0.5),
            ("RoughnessHints", [75, 75, 75, 255], 1.0),
            ("AO", [192, 192, 192, 255], 1.0),
            ("displacement.ridge", [255; 4], 1.0),
            ("Normal: stamp", [255, 128, 128, 255], 1.0),
            ("Metallic-hidden", [0, 0, 0, 255], 1.0),
        ] {
            let index = doc.add_layer(name, BlendMode::Normal, opacity).unwrap();
            doc.fill_layer_srgb(index, rgba).unwrap();
        }
        doc.set_layer_mask_rect(1, 0, 0, 8, 8, 1.0, 0.0).unwrap();
        doc.set_layer_mask_rect(4, 0, 0, 1, 1, 1.0, 0.0).unwrap();
        doc.set_layer_mask_rect(5, 8, 3, 1, 1, 1.0, 0.0).unwrap();
        doc.set_layer_visible(6, false).unwrap();
        app.workspace.interactive.image_doc = Some(doc);
        app.save_project_as(&self.0.join("demo.bssession")).unwrap();
        app
    }

    fn output(&self, name: &str) -> PathBuf {
        self.0.join("demo_artifacts/live/image").join(name)
    }

    fn check_maps(&self, name: &str) -> [Vec<u8>; 3] {
        let dir = self.output(name);
        let json = parse_json(&fs::read_to_string(dir.join("material_set.json")).unwrap()).unwrap();
        let layers = json.get("layers").and_then(JsonValue::as_array).unwrap();
        let channels: Vec<_> = layers
            .iter()
            .map(|l| l.get("channel").and_then(JsonValue::as_str).unwrap())
            .collect();
        assert_eq!(
            channels,
            [
                "albedo",
                "roughness",
                "metallic",
                "occlusion",
                "height",
                "normal",
                "metallic"
            ]
        );
        let maps = json.get("maps").unwrap();
        let result = ["albedo", "normal", "orm"].map(|kind| {
            let expected_space = if kind == "albedo" { "srgb" } else { "linear" };
            assert_eq!(
                maps.get(kind)
                    .unwrap()
                    .get("color_space")
                    .and_then(JsonValue::as_str),
                Some(expected_space)
            );
            // Read through the media decoder independently of the baking path.
            let raw = fs::read(dir.join(format!("{kind}.png"))).unwrap();
            let img = decode_png(&raw, &default_decode_limits()).unwrap();
            assert_eq!((img.width, img.height, img.channels), (16, 8, 4));
            assert_eq!(img.data.len(), 16 * 8 * 4);
            img.data
        });
        let [albedo, normal, orm] = &result;
        for y in 0..8 {
            for x in 0..16 {
                let i = (16 * y + x) * 4;
                assert_eq!(&albedo[i..i + 4], &[44, 122, 205, 133], "albedo {x},{y}");
                // Default 0.55, covered on the left by 210 with opacity 1/2 and alpha 128/255.
                let rough = if x < 8 { 158 } else { 140 };
                assert_eq!(&orm[i..i + 4], &[192, rough, 75, 255], "orm {x},{y}");
                // The isolated top-left height sample wraps on both axes.
                let expected = match (x, y) {
                    (1, 0) => [218, 128, 218, 255],
                    (15, 0) => [37, 128, 218, 255],
                    (0, 1) => [128, 37, 218, 255],
                    (0, 7) => [128, 218, 218, 255],
                    (8, 3) => [255, 128, 128, 255],
                    _ => [128, 128, 255, 255],
                };
                assert_eq!(&normal[i..i + 4], &expected, "normal {x},{y}");
            }
        }
        result
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn bake(app: &mut App, name: &str) -> String {
    let line = format!("image_live_pbr {name} 0=albedo 2=metallic");
    let out = app.run_script_text(&line).unwrap();
    assert_eq!(out.queries.len(), 1);
    out.queries[0].1.clone()
}

#[test]
fn report_distinguishes_painted_data_from_color_and_per_run_overrides() {
    let project = Project::new();
    let mut app = project.app();
    let first = bake(&mut app, "custom");
    for field in [
        "source=native-layers",
        "0:explicit:albedo:srgb:unmasked:visible:coverage=0.521569",
        "1:inferred:roughness:linear:masked:visible:coverage=0.125490",
        "2:explicit:metallic:linear:unmasked:visible:coverage=1.000000",
        "3:inferred:occlusion:linear:unmasked:visible:coverage=1.000000",
        "4:inferred:height:linear:masked:visible:coverage=0.007812",
        "5:inferred:normal:linear:masked:visible:coverage=0.007812",
        "6:inferred:metallic:linear:unmasked:hidden:coverage=0.000000",
    ] {
        assert!(first.contains(field), "missing {field} in {first}");
    }
    let regular = app.run_script_text("image_live_pbr regular").unwrap();
    let reply = &regular.queries[0].1;
    assert!(reply.contains("2:default:material:srgb"), "{reply}");
    assert!(!reply.contains("explicit"), "{reply}");
    // A fresh host reads the saved layers and can repeat the same command
    // without leaking the intervening run's binding choices.
    let mut cold = App::new_cpu_preview();
    cold.open_project(&project.0.join("demo.bssession"))
        .unwrap();
    let again = bake(&mut cold, "another");
    let bindings = |s: &str| {
        s.split_once(";bindings=")
            .unwrap()
            .1
            .split(';')
            .next()
            .unwrap()
            .to_owned()
    };
    assert_eq!(bindings(&again), bindings(&first));
    assert_eq!(project.check_maps("another"), project.check_maps("custom"));
}

#[test]
fn a_project_without_layers_still_bakes_the_habit_canvas() {
    let project = Project::new();
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::ImageTexture);
    assert!(app.workspace.interactive.editable_image_doc().is_none());
    app.save_project_as(&project.0.join("demo.bssession"))
        .unwrap();
    let out = app.run_script_text("image_live_pbr plain").unwrap();
    let reply = &out.queries[0].1;
    assert!(
        reply.contains("size=64x64;layers=1;maps=3;source=habit-canvas"),
        "{reply}"
    );
    let raw = fs::read(project.output("plain").join("albedo.png")).unwrap();
    let png = decode_png(&raw, &default_decode_limits()).unwrap();
    assert_eq!(
        png.data,
        app.workspace.interactive.paint.pixels.as_flattened()
    );
}

#[test]
fn masked_native_maps_survive_undo_and_hiding_the_layer_view() {
    let project = Project::new();
    let mut app = project.app();
    bake(&mut app, "original");
    let expected = project.check_maps("original");
    let doc = app.workspace.interactive.image_doc.as_mut().unwrap();
    doc.paint_stylus_stroke(
        2,
        &[
            StylusDab::new([3.0, 3.0], 1.0, 0.0, 0.0, 0.0),
            StylusDab::new([10.0, 4.0], 1.0, 0.0, 0.0, 0.0),
        ],
        [240, 240, 240, 255],
        BrushOptions {
            size_scale: 0.4,
            hardness: 1.0,
            opacity_scale: 1.0,
            stabilize: false,
        },
    )
    .unwrap();
    bake(&mut app, "changed");
    let changed = fs::read(project.output("changed").join("orm.png")).unwrap();
    assert_ne!(
        decode_png(&changed, &default_decode_limits()).unwrap().data,
        expected[2]
    );
    app.execute_mode_ui_action(Action::ImageUndo).unwrap();
    bake(&mut app, "restored");
    assert_eq!(project.check_maps("restored"), expected);
    app.execute_mode_ui_action(Action::ImageToggleLayerMode)
        .unwrap();
    assert!(!app.workspace.interactive.image_doc_active());
    bake(&mut app, "hidden");
    assert_eq!(project.check_maps("hidden"), expected);
}

fn start_and_wait(app: &mut App) {
    app.execute_mode_ui_action(Action::RunOnDocument).unwrap();
    let status = &app.mode_status;
    assert!(status.starts_with("Started live run "), "{status}");
    let job = status
        .rsplit_once('#')
        .unwrap()
        .1
        .trim_end_matches(')')
        .parse()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    while !app.bg_pool.job_info(job).unwrap().completed {
        assert!(Instant::now() < deadline, "no PBR result from job {job}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn a_view_switch_does_not_invalidate_a_finished_layer_bake() {
    let project = Project::new();
    let mut app = project.app();
    start_and_wait(&mut app);
    app.execute_mode_ui_action(Action::ImageToggleLayerMode)
        .unwrap();
    app.step_and_render().unwrap();
    assert!(
        app.mode_status.starts_with("Live PBR material"),
        "{}",
        app.mode_status
    );
    let raw = fs::read(project.output("paint").join("albedo.png")).unwrap();
    let png = decode_png(&raw, &default_decode_limits()).unwrap();
    assert_eq!((png.width, png.height), (16, 8));
}

#[test]
fn editing_a_hidden_source_discards_the_finished_bake_without_publishing() {
    let project = Project::new();
    let mut app = project.app();
    app.execute_mode_ui_action(Action::ImageToggleLayerMode)
        .unwrap();
    start_and_wait(&mut app);
    app.workspace
        .interactive
        .inactive_image_doc
        .as_mut()
        .unwrap()
        .set_layer_visible(4, false)
        .unwrap();
    app.step_and_render().unwrap();
    assert!(
        app.mode_status.contains("source changed"),
        "{}",
        app.mode_status
    );
    assert!(!project.output("paint").exists());
    assert!(app.artifact_index().unwrap().is_empty());
}
