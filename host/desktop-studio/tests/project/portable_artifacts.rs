//! Public portable export of a project with an artifact index: recorded files
//! travel with the project, and anything that cannot be copied safely stops it.
use crate::scratch;
use foundation::path::Canonical as _;

use desktop_studio::{
    DesktopStudioApp as App,
    project_docs::artifact_index::{ArtifactIndex, ArtifactRecord},
    session::export_portable_project,
};
use foundation::sha256::sha256_hex;
use std::{
    fs,
    path::{Path, PathBuf},
};

struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        let dir = scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "portable-artifacts",
        )
        .canonical()
        .unwrap();
        fs::create_dir(dir.join("source")).unwrap();
        Self(dir)
    }

    fn source(&self) -> PathBuf {
        self.0.join("source")
    }

    fn write(&self, path: &str, content: &str) {
        let file = self.source().join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, content).unwrap();
    }

    /// Saves a project recording `content` at each path.
    fn project(&self, records: &[(&str, &str)]) -> PathBuf {
        let mut index = ArtifactIndex::new();
        for (path, content) in records {
            let record = ArtifactRecord::new(
                &format!("out://{path}"),
                path,
                &sha256_hex(content.as_bytes()),
                content.len() as u64,
            )
            .unwrap();
            index.insert(record).unwrap();
        }
        let mut app = App::new_cpu_preview();
        app.set_artifact_index(index).unwrap();
        let project = self.source().join("scene.bsproject");
        app.save_project_as(&project).unwrap();
        project
    }

    fn assert_refused(&self, project: &Path, expected: &str) {
        let destination = self.0.join("portable");
        let error = export_portable_project(project, &destination).unwrap_err();
        assert!(error.contains(expected), "{error}");
        assert!(!destination.exists(), "left a partial export: {error}");
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn indexed_files_travel_with_the_project_and_neighbors_do_not() {
    let dir = Folder::new();
    // Larger than one copy buffer.
    let large = "0123456789".repeat(20_000);
    let records = [
        ("out/cad/part.glb", large.as_str()),
        ("out/cad/copy.glb", large.as_str()),
        ("notes.txt", "notes"),
        ("empty.bin", ""),
    ];
    for (path, content) in records {
        dir.write(path, content);
    }
    dir.write("out/cad/neighbor.glb", "private");
    let project = dir.project(&records);

    let destination = dir.0.join("portable");
    let exported = export_portable_project(&project, &destination).unwrap();
    assert!(!destination.join("out/cad/neighbor.glb").exists());

    let moved = dir.0.join("moved");
    fs::rename(&destination, &moved).unwrap();
    fs::remove_dir_all(dir.source()).unwrap();
    for (path, content) in records {
        assert_eq!(fs::read(moved.join(path)).unwrap(), content.as_bytes());
    }
    let mut app = App::new_cpu_preview();
    let report = app
        .open_project_checked(&moved.join(exported.file_name().unwrap()))
        .unwrap();
    assert!(report.is_clean(), "{report}");
    assert_eq!(report.intact, records.len());
}

#[test]
fn missing_and_changed_files_stop_the_export() {
    let dir = Folder::new();
    dir.write("a.bin", "first");
    let project = dir.project(&[("a.bin", "first"), ("b.bin", "second")]);
    dir.assert_refused(&project, "b.bin");
    for changed in ["secoNd", "second and more", "sec"] {
        dir.write("b.bin", changed);
        dir.assert_refused(&project, "differs from the artifact index");
    }
}

#[test]
fn reserved_and_colliding_paths_are_refused() {
    for (records, expected) in [
        (&["Assets/a.bin"][..], "reserved"),
        (&["SCENE.bsproject"][..], "reserved"),
        (&["out/a.bin", "Out/b.bin"][..], "collide"),
        (&["out/a.bin", "out/A.bin"][..], "collide"),
        (&["out", "out/a.bin"][..], "collide"),
    ] {
        let dir = Folder::new();
        let records: Vec<_> = records.iter().map(|path| (*path, "x")).collect();
        let project = dir.project(&records);
        dir.assert_refused(&project, expected);
    }
}

#[test]
fn two_records_for_one_file_are_refused() {
    let dir = Folder::new();
    dir.write("a.bin", "same");
    fs::hard_link(dir.source().join("a.bin"), dir.source().join("b.bin")).unwrap();
    let project = dir.project(&[("a.bin", "same"), ("b.bin", "same")]);
    dir.assert_refused(&project, "same file");
}

#[cfg(unix)]
#[test]
fn links_are_refused_even_with_matching_content() {
    use std::os::unix::fs::symlink;
    let dir = Folder::new();
    dir.write("real/a.bin", "content");
    symlink("real/a.bin", dir.source().join("file.bin")).unwrap();
    symlink("real", dir.source().join("folder")).unwrap();
    for path in ["file.bin", "folder/a.bin"] {
        let project = dir.project(&[(path, "content")]);
        dir.assert_refused(&project, path);
        fs::remove_file(project).unwrap();
    }
}
