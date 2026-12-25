//! W21-D: an imported mesh is part of the project. Saving stores it, opening
//! shows it again, and New or Open does not discard it without asking.

use std::fs;
use std::path::PathBuf;

use desktop_studio::session::{StudioSessionData, recovery::Recovery};
use desktop_studio::win32_host::HostEvent;
use desktop_studio::{DesktopStudioApp, StudioDoc, VisBufferSceneSource};

use crate::scratch;

const DOC: &str = "imported_mesh";
const TETRA: &str =
    "v 0 0 0\nv 1.1 0 0\nv 0 1e-7 0.3333333\nv -0 0 1\nf 1 3 2\nf 1 2 4\nf 1 4 3\nf 2 3 4\n";
const TRIANGLE: &str = "v 0 0 0\nv 3 0 0\nv 0 3 0\nf 1 2 3\n";

/// Temporary folder, removed on drop.
struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        Self(scratch::create_dir(std::env::temp_dir(), "forge-w21d-mesh"))
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn file(&self, name: &str, text: &str) -> PathBuf {
        let path = self.path(name);
        fs::write(&path, text).unwrap();
        path
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn studio() -> DesktopStudioApp {
    DesktopStudioApp::new_cpu_preview()
}

fn with_obj(dir: &Folder, text: &str) -> DesktopStudioApp {
    let mut app = studio();
    app.load_obj_from_path(&dir.file("my part.obj", text))
        .unwrap();
    app
}

fn scene(app: &DesktopStudioApp) -> String {
    format!("{:?} {:?}", app.vis_scene_source, app.imported_dag)
}

fn mesh_is_dirty(app: &DesktopStudioApp) -> bool {
    app.dirty_documents().contains(&StudioDoc::ImportedMesh)
}

fn stored(path: &std::path::Path) -> Option<String> {
    let text = fs::read_to_string(path).unwrap();
    let data = StudioSessionData::from_text(&text).unwrap();
    data.studio_doc(DOC).map(str::to_owned)
}

#[test]
fn obj_and_glb_meshes_reopen_and_resave_unchanged() {
    let dir = Folder::new();
    let glb = dir.path("hero.glb");
    studio().export_dcc_hero_glb(&glb).unwrap();
    let mut from_glb = studio();
    from_glb.load_glb_from_path(&glb).unwrap();

    for (name, mut app) in [("obj", with_obj(&dir, TETRA)), ("glb", from_glb)] {
        let first = dir.path(&format!("{name}.bssession"));
        app.save_project_as(&first).unwrap();
        assert!(!app.project_is_dirty(), "{:?}", app.dirty_documents());
        // The project does not need the imported file any more.
        let _ = fs::remove_file(dir.path("my part.obj"));

        let mut reopened = studio();
        reopened.open_project(&first).unwrap();
        assert_eq!(scene(&reopened), scene(&app), "{name}");
        assert!(!reopened.project_is_dirty(), "{name}");
        let second = dir.path(&format!("{name}-2.bssession"));
        reopened.save_project_as(&second).unwrap();
        assert_eq!(stored(&second), stored(&first), "{name}");
        assert!(stored(&first).is_some());
    }
}

#[test]
fn a_mesh_behind_the_terrain_is_kept_but_not_shown() {
    let dir = Folder::new();
    let mut app = with_obj(&dir, TETRA);
    app.restore_terrain_to_visbuffer();
    let path = dir.path("a.bssession");
    app.save_project_as(&path).unwrap();

    let mut reopened = studio();
    reopened.open_project(&path).unwrap();
    assert_eq!(reopened.vis_scene_source, VisBufferSceneSource::Terrain);
    let again = dir.path("b.bssession");
    reopened.save_project_as(&again).unwrap();
    assert!(stored(&path).unwrap().contains("shown=0"));
    assert_eq!(stored(&again), stored(&path));
}

/// CAD solids share the scene slot with imported meshes.
#[test]
fn a_cad_solid_is_not_taken_for_the_imported_mesh() {
    let dir = Folder::new();
    let mut app = with_obj(&dir, TETRA);
    app.load_parametric_cad_to_visbuffer().unwrap();
    let path = dir.path("a.bssession");
    app.save_project_as(&path).unwrap();
    assert!(stored(&path).unwrap().contains("shown=0"));
}

#[test]
fn new_and_open_ask_before_they_discard_a_mesh() {
    let dir = Folder::new();
    let empty = dir.path("empty.bssession");
    studio().save_project_as(&empty).unwrap();
    assert_eq!(stored(&empty), None);

    let mut app = with_obj(&dir, TETRA);
    let before = scene(&app);
    assert_eq!(app.dirty_documents(), [StudioDoc::ImportedMesh]);
    assert!(app.new_project().unwrap_err().contains("Imported mesh"));
    assert!(app.open_project(&empty).is_err());
    app.handle_event(HostEvent::NewProject).unwrap();
    assert!(app.project_prompt().is_some(), "Ctrl+N asks");
    app.handle_event(HostEvent::TextEscape).unwrap();
    assert_eq!(scene(&app), before);

    app.save_project_as(&dir.path("a.bssession")).unwrap();
    app.load_obj_from_path(&dir.file("other.obj", TRIANGLE))
        .unwrap();
    assert!(mesh_is_dirty(&app), "a second import is a new edit");
    app.save_project().unwrap();
    app.open_project(&empty).unwrap();
    assert_eq!(app.vis_scene_source, VisBufferSceneSource::Terrain);
    assert!(!app.project_is_dirty());
}

/// A reload in place shows what the file has, not the mesh imported since.
#[test]
fn loading_in_place_replaces_the_mesh() {
    let dir = Folder::new();
    let (empty, full) = (dir.path("empty.bssession"), dir.path("full.bssession"));
    studio().save_project_as(&empty).unwrap();
    let mut app = with_obj(&dir, TETRA);
    let tetra = scene(&app);
    app.save_project_as(&full).unwrap();

    app.load_session_from_path(&empty).unwrap();
    assert_eq!(app.vis_scene_source, VisBufferSceneSource::Terrain);
    assert!(!mesh_is_dirty(&app));
    app.load_session_from_path(&full).unwrap();
    assert_eq!(scene(&app), tetra);
    assert!(!mesh_is_dirty(&app));
}

#[test]
fn a_mesh_that_does_not_fit_is_reported_and_stays_unsaved() {
    let dir = Folder::new();
    let mut app = with_obj(&dir, &format!("{TETRA}{}", "v 0 0 0\n".repeat(700_000)));
    let path = dir.path("a.bssession");
    app.save_project_as(&path).unwrap();
    assert!(
        app.mode_status.contains("my part.obj was not saved"),
        "{}",
        app.mode_status
    );
    assert_eq!(stored(&path), None);
    assert!(mesh_is_dirty(&app));
    assert!(app.new_project().is_err());

    let copy = dir.path("copy.bssession");
    let error = app.save_session_to_path(&copy).unwrap_err();
    assert!(error.contains("was not saved"), "{error}");
    assert!(!copy.exists());
    // The rest of the project still gets its recovery copy.
    Recovery::new(&path).checkpoint(&app).unwrap();
}

#[test]
fn a_recovery_copy_has_the_mesh() {
    let dir = Folder::new();
    let app = with_obj(&dir, TETRA);
    let mut recovery = Recovery::new(&dir.path("a.bssession"));
    recovery.checkpoint(&app).unwrap();
    let mut reopened = studio();
    reopened.open_project(recovery.path().unwrap()).unwrap();
    assert_eq!(scene(&reopened), scene(&app));
}

#[test]
fn a_damaged_mesh_document_refuses_the_open_and_keeps_the_scene() {
    let dir = Folder::new();
    let path = dir.path("a.bssession");
    let mut app = with_obj(&dir, TETRA);
    app.save_project_as(&path).unwrap();
    let before = scene(&app);
    let good = StudioSessionData::from_text(&fs::read_to_string(&path).unwrap()).unwrap();
    for bad in [
        "",
        "BSIMPORTEDMESH 2\nshown=1\nformat=obj\nname=a\n",
        "BSIMPORTEDMESH 1\nshown=2\nformat=obj\nname=a\nv 0 0 0\n",
        "BSIMPORTEDMESH 1\nshown=1\nformat=obj\nname=a\nv 0 0 0\nf 1 2 3\n",
        "BSIMPORTEDMESH 1\nshown=1\nformat=glb\nname=a\nAA=A",
        "BSIMPORTEDMESH 1\nshown=0\nformat=glb\nname=a\nAAAA",
    ] {
        let mut data = good.clone();
        data.set_studio_doc(DOC, bad.into()).unwrap();
        let error = app.apply_session(&data).unwrap_err();
        assert!(error.contains(DOC), "{bad:?}: {error}");
        assert_eq!(scene(&app), before);
    }
}
