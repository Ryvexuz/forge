//! IW1-A/D: a named project goes through the real CLI and host events: open,
//! script edits, save, export, close guard, reopen, undo and overwrite guards.
#[path = "material_continuity/fixture.rs"]
#[allow(dead_code)]
mod fixture;

use desktop_studio::{
    DesktopStudioApp as App,
    modes_ui::ModeUiAction,
    motor_panel::MotorAction,
    session::{StudioSessionData, recovery::Recovery},
    shell_context::view_hitboxes,
    studio_shell::{Keymap, StudioId},
    win32_host::HostEvent as E,
};
use fixture::{canvas, compare};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

const BUILD: &str = "graph_new
graph_add image.gradient 0 0
graph_add image.solid 0 80 0.25
graph_add image.invert 150 0
graph_add image.blend 150 80 0.5
graph_add image.blend 300 40 0.75
graph_connect 0 2 a
graph_connect 0 3 a
graph_connect 1 3 b
graph_connect 2 4 a
graph_connect 3 4 b
graph_assign 4 1";
const MATERIAL: &str = "Paint / material";

fn run(a: &mut App, cmd: &str) {
    a.run_script_text(cmd)
        .unwrap_or_else(|e| panic!("{cmd}: {e}"));
}

fn graph(a: &mut App) -> String {
    a.run_script_text("query graph").unwrap().queries[0]
        .1
        .clone()
}

fn material() -> App {
    let mut a = App::new_cpu_preview();
    a.paused = true;
    run(&mut a, BUILD);
    a
}

fn studio(args: &[&Path]) -> Output {
    let out = Command::new(env!("CARGO_BIN_EXE_broadsword-studio"))
        .args(args)
        .output()
        .unwrap();
    println!(
        "studio {args:?}: {}\nstdout: {}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

fn type_text(a: &mut App, text: &str) {
    for ch in text.chars() {
        assert!(a.handle_event(E::TextChar(ch)).unwrap());
    }
}

fn down(x: i32) -> E {
    E::ViewportPointerDown {
        x,
        y: 430,
        right_button: false,
        shift: false,
    }
}

#[test]
fn cli_script_with_session_edits_and_saves_the_named_project() {
    let d = fixture::scratch();
    let hero = d.join("hero.bssession");
    let mut a = material();
    a.save_session_to_path(&hero).unwrap();
    assert!(graph(&mut a).contains("value=0.25"));
    let script = d.join("edit.bs");
    fs::write(&script, "graph_set 1 value 0.93\nproject_save\n").unwrap();

    let out = studio(&[
        Path::new("--session"),
        &hero,
        Path::new("--script"),
        &script,
    ]);
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains(&format!("project={}", hero.display())),
        "{stdout}"
    );

    let mut b = App::new_cpu_preview();
    b.load_session_from_path(&hero).unwrap();
    let reopened = graph(&mut b);
    assert!(reopened.contains("value=0.93"), "{reopened}");
    assert!(!reopened.contains("value=0.25"), "{reopened}");

    // A missing project, an untitled save and contradictory modes fail loudly.
    let before = fs::read(&hero).unwrap();
    let missing = d.join("missing.bssession");
    let out = studio(&[
        Path::new("--session"),
        &missing,
        Path::new("--script"),
        &script,
    ]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("no such project file"));
    assert!(!missing.exists());
    let save_only = d.join("save.bs");
    fs::write(&save_only, "project_save\n").unwrap();
    let out = studio(&[Path::new("--script"), &save_only]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("Untitled project"));
    let out = studio(&[
        Path::new("--session"),
        &hero,
        Path::new("--script"),
        &script,
        Path::new("--export-deliverables"),
        &d.join("never"),
    ]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("cannot be combined"));
    assert!(!d.join("never").exists());
    assert_eq!(fs::read(&hero).unwrap(), before);
}

#[test]
fn cli_export_deliverables_exports_the_saved_session() {
    let d = fixture::scratch();
    let hero = d.join("hero2.bssession");
    let mut a = material();
    run(&mut a, "graph_set 1 value 0.61");
    a.save_session_to_path(&hero).unwrap();

    let default_dir = d.join("default");
    let saved_dir = d.join("saved");
    assert!(
        studio(&[Path::new("--export-deliverables"), &default_dir])
            .status
            .success()
    );
    assert!(
        studio(&[
            Path::new("--session"),
            &hero,
            Path::new("--export-deliverables"),
            &saved_dir,
        ])
        .status
        .success()
    );
    let png = |dir: &Path| fs::read(dir.join("4.4-image/hero_albedo.png")).unwrap();
    assert_ne!(
        png(&default_dir),
        png(&saved_dir),
        "exported the demo canvas"
    );

    let mut b = App::new_cpu_preview();
    b.load_session_from_path(&hero).unwrap();
    let expected = mediaio::export_rgba_png_bytes(64, 64, canvas(&b)).unwrap();
    assert_eq!(png(&saved_dir), expected);
    // The DCC GLB embeds the same saved canvas.
    let glb = fixture::export(&mut b, &d.join("reopened.glb")).unwrap();
    compare(canvas(&b), &glb).unwrap();

    let out = studio(&[
        Path::new("--session"),
        &d.join("nope.bssession"),
        Path::new("--export-deliverables"),
        &d.join("nope"),
    ]);
    assert!(!out.status.success());
    let out = studio(&[
        Path::new("--level"),
        &d.join("x.bslevel"),
        Path::new("--export-deliverables"),
        &d.join("nope"),
    ]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("cannot be combined"));
}

#[test]
fn keyboard_save_close_guard_reopen_undo_and_export() {
    let d = fixture::scratch();
    let path = d.join("proj.bssession");
    let mut a = material();
    assert!(a.project_path().is_none());
    assert!(a.unsaved_documents().contains(&MATERIAL));

    // Ctrl+S on an untitled project asks for a name in Studio.
    assert!(a.handle_event(E::SaveProject).unwrap());
    assert_eq!(a.project_prompt().unwrap().0, "Save project as");
    let plain = a.framebuffer().fnv1a_hash();
    a.step_and_render().unwrap();
    assert_ne!(a.framebuffer().fnv1a_hash(), plain);
    // Typed text goes to the prompt, not to studio hotkeys.
    let studio = a.active_studio;
    type_text(&mut a, "1x");
    a.handle_event(E::TextBackspace).unwrap();
    a.handle_event(E::TextBackspace).unwrap();
    assert_eq!(a.active_studio, studio);
    type_text(&mut a, &d.join("proj").display().to_string());
    assert!(a.handle_event(E::TextEnter).unwrap());
    assert!(a.project_prompt().is_none(), "{:?}", a.project_prompt());
    assert_eq!(a.project_path().as_deref(), Some(path.as_path()));
    assert!(
        a.unsaved_documents().is_empty(),
        "{:?}",
        a.unsaved_documents()
    );
    assert!(a.mode_status.contains("Saved project proj.bssession"));
    let saved_file = fs::read(&path).unwrap();
    let saved_pixels = canvas(&a).to_vec();
    let saved_graph = graph(&mut a);

    // A second Ctrl+S saves in place without a prompt.
    run(&mut a, "graph_set 1 value 0.55");
    assert!(a.unsaved_documents().contains(&MATERIAL));
    a.handle_event(E::SaveProject).unwrap();
    assert!(a.project_prompt().is_none());
    assert!(a.unsaved_documents().is_empty());
    assert_ne!(fs::read(&path).unwrap(), saved_file);
    run(&mut a, "graph_undo");
    a.handle_event(E::SaveProject).unwrap();
    let saved_file = fs::read(&path).unwrap();
    assert_eq!(canvas(&a), saved_pixels);

    // An unsaved edit makes Close ask, and Discard leaves the file alone.
    run(&mut a, "graph_set 1 value 0.6");
    assert!(
        a.handle_event(E::Close).unwrap(),
        "closed with unsaved edits"
    );
    a.step_and_render().unwrap();
    assert!(a.handle_event(down(710)).unwrap());
    assert!(!a.handle_event(E::ViewportPointerUp).unwrap());
    assert_eq!(fs::read(&path).unwrap(), saved_file);

    // A new Studio opens the project with Ctrl+O and a typed path.
    let mut b = App::new_cpu_preview();
    b.paused = true;
    assert!(b.handle_event(E::OpenProject).unwrap());
    assert_eq!(b.project_prompt().unwrap().0, "Open project");
    type_text(&mut b, &d.join("nothing-here").display().to_string());
    b.handle_event(E::TextEnter).unwrap();
    assert!(
        b.project_prompt()
            .unwrap()
            .2
            .unwrap()
            .contains("No project file")
    );
    for _ in 0.."nothing-here".len() {
        b.handle_event(E::TextBackspace).unwrap();
    }
    type_text(&mut b, "proj.bssession");
    b.handle_event(E::TextEnter).unwrap();
    assert!(b.project_prompt().is_none(), "{:?}", b.project_prompt());
    assert_eq!(b.project_path().as_deref(), Some(path.as_path()));
    assert_eq!(canvas(&b), saved_pixels);
    assert_eq!(graph(&mut b), saved_graph);
    // Showing the opened project is not an edit.
    b.step_and_render().unwrap();
    assert!(
        b.unsaved_documents().is_empty(),
        "{:?}",
        b.unsaved_documents()
    );

    run(&mut b, "graph_set 1 value 0.6");
    let edited = canvas(&b).to_vec();
    assert_ne!(edited, saved_pixels);
    run(&mut b, "graph_undo");
    assert_eq!(canvas(&b), saved_pixels);
    assert_eq!(graph(&mut b), saved_graph);
    run(&mut b, "graph_redo");
    assert_eq!(canvas(&b), edited);
    run(&mut b, "graph_undo");
    let glb = fixture::export(&mut b, &d.join("saved.glb")).unwrap();
    compare(&saved_pixels, &glb).unwrap();

    // Ctrl+O over unsaved work asks before discarding it.
    run(&mut b, "graph_set 1 value 0.7");
    b.handle_event(E::OpenProject).unwrap();
    type_text(&mut b, "proj.bssession");
    b.handle_event(E::TextEnter).unwrap();
    assert_eq!(b.project_prompt().unwrap().0, "Discard unsaved changes");
    b.handle_event(E::TextEscape).unwrap();
    assert!(b.project_prompt().is_none());
    assert_ne!(canvas(&b), saved_pixels);
    b.handle_event(E::OpenProject).unwrap();
    type_text(&mut b, "proj.bssession");
    b.handle_event(E::TextEnter).unwrap();
    b.handle_event(E::TextEnter).unwrap();
    assert!(b.project_prompt().is_none());
    assert_eq!(canvas(&b), saved_pixels);

    // F6 saves the named project and reports it truthfully.
    run(&mut b, "graph_set 1 value 0.66");
    b.handle_event(E::QuickSaveSession).unwrap();
    assert!(b.mode_status.contains("Saved project proj.bssession"));
    assert!(!b.mode_status.contains("Save model separately"));
    let quick = canvas(&b).to_vec();
    run(&mut b, "graph_set 1 value 0.2");
    b.handle_event(E::QuickLoadSession).unwrap();
    assert_eq!(canvas(&b), quick);
}

#[test]
fn save_as_never_clobbers_a_foreign_file_and_save_detects_external_edits() {
    let d = fixture::scratch();
    let foreign = d.join("foreign.bssession");
    fs::write(&foreign, "not a studio project\n").unwrap();
    let mut a = material();
    let refusal = a.save_project_as(&foreign).unwrap_err();
    assert!(refusal.contains("refusing to overwrite"), "{refusal}");
    assert_eq!(fs::read(&foreign).unwrap(), b"not a studio project\n");
    assert!(a.project_path().is_none());
    assert!(
        a.run_script_text(&format!("project_save_as {}", foreign.display()))
            .is_err()
    );
    a.handle_event(E::SaveProjectAs).unwrap();
    type_text(&mut a, &foreign.display().to_string());
    a.handle_event(E::TextEnter).unwrap();
    let (_, _, error) = a.project_prompt().unwrap();
    assert!(error.unwrap().contains("refusing to overwrite"));
    a.handle_event(E::TextEscape).unwrap();
    assert_eq!(fs::read(&foreign).unwrap(), b"not a studio project\n");

    // Save refuses a project that another editor changed after we opened it.
    let own = d.join("own.bssession");
    a.save_project_as(&own).unwrap();
    let mut other = App::new_cpu_preview();
    other.load_session_from_path(&own).unwrap();
    run(&mut other, "graph_set 1 value 0.4");
    other.save_project().unwrap();
    let external = fs::read(&own).unwrap();
    run(&mut a, "graph_set 1 value 0.8");
    a.handle_event(E::SaveProject).unwrap();
    assert!(
        a.mode_status.contains("changed since open"),
        "{}",
        a.mode_status
    );
    assert_eq!(fs::read(&own).unwrap(), external);
    assert!(a.save_project_as(&own).is_err());
    assert!(a.run_script_text("project_save").is_err());
    assert_eq!(fs::read(&own).unwrap(), external);
    assert!(a.unsaved_documents().contains(&MATERIAL));
    // The work is still saved under a new name.
    let copy = a.save_project_as(&d.join("own-copy")).unwrap();
    assert_eq!(copy, d.join("own-copy.bssession"));
    assert!(a.unsaved_documents().is_empty());
    assert_eq!(fs::read(&own).unwrap(), external);
}

#[test]
fn script_verbs_and_the_keymap_drive_the_same_project() {
    let d = fixture::scratch();
    let first = d.join("first.bssession");
    let mut a = material();
    let out = a
        .run_script_text(&format!(
            "project_save_as {}\nquery project",
            d.join("first").display()
        ))
        .unwrap();
    assert_eq!(out.queries[0].1, first.display().to_string());
    assert_eq!(
        out.queries[1].1,
        format!("path={};unsaved=", first.display())
    );
    run(&mut a, "graph_set 1 value 0.33\nsave_workspace");
    let saved = graph(&mut a);
    run(&mut a, "graph_set 1 value 0.44");
    let refused = a.run_script_text("project_new").unwrap_err();
    assert!(refused.contains(MATERIAL), "{refused}");
    assert!(
        a.run_script_text(&format!("project_open {}", first.display()))
            .is_err()
    );
    run(&mut a, "project_save\nproject_new");
    assert!(a.project_path().is_none());
    assert!(!graph(&mut a).contains("value=0.44"));
    run(&mut a, &format!("project_open {}", first.display()));
    assert_ne!(graph(&mut a), saved);
    assert!(graph(&mut a).contains("value=0.44"));
    assert!(a.run_script_text("project_open").is_err());

    // The advertised shortcuts name the commands above.
    let keymap = Keymap::default();
    for (key, action) in [
        ("Ctrl+S", "save_workspace"),
        ("Ctrl+Shift+S", "project_save_as"),
        ("Ctrl+O", "project_open"),
        ("Ctrl+N", "project_new"),
    ] {
        assert_eq!(keymap.bindings.get(key).map(String::as_str), Some(action));
    }
    // Ctrl+N on a clean project starts over without asking.
    a.handle_event(E::NewProject).unwrap();
    assert!(a.project_path().is_none());
    assert!(a.project_prompt().is_none());
}

#[test]
fn close_guard_lists_every_unsaved_studio_document() {
    let d = fixture::scratch();
    let mut a = App::new_cpu_preview();
    assert!(
        a.unsaved_documents().is_empty(),
        "{:?}",
        a.unsaved_documents()
    );
    a.select_studio(StudioId::Cad);
    a.select_studio(StudioId::Media);
    assert!(
        a.unsaved_documents().is_empty(),
        "tab switches are not edits"
    );

    a.workspace.interactive.cad.cycle_solid();
    assert!(a.workspace.interactive.media.split_selected_at_playhead());
    a.dcc_stage_toggle_foot_ik().unwrap();
    a.workspace
        .interactive
        .ensure_image_doc(64, 64)
        .unwrap()
        .add_layer("ink", raster::layer::BlendMode::Normal, 1.0)
        .unwrap();
    run(&mut a, "set_biome volcanic");
    run(&mut a, "daw_open\ndaw_add_midi");
    let unsaved = a.unsaved_documents();
    for label in [
        "CAD workspace",
        "Media workspace",
        "DCC stage",
        "Image layers",
        "Project settings",
        "DAW workspace",
    ] {
        assert!(unsaved.contains(&label), "{label} missing from {unsaved:?}");
    }
    assert!(a.handle_event(E::Close).unwrap());
    a.step_and_render().unwrap();
    assert!(a.handle_event(E::TextEnter).unwrap(), "keep editing");

    // Saving the project clears what it stores, and only that. The DAW v2
    // workspace is stored in the `audio_daw` project document.
    a.save_project_as(&d.join("docs")).unwrap();
    let unsaved = a.unsaved_documents();
    for label in [
        "CAD workspace",
        "Media workspace",
        "DCC stage",
        "Image layers",
        "Project settings",
        "DAW workspace",
    ] {
        assert!(
            !unsaved.contains(&label),
            "{label} stayed dirty after project save: {unsaved:?}"
        );
    }
    run(&mut a, "daw_add_midi");
    assert!(
        a.unsaved_documents().contains(&"DAW workspace"),
        "DAW v2 edit after the save not listed: {:?}",
        a.unsaved_documents()
    );
    // A subsequent DCC stage edit marks DCC dirty again, and saving standalone stage JSON clears it.
    a.dcc_stage_toggle_foot_ik().unwrap();
    assert!(a.unsaved_documents().contains(&"DCC stage"));
    a.dcc_stage_save_state(&d.join("stage.json")).unwrap();
    assert!(!a.unsaved_documents().contains(&"DCC stage"));
}

#[test]
fn studio_documents_survive_resave_and_recovery_follows_the_named_project() {
    let d = fixture::scratch();
    let path = d.join("docs.bssession");
    let a = material();
    let mut data = a.capture_project().unwrap();
    data.set_studio_doc("daw", "tracks=2\nline two\n".into())
        .unwrap();
    data.set_studio_doc("study", "doc=fake 3\nabc".into())
        .unwrap();
    assert!(data.set_studio_doc("Bad Name", String::new()).is_err());
    let text = data.to_text();
    assert!(text.starts_with("BSSESSION 6\n"));
    let parsed = StudioSessionData::from_text(&text).unwrap();
    assert_eq!(parsed, data);
    assert_eq!(parsed.studio_doc("study"), Some("doc=fake 3\nabc"));
    let tampered = text.replacen("tracks=2", "tracks=3", 1);
    assert!(StudioSessionData::from_text(&tampered).is_err());
    fs::write(&path, &text).unwrap();

    let mut b = App::new_cpu_preview();
    b.load_session_from_path(&path).unwrap();
    assert_eq!(canvas(&b), canvas(&a));
    run(&mut b, "graph_set 1 value 0.5");
    b.save_project().unwrap();
    let resaved = StudioSessionData::load_from_path(&path).unwrap();
    assert_eq!(resaved.studio_doc("daw"), Some("tracks=2\nline two\n"));
    assert_eq!(resaved.studio_docs().count(), 2);
    assert_eq!(
        b.project_doc("daw").as_deref(),
        Some("tracks=2\nline two\n")
    );
    b.set_project_doc("eda", "nets=3".into()).unwrap();
    assert!(b.set_project_doc("../escape", String::new()).is_err());
    b.save_project().unwrap();
    let resaved = StudioSessionData::load_from_path(&path).unwrap();
    assert_eq!(resaved.studio_doc("eda"), Some("nets=3"));

    // A recovery copy of the named project reopens with the same canvas.
    let named = b.save_project_as(&d.join("renamed")).unwrap();
    run(&mut b, "graph_set 1 value 0.9");
    let mut recovery = Recovery::new(&named);
    recovery.checkpoint(&b).unwrap();
    let copy: PathBuf = recovery.path().unwrap().to_owned();
    assert_eq!(recovery.project(), named.as_path());
    let mut c = App::new_cpu_preview();
    c.load_session_from_path(&copy).unwrap();
    assert_eq!(canvas(&c), canvas(&b));
    assert_eq!(
        StudioSessionData::load_from_path(&copy)
            .unwrap()
            .studio_doc("daw"),
        Some("tracks=2\nline two\n")
    );
    recovery.retire().unwrap();
    assert!(!copy.exists());
}

#[test]
fn footer_hint_fits_beside_the_view_buttons() {
    let a = App::new_cpu_preview();
    let hint = "[1-9] Studio  [Drag] Orbit  S:SCULPT  M:BIOME  L:SUN  N:ANIM  P:PIE  Ctrl+Z/Y:Undo  Ctrl+S/O/N:Project  Ctrl+L:Lvl  [Esc] Exit";
    let layout = a.framebuffer().layout();
    let start = layout.bottom_legend.x + 26;
    let mut fb = desktop_studio::viewport::StudioFramebuffer::new(1280, 720);
    let end = start + fb.measure_text_w(hint, 1);
    let first_button = view_hitboxes(layout)
        .iter()
        .map(|(_, _, _, rect)| rect.x)
        .min()
        .unwrap();
    assert!(
        end < first_button,
        "hint ends at {end}, buttons at {first_button}"
    );
}

#[test]
fn ctrl_s_in_the_daw_v2_workspace_saves_the_project() {
    let d = fixture::scratch();
    let mut a = material();
    a.select_studio(StudioId::Audio);
    run(&mut a, "daw_open\ndaw_add_midi");
    // Untitled: Ctrl+S asks for a name instead of rendering a mix.
    assert!(a.handle_event(E::SaveProject).unwrap());
    let (title, _, _) = a.project_prompt().expect("Save As prompt");
    assert_eq!(title, "Save project as");
    type_text(&mut a, &d.join("daw").display().to_string());
    assert!(a.handle_event(E::TextEnter).unwrap());
    let path = d.join("daw.bssession");
    assert_eq!(a.project_path(), Some(path.clone()));
    // Named: Ctrl+S saves again, and Ctrl+L has no mix to render here.
    run(&mut a, "graph_set 1 value 0.61");
    assert!(a.handle_event(E::SaveProject).unwrap());
    assert!(
        a.mode_status.starts_with("Saved project"),
        "{}",
        a.mode_status
    );
    assert!(a.handle_event(E::SaveLevel).unwrap());
    let mut b = App::new_cpu_preview();
    b.load_session_from_path(&path).unwrap();
    assert!(graph(&mut b).contains("value=0.61"), "{}", graph(&mut b));
    // The DAW v2 edits are saved in the project's `audio_daw` document.
    assert!(!a.unsaved_documents().contains(&"DAW workspace"));
    let restored = b.daw_workspace().expect("DAW v2 workspace reopened");
    let saved = a.daw_workspace().expect("DAW v2 workspace still open");
    assert_eq!(restored.midi_track_count(), saved.midi_track_count());
    assert!(restored.midi_track_count() > 0);
}

#[test]
fn save_as_refuses_a_project_visited_earlier_in_the_session() {
    let d = fixture::scratch();
    let first = d.join("a.bssession");
    let second = d.join("b.bssession");
    let mut a = material();
    a.save_project_as(&first).unwrap();
    let kept = fs::read(&first).unwrap();

    // Save As B, edit, Save As back over A: A is no longer the open project.
    let detour = d.join("detour.bssession");
    a.save_project_as(&detour).unwrap();
    run(&mut a, "graph_set 1 value 0.19");
    assert!(a.save_project_as(&first).is_err());
    assert_eq!(fs::read(&first).unwrap(), kept);
    a.save_project().unwrap();

    // New project, edit, Save As over A: refused, A untouched.
    run(&mut a, "project_new");
    run(&mut a, BUILD);
    run(&mut a, "graph_set 1 value 0.27");
    let refusal = a.save_project_as(&first).unwrap_err();
    assert!(refusal.contains("refusing to overwrite"), "{refusal}");
    assert_eq!(fs::read(&first).unwrap(), kept);
    assert!(a.project_path().is_none());
    a.handle_event(E::SaveProjectAs).unwrap();
    type_text(&mut a, &first.display().to_string());
    a.handle_event(E::TextEnter).unwrap();
    let (_, _, error) = a.project_prompt().unwrap();
    assert!(error.unwrap().contains("refusing to overwrite"));
    a.handle_event(E::TextEscape).unwrap();
    assert_eq!(fs::read(&first).unwrap(), kept);

    // Open B, edit, Save As over A: refused as well.
    a.save_project_as(&second).unwrap();
    run(&mut a, "project_new");
    run(&mut a, &format!("project_open {}", second.display()));
    run(&mut a, "graph_set 1 value 0.71");
    assert!(a.save_project_as(&first).is_err());
    assert_eq!(fs::read(&first).unwrap(), kept);
    assert_eq!(a.project_path(), Some(second.clone()));
    // The open project itself still saves in place.
    a.save_project_as(&second).unwrap();
    assert!(a.unsaved_documents().is_empty());
}

#[test]
fn close_guard_lists_study_eda_motor_terrain_and_single_layer_image_edits() {
    let d = fixture::scratch();
    let mut a = App::new_cpu_preview();
    assert!(
        a.unsaved_documents().is_empty(),
        "{:?}",
        a.unsaved_documents()
    );
    let has = |a: &App, label: &str| a.unsaved_documents().contains(&label);

    // Image document: a fill on the only layer is an edit.
    a.workspace.interactive.ensure_image_doc(64, 64).unwrap();
    assert!(!has(&a, "Image layers"), "a fresh seed is not an edit");
    a.workspace
        .interactive
        .image_doc
        .as_mut()
        .unwrap()
        .fill_layer_srgb(0, [10, 200, 30, 255])
        .unwrap();
    assert!(has(&a, "Image layers"));
    a.workspace.interactive.disable_image_doc().unwrap();
    assert!(!has(&a, "Image layers"));

    // Engineering study.
    run(&mut a, "switch_mode cad\nstudy_new");
    assert!(has(&a, "Engineering study"));
    run(&mut a, &format!("study_save {}", d.join("rail").display()));
    assert!(!has(&a, "Engineering study"));

    // EDA copper and the board document.
    a.select_studio(StudioId::Eda);
    run(&mut a, "eda_clear\neda_route gnd top");
    assert!(has(&a, "EDA board"));
    run(&mut a, &format!("eda_save {}", d.join("board").display()));
    assert!(!has(&a, "EDA board"));
    run(&mut a, "eda_doc_new_reference");
    assert!(has(&a, "EDA board"));
    run(
        &mut a,
        &format!("eda_doc_save {}", d.join("ref.bspcb2").display()),
    );
    assert!(!has(&a, "EDA board"), "{:?}", a.unsaved_documents());

    // Sim motor diagram: showing it is not an edit, tuning is.
    a.select_studio(StudioId::SimAnalysis);
    let motor = |a| ModeUiAction::Motor(a);
    a.execute_mode_ui_action(motor(MotorAction::Toggle))
        .unwrap();
    assert!(!has(&a, "Motor diagram"));
    a.execute_mode_ui_action(motor(MotorAction::Kp(1))).unwrap();
    assert!(has(&a, "Motor diagram"));

    // Default-view terrain: placed entities and sculpt until a level save.
    let mut t = App::new_cpu_preview();
    t.place_entity_at_norm(0.5, 0.5, live_link::level::LevelEntityKind::Crystal)
        .expect("placed");
    assert!(has(&t, "Terrain level"));
    t.export_level_to_path(&d.join("terrain.bslevel")).unwrap();
    assert!(!has(&t, "Terrain level"));
    assert!(t.apply_sculpt_brush(0.5, 0.5, true));
    assert!(has(&t, "Terrain level"));
    t.load_level_from_path(&d.join("terrain.bslevel")).unwrap();
    assert!(!has(&t, "Terrain level"));
}

#[test]
fn studio_docs_load_track_dirty_and_respect_limits() {
    let d = fixture::scratch();
    let mut a = material();
    let mut data = a.capture_project().unwrap();
    data.set_studio_doc("daw", "tracks=1".into()).unwrap();

    // apply_session brings the documents with it.
    a.apply_session(&data).unwrap();
    assert_eq!(a.project_doc("daw").as_deref(), Some("tracks=1"));

    let path = a.save_project_as(&d.join("docs")).unwrap();
    assert!(
        a.unsaved_documents().is_empty(),
        "{:?}",
        a.unsaved_documents()
    );
    // Changing, adding or removing a document is an unsaved edit.
    a.set_project_doc("daw", "tracks=2".into()).unwrap();
    assert!(a.unsaved_documents().contains(&"DAW workspace"));
    a.save_project().unwrap();
    assert!(a.unsaved_documents().is_empty());
    a.set_project_doc("future_tool", "x".into()).unwrap();
    assert!(a.unsaved_documents().contains(&"Project settings"));
    assert_eq!(a.remove_project_doc("future_tool").as_deref(), Some("x"));
    assert!(a.unsaved_documents().is_empty());
    assert_eq!(a.remove_project_doc("daw").as_deref(), Some("tracks=2"));
    assert!(!a.unsaved_documents().is_empty());
    a.save_project().unwrap();
    assert_eq!(
        StudioSessionData::load_from_path(&path)
            .unwrap()
            .studio_doc("daw"),
        None
    );
    assert_eq!(a.remove_project_doc("daw"), None);

    // Oversized or too many documents are refused before any save.
    let big = "x".repeat((8 << 20) + 1);
    let refused = a.set_project_doc("big", big).unwrap_err();
    assert!(refused.contains("size limit"), "{refused}");
    assert_eq!(a.project_doc("big"), None);
    for i in 0..64 {
        a.set_project_doc(&format!("doc{i}"), String::new())
            .unwrap();
    }
    assert!(a.set_project_doc("doc64", String::new()).is_err());
    a.set_project_doc("doc0", "replace".into()).unwrap();
    a.save_project().unwrap();
    let mut recovery = Recovery::new(&path);
    recovery.checkpoint(&a).unwrap();
    recovery.retire().unwrap();
    assert_eq!(
        StudioSessionData::load_from_path(&path)
            .unwrap()
            .studio_docs()
            .count(),
        64
    );
}
