//! Generated RGBA8 texels have straight alpha. Paint coverage is independent
//! of both the texel alpha and the opacity required of brush controls.
use crate::scratch;
use foundation::path::Canonical as _;

use std::{fs, path::PathBuf};

use agent_api::asset_gen::{AssetGenArtifactKind as Kind, AssetGenJobId};
use desktop_studio::{
    DesktopStudioApp as App, StudioSessionData,
    asset_gen::{MaterialTextureSlot, SavedArtifactRef, StudioImportTarget},
    modes_ui::ModeUiAction,
    studio_shell::StudioId,
    win32_host::HostEvent,
};
use foundation::sha256::sha256_hex;
use mediaio::png::{PngColorType, encode_png_raw};

const HERO: &str = "textures://hero/painted_albedo.png";
const ASSIGN: &str = "graph_new
graph_add image.gradient 0 0
graph_add image.solid 0 40 0.2
graph_add image.blend 80 20 0.5
graph_connect 0 2 a
graph_connect 1 2 b
graph_assign 2 1";

struct Site(PathBuf);

impl Drop for Site {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Site {
    fn new() -> Self {
        let dir = scratch::create_dir(foundation::native::resolve_scratch_dir(None), "pixel-alpha");
        fs::create_dir(dir.join("producer")).unwrap();
        Self(dir.canonical().unwrap())
    }

    fn app(&self) -> App {
        let mut app = App::new_cpu_preview();
        app.paused = true;
        app.select_studio(StudioId::ImageTexture);
        app.run_script_text(&format!("graph_library_dir \"{}\"", self.0.display()))
            .unwrap();
        app.asset_gen_mut()
            .set_staging_dir(Some(self.0.join("asset_gen")));
        app
    }

    fn apply_png(&self, app: &mut App, pixels: &[[u8; 4]]) {
        let bytes = encode_png_raw(64, 64, 8, &PngColorType::Rgba, pixels.as_flattened()).unwrap();
        let producer = self.0.join("producer");
        let path = producer.join("rgba");
        fs::write(&path, &bytes).unwrap();
        let source = SavedArtifactRef {
            id: "rgba".into(),
            kind: Kind::ImagePng,
            mime_type: "image/png".into(),
            filename: "rgba.png".into(),
            sha256_hex: sha256_hex(&bytes),
            saved_path: path,
            width: Some(64),
            height: Some(64),
        };
        let import = app
            .asset_gen_mut()
            .import_saved_artifact(
                &AssetGenJobId::from("alpha"),
                &producer,
                &source,
                StudioImportTarget::MaterialTexture,
            )
            .unwrap();
        app.apply_generated_texture(&import.asset_uri, MaterialTextureSlot::BaseColor)
            .unwrap();
        let record = app
            .workspace
            .context
            .doc
            .db
            .get_by_uri(&import.asset_uri)
            .unwrap();
        assert_eq!(record.payload.as_slice(), pixels.as_flattened());
    }
}

fn pixels(app: &App) -> &[[u8; 4]] {
    &app.workspace.interactive.paint.pixels
}

fn assert_layer(app: &App, expected: &[[u8; 4]], mask: impl IntoIterator<Item = usize>) {
    let source = app.workspace.context.doc.db.get_by_uri(HERO).unwrap();
    assert_eq!(pixels(app).len(), 4096);
    assert_eq!(pixels(app), expected);
    assert_eq!(source.payload.as_slice(), expected.as_flattened());
    let text = app.capture_project().unwrap().to_text();
    let mut saved = text
        .lines()
        .find_map(|line| line.strip_prefix("paint="))
        .unwrap();
    for index in mask {
        let (entry, rest) = saved.split_at(12);
        assert_eq!(usize::from_str_radix(&entry[..4], 16).unwrap(), index);
        assert_eq!(
            u32::from_str_radix(&entry[4..], 16).unwrap().to_be_bytes(),
            expected[index]
        );
        saved = rest;
    }
    assert!(saved.is_empty(), "unexpected covered texels");
}

#[test]
fn generated_rgba_keeps_all_alpha_values_and_coverage_through_rebase_and_second_stroke() {
    let site = Site::new();
    let path = site.0.join("painted.bssession");
    let mut app = site.app();
    app.run_script_text(ASSIGN).unwrap();
    let base = pixels(&app).to_vec();
    let mut generated: Vec<_> = (0..4096)
        .map(|i| [159, (i / 64) as u8, (i % 64) as u8, i as u8])
        .collect();
    // Matching the current graph is not grounds to discard an authored override.
    generated[4095] = base[4095];
    site.apply_png(&mut app, &generated);
    assert_layer(&app, &generated, 0..4096);
    let original = app
        .workspace
        .context
        .doc
        .db
        .get_by_uri(HERO)
        .unwrap()
        .clone();
    app.save_session_to_path(&path).unwrap();
    drop(app);

    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains("BSSESSION 3\n"));
    assert_eq!(
        StudioSessionData::from_text_in(&text, &site.0)
            .unwrap()
            .to_text(),
        text
    );
    let mut app = App::new_cpu_preview();
    app.open_project(&path).unwrap();
    assert_eq!(
        app.workspace.context.doc.db.get_by_uri(HERO),
        Some(&original)
    );
    assert_layer(&app, &generated, 0..4096);

    app.execute_mode_ui_action(ModeUiAction::ImageUndo).unwrap();
    assert_layer(&app, &base, []);
    app.run_script_text("graph_set 1 value 0.9").unwrap();
    assert_ne!(pixels(&app)[4095], generated[4095]);
    app.execute_mode_ui_action(ModeUiAction::ImageRedo).unwrap();
    assert_layer(&app, &generated, 0..4096);
    app.run_script_text("graph_set 1 value 0.6").unwrap();
    assert_layer(&app, &generated, 0..4096);

    let brush = app.workspace.interactive.paint.brush_color;
    let strokes = app.workspace.interactive.paint.stroke_count;
    app.execute_mode_ui_action(ModeUiAction::ImagePaintStart { u: 0.0, v: 0.0 })
        .unwrap();
    app.handle_event(HostEvent::ViewportPointerUp).unwrap();
    let edited = pixels(&app).to_vec();
    assert_eq!(edited[0], brush);
    assert_eq!(edited[0][3], 255);
    assert_eq!(app.workspace.interactive.paint.stroke_count, strokes + 1);
    // The far half includes all 256 alpha values, including hidden RGB.
    assert_eq!(edited[2048..], generated[2048..]);
    assert_layer(&app, &edited, 0..4096);
    app.execute_mode_ui_action(ModeUiAction::ImageUndo).unwrap();
    assert_layer(&app, &generated, 0..4096);
    app.execute_mode_ui_action(ModeUiAction::ImageRedo).unwrap();
    assert_layer(&app, &edited, 0..4096);
    let second = site.0.join("second.bssession");
    app.save_session_to_path(&second).unwrap();
    drop(app);
    let mut second_app = App::new_cpu_preview();
    second_app.load_session_from_path(&second).unwrap();
    assert_layer(&second_app, &edited, 0..4096);
}

#[test]
fn sparse_generated_overrides_survive_legacy_load_and_first_graph_assignment() {
    let site = Site::new();
    let mut app = site.app();
    let mut generated = pixels(&app).to_vec();
    generated[0] = [1, 2, 3, 127];
    generated[4095] = [4, 5, 6, 0];
    site.apply_png(&mut app, &generated);
    let path = site.0.join("legacy.bssession");
    app.save_session_to_path(&path).unwrap();
    assert!(fs::read_to_string(&path).unwrap().contains("BSSESSION 2\n"));
    drop(app);
    let mut app = App::new_cpu_preview();
    app.load_session_from_path(&path).unwrap();
    assert_layer(&app, &generated, [0, 4095]);
    app.run_script_text(ASSIGN).unwrap();
    let before = pixels(&app)[1];
    app.run_script_text("graph_set 1 value 0.9").unwrap();
    assert_ne!(pixels(&app)[1], before);
    app.execute_mode_ui_action(ModeUiAction::ImageUndo).unwrap();
    let mut expected = pixels(&app).to_vec();
    assert_layer(&app, &expected, []);
    expected[0] = generated[0];
    expected[4095] = generated[4095];
    app.execute_mode_ui_action(ModeUiAction::ImageRedo).unwrap();
    assert_layer(&app, &expected, [0, 4095]);
}

fn sealed(body: &str) -> String {
    format!("{body}session_sha256={}\n", sha256_hex(body.as_bytes()))
}

#[test]
fn accepting_pixel_alpha_never_relaxes_controls_syntax_or_source_integrity() {
    let site = Site::new();
    let mut app = site.app();
    app.run_script_text(ASSIGN).unwrap();
    let text = app.capture_project().unwrap().to_text();
    let start = text.find("BSSESSION 3\n").unwrap();
    let (body, _) = text[start..].split_once("session_sha256=").unwrap();
    StudioSessionData::from_text_in(&sealed(body), &site.0).unwrap();
    let path = site.0.join("invalid.bssession");
    for (field, replacement, reason) in [
        ("brush=", "brush=11223300", "opaque"),
        ("brush=", "brush=1122337f", "opaque"),
        ("tint=", "tint=112233fe", "opaque"),
        ("brush=", "brush=001122", "invalid material RGBA"),
        ("brush=", "brush=zz2233ff", "invalid material RGBA"),
        (
            "brush=",
            "unknown=112233ff",
            "expected material field brush=",
        ),
        ("paint=", "paint=0000zz000000", "invalid material RGBA"),
        ("paint=", "paint=0000112233ff0000112233ff", "order or index"),
        ("paint=", "paint=1000112233ff", "order or index"),
        ("paint=", "paint=000011223300", "pinned revision"),
    ] {
        let line = body.lines().find(|line| line.starts_with(field)).unwrap();
        fs::write(&path, sealed(&body.replacen(line, replacement, 1))).unwrap();
        let err = app.load_session_from_path(&path).unwrap_err();
        assert!(err.contains(reason), "{replacement} failed with {err}");
        assert_eq!(app.capture_project().unwrap().to_text(), text);
    }
}
