//! A linked folder above a project, such as `/home` pointing at `/var/home`,
//! is followed once, when the project or output folder is named. The work then
//! stays in that real folder, and links inside it are still refused.
mod scratch;
mod workspace_bin;

use desktop_studio::{
    DesktopStudioApp as App,
    session::{export_portable_project, recovery::Recovery},
    verify_portable_game_package,
};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

const FOLDER: &str = "My Project";

/// `base/var home` holds the files. `base/home` is a link to it.
struct Root {
    base: PathBuf,
    real: PathBuf,
    via: PathBuf,
}

impl Root {
    fn new() -> Self {
        let base = plain(
            scratch::create_dir(std::env::temp_dir(), "linked folders")
                .canonicalize()
                .unwrap(),
        );
        let real = base.join("var home");
        let via = base.join("home");
        fs::create_dir_all(real.join(FOLDER)).unwrap();
        link(&real, &via);
        Self { base, real, via }
    }

    /// The project as the user types it.
    fn named(&self, name: &str) -> PathBuf {
        self.via.join(FOLDER).join(name)
    }

    /// Where it really is.
    fn actual(&self, name: &str) -> PathBuf {
        self.real.join(FOLDER).join(name)
    }

    /// A saved project holding one document, opened through the link.
    fn opened(&self) -> App {
        let mut app = App::new_cpu_preview();
        app.save_project_as(&self.named("edit.bsproject")).unwrap();
        app.set_project_doc("note", "first".into()).unwrap();
        app.save_project().unwrap();
        let mut app = App::new_cpu_preview();
        app.open_project(&self.named("edit.bsproject")).unwrap();
        app
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        unlink(&self.via);
        let _ = fs::remove_dir_all(&self.base);
    }
}

/// Windows canonical paths carry a prefix that Studio does not show.
fn plain(path: PathBuf) -> PathBuf {
    match path.to_str().and_then(|p| p.strip_prefix(r"\\?\")) {
        Some(disk) if cfg!(windows) => PathBuf::from(disk),
        _ => path,
    }
}

/// A folder link: a symlink, or on Windows a junction, which needs no privilege.
fn link(target: &Path, at: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, at).unwrap();
    #[cfg(windows)]
    assert!(
        Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(at)
            .arg(target)
            .status()
            .unwrap()
            .success()
    );
}

fn unlink(at: &Path) {
    #[cfg(unix)]
    let _ = fs::remove_file(at);
    #[cfg(windows)]
    let _ = fs::remove_dir(at);
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap().map(Result::unwrap) {
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// Every file below `folder`, to show that nothing was written there.
fn contents(folder: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut files = Vec::new();
    let mut pending = vec![folder.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir).unwrap().map(Result::unwrap) {
            if entry.file_type().unwrap().is_dir() {
                pending.push(entry.path());
            } else {
                files.push((entry.path(), fs::read(entry.path()).unwrap()));
            }
        }
    }
    files.sort();
    files
}

fn saved_note(project: &Path) -> Option<String> {
    let mut app = App::new_cpu_preview();
    app.open_project(project).unwrap();
    app.project_doc("note")
}

#[test]
fn open_save_save_as_and_export_work_through_a_linked_folder() {
    let root = Root::new();
    let mut app = App::new_cpu_preview();
    let saved = app.save_project_as(&root.named("edit.bsproject")).unwrap();
    assert_eq!(saved, root.actual("edit.bsproject"));
    assert_eq!(app.project_path(), Some(saved.clone()));
    app.set_project_doc("note", "first".into()).unwrap();
    app.save_project().unwrap();

    let mut app = App::new_cpu_preview();
    let opened = app.open_project(&root.named("edit.bsproject")).unwrap();
    assert_eq!(opened, saved);
    assert_eq!(app.project_path(), Some(saved.clone()));
    assert_eq!(app.project_doc("note").as_deref(), Some("first"));
    // The same file under its typed spelling is still the open project.
    app.set_project_doc("note", "second".into()).unwrap();
    app.save_project_as(&root.named("edit.bsproject")).unwrap();
    assert_eq!(saved_note(&saved).as_deref(), Some("second"));

    // A new folder below the linked one is created in the real folder.
    let other = app
        .save_project_as(&root.via.join("new folder/other.bsproject"))
        .unwrap();
    assert_eq!(other, root.real.join("new folder/other.bsproject"));

    export_portable_project(&root.named("edit.bsproject"), &root.via.join("copy")).unwrap();
    assert_eq!(
        saved_note(&root.via.join("copy/edit.bsproject")).as_deref(),
        Some("second")
    );

    // The script verbs, and a quicksave-style single file.
    let file = root.named("script.bssession");
    let quoted = file.display();
    app.run_script_text(&format!("save_session '{quoted}'"))
        .unwrap();
    assert!(root.actual("script.bssession").is_file());
    let mut app = App::new_cpu_preview();
    app.run_script_text(&format!("load_session '{quoted}'"))
        .unwrap();
    assert_eq!(app.project_path(), Some(root.actual("script.bssession")));
}

#[test]
fn a_project_folder_that_is_a_link_is_followed_once() {
    let root = Root::new();
    drop(root.opened());
    let shortcut = root.base.join("shortcut");
    link(&root.real.join(FOLDER), &shortcut);
    let mut app = App::new_cpu_preview();
    app.open_project(&shortcut.join("edit.bsproject")).unwrap();
    assert_eq!(app.project_path(), Some(root.actual("edit.bsproject")));
    app.set_project_doc("note", "second".into()).unwrap();
    app.save_project().unwrap();
    assert_eq!(
        saved_note(&root.actual("edit.bsproject")).as_deref(),
        Some("second")
    );
    unlink(&shortcut);
}

#[test]
fn a_link_retargeted_after_opening_does_not_move_the_work() {
    let root = Root::new();
    let mut app = root.opened();
    // The link now leads to another folder with a project of the same name.
    let other = root.base.join("other");
    copy_tree(&root.real, &other);
    unlink(&root.via);
    link(&other, &root.via);
    let before = contents(&other);

    app.set_project_doc("note", "second".into()).unwrap();
    app.save_project().unwrap();
    let mut recovery = Recovery::new(&app.project_path().unwrap());
    app.set_project_doc("note", "third".into()).unwrap();
    recovery.checkpoint(&app).unwrap();

    assert!(contents(&other) == before, "wrote into the new folder");
    assert!(recovery.path().unwrap().starts_with(&root.real));
    assert_eq!(
        saved_note(&root.actual("edit.bsproject")).as_deref(),
        Some("second")
    );
}

#[test]
fn a_link_that_appears_in_the_opened_folder_stops_the_work() {
    let root = Root::new();
    let mut app = root.opened();
    let other = root.base.join("other");
    copy_tree(&root.real, &other);
    let moved = root.base.join("moved");
    fs::rename(&root.real, &moved).unwrap();
    link(&other, &root.real);
    let before = (contents(&moved), contents(&other));

    app.set_project_doc("note", "second".into()).unwrap();
    let project = app.project_path().unwrap();
    for error in [
        app.save_project().unwrap_err(),
        app.save_project_as(&project).unwrap_err(),
        app.save_session_to_path(&project).unwrap_err(),
        Recovery::new(&project).checkpoint(&app).unwrap_err(),
    ] {
        assert!(error.contains("links refused"), "{error}");
    }
    assert!(
        (contents(&moved), contents(&other)) == before,
        "wrote after the folder was replaced"
    );
    unlink(&root.real);
}

#[test]
fn a_recovery_copy_from_a_crash_opens_through_a_linked_folder() {
    let root = Root::new();
    let mut app = root.opened();
    app.set_project_doc("note", "unsaved".into()).unwrap();
    let mut recovery = Recovery::new(&app.project_path().unwrap());
    recovery.checkpoint(&app).unwrap();
    let copy = recovery.path().unwrap().to_path_buf();
    assert!(copy.starts_with(&root.real), "{}", copy.display());
    // A crash: nothing retires the copy.
    drop(app);

    let named = root.named(copy.file_name().unwrap().to_str().unwrap());
    let mut app = App::new_cpu_preview();
    app.load_session_from_path(&named).unwrap();
    assert_eq!(app.project_path(), Some(copy.clone()));
    assert_eq!(app.project_doc("note").as_deref(), Some("unsaved"));
    app.save_project().unwrap();
    assert_eq!(saved_note(&copy).as_deref(), Some("unsaved"));
}

#[cfg(unix)]
#[test]
fn links_among_the_project_files_are_still_refused_below_a_linked_folder() {
    let root = Root::new();
    drop(root.opened());
    let outside = root.base.join("outside.bsproject");
    fs::copy(root.actual("edit.bsproject"), &outside).unwrap();
    let before = fs::read(&outside).unwrap();
    link(&outside, &root.actual("alias.bsproject"));

    let mut app = App::new_cpu_preview();
    let error = app
        .open_project(&root.named("alias.bsproject"))
        .unwrap_err();
    assert!(error.contains("links refused"), "{error}");
    let error = app
        .save_project_as(&root.named("alias.bsproject"))
        .unwrap_err();
    assert!(error.contains("links refused"), "{error}");
    let destination = root.via.join("copy");
    let error = export_portable_project(&root.named("alias.bsproject"), &destination).unwrap_err();
    assert!(error.contains("links refused"), "{error}");
    assert!(!destination.exists());
    assert_eq!(fs::read(&outside).unwrap(), before);
}

fn player() -> &'static Path {
    workspace_bin::build("game-runtime", "broadsword-game")
}

#[test]
fn game_packages_and_movies_are_written_through_a_linked_folder() {
    let root = Root::new();
    let mut app = root.opened();

    app.export_portable_game_package(&root.via.join("game"), Some(player()))
        .unwrap();
    verify_portable_game_package(&root.real.join("game")).unwrap();

    let job = app
        .start_game_package_to_folder(&root.via.join("boxed"), false, Some(player()))
        .unwrap();
    let start = Instant::now();
    while !app.bg_pool.job_info(job).unwrap().completed {
        assert!(
            start.elapsed() < Duration::from_secs(240),
            "package stalled"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    app.step_and_render().unwrap();
    verify_portable_game_package(&root.real.join("boxed")).unwrap();

    app.export_media_mp4(&root.via.join("preview.mp4"), 2)
        .unwrap();
    assert!(root.real.join("preview.mp4").is_file());
    app.deliver_media_4k(&root.via.join("delivered.mp4"), Some(0..1))
        .unwrap();
    assert!(root.real.join("delivered.mp4").is_file());
}

fn run(program: &str, args: &[&std::ffi::OsStr]) {
    let output = Command::new(program).args(args).output().unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn the_command_line_accepts_a_linked_folder() {
    let root = Root::new();
    drop(root.opened());
    player();
    let studio = env!("CARGO_BIN_EXE_broadsword-studio");
    let session = root.named("edit.bsproject");
    let script = root.base.join("save.bs");
    fs::write(&script, "project_save\n").unwrap();

    run(
        studio,
        &[
            "--session".as_ref(),
            session.as_ref(),
            "--script".as_ref(),
            script.as_ref(),
        ],
    );
    run(
        studio,
        &[
            "--export-portable-project".as_ref(),
            session.as_ref(),
            root.via.join("copy").as_ref(),
        ],
    );
    assert!(root.real.join("copy/edit.bsproject").is_file());
    run(
        studio,
        &[
            "--package-game".as_ref(),
            root.via.join("game").as_ref(),
            "--session".as_ref(),
            session.as_ref(),
        ],
    );
    verify_portable_game_package(&root.real.join("game")).unwrap();
    run(
        studio,
        &[
            "--export-deliverables".as_ref(),
            root.via.join("deliverables").as_ref(),
            "--session".as_ref(),
            session.as_ref(),
        ],
    );
    assert!(root.real.join("deliverables").is_dir());
}
