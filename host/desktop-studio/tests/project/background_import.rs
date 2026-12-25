//! W17-A: OBJ and GLB files are read and built on a worker and installed by a
//! later frame. A cancelled or failed import keeps the current scene.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::time::{Duration, Instant};

use desktop_studio::background_actions::{MAX_GLB_BYTES, MeshFormat};
use desktop_studio::path_requests::PathRequestKind;
use desktop_studio::win32_host::HostEvent;
use desktop_studio::{DesktopStudioApp, VisBufferSceneSource};

const TIMEOUT: Duration = Duration::from_secs(120);
const TETRA: &str = "v 0 0 0\nv 1 0 0\nv 0 1 0\nv 0 0 1\nf 1 3 2\nf 1 2 4\nf 1 4 3\nf 2 3 4\n";
const TRIANGLE: &str = "v 0 0 0\nv 3 0 0\nv 0 3 0\nf 1 2 3\n";

/// Temporary folder, removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "forge_w17a_{label}_{}_{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create scratch dir");
        Self(dir)
    }

    fn file(&self, name: &str, content: impl AsRef<[u8]>) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, content).expect("write file");
        path
    }

    fn glb(&self) -> PathBuf {
        let path = self.0.join("hero.glb");
        DesktopStudioApp::new_cpu_preview()
            .export_dcc_hero_glb(&path)
            .expect("export GLB");
        path
    }

    /// A GLB one byte over the limit. The file is sparse.
    fn oversized_glb(&self) -> PathBuf {
        let path = self.file("huge.glb", b"glTF");
        let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_len(MAX_GLB_BYTES + 1).expect("grow file");
        path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Keeps the pool's only worker busy, so later jobs stay queued.
struct Gate(Sender<()>);

impl Gate {
    fn close(app: &mut DesktopStudioApp) -> Self {
        let (release, wait) = channel();
        app.bg_pool.set_max_concurrent(1);
        app.bg_pool
            .spawn_job("gate", move |_| {
                let _ = wait.recv();
                Ok("open".into())
            })
            .expect("spawn gate");
        Self(release)
    }

    fn open(self) {
        self.0.send(()).expect("gate is waiting");
    }
}

/// The scene source and imported mesh. `last_cut` is left out: every frame
/// selects it again for the current camera.
fn scene(app: &DesktopStudioApp) -> String {
    format!("{:?} {:?}", app.vis_scene_source, app.imported_dag)
}

fn wait_for_worker(app: &DesktopStudioApp, job: u64) {
    let deadline = Instant::now() + TIMEOUT;
    while !app.bg_pool.job_info(job).expect("job").completed {
        assert!(Instant::now() < deadline, "job {job} did not finish");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Waits for the worker, then draws the frame that takes the result.
fn finish(app: &mut DesktopStudioApp, job: u64) {
    wait_for_worker(app, job);
    app.step_and_render().expect("render");
    assert_eq!(app.mesh_import_job(), None);
}

/// Studio showing the tetrahedron, so there is an imported scene to keep.
fn with_tetra(dir: &Scratch) -> DesktopStudioApp {
    let mut app = DesktopStudioApp::new_cpu_preview();
    let tetra = dir.file("tetra.obj", TETRA);
    app.load_obj_from_path(&tetra).expect("load tetra");
    app
}

fn type_path(app: &mut DesktopStudioApp, kind: PathRequestKind, path: &Path) {
    app.open_path_request(kind, path.display().to_string());
    app.handle_event(HostEvent::TextEnter).expect("enter");
}

#[test]
fn background_import_gives_the_same_mesh_as_the_synchronous_one() {
    let dir = Scratch::new("same");
    let obj = dir.file("tetra.obj", TETRA);
    let glb = dir.glb();
    for (format, path) in [(MeshFormat::Obj, &obj), (MeshFormat::Glb, &glb)] {
        let mut sync = DesktopStudioApp::new_cpu_preview();
        match format {
            MeshFormat::Obj => sync.load_obj_from_path(path).expect("sync OBJ"),
            MeshFormat::Glb => drop(sync.load_glb_from_path(path).expect("sync GLB")),
        }

        let mut app = DesktopStudioApp::new_cpu_preview();
        let before = scene(&app);
        let job = app.start_mesh_import(format, path).expect("start");
        assert_eq!(app.mesh_import_job(), Some(job));
        wait_for_worker(&app, job);
        assert_eq!(scene(&app), before, "only a frame installs the mesh");

        finish(&mut app, job);
        assert_eq!(app.vis_scene_source, VisBufferSceneSource::ImportedMesh);
        assert_eq!(app.mode_status, sync.mode_status);
        assert!(!app.dag().clusters.is_empty());
        assert_eq!(
            format!("{:?}", app.imported_dag),
            format!("{:?}", sync.imported_dag)
        );
    }
}

#[test]
fn cancelling_a_queued_import_keeps_the_scene() {
    let dir = Scratch::new("queued");
    let mut app = with_tetra(&dir);
    let before = scene(&app);
    assert!(!app.cancel_mesh_import(), "nothing to cancel");

    let gate = Gate::close(&mut app);
    let triangle = dir.file("triangle.obj", TRIANGLE);
    let job = app
        .start_mesh_import(MeshFormat::Obj, &triangle)
        .expect("start");
    app.step_and_render().expect("frames go on");
    assert_eq!(app.mesh_import_job(), Some(job));

    assert!(app.cancel_mesh_import());
    // The cancelled job does not wait for the worker.
    app.step_and_render().expect("render");
    assert_eq!(app.mesh_import_job(), None);
    assert_eq!(app.mode_status, "Cancelled import of triangle.obj");
    gate.open();
    app.bg_pool.join_all();
    app.step_and_render().expect("render");
    assert_eq!(scene(&app), before);
}

#[test]
fn a_finished_import_can_still_be_cancelled_from_the_jobs_panel() {
    let dir = Scratch::new("finished");
    let mut app = with_tetra(&dir);
    let before = scene(&app);
    let triangle = dir.file("triangle.obj", TRIANGLE);

    // The panel lists the job while it is queued and has not been refreshed since.
    let gate = Gate::close(&mut app);
    let job = app
        .start_mesh_import(MeshFormat::Obj, &triangle)
        .expect("start");
    app.jobs_panel.refresh_jobs(&app.bg_pool);
    gate.open();
    wait_for_worker(&app, job);
    assert!(app.jobs_panel.cancel_job(job));

    finish(&mut app, job);
    assert_eq!(app.mode_status, "Cancelled import of triangle.obj");
    assert_eq!(scene(&app), before);
}

#[test]
fn the_file_picked_last_is_the_one_shown() {
    let dir = Scratch::new("latest");
    let mut app = DesktopStudioApp::new_cpu_preview();
    let tetra = dir.file("tetra.obj", TETRA);
    let triangle = dir.file("triangle.obj", TRIANGLE);
    let first = app.start_mesh_import(MeshFormat::Obj, &tetra).unwrap();
    wait_for_worker(&app, first);
    let second = app.start_mesh_import(MeshFormat::Obj, &triangle).unwrap();
    finish(&mut app, second);
    assert_eq!(app.mode_status, "obj triangle.obj (1 tris)");
}

#[test]
fn a_file_that_cannot_be_decoded_becomes_status_text() {
    let dir = Scratch::new("corrupt");
    let mut app = with_tetra(&dir);
    let before = scene(&app);
    for (format, path, reason) in [
        (MeshFormat::Obj, dir.file("bad.obj", "not a mesh\n"), ""),
        (MeshFormat::Obj, dir.file("bin.obj", [0xFF, 0xFE]), "UTF-8"),
        (
            MeshFormat::Glb,
            dir.file("bad.glb", "not a glb file"),
            "magic",
        ),
    ] {
        let name = path.file_name().unwrap().to_str().unwrap();
        let job = app.start_mesh_import(format, &path).expect("start");
        finish(&mut app, job);
        let status = &app.mode_status;
        assert!(
            status.starts_with(&format!("Import of {name} failed: ")) && status.contains(reason),
            "{status}"
        );
        assert_eq!(scene(&app), before);
    }
}

#[test]
fn an_oversized_glb_is_refused_before_a_job_starts() {
    let dir = Scratch::new("oversized");
    let huge = dir.oversized_glb();
    let mut app = with_tetra(&dir);
    let before = scene(&app);
    let error = app.start_mesh_import(MeshFormat::Glb, &huge).unwrap_err();
    assert!(
        error.contains("huge.glb") && error.contains("exceeds the 128 MiB limit"),
        "{error}"
    );
    assert_eq!(app.bg_pool.total_count(), 0);

    // The prompt refuses it too, whether or not it imports in the background.
    for background in [false, true] {
        app.set_background_mesh_imports(background);
        type_path(&mut app, PathRequestKind::ImportGlb, &huge);
        assert_eq!(app.path_requests.error(), Some(error.as_str()));
        assert_eq!(app.mode_status, error);
        assert!(app.cancel_path_request(), "the path can be fixed");
    }
    assert_eq!(app.bg_pool.total_count(), 0);
    assert_eq!(scene(&app), before);

    let missing = dir.0.join("missing.obj");
    assert!(app.start_mesh_import(MeshFormat::Obj, &missing).is_err());
    assert!(app.start_mesh_import(MeshFormat::Obj, &dir.0).is_err());
}

#[test]
fn the_path_prompt_imports_in_the_background_once_that_is_on() {
    let dir = Scratch::new("prompt");
    let glb = dir.glb();
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.set_background_mesh_imports(true);
    // The setting outlives the project it was made in.
    app.new_project().expect("new project");

    type_path(&mut app, PathRequestKind::ImportGlb, &glb);
    assert!(!app.path_requests.is_active());
    let job = app.mesh_import_job().expect("import started");
    assert_eq!(app.mode_status, format!("Importing hero.glb (job #{job})"));
    assert_ne!(app.vis_scene_source, VisBufferSceneSource::ImportedMesh);
    finish(&mut app, job);
    assert_eq!(app.vis_scene_source, VisBufferSceneSource::ImportedMesh);
}

#[test]
fn an_import_does_not_reach_a_project_loaded_meanwhile() {
    let dir = Scratch::new("project");
    let triangle = dir.file("triangle.obj", TRIANGLE);
    let project = dir.0.join("demo.bssession");
    let mut app = DesktopStudioApp::new_cpu_preview();

    // Saving is not loading: the import goes on.
    let job = app.start_mesh_import(MeshFormat::Obj, &triangle).unwrap();
    app.save_project_as(&project).expect("save");
    finish(&mut app, job);
    assert_eq!(app.mode_status, "obj triangle.obj (1 tris)");

    // Loading in place, as F7 does.
    let job = app.start_mesh_import(MeshFormat::Obj, &triangle).unwrap();
    app.load_session_from_path(&project).expect("load");
    let loaded = scene(&app);
    finish(&mut app, job);
    assert_eq!(app.mode_status, "Cancelled import of triangle.obj");
    assert_eq!(scene(&app), loaded);

    // Opening replaces the app.
    app.start_mesh_import(MeshFormat::Obj, &triangle).unwrap();
    app.open_project(&project).expect("open");
    assert_eq!(app.mesh_import_job(), None);
    let opened = scene(&app);
    app.step_and_render().expect("render");
    assert_eq!(scene(&app), opened);
}
