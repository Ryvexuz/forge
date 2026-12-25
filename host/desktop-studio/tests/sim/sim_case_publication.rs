//! The public Sim adapter must protect the same state as its live caller.
use crate::scratch;

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use asset_db::{AssetDb, AssetKind, ProvenanceRecord, SubscriberId};
use desktop_studio::{
    DesktopStudioApp,
    live_runs::sim_case::{SimCaseAdapterError, SimCaseSpec, run_sim_case},
};
use foundation::sha256::sha256_hex;

const PROFILE: &str = "sim://live_case/beam/profile.csv";
const MANIFEST: &str = "sim://live_case/beam/case_manifest.json";
const BEAM: &str = "sim://live_case/beam/beam_solution.json";

struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        let path = scratch::create_dir(std::env::temp_dir(), "sim-publication");
        fs::write(path.join("notes"), b"unrelated").unwrap();
        Self(path)
    }

    fn prior_files(&self, dir: &Path) {
        fs::create_dir_all(dir.join("other")).unwrap();
        fs::write(dir.join("other/data"), b"untouched").unwrap();
        fs::write(dir.join("beam_solution.json"), b"earlier solve").unwrap();
        fs::write(dir.join("case_manifest.json"), b"earlier manifest").unwrap();
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn spec() -> SimCaseSpec {
    SimCaseSpec {
        name: "beam".to_owned(),
        preset_idx: 0,
        supported_strip: false,
        load_kn: 12.0,
        stiffness_gpa: 200.0,
        length_m: 2.0,
        check_mesh: false,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Entry {
    Dir,
    File(Vec<u8>),
    Link(PathBuf),
}

fn tree(root: &Path) -> BTreeMap<PathBuf, Entry> {
    let mut result = BTreeMap::new();
    for child in fs::read_dir(root).unwrap() {
        let path = child.unwrap().path();
        let entry = if path.is_symlink() {
            Entry::Link(fs::read_link(&path).unwrap())
        } else if path.is_dir() {
            result.extend(tree(&path));
            Entry::Dir
        } else {
            Entry::File(fs::read(&path).unwrap())
        };
        result.insert(path, entry);
    }
    result
}

fn seed(db: &mut AssetDb, cycle: bool) -> SubscriberId {
    let subscriber = db.subscribe("initial + publication", None);
    let mut put = |uri: &str| {
        db.upsert(
            uri,
            AssetKind::Generic,
            format!("previous {uri}").into_bytes(),
            BTreeMap::from([("source".to_owned(), "prior".to_owned())]),
        )
    };
    let unrelated = put("other://notes");
    let profile = put(PROFILE);
    let manifest = put(MANIFEST);
    db.set_provenance(
        profile,
        ProvenanceRecord::new("sim", "1", "previous", vec![], BTreeMap::new()),
    )
    .unwrap();
    db.add_dependency(unrelated, profile).unwrap();
    if cycle {
        // The manifest's first edge to the new beam succeeds. Its second
        // edge to the profile closes this cycle and must abort everything.
        db.add_dependency(profile, manifest).unwrap();
    }
    subscriber
}

fn unchanged(db: &mut AssetDb, mut prior: AssetDb, subscriber: SubscriberId) {
    assert_eq!(db.asset_count(), prior.asset_count());
    for record in prior.records() {
        let id = record.id;
        assert_eq!(db.get(id), Some(record));
        assert_eq!(db.get_by_uri(&record.uri), Some(record));
        assert_eq!(db.dependencies(id), prior.dependencies(id));
        assert_eq!(db.dependents(id), prior.dependents(id));
        assert_eq!(db.provenance(id), prior.provenance(id));
    }
    assert_eq!(db.drain_events(subscriber), prior.drain_events(subscriber));
    assert!(db.get_by_uri(BEAM).is_none());
}

fn direct_error(folder: &Folder, dir: &Path, cycle: bool) -> SimCaseAdapterError {
    let mut db = AssetDb::new();
    let subscriber = seed(&mut db, cycle);
    let before = db.clone();
    let files = tree(&folder.0);
    let err = run_sim_case(&spec(), dir, &mut db).expect_err("direct publication must fail");
    assert!(tree(&folder.0) == files, "files changed on error: {err}");
    unchanged(&mut db, before, subscriber);
    err
}

#[test]
fn direct_second_file_collision_keeps_the_first_and_all_other_bytes() {
    let folder = Folder::new();
    let dir = folder.0.join("out");
    folder.prior_files(&dir);
    fs::create_dir(dir.join("profile.csv")).unwrap();
    fs::write(dir.join("profile.csv/notes"), b"other user").unwrap();
    let err = direct_error(&folder, &dir, false);
    assert!(err.to_string().contains("profile.csv"), "{err}");
}

#[test]
fn direct_late_cycle_neither_replaces_files_nor_creates_a_new_tree() {
    let folder = Folder::new();
    let dir = folder.0.join("out");
    folder.prior_files(&dir);
    fs::write(dir.join("profile.csv"), b"old profile").unwrap();
    for out in [dir, folder.0.join("missing/parent/out")] {
        let err = direct_error(&folder, &out, true);
        assert!(matches!(err, SimCaseAdapterError::Publish(_)), "{err}");
        assert!(err.to_string().contains("cycle"), "{err}");
    }
}

#[test]
fn direct_refuses_a_file_as_output_or_parent() {
    let folder = Folder::new();
    for dir in [folder.0.join("notes"), folder.0.join("notes/child")] {
        let err = direct_error(&folder, &dir, false);
        assert!(err.to_string().contains("notes"), "{err}");
    }
}

#[cfg(unix)]
#[test]
fn direct_does_not_follow_linked_output_or_profile() {
    use std::os::unix::fs::symlink;
    let folder = Folder::new();
    let dir = folder.0.join("out");
    folder.prior_files(&dir);
    let linked = folder.0.join("linked");
    symlink(&dir, &linked).unwrap();
    let err = direct_error(&folder, &linked.join("child"), false);
    assert!(err.to_string().contains("linked"), "{err}");
    symlink(folder.0.join("notes"), dir.join("profile.csv")).unwrap();
    let err = direct_error(&folder, &dir, false);
    assert!(err.to_string().contains("profile.csv"), "{err}");
}

#[test]
fn live_second_collision_cycle_and_bad_output_leave_everything_intact() {
    for failure in ["profile.csv", "cycle", "beam"] {
        let folder = Folder::new();
        let mut app = DesktopStudioApp::new_cpu_preview();
        app.save_project_as(&folder.0.join("case.bssession"))
            .unwrap();
        let out = folder.0.join("case_artifacts/live/sim/beam");
        match failure {
            "profile.csv" => {
                folder.prior_files(&out);
                fs::create_dir(out.join("profile.csv")).unwrap();
                fs::write(out.join("profile.csv/notes"), b"foreign").unwrap();
            }
            "cycle" => folder.prior_files(&out),
            _ => {
                fs::create_dir_all(out.parent().unwrap()).unwrap();
                fs::write(&out, b"this is a file").unwrap();
            }
        }
        let subscriber = seed(&mut app.workspace.context.doc.db, failure == "cycle");
        let before = app.workspace.context.doc.db.clone();
        let index = app.artifact_index().unwrap();
        let files = tree(&folder.0);
        let err = app
            .run_sim_live_case("beam", false)
            .expect_err("live publication must fail");
        assert!(err.contains(failure), "{failure}: {err}");
        assert!(
            tree(&folder.0) == files,
            "live files changed on error: {err}"
        );
        assert_eq!(app.artifact_index().unwrap(), index);
        unchanged(&mut app.workspace.context.doc.db, before, subscriber);
    }
}

#[test]
fn live_rejects_indirect_cycles_and_only_replaces_old_ancestry_after_repair() {
    let folder = Folder::new();
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.save_project_as(&folder.0.join("case.bssession"))
        .unwrap();
    let db = &mut app.workspace.context.doc.db;
    let subscriber = seed(db, false);
    let profile = db.get_by_uri(PROFILE).unwrap().id;
    let manifest = db.get_by_uri(MANIFEST).unwrap().id;
    let parent = db.upsert(
        "other://prior",
        AssetKind::Generic,
        vec![1],
        BTreeMap::new(),
    );
    db.add_dependency(profile, parent).unwrap();
    db.add_dependency(parent, manifest).unwrap();
    let before = db.clone();
    let files = tree(&folder.0);
    let index = app.artifact_index().unwrap();
    let error = app.run_sim_live_case("beam", false).unwrap_err();
    assert!(error.contains("cycle"), "{error}");
    unchanged(&mut app.workspace.context.doc.db, before, subscriber);
    assert_eq!(tree(&folder.0), files);
    assert_eq!(app.artifact_index().unwrap(), index);

    assert!(
        app.workspace
            .context
            .doc
            .db
            .remove_dependency(parent, manifest)
    );
    app.run_sim_live_case("beam", false).unwrap();
    let db = &app.workspace.context.doc.db;
    let beam = db.get_by_uri(BEAM).unwrap().id;
    assert_eq!(db.get_by_uri(PROFILE).unwrap().id, profile);
    assert_eq!(db.get_by_uri(MANIFEST).unwrap().id, manifest);
    assert!(db.dependencies(profile).is_empty());
    assert!(db.provenance(profile).is_none());
    assert_eq!(
        db.dependencies(manifest)
            .into_iter()
            .collect::<BTreeSet<_>>(),
        BTreeSet::from([beam, profile])
    );
    assert_eq!(
        db.dependencies(db.get_by_uri("other://notes").unwrap().id),
        [profile]
    );
    assert!(app.check_project_artifacts().unwrap().is_clean());
}

#[test]
fn retry_commits_all_three_files_edges_and_events_and_preserves_unrelated_data() {
    let folder = Folder::new();
    let dir = folder.0.join("out");
    folder.prior_files(&dir);
    let mut db = AssetDb::new();
    let subscriber = seed(&mut db, true);
    let profile = db.get_by_uri(PROFILE).unwrap().id;
    let manifest = db.get_by_uri(MANIFEST).unwrap().id;
    let unrelated = db.get_by_uri("other://notes").unwrap().clone();
    let before = db.clone();
    let files = tree(&folder.0);
    let err = run_sim_case(&spec(), &dir, &mut db).unwrap_err();
    assert!(err.to_string().contains("cycle"), "{err}");
    unchanged(&mut db, before, subscriber);
    assert!(tree(&folder.0) == files);
    assert!(db.remove_dependency(profile, manifest));

    let report = run_sim_case(&spec(), &dir, &mut db).unwrap();
    assert_eq!(report.manifest.asset_id, manifest);
    assert_eq!(report.profile_csv.asset_id, profile);
    let beam = report.beam_solution.asset_id;
    let dependencies: BTreeSet<_> = db.dependencies(manifest).into_iter().collect();
    assert_eq!(dependencies, BTreeSet::from([beam, profile]));
    for output in [&report.beam_solution, &report.profile_csv, &report.manifest] {
        let record = db.get_by_uri(&output.uri).unwrap();
        let bytes = fs::read(&output.path).unwrap();
        assert_eq!(record.id, output.asset_id);
        assert_eq!(record.payload.as_slice(), bytes.as_slice());
        assert_eq!(bytes.len() as u64, output.bytes);
        assert_eq!(sha256_hex(&bytes), output.sha256);
    }
    let changed: BTreeSet<_> = db
        .drain_events(subscriber)
        .into_iter()
        .filter(|event| !event.is_transitive)
        .map(|event| event.id)
        .collect();
    assert_eq!(changed, BTreeSet::from([beam, profile, manifest]));
    assert_eq!(db.get(unrelated.id), Some(&unrelated));
    assert_eq!(db.dependencies(unrelated.id), [profile]);
    assert_eq!(fs::read(dir.join("other/data")).unwrap(), b"untouched");
    assert_eq!(fs::read_dir(dir).unwrap().count(), 4);
}
