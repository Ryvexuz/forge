//! Session publication must validate what a cold open in the destination would read.
mod scratch;

use desktop_studio::{DesktopStudioApp as App, StudioSessionData};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Barrier,
    thread,
};

struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        Self(
            scratch::create_dir(
                foundation::native::resolve_scratch_dir(None),
                "session-create",
            )
            .canonicalize()
            .unwrap(),
        )
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn group(dir: &Path, value: &str) {
    fs::write(
        dir.join("tint.bsg"),
        format!(
            "schema=1\nkind=subgraph\nnodes\n\
             0,image.solid,0,0,width=64;height=64;value={value}\n\
             edges\nexports\nout_0_out,0.out,out\n"
        ),
    )
    .unwrap();
}

fn linked(dir: &Path) -> App {
    group(dir, "0.25");
    let mut app = App::new_cpu_preview();
    app.set_material_library_dir(dir);
    app.run_script_text(
        "graph_new
         graph_add image.solid 0 0 0.1
         graph_add image.blend 400 0 1.0
         graph_connect 0 1 a
         graph_group_insert tint 200 0
         graph_connect 2 1 b
         graph_assign 1 0",
    )
    .unwrap();
    assert!(
        app.capture_project()
            .unwrap()
            .to_text()
            .contains("asset/tint.bsg")
    );
    app
}

#[test]
fn save_as_checks_missing_and_same_named_groups_before_adopting_the_destination() {
    let source = Folder::new();
    let target = Folder::new();
    let a = source.0.join("a.bssession");
    let b = target.0.join("b.bssession");
    let mut app = linked(&source.0);
    app.save_project_as(&a).unwrap();
    let original = fs::read(&a).unwrap();
    let pixels = app.workspace.interactive.paint.pixels.clone();

    assert!(app.save_project_as(&b).is_err(), "missing group accepted");
    assert_eq!(app.project_path().as_deref(), Some(a.as_path()));
    assert!(!b.exists());
    group(&target.0, "0.85");
    assert!(
        app.save_project_as(&b).is_err(),
        "a different material was accepted"
    );
    assert_eq!(app.project_path().as_deref(), Some(a.as_path()));
    assert!(!b.exists());
    assert_eq!(fs::read(&a).unwrap(), original);

    fs::copy(source.0.join("tint.bsg"), target.0.join("tint.bsg")).unwrap();
    app.save_project_as(&b).unwrap();
    assert_eq!(app.project_path().as_deref(), Some(b.as_path()));
    let moved = Folder::new();
    fs::rename(&target.0, moved.0.join("copy")).unwrap();
    group(&source.0, "0.85");
    let mut fresh = App::new_cpu_preview();
    fresh
        .load_session_from_path(&moved.0.join("copy/b.bssession"))
        .unwrap();
    assert_eq!(fresh.workspace.interactive.paint.pixels, pixels);
    assert_eq!(fs::read(&a).unwrap(), original);
}

#[test]
fn every_save_mode_ignores_an_unrelated_active_library() {
    let source = Folder::new();
    let decoy = Folder::new();
    let path = source.0.join("session.bssession");
    let export = source.0.join("export.bssession");
    let app = linked(&source.0);
    let data = app.capture_project().unwrap();
    group(&decoy.0, "0.85");
    let mut unrelated = App::new_cpu_preview();
    unrelated.set_material_library_dir(&decoy.0);

    app.save_session_to_path(&path).unwrap();
    app.save_session_to_path(&path).unwrap();
    data.save_to_path(&export).unwrap();
    assert_eq!(StudioSessionData::load_from_path(&export).unwrap(), data);
    let original = fs::read(&path).unwrap();
    group(&source.0, "0.85");
    unrelated.set_material_library_dir(&decoy.0);
    group(&decoy.0, "0.25");
    assert!(data.save_to_path(&path).is_err());
    assert_eq!(fs::read(&path).unwrap(), original);
}

#[cfg(unix)]
#[test]
fn linked_files_are_refused_and_linked_folders_are_followed_once() {
    use std::os::unix::fs::symlink;

    let here = Folder::new();
    let outside = Folder::new();
    let real = outside.0.join("original.bssession");
    let redirect = here.0.join("redirect");
    let leaf = here.0.join("leaf.bssession");
    let app = linked(&outside.0);
    app.save_session_to_path(&real).unwrap();
    let original = fs::read(&real).unwrap();
    symlink(&outside.0, &redirect).unwrap();
    symlink(&real, &leaf).unwrap();
    symlink(&real, outside.0.join("alias.bssession")).unwrap();
    // A project file that is a link is refused, however it is reached.
    for path in [&leaf, &redirect.join("alias.bssession")] {
        let error = StudioSessionData::load_from_path(path).unwrap_err();
        assert!(error.contains("link"), "{error}");
        let mut fresh = App::new_cpu_preview();
        let error = fresh.load_session_from_path(path).unwrap_err();
        assert!(error.contains("link"), "{error}");
        assert!(fresh.project_path().is_none());
    }
    // Studio follows a linked folder above the file once, when it is named.
    // The library reader is given the path as it is and still refuses it.
    let through = redirect.join("original.bssession");
    let error = StudioSessionData::load_from_path(&through).unwrap_err();
    assert!(error.contains("link"), "{error}");
    let mut fresh = App::new_cpu_preview();
    fresh.load_session_from_path(&through).unwrap();
    assert_eq!(fresh.project_path(), Some(real.clone()));
    // A save that cannot succeed still creates no folder through the link.
    assert!(
        app.save_session_to_path(&redirect.join("new/sub.bssession"))
            .is_err()
    );
    assert!(!outside.0.join("new").exists());
    assert_eq!(fs::read(&real).unwrap(), original);
}

#[cfg(unix)]
#[test]
fn a_linked_group_must_be_a_regular_file_beside_the_destination() {
    use std::os::unix::fs::symlink;

    let source = Folder::new();
    let target = Folder::new();
    let file = target.0.join("session.bssession");
    let app = linked(&source.0);
    symlink(source.0.join("tint.bsg"), target.0.join("tint.bsg")).unwrap();
    assert!(app.save_session_to_path(&file).is_err());
    assert!(!file.exists());
    fs::write(&file, app.capture_project().unwrap().to_text()).unwrap();
    assert!(StudioSessionData::load_from_path(&file).is_err());
}

#[cfg(unix)]
#[test]
fn a_substituted_target_link_is_never_followed_or_replaced() {
    use std::os::unix::fs::symlink;

    let dir = Folder::new();
    let path = dir.0.join("project.bssession");
    let moved = dir.0.join("original.bssession");
    let mut app = App::new_cpu_preview();
    app.save_project_as(&path).unwrap();
    let bytes = fs::read(&path).unwrap();
    fs::rename(&path, &moved).unwrap();
    symlink(&moved, &path).unwrap();
    app.set_project_doc("notes", "unsaved".into()).unwrap();
    assert!(app.save_project().is_err());
    assert!(app.capture_project().unwrap().save_to_path(&path).is_err());
    assert_eq!(fs::read_link(&path).unwrap(), moved);
    assert_eq!(fs::read(&moved).unwrap(), bytes);
}

fn competing_saves(path: &Path, open: bool) {
    let ready = Barrier::new(2);
    let save = |note: &'static str| {
        let mut app = App::new_cpu_preview();
        if open {
            app.load_session_from_path(path).unwrap();
        }
        app.set_project_doc("notes", note.into()).unwrap();
        ready.wait();
        (note, app.save_session_to_path(path))
    };
    let results = thread::scope(|scope| {
        let first = scope.spawn(|| save(if open { "edit a" } else { "first" }));
        let second = scope.spawn(|| save(if open { "edit b" } else { "second" }));
        [first.join().unwrap(), second.join().unwrap()]
    });
    let mut winners = results.iter().filter(|(_, result)| result.is_ok());
    let (winner, _) = winners.next().expect("neither writer committed");
    assert!(winners.next().is_none(), "{results:?}");
    let data = StudioSessionData::load_from_path(path).unwrap();
    assert_eq!(data.studio_doc("notes"), Some(*winner));
}

#[test]
fn two_writers_cannot_both_create_or_replace_the_same_revision() {
    let dir = Folder::new();
    let path = dir.0.join("project.bssession");
    competing_saves(&path, false);
    competing_saves(&path, true);
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
}

#[cfg(unix)]
#[test]
fn equal_bytes_do_not_authorize_replacing_another_file() {
    let dir = Folder::new();
    let path = dir.0.join("current.bssession");
    let original = dir.0.join("moved.bssession");
    let mut app = App::new_cpu_preview();
    app.save_project_as(&path).unwrap();
    fs::rename(&path, &original).unwrap();
    fs::copy(&original, &path).unwrap();
    app.set_project_doc("notes", "new edit".into()).unwrap();
    let error = app.save_project().unwrap_err();
    assert!(error.contains("changed since open"), "{error}");
    assert_eq!(fs::read(&path).unwrap(), fs::read(&original).unwrap());
    assert_eq!(app.project_doc("notes").as_deref(), Some("new edit"));
}
