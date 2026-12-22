//! Script verbs that run bridges on the open live documents.
//!
//! | verb | live document | bridge |
//! |---|---|---|
//! | `eda_live_thermal <name> <refdes=watts:height_mm\|@net=amps>...` | open `.bspcb2` board | [`eda_cad_thermal_bridge`] |
//! | `geo_live_terrain <name> <dem.tif>` | GeoTIFF elevation model | [`geo_terrain_bridge`] |
//! | `dcc_live_bundle <name> [ticks]` | open level | [`game_bundle_bridge`] |
//!
//! The names keep each studio's prefix, so a workflow manifest can use them.
//!
//! A verb goes through three steps, and only the first is its own:
//!
//! 1. A `prepare_*` function adapts the live document into a [`LiveRun`]. It
//!    only reads, so bad input is refused before anything exists on disk.
//! 2. [`DesktopStudioApp::run_live`] runs the bridge as a [`BridgeJob`]
//!    against a private `AssetDb` and a private staging folder.
//! 3. The staged files move to `<project stem>_artifacts/live/<area>/<name>/`
//!    and are recorded in the project's artifact index. The project's `AssetDb`
//!    is replaced last. A failure anywhere puts the previous files back.
//!
//! To add a verb, register it under `VerbArea::Live`, name it in [`LIVE_VERBS`]
//! and give it a `prepare_*` function and an arm in `prepare_live`.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use asset_db::AssetDb;

use crate::DesktopStudioApp;
use crate::bridge_jobs::BridgeJob;
use crate::bridge_support::is_windows_reserved_name;
use crate::eda_cad_thermal_bridge::{self, EdaThermalBridgeSpec};
use crate::game_bundle_bridge::{self, GameBundleEntitySpec, GameBundleSpec};
use crate::geo_terrain_bridge::{self, GeoTerrainSpec};
use crate::iw6_script::{clean, parse_count, parse_f64, safe_name};
use crate::project_docs::artifact_index::{ArtifactIndex, normalize_path};
use crate::verb_registry;

// `live_adapters` keeps its modules private, so the ones used here are included
// by path, as their integration tests do. Making those modules `pub(crate)` lets
// these become `use` items without the `duplicate_mod` exceptions.
#[allow(clippy::duplicate_mod)]
#[path = "live_adapters/eda_thermal.rs"]
mod eda_thermal;
#[allow(clippy::duplicate_mod)]
#[path = "live_adapters/geo_terrain.rs"]
mod geo_terrain;
#[allow(clippy::duplicate_mod)]
#[path = "live_adapters/level_bundle.rs"]
mod level_bundle;

use eda_thermal::{ComponentThermalInput, EdaThermalAdapterConfig, eda_thermal_spec_from_document};
use level_bundle::{LevelBundleOptions, adapt_level_to_bundle};

/// Script verbs handled by [`DesktopStudioApp::live_command`].
pub(crate) const LIVE_VERBS: &[&str] = &["eda_live_thermal", "geo_live_terrain", "dcc_live_bundle"];

/// Attempts at an unused staging folder name.
const MAX_STAGING_ATTEMPTS: usize = 64;

type BridgeCall = Box<dyn FnOnce(&Path, &mut AssetDb) -> Result<LiveOutput, String> + Send>;

/// A bridge run on validated input that no longer borrows the live document.
struct LiveRun {
    /// Folder under `<project stem>_artifacts/live/`, one per bridge.
    area: &'static str,
    /// Checked by [`run_name`].
    name: String,
    /// Writes its files below the given folder and publishes into the database.
    bridge: BridgeCall,
}

/// What a bridge produced.
struct LiveOutput {
    /// Asset URI and staged path of every file to keep.
    files: Vec<(String, PathBuf)>,
    /// `key=value` pairs joined by `;` for the script output.
    reply: String,
    status: String,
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

fn prepare_eda_thermal(
    app: &DesktopStudioApp,
    name: &str,
    loads: &[&str],
) -> Result<LiveRun, String> {
    let name = run_name(name)?;
    let board = app
        .eda_board_doc()
        .ok_or("no board document is open (use eda_doc_open or eda_doc_new_reference)")?;
    let mut config = EdaThermalAdapterConfig::for_board_size(board.width_mm, board.height_mm);
    config.name_override = Some(name.clone());
    for load in loads {
        add_board_load(&mut config, load)?;
    }
    let spec = eda_thermal_spec_from_document(board, &config).map_err(|e| e.to_string())?;
    Ok(LiveRun {
        area: "eda",
        name,
        bridge: Box::new(move |dir, db| run_eda_thermal(&spec, dir, db)),
    })
}

/// Adds `refdes=watts:height_mm`, `refdes=watts:height_mm:width_mm:depth_mm` or
/// `@net=amps`.
fn add_board_load(config: &mut EdaThermalAdapterConfig, load: &str) -> Result<(), String> {
    let bad = || {
        format!(
            "bad load '{load}' (expected refdes=watts:height_mm[:width_mm:depth_mm] or @net=amps)"
        )
    };
    let (target, values) = load.rsplit_once('=').ok_or_else(bad)?;
    let known = if let Some(net) = target.strip_prefix('@') {
        let amps = parse_f64(values, "current")?;
        config.net_currents_a.insert(net.to_owned(), amps).is_some()
    } else {
        let values = values
            .split(':')
            .map(|value| parse_f64(value, "component load"))
            .collect::<Result<Vec<_>, _>>()?;
        let input = match values[..] {
            [watts, height] => ComponentThermalInput::new(watts, height),
            [watts, height, width, depth] => {
                ComponentThermalInput::with_body_size(watts, height, width, depth)
            }
            _ => return Err(bad()),
        };
        config
            .component_loads
            .insert(target.to_owned(), input)
            .is_some()
    };
    if known {
        return Err(format!("'{target}' is given twice"));
    }
    Ok(())
}

fn run_eda_thermal(
    spec: &EdaThermalBridgeSpec,
    dir: &Path,
    db: &mut AssetDb,
) -> Result<LiveOutput, String> {
    let out = eda_cad_thermal_bridge::run_eda_cad_thermal_bridge(spec, dir, db)
        .map_err(|e| e.to_string())?;
    let uri = |role: &str| out.artifact(role).map_or("", |a| a.uri.as_str());
    Ok(LiveOutput {
        reply: format!(
            "manifest={};heatmap={};passed={};max_c={:.3};power_w={:.3}",
            uri("manifest"),
            uri("heatmap"),
            out.passed,
            out.thermal.max_c,
            out.thermal.total_power_w
        ),
        status: format!(
            "Live EDA thermal {}: max {:.1} C, {}",
            out.name,
            out.thermal.max_c,
            if out.passed { "pass" } else { "fail" }
        ),
        files: out
            .artifacts
            .into_iter()
            .map(|artifact| (artifact.uri, artifact.path))
            .collect(),
    })
}

fn prepare_geo_terrain(name: &str, dem: &str) -> Result<LiveRun, String> {
    let name = run_name(name)?;
    let mut terrain =
        geo_terrain::terrain_from_geotiff_path(Path::new(dem)).map_err(|e| e.to_string())?;
    terrain.asset_name.clone_from(&name);
    let spec = geo_terrain::geo_terrain_spec!(geo_terrain_bridge, terrain);
    Ok(LiveRun {
        area: "geo",
        name,
        bridge: Box::new(move |dir, db| run_geo_terrain(&spec, dir, db)),
    })
}

fn run_geo_terrain(
    spec: &GeoTerrainSpec,
    dir: &Path,
    db: &mut AssetDb,
) -> Result<LiveOutput, String> {
    let out =
        geo_terrain_bridge::run_geo_terrain_bridge(spec, dir, db).map_err(|e| e.to_string())?;
    let files = out.artifacts;
    Ok(LiveOutput {
        reply: format!(
            "mesh={};metadata={};cells={}x{};triangles={};relief_m={:.3}",
            files.mesh_uri,
            files.metadata_uri,
            out.ncols,
            out.nrows,
            out.mesh.triangle_count,
            out.elevation_stats.relief_m
        ),
        status: format!(
            "Live terrain {}: {}x{} cells, {:.1} m relief",
            out.asset_name, out.ncols, out.nrows, out.elevation_stats.relief_m
        ),
        files: vec![
            (files.mesh_uri, files.mesh_path),
            (files.png_uri, files.png_path),
            (files.csv_uri, files.csv_path),
            (files.metadata_uri, files.metadata_path),
        ],
    })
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
        bridge: Box::new(move |dir, db| run_level_bundle(&spec, dir, db)),
    })
}

fn run_level_bundle(
    spec: &GameBundleSpec,
    dir: &Path,
    db: &mut AssetDb,
) -> Result<LiveOutput, String> {
    let out =
        game_bundle_bridge::run_game_bundle_bridge(spec, dir, db).map_err(|e| e.to_string())?;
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

/// Where a run's files go.
struct Destination {
    /// The project's folder. Index paths are relative to it.
    root: PathBuf,
    /// `<project stem>_artifacts/live/<area>/<name>`, with forward slashes.
    dir: String,
}

impl Destination {
    fn new(project: &Path, area: &str, name: &str) -> Result<Self, String> {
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
}

/// A run's staging folder and every change it makes under the project folder.
/// Dropping it undoes those changes unless [`Self::keep`] was called.
struct StagedOutput {
    destination: Destination,
    staging: PathBuf,
    /// Folders this run created, outermost first.
    created: Vec<PathBuf>,
    /// Published files and where the file each one replaced is held.
    published: Vec<(PathBuf, Option<PathBuf>)>,
    kept: bool,
}

impl StagedOutput {
    fn create(destination: Destination) -> Result<Self, String> {
        let mut output = Self {
            staging: PathBuf::new(),
            destination,
            created: Vec::new(),
            published: Vec::new(),
            kept: false,
        };
        let (parent, name) = output
            .destination
            .dir
            .rsplit_once('/')
            .map(|(parent, name)| (parent.to_owned(), name.to_owned()))
            .ok_or("bad output folder")?;
        let parent = output.create_dirs(&parent)?;
        output.staging = create_staging_dir(&parent, &name)?;
        for folder in [output.bridge_dir(), output.replaced_dir()] {
            fs::create_dir(&folder).map_err(|e| io_error(&folder, &e))?;
        }
        Ok(output)
    }

    /// Folder the bridge writes into.
    fn bridge_dir(&self) -> PathBuf {
        self.staging.join("bridge")
    }

    /// Folder that holds replaced files until the run is kept.
    fn replaced_dir(&self) -> PathBuf {
        self.staging.join("replaced")
    }

    /// Creates the missing folders of `relative` below the project folder.
    /// Refuses links, so output never leaves the project.
    fn create_dirs(&mut self, relative: &str) -> Result<PathBuf, String> {
        let mut dir = self.destination.root.clone();
        for segment in relative.split('/') {
            dir.push(segment);
            match fs::symlink_metadata(&dir) {
                Ok(meta) if meta.is_dir() => {}
                Ok(_) => return Err(format!("{} is not a real folder", dir.display())),
                Err(e) if e.kind() == ErrorKind::NotFound => {
                    fs::create_dir(&dir).map_err(|e| io_error(&dir, &e))?;
                    self.created.push(dir.clone());
                }
                Err(e) => return Err(io_error(&dir, &e)),
            }
        }
        Ok(dir)
    }

    /// Moves the staged files into place and records them in `index`.
    fn publish(
        &mut self,
        files: &[(String, PathBuf)],
        index: &mut ArtifactIndex,
    ) -> Result<(), String> {
        let relative_dir = self.destination.dir.clone();
        let dir = self.create_dirs(&relative_dir)?;
        for (uri, staged) in files {
            let file_name = staged
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or_else(|| format!("bad artifact path {}", staged.display()))?;
            let target = dir.join(file_name);
            let replaced = match fs::symlink_metadata(&target) {
                Ok(meta) if meta.is_file() => {
                    let held = self.replaced_dir().join(file_name);
                    fs::rename(&target, &held).map_err(|e| io_error(&target, &e))?;
                    Some(held)
                }
                Ok(_) => return Err(format!("{} is not a regular file", target.display())),
                Err(e) if e.kind() == ErrorKind::NotFound => None,
                Err(e) => return Err(io_error(&target, &e)),
            };
            // Noted before the move, so that a failed move restores the old file.
            self.published.push((target.clone(), replaced));
            fs::rename(staged, &target).map_err(|e| io_error(&target, &e))?;
            index.insert_file(
                &self.destination.root,
                uri,
                &format!("{relative_dir}/{file_name}"),
            )?;
        }
        Ok(())
    }

    /// Makes the published files permanent.
    fn keep(mut self) {
        self.kept = true;
    }
}

impl Drop for StagedOutput {
    fn drop(&mut self) {
        if !self.kept {
            for (target, replaced) in self.published.drain(..).rev() {
                let _ = fs::remove_file(&target);
                if let Some(held) = replaced {
                    let _ = fs::rename(held, &target);
                }
            }
        }
        if !self.staging.as_os_str().is_empty() {
            let _ = fs::remove_dir_all(&self.staging);
        }
        if !self.kept {
            // Fails, as it should, on a folder that something else now uses.
            for dir in self.created.iter().rev() {
                let _ = fs::remove_dir(dir);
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
        self.run_live(run)
    }

    fn prepare_live(&self, tokens: &[&str]) -> Result<LiveRun, String> {
        match tokens {
            ["eda_live_thermal", name, loads @ ..] if !loads.is_empty() => {
                prepare_eda_thermal(self, name, loads)
            }
            ["geo_live_terrain", name, dem] => prepare_geo_terrain(name, dem),
            ["dcc_live_bundle", name, rest @ ..] if rest.len() <= 1 => {
                prepare_level_bundle(self, name, rest.first())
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

    /// Runs a prepared bridge as a background job and waits for it, because the
    /// next script line may use the result. The files, the artifact index and
    /// the project's `AssetDb` change together or not at all.
    fn run_live(&mut self, run: LiveRun) -> Result<String, String> {
        let project = self
            .project_path()
            .ok_or("save the project first (project_save_as <path>)")?;
        let destination = Destination::new(&project, run.area, &run.name)?;
        let dir = destination.dir.clone();
        let mut index = self.artifact_index()?;
        let mut output = StagedOutput::create(destination)?;

        let bridge = run.bridge;
        let bridge_dir = output.bridge_dir();
        let label = format!("live-{}-{}", run.area, run.name);
        let job = BridgeJob::spawn(&mut self.bg_pool, label, move |db| bridge(&bridge_dir, db))
            .map_err(|e| e.to_string())?;
        let mut db = self.workspace.context.doc.db.clone();
        let done = job
            .wait_and_commit(&mut db)
            .map_err(|e| e.to_string())?
            .output;

        output.publish(&done.files, &mut index)?;
        self.set_artifact_index(index)?;
        output.keep();
        self.workspace.context.doc.db = db;
        self.mode_status = done.status;
        Ok(format!(
            "{};files={};dir={}",
            done.reply,
            done.files.len(),
            clean(&dir)
        ))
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
