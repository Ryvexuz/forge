//! Habit saves pin a runner texture. They need to survive a cold move
//! independently of the rest of the project and of the active material library.
use crate::scratch;
use asset_db::{AssetRevision, sha256_hex};
use desktop_studio::{
    DesktopStudioApp as App, StudioSessionData,
    habit_editor::{Action as H, Tool},
    modes_ui::ModeUiAction as UI,
};
use nodegraph::graph::NodeId;
use std::{
    fs,
    path::{Path, PathBuf},
};

const HERO: &str = "textures://hero/painted_albedo.png";
const ART_LIMIT: usize = 131_072;
// Existing stereo fixture, unmodified, from game-editor/tests/portable.rs.
const PCM: [i16; 6] = [250, -123, 32760, 42, -30456, 100];

struct Site(PathBuf);
impl Site {
    fn new() -> Self {
        Self(scratch::create_dir(
            env!("CARGO_TARGET_TMPDIR"),
            "habit-art",
        ))
    }
    fn sub(&self, name: &str) -> PathBuf {
        let dir = self.0.join(name);
        fs::create_dir(&dir).unwrap();
        dir
    }
}
impl Drop for Site {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn act(app: &mut App, action: H) {
    app.execute_mode_ui_action(UI::Habit(action))
        .unwrap_or_else(|err| panic!("{action:?} failed {err}"));
}
fn painted() -> App {
    let mut app = App::new_cpu_preview();
    app.execute_mode_ui_action(UI::ImageApplyProcGraph).unwrap();
    app
}

fn linked(dir: &Path) -> App {
    let mut author = App::new_cpu_preview();
    author.set_material_library_dir(dir);
    author
        .run_script_text(
            "graph_new
        graph_add image.solid 0 0 0.25
        graph_add image.invert 200 0
        graph_connect 0 1 a",
        )
        .unwrap();
    author
        .save_linked_material_slot(3, &[NodeId(0), NodeId(1)])
        .unwrap();
    let mut app = App::new_cpu_preview();
    app.set_material_library_dir(dir);
    app.run_script_text(
        "graph_new
        graph_add image.solid 0 0 0.1
        graph_add image.blend 400 0 1.0
        graph_connect 0 1 a",
    )
    .unwrap();
    let slot = app.insert_linked_material_slot(3, None).unwrap();
    let queried = app
        .run_script_text(&format!("graph_ports {}", slot.0))
        .unwrap();
    let (_, output) = queried.queries[0].1.split_once(";out=").unwrap();
    app.run_script_text(&format!(
        "graph_connect {} {output} 1 b\ngraph_assign 1 0",
        slot.0
    ))
    .unwrap();
    assert!(
        app.capture_project()
            .unwrap()
            .to_text()
            .contains("asset/material-03.bsg")
    );
    app
}

fn source(app: &App) -> (AssetRevision, Vec<u8>) {
    let db = &app.workspace.context.doc.db;
    let texture = db.get_by_uri(HERO).unwrap();
    (
        db.source_revision(texture.id).unwrap(),
        texture.payload.as_ref().clone(),
    )
}
fn trail(app: &mut App, root: &Path) {
    app.open_trail_folder(root).unwrap();
    for op in [H::Place(0, 10), H::Select(Tool::Crystal), H::Place(0, 0)] {
        act(app, op);
    }
}
fn finish(app: &mut App) {
    act(app, H::Play);
    for _ in 0..5 {
        act(app, H::Move(1, 0));
    }
    assert_eq!(app.habit_pie_snapshot().unwrap().score, 1);
    act(app, H::Play);
}
fn master(root: &Path) {
    fs::write(
        root.join("master.wav"),
        mediaio::encode_pcm16_stereo_wav_bytes(44_100, &PCM),
    )
    .unwrap();
}
fn open(root: &Path) -> App {
    let mut app = App::new_cpu_preview();
    app.open_trail_folder(root).unwrap();
    act(&mut app, H::Open);
    app
}
fn replace_member(dir: &Path, name: &str, text: &str) {
    // The replacement itself must also be a valid, checksummed fixture.
    let path = dir.join(name);
    let seal = dir.join("hashes.txt");
    let from = sha256_hex(&fs::read(&path).unwrap());
    let to = sha256_hex(text.as_bytes());
    assert_ne!(from, to);
    let original = fs::read_to_string(&seal).unwrap();
    assert!(original.contains(&from));
    fs::write(path, text).unwrap();
    fs::write(seal, original.replace(&from, &to)).unwrap();
}

fn legacy_art(base: &str, bytes: usize) -> String {
    let mut data = StudioSessionData::from_text(base).unwrap();
    let mut size = bytes - base.len();
    for _ in 0..4 {
        data.set_studio_doc("private_note", "N".repeat(size))
            .unwrap();
        let text = data.to_text();
        if text.len() == bytes {
            return text;
        }
        size = size + bytes - text.len();
    }
    panic!("fixture did not reach the exact byte boundary")
}

#[test]
fn private_project_documents_and_settings_stay_out_of_new_art() {
    let dir = Site::new();
    let mut app = painted();
    let secret = "PRIVATE_NEIGHBOR_DOCUMENT_28751".repeat(6000);
    app.set_project_doc("private_note", secret.clone()).unwrap();
    app.sun_angle_idx = 3;
    let project = app
        .save_project_as(&dir.0.join("private.bssession"))
        .unwrap();
    let previous = fs::read(&project).unwrap();
    let expected = source(&app);
    let root = dir.sub("trails");
    trail(&mut app, &root);
    act(&mut app, H::Save);
    let path = root.join("trail-001/art.bssession");
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.len() <= ART_LIMIT, "saved {} bytes", text.len());
    assert!(!text.contains("PRIVATE_NEIGHBOR_DOCUMENT_28751"));
    let art = StudioSessionData::from_text_in(&text, &root).unwrap();
    assert_eq!(art.studio_docs().count(), 0);
    assert_eq!(art.sun_angle_idx, 0);
    let mut cold = App::new_cpu_preview();
    cold.load_session_from_path(&path).unwrap();
    assert_eq!(source(&cold), expected);
    let reopened = open(&root);
    assert!(reopened.mode_status.contains("Opened trail-001"));
    assert_eq!(fs::read(project).unwrap(), previous);
    assert_eq!(app.project_doc("private_note"), Some(secret));
}

#[test]
fn exact_legacy_art_limit_opens_and_resave_omits_the_extra_document() {
    let dir = Site::new();
    let mut app = painted();
    trail(&mut app, &dir.0);
    act(&mut app, H::Save);
    let first = dir.0.join("trail-001");
    let original = fs::read_to_string(first.join("art.bssession")).unwrap();
    let exact = legacy_art(&original, ART_LIMIT);
    replace_member(&first, "art.bssession", &exact);
    let mut cold = open(&dir.0);
    act(&mut cold, H::Save);
    let copy = fs::read_to_string(dir.0.join("trail-002/art.bssession")).unwrap();
    assert_eq!(
        StudioSessionData::from_text(&copy)
            .unwrap()
            .studio_docs()
            .count(),
        0
    );
    assert_eq!(
        fs::read_to_string(first.join("art.bssession")).unwrap(),
        exact
    );
    assert_eq!(open(&dir.0).mode_status, "Opened trail-002");
}

#[test]
fn one_extra_legacy_art_byte_is_rejected_without_losing_the_current_kit() {
    let dir = Site::new();
    let mut app = painted();
    trail(&mut app, &dir.0);
    act(&mut app, H::Save);
    let first = dir.0.join("trail-001");
    let original = fs::read_to_string(first.join("art.bssession")).unwrap();
    let oversized = legacy_art(&original, ART_LIMIT + 1);
    replace_member(&first, "art.bssession", &oversized);
    let error = app.execute_mode_ui_action(UI::Habit(H::Open)).unwrap_err();
    assert!(error.contains("Oversized"), "{error}");
    act(&mut app, H::Save);
    assert_eq!(
        fs::read_to_string(dir.0.join("trail-002/art.bssession")).unwrap(),
        original
    );
    assert_eq!(
        fs::read_to_string(first.join("art.bssession")).unwrap(),
        oversized
    );
}

#[test]
fn linked_runner_moves_with_verified_texels_and_no_library_dependency() {
    let dir = Site::new();
    let library = dir.sub("materials");
    let root = dir.sub("trails");
    let mut app = linked(&library);
    let expected = source(&app);
    let group = fs::read(library.join("material-03.bsg")).unwrap();
    trail(&mut app, &root);
    finish(&mut app);
    act(&mut app, H::Save);
    let status = app.mode_status.clone();
    assert_eq!(source(&app), expected);
    assert!(
        app.capture_project()
            .unwrap()
            .to_text()
            .contains("asset/material-03.bsg")
    );
    assert_eq!(fs::read(library.join("material-03.bsg")).unwrap(), group);
    drop(app);
    let moved = dir.0.join("moved trail λ");
    fs::rename(&root, &moved).unwrap();
    fs::rename(&library, dir.0.join("offline library")).unwrap();
    let mut cold = open(&moved);
    assert!(cold.mode_status.contains("verified run"));
    assert!(
        status.contains("linked") && status.contains("pixels"),
        "{status}"
    );
    let file = moved.join("trail-001/art.bssession");
    let art = fs::read_to_string(&file).unwrap();
    assert!(!art.contains("asset/material-03.bsg"));
    let mut reader = App::new_cpu_preview();
    reader.load_session_from_path(&file).unwrap();
    assert_eq!(source(&reader), expected);
    act(&mut cold, H::Save);
    assert_eq!(
        fs::read(moved.join("trail-001/run.txt")).unwrap(),
        fs::read(moved.join("trail-002/run.txt")).unwrap()
    );
    master(&moved);
    let stage = dir.0.join("offline stage");
    cold.stage_trail_game(&stage).unwrap();
    assert_eq!(fs::read(stage.join("hero.rgba")).unwrap(), expected.1);
}

#[test]
fn another_editors_active_library_cannot_redirect_a_linked_capture() {
    let dir = Site::new();
    let library = dir.sub("library");
    let mut app = linked(&library);
    let expected = source(&app);
    let mut other = App::new_cpu_preview();
    other.set_material_library_dir(&dir.sub("other"));
    let root = dir.sub("trail");
    trail(&mut app, &root);
    act(&mut app, H::Save);
    let mut reader = App::new_cpu_preview();
    reader
        .load_session_from_path(&root.join("trail-001/art.bssession"))
        .unwrap();
    assert_eq!(source(&reader), expected);
}

#[test]
fn staging_requires_the_same_verified_run_disk_material_and_slot() {
    let dir = Site::new();
    let mut app = painted();
    let expected = source(&app);
    trail(&mut app, &dir.0);
    finish(&mut app);
    act(&mut app, H::Save);
    let mut cold = open(&dir.0);
    master(&dir.0);
    let saved = dir.0.join("trail-001");
    let dest = dir.0.join("stage");
    let run = fs::read_to_string(saved.join("run.txt")).unwrap();
    assert_ne!(run, "43 W+\n");
    replace_member(&saved, "run.txt", "43 W+\n");
    assert!(open(&dir.0).mode_status.contains("verified run"));
    let error = cold.stage_trail_game(&dest).unwrap_err();
    assert!(error.contains("Open Last"), "{error}");
    assert!(!dest.exists());
    replace_member(&saved, "run.txt", &run);
    let art = fs::read_to_string(saved.join("art.bssession")).unwrap();
    let mut changed = StudioSessionData::from_text(&art).unwrap();
    changed.sun_angle_idx += 1;
    replace_member(&saved, "art.bssession", &changed.to_text());
    assert!(open(&dir.0).mode_status.contains("verified run"));
    let error = cold.stage_trail_game(&dest).unwrap_err();
    assert!(error.contains("Open Last"), "{error}");
    assert!(!dest.exists());
    let mut different = painted();
    different
        .execute_mode_ui_action(UI::ImagePaintStart { u: 0.21, v: 0.72 })
        .unwrap();
    different
        .handle_event(desktop_studio::win32_host::HostEvent::ViewportPointerUp)
        .unwrap();
    let other = source(&different);
    assert_eq!(other.0.id, expected.0.id);
    assert_ne!(other.0.manifest_sha256, expected.0.manifest_sha256);
    assert!(other.1 != expected.1);
    let replacement = dir.sub("different");
    trail(&mut different, &replacement);
    act(&mut different, H::Save);
    let repaint = fs::read_to_string(replacement.join("trail-001/art.bssession")).unwrap();
    replace_member(&saved, "art.bssession", &repaint);
    let adopted = open(&dir.0);
    let alternative = dir.0.join("adopted");
    adopted.stage_trail_game(&alternative).unwrap();
    assert!(fs::read(alternative.join("hero.rgba")).unwrap() == other.1);
    let error = cold.stage_trail_game(&dest).unwrap_err();
    assert!(error.contains("Open Last"), "{error}");
    assert!(!dest.exists());

    replace_member(&saved, "art.bssession", &art);
    cold.stage_trail_game(&dest).unwrap();
    let pin = fs::read_to_string(dest.join("hero.pin")).unwrap();
    assert!(pin.starts_with(&format!(
        "{} {} {}\n",
        expected.0.id.0, expected.0.version, expected.0.manifest_sha256
    )));
    assert_eq!(fs::read(dest.join("hero.rgba")).unwrap(), expected.1);
    assert_eq!(
        fs::read(dest.join("music.s16le")).unwrap(),
        PCM.into_iter()
            .flat_map(i16::to_le_bytes)
            .collect::<Vec<_>>()
    );
    assert!(
        fs::read_to_string(dest.join("controls.txt"))
            .unwrap()
            .ends_with(&run)
    );
    assert!(!dest.join("art.bssession").exists());
    act(&mut cold, H::Save);
    let retry = dir.0.join("retry");
    assert!(
        app.stage_trail_game(&retry)
            .unwrap_err()
            .contains("Open Last")
    );
    assert!(!retry.exists());
}

#[test]
fn self_contained_material_remains_editable_after_a_cold_load() {
    let dir = Site::new();
    let mut app = App::new_cpu_preview();
    app.run_script_text(
        "graph_new
        graph_add image.gradient 0 0
        graph_add image.solid 0 100 0.5
        graph_add image.multiply 200 0
        graph_add image.blend 400 0 0.2
        graph_connect 0 2 a
        graph_connect 1 2 b
        graph_connect 2 3 a
        graph_connect 1 3 b
        graph_assign 3 1",
    )
    .unwrap();
    let graph = app
        .run_script_text("query graph")
        .unwrap()
        .queries
        .remove(0)
        .1;
    let original = source(&app);
    trail(&mut app, &dir.0);
    act(&mut app, H::Save);
    let art = dir.0.join("trail-001/art.bssession");
    assert!(fs::read_to_string(&art).unwrap().contains("image.multiply"));
    let mut cold = App::new_cpu_preview();
    cold.load_session_from_path(&art).unwrap();
    assert_eq!(source(&cold), original);
    assert_eq!(
        cold.run_script_text("query graph")
            .unwrap()
            .queries
            .remove(0)
            .1,
        graph
    );
    cold.run_script_text("graph_set 1 value 0.8").unwrap();
    assert!(source(&cold).1 != original.1);
    assert_eq!(source(&app), original);
}

#[test]
fn a_legacy_link_requires_the_original_library_until_saved_as_pixels() {
    let dir = Site::new();
    let library = dir.sub("library");
    let mut app = linked(&library);
    let original = source(&app);
    let legacy = app.capture_project().unwrap().to_text();
    let root = dir.sub("root");
    trail(&mut app, &root);
    finish(&mut app);
    act(&mut app, H::Save);
    let first = root.join("trail-001");
    replace_member(&first, "art.bssession", &legacy);

    let mut reader = App::new_cpu_preview();
    reader.set_material_library_dir(&library);
    reader.open_trail_folder(&root).unwrap();
    let mut other = App::new_cpu_preview();
    other.set_material_library_dir(&dir.sub("another"));
    let slot = library.join("material-03.bsg");
    let offline = dir.0.join("offline.bsg");
    fs::rename(&slot, &offline).unwrap();
    assert!(reader.execute_mode_ui_action(UI::Habit(H::Open)).is_err());
    assert!(!root.join("trail-002").exists());
    fs::rename(&offline, &slot).unwrap();
    act(&mut reader, H::Open);
    assert!(reader.mode_status.contains("verified run"));
    fs::rename(&slot, &offline).unwrap();
    act(&mut reader, H::Save);
    assert!(reader.mode_status.contains("linked") && reader.mode_status.contains("pixels"));
    assert_eq!(
        fs::read_to_string(first.join("art.bssession")).unwrap(),
        legacy
    );
    let art = root.join("trail-002/art.bssession");
    assert!(
        !fs::read_to_string(&art)
            .unwrap()
            .contains("material-03.bsg")
    );
    let mut cold = App::new_cpu_preview();
    cold.load_session_from_path(&art).unwrap();
    assert_eq!(source(&cold), original);
    master(&root);
    open(&root).stage_trail_game(&dir.0.join("build")).unwrap();
    assert!(fs::read(dir.0.join("build/hero.rgba")).unwrap() == original.1);
}

#[test]
fn missing_group_at_first_capture_keeps_the_unsaved_edit_for_retry() {
    let dir = Site::new();
    let library = dir.sub("library");
    let mut app = linked(&library);
    let original = source(&app);
    let root = dir.sub("trails");
    trail(&mut app, &root);
    let slot = library.join("material-03.bsg");
    let offline = dir.0.join("missing.bsg");
    fs::rename(&slot, &offline).unwrap();
    for action in [H::Save, H::Play, H::Open] {
        assert!(app.execute_mode_ui_action(UI::Habit(action)).is_err());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    }
    assert_eq!(source(&app), original);
    fs::rename(&offline, &slot).unwrap();
    act(&mut app, H::Save);
    let mut reader = App::new_cpu_preview();
    reader
        .load_session_from_path(&root.join("trail-001/art.bssession"))
        .unwrap();
    assert_eq!(source(&reader), original);
}
