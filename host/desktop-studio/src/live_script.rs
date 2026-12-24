//! Script verbs that run bridges on the open live documents.
//!
//! | verb | live document | bridge |
//! |---|---|---|
//! | `eda_live_thermal <name> <refdes=watts:height_mm\|@net=amps>...` | open `.bspcb2` board | [`crate::eda_cad_thermal_bridge`] |
//! | `geo_live_terrain <name> [dem.tif]` | imported GeoTIFF (or active Geo preset) | [`crate::geo_terrain_bridge`] |
//! | `dcc_live_bundle <name> [ticks]` | open level | [`game_bundle_bridge`] |
//! | `daw_live_mixdown <name> [target_lufs]` | open DAW song | [`crate::daw_mixdown_bridge`] |
//! | `image_live_pbr <name> [layer=channel]...` | painted image layers | [`pbr_texture_bridge`] |
//! | `media_live_delivery <name> [target_lufs]` | media timeline | [`crate::nle_delivery_bridge`] |
//! | `dcc_live_lod <name> [ratio]...` | open model | [`dcc_lod_bridge`] |
//! | `cad_live_fem <name> <material> <fix=side\|side=fx:fy:fz\|cells=n>...` | open CAD part | `live_adapters::cad_solid` |
//! | `sim_live_case <name> [check_mesh]` | open Sim case/document | `live_adapters::sim_case` |
//!
//! The names keep each studio's prefix, so a workflow manifest can use them.
//!
//! A verb goes through three steps, and only the first is its own:
//!
//! 1. A `prepare_*` function captures inputs for a [`LiveRun`]. The worker
//!    can validate file contents and rebuild transferable state in staging.
//! 2. [`DesktopStudioApp::run_live`] runs the bridge as a `BridgeJob` against a
//!    private `AssetDb` and a private staging folder. Scripts and agents wait
//!    for it. The UI does not (see [`live_runs`](crate::live_runs)).
//! 3. The staged files move to `<project stem>_artifacts/live/<area>/<name>/`
//!    and are recorded in the project's artifact index. The project's `AssetDb`
//!    is replaced last. On failure, restore the previous files or report where
//!    to recover any backups that could not be restored.
//!
//! `media_live_delivery` and `media_deliver` play the files that media clips are
//! bound to. Neither publishes a delivery if a required source cannot be used.
//!
//! To add a verb, register it under `VerbArea::Live`, name it in [`LIVE_VERBS`]
//! and give it a `prepare_*` function and an arm in `prepare_live`.

mod audio;
mod engineering;
mod geo;
mod media;
mod staging;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use asset_db::AssetDb;
use foundation::sha256::sha256_reader;

use crate::DesktopStudioApp;
use crate::bridge_jobs::BridgeJobContext;
use crate::bridge_support::is_windows_reserved_name;
use crate::dcc_lod_bridge::{self, DccMeshLodSpec};
use crate::game_bundle_bridge::{self, GameBundleEntitySpec, GameBundleSpec};
use crate::iw6_script::{clean, parse_count, parse_f64, safe_name};
use crate::live_adapters::level_bundle::{self, LevelBundleOptions, adapt_level_to_bundle};
use crate::live_adapters::model_lod::{LiveModelMesh, extract_from_model_scene};
use crate::live_adapters::pbr_layers::{
    PbrLayerExtractConfig, extract_pbr_layers_spec_from_interactive, is_color_layer,
};
use crate::pbr_texture_bridge::{self, PbrLayerChannel, PbrLayersBridgeSpec};
use crate::project_docs::artifact_index::{ArtifactIndex, ArtifactRecord, normalize_path};
use crate::verb_registry;
use audio::prepare_daw_mixdown;
use engineering::{prepare_cad_fem, prepare_eda_thermal, prepare_sim_case};
use geo::prepare_geo_terrain;
use media::prepare_media_delivery;
use staging::{BridgeTarget, Staging};

/// Script verbs handled by [`DesktopStudioApp::live_command`].
pub(crate) const LIVE_VERBS: &[&str] = &[
    "eda_live_thermal",
    "geo_live_terrain",
    "dcc_live_bundle",
    "daw_live_mixdown",
    "image_live_pbr",
    "media_live_delivery",
    "dcc_live_lod",
    "cad_live_fem",
];

/// Attempts at an unused staging folder name.
const MAX_STAGING_ATTEMPTS: usize = 64;

pub(crate) type BridgeCall = Box<
    dyn FnOnce(&BridgeJobContext<'_>, BridgeTarget<'_>, &mut AssetDb) -> Result<LiveOutput, String>
        + Send,
>;

impl BridgeJobContext<'_> {
    /// Check cancellation before starting each phase. Native bridge calls
    /// without a progress callback can only be interrupted at their boundaries.
    pub(crate) fn live_step(
        &self,
        progress: f32,
        summary: impl Into<String>,
    ) -> Result<(), String> {
        if self.is_cancelled() {
            return Err("cancelled".into());
        }
        self.set_progress(progress, summary);
        Ok(())
    }
}

/// A bridge run on validated input that no longer borrows the live document.
pub(crate) struct LiveRun {
    /// Folder under `<project stem>_artifacts/live/`, one per bridge.
    pub(crate) area: &'static str,
    /// Checked by [`run_name`].
    pub(crate) name: String,
    /// Writes its files below the given folder and publishes into the database.
    pub(crate) bridge: BridgeCall,
}

/// What a bridge produced.
pub(crate) struct LiveOutput {
    /// Asset URI and staged path of every file to keep.
    pub(crate) files: Vec<(String, PathBuf)>,
    /// `key=value` pairs joined by `;` for the script output.
    pub(crate) reply: String,
    pub(crate) status: String,
}

/// A name usable as a path segment on every platform and inside a URI.
fn run_name(name: &str) -> Result<String, String> {
    let name = safe_name(name, "name")?;
    if name.starts_with('-') || is_windows_reserved_name(name) {
        return Err(format!(
            "bad name '{name}' (reserved, or starts with a dash)"
        ));
    }
    Ok(name.to_owned())
}

fn prepare_level_bundle(
    app: &DesktopStudioApp,
    name: &str,
    ticks: Option<&&str>,
) -> Result<LiveRun, String> {
    let name = run_name(name)?;
    let mut options = LevelBundleOptions::new(name.as_str());
    options.sim_ticks = parse_count(ticks, "ticks", options.sim_ticks)?;
    let level = app.export_playable_level(&name);
    let bundle = adapt_level_to_bundle(&level, &options).map_err(|e| e.to_string())?;
    let spec = level_bundle::game_bundle_spec!(bundle, GameBundleSpec, GameBundleEntitySpec);
    spec.validate().map_err(|e| e.to_string())?;
    Ok(LiveRun {
        area: "game",
        name,
        bridge: Box::new(move |ctx, dir, db| run_level_bundle(ctx, &spec, dir.begin()?, db)),
    })
}

fn run_level_bundle(
    ctx: &BridgeJobContext<'_>,
    spec: &GameBundleSpec,
    dir: &Path,
    db: &mut AssetDb,
) -> Result<LiveOutput, String> {
    ctx.live_step(0.1, "building and replaying the level")?;
    let out =
        game_bundle_bridge::run_game_bundle_bridge(spec, dir, db).map_err(|e| e.to_string())?;
    ctx.live_step(0.8, "collecting replay artifacts")?;
    Ok(LiveOutput {
        reply: format!(
            "manifest={};level={};entities={};ticks={};bit_exact={};checksum={:016x}",
            out.manifest_uri,
            out.level_uri,
            out.entities.len(),
            spec.sim_ticks,
            out.bit_exact_replay,
            out.run_a_checksum
        ),
        status: format!(
            "Live game bundle {}: {} entities, {} ticks",
            out.bundle_name,
            out.entities.len(),
            spec.sim_ticks
        ),
        files: vec![
            (out.level_uri, out.level_path),
            (out.runtime_uri, out.runtime_path),
            (out.input_tape_uri, out.input_tape_path),
            (out.replay_report_uri, out.replay_report_path),
            (out.manifest_uri, out.manifest_path),
        ],
    })
}

/// Uses the layered image, or the paint canvas when no layered image is open.
fn prepare_pbr_layers(
    app: &DesktopStudioApp,
    name: &str,
    channels: &[&str],
) -> Result<LiveRun, String> {
    let name = run_name(name)?;
    let mut config = PbrLayerExtractConfig::new(name.as_str());
    for assignment in channels {
        let (layer, channel) = parse_layer_channel(assignment)?;
        if config.channel_overrides.insert(layer, channel).is_some() {
            return Err(format!("layer {layer} is given twice"));
        }
    }
    let state = &app.workspace.interactive;
    let source = if state.editable_image_doc().is_some() {
        "native-layers"
    } else {
        "habit-canvas"
    };
    let spec =
        extract_pbr_layers_spec_from_interactive(state, &config).map_err(|e| e.to_string())?;
    Ok(LiveRun {
        area: "image",
        name,
        bridge: Box::new(move |ctx, dir, db| {
            run_pbr_layers(ctx, &spec, &config, source, dir.begin()?, db)
        }),
    })
}

/// Reads `layer=channel`, where layer 0 is the bottom one.
fn parse_layer_channel(assignment: &str) -> Result<(usize, PbrLayerChannel), String> {
    const CHANNELS: [PbrLayerChannel; 7] = [
        PbrLayerChannel::Material,
        PbrLayerChannel::Albedo,
        PbrLayerChannel::Normal,
        PbrLayerChannel::Roughness,
        PbrLayerChannel::Metallic,
        PbrLayerChannel::Height,
        PbrLayerChannel::Occlusion,
    ];
    assignment
        .split_once('=')
        .and_then(|(layer, channel)| {
            let channel = CHANNELS.into_iter().find(|c| c.as_str() == channel)?;
            Some((layer.parse().ok()?, channel))
        })
        .ok_or_else(|| {
            format!(
                "bad layer channel '{assignment}' (expected layer=channel with one of {})",
                CHANNELS.map(PbrLayerChannel::as_str).join("|")
            )
        })
}

fn run_pbr_layers(
    ctx: &BridgeJobContext<'_>,
    spec: &PbrLayersBridgeSpec,
    config: &PbrLayerExtractConfig,
    source: &str,
    dir: &Path,
    db: &mut AssetDb,
) -> Result<LiveOutput, String> {
    // Resolve names only from the captured stack. Keep arbitrary layer names
    // in the escaped JSON manifest and identify them here by their index.
    // Mean coverage is per input, before it can be covered by a higher layer.
    let mut bindings = Vec::with_capacity(spec.layers.len());
    for (index, layer) in spec.layers.iter().enumerate() {
        ctx.live_step(
            0.09 * index as f32 / spec.layers.len() as f32,
            "checking layer coverage",
        )?;
        let (_, origin) = config.assignment(index, &layer.name);
        let space = if is_color_layer(layer.channel) {
            "srgb"
        } else {
            "linear"
        };
        let mask = if layer.mask.is_some() {
            "masked"
        } else {
            "unmasked"
        };
        let visibility = if layer.visible { "visible" } else { "hidden" };
        let coverage = if layer.visible && layer.opacity > 0.0 {
            let total = layer
                .pixels
                .iter()
                .enumerate()
                .map(|(i, pixel)| {
                    let factor = layer.mask.as_ref().map_or(1.0, |values| values[i]);
                    f64::from(layer.opacity * factor * pixel[3])
                })
                .sum::<f64>();
            total / layer.pixels.len() as f64
        } else {
            0.0
        };
        let channel = layer.channel.as_str();
        bindings.push(format!(
            "{index}:{origin}:{channel}:{space}:{mask}:{visibility}:coverage={coverage:.6}"
        ));
    }
    ctx.live_step(0.1, "rendering PBR maps")?;
    let out = pbr_texture_bridge::run_pbr_texture_bridge_from_layers(spec, dir, db)
        .map_err(|e| e.to_string())?;
    ctx.live_step(0.8, "collecting texture maps")?;
    let mut files: Vec<_> = out
        .maps
        .into_iter()
        .map(|map| (map.uri, map.path))
        .collect();
    let reply = format!(
        "manifest={};size={}x{};layers={};maps={};source={source};bindings={}",
        out.manifest_uri,
        out.width,
        out.height,
        out.layer_names.len(),
        files.len(),
        bindings.join(",")
    );
    files.push((out.manifest_uri, out.manifest_path));
    Ok(LiveOutput {
        files,
        reply,
        status: format!(
            "Live PBR material {}: {}x{}, {} layers ({source})",
            out.material_name,
            out.width,
            out.height,
            out.layer_names.len()
        ),
    })
}

fn prepare_model_lod(
    app: &DesktopStudioApp,
    name: &str,
    ratios: &[&str],
) -> Result<LiveRun, String> {
    let name = run_name(name)?;
    let mut spec = DccMeshLodSpec::new(name.as_str());
    if !ratios.is_empty() {
        spec.lod_ratios = ratios
            .iter()
            .map(|ratio| parse_f64(ratio, "ratio"))
            .collect::<Result<_, _>>()?;
    }
    spec.validate().map_err(|e| e.to_string())?;
    let model = app
        .model
        .as_ref()
        .ok_or("no model is open (use model_new or model_open)")?;
    let mesh = extract_from_model_scene(model).map_err(|e| e.to_string())?;
    Ok(LiveRun {
        area: "dcc",
        name,
        bridge: Box::new(move |ctx, dir, db| run_model_lod(ctx, &spec, &mesh, dir.begin()?, db)),
    })
}

fn run_model_lod(
    ctx: &BridgeJobContext<'_>,
    spec: &DccMeshLodSpec,
    mesh: &LiveModelMesh,
    dir: &Path,
    db: &mut AssetDb,
) -> Result<LiveOutput, String> {
    ctx.live_step(0.1, "building mesh LODs")?;
    let out = dcc_lod_bridge::run_dcc_lod_bridge_from_mesh(
        spec,
        &mesh.positions,
        &mesh.triangles,
        dir,
        db,
    )
    .map_err(|e| e.to_string())?;
    ctx.live_step(0.8, "collecting mesh artifacts")?;
    let triangles: Vec<_> = out
        .lods
        .iter()
        .map(|lod| lod.triangles.len().to_string())
        .collect();
    Ok(LiveOutput {
        reply: format!(
            "manifest={};lods={};triangles={}",
            out.artifact("manifest").map_or("", |a| a.uri.as_str()),
            out.lods.len(),
            triangles.join("/")
        ),
        status: format!(
            "Live LOD chain {}: {} triangles",
            out.name,
            triangles.join("/")
        ),
        files: out
            .artifacts
            .into_iter()
            .map(|artifact| (artifact.uri, artifact.path))
            .collect(),
    })
}

/// Where a run's files go.
#[derive(Clone)]
pub(crate) struct Destination {
    /// The project's folder. Index paths are relative to it.
    root: PathBuf,
    /// `<project stem>_artifacts/live/<area>/<name>`, with forward slashes.
    dir: String,
}

impl Destination {
    pub(crate) fn new(project: &Path, area: &str, name: &str) -> Result<Self, String> {
        let stem = project
            .file_stem()
            .and_then(|stem| stem.to_str())
            .ok_or_else(|| format!("bad project path {}", project.display()))?;
        let root = project
            .parent()
            .filter(|folder| !folder.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let dir = format!("{stem}_artifacts/live/{area}/{name}");
        if normalize_path(&dir)? != dir {
            return Err(format!("bad project name '{stem}'"));
        }
        Ok(Self {
            root: root.to_owned(),
            dir,
        })
    }

    /// The output folder relative to the project's folder.
    pub(crate) fn relative_dir(&self) -> &str {
        &self.dir
    }

    /// The output folder.
    pub(crate) fn path(&self) -> PathBuf {
        self.root.join(&self.dir)
    }

    /// The output folder and the folders above it, up to the project's own.
    fn folders(&self) -> Vec<PathBuf> {
        self.path()
            .ancestors()
            .take_while(|dir| *dir != self.root)
            .map(Path::to_path_buf)
            .collect()
    }

    /// Check each folder below the project without traversing links. With a
    /// creation ledger, also create missing folders. During rollback and cleanup
    /// a missing or redirected parent must instead stop the affected operation.
    fn check_dirs(
        &self,
        folder: &Path,
        mut created: Option<&mut BTreeMap<PathBuf, foundation::file_id::FileId>>,
    ) -> Result<(), String> {
        let relative = folder
            .strip_prefix(&self.root)
            .map_err(|_| format!("{} is outside the project", folder.display()))?;
        let mut dir = self.root.clone();
        for segment in relative {
            dir.push(segment);
            match fs::symlink_metadata(&dir) {
                Ok(meta) if meta.is_dir() && !is_link(&meta) => {}
                Ok(_) => return Err(format!("{} is not a real folder", dir.display())),
                Err(e) if e.kind() == ErrorKind::NotFound => {
                    let created = created.as_deref_mut().ok_or_else(|| io_error(&dir, &e))?;
                    fs::create_dir(&dir).map_err(|e| io_error(&dir, &e))?;
                    let metadata = fs::symlink_metadata(&dir).map_err(|e| io_error(&dir, &e))?;
                    if !metadata.is_dir() || is_link(&metadata) {
                        return Err(format!("{} is not a real folder", dir.display()));
                    }
                    let id =
                        foundation::file_id::FileId::from_path(&dir).map_err(|e| io_error(&dir, &e))?;
                    created.insert(dir.clone(), id);
                }
                Err(e) => return Err(io_error(&dir, &e)),
            }
        }
        Ok(())
    }
}

/// Folders that live runs created and that hold no published output yet. The
/// last run to give one up removes it, whichever run created it.
///
/// Held while a run changes folders under a project, because workers clean up
/// on their own threads while other runs start and publish.
fn lock_created_dirs() -> MutexGuard<'static, BTreeMap<PathBuf, foundation::file_id::FileId>> {
    static CREATED: Mutex<BTreeMap<PathBuf, foundation::file_id::FileId>> =
        Mutex::new(BTreeMap::new());
    CREATED.lock().unwrap_or_else(|e| e.into_inner())
}

fn is_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

#[derive(Clone)]
struct Entry {
    id: foundation::file_id::FileId,
    metadata: fs::Metadata,
}

impl Entry {
    fn from_path(path: &Path, metadata: fs::Metadata) -> Result<Self, String> {
        let id = foundation::file_id::FileId::from_path(path).map_err(|e| io_error(path, &e))?;
        Ok(Self { id, metadata })
    }

    fn from_file(path: &Path, file: &fs::File) -> Result<Self, String> {
        let metadata = file.metadata().map_err(|e| io_error(path, &e))?;
        let id = foundation::file_id::FileId::from_file(file).map_err(|e| io_error(path, &e))?;
        Ok(Self { id, metadata })
    }
}

/// Never follow links or replace a directory, device or other special file
/// with an artifact. Only an absent file is eligible for new publication.
fn regular_metadata(path: &Path) -> Result<Option<Entry>, String> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && !is_link(&meta) => Ok(Some(Entry::from_path(path, meta)?)),
        Ok(_) => Err(format!("{} is not a regular file", path.display())),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_error(path, &e)),
    }
}

fn regular_file(path: &Path) -> Result<bool, String> {
    regular_metadata(path).map(|meta| meta.is_some())
}

/// Before a move, reject even an in-place Unix edit with a restored mtime.
/// A rename itself can update ctime, so journal the post-move metadata.
fn same_revision(old: &Entry, now: &Entry) -> bool {
    if old.id != now.id {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (old.metadata.ctime(), old.metadata.ctime_nsec())
            != (now.metadata.ctime(), now.metadata.ctime_nsec())
        {
            return false;
        }
    }
    old.metadata.len() == now.metadata.len()
        && matches!((old.metadata.modified(), now.metadata.modified()), (Ok(a), Ok(b)) if a == b)
}

/// The shared SHA-256 reader pulls bounded chunks. Check cancellation on
/// each read while staging, but always finish a rollback ownership check.
struct DigestInput<'job, 'ctx> {
    file: fs::File,
    job: Option<&'job BridgeJobContext<'ctx>>,
}

impl Read for DigestInput<'_, '_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.job.is_some_and(BridgeJobContext::is_cancelled) {
            return Err(io::Error::other("cancelled"));
        }
        self.file.read(buffer)
    }
}

fn file_digest(path: &Path, job: Option<&BridgeJobContext<'_>>) -> Result<(u64, String), String> {
    fs::File::open(path)
        .and_then(|file| sha256_reader(&mut DigestInput { file, job }))
        .map_err(|e| io_error(path, &e))
}

/// The identity and indexed contents at one end of a journalled move.
#[derive(Clone)]
struct Revision {
    metadata: Entry,
    record: ArtifactRecord,
}

impl Revision {
    fn move_to(mut self, source: &Path, target: &Path) -> Result<Self, String> {
        let file = fs::File::open(source).map_err(|e| io_error(target, &e))?;
        let current = Entry::from_file(source, &file)?;
        if !same_revision(&self.metadata, &current) {
            return Err(format!(
                "file changed before publication: {}",
                source.display()
            ));
        }
        fs::rename(source, target).map_err(|e| io_error(target, &e))?;
        // A rename may change Unix ctime or the Windows creation time. Read
        // from the open object, never a possible replacement at either path.
        // A failed refresh must not leave a completed move unjournalled.
        if let Ok(after) = Entry::from_file(target, &file) {
            self.metadata = after;
        }
        Ok(self)
    }

    fn check(&self, path: &Path) -> Result<(), String> {
        if !regular_metadata(path)?.is_some_and(|now| same_revision(&self.metadata, &now)) {
            return Err(format!("file missing or changed: {}", path.display()));
        }
        Ok(())
    }

    fn verify_contents(&self, path: &Path) -> Result<(), String> {
        self.check(path)?;
        let (bytes, digest) = file_digest(path, None)?;
        if bytes != self.record.bytes() || digest != self.record.sha256() {
            return Err(format!("file contents changed: {}", path.display()));
        }
        self.check(path)
    }
}

/// The backup and install moves can fail independently. A target occupied
/// after a failed install belongs to someone else, never to this run.
struct FileChange {
    target: PathBuf,
    backup: Option<(PathBuf, Revision)>,
    installed: Option<Revision>,
}

impl FileChange {
    fn install(
        &mut self,
        file: StagedFile,
        destination: &Destination,
        staging: &Staging,
    ) -> Result<(), String> {
        staging.check_dir(destination, &destination.path())?;
        staging.check_dir(destination, file.path.parent().expect("artifact parent"))?;
        if let Some((backup, revision)) = &self.backup {
            staging.check_dir(destination, backup.parent().expect("backup folder"))?;
            revision.check(backup)?;
        }
        if regular_file(&self.target)? {
            return Err(format!(
                "{} appeared during publication",
                self.target.display()
            ));
        }
        // Checking all incumbents can take time. Reject a substituted source
        // at the move too. If absent, the move itself reports the failure.
        if regular_metadata(&file.path)?.is_some_and(|meta| !same_revision(&file.staged, &meta)) {
            return Err(format!("staged artifact changed: {}", file.path.display()));
        }
        let revision = Revision {
            metadata: file.staged,
            record: file.record,
        };
        let installed = self
            .installed
            .insert(revision.move_to(&file.path, &self.target)?);
        installed.check(&self.target)
    }

    fn undo(&self, destination: &Destination, staging: &Staging) -> Result<(), String> {
        let dest = destination.path();
        staging.check_dir(destination, &dest)?;
        let occupied = regular_file(&self.target)?;
        if occupied {
            let Some(revision) = &self.installed else {
                return Err("destination occupied before installation".into());
            };
            revision.verify_contents(&self.target)?;
        }
        if let Some((backup, revision)) = &self.backup {
            let folder = backup.parent().expect("backup folder");
            staging.check_dir(destination, folder)?;
            revision.verify_contents(backup)?;
            staging.check_dir(destination, folder)?;
        }
        // Both hashes can be large. Recheck the destination just before
        // replacing our install, including the case of a failed installation.
        staging.check_dir(destination, &dest)?;
        if occupied {
            self.installed
                .as_ref()
                .expect("checked install")
                .check(&self.target)?;
        } else if regular_file(&self.target)? {
            return Err("destination occupied during rollback".into());
        }
        if let Some((backup, revision)) = &self.backup {
            revision.check(backup)?;
            fs::rename(backup, &self.target).map_err(|e| io_error(backup, &e))?;
        } else if occupied {
            fs::remove_file(&self.target).map_err(|e| io_error(&self.target, &e))?;
        }
        Ok(())
    }
}

struct StagedFile {
    record: ArtifactRecord,
    path: PathBuf,
    /// Identity captured by the worker at hashing time.
    staged: Entry,
    /// Populated only after the incumbent's URI, path, size and digest match.
    previous: Option<Revision>,
}

#[cfg(test)]
thread_local! {
    // Deterministically edit a live input or request cancellation as the
    // owner validates the first incumbent. Never replace the actual hash.
    static AFTER_TARGET_DIGEST: std::cell::Cell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::Cell::new(None) };
}

/// A run's staging folder and every change it makes under the project folder.
/// Dropping it undoes those changes unless [`Self::keep`] was called.
///
/// The worker owns it while the bridge runs, so an abandoned run is cleared
/// only once nothing writes to it any more.
pub(crate) struct StagedOutput {
    destination: Destination,
    staging: Staging,
    /// Staged files and the index records they will have.
    files: Vec<StagedFile>,
    /// Every backup and install, including unfinished pairs.
    published: Vec<FileChange>,
    kept: bool,
}

impl StagedOutput {
    pub(crate) fn create(destination: Destination) -> Result<Self, String> {
        let mut output = Self {
            staging: Staging::default(),
            destination,
            files: Vec::new(),
            published: Vec::new(),
            kept: false,
        };
        // Declared after `output`, whose drop takes the same lock.
        let mut created = lock_created_dirs();
        let (parent, name) = output
            .destination
            .dir
            .rsplit_once('/')
            .ok_or("bad output folder")?;
        let parent = output.destination.root.join(parent);
        output.destination.check_dirs(&parent, Some(&mut created))?;
        let root = create_staging_dir(&parent, name)?;
        output.staging.root = root.clone();
        output.staging.remember_dir(&output.destination, &root)?;
        for folder in [output.bridge_dir(), output.replaced_dir()] {
            output.staging.check_dir(&output.destination, &root)?;
            fs::create_dir(&folder).map_err(|e| io_error(&folder, &e))?;
            output.staging.remember_dir(&output.destination, &folder)?;
        }
        drop(created);
        Ok(output)
    }

    #[cfg(test)]
    fn staging(&self) -> &Path {
        &self.staging.root
    }

    /// Folder the bridge writes into.
    fn bridge_dir(&self) -> PathBuf {
        self.staging.root.join("bridge")
    }

    /// Folder that holds replaced files until the run is kept.
    fn replaced_dir(&self) -> PathBuf {
        self.staging.root.join("replaced")
    }

    /// Verify the queued worker still owns its output before starting the bridge.
    pub(crate) fn write_bridge(
        &mut self,
        write: impl FnOnce(BridgeTarget<'_>) -> Result<LiveOutput, String>,
    ) -> Result<LiveOutput, String> {
        self.staging.write_bridge(&self.destination, write)
    }

    /// Hashes a staged file and adds it to the ones to publish. Meant for the
    /// worker, because the files can be large.
    pub(crate) fn add_file(
        &mut self,
        uri: &str,
        staged: PathBuf,
        job: Option<&BridgeJobContext<'_>>,
    ) -> Result<(), String> {
        let file_name = staged
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| format!("bad artifact path {}", staged.display()))?;
        let metadata = self.staging.remember_file(&self.destination, &staged)?;
        let (bytes, sha256) = file_digest(&staged, job)?;
        let path = format!("{}/{file_name}", self.destination.dir);
        let record = ArtifactRecord::new(uri, &path, &sha256, bytes)?;
        if record.path() != path {
            return Err(format!("bad artifact file name {file_name:?}"));
        }
        self.files.push(StagedFile {
            record,
            path: staged,
            staged: metadata,
            previous: None,
        });
        Ok(())
    }

    /// An unrelated run may have extended the index while this worker ran.
    /// Only the exact claims this run will change need to match dispatch.
    pub(crate) fn check_destination(
        &self,
        dispatch: &ArtifactIndex,
        current: &ArtifactIndex,
    ) -> Result<(), String> {
        for file in &self.files {
            let record = &file.record;
            if dispatch.by_uri(record.uri()) != current.by_uri(record.uri())
                || dispatch.by_path(record.path()) != current.by_path(record.path())
            {
                return Err(format!(
                    "the destination for {} changed, so the result was discarded",
                    record.uri()
                ));
            }
        }
        Ok(())
    }

    pub(crate) fn target_paths(&self) -> Vec<PathBuf> {
        self.files
            .iter()
            .map(|f| self.destination.root.join(f.record.path()))
            .collect()
    }

    /// A matching stem or identical new output does not establish ownership.
    /// An absent target can be rebuilt. A present one must match the open
    /// project's current index, including the bytes actually on disk.
    fn check_targets(&mut self, index: &ArtifactIndex) -> Result<(), String> {
        self.staging
            .remember_dir(&self.destination, &self.destination.path())?;
        for file in &mut self.files {
            let record = &file.record;
            let path = self.destination.root.join(record.path());
            let Some(meta) = regular_metadata(&path)? else {
                file.previous = None;
                continue;
            };
            let old = index.by_path(record.path()).ok_or_else(|| {
                format!(
                    "unowned live artifact '{}'. Choose another run name",
                    record.path()
                )
            })?;
            if old.uri() != record.uri() {
                return Err(format!(
                    "artifact path '{}' is already indexed as '{}'",
                    record.path(),
                    old.uri()
                ));
            }
            let (bytes, digest) = file_digest(&path, None)?;
            #[cfg(test)]
            if let Some(change) = AFTER_TARGET_DIGEST.take() {
                change();
            }
            if bytes != old.bytes() || digest != old.sha256() {
                return Err(format!(
                    "live artifact '{}' changed since it was indexed. Choose another run name",
                    record.path()
                ));
            }
            file.previous = Some(Revision {
                metadata: meta,
                record: old.clone(),
            });
        }
        Ok(())
    }

    #[cfg(test)]
    fn publish(&mut self, index: &mut ArtifactIndex) -> Result<(usize, bool), String> {
        self.publish_checked(index, || Ok(()))
    }

    /// Check the entire set before replacing anything, then recheck each
    /// destination at the move. The lock serializes Studio's file operations,
    /// not concurrent mutations by another process. The returned flag warns
    /// that older saves may still name a replaced revision. The index has no
    /// immutable history and cannot identify every other saved copy.
    pub(crate) fn publish_checked<E: From<String>>(
        &mut self,
        index: &mut ArtifactIndex,
        before_install: impl FnOnce() -> Result<(), E>,
    ) -> Result<(usize, bool), E> {
        let mut created = lock_created_dirs();
        self.staging
            .check_empty(&self.destination, &self.replaced_dir())?;
        self.staging
            .check_dir(&self.destination, &self.bridge_dir())?;
        self.destination
            .check_dirs(&self.destination.path(), Some(&mut created))?;
        let mut names = BTreeSet::new();
        let mut uris = BTreeSet::new();
        let mut candidate = index.clone();
        let mut changed = false;
        for file in &self.files {
            let record = &file.record;
            if !names.insert(record.path().to_ascii_lowercase()) || !uris.insert(record.uri()) {
                return Err(format!("duplicate live artifact {}", record.path()).into());
            }
            regular_file(&self.destination.root.join(record.path()))?;
            self.staging.check_dir(
                &self.destination,
                file.path.parent().expect("artifact parent"),
            )?;
            if !regular_metadata(&file.path)?.is_some_and(|meta| same_revision(&file.staged, &meta))
            {
                return Err(format!("staged artifact changed: {}", file.path.display()).into());
            }
            if let Some(previous) = candidate.insert(record.clone())? {
                changed |= previous.path() == record.path() && previous != *record;
            }
        }
        self.check_targets(index)?;
        before_install()?;
        let count = self.install_files()?;
        *index = candidate;
        Ok((count, changed))
    }

    fn install_files(&mut self) -> Result<usize, String> {
        let files = std::mem::take(&mut self.files);
        let count = files.len();
        self.published.reserve(count);
        for file in files {
            self.backup(&file.record, file.previous.as_ref())?;
            self.published.last_mut().expect("just recorded").install(
                file,
                &self.destination,
                &self.staging,
            )?;
        }
        Ok(count)
    }

    fn backup(
        &mut self,
        record: &ArtifactRecord,
        previous: Option<&Revision>,
    ) -> Result<(), String> {
        self.staging
            .check_dir(&self.destination, &self.destination.path())?;
        let target = self.destination.root.join(record.path());
        let backup = match (previous, regular_metadata(&target)?) {
            (None, None) => None,
            (Some(old), Some(now)) if same_revision(&old.metadata, &now) => {
                self.staging
                    .check_dir(&self.destination, &self.replaced_dir())?;
                let held = self
                    .replaced_dir()
                    .join(target.file_name().expect("artifact name"));
                if regular_file(&held)? {
                    return Err(format!("backup path occupied: {}", held.display()));
                }
                let revision = old.clone().move_to(&target, &held)?;
                Some((held, revision))
            }
            _ => {
                return Err(format!(
                    "live artifact changed before publication: {}",
                    target.display()
                ));
            }
        };
        self.published.push(FileChange {
            target,
            backup,
            installed: None,
        });
        // The move has already happened. Install checks the new path after
        // this journal entry so every failure passes through recovery.
        Ok(())
    }

    /// Roll back before returning a publication or project-index error so the
    /// caller receives the original cause and every manual recovery location.
    pub(crate) fn rollback_error(mut self, mut cause: String) -> String {
        let _created = lock_created_dirs();
        for detail in self.rollback() {
            cause.push_str("; ");
            cause.push_str(&detail);
        }
        cause
    }

    fn rollback(&mut self) -> Vec<String> {
        let mut errors = Vec::new();
        for change in self.published.drain(..).rev() {
            if let Err(error) = change.undo(&self.destination, &self.staging) {
                let target = change.target.display();
                errors.push(match change.backup {
                    Some((backup, _)) => format!(
                        "failed to restore {target}: {error}; verify recovery backup at {}",
                        backup.display()
                    ),
                    None => format!("failed to undo publication of {target}: {error}"),
                });
            }
        }
        errors
    }

    /// Make the published files permanent. A cleanup failure after adoption
    /// is a warning, with the actual folder retained for manual recovery.
    pub(crate) fn keep(mut self) -> Option<String> {
        self.kept = true;
        let _created = lock_created_dirs();
        self.clear_published().err().map(|e| {
            format!(
                "Published, but could not clean {}: {e}",
                self.staging.root.display()
            )
        })
    }

    fn clear_published(&self) -> Result<(), String> {
        let replaced = self.replaced_dir();
        let dest = self.destination.path();
        self.staging.check_dir(&self.destination, &replaced)?;
        self.staging
            .check_dir(&self.destination, &self.bridge_dir())?;
        self.staging.check_dir(&self.destination, &dest)?;
        for change in &self.published {
            if let Some((backup, revision)) = &change.backup {
                self.staging.check_dir(&self.destination, &replaced)?;
                self.staging.check_dir(&self.destination, &dest)?;
                if let Some(installed) = &change.installed {
                    installed.check(&change.target)?;
                } else {
                    return Err(format!("incomplete install: {}", change.target.display()));
                }
                revision.check(backup)?;
                fs::remove_file(backup).map_err(|e| io_error(backup, &e))?;
            }
        }
        self.staging.clear(&self.destination)
    }
}

impl Drop for StagedOutput {
    fn drop(&mut self) {
        let mut created = lock_created_dirs();
        if !self.kept {
            // Fallback for unwinding. Do not panic if stderr is unavailable.
            for detail in self.rollback() {
                use std::io::Write;
                let _ = writeln!(std::io::stderr(), "live rollback: {detail}");
            }
            let _ = self.staging.clear(&self.destination);
        }
        for dir in self.destination.folders() {
            let Some(identity) = created.get(&dir) else {
                continue;
            };
            if self.kept
                || self.destination.check_dirs(&dir, None).is_err()
                || !fs::symlink_metadata(&dir).is_ok_and(|meta| meta.is_dir() && !is_link(&meta))
                || !foundation::file_id::FileId::from_path(&dir).is_ok_and(|id| id == *identity)
            {
                created.remove(&dir);
            } else {
                // Fails, as it should, on a folder that something else now uses.
                match fs::remove_dir(&dir) {
                    Err(e) if e.kind() != ErrorKind::NotFound => {}
                    _ => {
                        created.remove(&dir);
                    }
                }
            }
        }
    }
}

fn create_staging_dir(parent: &Path, name: &str) -> Result<PathBuf, String> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    for _ in 0..MAX_STAGING_ATTEMPTS {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = parent.join(format!(".{name}.staging-{}-{id}", std::process::id()));
        match fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) => return Err(io_error(&dir, &e)),
        }
    }
    Err(format!("no free staging folder in {}", parent.display()))
}

fn io_error(path: &Path, error: &std::io::Error) -> String {
    format!("{}: {error}", path.display())
}

impl DesktopStudioApp {
    /// Runs one live verb, or answers `query artifacts`.
    pub(crate) fn live_command(&mut self, tokens: &[&str]) -> Result<String, String> {
        if let ["query", "artifacts"] = tokens {
            return self.artifacts_query();
        }
        let run = self.prepare_live(tokens)?;
        match tokens {
            ["geo_live_terrain", _, dem] => self.run_live_with_file(run, Some(Path::new(dem))),
            _ => self.run_live(run),
        }
    }

    fn prepare_live(&self, tokens: &[&str]) -> Result<LiveRun, String> {
        match tokens {
            ["eda_live_thermal", name, loads @ ..] if !loads.is_empty() => {
                prepare_eda_thermal(self, name, loads)
            }
            ["geo_live_terrain", name, rest @ ..] if rest.len() <= 1 => {
                prepare_geo_terrain(self, name, rest.first())
            }
            ["sim_live_case", name, rest @ ..] if rest.len() <= 1 => {
                prepare_sim_case(self, name, rest.first())
            }
            ["dcc_live_bundle", name, rest @ ..] if rest.len() <= 1 => {
                prepare_level_bundle(self, name, rest.first())
            }
            ["daw_live_mixdown", name, rest @ ..] if rest.len() <= 1 => {
                prepare_daw_mixdown(self, name, rest.first())
            }
            ["image_live_pbr", name, channels @ ..] => prepare_pbr_layers(self, name, channels),
            ["media_live_delivery", name, rest @ ..] if rest.len() <= 1 => {
                prepare_media_delivery(self, name, rest.first())
            }
            ["dcc_live_lod", name, ratios @ ..] => prepare_model_lod(self, name, ratios),
            ["cad_live_fem", name, material, args @ ..] if !args.is_empty() => {
                prepare_cad_fem(self, name, material, args)
            }
            _ => {
                let verb = tokens.first().copied().unwrap_or_default();
                Err(verb_registry::find(verb).map_or_else(
                    || format!("no handler for live verb '{verb}'"),
                    |spec| format!("usage: {}", spec.usage),
                ))
            }
        }
    }

    /// Checks the project's indexed files against the disk.
    fn artifacts_query(&self) -> Result<String, String> {
        let records = self.artifact_index()?.len();
        let report = self.check_project_artifacts()?;
        let mut reply = format!(
            "records={records};intact={};bad={}",
            report.intact,
            report.issues.len()
        );
        if let Some(issue) = report.issues.first() {
            reply.push_str(&format!(";first_bad={}", clean(&issue.to_string())));
        }
        Ok(reply)
    }
}

#[cfg(test)]
mod restore_tests {
    use super::*;

    struct Project(PathBuf);

    // Index paths contain forward slashes, but joining path components can
    // introduce Windows separators into the same filesystem path.
    fn assert_names_path(error: &str, path: &Path) {
        let expected = path.to_string_lossy().replace('\\', "/");
        assert!(
            error.replace('\\', "/").contains(&expected),
            "missing {expected} in {error}"
        );
    }

    impl Project {
        fn new() -> Self {
            Self(crate::scratch::create_dir(
                std::env::temp_dir(),
                "live-restore",
            ))
        }

        fn previous_index(&self, output: &StagedOutput) -> ArtifactIndex {
            let mut index = ArtifactIndex::new();
            for file in &output.files {
                let record = &file.record;
                if self.0.join(record.path()).is_file() {
                    index
                        .insert_file(&self.0, record.uri(), record.path())
                        .unwrap();
                }
            }
            index
        }

        fn stage(&self) -> StagedOutput {
            let dest = Destination::new(&self.0.join("demo.bssession"), "game", "arena").unwrap();
            let mut output = StagedOutput::create(dest).unwrap();
            for name in ["first", "second", "third"] {
                let staged = output.bridge_dir().join(name);
                fs::write(&staged, format!("new {name}")).unwrap();
                output
                    .add_file(&format!("game://{name}"), staged, None)
                    .unwrap();
            }
            output
        }

        fn published(&self) -> StagedOutput {
            let mut output = self.stage();
            let dest = output.destination.path();
            fs::create_dir_all(&dest).unwrap();
            fs::write(dest.join("first"), b"old first").unwrap();
            fs::write(dest.join("third"), b"old third").unwrap();
            let mut prior = self.previous_index(&output);
            output.publish(&mut prior).unwrap();
            output
        }
    }

    impl Drop for Project {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_blocked_last_destination_is_rejected_before_moving_the_first_file() {
        let project = Project::new();
        let mut output = project.stage();
        let dest = output.destination.path();
        fs::create_dir_all(dest.join("third")).unwrap();
        fs::write(dest.join("first"), b"previous").unwrap();
        fs::write(dest.join("third/foreign"), b"untouched").unwrap();

        let mut index = ArtifactIndex::new();
        let error = output.publish(&mut index).unwrap_err();
        assert!(error.contains("not a regular file"), "{error}");
        // Check before Drop has any chance to repair an early move.
        assert_eq!(fs::read(dest.join("first")).unwrap(), b"previous");
        assert!(!dest.join("second").exists());
        assert_eq!(fs::read(dest.join("third/foreign")).unwrap(), b"untouched");
        assert!(index.is_empty());
        assert_eq!(fs::read_dir(output.replaced_dir()).unwrap().count(), 0);
    }

    #[test]
    fn changes_after_preflight_abort_without_overwriting_the_new_owner() {
        for had_previous in [false, true] {
            let project = Project::new();
            let mut output = project.stage();
            let dest = output.destination.path();
            fs::create_dir_all(&dest).unwrap();
            fs::write(dest.join("first"), b"old first").unwrap();
            let third = dest.join("third");
            let saved = project.0.join("saved");
            if had_previous {
                fs::write(&third, b"old third").unwrap();
            }
            let prior = project.previous_index(&output);
            output.check_targets(&prior).unwrap();
            if had_previous {
                fs::rename(&third, &saved).unwrap();
            }
            fs::write(&third, b"new occupant").unwrap();

            let cause = output.install_files().unwrap_err();
            assert!(cause.contains("changed before publication"), "{cause}");
            assert_eq!(output.rollback_error(cause.clone()), cause);
            assert_eq!(fs::read(dest.join("first")).unwrap(), b"old first");
            assert!(!dest.join("second").exists());
            assert_eq!(fs::read(&third).unwrap(), b"new occupant");
            if had_previous {
                assert_eq!(fs::read(&saved).unwrap(), b"old third");
            }
        }
    }

    #[test]
    fn substituted_worker_output_is_rejected_before_any_move() {
        let project = Project::new();
        let mut output = project.stage();
        let third = output.bridge_dir().join("third");
        fs::rename(&third, project.0.join("saved-stage")).unwrap();
        fs::write(&third, b"unrelated file").unwrap();

        let mut index = ArtifactIndex::new();
        let error = output.publish(&mut index).unwrap_err();
        assert!(error.contains("staged artifact changed"), "{error}");
        assert!(index.is_empty());
        assert_eq!(fs::read_dir(output.destination.path()).unwrap().count(), 0);
        assert_eq!(fs::read_dir(output.replaced_dir()).unwrap().count(), 0);
        assert_eq!(fs::read(&third).unwrap(), b"unrelated file");
    }

    #[test]
    fn duplicate_uris_cannot_leave_an_unindexed_file() {
        let project = Project::new();
        let mut output = project.stage();
        let other = output.bridge_dir().join("other");
        fs::write(&other, b"extra output").unwrap();
        output.add_file("game://first", other, None).unwrap();

        let mut index = ArtifactIndex::new();
        let error = output.publish(&mut index).unwrap_err();
        assert!(error.contains("duplicate live artifact"), "{error}");
        assert!(index.is_empty());
        assert_eq!(fs::read_dir(output.destination.path()).unwrap().count(), 0);
        assert_eq!(fs::read_dir(output.bridge_dir()).unwrap().count(), 4);
    }

    #[test]
    fn unwind_preserves_a_blocked_backup_and_restores_every_other_file() {
        let project = Project::new();
        let mut output = project.stage();
        let dest = output.destination.path();
        fs::create_dir_all(&dest).unwrap();
        fs::write(dest.join("first"), b"old first").unwrap();
        fs::write(dest.join("third"), b"old third").unwrap();
        let backup = output.replaced_dir().join("third");
        let mut prior = project.previous_index(&output);
        output.publish(&mut prior).unwrap();
        assert_eq!(fs::read(&backup).unwrap(), b"old third");

        // Another writer occupies the last target before the index can commit.
        fs::remove_file(dest.join("third")).unwrap();
        fs::create_dir(dest.join("third")).unwrap();
        fs::write(dest.join("third/foreign"), b"untouched").unwrap();
        let result = std::panic::catch_unwind(move || {
            let _uncommitted = output;
            panic!("interrupted before index commit");
        });
        assert!(result.is_err());
        assert_eq!(fs::read(dest.join("first")).unwrap(), b"old first");
        assert!(!dest.join("second").exists());
        assert_eq!(fs::read(dest.join("third/foreign")).unwrap(), b"untouched");
        assert_eq!(fs::read(backup).expect("recoverable backup"), b"old third");
    }

    #[test]
    fn rollback_leaves_a_replaced_or_edited_install_alone() {
        let project = Project::new();
        let mut output = project.stage();
        let dest = output.destination.path();
        fs::create_dir_all(&dest).unwrap();
        fs::write(dest.join("first"), b"old first").unwrap();
        let backup = output.replaced_dir().join("first");
        let mut prior = project.previous_index(&output);
        output.publish(&mut prior).unwrap();
        // Same length as the installed files, different bytes.
        fs::write(dest.join("first"), b"his first").unwrap();
        fs::write(dest.join("second"), b"her second").unwrap();
        drop(output);
        assert_eq!(fs::read(dest.join("first")).unwrap(), b"his first");
        assert_eq!(fs::read(dest.join("second")).unwrap(), b"her second");
        assert!(!dest.join("third").exists());
        assert_eq!(fs::read(backup).unwrap(), b"old first");
    }

    #[test]
    fn interrupted_backup_and_install_moves_undo_earlier_changes() {
        for name in ["first", "second", "third"] {
            for stop_at_backup in [true, false] {
                let project = Project::new();
                let mut output = project.stage();
                let dest = output.destination.path();
                let staging = output.staging().to_owned();
                fs::create_dir_all(&dest).unwrap();
                fs::write(dest.join(name), b"prior").unwrap();
                let prior = project.previous_index(&output);
                output.check_targets(&prior).unwrap();
                if stop_at_backup {
                    // Earlier entries are new, so the first backup is this one.
                    fs::remove_dir(output.replaced_dir()).unwrap();
                } else {
                    // The source disappears after preflight, so the install move
                    // fails after the original was already moved into staging.
                    fs::remove_file(output.bridge_dir().join(name)).unwrap();
                }
                let cause = output.install_files().unwrap_err();
                let failed_path = if stop_at_backup {
                    output.replaced_dir()
                } else {
                    dest.join(name)
                };
                assert_names_path(&cause, &failed_path);
                assert_eq!(output.rollback_error(cause.clone()), cause);
                assert_eq!(fs::read(dest.join(name)).unwrap(), b"prior");
                assert_eq!(fs::read_dir(&dest).unwrap().count(), 1);
                assert!(!staging.exists());
            }
        }
    }

    #[test]
    fn failed_restore_reports_the_backup_and_keeps_the_new_occupant() {
        let project = Project::new();
        let mut output = project.stage();
        let dest = output.destination.clone();
        let target = dest.path().join("first");
        let backup = output.replaced_dir().join("first");
        let staging = output.staging.clone();
        fs::create_dir_all(dest.path()).unwrap();
        fs::write(&target, b"original").unwrap();

        let prior = project.previous_index(&output);
        output.check_targets(&prior).unwrap();
        let file = output.files.remove(0);
        output.backup(&file.record, file.previous.as_ref()).unwrap();
        fs::write(&target, b"new occupant").unwrap();
        let cause = output
            .published
            .last_mut()
            .unwrap()
            .install(file, &dest, &output.staging)
            .unwrap_err();
        let error = output.rollback_error(cause.clone());
        assert!(error.starts_with(&cause), "{error}");
        assert_names_path(&error, &backup);
        assert_names_path(&error, &target);
        // Even a second cleanup with the original ownership evidence must
        // leave the blocked backup available for recovery.
        assert!(staging.clear(&dest).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"new occupant");
        assert_eq!(fs::read(&backup).unwrap(), b"original");
    }

    #[test]
    fn swapping_the_destination_between_backup_and_install_stops_the_move() {
        let project = Project::new();
        let mut output = project.stage();
        let dest = output.destination.path();
        fs::create_dir_all(&dest).unwrap();
        fs::write(dest.join("first"), b"old first").unwrap();
        let prior = project.previous_index(&output);
        output.check_targets(&prior).unwrap();
        let file = output.files.remove(0);
        output.backup(&file.record, file.previous.as_ref()).unwrap();
        let backup = output.replaced_dir().join("first");
        fs::rename(&dest, project.0.join("original")).unwrap();
        fs::create_dir(&dest).unwrap();

        let cause = output
            .published
            .last_mut()
            .unwrap()
            .install(file, &output.destination, &output.staging)
            .unwrap_err();
        assert_names_path(&cause, &dest);
        let error = output.rollback_error(cause);
        assert_names_path(&error, &backup);
        assert_eq!(fs::read(backup).unwrap(), b"old first");
        assert_eq!(fs::read_dir(&dest).unwrap().count(), 0);
    }

    #[test]
    fn a_replaced_backup_directory_is_neither_restored_nor_cleaned_on_commit() {
        for commit in [false, true] {
            let project = Project::new();
            let output = project.published();
            let dest = output.destination.path();
            let replaced = output.replaced_dir();
            let moved = project.0.join("saved");
            fs::rename(&replaced, &moved).unwrap();
            fs::create_dir(&replaced).unwrap();
            let impostor = replaced.join("first");
            fs::write(&impostor, b"somebody else's file").unwrap();

            if commit {
                let warning = output.keep().expect("blocked cleanup");
                assert_names_path(&warning, &replaced);
            } else {
                let error = output.rollback_error("index failure".into());
                assert_names_path(&error, &dest.join("first"));
                assert_names_path(&error, &impostor);
                assert!(!dest.join("second").exists());
            }
            assert_eq!(fs::read(&impostor).unwrap(), b"somebody else's file");
            assert_eq!(fs::read(moved.join("first")).unwrap(), b"old first");
            assert_eq!(fs::read(dest.join("first")).unwrap(), b"new first");
        }
    }

    #[test]
    fn a_changed_backup_cannot_overwrite_an_install_or_block_unrelated_recovery() {
        let project = Project::new();
        let output = project.published();
        let dest = output.destination.path();
        let held = output.replaced_dir().join("first");
        let modified = fs::metadata(&held).unwrap().modified().unwrap();
        fs::write(&held, b"bad first").unwrap();
        fs::File::options()
            .write(true)
            .open(&held)
            .unwrap()
            .set_modified(modified)
            .unwrap();

        let error = output.rollback_error("index failure".into());
        assert_names_path(&error, &dest.join("first"));
        assert_names_path(&error, &held);
        assert_eq!(fs::read(held).unwrap(), b"bad first");
        assert_eq!(fs::read(dest.join("first")).unwrap(), b"new first");
        assert!(!dest.join("second").exists());
        assert_eq!(fs::read(dest.join("third")).unwrap(), b"old third");
    }

    #[test]
    fn rollback_does_not_overwrite_a_replacement_destination_with_identical_files() {
        let project = Project::new();
        let output = project.published();
        let dest = output.destination.path();
        let held = output.replaced_dir().join("first");
        let moved = project.0.join("published");
        fs::rename(&dest, &moved).unwrap();
        fs::create_dir(&dest).unwrap();
        for name in ["first", "second", "third"] {
            fs::copy(moved.join(name), dest.join(name)).unwrap();
        }
        let error = output.rollback_error("index failure".into());
        assert_names_path(&error, &held);
        assert_eq!(fs::read(held).unwrap(), b"old first");
        for name in ["first", "second", "third"] {
            assert_eq!(
                fs::read(dest.join(name)).unwrap(),
                fs::read(moved.join(name)).unwrap()
            );
        }
    }

    #[test]
    fn keep_removes_only_journalled_backups_and_preserves_unexpected_entries() {
        let project = Project::new();
        let output = project.published();
        let root = output.staging().to_owned();
        let backup = output.replaced_dir().join("first");
        for folder in [&root, &output.bridge_dir(), &output.replaced_dir()] {
            fs::write(folder.join("notes"), b"preserve").unwrap();
        }
        let warning = output.keep().expect("retained extra files");
        assert_names_path(&warning, &root);
        assert!(!backup.exists());
        for path in ["notes", "bridge/notes", "replaced/notes"] {
            assert_eq!(fs::read(root.join(path)).unwrap(), b"preserve");
        }
    }

    #[test]
    fn a_replaced_backup_file_survives_commit_cleanup() {
        let project = Project::new();
        let output = project.published();
        let backup = output.replaced_dir().join("first");
        let saved = project.0.join("saved");
        fs::rename(&backup, &saved).unwrap();
        fs::write(&backup, b"foreign").unwrap();
        let warning = output.keep().expect("blocked cleanup");
        assert_names_path(&warning, &backup);
        assert_eq!(fs::read(&backup).unwrap(), b"foreign");
        assert_eq!(fs::read(&saved).unwrap(), b"old first");
    }

    #[test]
    fn a_nested_bridge_folder_cannot_be_replaced_around_the_same_staged_file() {
        let project = Project::new();
        let mut output = project.stage();
        let nested = output.bridge_dir().join("bundle");
        fs::create_dir(&nested).unwrap();
        let file = nested.join("manifest");
        fs::write(&file, b"manifest").unwrap();
        output
            .add_file("game://manifest", file.clone(), None)
            .unwrap();
        let moved = project.0.join("moved");
        fs::rename(&nested, &moved).unwrap();
        fs::create_dir(&nested).unwrap();
        fs::rename(moved.join("manifest"), &file).unwrap();
        fs::write(nested.join("foreign"), b"unrelated").unwrap();

        let mut index = ArtifactIndex::new();
        let error = output.publish(&mut index).unwrap_err();
        assert_names_path(&error, &nested);
        assert!(index.is_empty());
        drop(output);
        assert_eq!(fs::read(file).unwrap(), b"manifest");
        assert_eq!(fs::read(nested.join("foreign")).unwrap(), b"unrelated");
    }

    #[cfg(unix)]
    #[test]
    fn rollback_does_not_follow_a_redirected_destination_folder() {
        let project = Project::new();
        let mut output = project.stage();
        let dest = output.destination.path();
        fs::create_dir_all(&dest).unwrap();
        fs::write(dest.join("first"), b"original").unwrap();
        let backup = output.replaced_dir().join("first");
        let mut prior = project.previous_index(&output);
        output.publish(&mut prior).unwrap();

        let foreign = project.0.join("elsewhere");
        fs::rename(&dest, &foreign).unwrap();
        std::os::unix::fs::symlink(&foreign, &dest).unwrap();
        let error = output.rollback_error("index failure".into());
        assert_names_path(&error, &backup);
        assert_eq!(fs::read(backup).unwrap(), b"original");
        for name in ["first", "second", "third"] {
            assert_eq!(
                fs::read_to_string(foreign.join(name)).unwrap(),
                format!("new {name}")
            );
        }
    }
}

#[cfg(test)]
mod job_tests {
    use super::*;
    use crate::background_jobs::BackgroundComputePool;
    use crate::bridge_jobs::{BridgeJob, BridgeJobError};
    use std::sync::mpsc;
    use std::time::Duration;

    const TIMEOUT: Duration = Duration::from_secs(30);

    struct Folder(PathBuf);

    impl Folder {
        fn new() -> Self {
            Self(crate::scratch::create_dir(std::env::temp_dir(), "live-job"))
        }

        fn terrain(&self) -> (BridgeCall, StagedOutput) {
            let app = DesktopStudioApp::new_cpu_preview();
            let run = app.prepare_live(&["geo_live_terrain", "ridge"]).unwrap();
            let project = self.0.join("site.bssession");
            let dest = Destination::new(&project, run.area, &run.name).unwrap();
            (run.bridge, StagedOutput::create(dest).unwrap())
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    mod snapshot_retention {
        use super::*;
        use crate::daw_workspace::{DAW_SAMPLE_RATE, samples_to_time};
        use crate::studio_shell::StudioId;
        use std::sync::Arc;
        use timeline::time::Time;

        fn song() -> (Folder, DesktopStudioApp) {
            let folder = Folder::new();
            let mut app = DesktopStudioApp::new_cpu_preview();
            app.save_project_as(&folder.0.join("site.bssession"))
                .unwrap();
            app.select_studio(StudioId::Audio);
            let ws = app.open_daw_workspace().unwrap();
            ws.set_duration(samples_to_time(i64::from(DAW_SAMPLE_RATE)).unwrap())
                .unwrap();
            ws.import_wav_take(
                "input",
                Time(0),
                include_bytes!("../../../domains/audio/daw/tests/fixtures/v2_project.master.wav"),
            )
            .unwrap();
            (folder, app)
        }

        fn submit(app: &mut DesktopStudioApp) -> u64 {
            let reply = app
                .with_background_live_runs("daw_live_mixdown song", |app| {
                    app.live_command(&["daw_live_mixdown", "song"])
                })
                .unwrap();
            reply.strip_prefix("job=").unwrap().parse().unwrap()
        }

        fn ready(app: &mut DesktopStudioApp) {
            let id = submit(app);
            let jobs = app.bg_pool.join_all();
            assert!(
                jobs.iter().any(|j| j.job_id == id && j.succeeded),
                "{jobs:?}"
            );
        }

        fn edit(app: &mut DesktopStudioApp) {
            app.daw_workspace_mut()
                .unwrap()
                .set_strip_gain("input", 0.5)
                .unwrap();
        }

        fn unpublished(folder: &Folder, app: &mut DesktopStudioApp, status: &str) {
            app.drain_completions();
            assert!(app.mode_status.contains(status), "{}", app.mode_status);
            assert!(app.artifact_index().unwrap().is_empty());
            assert!(!folder.0.join("site_artifacts").exists());
        }

        #[test]
        fn cancelling_queued_mix_releases_original_audio_before_owner_drain() {
            let (folder, mut app) = song();
            app.bg_pool.set_max_concurrent(1);
            let (release, gate) = mpsc::channel::<()>();
            let blocker = app
                .bg_pool
                .spawn_job("hold worker", move |_| {
                    gate.recv_timeout(TIMEOUT).map_err(|e| e.to_string())?;
                    Ok("released".into())
                })
                .unwrap();
            let ws = app.daw_workspace().unwrap();
            let bytes = ws.save_daw_bytes().unwrap();
            let original = Arc::downgrade(&ws.project_snapshot());
            let id = submit(&mut app);
            assert_eq!(app.bg_pool.queued_count(), 1);
            let observer = app.bg_pool.observe(id).unwrap();
            edit(&mut app);
            assert_eq!(original.upgrade().unwrap().save().unwrap(), bytes);
            app.jobs_panel.refresh_jobs(&app.bg_pool);
            assert!(app.jobs_panel.cancel_job_in_pool(id, &app.bg_pool));
            assert_eq!(app.bg_pool.queued_count(), 0);
            assert!(observer.cancellation_requested());
            assert!(
                original.upgrade().is_none(),
                "cancelled job retained the old song"
            );
            release.send(()).unwrap();
            assert!(app.bg_pool.take_job(blocker).unwrap().wait().succeeded);
            unpublished(&folder, &mut app, "Cancelled live run");
            assert_eq!(
                app.daw_workspace().unwrap().strip_gain("input").unwrap(),
                Some(0.5)
            );
        }

        #[test]
        fn ready_mix_releases_unloaded_song_and_rejects_identical_replacement() {
            let (folder, mut app) = song();
            let ws = app.daw_workspace().unwrap();
            let bytes = ws.save_daw_bytes().unwrap();
            let original = Arc::downgrade(&ws.project_snapshot());
            ready(&mut app);
            app.close_daw_workspace().unwrap();
            assert!(
                original.upgrade().is_none(),
                "ready job retained a closed song"
            );
            let ws = app.open_daw_workspace().unwrap();
            ws.load_daw_bytes(&bytes).unwrap();
            assert_eq!(ws.save_daw_bytes().unwrap(), bytes);
            unpublished(&folder, &mut app, "discarded");
        }

        #[test]
        fn edit_after_mix_finished_discards_it_and_current_retry_publishes() {
            let (folder, mut app) = song();
            ready(&mut app);
            // No test-held Arc or Weak may force copy-on-write for this edit.
            edit(&mut app);
            unpublished(&folder, &mut app, "discarded");
            ready(&mut app);
            app.drain_completions();
            assert!(
                !app.artifact_index().unwrap().is_empty(),
                "{}",
                app.mode_status
            );
            assert!(app.check_project_artifacts().unwrap().is_clean());
        }
    }

    mod late_publication {
        use super::*;
        use crate::geo_real_import::GEO_IMPORTED_TERRAIN_DOC_KEY as TERRAIN;

        fn dem(path: &Path, scale: f64) {
            gis_core::facade::GeoRaster::from_dem_grid(
                &gis_core::DemGrid {
                    ncols: 7,
                    nrows: 5,
                    xllcorner: 595_600.0,
                    yllcorner: 5_181_050.0,
                    cellsize: 30.0,
                    nodata: -9999.0,
                    data: (0..35).map(|i| 100.0 + scale * f64::from(i)).collect(),
                },
                "EPSG:32610",
            )
            .unwrap()
            .write_geotiff(path)
            .unwrap();
        }

        fn start(app: &mut DesktopStudioApp, name: &str, file: Option<&Path>) -> u64 {
            let reply = app
                .with_background_live_runs("geo_live_terrain", |app| {
                    app.run_geo_live_terrain(name, file)
                })
                .unwrap();
            reply.strip_prefix("job=").unwrap().parse().unwrap()
        }

        fn finished(app: &mut DesktopStudioApp, expected: &[u64]) {
            let jobs = app.bg_pool.join_all();
            for &id in expected {
                assert!(
                    jobs.iter().any(|j| j.job_id == id && j.succeeded),
                    "{jobs:?}"
                );
            }
        }

        fn rerun(cancel: bool) {
            let folder = Folder::new();
            let mut app = DesktopStudioApp::new_cpu_preview();
            app.save_project_as(&folder.0.join("site.bssession"))
                .unwrap();
            app.run_geo_live_terrain("ridge", None).unwrap();
            let index = app.artifact_index().unwrap();
            let db = app.workspace.context.doc.db.clone();
            let path = folder.0.join("incoming.tif");
            dem(&path, 1.0);
            let job = start(&mut app, "ridge", Some(&path));
            finished(&mut app, &[job]);
            if cancel {
                let token = app.jobs_panel.unregister_cancel_token(job).unwrap();
                AFTER_TARGET_DIGEST.set(Some(Box::new(move || assert!(token.cancel()))));
            } else {
                let input = path.clone();
                AFTER_TARGET_DIGEST.set(Some(Box::new(move || {
                    fs::rename(&input, input.with_extension("old")).unwrap();
                    dem(&input, 2.0);
                })));
            }
            app.drain_completions();
            assert!(AFTER_TARGET_DIGEST.take().is_none(), "no incumbent checked");
            let status = if cancel {
                "Cancelled live run"
            } else {
                "discarded"
            };
            assert!(app.mode_status.contains(status), "{}", app.mode_status);
            assert_eq!(app.artifact_index().unwrap(), index);
            assert_eq!(app.check_project_artifacts().unwrap().intact, 4);
            let after = &app.workspace.context.doc.db;
            assert_eq!(after.asset_count(), db.asset_count());
            for record in db.records() {
                assert_eq!(after.get_by_uri(&record.uri), Some(record));
            }
            let geo = folder.0.join("site_artifacts/live/geo");
            assert_eq!(fs::read_dir(geo).unwrap().count(), 1);
            app.run_geo_live_terrain("ridge", Some(&path)).unwrap();
            assert_ne!(app.artifact_index().unwrap(), index);
            assert_eq!(app.check_project_artifacts().unwrap().intact, 4);
        }

        #[test]
        fn changed_dem_during_target_validation_discards_the_rerun() {
            rerun(false);
        }

        #[test]
        fn cancellation_during_target_validation_prevents_installation() {
            rerun(true);
        }

        #[test]
        fn independent_names_may_sync_the_same_missing_or_older_terrain_doc() {
            for absent in [true, false] {
                let folder = Folder::new();
                let mut app = DesktopStudioApp::new_cpu_preview();
                app.save_project_as(&folder.0.join("site.bssession"))
                    .unwrap();
                let old = folder.0.join("original.tif");
                let current = folder.0.join("incoming.tif");
                dem(&old, 1.0);
                dem(&current, 2.0);
                app.import_dem_from_path(&old).unwrap();
                let prior = app.project_doc(TERRAIN).unwrap();
                app.import_dem_from_path(&current).unwrap();
                let expected = app.remove_project_doc(TERRAIN).unwrap();
                assert_ne!(expected, prior);
                if !absent {
                    app.set_project_doc(TERRAIN, prior.clone()).unwrap();
                }
                let a = start(&mut app, "east", None);
                let b = start(&mut app, "west", None);
                finished(&mut app, &[a, b]);
                app.drain_completions();
                assert_eq!(app.project_doc(TERRAIN).as_ref(), Some(&expected));
                assert_eq!(
                    app.check_project_artifacts().unwrap().intact,
                    8,
                    "{}",
                    app.mode_status
                );
                // A user replacing the synced document with a different valid
                // terrain is still a real edit, even with the current grid cached.
                let c = start(&mut app, "north", None);
                finished(&mut app, &[c]);
                app.set_project_doc(TERRAIN, prior.clone()).unwrap();
                app.drain_completions();
                assert!(app.mode_status.contains("discarded"), "{}", app.mode_status);
                assert_eq!(app.project_doc(TERRAIN), Some(prior));
                assert_eq!(app.check_project_artifacts().unwrap().intact, 8);
            }
        }
    }

    #[test]
    fn a_failed_writer_cannot_clean_a_replacement_bridge() {
        let folder = Folder::new();
        let (_, mut output) = folder.terrain();
        let bridge = output.bridge_dir();
        let saved = folder.0.join("saved");
        let result = output.write_bridge(|dir| {
            let dir = dir.begin()?;
            fs::write(dir.join("partial"), b"started").unwrap();
            fs::rename(dir, &saved).unwrap();
            fs::create_dir(dir).unwrap();
            fs::write(dir.join("notes"), b"preserve").unwrap();
            Err("write interrupted".into())
        });
        assert_eq!(result.err().as_deref(), Some("write interrupted"));
        drop(output);
        assert_eq!(fs::read(saved.join("partial")).unwrap(), b"started");
        assert_eq!(fs::read(bridge.join("notes")).unwrap(), b"preserve");
    }

    #[test]
    fn a_cancelled_context_stops_the_prepared_bridge_before_it_writes() {
        let folder = Folder::new();
        let (bridge, mut output) = folder.terrain();
        let staging = output.staging().to_owned();
        let mut pool = BackgroundComputePool::new();
        let (started, ready) = mpsc::channel();
        let (resume, wait) = mpsc::channel();
        let (observed, evidence) = mpsc::channel();
        let job = BridgeJob::spawn_with_context(&mut pool, "terrain", move |ctx, db| {
            started.send(()).unwrap();
            wait.recv_timeout(TIMEOUT).unwrap();
            let result = output.write_bridge(|dir| bridge(ctx, dir, db));
            let files = fs::read_dir(output.bridge_dir()).unwrap().count();
            observed
                .send((result.as_ref().err().cloned(), files, db.asset_count()))
                .unwrap();
            result.map(|_| ())
        })
        .unwrap();
        ready.recv_timeout(TIMEOUT).unwrap();
        job.cancel();
        resume.send(()).unwrap();
        assert_eq!(
            evidence.recv_timeout(TIMEOUT).unwrap(),
            (Some("cancelled".into()), 0, 0)
        );
        let mut db = AssetDb::new();
        assert_eq!(job.wait_and_commit(&mut db), Err(BridgeJobError::Cancelled));
        pool.join_all();
        assert_eq!(db.asset_count(), 0);
        assert!(!staging.exists());
    }

    #[test]
    fn terrain_reports_completed_work_and_stops_hashing_on_cancellation() {
        let folder = Folder::new();
        let (bridge, mut output) = folder.terrain();
        let staging = output.staging().to_owned();
        let mut pool = BackgroundComputePool::new();
        let (started, ready) = mpsc::channel();
        let (resume, wait) = mpsc::channel();
        let (observed, evidence) = mpsc::channel();
        let job = BridgeJob::spawn_with_context(&mut pool, "terrain", move |ctx, db| {
            let live = output.write_bridge(|dir| bridge(ctx, dir, db))?;
            let (uri, path) = &live.files[0];
            let mut input = DigestInput {
                file: fs::File::open(path).unwrap(),
                job: Some(ctx),
            };
            let mut buffer = [0; 32];
            input.read_exact(&mut buffer).unwrap();
            started.send((live.files.len(), db.asset_count())).unwrap();
            wait.recv_timeout(TIMEOUT).unwrap();
            let interrupted = input.read(&mut buffer).unwrap_err();
            let result = output.add_file(uri, path.clone(), Some(ctx));
            observed
                .send((interrupted.to_string(), result.clone(), output.files.len()))
                .unwrap();
            result
        })
        .unwrap();
        assert_eq!(ready.recv_timeout(TIMEOUT).unwrap(), (4, 5));
        let progress = pool.job_info(job.job_id()).unwrap();
        assert!(!progress.completed);
        assert_eq!(progress.summary, "collecting terrain artifacts");
        assert!(progress.progress > 0.0 && progress.progress < 1.0);
        job.cancel();
        resume.send(()).unwrap();
        let (interrupted, result, staged) = evidence.recv_timeout(TIMEOUT).unwrap();
        assert_eq!(interrupted, "cancelled");
        assert!(result.unwrap_err().contains("cancelled"));
        assert_eq!(staged, 0);
        let mut db = AssetDb::new();
        assert_eq!(job.wait_and_commit(&mut db), Err(BridgeJobError::Cancelled));
        pool.join_all();
        assert_eq!(db.asset_count(), 0);
        assert!(!staging.exists());
    }

    #[test]
    fn scripted_and_background_terrain_publish_the_same_files_and_hashes() {
        fn publish(background: bool) -> Vec<(ArtifactRecord, Vec<u8>)> {
            let folder = Folder::new();
            let mut app = DesktopStudioApp::new_cpu_preview();
            app.save_project_as(&folder.0.join("site.bssession"))
                .unwrap();
            const LINE: &str = "geo_live_terrain ridge";
            if background {
                let reply = app
                    .with_background_live_runs(LINE, |app| {
                        app.live_command(&["geo_live_terrain", "ridge"])
                    })
                    .unwrap();
                let id = reply.strip_prefix("job=").unwrap().parse::<u64>().unwrap();
                assert!(app.artifact_index().unwrap().is_empty());
                let jobs = app.bg_pool.join_all();
                assert!(
                    jobs.iter().any(|job| job.job_id == id && job.succeeded),
                    "{jobs:?}"
                );
                app.drain_completions();
            } else {
                let out = app.run_script_text(LINE).unwrap();
                assert!(out.queries[0].1.contains("source=preset"));
            }
            let index = app.artifact_index().unwrap();
            assert_eq!(index.len(), 4);
            assert!(app.check_project_artifacts().unwrap().is_clean());
            index
                .records()
                .map(|record| {
                    let contents = fs::read(folder.0.join(record.path())).unwrap();
                    assert_eq!(foundation::sha256::sha256_hex(&contents), record.sha256());
                    (record.clone(), contents)
                })
                .collect()
        }
        let scripted = publish(false);
        let background = publish(true);
        for ((record, bytes), (other, observed)) in scripted.iter().zip(background.iter()) {
            assert_eq!(record, other);
            assert!(bytes == observed, "different bytes for {}", record.path());
        }
    }
}
