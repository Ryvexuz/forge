//! Slow UI actions on the job pool.
//!
//! # Mesh import
//!
//! [`DesktopStudioApp::start_mesh_import`] reads an OBJ or GLB file and builds
//! its cluster DAG on a worker. A later frame installs the finished mesh on the
//! main thread, through the completion queue in `live_runs`. Until then the
//! current scene stays as it is, and it is also kept if the import fails or is
//! cancelled.
//!
//! One import runs at a time: starting another cancels the first, so the scene
//! always ends up showing the file that was picked last. Loading or closing a
//! project cancels the import too.

use std::fs::File;
use std::io::Read;
use std::path::Path;

use adaptive_geom::{ClusterDag, SourceMesh};
use asset_db::AssetDb;
use live_link::import_glb_mesh_bytes;

use crate::DesktopStudioApp;
use crate::bridge_jobs::{BridgeJob, BridgeJobContext, BridgeJobError};

/// Largest GLB file Studio imports, the same as for a glTF `.bin` sidecar. OBJ
/// files have their own limit in [`SourceMesh::from_obj_path`].
pub const MAX_GLB_BYTES: u64 = 128 * 1024 * 1024;

/// A GLB is read in pieces of this size, with a cancel check before each.
const READ_CHUNK_BYTES: u64 = 4 * 1024 * 1024;

/// A mesh file format Studio can import.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MeshFormat {
    /// Wavefront `.obj`.
    Obj,
    /// Binary glTF 2.0, `.glb`.
    Glb,
}

/// What a project package later needs from the imported file.
enum MeshSource {
    Obj(SourceMesh),
    Glb(Vec<u8>),
}

/// A mesh the worker has finished, ready to be shown.
struct ImportedMesh {
    file_name: String,
    source: MeshSource,
    dag: ClusterDag,
    status: String,
}

#[derive(Debug)]
struct ActiveImport {
    file_name: String,
    job: BridgeJob<ImportedMesh, String>,
}

/// The app's background UI actions. Dropping it cancels them.
#[derive(Debug, Default)]
pub(crate) struct State {
    /// Whether imports from the path prompt run in the background.
    background_imports: bool,
    import: Option<ActiveImport>,
}

impl State {
    /// The state for a project that replaces this one: settings, but no work.
    pub(crate) fn for_next_project(&self) -> Self {
        Self {
            background_imports: self.background_imports,
            import: None,
        }
    }

    /// Stops the running import. The frame loop reports it as cancelled.
    pub(crate) fn cancel_import(&self) {
        if let Some(import) = &self.import {
            import.job.cancel();
        }
    }
}

/// Refuses a file that cannot be imported, without reading it.
fn check_mesh_file(format: MeshFormat, path: &Path) -> Result<(), String> {
    let meta =
        std::fs::metadata(path).map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a file", path.display()));
    }
    match format {
        MeshFormat::Obj => Ok(()),
        MeshFormat::Glb => check_glb_size(path, meta.len(), MAX_GLB_BYTES),
    }
}

fn check_glb_size(path: &Path, bytes: u64, max_bytes: u64) -> Result<(), String> {
    if bytes > max_bytes {
        return Err(format!(
            "GLB file {} ({bytes} bytes) exceeds the {} MiB limit",
            path.display(),
            max_bytes / (1024 * 1024)
        ));
    }
    Ok(())
}

/// Reads a GLB of at most `max_bytes`, even if the file grows meanwhile.
fn read_glb(
    path: &Path,
    max_bytes: u64,
    is_cancelled: impl Fn() -> bool,
) -> Result<Vec<u8>, String> {
    let failed = |e: std::io::Error| format!("failed to read GLB {}: {e}", path.display());
    let mut file = File::open(path).map_err(failed)?;
    let expected = file.metadata().map_err(failed)?.len();
    check_glb_size(path, expected, max_bytes)?;
    let mut bytes = Vec::with_capacity(expected as usize);
    loop {
        if is_cancelled() {
            return Err("cancelled".into());
        }
        let read = (&mut file)
            .take(READ_CHUNK_BYTES)
            .read_to_end(&mut bytes)
            .map_err(failed)?;
        check_glb_size(path, bytes.len() as u64, max_bytes)?;
        if read == 0 {
            return Ok(bytes);
        }
    }
}

/// The worker's part of an import. It gives the same mesh and status text as
/// `load_obj_from_path` and `load_glb_from_path`.
fn read_mesh(
    ctx: &BridgeJobContext<'_>,
    format: MeshFormat,
    path: &Path,
    file_name: String,
) -> Result<ImportedMesh, String> {
    ctx.set_progress(0.05, "reading the file");
    let (mesh, name, glb) = match format {
        MeshFormat::Obj => (SourceMesh::from_obj_path(path)?, file_name.clone(), None),
        MeshFormat::Glb => {
            let bytes = read_glb(path, MAX_GLB_BYTES, || ctx.is_cancelled())?;
            ctx.set_progress(0.3, "decoding the mesh");
            let decoded = import_glb_mesh_bytes(&bytes)?;
            let mesh = SourceMesh {
                positions: decoded.positions,
                normals: decoded.normals,
                colors: decoded.colors,
                indices: decoded.indices,
                is_foliage: false,
            };
            (mesh, decoded.name, Some(bytes))
        }
    };
    if ctx.is_cancelled() {
        return Err("cancelled".into());
    }
    ctx.set_progress(0.5, "building the mesh");
    let dag = ClusterDag::build(&mesh);
    let tris = mesh.indices.len();
    let (label, source) = match glb {
        Some(bytes) => ("glb", MeshSource::Glb(bytes)),
        None => ("obj", MeshSource::Obj(mesh)),
    };
    Ok(ImportedMesh {
        file_name,
        source,
        dag,
        status: format!("{label} {name} ({tris} tris)"),
    })
}

impl DesktopStudioApp {
    /// Makes OBJ and GLB imports from the path prompt run in the background.
    /// Off by default, so scripts and headless runs see the mesh at once. The
    /// setting carries over when another project is opened.
    pub fn set_background_mesh_imports(&mut self, on: bool) {
        self.background_actions.background_imports = on;
    }

    /// The job number of the import that has not been installed yet.
    #[must_use]
    pub fn mesh_import_job(&self) -> Option<u64> {
        let import = self.background_actions.import.as_ref()?;
        Some(import.job.job_id())
    }

    /// Starts importing `path` in the background and returns the job number.
    ///
    /// A missing file or an oversized GLB is refused here, and an import that is
    /// already running then goes on. Later failures are shown in the status line.
    pub fn start_mesh_import(&mut self, format: MeshFormat, path: &Path) -> Result<u64, String> {
        check_mesh_file(format, path)?;
        let file_name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(match format {
                MeshFormat::Obj => "mesh.obj",
                MeshFormat::Glb => "asset.glb",
            })
            .to_string();
        let (worker_path, worker_name) = (path.to_owned(), file_name.clone());
        let job = BridgeJob::spawn_with_context(
            &mut self.bg_pool,
            format!("import-{file_name}"),
            move |ctx, _db| read_mesh(ctx, format, &worker_path, worker_name),
        )
        .map_err(|e| e.to_string())?;
        let job_id = job.job_id();

        if let Some(previous) = self.background_actions.import.take() {
            self.jobs_panel
                .unregister_cancel_token(previous.job.job_id());
            previous.job.cancel_in_pool(&self.bg_pool);
        }
        // Unlike the pool's flag, the token also stops a finished import that has
        // not been installed.
        let token = job.cancel_token();
        self.jobs_panel
            .register_cancel_fn(job_id, move || token.cancel());
        let completions = self.live_runs.completions();
        job.on_finished(move || completions.push(move |app| app.finish_mesh_import(job_id)));
        self.mode_status = format!("Importing {file_name} (job #{job_id})");
        self.background_actions.import = Some(ActiveImport { file_name, job });
        Ok(job_id)
    }

    /// Cancels the running import and keeps the current scene. `false` if there
    /// is none.
    pub fn cancel_mesh_import(&mut self) -> bool {
        let Some(import) = &self.background_actions.import else {
            return false;
        };
        import.job.cancel_in_pool(&self.bg_pool);
        self.mode_status = format!("Cancelling import of {}", import.file_name);
        true
    }

    /// Imports a mesh for the path prompt, in the background if that is on.
    pub(crate) fn import_mesh_from_prompt(
        &mut self,
        format: MeshFormat,
        path: &Path,
    ) -> Result<(), String> {
        if self.background_actions.background_imports {
            return self.start_mesh_import(format, path).map(drop);
        }
        check_mesh_file(format, path)?;
        match format {
            MeshFormat::Obj => self.load_obj_from_path(path),
            MeshFormat::Glb => self.load_glb_from_path(path).map(drop),
        }
    }

    fn finish_mesh_import(&mut self, job_id: u64) {
        let import = &mut self.background_actions.import;
        // A newer import may have replaced this one.
        let Some(ActiveImport { file_name, job }) =
            import.take_if(|import| import.job.job_id() == job_id)
        else {
            return;
        };
        self.jobs_panel.unregister_cancel_token(job_id);
        // An import has no asset records, so there is nothing to merge.
        match job.wait_and_commit(&mut AssetDb::new()) {
            Ok(done) => self.install_mesh(done.output),
            Err(BridgeJobError::Cancelled) => {
                self.mode_status = format!("Cancelled import of {file_name}");
            }
            Err(error) => {
                let message = match error {
                    BridgeJobError::Bridge(message) => message,
                    other => other.to_string(),
                };
                self.show_ui_error(&format!("Import of {file_name} failed"), &message);
            }
        }
    }

    fn install_mesh(&mut self, mesh: ImportedMesh) {
        match mesh.source {
            MeshSource::Obj(source) => {
                self.imported_glb_bytes = None;
                self.imported_mesh_source = Some((mesh.file_name.clone(), source));
                self.cli_obj_input = Some(mesh.file_name);
            }
            MeshSource::Glb(bytes) => {
                self.imported_glb_bytes = Some(bytes);
                self.imported_mesh_source = None;
                self.cli_glb_input = Some(mesh.file_name);
            }
        }
        self.activate_imported_dag(mesh.dag, false, mesh.status);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn scratch(name: &str) -> std::path::PathBuf {
        crate::scratch::create_dir(foundation::native::resolve_scratch_dir(None), name)
    }

    fn import(format: MeshFormat, path: &Path) -> DesktopStudioApp {
        let mut app = DesktopStudioApp::new_cpu_preview();
        let job = app.start_mesh_import(format, path).expect("start");
        app.bg_pool.take_job(job).expect("job").wait();
        app.drain_completions();
        app
    }

    /// The parts of an import that only a project package reads.
    #[test]
    fn package_inputs_match_the_synchronous_import() {
        let dir = scratch("mesh-import-package");
        let obj = dir.join("tri.obj");
        std::fs::write(&obj, "v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n").unwrap();
        let glb = dir.join("hero.glb");
        let mut sync = DesktopStudioApp::new_cpu_preview();
        sync.export_dcc_hero_glb(&glb).unwrap();

        sync.load_obj_from_path(&obj).unwrap();
        let app = import(MeshFormat::Obj, &obj);
        assert_eq!(app.cli_obj_input, sync.cli_obj_input);
        assert!(app.imported_glb_bytes.is_none());
        assert_eq!(
            format!("{:?}", app.imported_mesh_source),
            format!("{:?}", sync.imported_mesh_source)
        );

        sync.load_glb_from_path(&glb).unwrap();
        let app = import(MeshFormat::Glb, &glb);
        assert_eq!(app.cli_glb_input, sync.cli_glb_input);
        assert!(app.imported_mesh_source.is_none());
        assert!(app.imported_glb_bytes.is_some());
        assert_eq!(app.imported_glb_bytes, sync.imported_glb_bytes);
    }

    #[test]
    fn a_glb_that_grows_or_is_cancelled_stops_being_read() {
        let path = scratch("mesh-import-read").join("growing.glb");
        std::fs::write(&path, [7; 100]).unwrap();
        assert_eq!(read_glb(&path, 100, || false).unwrap(), [7; 100]);
        assert_eq!(read_glb(&path, 100, || true).unwrap_err(), "cancelled");

        // The file grows after its size was checked, before the first read.
        let grown = Cell::new(false);
        let error = read_glb(&path, 100, || {
            if !grown.replace(true) {
                std::fs::write(&path, [7; 101]).unwrap();
            }
            false
        })
        .unwrap_err();
        assert!(error.contains("(101 bytes) exceeds"), "{error}");
    }
}
