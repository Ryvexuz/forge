//! `.bsproject` is the opt-in project layout: a root file beside
//! content-addressed members in `assets/`. `.bssession` stays one file.
use crate::scratch;
use foundation::path::Canonical as _;

use desktop_studio::{
    DesktopStudioApp as App,
    session::{StudioSessionData, export_portable_project},
};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

const HEADER: &[u8] = b"BSPROJECT 1\n";
const NOTES: &str = "first field note\r\nZürich 東京\n\0trailing";
const PLAN: &str = "second plan, kept by a studio this build does not know";

struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        Self(
            scratch::create_dir(
                foundation::native::resolve_scratch_dir(None),
                "project-members",
            )
            .canonical()
            .unwrap(),
        )
    }

    /// A project file in its own directory, so no two share `assets/`.
    fn project(&self, dir: &str, name: &str) -> PathBuf {
        let dir = self.0.join(dir);
        fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn data(docs: &[(&str, &str)]) -> StudioSessionData {
    let mut data = StudioSessionData::from_text("BSSESSION 1\n").unwrap();
    for (name, text) in docs {
        data.set_studio_doc(name, (*text).to_owned()).unwrap();
    }
    data
}

fn hash(bytes: &[u8]) -> String {
    foundation::sha256::sha256(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn member(project: &Path, payload: &str) -> PathBuf {
    project
        .parent()
        .unwrap()
        .join("assets")
        .join(hash(payload.as_bytes()))
}

/// Every file and directory under `dir`, by relative path. Directories have no bytes.
fn tree(dir: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let key = path.strip_prefix(root).unwrap().to_owned();
            if path.is_dir() {
                out.insert(key, None);
                walk(root, &path, out);
            } else {
                out.insert(key, Some(fs::read(&path).unwrap()));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

fn assert_members_match_their_names(project: &Path) {
    let assets = project.parent().unwrap().join("assets");
    for entry in fs::read_dir(assets).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap().to_owned();
        assert_eq!(name, hash(&fs::read(&path).unwrap()), "{}", path.display());
    }
}

fn assert_docs(app: &App, notes: &str, plan: &str) {
    assert_eq!(app.project_doc("lab_notes").as_deref(), Some(notes));
    assert_eq!(app.project_doc("lab_plan").as_deref(), Some(plan));
}

fn app_with_docs() -> App {
    let mut app = App::new_cpu_preview();
    app.set_project_doc("lab_notes", NOTES.into()).unwrap();
    app.set_project_doc("lab_plan", PLAN.into()).unwrap();
    app
}

#[test]
fn bssession_stays_one_file_and_converts_without_losing_documents() {
    let dir = Folder::new();
    let legacy = dir.project("legacy", "scene.bssession");
    let original = data(&[("lab_notes", NOTES), ("lab_plan", PLAN)]);
    original.save_to_path(&legacy).unwrap();
    assert_eq!(fs::read(&legacy).unwrap(), original.to_text().as_bytes());
    assert_eq!(tree(legacy.parent().unwrap()).len(), 1);

    let loaded = StudioSessionData::load_from_path(&legacy).unwrap();
    let project = dir.project("opted-in", "scene.bsproject");
    loaded.save_to_path(&project).unwrap();
    assert!(fs::read(&project).unwrap().starts_with(HEADER));
    assert!(StudioSessionData::load_from_path(&project).unwrap() == original);
    assert_eq!(fs::read(&legacy).unwrap(), original.to_text().as_bytes());

    let back = dir.project("back", "scene.bssession");
    StudioSessionData::load_from_path(&project)
        .unwrap()
        .save_to_path(&back)
        .unwrap();
    assert_eq!(fs::read(&back).unwrap(), original.to_text().as_bytes());
    assert_eq!(tree(back.parent().unwrap()).len(), 1);
}

#[test]
fn identical_documents_share_one_raw_member() {
    let dir = Folder::new();
    let project = dir.project("shared", "scene.bsproject");
    let original = data(&[
        ("lab_notes", NOTES),
        ("lab_copy", NOTES),
        ("lab_plan", PLAN),
    ]);
    original.save_to_path(&project).unwrap();

    assert_eq!(fs::read(member(&project, NOTES)).unwrap(), NOTES.as_bytes());
    assert_eq!(fs::read(member(&project, PLAN)).unwrap(), PLAN.as_bytes());
    assert_members_match_their_names(&project);
    let copies = tree(project.parent().unwrap())
        .values()
        .filter(|bytes| bytes.as_deref() == Some(NOTES.as_bytes()))
        .count();
    assert_eq!(copies, 1);
    let root = String::from_utf8_lossy(&fs::read(&project).unwrap()).into_owned();
    assert!(!root.contains("first field note"), "payload stored inline");
    assert!(StudioSessionData::load_from_path(&project).unwrap() == original);
}

#[test]
fn changing_and_removing_documents_never_rewrites_a_member() {
    let dir = Folder::new();
    let project = dir.project("edit", "scene.bsproject");
    let mut current = data(&[
        ("lab_notes", NOTES),
        ("lab_copy", NOTES),
        ("lab_plan", PLAN),
    ]);
    current.save_to_path(&project).unwrap();

    current
        .set_studio_doc("lab_notes", "revised note".into())
        .unwrap();
    current.save_to_path(&project).unwrap();
    assert!(StudioSessionData::load_from_path(&project).unwrap() == current);
    assert_eq!(
        fs::read(member(&project, "revised note")).unwrap(),
        b"revised note"
    );
    // The other name still refers to the shared payload.
    assert_eq!(fs::read(member(&project, NOTES)).unwrap(), NOTES.as_bytes());
    assert_members_match_their_names(&project);

    current.remove_studio_doc("lab_copy");
    current.remove_studio_doc("lab_plan");
    current.save_to_path(&project).unwrap();
    let loaded = StudioSessionData::load_from_path(&project).unwrap();
    assert!(loaded == current);
    assert_eq!(loaded.studio_doc("lab_copy"), None);
    assert_eq!(loaded.studio_doc("lab_plan"), None);
    assert_members_match_their_names(&project);
}

#[test]
fn damaged_projects_are_refused_without_being_touched() {
    let dir = Folder::new();
    type Damage = fn(&Path);
    let cases: [(&str, Damage); 5] = [
        ("changed-member", |project| {
            let path = member(project, NOTES);
            let mut bytes = fs::read(&path).unwrap();
            bytes[0] ^= 1;
            fs::write(path, bytes).unwrap();
        }),
        ("missing-member", |project| {
            fs::remove_file(member(project, NOTES)).unwrap();
        }),
        ("truncated-root", |project| {
            let bytes = fs::read(project).unwrap();
            fs::write(project, &bytes[..bytes.len() - 1]).unwrap();
        }),
        ("extended-root", |project| {
            let mut bytes = fs::read(project).unwrap();
            bytes.extend_from_slice(b"unexpected\n");
            fs::write(project, bytes).unwrap();
        }),
        ("future-version", |project| {
            let mut bytes = fs::read(project).unwrap();
            bytes[HEADER.len() - 2] = b'2';
            fs::write(project, bytes).unwrap();
        }),
    ];
    for (name, damage) in cases {
        let project = dir.project(name, "scene.bsproject");
        data(&[("lab_notes", NOTES), ("lab_plan", PLAN)])
            .save_to_path(&project)
            .unwrap();
        damage(&project);
        let before = tree(project.parent().unwrap());
        assert!(
            StudioSessionData::load_from_path(&project).is_err(),
            "{name} loaded"
        );
        assert_eq!(tree(project.parent().unwrap()), before, "{name}");

        let exported = dir.0.join(format!("{name}-export"));
        let siblings = tree(&dir.0);
        assert!(
            export_portable_project(&project, &exported).is_err(),
            "{name} exported"
        );
        assert!(!exported.exists(), "{name} published a destination");
        assert_eq!(tree(&dir.0), siblings, "{name} left files behind");
    }
}

#[test]
fn an_exported_folder_opens_after_moving_without_the_source_or_neighbors() {
    let dir = Folder::new();
    let project = dir.project("source", "scene.bsproject");
    let mut current = data(&[("lab_notes", "superseded note"), ("lab_plan", PLAN)]);
    current.save_to_path(&project).unwrap();
    current.set_studio_doc("lab_notes", NOTES.into()).unwrap();
    current.save_to_path(&project).unwrap();
    let source = project.parent().unwrap().to_owned();
    fs::write(source.join("private.txt"), "neighbor").unwrap();
    fs::write(source.join("assets").join("stray.bin"), "stray").unwrap();
    fs::write(member(&project, "never referenced"), "never referenced").unwrap();
    let before = tree(&source);

    let destination = dir.0.join("portable");
    let exported = export_portable_project(&project, &destination).unwrap();
    assert_eq!(tree(&source), before, "export changed its source");
    assert!(exported.starts_with(&destination));
    assert_eq!(exported.extension().unwrap(), "bsproject");
    assert!(!destination.join("private.txt").exists());
    assert!(!destination.join("assets/stray.bin").exists());
    assert!(!member(&exported, "never referenced").exists());
    assert!(!member(&exported, "superseded note").exists());
    assert_members_match_their_names(&exported);

    let moved = dir.0.join("moved elsewhere");
    fs::rename(&destination, &moved).unwrap();
    fs::remove_dir_all(&source).unwrap();
    let relocated = moved.join(exported.strip_prefix(&destination).unwrap());
    assert!(StudioSessionData::load_from_path(&relocated).unwrap() == current);
    let mut app = App::new_cpu_preview();
    app.open_project(&relocated).unwrap();
    assert_docs(&app, NOTES, PLAN);
}

#[test]
fn export_never_reuses_an_existing_destination() {
    let dir = Folder::new();
    let project = dir.project("source", "scene.bsproject");
    data(&[("lab_notes", NOTES)])
        .save_to_path(&project)
        .unwrap();

    let empty = dir.0.join("empty");
    fs::create_dir(&empty).unwrap();
    let occupied = dir.0.join("occupied");
    fs::create_dir(&occupied).unwrap();
    fs::write(occupied.join("scene.bsproject"), "someone else's").unwrap();
    let file = dir.0.join("file");
    fs::write(&file, "keep me").unwrap();

    let before = tree(&dir.0);
    for destination in [&empty, &occupied, &file] {
        assert!(
            export_portable_project(&project, destination).is_err(),
            "reused {}",
            destination.display()
        );
        assert_eq!(tree(&dir.0), before);
    }
}

#[test]
fn a_blocked_member_keeps_the_previous_project_published() {
    let dir = Folder::new();
    let project = dir.project("existing", "scene.bsproject");
    let previous = data(&[("lab_notes", NOTES)]);
    previous.save_to_path(&project).unwrap();
    let root = fs::read(&project).unwrap();
    fs::create_dir(member(&project, PLAN)).unwrap();

    let next = data(&[("lab_notes", "revised note"), ("lab_plan", PLAN)]);
    assert!(next.save_to_path(&project).is_err());
    assert_eq!(fs::read(&project).unwrap(), root);
    assert!(StudioSessionData::load_from_path(&project).unwrap() == previous);

    let fresh = dir.project("fresh", "scene.bsproject");
    fs::write(fresh.parent().unwrap().join("assets"), "not a folder").unwrap();
    assert!(next.save_to_path(&fresh).is_err());
    assert!(!fresh.exists(), "published a root without its members");
}

#[test]
fn desktop_save_open_and_save_as_carry_members_with_each_project() {
    let dir = Folder::new();
    let first = dir.project("first", "scene.bsproject");
    let mut app = app_with_docs();
    assert_eq!(app.save_project_as(&first).unwrap(), first);
    assert!(fs::read(&first).unwrap().starts_with(HEADER));
    assert_eq!(fs::read(member(&first, NOTES)).unwrap(), NOTES.as_bytes());

    let mut cold = App::new_cpu_preview();
    cold.open_project(&first).unwrap();
    assert_docs(&cold, NOTES, PLAN);
    cold.set_project_doc("lab_notes", "revised note".into())
        .unwrap();
    cold.save_project().unwrap();
    let first_tree = tree(first.parent().unwrap());

    let second = dir.project("second", "copy.bsproject");
    cold.save_project_as(&second).unwrap();
    assert_eq!(cold.project_path().as_deref(), Some(second.as_path()));
    assert_eq!(tree(first.parent().unwrap()), first_tree);
    assert_members_match_their_names(&second);

    cold.set_project_doc("lab_plan", "only in the copy".into())
        .unwrap();
    cold.save_project().unwrap();
    assert_eq!(tree(first.parent().unwrap()), first_tree);
    fs::remove_dir_all(first.parent().unwrap()).unwrap();

    let legacy = dir.project("legacy", "copy.bssession");
    cold.save_project_as(&legacy).unwrap();
    assert!(fs::read(&legacy).unwrap().starts_with(b"BSSESSION "));
    assert_eq!(tree(legacy.parent().unwrap()).len(), 1);

    for path in [&second, &legacy] {
        let mut reopened = App::new_cpu_preview();
        reopened.open_project(path).unwrap();
        assert_docs(&reopened, "revised note", "only in the copy");
    }
}

#[test]
fn a_stale_desktop_save_cannot_replace_a_newer_project() {
    let dir = Folder::new();
    let project = dir.project("shared", "scene.bsproject");
    app_with_docs().save_project_as(&project).unwrap();
    let mut first = App::new_cpu_preview();
    first.open_project(&project).unwrap();
    let mut second = App::new_cpu_preview();
    second.open_project(&project).unwrap();

    first
        .set_project_doc("lab_notes", "their note".into())
        .unwrap();
    first.save_project().unwrap();
    let root = fs::read(&project).unwrap();
    second
        .set_project_doc("lab_plan", "my stale plan".into())
        .unwrap();
    assert!(second.save_project().is_err());
    assert_eq!(fs::read(&project).unwrap(), root);
    assert_docs(&second, NOTES, "my stale plan");

    // Closing the stale editor saves a recovery copy, which reads the same
    // assets folder. The message has to say so.
    let mut recovery = desktop_studio::session::recovery::Recovery::new(&project);
    let message = recovery.finish(&second).unwrap_err();
    assert!(message.contains("Keep the assets folder"), "{message}");
    let copy = StudioSessionData::load_from_path(recovery.path().unwrap()).unwrap();
    assert_eq!(copy.studio_doc("lab_plan"), Some("my stale plan"));

    let mut cold = App::new_cpu_preview();
    cold.open_project(&project).unwrap();
    assert_docs(&cold, "their note", PLAN);
}

#[test]
fn a_failed_open_or_save_as_leaves_the_live_project_in_place() {
    let dir = Folder::new();
    let live = dir.project("live", "scene.bsproject");
    let mut app = app_with_docs();
    app.save_project_as(&live).unwrap();
    let live_tree = tree(live.parent().unwrap());
    let captured = app.capture_project().unwrap().to_text();

    let broken = dir.project("broken", "scene.bsproject");
    data(&[("lab_notes", "damaged note")])
        .save_to_path(&broken)
        .unwrap();
    fs::remove_file(member(&broken, "damaged note")).unwrap();
    assert!(app.open_project(&broken).is_err());
    assert_eq!(app.project_path().as_deref(), Some(live.as_path()));
    assert_eq!(app.capture_project().unwrap().to_text(), captured);

    let occupied = dir.project("occupied", "scene.bsproject");
    data(&[("lab_notes", "another project")])
        .save_to_path(&occupied)
        .unwrap();
    let occupied_tree = tree(occupied.parent().unwrap());
    assert!(app.save_project_as(&occupied).is_err());
    assert_eq!(tree(occupied.parent().unwrap()), occupied_tree);

    let blocked = dir.project("blocked", "scene.bsproject");
    fs::write(blocked.parent().unwrap().join("assets"), "not a folder").unwrap();
    assert!(app.save_project_as(&blocked).is_err());
    assert!(!blocked.exists());

    assert_eq!(app.project_path().as_deref(), Some(live.as_path()));
    assert_eq!(app.capture_project().unwrap().to_text(), captured);
    assert_eq!(tree(live.parent().unwrap()), live_tree);

    app.set_project_doc("lab_notes", "after the failures".into())
        .unwrap();
    app.save_project().unwrap();
    let mut cold = App::new_cpu_preview();
    cold.open_project(&live).unwrap();
    assert_docs(&cold, "after the failures", PLAN);
}

#[test]
fn large_members_share_blocks_and_recover_across_utf8_boundaries() {
    use desktop_studio::session::recovery::Recovery;
    let dir = Folder::new();
    let project = dir.project("large", "scene.bsproject");
    let mut app = App::new_cpu_preview();
    app.save_project_as(&project).unwrap();
    let block = "x".repeat(128 * 1024);
    let body = format!("{}{}東京", block.repeat(32), "z".repeat(block.len() - 1));
    app.set_project_doc("notes", body.clone()).unwrap();
    app.set_project_doc("other", format!("{body}!")).unwrap();
    app.save_project().unwrap();
    assert!(member(&project, &block).is_file());
    let mut cold = App::new_cpu_preview();
    cold.open_project(&project).unwrap();
    assert_eq!(
        cold.capture_project().unwrap().studio_doc("notes"),
        Some(body.as_str())
    );
    let legacy = dir.project("legacy", "too-big.bssession");
    assert!(cold.save_project_as(&legacy).is_err());
    assert!(!legacy.exists());
    cold.set_project_doc("pending", "after save".into())
        .unwrap();
    let mut recovery = Recovery::new(&project);
    recovery.checkpoint(&cold).unwrap();
    let copy = recovery.path().unwrap();
    assert_eq!(copy.extension().unwrap(), "bsproject");
    let restored = StudioSessionData::load_from_path(copy).unwrap();
    assert_eq!(restored.studio_doc("pending"), Some("after save"));
    assert_eq!(restored.studio_doc("notes"), Some(body.as_str()));
    assert!(
        StudioSessionData::load_from_path(&project)
            .unwrap()
            .studio_doc("pending")
            .is_none()
    );
    fs::write(member(&project, &block), "y".repeat(block.len())).unwrap();
    assert!(StudioSessionData::load_from_path(&project).is_err());
}

#[test]
fn portable_cli_exports_from_an_unrelated_working_directory() {
    let dir = Folder::new();
    let project = dir.project("source folder", "scene.bsproject");
    data(&[("notes", NOTES)]).save_to_path(&project).unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_broadsword-studio"))
        .current_dir(&dir.0)
        .arg("--export-portable-project")
        .arg(&project)
        .arg("moved copy")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let loaded =
        StudioSessionData::load_from_path(&dir.0.join("moved copy/scene.bsproject")).unwrap();
    assert_eq!(loaded.studio_doc("notes"), Some(NOTES));
}

#[test]
fn a_valid_checksum_never_authorizes_an_unknown_version_or_path() {
    let dir = Folder::new();
    let project = dir.project("validation", "scene.bsproject");
    data(&[("notes", NOTES)]).save_to_path(&project).unwrap();
    let original = fs::read_to_string(&project).unwrap();
    let (body, _) = original.rsplit_once("project_sha256=").unwrap();
    for changed in [
        body.replace("BSPROJECT 1", "BSPROJECT 2"),
        body.replace(" assets/", " ../assets/"),
        body.replace(" assets/", " /assets/"),
        body.replace("doc=notes ", "doc=notes 0"),
        body.replace("doc=notes ", "blocks=notes "),
        format!("{body}{}\n", body.lines().last().unwrap()),
    ] {
        let root = format!("{changed}project_sha256={}\n", hash(changed.as_bytes()));
        fs::write(&project, &root).unwrap();
        assert!(
            StudioSessionData::load_from_path(&project).is_err(),
            "{root}"
        );
        assert_eq!(fs::read_to_string(&project).unwrap(), root);
    }
}

#[test]
fn only_one_concurrent_export_publishes_and_no_staging_folder_remains() {
    let dir = Folder::new();
    let a = dir.project("a", "first.bsproject");
    let b = dir.project("b", "second.bsproject");
    data(&[("notes", NOTES)]).save_to_path(&a).unwrap();
    data(&[("notes", PLAN)]).save_to_path(&b).unwrap();
    let out = dir.0.join("export");
    let start = std::sync::Barrier::new(2);
    let export = |path: &Path| {
        start.wait();
        export_portable_project(path, &out)
    };
    let (first, second) = std::thread::scope(|scope| {
        let worker = scope.spawn(|| export(&a));
        let second = export(&b);
        (worker.join().unwrap(), second)
    });
    let (file, notes) = match (first, second) {
        (Ok(path), Err(_)) => (path, NOTES),
        (Err(_), Ok(path)) => (path, PLAN),
        result => panic!("expected one published export, got {result:?}"),
    };
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 3);
    assert_eq!(fs::read_dir(&out).unwrap().count(), 2);
    assert_eq!(
        StudioSessionData::load_from_path(&file)
            .unwrap()
            .studio_doc("notes"),
        Some(notes)
    );
}

#[test]
fn retained_document_edits_removals_and_reverts_compare_with_the_saved_revision() {
    let dir = Folder::new();
    let project = dir.project("saved", "test.bsproject");
    let mut app = app_with_docs();
    app.save_project_as(&project).unwrap();
    assert!(app.dirty_documents().is_empty());
    app.set_project_doc("lab_notes", "new".into()).unwrap();
    assert!(!app.dirty_documents().is_empty());
    app.set_project_doc("lab_notes", NOTES.into()).unwrap();
    assert!(app.dirty_documents().is_empty());
    assert_eq!(app.remove_project_doc("lab_notes").as_deref(), Some(NOTES));
    assert!(!app.dirty_documents().is_empty());
    app.set_project_doc("lab_notes", NOTES.into()).unwrap();
    assert!(app.dirty_documents().is_empty());
}
