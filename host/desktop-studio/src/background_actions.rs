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
//!
//! # MP4 export, game package and FEM
//!
//! Each of these [`BackgroundAction`]s copies its input when it starts, so later
//! edits do not reach it. Its worker returns a closure that publishes the result,
//! and a later frame runs that on the main thread. Exported files are built in a
//! [`StagingDir`] until then, so a job that fails or is cancelled leaves the old
//! files alone.
//!
//! One job of each kind runs at a time. A second export is refused. A new FEM
//! solve replaces the running one, and a solve whose beam was edited meanwhile is
//! discarded. Loading or closing a project cancels all of them.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use adaptive_geom::SourceMesh;
use asset_db::{AssetDb, AssetId, AssetRecord, ProvenanceRecord};
use foundation::json::{JsonValue, parse_json, to_json_canonical};
use live_link::LiveDocument;

use crate::bridge_jobs::{BridgeJob, BridgeJobContext, BridgeJobError};
use crate::capability_pipeline::{self, FemPipelineResult};
use crate::document_undo::{DocumentKind, DocumentUndoStatus, SimEdit};
use crate::import_scene::PreparedMesh;
use crate::jobs_panel::PublicationOutcome;
use crate::media_export::REEL_FRAMES;
use crate::modes_ui::resolve_scratch_file;
use crate::studio_shell::StudioMode;
use crate::studio_shell::interactive::SimStudioState;
use crate::{DesktopStudioApp, SessionIdentity, VisBufferSceneSource};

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

/// Keep the dispatching session alive without retaining the app. The status
/// line is shared with other actions. A load may replace our pending notice
/// once, but a second load must not revive an even older cancellation.
#[derive(Debug)]
struct ActionOwner {
    session: SessionIdentity,
    notice: RefCell<Option<String>>,
    retired: Cell<bool>,
}

impl ActionOwner {
    fn new(app: &DesktopStudioApp) -> Self {
        Self {
            session: app.session_identity.clone(),
            notice: RefCell::new(Some(app.mode_status.clone())),
            retired: Cell::new(false),
        }
    }

    fn retire(&self, notice: &str) {
        let already_retired = self.retired.replace(true);
        self.notice
            .replace((!already_retired).then(|| notice.to_owned()));
    }

    fn owns_status(&self, app: &DesktopStudioApp) -> bool {
        self.notice.borrow().as_ref() == Some(&app.mode_status)
    }

    fn current(&self, app: &DesktopStudioApp) -> bool {
        !self.retired.get() && self.session == app.session_identity
    }
}

/// Only record the assets the action may replace. Reusing an old version
/// number, or changing just an edge, is still a different incumbent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AssetState {
    record: AssetRecord,
    dependencies: Vec<AssetId>,
    provenance: Option<ProvenanceRecord>,
}

pub(crate) fn asset_state(db: &AssetDb, uri: &str) -> Option<AssetState> {
    let record = db.get_by_uri(uri)?;
    Some(AssetState {
        record: record.clone(),
        dependencies: db.dependencies(record.id),
        provenance: db.provenance(record.id).cloned(),
    })
}

#[derive(Debug, PartialEq)]
struct MeshSelection {
    source: VisBufferSceneSource,
    revision: Option<u64>,
    hero: bool,
    model: bool,
    instanced: bool,
    entity: Option<u64>,
    bounds: Option<([f32; 3], f32)>,
    triangles: Option<usize>,
}

impl MeshSelection {
    fn capture(app: &DesktopStudioApp) -> Self {
        Self {
            source: app.vis_scene_source,
            revision: app.imported_mesh.as_ref().map(|m| m.revision),
            hero: app.hero_mesh_active,
            model: app.model_visible,
            instanced: app.active_instanced_scene.is_some(),
            entity: app.selected_entity_id,
            bounds: app.imported_focus,
            triangles: app.imported_dag.as_ref().map(|dag| dag.source_tri_count),
        }
    }
}

#[derive(Debug)]
struct ActiveImport {
    owner: ActionOwner,
    selection: Option<MeshSelection>,
    path: PathBuf,
    source: FileRevision,
    file_name: String,
    job: BridgeJob<PreparedMesh, String>,
}

/// A slow UI action other than the mesh import.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackgroundAction {
    ExportMp4,
    PackageGame,
    SolveFem,
}

impl BackgroundAction {
    /// The name used in status messages.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::ExportMp4 => "MP4 export",
            Self::PackageGame => "Game package",
            Self::SolveFem => "FEM solve",
        }
    }

    const fn job_label(self) -> &'static str {
        match self {
            Self::ExportMp4 => "export-mp4",
            Self::PackageGame => "package-game",
            Self::SolveFem => "solve-fem",
        }
    }
}

/// Reports progress between two parts of the work. Fails once the job has been
/// cancelled, which ends the work.
pub(crate) type Step<'a> = &'a dyn Fn(f32, &str) -> Result<(), String>;

/// The pool knows whether computation succeeded. Only the owner can tell
/// whether the result still belongs to this project at publication time.
pub(crate) enum Publication {
    Published(String),
    Discarded(String),
}

type Publish = Box<dyn FnOnce(&mut DesktopStudioApp) -> Result<Publication, String> + Send>;

#[derive(Debug)]
struct ActiveAction {
    owner: ActionOwner,
    action: BackgroundAction,
    study: bool,
    job: BridgeJob<Publish, String>,
    beam: Option<Arc<BeamRequest>>,
}

/// Changes to the contents, including the worker's own files, are expected.
#[derive(Debug)]
struct DirectoryIdentity {
    id: foundation::file_id::FileId,
    // Keep creation time alongside FileId to detect reuse if the directory
    // cannot be pinned open.
    created: Option<std::time::SystemTime>,
    // Keep the inode from being recycled on unlink where permissions allow
    // opening the directory. A writable folder need not be readable.
    #[cfg(unix)]
    _pin: Option<fs::ReadDir>,
}

/// The identity of the folder `path` leads to. A link to a folder has its own,
/// which the link that replaces it can be given again.
fn folder_id(path: &Path) -> std::io::Result<foundation::file_id::FileId> {
    foundation::file_id::FileId::from_path(&fs::canonicalize(path)?)
}

impl DirectoryIdentity {
    fn new(path: &Path, metadata: &fs::Metadata) -> Result<Self, String> {
        let id = folder_id(path)
            .map_err(|e| format!("inspect output folder {}: {e}", path.display()))?;
        Ok(Self {
            id,
            created: metadata.created().ok(),
            #[cfg(unix)]
            _pin: fs::read_dir(path).ok(),
        })
    }

    fn matches(&self, path: &Path, current: &fs::Metadata) -> bool {
        let Ok(id) = folder_id(path) else {
            return false;
        };
        if self.id != id {
            return false;
        }
        #[cfg(unix)]
        {
            self.created == current.created().ok()
        }
        #[cfg(not(unix))]
        {
            self.created
                .is_some_and(|time| current.created().ok() == Some(time))
        }
    }
}

fn is_link(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0 // FILE_ATTRIBUTE_REPARSE_POINT
    }
    #[cfg(not(windows))]
    {
        metadata.is_symlink()
    }
}

/// Observe the selected directory itself, including an explicitly absent
/// package destination. Per-file stamps alone cannot identify an empty folder.
#[derive(Debug)]
pub(crate) struct FolderRevision {
    path: PathBuf,
    identity: Option<DirectoryIdentity>,
}

impl FolderRevision {
    fn inspect(path: &Path) -> Result<Option<fs::Metadata>, String> {
        match fs::metadata(path) {
            Ok(meta) if meta.is_dir() => Ok(Some(meta)),
            Ok(_) => Err(format!("output folder changed: {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("inspect output folder {}: {e}", path.display())),
        }
    }

    pub(crate) fn capture(path: &Path) -> Result<Self, String> {
        let identity = match Self::inspect(path)? {
            Some(m) => Some(DirectoryIdentity::new(path, &m)?),
            None => None,
        };
        Ok(Self {
            path: path.to_owned(),
            identity,
        })
    }

    pub(crate) fn exists(&self) -> bool {
        self.identity.is_some()
    }

    pub(crate) fn check(&self) -> Result<(), String> {
        match (&self.identity, Self::inspect(&self.path)?) {
            (None, None) => Ok(()),
            (Some(old), Some(now)) if old.matches(&self.path, &now) => Ok(()),
            _ => Err(format!("output folder changed: {}", self.path.display())),
        }
    }
}

/// Bind the nearest existing parent when the user starts the export. Only
/// missing descendants approved at dispatch may be created on the worker.
/// These checks cover changes between dispatch, staging and publication.
/// A concurrent writer can still race an individual check and filesystem call.
#[derive(Debug)]
pub(crate) struct StagingPlan {
    path: PathBuf,
    anchor: FolderRevision,
}

impl StagingPlan {
    pub(crate) fn beside(
        target: &Path,
        purpose: &str,
        create_missing_parents: bool,
    ) -> Result<Self, String> {
        Self::new(
            StagingDir::path_beside(target, purpose),
            create_missing_parents,
        )
    }

    fn new(path: PathBuf, create_missing_parents: bool) -> Result<Self, String> {
        let path = std::path::absolute(path).map_err(|e| format!("staging path: {e}"))?;
        for parent in path.ancestors().skip(1) {
            let anchor = FolderRevision::capture(parent)?;
            if anchor.exists() {
                return Ok(Self { path, anchor });
            }
            if !create_missing_parents {
                return Err(format!(
                    "Parent folder does not exist: {}",
                    parent.display()
                ));
            }
        }
        Err(format!("missing staging parent for {}", path.display()))
    }

    pub(crate) fn create(&self) -> Result<StagingDir, String> {
        self.anchor.check()?;
        let parent = self.path.parent().ok_or("missing staging parent")?;
        let suffix = parent
            .strip_prefix(&self.anchor.path)
            .map_err(|e| e.to_string())?;
        let mut current = self.anchor.path.clone();
        for part in suffix {
            current.push(part);
            // Another export may have created a shared parent. Never follow
            // a link introduced in a previously absent path component.
            if let Err(e) = fs::create_dir(&current)
                && e.kind() != std::io::ErrorKind::AlreadyExists
            {
                return Err(format!(
                    "create output directory {}: {e}",
                    current.display()
                ));
            }
            if !current
                .symlink_metadata()
                .is_ok_and(|m| m.is_dir() && !is_link(&m))
            {
                return Err(format!("output folder changed: {}", current.display()));
            }
        }
        let parent = FolderRevision::capture(parent)?;
        if !parent.exists() {
            return Err(format!("output folder changed: {}", parent.path.display()));
        }
        self.anchor.check()?;
        fs::create_dir(&self.path)
            .map_err(|e| format!("create staging folder {}: {e}", self.path.display()))?;
        let identity = self
            .path
            .symlink_metadata()
            .map_err(|e| format!("inspect staging folder {}: {e}", self.path.display()))?;
        if !identity.is_dir() || is_link(&identity) {
            return Err(format!(
                "staging folder {} was replaced",
                self.path.display()
            ));
        }
        Ok(StagingDir {
            path: self.path.clone(),
            parent,
            identity: DirectoryIdentity::new(&self.path, &identity)?,
            keep: Cell::new(false),
        })
    }
}

/// A private folder for files that are not finished. Removed on drop.
#[derive(Debug)]
pub(crate) struct StagingDir {
    path: PathBuf,
    parent: FolderRevision,
    identity: DirectoryIdentity,
    keep: Cell<bool>,
}

impl StagingDir {
    /// An unused name beside `target`, so that finished files can be moved there.
    pub(crate) fn path_beside(target: &Path, purpose: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let name = loop {
            let name = format!(
                ".studio-{purpose}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            );
            // A user can choose any output name, including our next temporary
            // name. A staging guard may never own the destination itself.
            if !target
                .file_name()
                .is_some_and(|leaf| leaf.to_string_lossy().eq_ignore_ascii_case(&name))
            {
                break name;
            }
        };
        match target.parent().filter(|p| !p.as_os_str().is_empty()) {
            Some(parent) => parent.join(name),
            None => Path::new(".").join(name),
        }
    }

    /// Immediate staging for synchronous callers. Queued exports capture a
    /// StagingPlan at dispatch, before the filesystem can change under them.
    pub(crate) fn create(path: PathBuf) -> Result<Self, String> {
        StagingPlan::new(path, true)?.create()
    }

    pub(crate) fn file(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }

    /// A failed rollback may leave the only copy of a user's file in here.
    pub(crate) fn preserve(&self) {
        self.keep.set(true);
    }

    pub(crate) fn cleanup(&self) -> Result<(), String> {
        self.cleanup_with(|path| fs::remove_dir_all(path))
    }

    /// Run a format's own cleanup under the same ownership and recovery checks
    /// as the default. A partial cleanup must never fall back to recursive removal.
    pub(crate) fn cleanup_with(
        &self,
        remove: impl FnOnce(&Path) -> std::io::Result<()>,
    ) -> Result<(), String> {
        if self.keep.replace(true) {
            return Ok(());
        }
        let path = &self.path;
        let failed = |e| format!("remove staging folder {}: {e}", path.display());
        let current = match path.symlink_metadata() {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(failed(e)),
        };
        self.parent.check()?;
        self.check_identity(&current)?;
        remove(path).map_err(failed)
    }

    pub(crate) fn check_owner(&self) -> Result<(), String> {
        self.parent.check()?;
        let current = self
            .path
            .symlink_metadata()
            .map_err(|e| format!("inspect staging folder {}: {e}", self.path.display()))?;
        self.check_identity(&current)
    }

    fn check_identity(&self, current: &fs::Metadata) -> Result<(), String> {
        let path = &self.path;
        if !current.is_dir() || is_link(current) || !self.identity.matches(path, current) {
            return Err(format!("staging folder {} was replaced", path.display()));
        }
        Ok(())
    }
}

impl Drop for StagingDir {
    fn drop(&mut self) {
        let _ = self.cleanup();
    }
}

/// The app's background UI actions. Dropping it cancels them.
#[derive(Debug, Default)]
pub(crate) struct State {
    /// Whether imports from the path prompt run in the background.
    background_imports: bool,
    import: Option<ActiveImport>,
    /// Whether the UI buttons start [`BackgroundAction`]s instead of waiting.
    background_buttons: bool,
    actions: Vec<ActiveAction>,
}

impl Drop for State {
    /// Only the worker or its completed publication owns the staging guard.
    /// Cancelling must neither race a write nor remove a name we never acquired.
    fn drop(&mut self) {
        for active in &self.actions {
            active.job.cancel();
        }
    }
}

impl State {
    /// Once the owner installs another scene, even switching back to one
    /// with identical bounds must not revive an earlier import request.
    pub(crate) fn scene_replaced(&mut self) {
        if let Some(import) = &mut self.import {
            import.selection = None;
        }
    }

    /// The state for a project that replaces this one: settings, but no work.
    pub(crate) fn for_next_project(&self) -> Self {
        Self {
            background_imports: self.background_imports,
            import: None,
            background_buttons: self.background_buttons,
            actions: Vec::new(),
        }
    }

    /// Release the old project's queued snapshots immediately, even when all
    /// workers are busy. The frame loop still owns the cancellation notices.
    pub(crate) fn retire_session(
        &self,
        notice: &str,
        pool: &crate::background_jobs::BackgroundComputePool,
    ) {
        if let Some(import) = &self.import {
            import.owner.retire(notice);
            import.job.cancel_in_pool(pool);
        }
        for active in &self.actions {
            active.owner.retire(notice);
            active.job.cancel_in_pool(pool);
        }
    }
}

/// A cheap dispatch and publication check. Follow user-selected import paths
/// but never follow an output leaf that was replaced by a symlink.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileRevision {
    id: foundation::file_id::FileId,
    len: u64,
    modified: Option<std::time::SystemTime>,
    permissions: fs::Permissions,
    #[cfg(unix)]
    ctime: (i64, i64),
    #[cfg(not(unix))]
    created: Option<std::time::SystemTime>,
}

impl FileRevision {
    pub(crate) fn capture(id: foundation::file_id::FileId, meta: &fs::Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Self {
            id,
            len: meta.len(),
            modified: meta.modified().ok(),
            permissions: meta.permissions(),
            #[cfg(unix)]
            ctime: (meta.ctime(), meta.ctime_nsec()),
            #[cfg(not(unix))]
            created: meta.created().ok(),
        }
    }

    pub(crate) fn from_file(file: &File) -> std::io::Result<Self> {
        let meta = file.metadata()?;
        let id = foundation::file_id::FileId::from_file(file)?;
        Ok(Self::capture(id, &meta))
    }

    pub(crate) fn unchanged(&self, path: &Path) -> bool {
        File::open(path).is_ok_and(|file| {
            file.metadata().is_ok_and(|meta| meta.is_file())
                && Self::from_file(&file).is_ok_and(|now| *self == now)
        })
    }
}

pub(crate) fn output_revision(path: &Path) -> Result<Option<FileRevision>, String> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && !is_link(&meta) => {
            let id = foundation::file_id::FileId::from_path(path)
                .map_err(|e| format!("inspect output {}: {e}", path.display()))?;
            Ok(Some(FileRevision::capture(id, &meta)))
        }
        Ok(_) => Err(format!(
            "output changed or is not a file: {}",
            path.display()
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("inspect output {}: {e}", path.display())),
    }
}

/// Pin the files that the exporter actually created, including partial writes.
/// An open handle tracks in-place edits without adopting a replacement file.
#[derive(Default)]
pub(crate) struct StagedFiles(BTreeMap<PathBuf, Staged>);

enum Staged {
    Open(File),
    /// Closed so that its folder can move. The identity and state it had.
    Closed(FileRevision),
}

impl Staged {
    fn revision(&self) -> std::io::Result<FileRevision> {
        match self {
            Self::Open(file) => FileRevision::from_file(file),
            Self::Closed(revision) => Ok(revision.clone()),
        }
    }
}

impl StagedFiles {
    pub(crate) fn create(&mut self, path: &Path) -> std::io::Result<&mut File> {
        use std::collections::btree_map::Entry;
        let Entry::Vacant(slot) = self.0.entry(path.to_owned()) else {
            return Err(std::io::ErrorKind::AlreadyExists.into());
        };
        match slot.insert(Staged::Open(File::create_new(path)?)) {
            Staged::Open(file) => Ok(file),
            Staged::Closed(_) => unreachable!("inserted open"),
        }
    }

    pub(crate) fn revision(&self, path: &Path) -> Result<FileRevision, String> {
        let staged = self
            .0
            .get(path)
            .ok_or_else(|| format!("unstaged file: {}", path.display()))?;
        staged
            .revision()
            .map_err(|e| format!("{}: {e}", path.display()))
    }

    pub(crate) fn check(&self, label: &str) -> Result<(), String> {
        for (path, staged) in &self.0 {
            let owned = staged
                .revision()
                .map_err(|e| format!("{}: {e}", path.display()))?;
            if output_revision(path)? != Some(owned) {
                return Err(format!("staged {label} changed: {}", path.display()));
            }
        }
        Ok(())
    }

    /// Checks every file, then lets go of its handle. Windows refuses to move
    /// a folder while a file below it is open. Later checks and cleanup compare
    /// against the identity recorded here.
    pub(crate) fn close(&mut self, label: &str) -> Result<(), String> {
        self.check(label)?;
        for (path, staged) in &mut self.0 {
            let revision = staged
                .revision()
                .map_err(|e| format!("{}: {e}", path.display()))?;
            *staged = Staged::Closed(revision);
        }
        Ok(())
    }

    pub(crate) fn published(&mut self, path: &Path) {
        self.0.remove(path);
    }

    /// The caller has checked the directory's own identity. Never descend
    /// into other folders or remove entries just because the name matches.
    pub(crate) fn remove_in(&mut self, dir: &Path) {
        self.0.retain(|path, staged| {
            if path.parent() != Some(dir) {
                return true;
            }
            // Other hard links of an open file mean someone else is using it.
            #[cfg(unix)]
            let shared = matches!(staged, Staged::Open(file) if file
                .metadata()
                .is_ok_and(|meta| std::os::unix::fs::MetadataExt::nlink(&meta) != 1));
            #[cfg(not(unix))]
            let shared = false;
            if let Ok(owned) = staged.revision() {
                remove_payload(path, &owned, shared);
            }
            false
        });
    }
}

fn remove_payload(path: &Path, owned: &FileRevision, shared: bool) {
    let same =
        |candidate: &Path| matches!(output_revision(candidate), Ok(Some(now)) if now == *owned);
    if same(path) {
        let _ = fs::remove_file(path);
        return;
    }
    // A renamed worker file remains ours. Do not follow extra hard links
    // or search outside the checked parent.
    if shared {
        return;
    }
    if matches!(output_revision(path), Ok(None))
        && let Ok(mut entries) = fs::read_dir(path.parent().unwrap())
        && let Some(renamed) = entries.find_map(|item| {
            let candidate = item.ok()?.path();
            same(&candidate).then_some(candidate)
        })
    {
        let _ = fs::remove_file(renamed);
    }
}

/// Refuses a file that cannot be imported, without reading it.
fn check_mesh_file(format: MeshFormat, path: &Path) -> Result<FileRevision, String> {
    let file = File::open(path).map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a file", path.display()));
    }
    if format == MeshFormat::Glb {
        check_glb_size(path, meta.len(), MAX_GLB_BYTES)?;
    }
    let id = foundation::file_id::FileId::from_file(&file)
        .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    Ok(FileRevision::capture(id, &meta))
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

/// Read exactly the observed length. Only one extra byte is ever probed,
/// even when a writer appends faster than our reader can consume the file.
fn read_mesh_bytes(
    path: &Path,
    format: MeshFormat,
    max_bytes: u64,
    is_cancelled: impl Fn() -> bool,
) -> Result<Vec<u8>, String> {
    let label = match format {
        MeshFormat::Glb => "GLB",
        MeshFormat::Obj => "OBJ",
    };
    let failed = |e: std::io::Error| format!("failed to read {label} {}: {e}", path.display());
    let source = check_mesh_file(format, path)?;
    let check_size = |len| match format {
        MeshFormat::Glb => check_glb_size(path, len, max_bytes),
        MeshFormat::Obj if len > max_bytes => Err(format!(
            "OBJ file {} ({len} bytes) exceeds 64 MiB limit",
            path.display()
        )),
        MeshFormat::Obj => Ok(()),
    };
    check_size(source.len)?;
    let mut file = File::open(path).map_err(failed)?;
    let changed = || format!("{label} source changed while reading {}", path.display());
    if source != FileRevision::from_file(&file).map_err(failed)? {
        return Err(changed());
    }
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(source.len as usize)
        .map_err(|e| format!("read {label}: {e}"))?;
    bytes.resize(source.len as usize, 0);
    for chunk in bytes.chunks_mut(READ_CHUNK_BYTES as usize) {
        if is_cancelled() {
            return Err("cancelled".into());
        }
        file.read_exact(chunk).map_err(failed)?;
    }
    if is_cancelled() {
        return Err("cancelled".into());
    }
    let grew = file.read(&mut [0u8; 1]).map_err(failed)? != 0;
    let after = FileRevision::from_file(&file).map_err(failed)?;
    if grew {
        check_size(after.len.max(source.len + 1))?;
    }
    if grew || source != after || !source.unchanged(path) {
        return Err(changed());
    }
    Ok(bytes)
}

pub(crate) fn read_glb(
    path: &Path,
    max_bytes: u64,
    is_cancelled: impl Fn() -> bool,
) -> Result<Vec<u8>, String> {
    read_mesh_bytes(path, MeshFormat::Glb, max_bytes, is_cancelled)
}

pub(crate) fn read_obj(path: &Path, is_cancelled: impl Fn() -> bool) -> Result<SourceMesh, String> {
    // Same limit and parser as SourceMesh::from_obj_path.
    let bytes = read_mesh_bytes(path, MeshFormat::Obj, 64 * 1024 * 1024, is_cancelled)?;
    let text = std::str::from_utf8(&bytes)
        .map_err(|e| format!("failed to read OBJ {}: invalid UTF-8: {e}", path.display()))?;
    SourceMesh::from_obj_str(text)
}

/// The worker's part of an import. It gives the same mesh and status text as
/// `load_obj_from_path` and `load_glb_from_path`.
fn read_mesh(
    ctx: &BridgeJobContext<'_>,
    format: MeshFormat,
    path: &Path,
    file_name: String,
) -> Result<PreparedMesh, String> {
    use crate::session::{ImportedMeshDoc, StoredMesh};

    ctx.set_progress(0.05, "reading the file");
    let mesh = match format {
        MeshFormat::Obj => StoredMesh::Obj(read_obj(path, || ctx.is_cancelled())?),
        MeshFormat::Glb => {
            let bytes = read_glb(path, MAX_GLB_BYTES, || ctx.is_cancelled())?;
            ctx.set_progress(0.3, "decoding the mesh");
            StoredMesh::Glb(bytes)
        }
    };
    let doc = ImportedMeshDoc {
        name: file_name,
        shown: true,
        mesh,
    };
    PreparedMesh::prepare(doc, || {
        if ctx.is_cancelled() {
            return Err("cancelled".into());
        }
        ctx.set_progress(0.5, "building the mesh");
        Ok(())
    })
}

/// The solver result of the Sim panel's beam.
const BEAM_RESULT_URI: &str = "sim://fem/beam_solution.json";

/// A newer solution of the very same inputs is still a newer result.
fn same_solution(a: &SimStudioState, b: &SimStudioState) -> bool {
    a.solve_count == b.solve_count
        && a.max_deflection_mm == b.max_deflection_mm
        && a.max_stress_mpa == b.max_stress_mpa
        && a.safety_factor == b.safety_factor
        && a.natural_freq_hz == b.natural_freq_hz
        && a.solver_label == b.solver_label
        && a.relative_stress == b.relative_stress
        && a.profile_y == b.profile_y
        && a.surface.as_ref().map(std::sync::Arc::as_ptr)
            == b.surface.as_ref().map(std::sync::Arc::as_ptr)
}

/// Whether `a` and `b` describe the same beam and load.
fn same_beam(a: &SimStudioState, b: &SimStudioState) -> bool {
    crate::document_undo::sim_authored_eq(a, b)
}

#[derive(Debug)]
enum BeamOperation {
    Entry,
    Explicit,
    Edit(SimEdit),
    History,
}

type BeamAssets = (
    Option<live_link::PhysicalAssetRecord>,
    [Option<AssetState>; 3],
);

fn beam_assets(doc: &LiveDocument) -> BeamAssets {
    (
        doc.get_part("sim_cantilever").cloned(),
        [
            BEAM_RESULT_URI,
            "live://cad/sim_cantilever",
            "live://fem/sim_cantilever",
        ]
        .map(|uri| asset_state(&doc.db, uri)),
    )
}

#[derive(Debug)]
struct BeamRequest {
    operation: BeamOperation,
    before: SimStudioState,
    target: SimStudioState,
    history: DocumentUndoStatus,
    offset: isize,
    incumbent: BeamAssets,
}

impl BeamRequest {
    fn matches(&self, app: &DesktopStudioApp) -> bool {
        let current = &app.workspace.interactive.sim;
        let tracked = self.offset != 0 || matches!(self.operation, BeamOperation::Edit(_));
        let cursor = app.document_undo_status(DocumentKind::Sim);
        same_beam(current, &self.before)
            && same_solution(current, &self.before)
            && (!tracked
                || (!app.sim_edit_group_active()
                    && cursor
                        == DocumentUndoStatus {
                            dirty: cursor.dirty,
                            ..self.history
                        }))
            && beam_assets(&app.workspace.context.doc) == self.incumbent
    }
}

/// Solves the beam in `sim`, or compares it on a finer mesh.
fn solve_beam(
    sim: &mut SimStudioState,
    doc: &mut LiveDocument,
    check_mesh: bool,
) -> Result<FemPipelineResult, String> {
    if check_mesh {
        capability_pipeline::check_fem_mesh(sim, doc)
    } else {
        capability_pipeline::execute_real_fem_solve(sim, doc)
    }
}

fn beam_status(
    sim: &SimStudioState,
    result: &FemPipelineResult,
    check_mesh: bool,
) -> Result<String, String> {
    if !check_mesh {
        return Ok(format!(
            "FEM 3D {} (d={:.2}mm, {} tets)",
            result.asset_uri, sim.max_deflection_mm, result.tet_count
        ));
    }
    let check = result
        .refinement
        .as_ref()
        .ok_or("missing mesh comparison")?;
    Ok(match (check.peak_change_pct, check.rms_change_pct) {
        (Some(p), Some(r)) => format!("2X MESH PEAK {p:+.1}% RMS {r:+.1}%"),
        _ => "2X MESH ZERO LOAD".into(),
    })
}

/// Publishes the beam that was solved in the worker's document `solved` to
/// `live`, as if it had been solved there. The two documents number their assets
/// and revisions differently, so the result is bound to the part in `live`.
fn publish_beam(live: &mut LiveDocument, solved: &LiveDocument, uri: &str) -> Result<(), String> {
    let (part_id, part) = solved.iter_parts().next().ok_or("missing solved part")?;
    let fem = part.fem.clone().ok_or("missing FEM result")?;
    let study = &part.fem_asset.as_ref().ok_or("missing FEM study")?.metadata;
    let study_field = |key: &str| study.get(key).ok_or(format!("FEM study lacks {key}"));
    let (load_case, modal_model) = (study_field("load_case")?, study_field("modal_model")?);
    let export = solved.db.get_by_uri(uri).ok_or("missing FEM export")?;
    let text = std::str::from_utf8(&export.payload).map_err(|e| format!("FEM export: {e}"))?;
    let Ok(JsonValue::Object(mut fields)) = parse_json(text) else {
        return Err("unreadable FEM export".into());
    };

    live.stage_update(|doc| {
        if let Some(existing) = doc.get_part(part_id) {
            doc.verified_part(part_id).map_err(|e| e.to_string())?;
            if !existing.simulation_owned {
                return Err("CAD and simulation part IDs cannot overlap".to_string());
            }
        }
        if doc.get_part(part_id).is_none_or(|existing| {
            existing.dimensions_m != part.dimensions_m
                || existing.phys.material != part.phys.material
        }) {
            doc.publish_simulation_box(
                part_id,
                part.dimensions_m,
                part.phys.material.clone(),
                part.mesh_vertices,
                part.mesh_triangles,
            )
            .map_err(|e| e.to_string())?;
        }
        let input = doc
            .verified_part(part_id)
            .map_err(|e| e.to_string())?
            .clone();
        if let Some(old) = doc.db.get_by_uri(uri)
            && (old.metadata.get("part_id").map(String::as_str) != Some(part_id)
                || doc.db.dependencies(old.id) != [input.asset_id])
        {
            return Err("FEM export URI already belongs to another asset".into());
        }
        let attached = doc
            .attach_fem_study_at(&input, fem, load_case, modal_model)
            .map_err(|e| e.to_string())?;

        let source = &attached.source;
        for (key, value) in [
            ("part_revision", JsonValue::Int(attached.revision as i64)),
            (
                "geometry_revision",
                JsonValue::Int(attached.geometry_revision as i64),
            ),
            ("source_asset", JsonValue::Int(source.id.0 as i64)),
            ("source_version", JsonValue::Int(source.version as i64)),
            (
                "source_sha256",
                JsonValue::String(source.payload_sha256.clone()),
            ),
            (
                "source_manifest_sha256",
                JsonValue::String(source.manifest_sha256.clone()),
            ),
        ] {
            fields.insert(key.into(), value);
        }
        let payload = to_json_canonical(&JsonValue::Object(fields)).map_err(|e| e.to_string())?;
        capability_pipeline::verify_fem_export(&attached, payload.as_bytes())?;

        let mut meta = export.metadata.clone();
        let origin = meta.get("origin").cloned();
        meta.extend(attached.source_metadata());
        meta.extend(origin.map(|origin| ("origin".to_string(), origin)));
        meta.insert("part_revision".into(), attached.revision.to_string());
        meta.insert(
            "geometry_revision".into(),
            attached.geometry_revision.to_string(),
        );
        let id = doc.db.upsert(uri, export.kind, payload.into_bytes(), meta);
        doc.db
            .add_dependency(id, attached.asset_id)
            .map_err(|e| e.to_string())
    })
}

impl DesktopStudioApp {
    /// Makes the MP4, game package and FEM buttons start a background job. Off
    /// by default, so scripts and headless runs see the result at once. The
    /// setting carries over when another project is opened.
    pub fn set_background_ui_actions(&mut self, on: bool) {
        self.background_actions.background_buttons = on;
        self.jobs_panel
            .set_background(on, self.background_actions.background_imports);
    }

    #[must_use]
    pub fn background_ui_actions(&self) -> bool {
        self.background_actions.background_buttons
    }

    /// The job number of `action` if it has been started and not yet published.
    /// For FEM this is the sole job in any view, or the visible document's
    /// job if both the beam and the CAD study are running.
    #[must_use]
    pub fn background_action_job(&self, action: BackgroundAction) -> Option<u64> {
        self.active_action(action).map(|active| active.job.job_id())
    }

    /// Cancels `action` and keeps the files and results it would have replaced.
    /// `false` if it is not running.
    pub fn cancel_background_action(&mut self, action: BackgroundAction) -> bool {
        let Some(active) = self.active_action(action) else {
            return false;
        };
        active.job.cancel_in_pool(&self.bg_pool);
        let notice = format!("Cancelling {}", action.label());
        active.owner.notice.replace(Some(notice.clone()));
        self.mode_status = notice;
        true
    }

    /// Starts solving the Sim panel's beam in the background and returns the job
    /// number. A running solve or mesh check is replaced.
    pub fn start_fem_solve(&mut self) -> Result<u64, String> {
        self.start_beam_job(false)
    }

    /// As [`Self::start_fem_solve`], but also compares the result on a finer mesh.
    pub fn start_fem_mesh_check(&mut self) -> Result<u64, String> {
        self.start_beam_job(true)
    }

    pub(crate) fn fem_job_current(&self, id: u64) -> bool {
        self.background_actions.actions.iter().any(|action| {
            action.action == BackgroundAction::SolveFem
                && action.job.job_id() == id
                && action.owner.current(self)
                && !action.job.is_cancelled()
        })
    }

    fn active_beam(&self) -> Option<&ActiveAction> {
        self.background_actions
            .actions
            .iter()
            .find(|active| active.beam.is_some())
    }

    fn pending_beam(&self) -> Option<&BeamRequest> {
        let action = self.active_beam()?;
        if !action.owner.current(self) || action.job.is_cancelled() {
            return None;
        }
        let request = action.beam.as_deref()?;
        request.matches(self).then_some(request)
    }

    /// A series of button presses before publication describes one proposal.
    /// The previous document stays editable, saveable and undoable as before.
    pub(crate) fn proposed_beam(&self) -> Option<&SimStudioState> {
        let request = self.pending_beam()?;
        (request.offset != 0 || matches!(request.operation, BeamOperation::Edit(_)))
            .then_some(&request.target)
    }

    pub(crate) fn propose_beam_edit(
        &mut self,
        edit: SimEdit,
        target: SimStudioState,
    ) -> Result<(), String> {
        let offset = self.pending_beam().map_or(0, |request| request.offset);
        if offset == 0 && same_beam(&target, &self.workspace.interactive.sim) {
            if self.proposed_beam().is_some() {
                self.cancel_pending_beam();
            }
            return Ok(());
        }
        let notice = format!(
            "Proposed {} / {} kN / {} GPa",
            target.preset_name(),
            target.load_kn,
            target.stiffness_gpa
        );
        let id = self.queue_beam(BeamOperation::Edit(edit), target, offset)?;
        self.mode_status = format!("{notice} (job #{id})");
        if let Some(active) = self.active_beam() {
            active.owner.notice.replace(Some(self.mode_status.clone()));
        }
        Ok(())
    }

    pub(crate) fn preview_on_sim_entry(&mut self) -> Result<(), String> {
        if !self.background_ui_actions() {
            return capability_pipeline::providers::simulation::preview_solid(
                &mut self.workspace.interactive.sim,
            );
        }
        if self.workspace.interactive.sim.surface.is_none() && self.pending_beam().is_none() {
            self.queue_beam(
                BeamOperation::Entry,
                self.workspace.interactive.sim.clone(),
                0,
            )?;
        }
        Ok(())
    }

    pub(crate) fn leave_sim_panel(&mut self) {
        if matches!(
            self.pending_beam().map(|r| &r.operation),
            Some(BeamOperation::Entry)
        ) {
            self.cancel_pending_beam();
        }
    }

    fn cancel_pending_beam(&mut self) {
        if let Some(active) = self.active_beam() {
            active.job.cancel_in_pool(&self.bg_pool);
            active.owner.notice.replace(None);
        }
    }

    /// Coalesce pending history against the still-accepted cursor. Undo first
    /// withdraws an unaccepted edit, preserving any earlier history request.
    pub(crate) fn propose_sim_history(&mut self, redo: bool) -> Result<(), String> {
        let pending = self.pending_beam();
        let editing = pending.is_some_and(|r| matches!(r.operation, BeamOperation::Edit(_)));
        if editing && redo {
            // The proposed edit would branch here. Its old redo tail is
            // retained for cancellation, never used to replace the proposal.
            self.mode_status = "Nothing to redo while a Sim edit is pending".into();
            return Ok(());
        }
        let mut offset = pending.map_or(0, |r| r.offset);
        if !editing {
            offset += if redo { 1 } else { -1 };
        }
        if offset == 0 {
            self.cancel_pending_beam();
            self.mode_status = "Sim proposal withdrawn".into();
        } else if let Some(target) = self.sim_history_at(offset, false)? {
            self.queue_beam(BeamOperation::History, target, offset)?;
        } else {
            let verb = if redo { "redo" } else { "undo" };
            self.mode_status = format!("Nothing to {verb} in Sim");
        }
        Ok(())
    }

    pub(crate) fn refresh_beam_after_history(&mut self) -> Result<(), String> {
        let mut target = self.workspace.interactive.sim.clone();
        capability_pipeline::execute_real_fem_solve(&mut target, &mut self.workspace.context.doc)?;
        self.workspace.interactive.sim = target;
        Ok(())
    }

    pub(crate) fn restore_beam_history(
        &mut self,
        offset: isize,
        before: SimStudioState,
    ) -> Result<(), String> {
        self.sim_history_at(-offset, true)?
            .ok_or("Sim history moved before the failed solve could be restored")?;
        self.workspace.interactive.sim = before;
        Ok(())
    }

    fn start_beam_job(&mut self, check_mesh: bool) -> Result<u64, String> {
        self.workspace.switch_mode(StudioMode::Sim);
        // SOLVE or 2X also accepts any proposal already visible to the user.
        let pending = self.pending_beam();
        let offset = pending.map_or(0, |r| r.offset);
        let (operation, target) = match pending {
            Some(BeamRequest {
                operation: BeamOperation::Edit(edit),
                target,
                ..
            }) => (BeamOperation::Edit(edit.clone()), target.clone()),
            Some(request) if offset != 0 => (BeamOperation::History, request.target.clone()),
            _ => (
                BeamOperation::Explicit,
                self.workspace.interactive.sim.clone(),
            ),
        };
        self.queue_beam_with_mesh(operation, target, offset, check_mesh, true)
    }

    fn queue_beam(
        &mut self,
        operation: BeamOperation,
        target: SimStudioState,
        offset: isize,
    ) -> Result<u64, String> {
        self.queue_beam_with_mesh(operation, target, offset, false, false)
    }

    fn queue_beam_with_mesh(
        &mut self,
        operation: BeamOperation,
        target: SimStudioState,
        offset: isize,
        check_mesh: bool,
        select: bool,
    ) -> Result<u64, String> {
        let history_base = if offset == 0 {
            self.workspace.interactive.sim.clone()
        } else {
            self.sim_history_at(offset, false)?
                .ok_or("Sim history changed")?
        };
        // An edit followed by its inverse on a pending undo is still a
        // history request. The freshly solved result must reach the model
        // without creating an empty edit or discarding its redo tail.
        let operation = if offset != 0
            && matches!(operation, BeamOperation::Edit(_))
            && same_beam(&target, &history_base)
        {
            BeamOperation::History
        } else {
            operation
        };
        let request = Arc::new(BeamRequest {
            operation,
            target,
            offset,
            before: self.workspace.interactive.sim.clone(),
            history: self.document_undo_status(DocumentKind::Sim),
            incumbent: beam_assets(&self.workspace.context.doc),
        });
        let owner = request.clone();
        let selection = self.workspace.context.selected_uri.clone();
        let id = self.start_action(BackgroundAction::SolveFem, move |step| {
            step(0.1, "solving")?;
            let mut sim = request.target.clone();
            if matches!(request.operation, BeamOperation::Entry) {
                capability_pipeline::providers::simulation::preview_solid(&mut sim)?;
                return Ok(Box::new(move |app: &mut Self| {
                    if app.active_undo_document() != Some(DocumentKind::Sim)
                        || !request.matches(app)
                    {
                        return Ok(Publication::Discarded("Sim preview superseded".into()));
                    }
                    app.workspace.interactive.sim = sim;
                    Ok(Publication::Published("Sim solid preview".into()))
                }));
            }
            let mut solved = LiveDocument::new();
            let result = solve_beam(&mut sim, &mut solved, check_mesh)?;
            step(0.95, "checking solution")?;
            let status = beam_status(&sim, &result, check_mesh)?;
            Ok(Box::new(move |app: &mut Self| {
                if !request.matches(app) {
                    let current = &app.workspace.interactive.sim;
                    let status = "FEM result discarded: the beam was changed meanwhile";
                    if current.load_kn != request.before.load_kn
                        && app.mode_status == format!("load: {:.0} kN", current.load_kn)
                    {
                        app.mode_status = status.into();
                    }
                    return Ok(Publication::Discarded(status.into()));
                }
                if offset != 0 {
                    let Some(base) = app.sim_history_at(offset, false)? else {
                        return Ok(Publication::Discarded("Sim history changed".into()));
                    };
                    if !same_beam(&base, &history_base) {
                        return Ok(Publication::Discarded("Sim history replaced".into()));
                    }
                    app.sim_history_at(offset, true)?
                        .ok_or("Sim history changed")?;
                }
                let accepted = if let BeamOperation::Edit(edit) = &request.operation {
                    app.accept_sim_edit(edit.clone(), sim, |_, doc| {
                        publish_beam(doc, &solved, &result.asset_uri)
                    })
                } else {
                    publish_beam(&mut app.workspace.context.doc, &solved, &result.asset_uri)
                        .map(|()| app.workspace.interactive.sim = sim)
                };
                if let Err(error) = accepted {
                    if offset != 0 {
                        app.restore_beam_history(offset, request.before.clone())?;
                    }
                    return Err(error);
                }
                if select && app.workspace.context.selected_uri == selection {
                    app.workspace.context.selected_uri = Some(result.asset_uri);
                }
                Ok(Publication::Published(status))
            }))
        })?;
        self.background_actions
            .actions
            .last_mut()
            .expect("queued action")
            .beam = Some(owner);
        Ok(id)
    }

    /// The SOLVE and 2X MESH buttons.
    pub(crate) fn solve_beam_from_ui(&mut self, check_mesh: bool) -> Result<(), String> {
        if self.background_actions.background_buttons {
            return self.start_beam_job(check_mesh).map(drop);
        }
        self.workspace.switch_mode(StudioMode::Sim);
        let sim = &mut self.workspace.interactive.sim;
        let result = solve_beam(sim, &mut self.workspace.context.doc, check_mesh)?;
        let status = beam_status(sim, &result, check_mesh);
        self.workspace.context.selected_uri = Some(result.asset_uri);
        self.mode_status = status?;
        Ok(())
    }

    /// The MP4 button of the Media panel.
    pub(crate) fn export_mp4_from_ui(&mut self) -> Result<(), String> {
        let path = resolve_scratch_file("reel_master.mp4");
        if self.background_actions.background_buttons && self.can_export_mp4_in_background() {
            return self.start_mp4_export(&path, REEL_FRAMES).map(drop);
        }
        let bytes = self.export_media_mp4(&path, REEL_FRAMES)?;
        self.mode_status = format!("MP4 exported ({bytes}B)");
        Ok(())
    }

    /// The PACKAGE GAME button.
    pub(crate) fn package_game_from_ui(&mut self) -> Result<(), String> {
        let dir = resolve_scratch_file("studio_game_pkg");
        if self.background_actions.background_buttons {
            return self.start_game_package(&dir, None).map(drop);
        }
        self.mode_status = self.export_portable_game_package(&dir, None)?;
        Ok(())
    }

    fn active_action(&self, action: BackgroundAction) -> Option<&ActiveAction> {
        // The separate Study and Sim actions retain one public FEM category.
        // If both are pending, the active document owns the button.
        let study = action == BackgroundAction::SolveFem && self.showing_study();
        self.background_actions
            .actions
            .iter()
            .filter(|active| active.action == action)
            .max_by_key(|active| active.study == study)
    }

    /// Refuses a second `action` while one is running.
    pub(crate) fn check_action_free(&self, action: BackgroundAction) -> Result<(), String> {
        let Some(active) = self.active_action(action) else {
            return Ok(());
        };
        let state = if active.job.is_cancelled() {
            "still stopping"
        } else {
            "already running"
        };
        Err(format!(
            "{} is {state} (job #{})",
            action.label(),
            active.job.job_id()
        ))
    }

    /// Runs `work` on a worker and, in a later frame, the closure it returns on
    /// the main thread. A running job of the same action is replaced. Returns the
    /// job number.
    pub(crate) fn start_action(
        &mut self,
        action: BackgroundAction,
        work: impl FnOnce(Step<'_>) -> Result<Publish, String> + Send + 'static,
    ) -> Result<u64, String> {
        self.start_action_for(action, false, work)
    }

    pub(crate) fn start_study_action(
        &mut self,
        work: impl FnOnce(Step<'_>) -> Result<Publish, String> + Send + 'static,
    ) -> Result<u64, String> {
        self.start_action_for(BackgroundAction::SolveFem, true, work)
    }

    fn start_action_for(
        &mut self,
        action: BackgroundAction,
        study: bool,
        work: impl FnOnce(Step<'_>) -> Result<Publish, String> + Send + 'static,
    ) -> Result<u64, String> {
        let label = if study {
            "study-fem"
        } else {
            action.job_label()
        };
        let job = BridgeJob::spawn_with_context(&mut self.bg_pool, label, |ctx, _db| {
            let step = |progress: f32, summary: &str| {
                if ctx.is_cancelled() {
                    return Err("cancelled".to_string());
                }
                ctx.set_progress(progress, summary);
                Ok(())
            };
            work(&step)
        })
        .map_err(|e| e.to_string())?;
        let job_id = job.job_id();

        let actions = &mut self.background_actions.actions;
        if let Some(at) = actions
            .iter()
            .position(|active| active.action == action && active.study == study)
        {
            let previous = actions.remove(at);
            self.study.retire_edit(previous.job.job_id());
            previous.job.cancel_in_pool(&self.bg_pool);
            self.jobs_panel.finish_publication(
                previous.job.job_id(),
                PublicationOutcome::Cancelled,
                &self.bg_pool,
            );
        }
        // As for imports, the token also stops a job that is finished but not
        // published.
        self.jobs_panel.register_publication(&job);
        let completions = self.live_runs.completions();
        job.on_finished(move || completions.push(move |app| app.finish_action(job_id)));
        self.mode_status = format!("Started {} (job #{job_id})", action.label());
        let owner = ActionOwner::new(self);
        self.background_actions.actions.push(ActiveAction {
            owner,
            action,
            study,
            job,
            beam: None,
        });
        Ok(job_id)
    }

    /// A biome edit gives immediate feedback while a captured package is
    /// running. Let that package replace its own temporary feedback, without
    /// reclaiming the line after another action, warning or session took it.
    pub(crate) fn show_package_edit(&mut self, message: String) {
        for active in &self.background_actions.actions {
            if active.action == BackgroundAction::PackageGame
                && active.owner.current(self)
                && active.owner.owns_status(self)
            {
                active.owner.notice.replace(Some(message.clone()));
            }
        }
        self.mode_status = message;
    }

    fn finish_action(&mut self, job_id: u64) {
        let actions = &mut self.background_actions.actions;
        // A newer job may have replaced this one.
        let Some(at) = actions
            .iter()
            .position(|active| active.job.job_id() == job_id)
        else {
            return;
        };
        let ActiveAction {
            owner, action, job, ..
        } = actions.remove(at);
        let report = owner.owns_status(self);
        // The worker's AssetDb stays empty. Only a current owner may execute
        // the closure that publishes files or changes the live project.
        let published = if owner.current(self) {
            match job.wait_and_commit(&mut AssetDb::new()) {
                Ok(done) => Some((done.output)(self)),
                Err(BridgeJobError::Cancelled) => None,
                Err(BridgeJobError::Bridge(message)) => Some(Err(message)),
                Err(other) => Some(Err(other.to_string())),
            }
        } else {
            None
        };
        self.study.retire_edit(job_id);
        let outcome = match published {
            None => {
                if report {
                    self.mode_status = format!("Cancelled {}", action.label());
                }
                PublicationOutcome::Cancelled
            }
            Some(Ok(Publication::Published(status))) => {
                if report {
                    self.mode_status = status;
                }
                PublicationOutcome::Published
            }
            Some(Ok(Publication::Discarded(status))) => {
                if report {
                    self.mode_status.clone_from(&status);
                }
                PublicationOutcome::Discarded(status)
            }
            Some(Err(message)) => {
                if report {
                    self.show_ui_error(&format!("{} failed", action.label()), &message);
                }
                PublicationOutcome::Failed(message)
            }
        };
        self.jobs_panel
            .finish_publication(job_id, outcome, &self.bg_pool);
        if self.jobs_panel.is_open()
            && let Err(message) = self.refresh_jobs_panel()
        {
            self.show_ui_error("Jobs panel", &message);
        }
    }
}

impl DesktopStudioApp {
    /// Makes OBJ and GLB imports from the path prompt run in the background.
    /// Off by default, so scripts and headless runs see the mesh at once. The
    /// setting carries over when another project is opened.
    pub fn set_background_mesh_imports(&mut self, on: bool) {
        self.background_actions.background_imports = on;
        self.jobs_panel
            .set_background(self.background_actions.background_buttons, on);
    }

    pub(crate) fn background_mesh_imports(&self) -> bool {
        self.background_actions.background_imports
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
    /// already running then goes on. Later failures appear in Jobs (F9), and
    /// on the status line if no newer action has taken it over.
    pub fn start_mesh_import(&mut self, format: MeshFormat, path: &Path) -> Result<u64, String> {
        let source = check_mesh_file(format, path)?;
        let file_name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(match format {
                MeshFormat::Obj => "mesh.obj",
                MeshFormat::Glb => "asset.glb",
            })
            .to_string();
        let path = std::path::absolute(path).map_err(|e| format!("import path: {e}"))?;
        let worker_source = source.clone();
        let (worker_path, worker_name) = (path.clone(), file_name.clone());
        let job = BridgeJob::spawn_with_context(
            &mut self.bg_pool,
            format!("import-{file_name}"),
            move |ctx, _db| {
                if !worker_source.unchanged(&worker_path) {
                    return Err(format!("import source changed: {}", worker_path.display()));
                }
                let mesh = read_mesh(ctx, format, &worker_path, worker_name)?;
                if !worker_source.unchanged(&worker_path) {
                    return Err(format!("import source changed: {}", worker_path.display()));
                }
                Ok(mesh)
            },
        )
        .map_err(|e| e.to_string())?;
        let job_id = job.job_id();

        if let Some(previous) = self.background_actions.import.take() {
            previous.job.cancel_in_pool(&self.bg_pool);
            self.jobs_panel.finish_publication(
                previous.job.job_id(),
                PublicationOutcome::Cancelled,
                &self.bg_pool,
            );
        }
        // Unlike the pool's flag, the token also stops a finished import that has
        // not been installed.
        self.jobs_panel.register_publication(&job);
        let completions = self.live_runs.completions();
        job.on_finished(move || completions.push(move |app| app.finish_mesh_import(job_id)));
        self.mode_status = format!("Importing {file_name} (job #{job_id})");
        self.background_actions.import = Some(ActiveImport {
            owner: ActionOwner::new(self),
            selection: Some(MeshSelection::capture(self)),
            path,
            source,
            file_name,
            job,
        });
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
        import.owner.notice.replace(Some(self.mode_status.clone()));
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
        self.import_mesh_now(format, path)
    }

    /// Install the mesh before returning, without relying on a future frame.
    pub(crate) fn import_mesh_now(
        &mut self,
        format: MeshFormat,
        path: &Path,
    ) -> Result<(), String> {
        check_mesh_file(format, path)?;
        match format {
            MeshFormat::Obj => self.load_obj_from_path(path),
            MeshFormat::Glb => self.load_glb_from_path(path).map(drop),
        }
    }

    fn finish_mesh_import(&mut self, job_id: u64) {
        let import = &mut self.background_actions.import;
        // A newer import may have replaced this one.
        let Some(ActiveImport {
            owner,
            selection,
            path,
            source,
            file_name,
            job,
        }) = import.take_if(|import| import.job.job_id() == job_id)
        else {
            return;
        };
        let report = owner.owns_status(self);
        let result = if !owner.current(self) {
            Err(BridgeJobError::Cancelled)
        } else {
            // Import has no asset records, so there is nothing to merge.
            job.wait_and_commit(&mut AssetDb::new())
        };
        let outcome = match result {
            Ok(_) if selection != Some(MeshSelection::capture(self)) => {
                PublicationOutcome::Discarded("scene selection changed".into())
            }
            Ok(_) if !source.unchanged(&path) => {
                PublicationOutcome::Discarded(format!("import source changed: {}", path.display()))
            }
            Ok(done) => {
                let announce = report || self.showing_plain_project_save();
                self.install_imported_mesh(done.output, announce);
                PublicationOutcome::Published
            }
            Err(BridgeJobError::Cancelled) => {
                if report {
                    self.mode_status = format!("Cancelled import of {file_name}");
                }
                PublicationOutcome::Cancelled
            }
            Err(error) => {
                let message = match error {
                    BridgeJobError::Bridge(message) => message,
                    other => other.to_string(),
                };
                PublicationOutcome::Failed(message)
            }
        };
        if report
            && let PublicationOutcome::Failed(message) | PublicationOutcome::Discarded(message) =
                &outcome
        {
            self.show_ui_error(&format!("Import of {file_name} failed"), message);
        }
        self.jobs_panel
            .finish_publication(job_id, outcome, &self.bg_pool);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn closed_staged_files_let_their_folder_move_and_are_still_tracked() {
        use super::StagedFiles;
        use std::{fs, io::Write};
        let root = crate::scratch::create_dir(std::env::temp_dir(), "staged");
        let tree = root.join("tree");
        fs::create_dir(&tree).unwrap();
        let mut files = StagedFiles::default();
        for name in ["kept", "edited", "replaced"] {
            files
                .create(&tree.join(name))
                .unwrap()
                .write_all(b"ours")
                .unwrap();
        }
        // An open file below the folder stops Windows moving it.
        #[cfg(windows)]
        assert!(fs::rename(&tree, root.join("early")).is_err());

        files.close("test").unwrap();
        files.check("test").unwrap();
        fs::write(tree.join("edited"), b"someone else's").unwrap();
        assert!(files.check("test").unwrap_err().contains("edited"));
        fs::remove_file(tree.join("replaced")).unwrap();
        fs::write(tree.join("replaced"), b"a newcomer").unwrap();

        // Cleanup removes only what is still as it was left.
        files.remove_in(&tree);
        assert!(!tree.join("kept").exists());
        assert!(tree.join("edited").exists() && tree.join("replaced").exists());
        fs::rename(&tree, root.join("moved")).unwrap();
        fs::remove_dir_all(&root).unwrap();
    }

    use super::*;
    use std::cell::Cell;

    #[cfg(unix)]
    #[test]
    fn a_folder_reached_through_a_link_is_identified_as_that_folder() {
        let root = crate::scratch::create_dir(std::env::temp_dir(), "linked folder");
        let target = root.join("target");
        let link = root.join("link");
        fs::create_dir(&target).unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let held = DirectoryIdentity::new(&link, &fs::metadata(&link).unwrap()).unwrap();
        assert_eq!(
            held.id,
            foundation::file_id::FileId::from_path(&target).unwrap()
        );
        fs::remove_dir_all(&root).unwrap();
    }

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
    fn f9_superseded_solve_stays_cancelling_until_the_worker_finishes() {
        use crate::jobs_panel::{JobPhase, JobStatus};
        use std::sync::mpsc;
        use std::time::{Duration, Instant};

        const TIMEOUT: Duration = Duration::from_secs(120);
        let mut app = DesktopStudioApp::new_cpu_preview();
        let (entered, held) = mpsc::channel();
        let (resume, wait) = mpsc::channel();
        let mut sim = app.workspace.interactive.sim.clone();
        let old = app
            .start_action(BackgroundAction::SolveFem, move |step| {
                step(0.1, "solving")?;
                let mut doc = LiveDocument::new();
                let result = solve_beam(&mut sim, &mut doc, false)?;
                entered.send(()).unwrap();
                wait.recv_timeout(TIMEOUT).unwrap();
                step(1.0, "ready")?;
                Ok(Box::new(move |app: &mut DesktopStudioApp| {
                    publish_beam(&mut app.workspace.context.doc, &doc, &result.asset_uri)?;
                    Ok(Publication::Published(beam_status(&sim, &result, false)?))
                }))
            })
            .unwrap();
        held.recv_timeout(TIMEOUT).unwrap();
        let new = app.start_fem_solve().unwrap();
        assert_ne!(old, new);
        app.jobs_panel.refresh_jobs(&app.bg_pool);
        let phase = app.jobs_panel.job_phase(old);
        let row = app.jobs_panel.job(old).unwrap().clone();
        assert!(!app.bg_pool.job_info(old).unwrap().completed);
        resume.send(()).unwrap();
        let until = Instant::now() + TIMEOUT;
        while [old, new]
            .iter()
            .any(|&id| !app.bg_pool.job_info(id).unwrap().completed)
        {
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(2));
        }
        app.drain_completions();
        app.jobs_panel.refresh_jobs(&app.bg_pool);
        assert_eq!(app.jobs_panel.job_phase(old), Some(JobPhase::Cancelled));
        assert_eq!(app.jobs_panel.job_phase(new), Some(JobPhase::Published));
        assert_eq!(phase, Some(JobPhase::Cancelling));
        assert_eq!(row.status, JobStatus::Running);
        assert!(row.cancel_requested);
        assert!(!row.is_cancellable());
    }

    #[test]
    fn dropping_project_state_cancels_but_does_not_delete_a_workers_live_folder() {
        use std::sync::mpsc;
        use std::time::Duration;
        let mut app = DesktopStudioApp::new_cpu_preview();
        let root = scratch("staging-lifetime");
        let path = root.join("stage");
        let worker_path = path.clone();
        let (ready, waiting) = mpsc::channel();
        let (release, resume) = mpsc::channel();
        let (reported, observed) = mpsc::channel();
        let job = app
            .start_action(BackgroundAction::PackageGame, move |step| {
                let guard = StagingDir::create(worker_path)?;
                fs::write(guard.file("writing"), "in progress").unwrap();
                ready.send(()).unwrap();
                resume.recv().unwrap();
                let result = step(0.8, "still writing");
                reported.send(result.clone()).unwrap();
                result?;
                Ok(Box::new(|_| Ok(Publication::Published("published".into()))))
            })
            .unwrap();
        waiting.recv_timeout(Duration::from_secs(30)).unwrap();
        drop(std::mem::take(&mut app.background_actions));
        assert_eq!(fs::read(path.join("writing")).unwrap(), b"in progress");
        release.send(()).unwrap();
        app.bg_pool.take_job(job).unwrap().wait();
        assert_eq!(observed.recv().unwrap(), Err("cancelled".into()));
        assert!(!path.exists());
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn staging_creates_only_the_missing_descendants_under_the_selected_folder() {
        let root = scratch("staging-approved-parents");
        let parent = root.join("shared/delivery");
        let out = parent.join("reel.mp4");
        assert!(StagingPlan::beside(&out, "export", false).is_err());
        let plan = StagingPlan::beside(&out, "export", true).unwrap();
        assert!(!root.join("shared").exists());
        // A second export has since created the first component.
        fs::create_dir(root.join("shared")).unwrap();
        fs::write(root.join("shared/notes"), "keep").unwrap();
        let stage = plan.create().unwrap();
        assert!(
            stage
                .file("frames")
                .starts_with(std::path::absolute(&parent).unwrap())
        );
        stage.check_owner().unwrap();
        stage.cleanup().unwrap();
        assert_eq!(fs::read_dir(parent).unwrap().count(), 0);
        assert_eq!(fs::read(root.join("shared/notes")).unwrap(), b"keep");
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn staging_rejects_a_link_introduced_in_an_approved_missing_parent() {
        let root = scratch("staging-linked-parents");
        let other = root.join("other");
        fs::create_dir(&other).unwrap();
        let out = root.join("deliveries/new/reel.mp4");
        let plan = StagingPlan::beside(&out, "export", true).unwrap();
        std::os::unix::fs::symlink(&other, root.join("deliveries")).unwrap();
        assert!(plan.create().unwrap_err().contains("changed"));
        assert_eq!(fs::read_dir(&other).unwrap().count(), 0);
        assert_eq!(fs::read_link(root.join("deliveries")).unwrap(), other);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cleanup_never_removes_an_unacquired_or_replaced_staging_directory() {
        let root = scratch("staging-ownership");
        let path = root.join("occupied");
        fs::create_dir(&path).unwrap();
        let sentinel = path.join("mine");
        fs::write(&sentinel, "owned").unwrap();
        assert!(StagingDir::create(path.clone()).is_err());
        assert_eq!(fs::read(&sentinel).unwrap(), b"owned");
        let stage = root.join("stage");
        let guard = StagingDir::create(stage.clone()).unwrap();
        fs::rename(&stage, root.join("moved")).unwrap();
        fs::rename(&path, &stage).unwrap();
        assert!(guard.cleanup().is_err());
        drop(guard);
        assert_eq!(fs::read(stage.join("mine")).unwrap(), b"owned");
        fs::remove_dir_all(root).unwrap();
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
