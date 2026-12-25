//! Save As moves the project identity. It cannot claim to copy its dependencies.
use crate::scratch;
use foundation::path::Canonical as _;

use desktop_studio::{DesktopStudioApp as App, project_docs::artifact_index::ArtifactIndex};
use std::{
    fs,
    path::{Path, PathBuf},
};

struct Folder(PathBuf);
impl Folder {
    fn new() -> Self {
        Self(
            scratch::create_dir(std::env::temp_dir(), "relocation")
                .canonical()
                .unwrap(),
        )
    }
    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const ASSET: &str = "model.stl";
const URI: &str = "asset://cad/model";
const PROJECT: &str = "demo.bssession";

fn source(root: &Folder) -> (App, ArtifactIndex) {
    fs::write(root.file(ASSET), b"object").unwrap();
    let mut app = App::new_cpu_preview();
    let mut index = ArtifactIndex::new();
    index.insert_file(&root.0, URI, ASSET).unwrap();
    app.set_artifact_index(index.clone()).unwrap();
    app.save_project_as(&root.file(PROJECT)).unwrap();
    (app, index)
}

fn issue(app: &App, label: &str) {
    assert!(
        app.mode_status.contains(label) && app.mode_status.contains(ASSET),
        "missing {label} or affected file in {:?}",
        app.mode_status
    );
    assert_eq!(app.mode_status.matches("artifacts:").count(), 1);
    assert!(!app.project_is_dirty(), "{:?}", app.dirty_documents());
}

#[test]
fn ordinary_and_checked_opens_report_the_same_damage_once_and_leave_the_project_open() {
    let root = Folder::new();
    let (author, index) = source(&root);
    assert!(!author.mode_status.contains("missing"));
    let saved = fs::read(root.file(PROJECT)).unwrap();
    fs::write(root.file(ASSET), b"edited").unwrap();
    let mut reader = App::new_cpu_preview();
    reader.open_project(&root.file(PROJECT)).unwrap();
    assert_eq!(reader.artifact_index().unwrap(), index);
    assert!(reader.mode_status.contains("Opened project"));
    issue(&reader, "1 changed");
    fs::remove_file(root.file(ASSET)).unwrap();
    let report = reader.open_project_checked(&root.file(PROJECT)).unwrap();
    assert_eq!(report.issues.len(), 1);
    issue(&reader, "1 missing");
    reader.load_session_from_path(&root.file(PROJECT)).unwrap();
    issue(&reader, "1 missing");
    assert_eq!(fs::read(root.file(PROJECT)).unwrap(), saved);
}

#[test]
fn save_as_checks_the_new_root_preserves_unrelated_bytes_and_can_be_repaired_after_a_move() {
    let a = Folder::new();
    let b = Folder::new();
    let c = Folder::new();
    let (mut app, index) = source(&a);
    let original = fs::read(a.file(PROJECT)).unwrap();
    app.save_project_as(&b.file(PROJECT)).unwrap();
    assert_eq!(app.project_path(), Some(b.file(PROJECT)));
    assert!(app.mode_status.contains("Saved project"));
    issue(&app, "1 missing");
    assert!(!b.file(ASSET).exists());
    fs::write(b.file(ASSET), b"edited").unwrap();
    app.save_project().unwrap();
    issue(&app, "1 changed");
    assert_eq!(app.artifact_index().unwrap(), index);
    assert_eq!(fs::read(b.file(ASSET)).unwrap(), b"edited");
    fs::rename(&b.0, c.file("moved")).unwrap();
    fs::copy(a.file(ASSET), c.file("moved/model.stl")).unwrap();
    fs::write(a.file(ASSET), b"new version").unwrap();
    let mut reader = App::new_cpu_preview();
    assert!(
        reader
            .open_project_checked(&c.file("moved/demo.bssession"))
            .unwrap()
            .is_clean()
    );
    assert!(!reader.mode_status.contains("missing") && !reader.mode_status.contains("changed"));
    assert_eq!(reader.artifact_index().unwrap(), index);
    assert_eq!(fs::read(a.file(PROJECT)).unwrap(), original);
}

fn material(path: &Path, value: &str) {
    fs::write(path,format!("schema=1\nkind=subgraph\nnodes\n0,image.solid,0,0,width=64;height=64;value={value}\nedges\nexports\nout_0_out,0.out,out\n")).unwrap();
}

#[test]
fn draft_only_nested_group_must_have_the_same_identity_and_success_rebinds_the_library() {
    let a = Folder::new();
    let b = Folder::new();
    let mut app = App::new_cpu_preview();
    app.set_material_library_dir(&a.0);
    material(&a.file("tint.bsg"), "0.25");
    fs::write(a.file("nested.bsg"),"schema=1\nkind=subgraph\nnodes\n0,asset/tint.bsg,0,0,instance=0\nedges\nexports\nout_0_out,0.out_0_out,out\n").unwrap();
    app.run_script_text("graph_new\ngraph_group_insert nested 20 0")
        .unwrap();
    app.save_project_as(&a.file(PROJECT)).unwrap();
    let original = fs::read(a.file(PROJECT)).unwrap();
    let absent = b.file("missing/library");
    assert!(app.save_project_as(&absent.join(PROJECT)).is_err());
    assert!(!b.file("missing").exists());
    assert_eq!(app.project_path(), Some(a.file(PROJECT)));
    fs::copy(a.file("nested.bsg"), b.file("nested.bsg")).unwrap();
    material(&b.file("tint.bsg"), "0.75");
    let error = app.save_project_as(&b.file(PROJECT)).unwrap_err();
    assert!(error.contains("tint.bsg"), "{error}");
    assert_eq!(app.project_path(), Some(a.file(PROJECT)));
    assert_eq!(app.material_library_dir(), a.0);
    assert!(!b.file(PROJECT).exists());
    assert!(
        app.save_session_to_path(&b.file("strict.bssession"))
            .is_err()
    );
    assert!(!b.file("strict.bssession").exists());
    fs::copy(a.file("tint.bsg"), b.file("tint.bsg")).unwrap();
    material(&b.file("unrelated.bsg"), "0.75");
    app.save_project_as(&b.file(PROJECT)).unwrap();
    assert_eq!(app.material_library_dir(), b.0);
    fs::remove_file(a.file("tint.bsg")).unwrap();
    app.save_project().unwrap();
    let mut reader = App::new_cpu_preview();
    reader.open_project(&b.file(PROJECT)).unwrap();
    assert_eq!(reader.material_library_dir(), b.0);
    assert!(reader.capture_project().is_err(), "draft must remain open");
    assert_eq!(fs::read(a.file(PROJECT)).unwrap(), original);
}

#[test]
fn external_media_is_disclosed_even_if_the_source_is_offline() {
    let a = Folder::new();
    let b = Folder::new();
    let mut app = App::new_cpu_preview();
    let wav = a.file("music.wav");
    fs::write(&wav, mediaio::encode_pcm16_wav_bytes(44100, &[200; 44100])).unwrap();
    app.bind_media_clip(3, &wav).unwrap();
    app.save_project_as(&a.file(PROJECT)).unwrap();
    fs::remove_file(&wav).unwrap();
    app.save_project_as(&b.file(PROJECT)).unwrap();
    assert!(
        app.mode_status.contains("external media") && app.mode_status.contains("not copied"),
        "{}",
        app.mode_status
    );
    let mut reader = App::new_cpu_preview();
    reader.open_project(&b.file(PROJECT)).unwrap();
    assert!(
        reader.mode_status.contains("external media"),
        "{}",
        reader.mode_status
    );
    let footage = reader.media_footage();
    assert_eq!(footage.len(), 1);
    assert_eq!(footage[0].footage.path, wav);
    assert!(footage[0].problem.is_some());
    assert!(!reader.project_is_dirty());
}
