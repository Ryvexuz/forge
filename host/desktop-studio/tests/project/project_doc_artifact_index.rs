//! Integration tests for W10-L `project_docs::artifact_index`: records survive
//! save, reopen and moving the project, and files that are missing or changed
//! are reported when the project opens.

use crate::scratch;

use std::fs;
use std::path::{Path, PathBuf};

use desktop_studio::project_docs::artifact_index::{
    ArtifactIndex, ArtifactProblem, ArtifactRecord, DOC_KEY, MAX_PAYLOAD_BYTES, MAX_RECORDS,
    normalize_path, prepare,
};
use desktop_studio::project_docs::{self, MANAGED_DOC_KEYS, PROJECT_DOC_KEYS};
use desktop_studio::{DesktopStudioApp, StudioSessionData};
use foundation::sha256::sha256_hex;

const PROJECT: &str = "demo.bssession";
const FILES: [(&str, &str, &[u8]); 3] = [
    ("asset://cad/bracket", "exports/cad/bracket.glb", b"bracket"),
    ("asset://geo/dem", "terrain/dem.tif", b"elevation"),
    // Same content as the bracket, so the hash lookup returns both.
    ("asset://cad/copy", "exports/copy.glb", b"bracket"),
];

fn test_dir(name: &str) -> PathBuf {
    scratch::create_dir(foundation::native::resolve_scratch_dir(None), name)
}

/// Writes the sample files and a project that indexes them.
fn saved_project(folder: &Path) -> ArtifactIndex {
    let mut index = ArtifactIndex::new();
    for (uri, path, content) in FILES {
        let file = folder.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, content).unwrap();
        assert_eq!(index.insert_file(folder, uri, path).unwrap(), None);
    }
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.set_artifact_index(index.clone()).unwrap();
    assert!(app.project_is_dirty());
    app.save_project_as(&folder.join(PROJECT)).unwrap();
    assert!(!app.project_is_dirty(), "{:?}", app.dirty_documents());
    index
}

fn payload(records: &str) -> String {
    format!(r#"{{"artifacts":[{records}],"format":"broadsword.artifact_index","version":1}}"#)
}

fn record_json(uri: &str, path: &str) -> String {
    let sha256 = sha256_hex(b"x");
    format!(r#"{{"bytes":1,"path":"{path}","sha256":"{sha256}","uri":"{uri}"}}"#)
}

#[test]
fn save_and_reopen_preserves_every_record() {
    let folder = test_dir("artifact-roundtrip");
    let index = saved_project(&folder);

    let mut app = DesktopStudioApp::new_cpu_preview();
    let report = app.open_project_checked(&folder.join(PROJECT)).unwrap();
    assert!(report.is_clean(), "{report}");
    assert_eq!(report.intact, FILES.len());
    assert!(!app.project_is_dirty());

    let reopened = app.artifact_index().unwrap();
    assert_eq!(reopened, index);
    for (uri, path, content) in FILES {
        let record = reopened.by_uri(uri).unwrap();
        assert_eq!(record.path(), path);
        assert_eq!(record.sha256(), sha256_hex(content));
        assert_eq!(record.bytes(), content.len() as u64);
        assert_eq!(reopened.by_path(path), Some(record));
        assert_eq!(reopened.by_path(&path.replace('/', "\\")), Some(record));
    }
    let same_content: Vec<_> = reopened
        .by_sha256(&sha256_hex(b"bracket"))
        .map(ArtifactRecord::uri)
        .collect();
    assert_eq!(same_content, ["asset://cad/bracket", "asset://cad/copy"]);

    // Saving again writes the same document.
    let before = fs::read(folder.join(PROJECT)).unwrap();
    app.save_project().unwrap();
    assert_eq!(fs::read(folder.join(PROJECT)).unwrap(), before);

    // Emptying the index removes the document from the next save.
    app.set_artifact_index(ArtifactIndex::new()).unwrap();
    assert!(app.project_is_dirty());
    app.save_project().unwrap();
    let saved = StudioSessionData::load_from_path(&folder.join(PROJECT)).unwrap();
    assert_eq!(saved.studio_doc(DOC_KEY), None);
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn moved_project_folder_still_validates() {
    let parent = test_dir("artifact-move");
    let old = parent.join("old");
    let new = parent.join("elsewhere").join("new");
    fs::create_dir_all(&old).unwrap();
    fs::create_dir_all(new.parent().unwrap()).unwrap();
    let index = saved_project(&old);
    fs::rename(&old, &new).unwrap();

    let mut app = DesktopStudioApp::new_cpu_preview();
    let report = app.open_project_checked(&new.join(PROJECT)).unwrap();
    assert!(report.is_clean(), "{report}");
    assert_eq!(report.intact, FILES.len());
    assert_eq!(app.artifact_index().unwrap(), index);
    fs::remove_dir_all(parent).unwrap();
}

#[test]
fn missing_and_changed_files_are_reported_on_open() {
    let folder = test_dir("artifact-problems");
    let index = saved_project(&folder);
    fs::remove_file(folder.join("terrain/dem.tif")).unwrap();
    // Same length, so only the hash can tell.
    fs::write(folder.join("exports/cad/bracket.glb"), b"brackeT").unwrap();

    let mut app = DesktopStudioApp::new_cpu_preview();
    let report = app.open_project_checked(&folder.join(PROJECT)).unwrap();
    assert_eq!(report.intact, 1);
    let found: Vec<_> = report
        .issues
        .iter()
        .map(|issue| (issue.record.uri(), issue.problem.clone()))
        .collect();
    assert_eq!(
        found,
        [
            (
                "asset://cad/bracket",
                ArtifactProblem::Changed {
                    bytes: 7,
                    sha256: sha256_hex(b"brackeT"),
                }
            ),
            ("asset://geo/dem", ArtifactProblem::Missing),
        ]
    );
    assert!(
        app.mode_status.contains("1 missing, 1 changed"),
        "{}",
        app.mode_status
    );

    // The project is open, its records are untouched, and restoring the
    // files clears the report.
    assert_eq!(app.project_path(), Some(folder.join(PROJECT)));
    assert_eq!(app.artifact_index().unwrap(), index);
    assert!(!app.project_is_dirty());
    for (_, path, content) in FILES {
        fs::write(folder.join(path), content).unwrap();
    }
    assert!(app.check_project_artifacts().unwrap().is_clean());
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn folder_in_place_of_a_file_is_reported() {
    let folder = test_dir("artifact-folder");
    saved_project(&folder);
    fs::remove_file(folder.join("terrain/dem.tif")).unwrap();
    fs::create_dir(folder.join("terrain/dem.tif")).unwrap();

    let mut app = DesktopStudioApp::new_cpu_preview();
    let report = app.open_project_checked(&folder.join(PROJECT)).unwrap();
    assert_eq!(report.issues.len(), 1);
    assert!(matches!(
        report.issues[0].problem,
        ArtifactProblem::Unreadable(_)
    ));
    fs::remove_dir_all(folder).unwrap();
}

#[cfg(unix)]
#[test]
fn link_out_of_the_project_is_not_followed() {
    let parent = test_dir("artifact-link");
    let folder = parent.join("project");
    fs::create_dir(&folder).unwrap();
    saved_project(&folder);
    // The outside file has the recorded content, so following the link would
    // report it as intact.
    let outside = parent.join("outside.tif");
    fs::write(&outside, b"elevation").unwrap();
    let inside = folder.join("terrain/dem.tif");
    fs::remove_file(&inside).unwrap();
    std::os::unix::fs::symlink(&outside, &inside).unwrap();

    let mut app = DesktopStudioApp::new_cpu_preview();
    let report = app.open_project_checked(&folder.join(PROJECT)).unwrap();
    assert_eq!(report.issues.len(), 1);
    assert!(matches!(
        report.issues[0].problem,
        ArtifactProblem::Unreadable(_)
    ));
    let error = ArtifactIndex::new()
        .insert_file(&folder, "asset://out", "terrain/dem.tif")
        .unwrap_err();
    assert!(error.contains("cannot be read"), "{error}");
    fs::remove_dir_all(parent).unwrap();
}

#[test]
fn older_project_without_an_index_opens_empty() {
    let folder = test_dir("artifact-older");
    let indexed = folder.join("indexed");
    fs::create_dir(&indexed).unwrap();
    saved_project(&indexed);

    // A project with a studio document but no artifact index.
    let older = folder.join("older.bssession");
    let mut author = DesktopStudioApp::new_cpu_preview();
    author.workspace.interactive.sim.preset_idx = 1;
    author.save_project_as(&older).unwrap();
    let data = StudioSessionData::load_from_path(&older).unwrap();
    assert_eq!(data.studio_doc(DOC_KEY), None);
    assert!(data.studio_doc("sim_analysis").is_some());

    // Open it over a project that has an index: nothing carries across.
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.load_session_from_path(&indexed.join(PROJECT)).unwrap();
    assert_eq!(app.artifact_index().unwrap().len(), FILES.len());
    app.load_session_from_path(&older).unwrap();
    assert!(app.artifact_index().unwrap().is_empty());
    let report = app.open_project_checked(&older).unwrap();
    assert!(report.is_clean());
    assert_eq!(report.intact, 0);
    assert_eq!(app.workspace.interactive.sim.preset_idx, 1);
    assert!(!app.project_is_dirty());
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn session_limits_hold_all_ten_project_documents() {
    assert_eq!(PROJECT_DOC_KEYS.len(), 10);
    assert_eq!(MANAGED_DOC_KEYS.len(), 9);

    // The largest index the module accepts by record count.
    let sha256 = sha256_hex(b"x");
    let mut index = ArtifactIndex::new();
    for i in 0..MAX_RECORDS {
        let record =
            ArtifactRecord::new(&format!("asset://{i}"), &format!("out/{i}.bin"), &sha256, 1);
        index.insert(record.unwrap()).unwrap();
    }
    let extra = ArtifactRecord::new("asset://extra", "out/extra.bin", &sha256, 1).unwrap();
    assert!(index.insert(extra).unwrap_err().contains("full"));
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.set_artifact_index(index).unwrap();
    let mut data = app.capture_project().unwrap();
    let full_index = data.studio_doc(DOC_KEY).unwrap().to_owned();
    assert!(full_index.len() <= MAX_PAYLOAD_BYTES);

    for key in MANAGED_DOC_KEYS {
        data.set_studio_doc(key, format!("{key} body")).unwrap();
    }
    assert_eq!(data.studio_docs().count(), 10);
    let reread = StudioSessionData::from_text(&data.to_text()).unwrap();
    for key in PROJECT_DOC_KEYS {
        assert_eq!(reread.studio_doc(key), data.studio_doc(key), "{key}");
    }
    assert_eq!(reread.studio_doc(DOC_KEY), Some(full_index.as_str()));

    // The session holds 64 documents, so 54 places remain for others.
    for i in 0..54 {
        data.set_studio_doc(&format!("other_{i}"), "x".into())
            .unwrap();
    }
    assert!(data.set_studio_doc("one_too_many", "x".into()).is_err());
}

#[test]
fn paths_are_stored_portably_and_kept_inside_the_project() {
    assert_eq!(normalize_path(r"a\b\\.\c.txt").unwrap(), "a/b/c.txt");
    assert_eq!(normalize_path("./a//b.txt").unwrap(), "a/b.txt");
    assert_eq!(normalize_path("a/..b/c").unwrap(), "a/..b/c");
    for bad in [
        "",
        ".",
        "../x",
        "a/../../x",
        r"a\..\x",
        "/etc/passwd",
        r"\\server\share\x",
        r"C:\x",
        "C:x",
        "a/b:stream",
        "a/con.txt",
        "a/LPT1",
        "a./b",
        "a/b ",
        "a\0b",
        "a\nb",
        "what?.txt",
    ] {
        assert!(normalize_path(bad).is_err(), "accepted {bad:?}");
    }

    let sha256 = sha256_hex(b"x");
    let mut index = ArtifactIndex::new();
    let record = |uri, path| ArtifactRecord::new(uri, path, &sha256, 1).unwrap();
    index.insert(record("asset://a", "a/x.bin")).unwrap();
    assert!(index.insert(record("asset://b", r"a\x.bin")).is_err());

    // Re-indexing a URI replaces its record and frees the old path.
    let old = index.insert(record("asset://a", "b/x.bin")).unwrap();
    assert_eq!(old, Some(record("asset://a", "a/x.bin")));
    assert_eq!(index.by_path("a/x.bin"), None);
    index.insert(record("asset://b", "a/x.bin")).unwrap();
    assert_eq!(index.by_sha256(&sha256).count(), 2);
}

#[test]
fn invalid_documents_are_rejected_without_changing_the_app() {
    let good = record_json("asset://a", "a.bin");
    assert_eq!(prepare(&payload(&good)).unwrap().index().len(), 1);
    let upper = good.replace(&sha256_hex(b"x"), &sha256_hex(b"x").to_uppercase());
    let bad = [
        String::new(),
        "{}".into(),
        payload(&good).replace("\"version\":1", "\"version\":2"),
        payload(&good).replace("broadsword.artifact_index", "other"),
        payload(&good).replace("\"bytes\":1", "\"bytes\":-1"),
        payload(&good).replace("\"bytes\":1", "\"bytes\":1,\"extra\":0"),
        payload(&upper),
        payload(&record_json("asset://a", "../a.bin")),
        payload(&record_json("asset://a", "/a.bin")),
        payload(&record_json("asset://a", r"dir\\a.bin")),
        payload(&record_json("", "a.bin")),
        payload(&format!("{good},{}", record_json("asset://a", "b.bin"))),
        payload(&format!("{good},{}", record_json("asset://b", "a.bin"))),
        " ".repeat(MAX_PAYLOAD_BYTES + 1),
    ];
    let mut app = DesktopStudioApp::new_cpu_preview();
    let blank = app.capture_project().unwrap();
    let mut index = ArtifactIndex::new();
    index
        .insert(ArtifactRecord::new("asset://keep", "keep.bin", &sha256_hex(b"k"), 1).unwrap())
        .unwrap();
    app.set_artifact_index(index.clone()).unwrap();
    for text in bad {
        let shown: String = text.chars().take(200).collect();
        assert!(prepare(&text).is_err(), "accepted {shown:?}");
        let mut data = blank.clone();
        data.set_studio_doc(DOC_KEY, text).unwrap();
        assert!(project_docs::prepare_all(&data).is_err());
        assert!(app.apply_session(&data).is_err());
        assert_eq!(app.artifact_index().unwrap(), index);
    }
}
