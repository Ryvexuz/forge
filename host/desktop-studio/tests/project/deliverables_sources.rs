//! The seven-studio sample is one publication with twelve specific sources.
use crate::scratch;

use desktop_studio::{DesktopStudioApp, eda_board_doc::EdaBoardDocument, studio_shell::StudioId};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

const BIN: &str = env!("CARGO_BIN_EXE_broadsword-studio");

struct Folder(PathBuf);
impl Folder {
    fn new() -> Self {
        Self(scratch::create_dir(std::env::temp_dir(), "sample-bundle"))
    }
    fn export(&self, project: Option<&Path>) -> Output {
        let mut cmd = Command::new(BIN);
        cmd.current_dir(&self.0)
            .args(["--export-deliverables", "sample set"]);
        if let Some(path) = project {
            cmd.arg("--session").arg(path);
        }
        cmd.output().unwrap()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn describe_sources(text: &str) {
    for label in [
        "sample bundle",
        "generated hero",
        "paint canvas",
        "CAD preset",
        "four-beat pattern",
        "clip list",
        "30-frame",
        "grid board",
        "Geo preset",
    ] {
        assert!(text.contains(label), "missing {label} in {text}");
    }
}

#[test]
fn command_help_names_the_actual_sample_inputs() {
    let output = Command::new(BIN).arg("--help").output().unwrap();
    assert!(output.status.success());
    describe_sources(&String::from_utf8(output.stdout).unwrap());
}

#[test]
fn editor_source_in_the_final_sample_directory_cannot_be_replaced_by_the_private_reel() {
    let root = Folder::new();
    let out = root.0.join("sample set");
    let media = out.join("4.6-media");
    fs::create_dir_all(&media).unwrap();
    let reel = media.join("reel_master.mp4");
    let clip: &[u8] =
        include_bytes!("../../../../platform/mediaio/tests/fixtures/codec/pattern_256x256_4f.mp4");
    fs::write(&reel, clip).unwrap();
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.bind_media_clip(1, &reel).unwrap();
    let project = root.0.join("scene.bssession");
    app.save_project_as(&project).unwrap();
    drop(app);
    let saved = fs::read(&project).unwrap();
    let result = root.export(Some(&project));
    assert!(fs::read(&reel).unwrap() == clip);
    assert!(!result.status.success());
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(
        error.contains("bound footage") && error.contains("reel_master.mp4"),
        "{error}"
    );
    assert_eq!(fs::read_dir(&out).unwrap().count(), 1);
    assert_eq!(fs::read_dir(&media).unwrap().count(), 1);
    assert!(fs::read(&project).unwrap() == saved);

    // A sample records the viewport and the pattern. An unrelated offline
    // clip does not prevent exporting that sample to another directory.
    let retained = root.0.join("original");
    fs::rename(&out, &retained).unwrap();
    let separate = root.0.join("other");
    let result = Command::new(BIN)
        .current_dir(&root.0)
        .arg("--session")
        .arg(&project)
        .arg("--export-deliverables")
        .arg(&separate)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(
        &fs::read(separate.join("4.6-media/reel_master.mp4")).unwrap()[4..8],
        b"ftyp"
    );
    assert!(fs::read(retained.join("4.6-media/reel_master.mp4")).unwrap() == clip);
    assert!(!out.exists());
    assert!(fs::read(&project).unwrap() == saved);
}

#[test]
fn editor_source_session_keeps_its_name_at_the_end_of_a_sample_publication() {
    let root = Folder::new();
    let out = root.0.join("sample set");
    let project = out.join("4.11-geo/geo_terrain.bslevel");
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.save_project_as(&project).unwrap();
    drop(app);
    let saved = fs::read(&project).unwrap();
    let result = root.export(Some(&project));
    assert!(fs::read(&project).unwrap() == saved);
    assert!(!result.status.success());
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(
        error.contains("open project") && error.contains("geo_terrain.bslevel"),
        "{error}"
    );
    assert_eq!(fs::read_dir(&out).unwrap().count(), 1);
    assert_eq!(fs::read_dir(out.join("4.11-geo")).unwrap().count(), 1);
    DesktopStudioApp::new_cpu_preview()
        .open_project(&project)
        .unwrap();
}

#[test]
fn a_conflict_at_the_final_terrain_file_changes_none_of_the_earlier_members() {
    let root = Folder::new();
    let out = root.0.join("sample set");
    let blocked = out.join("4.11-geo/geo_terrain.bslevel");
    fs::create_dir_all(&blocked).unwrap();
    fs::write(blocked.join("owner"), b"not a level").unwrap();
    fs::create_dir_all(out.join("4.4-image")).unwrap();
    let png = out.join("4.4-image/hero_albedo.png");
    fs::write(&png, b"old image").unwrap();
    fs::write(out.join("notes"), b"unrelated").unwrap();
    let result = root.export(None);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("export-deliverables failed"));
    assert!(!String::from_utf8_lossy(&result.stdout).contains("deliverables:"));
    assert!(fs::read(&png).unwrap() == b"old image");
    assert_eq!(fs::read_dir(&out).unwrap().count(), 3);
    assert_eq!(fs::read_dir(out.join("4.11-geo")).unwrap().count(), 1);
    assert_eq!(fs::read(blocked.join("owner")).unwrap(), b"not a level");
    assert_eq!(fs::read(out.join("notes")).unwrap(), b"unrelated");
}

#[test]
fn session_bundle_renders_the_pattern_grid_and_generated_hero_beside_custom_documents() {
    let root = Folder::new();
    let out = root.0.join("sample set");
    fs::create_dir_all(out.join("4.4-image")).unwrap();
    fs::write(out.join("4.4-image/hero_albedo.png"), b"earlier").unwrap();
    fs::write(out.join("notes"), b"unrelated").unwrap();
    let mesh = root.0.join("single triangle.glb");
    let bytes = live_link::export_glb_bytes(
        "external_triangle",
        &[[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]],
        &[[0., 0., 1.]; 3],
        &[[0.2, 0.3, 0.4]; 3],
        &[[0, 1, 2]],
    )
    .unwrap();
    fs::write(&mesh, &bytes).unwrap();
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.load_glb_from_path(&mesh).unwrap();
    app.select_studio(StudioId::Audio);
    let ws = app.open_daw_workspace().unwrap();
    ws.set_bpm(151.).unwrap();
    ws.record_audio_take(
        "custom_take",
        timeline::time::Time(0),
        &[[1024, -512]; 4800],
    )
    .unwrap();
    app.workspace.interactive.audio.bpm = 100.;
    let mut board = EdaBoardDocument::reference_regulator_sensor_board().unwrap();
    assert!(board.validate_for_fab().is_err());
    app.set_eda_board_doc(Some(board));
    app.workspace.interactive.media.clips[0].name = "custom_clip".into();
    app.workspace.interactive.geo.preset_idx = 1;
    let geo = app.workspace.interactive.geo.preset_name().to_string();
    let layers = app.workspace.interactive.ensure_image_doc(64, 64).unwrap();
    layers.fill_layer_srgb(0, [42, 63, 147, 255]).unwrap();
    let expected = layers.composite_rgba8().unwrap();
    assert!(expected != app.workspace.interactive.paint.pixels.as_flattened());
    let path = root.0.join("authored.bssession");
    app.save_project_as(&path).unwrap();
    let saved = fs::read(&path).unwrap();
    let data = desktop_studio::StudioSessionData::load_from_path(&path).unwrap();
    for key in [
        "imported_mesh",
        "audio_daw",
        desktop_studio::project_docs::eda_board::DOC_KEY,
    ] {
        assert!(data.studio_doc(key).is_some(), "{key}");
    }
    drop(app);
    let output = root.export(Some(&path));
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = String::from_utf8(output.stdout).unwrap();
    assert!(fs::read(&path).unwrap() == saved);
    assert_eq!(fs::read(out.join("notes")).unwrap(), b"unrelated");
    assert_eq!(fs::read_dir(&out).unwrap().count(), 8);
    let count = fs::read_dir(&out)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.is_dir())
        .map(|p| fs::read_dir(p).unwrap().count())
        .sum::<usize>();
    assert_eq!(count, 12);
    let glb = fs::read(out.join("4.3-dcc/hero_character.glb")).unwrap();
    let hero = live_link::import_glb_mesh_bytes(&glb).unwrap();
    assert!(hero.indices.len() > 1);
    assert_ne!(hero.name, "external_triangle");
    let png = fs::read(out.join("4.4-image/hero_albedo.png")).unwrap();
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert!(glb.windows(png.len()).any(|s| s == png));
    let decoded =
        mediaio::png::decode_png_raw(&png, &mediaio::limits::DecodeLimits::standard_4k()).unwrap();
    assert_eq!((decoded.width, decoded.height), (64, 64));
    assert!(
        decoded.data == expected,
        "the saved active image layers must supply both outputs"
    );
    let wav = fs::read(out.join("4.7-audio/track_01_master.wav")).unwrap();
    let (rate, pcm) = daw::decode_pcm16_wav(&wav).unwrap();
    assert_eq!(rate, 22050);
    assert_eq!(pcm.len(), rate as usize * 4 * 60 / 100);
    assert!(pcm.iter().any(|f| *f != [0, 0]));
    eda_pcb::parse_gerber_rs274x(&fs::read_to_string(out.join("4.10-eda/ctrl_board.gbr")).unwrap())
        .unwrap();
    eda_pcb::parse_excellon(&fs::read_to_string(out.join("4.10-eda/ctrl_board.drl")).unwrap())
        .unwrap();
    assert!(
        fs::read_to_string(out.join("4.6-media/master.edl"))
            .unwrap()
            .contains("custom_clip")
    );
    let level = live_link::PlayableLevel::load_from_path(&out.join("4.11-geo/geo_terrain.bslevel"))
        .unwrap();
    assert_eq!(level.name, geo);
    assert!(level.heightfield.is_some());
    describe_sources(&report);
    assert!(
        report.contains("100 BPM") && report.contains(&geo),
        "{report}"
    );
}
