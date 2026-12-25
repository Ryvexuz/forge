//! Only a project's current index and the actual file together identify
//! overwritable live output. Two projects can share the same output stem.
use crate::scratch;

use desktop_studio::DesktopStudioApp as App;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::Barrier,
    thread,
};

const RUN: &str = "geo_live_terrain ridge";
const DIR: &str = "site_artifacts/live/geo/ridge";
const METADATA: &str = "site_artifacts/live/geo/ridge/ridge_metadata.json";

struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        Self(scratch::create_dir(std::env::temp_dir(), "live-conflicts"))
    }

    fn project(&self, name: &str) -> App {
        let mut app = App::new_cpu_preview();
        app.save_project_as(&self.0.join(name)).unwrap();
        app
    }

    fn saved_terrain(&self) -> App {
        let mut app = self.project("site.bssession");
        let first = app.run_script_text(RUN).unwrap().queries.remove(0).1;
        assert!(
            first.contains("Save the project") && first.contains("unowned"),
            "{first}"
        );
        assert!(
            app.mode_status.contains("Save the project"),
            "{}",
            app.mode_status
        );
        app.save_project().unwrap();
        assert_eq!(app.check_project_artifacts().unwrap().intact, 4);
        app
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn snapshot(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut entries = BTreeMap::new();
    for entry in fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            entries.extend(snapshot(&path));
            entries.insert(path, None);
        } else {
            let contents = fs::read(&path).unwrap();
            entries.insert(path, Some(contents));
        }
    }
    entries
}

fn refused(app: &mut App, root: &Path) -> String {
    let before = snapshot(root);
    let index = app.artifact_index().unwrap();
    let db = app.workspace.context.doc.db.clone();
    let error = app.run_script_text(RUN).expect_err("live output conflict");
    assert!(
        snapshot(root) == before,
        "file or folder changed on refusal"
    );
    assert_eq!(app.artifact_index().unwrap(), index);
    let current = &app.workspace.context.doc.db;
    assert_eq!(current.asset_count(), db.asset_count());
    for record in db.records() {
        assert_eq!(current.get(record.id), Some(record));
        assert_eq!(current.dependencies(record.id), db.dependencies(record.id));
        assert_eq!(current.provenance(record.id), db.provenance(record.id));
    }
    error
}

#[test]
fn a_same_stem_project_cannot_adopt_another_projects_files() {
    let dir = Folder::new();
    let mut owner = dir.project("site.bs");
    owner.run_script_text(RUN).unwrap();
    owner.save_project().unwrap();
    let mut other = dir.project("site.bssession");
    assert!(other.artifact_index().unwrap().is_empty());
    // The same preset produces identical bytes. It still grants no ownership.
    let err = refused(&mut other, &dir.0);
    assert!(err.contains("unowned") && err.contains(DIR), "{err}");
    other.workspace.interactive.geo.cycle_preset();
    assert!(refused(&mut other, &dir.0).contains("unowned"));
    assert_eq!(owner.check_project_artifacts().unwrap().intact, 4);
}

#[test]
fn an_unindexed_last_target_blocks_the_whole_run_and_a_retry_is_clean() {
    let dir = Folder::new();
    let mut app = dir.project("site.bssession");
    let metadata = dir.0.join(METADATA);
    fs::create_dir_all(metadata.parent().unwrap()).unwrap();
    fs::write(&metadata, b"other project").unwrap();
    fs::write(dir.0.join(DIR).join("notes"), b"unrelated").unwrap();
    let error = refused(&mut app, &dir.0);
    assert!(
        error.contains("unowned") && error.contains("ridge_metadata.json"),
        "{error}"
    );
    fs::rename(&metadata, dir.0.join("saved-notes")).unwrap();
    app.run_script_text(RUN).unwrap();
    assert_eq!(app.check_project_artifacts().unwrap().intact, 4);
    assert_eq!(
        fs::read(dir.0.join("saved-notes")).unwrap(),
        b"other project"
    );
    assert_eq!(
        fs::read(dir.0.join(DIR).join("notes")).unwrap(),
        b"unrelated"
    );
}

#[test]
fn same_size_edits_and_foreign_uris_are_never_overwritten() {
    let dir = Folder::new();
    let mut app = dir.saved_terrain();
    let metadata = dir.0.join(METADATA);
    let mut bytes = fs::read(&metadata).unwrap();
    bytes[0] ^= 1;
    fs::write(&metadata, &bytes).unwrap();
    app.workspace.interactive.geo.cycle_preset();
    let error = refused(&mut app, &dir.0);
    assert!(
        error.contains("changed") && error.contains("ridge_metadata.json"),
        "{error}"
    );

    bytes[0] ^= 1;
    fs::write(&metadata, &bytes).unwrap();
    let mut index = app.artifact_index().unwrap();
    let uri = index.by_path(METADATA).unwrap().uri().to_owned();
    index.remove(&uri).unwrap();
    index
        .insert_file(&dir.0, "other://owner/metadata.json", METADATA)
        .unwrap();
    app.set_artifact_index(index).unwrap();
    let error = refused(&mut app, &dir.0);
    assert!(error.contains("other://owner/metadata.json"), "{error}");
}

#[test]
fn valid_reruns_repair_missing_files_and_warn_before_an_older_save_goes_stale() {
    let dir = Folder::new();
    let mut app = dir.saved_terrain();
    let original = app.artifact_index().unwrap();
    let path = dir.0.join("site.bssession");
    let project_bytes = fs::read(&path).unwrap();
    fs::remove_file(dir.0.join(METADATA)).unwrap();
    let repeated = app.run_script_text(RUN).unwrap().queries.remove(0).1;
    assert!(
        repeated.contains(&format!("files=4;dir={DIR}")),
        "{repeated}"
    );
    assert!(!repeated.contains("warning="), "{repeated}");
    assert_eq!(app.artifact_index().unwrap(), original);
    assert_eq!(app.check_project_artifacts().unwrap().intact, 4);

    app.workspace.interactive.geo.cycle_preset();
    let changed = app.run_script_text(RUN).unwrap().queries.remove(0).1;
    assert!(changed.contains(&format!("files=4;dir={DIR}")), "{changed}");
    assert!(
        changed.contains("warning=") && changed.contains("Older saves"),
        "{changed}"
    );
    assert!(
        app.mode_status.contains("Older saves"),
        "{}",
        app.mode_status
    );
    assert_eq!(fs::read(&path).unwrap(), project_bytes);
    assert_ne!(app.artifact_index().unwrap(), original);
    assert_eq!(app.check_project_artifacts().unwrap().intact, 4);

    // Discard/reopen uses the old index. Its hashes cannot authorize changing
    // the new outputs. Saving the current revision brings them back in sync.
    let mut reopened = App::new_cpu_preview();
    let stale = reopened.open_project_checked(&path).unwrap();
    assert!(!stale.is_clean());
    assert_eq!(reopened.artifact_index().unwrap(), original);
    assert!(refused(&mut reopened, &dir.0).contains("changed"));
    app.save_project().unwrap();
    let mut fresh = App::new_cpu_preview();
    assert_eq!(fresh.open_project_checked(&path).unwrap().intact, 4);
    assert_eq!(
        fresh.artifact_index().unwrap(),
        app.artifact_index().unwrap()
    );
    fresh.run_script_text(RUN).unwrap();
    assert!(fresh.check_project_artifacts().unwrap().is_clean());
}

#[test]
fn only_one_publisher_can_replace_the_same_observed_revision() {
    let dir = Folder::new();
    let original = dir.saved_terrain().artifact_index().unwrap();
    let path = dir.0.join("site.bssession");
    let barrier = Barrier::new(2);
    let publish = |delta| {
        let mut app = App::new_cpu_preview();
        app.load_session_from_path(&path).unwrap();
        app.workspace.interactive.geo.adjust_elevation(delta);
        barrier.wait();
        let result = app.run_script_text(RUN).map(|_| ());
        (result, app.artifact_index().unwrap())
    };
    let results = thread::scope(|scope| {
        let a = scope.spawn(|| publish(5.0));
        let b = scope.spawn(|| publish(15.0));
        [a.join().unwrap(), b.join().unwrap()]
    });
    assert_eq!(results.iter().filter(|(r, _)| r.is_ok()).count(), 1);
    for (result, index) in results {
        match result {
            Ok(()) => {
                assert_ne!(index, original);
                assert_eq!(index.verify(&dir.0).unwrap().intact, 4);
            }
            Err(error) => {
                assert!(error.contains("changed"), "{error}");
                assert_eq!(index, original);
            }
        }
    }
    assert_eq!(
        fs::read_dir(dir.0.join(DIR).parent().unwrap())
            .unwrap()
            .count(),
        1
    );
}
