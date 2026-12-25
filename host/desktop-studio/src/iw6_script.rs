//! IW6 `--script` user-action verbs: each bridge verb runs an IW6 studio
//! bridge into the project's asset DB (`app.workspace.context.doc.db`) and
//! writes its files under the project's artifact folder, and the workflow
//! verbs run, diff and inspect `forge.workflow.v1` manifests with step caching.
//!
//! | verb | bridge |
//! |---|---|
//! | `audio_game_cues <name> [target_lufs]` | [`audio_game_bridge::run_audio_game_bridge`] |
//! | `geo_terrain <name> [cells]` | [`geo_terrain_bridge::run_geo_terrain_bridge`] |
//! | `eda_thermal <name> [u1_power_w]` | [`eda_cad_thermal_bridge::run_eda_cad_thermal_bridge`] |
//! | `dcc_game_bundle <name> [ticks]` | [`game_bundle_bridge::run_game_bundle_bridge`] |
//! | `texture_pbr_bake <name> [size]` | [`pbr_texture_bridge::run_pbr_texture_bridge`] |
//! | `cad_assembly_bom <name> [shaft_length_mm]` | [`cad_assembly_bom_bridge::run_cad_assembly_bom_bridge`] |
//! | `sim_control_study <name> <kp> <ki> <kd>` | [`control_sim_bridge::run_control_sim_bridge`] |
//! | `dev_asset_lineage <name>` | [`asset_lineage_bridge::build_lineage_report`] |
//! | `dev_asset_bundle_export <bundle_id> [artifact...]` | [`asset_lineage_bridge::export_portable_bundle`] |
//! | `dev_asset_bundle_import <bundle_id>` | [`asset_lineage_bridge::verify_and_import_bundle`] |
//! | `workflow_run_cached <manifest.json> <journal.json>` | `agent_api::workflow_runner` |
//! | `workflow_diff <before.json> <after.json>` | `agent_api::workflow_runner::diff_workflow_runs` |
//! | `workflow_diff <name> <before.json> <after.json>` | graded diff file, see [`crate::iw8_script`] |
//! | `workflow_inspect <manifest.json>` | `agent_model::workflow_mcp` |
//!
//! Every verb name sits in its studio's namespace under the strict
//! `workflow_mcp` verb policy, so a manifest can chain them.
//!
//! Files go to `<project folder>/<project stem>_artifacts/<area>/`, or to the
//! scratch folder's `iw6_artifacts/` when no project is open. Replies are
//! `key=value` pairs joined by `;` (no commas), so they read back from the
//! `queries=[...]` summary line.

use std::collections::BTreeMap;
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use agent_api::workflow_manifest::{WorkflowManifest, WorkflowStep};
use agent_api::workflow_runner::{
    MAX_RUN_JOURNAL_BYTES, RunOutcome, StepExecutionOutput, StepStatus, WorkflowRunJournal,
    WorkflowRunner, diff_workflow_runs,
};
use agent_model::workflow_mcp::WorkflowPlanInspector;
use asset_db::sha256_hex;
use eda_pcb::Layer;

use crate::asset_lineage_bridge::{self, BundleExportSpec};
use crate::audio_game_bridge::{self, AudioGameBridgeSpec};
use crate::bridge_support::{self, PublishFailure};
use crate::cad_assembly_bom_bridge::{self, CadAssemblyBridgeSpec};
use crate::control_sim_bridge::{
    self, ComplianceSpec, ControlMode, ControlSimBridgeSpec, FrequencyGridSpec,
    TransferFunctionSpec,
};
use crate::eda_cad_thermal_bridge::{
    self, ComponentSpec, EdaThermalBridgeSpec, EnclosureSpec, KeepoutSpec, MountingHoleSpec,
    NetSpec, PadSpec, ThermalSpec, TraceSpec,
};
use crate::game_bundle_bridge::{self, GameBundleSpec, LEVEL_FILE};
use crate::geo_terrain_bridge::{self, GeoTerrainSpec};
use crate::pbr_texture_bridge::{self, PbrTextureBridgeSpec};
use crate::{DesktopStudioApp, studio_shell};

/// Script verbs handled by [`DesktopStudioApp::iw6_bridge_command`].
pub(crate) const IW6_BRIDGE_VERBS: &[&str] = &[
    "audio_game_cues",
    "geo_terrain",
    "eda_thermal",
    "dcc_game_bundle",
    "texture_pbr_bake",
    "cad_assembly_bom",
    "sim_control_study",
    "dev_asset_lineage",
    "dev_asset_bundle_export",
    "dev_asset_bundle_import",
];

/// Verb that runs a manifest with a resumable step-cache journal.
pub(crate) const WORKFLOW_RUN_CACHED_VERB: &str = "workflow_run_cached";
/// Verb that diffs two run journals.
pub(crate) const WORKFLOW_DIFF_VERB: &str = "workflow_diff";
/// Verb that validates a manifest and reports its execution plan.
pub(crate) const WORKFLOW_INSPECT_VERB: &str = "workflow_inspect";

/// Verbs handled by [`DesktopStudioApp::iw6_workflow_command`].
pub(crate) const IW6_WORKFLOW_VERBS: &[&str] = &[
    WORKFLOW_RUN_CACHED_VERB,
    WORKFLOW_DIFF_VERB,
    WORKFLOW_INSPECT_VERB,
];

/// Workflow-level verbs (`workflow_*`) may not run as a workflow step.
pub(crate) fn is_workflow_verb(verb: &str) -> bool {
    verb.starts_with("workflow_") || verb == "run_workflow"
}

/// Largest accepted name or bundle id, matching the bridges' own limit.
const MAX_NAME_LEN: usize = 64;

/// Default terrain grid edge for `geo_terrain`.
const DEFAULT_TERRAIN_CELLS: usize = 33;

/// `[A-Za-z0-9_-]{1,64}`: safe as one path segment and inside a URI.
pub(crate) fn safe_name<'a>(name: &'a str, what: &str) -> Result<&'a str, String> {
    let ok = !name.is_empty()
        && name.len() <= MAX_NAME_LEN
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if ok {
        Ok(name)
    } else {
        Err(format!(
            "bad {what} '{name}' (expected 1..={MAX_NAME_LEN} of [A-Za-z0-9_-])"
        ))
    }
}

pub(crate) fn parse_f64(value: &str, what: &str) -> Result<f64, String> {
    value
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
        .ok_or_else(|| format!("bad {what} '{value}'"))
}

pub(crate) fn parse_count(
    value: Option<&&str>,
    what: &str,
    default: usize,
) -> Result<usize, String> {
    match value {
        None => Ok(default),
        Some(raw) => raw
            .parse::<usize>()
            .map_err(|_| format!("bad {what} '{raw}'")),
    }
}

/// Keeps a value readable from the `queries=[k=v,...]` line.
pub(crate) fn clean(text: &str) -> String {
    text.replace([',', ';'], "_")
}

/// Creates `dir` (and parents) and refuses it when it is a symlink or not a
/// directory.
pub(crate) fn ensure_real_dir(dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| format!("failed to create {}: {e}", dir.display()))?;
    let meta =
        fs::symlink_metadata(dir).map_err(|e| format!("failed to stat {}: {e}", dir.display()))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(format!("{} is not a real directory", dir.display()));
    }
    Ok(())
}

/// Scripts may name an existing directory with `..`. Resolve that spelling before
/// entering the bridge helpers, without canonicalizing away a linked ancestor.
fn publication_dir(dir: &Path) -> Result<PathBuf, String> {
    use std::path::Component;
    if !dir.components().any(|c| c == Component::ParentDir) {
        return Ok(dir.to_owned());
    }
    let mut prefix = PathBuf::new();
    for part in dir.components() {
        prefix.push(part);
        if matches!(part, Component::Normal(_)) {
            let meta = fs::symlink_metadata(&prefix)
                .map_err(|e| format!("failed to stat {}: {e}", prefix.display()))?;
            if !meta.is_dir() || meta.file_type().is_symlink() {
                return Err(format!("{} is not a real directory", prefix.display()));
            }
        }
    }
    foundation::path::canonicalize(dir).map_err(|e| format!("failed to resolve {}: {e}", dir.display()))
}

/// Keep the single-file API and refuse non-regular destinations. The bridge writes
/// and syncs an exclusively created sibling before renaming it over the old file.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Ok(meta) = fs::symlink_metadata(path)
        && (meta.file_type().is_symlink() || !meta.is_file())
    {
        return Err(format!("refusing to overwrite {}", path.display()));
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("bad output path {}", path.display()))?;
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let dir = publication_dir(parent)?;
    let dest = if dir == parent {
        path.to_owned()
    } else {
        dir.join(name)
    };
    bridge_support::atomic_write(&dest, bytes)
        .map_err(|e| format!("failed to write {}: {e}", path.display()))
}

#[cfg(test)]
type BeforeInstall = fn(&Path, usize, &Path);

#[cfg(test)]
thread_local! {
    // Tests change real directory entries between backup and rename.
    static BEFORE_INSTALL: std::cell::Cell<Option<BeforeInstall>> = const {
        std::cell::Cell::new(None)
    };
}

/// Publish one set of sibling report or catalog files. The reply suffix is empty on
/// ordinary success. A cleanup warning describes committed files and must not trigger
/// an execution retry. No workflow step is replayed or reverted here.
pub(crate) fn publish_workflow_files(
    dir: &Path,
    files: &[(String, String)],
) -> Result<String, String> {
    // The bridge requires callers in this process to serialize swaps to the same directory.
    static PUBLISH: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = PUBLISH
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let dir = publication_dir(dir)?;
    // Keep the single-report sandbox's canonical containment check, including on
    // platforms with directory redirections distinct from ordinary symlinks.
    let root = dir
        .parent()
        .ok_or_else(|| format!("missing output root for {}", dir.display()))?;
    let canonical = |p: &Path| {
        foundation::path::canonicalize(p).map_err(|e| format!("failed to resolve {}: {e}", p.display()))
    };
    if !canonical(&dir)?.starts_with(canonical(root)?) {
        return Err(format!("{} escapes the artifact folder", dir.display()));
    }
    let publish = || bridge_support::publish_staged_dir_with_commit(&dir, files, |_| {});
    #[cfg(not(test))]
    let outcome = publish();
    #[cfg(test)]
    let outcome = if let Some(change) = BEFORE_INSTALL.take() {
        let mut payload = PathBuf::new();
        bridge_support::publish_with_commit_hook(
            &dir,
            files,
            |step| {
                use bridge_support::PublishStep;
                match step {
                    PublishStep::CreateStagingDir(stage) => payload = stage.join("payload"),
                    PublishStep::SwapTarget { index, rel_path } => {
                        change(&dir, index, &payload.join(rel_path))
                    }
                    _ => {}
                }
                Ok(())
            },
            |_| {},
        )
    } else {
        publish()
    };

    match outcome {
        Ok(done) => Ok(done.cleanup_warning.map_or_else(String::new, |warning| {
            format!(";cleanup_warning={}", clean(&warning.to_string()))
        })),
        Err(PublishFailure::Rejected(error)) => Err(error.to_string()),
        Err(PublishFailure::Restored(error)) => Err(format!("previous files restored: {error}")),
        Err(PublishFailure::Retained { error, .. }) => {
            Err(format!("publication needs manual inspection: {error}"))
        }
    }
}

/// Reads a run journal from a regular, non-symlink file within the size cap.
pub(crate) fn read_journal(path: &Path) -> Result<WorkflowRunJournal, String> {
    let shown = path.display();
    let meta = fs::symlink_metadata(path).map_err(|e| format!("journal {shown}: {e}"))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(format!("journal {shown} is not a regular file"));
    }
    let limit = MAX_RUN_JOURNAL_BYTES as u64;
    let mut text = String::new();
    fs::File::open(path)
        .map_err(|e| format!("journal {shown}: {e}"))?
        .take(limit + 1)
        .read_to_string(&mut text)
        .map_err(|e| format!("journal {shown}: {e}"))?;
    if text.len() as u64 > limit {
        return Err(format!("journal {shown} exceeds {limit} bytes"));
    }
    WorkflowRunJournal::from_json_str(&text).map_err(|e| format!("journal {shown}: {e}"))
}

/// `cad://a/b` -> `cad/a/b`: a journal artifact path for an asset URI.
fn artifact_path_for_uri(uri: &str) -> String {
    uri.replacen("://", "/", 1)
}

fn pad(pin: &str, x: f64, y: f64) -> PadSpec {
    PadSpec {
        pin: pin.to_owned(),
        rel_x_mm: x,
        rel_y_mm: y,
        width_mm: 1.6,
        height_mm: 1.6,
        drill_mm: None,
        layers: None,
        shape: None,
    }
}

fn component(
    refdes: &str,
    at: [f64; 2],
    body: [f64; 3],
    power_w: f64,
    pads: Vec<PadSpec>,
) -> ComponentSpec {
    ComponentSpec {
        refdes: refdes.to_owned(),
        x_mm: at[0],
        y_mm: at[1],
        rotation_deg: 0.0,
        side: Layer::TopCopper,
        body_width_mm: body[0],
        body_depth_mm: body[1],
        height_mm: body[2],
        power_w,
        pads,
    }
}

fn net(name: &str, pins: &[(&str, &str)], current_a: f64) -> NetSpec {
    NetSpec {
        name: name.to_owned(),
        pins: pins
            .iter()
            .map(|(r, p)| ((*r).to_owned(), (*p).to_owned()))
            .collect(),
        current_a,
    }
}

fn trace(net: &str, points: &[[f64; 2]]) -> TraceSpec {
    TraceSpec {
        net: net.to_owned(),
        layer: Layer::TopCopper,
        points_mm: points.to_vec(),
        width_mm: 1.0,
    }
}

/// An 80 x 60 mm two-layer power board: connector J1, regulator U1 (with
/// `u1_power_w` of dissipation) and load resistor R1, four corner mounting
/// holes and an antenna keepout, in a vented enclosure.
fn reference_power_board(name: &str, u1_power_w: f64) -> EdaThermalBridgeSpec {
    EdaThermalBridgeSpec {
        name: name.to_owned(),
        board_width_mm: 80.0,
        board_height_mm: 60.0,
        board_thickness_mm: 1.6,
        copper_oz: 1.0,
        clearance_mm: 0.2,
        min_trace_width_mm: 0.25,
        design_rules: None,
        mounting_holes: [[5.0, 5.0], [75.0, 5.0], [5.0, 55.0], [75.0, 55.0]]
            .iter()
            .map(|p| MountingHoleSpec {
                x_mm: p[0],
                y_mm: p[1],
                drill_mm: 3.2,
            })
            .collect(),
        keepouts: vec![KeepoutSpec {
            min_x_mm: 50.0,
            min_y_mm: 8.0,
            max_x_mm: 68.0,
            max_y_mm: 20.0,
            layer: None,
        }],
        components: vec![
            component(
                "J1",
                [8.0, 30.0],
                [5.0, 12.0, 8.0],
                0.05,
                vec![pad("1", 0.0, -4.0), pad("2", 0.0, 0.0), pad("3", 0.0, 4.0)],
            ),
            component(
                "U1",
                [40.0, 30.0],
                [10.0, 10.0, 3.0],
                u1_power_w,
                vec![
                    pad("IN", -6.0, -3.0),
                    pad("GND", -6.0, 3.0),
                    pad("OUT", 6.0, 0.0),
                ],
            ),
            component(
                "R1",
                [64.0, 30.0],
                [6.0, 3.0, 1.0],
                0.125,
                vec![pad("1", -3.5, 0.0), pad("2", 3.5, 0.0)],
            ),
        ],
        nets: vec![
            net("VIN", &[("J1", "1"), ("U1", "IN")], 1.5),
            net("GND", &[("J1", "2"), ("U1", "GND")], 1.5),
            net("VOUT", &[("U1", "OUT"), ("R1", "1")], 1.0),
            net("RET", &[("R1", "2"), ("J1", "3")], 1.0),
        ],
        traces: vec![
            trace("VIN", &[[8.0, 26.0], [34.0, 27.0]]),
            trace("GND", &[[8.0, 30.0], [30.0, 30.0], [34.0, 33.0]]),
            trace("VOUT", &[[46.0, 30.0], [60.5, 30.0]]),
            trace(
                "RET",
                &[
                    [67.5, 30.0],
                    [70.0, 30.0],
                    [70.0, 50.0],
                    [8.0, 50.0],
                    [8.0, 34.0],
                ],
            ),
        ],
        vias: Vec::new(),
        enclosure: EnclosureSpec {
            wall_clearance_mm: 2.0,
            top_clearance_mm: 10.0,
            bottom_clearance_mm: 5.0,
            standoff_clearance_mm: 2.5,
        },
        thermal: ThermalSpec {
            ambient_c: 25.0,
            convection_w_m2k: 15.0,
            board_conductivity_w_mk: 0.8,
            mount_conductance_w_k: 0.5,
            max_component_temp_c: 105.0,
            max_trace_rise_c: 20.0,
            grid_nx: 80,
            grid_ny: 60,
        },
    }
}

/// Closed-loop PID around the critically damped plant `1 / (s + 1)^2`.
fn pid_study(name: &str, kp: f64, ki: f64, kd: f64) -> ControlSimBridgeSpec {
    ControlSimBridgeSpec {
        study_name: name.to_owned(),
        plant: TransferFunctionSpec::new(vec![1.0], vec![1.0, 2.0, 1.0]),
        feedback: None,
        mode: ControlMode::closed_loop_pid(kp, ki, kd),
        dt: 0.02,
        duration_s: 12.0,
        bode_grid: FrequencyGridSpec::default(),
        compliance: ComplianceSpec::default(),
    }
}

impl DesktopStudioApp {
    /// Folder that IW6 verbs write into: `<project stem>_artifacts` beside the
    /// open project, or `iw6_artifacts` in the scratch folder.
    fn iw6_output_root(&self) -> Result<PathBuf, String> {
        let root = match self.project_path() {
            Some(project) => {
                let stem = project
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .ok_or_else(|| format!("bad project path {}", project.display()))?;
                project
                    .parent()
                    .unwrap_or_else(|| Path::new("."))
                    .join(format!("{stem}_artifacts"))
            }
            None => crate::modes_ui::resolve_scratch_file("iw6_artifacts"),
        };
        ensure_real_dir(&root)?;
        Ok(root)
    }

    /// `<output root>/<area>`, created and checked.
    fn iw6_output_dir(&self, area: &str) -> Result<PathBuf, String> {
        let dir = self.iw6_output_root()?.join(area);
        ensure_real_dir(&dir)?;
        Ok(dir)
    }

    /// Folder that relative workflow paths resolve against: the project's
    /// folder, or the working directory without a project.
    fn iw6_workflow_root(&self) -> PathBuf {
        self.project_path()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| PathBuf::from("."))
    }

    /// Runs one IW6 bridge verb into the project asset DB and returns its
    /// `key=value;...` summary.
    pub(crate) fn iw6_bridge_command(&mut self, tokens: &[&str]) -> Result<String, String> {
        match tokens {
            ["audio_game_cues", name, rest @ ..] if rest.len() <= 1 => {
                let mut spec = AudioGameBridgeSpec::demo(safe_name(name, "name")?);
                if let Some(lufs) = rest.first() {
                    spec.target_lufs = Some(parse_f64(lufs, "target_lufs")?);
                }
                let out_dir = self.iw6_output_dir("audio")?;
                let db = &mut self.workspace.context.doc.db;
                let out = audio_game_bridge::run_audio_game_bridge(&spec, &out_dir, db)
                    .map_err(|e| e.to_string())?;
                let lufs = out.master.loudness.integrated_lufs;
                self.mode_status = format!(
                    "Audio -> Game {}: {} stems, {lufs:.2} LUFS",
                    out.name,
                    out.stems.len()
                );
                Ok(format!(
                    "master={};cue_sheet={};stems={};lufs={lufs:.3};true_peak_dbtp={:.3};master_sha256={}",
                    out.master.uri,
                    out.cue_sheet.uri,
                    out.stems.len(),
                    out.master.loudness.true_peak_dbtp,
                    out.master.sha256
                ))
            }
            ["audio_game_cues", ..] => Err("usage: audio_game_cues <name> [target_lufs]".into()),
            ["geo_terrain", name, rest @ ..] if rest.len() <= 1 => {
                let cells = parse_count(rest.first(), "cells", DEFAULT_TERRAIN_CELLS)?;
                let spec =
                    GeoTerrainSpec::procedural_alpine(safe_name(name, "name")?, cells, cells);
                let out_dir = self.iw6_output_dir("geo")?;
                let db = &mut self.workspace.context.doc.db;
                let out = geo_terrain_bridge::run_geo_terrain_bridge(&spec, &out_dir, db)
                    .map_err(|e| e.to_string())?;
                self.mode_status = format!(
                    "Geo terrain {}: {} triangles, {:.1} m relief",
                    out.asset_name, out.mesh.triangle_count, out.elevation_stats.relief_m
                );
                Ok(format!(
                    "mesh={};relief={};profile={};metadata={};triangles={};manifold={};relief_m={:.3};mesh_sha256={}",
                    out.artifacts.mesh_uri,
                    out.artifacts.png_uri,
                    out.artifacts.csv_uri,
                    out.artifacts.metadata_uri,
                    out.mesh.triangle_count,
                    out.mesh.is_manifold,
                    out.elevation_stats.relief_m,
                    out.artifacts.mesh_sha256
                ))
            }
            ["geo_terrain", ..] => Err("usage: geo_terrain <name> [cells]".into()),
            ["eda_thermal", name, rest @ ..] if rest.len() <= 1 => {
                let power = match rest.first() {
                    Some(p) => parse_f64(p, "u1_power_w")?,
                    None => 0.5,
                };
                let spec = reference_power_board(safe_name(name, "name")?, power);
                let out_dir = self.iw6_output_dir("eda")?;
                let db = &mut self.workspace.context.doc.db;
                let out = eda_cad_thermal_bridge::run_eda_cad_thermal_bridge(&spec, &out_dir, db)
                    .map_err(|e| e.to_string())?;
                let manifest = out
                    .artifact("manifest")
                    .map_or_else(String::new, |a| a.uri.clone());
                let heatmap = out
                    .artifact("heatmap")
                    .map_or_else(String::new, |a| a.uri.clone());
                self.mode_status = format!(
                    "EDA thermal {}: max {:.1} C, {}",
                    out.name,
                    out.thermal.max_c,
                    if out.passed { "pass" } else { "fail" }
                );
                Ok(format!(
                    "manifest={manifest};heatmap={heatmap};artifacts={};passed={};max_c={:.3};power_w={:.3}",
                    out.artifacts.len(),
                    out.passed,
                    out.thermal.max_c,
                    out.thermal.total_power_w
                ))
            }
            ["eda_thermal", ..] => Err("usage: eda_thermal <name> [u1_power_w]".into()),
            ["dcc_game_bundle", name, rest @ ..] if rest.len() <= 1 => {
                let mut spec = GameBundleSpec::default_arena(safe_name(name, "name")?);
                spec.sim_ticks = parse_count(rest.first(), "ticks", spec.sim_ticks)?;
                let out_dir = self.iw6_output_dir("game")?;
                // A reopened bundle can itself supply the open level.
                let level = out_dir.join(&spec.bundle_name).join(LEVEL_FILE);
                self.open_level_source().check_outputs([level.as_path()])?;
                let db = &mut self.workspace.context.doc.db;
                let out = game_bundle_bridge::run_game_bundle_bridge(&spec, &out_dir, db)
                    .map_err(|e| e.to_string())?;
                self.mode_status = format!(
                    "Game bundle {}: {} entities, replay {}",
                    out.bundle_name,
                    out.entities.len(),
                    if out.bit_exact_replay {
                        "bit-exact"
                    } else {
                        "diverged"
                    }
                );
                Ok(format!(
                    "manifest={};level={};runtime={};entities={};ticks={};bit_exact={};delta_verified={};checksum={:016x}",
                    out.manifest_uri,
                    out.level_uri,
                    out.runtime_uri,
                    out.entities.len(),
                    spec.sim_ticks,
                    out.bit_exact_replay,
                    out.full_delta_verified,
                    out.run_a_checksum
                ))
            }
            ["dcc_game_bundle", ..] => Err("usage: dcc_game_bundle <name> [ticks]".into()),
            ["texture_pbr_bake", name, rest @ ..] if rest.len() <= 1 => {
                let defaults = PbrTextureBridgeSpec::default();
                let size = parse_count(rest.first(), "size", defaults.width)?;
                let spec = PbrTextureBridgeSpec {
                    material_name: safe_name(name, "name")?.to_owned(),
                    width: size,
                    height: size,
                    ..defaults
                };
                let out_dir = self.iw6_output_dir("texture")?;
                let db = &mut self.workspace.context.doc.db;
                let out = pbr_texture_bridge::run_pbr_texture_bridge(&spec, &out_dir, db)
                    .map_err(|e| e.to_string())?;
                self.mode_status = format!(
                    "PBR bake {}: {} maps at {}x{}",
                    out.material_name,
                    out.maps.len(),
                    out.width,
                    out.height
                );
                Ok(format!(
                    "manifest={};maps={};size={}x{};wear_coverage={:.4};manifest_sha256={}",
                    out.manifest_uri,
                    out.maps.len(),
                    out.width,
                    out.height,
                    out.stats.wear_coverage,
                    out.manifest_sha256
                ))
            }
            ["texture_pbr_bake", ..] => Err("usage: texture_pbr_bake <name> [size]".into()),
            ["cad_assembly_bom", name, rest @ ..] if rest.len() <= 1 => {
                let mut spec = CadAssemblyBridgeSpec {
                    assembly_name: safe_name(name, "name")?.to_owned(),
                    ..CadAssemblyBridgeSpec::default()
                };
                if let Some(len) = rest.first() {
                    spec.shaft_length_mm = parse_f64(len, "shaft_length_mm")?;
                }
                let out_dir = self.iw6_output_dir("cad")?;
                let db = &mut self.workspace.context.doc.db;
                let out = cad_assembly_bom_bridge::run_cad_assembly_bom_bridge(&spec, &out_dir, db)
                    .map_err(|e| e.to_string())?;
                self.mode_status = format!(
                    "Assembly {}: {} parts, {} clashes",
                    out.assembly_name,
                    out.part_count,
                    out.interference.clashes.len()
                );
                Ok(format!(
                    "bom={};drawing={};report={};parts={};mates={};clashes={};interference_free={};gap_mm={:.4}",
                    out.bom_artifact.uri,
                    out.dxf_artifact.uri,
                    out.report_artifact.uri,
                    out.part_count,
                    out.mate_count,
                    out.interference.clashes.len(),
                    out.interference.is_interference_free,
                    spec.nominal_closing_gap_mm()
                ))
            }
            ["cad_assembly_bom", ..] => {
                Err("usage: cad_assembly_bom <name> [shaft_length_mm]".into())
            }
            ["sim_control_study", name, kp, ki, kd] => {
                let spec = pid_study(
                    safe_name(name, "name")?,
                    parse_f64(kp, "kp")?,
                    parse_f64(ki, "ki")?,
                    parse_f64(kd, "kd")?,
                );
                let out_dir = self.iw6_output_dir("control")?;
                let db = &mut self.workspace.context.doc.db;
                let out = control_sim_bridge::run_control_sim_bridge(&spec, &out_dir, db)
                    .map_err(|e| e.to_string())?;
                self.mode_status = format!(
                    "Control study {}: {}, {}",
                    out.study_name,
                    out.stability_status.as_str(),
                    if out.compliance.compliant {
                        "compliant"
                    } else {
                        "non-compliant"
                    }
                );
                Ok(format!(
                    "telemetry={};plot={};csv={};stability={};compliant={};overshoot_pct={:.3};samples={}",
                    out.telemetry_json.uri,
                    out.plot_png.uri,
                    out.csv.uri,
                    out.stability_status.as_str(),
                    out.compliance.compliant,
                    out.step_metrics.percent_overshoot,
                    out.sample_count
                ))
            }
            ["sim_control_study", ..] => {
                Err("usage: sim_control_study <name> <kp> <ki> <kd>".into())
            }
            ["dev_asset_lineage", name] => {
                let name = safe_name(name, "name")?;
                let out_dir = self.iw6_output_dir("lineage")?;
                let db = &self.workspace.context.doc.db;
                let report = asset_lineage_bridge::build_lineage_report(db, None)
                    .map_err(|e| e.to_string())?;
                let json = report.to_pretty_json().map_err(|e| e.to_string())?;
                let json_name = format!("{name}.lineage.json");
                let dot_name = format!("{name}.lineage.dot");
                write_atomic(&out_dir.join(&json_name), json.as_bytes())?;
                write_atomic(&out_dir.join(&dot_name), report.to_dot().as_bytes())?;
                let studios = report
                    .studio_counts
                    .iter()
                    .map(|(studio, n)| format!("{}:{n}", clean(studio)))
                    .collect::<Vec<_>>()
                    .join("|");
                self.mode_status = format!(
                    "Lineage {name}: {} assets, {} edges",
                    report.asset_count, report.edge_count
                );
                Ok(format!(
                    "json=lineage/{json_name};dot=lineage/{dot_name};assets={};edges={};roots={};leaves={};cycle={};studios={studios};graph_sha256={}",
                    report.asset_count,
                    report.edge_count,
                    report.roots.len(),
                    report.leaves.len(),
                    report.has_cycle,
                    report.graph_sha256
                ))
            }
            ["dev_asset_lineage", ..] => Err("usage: dev_asset_lineage <name>".into()),
            ["dev_asset_bundle_export", bundle_id, extra @ ..] => {
                let bundle_id = safe_name(bundle_id, "bundle_id")?;
                let source_root = self.iw6_output_root()?;
                let bundle_dir = self.iw6_output_dir("bundles")?.join(bundle_id);
                let spec = BundleExportSpec {
                    bundle_id: bundle_id.to_owned(),
                    extra_artifacts: extra.iter().map(|s| (*s).to_owned()).collect(),
                    description: Some(format!("IW6 studio bundle {bundle_id}")),
                    ..BundleExportSpec::default()
                };
                // An exported copy of a level can itself be the open level.
                let open_level = self.open_level_source();
                let db = &self.workspace.context.doc.db;
                let manifest = asset_lineage_bridge::export_portable_bundle_checked(
                    db,
                    &source_root,
                    &bundle_dir,
                    &spec,
                    |outputs| open_level.check_outputs(outputs.iter().map(PathBuf::as_path)),
                )
                .map_err(|e| e.to_string())?;
                self.mode_status = format!(
                    "Bundle {bundle_id}: {} assets, {} files",
                    manifest.assets.len(),
                    manifest.artifacts.len()
                );
                Ok(format!(
                    "dir=bundles/{bundle_id};assets={};edges={};artifacts={};store={};manifest_sha256={}",
                    manifest.assets.len(),
                    manifest.dependencies.len(),
                    manifest.artifacts.len(),
                    manifest.has_store_snapshot,
                    manifest.manifest_sha256
                ))
            }
            ["dev_asset_bundle_export"] => {
                Err("usage: dev_asset_bundle_export <bundle_id> [artifact...]".into())
            }
            ["dev_asset_bundle_import", bundle_id] => {
                let bundle_id = safe_name(bundle_id, "bundle_id")?;
                let bundle_dir = self.iw6_output_root()?.join("bundles").join(bundle_id);
                if !fs::symlink_metadata(&bundle_dir).is_ok_and(|m| m.is_dir()) {
                    return Err(format!("no exported bundle 'bundles/{bundle_id}'"));
                }
                let dest_root = self.iw6_output_dir("imported")?.join(bundle_id);
                ensure_real_dir(&dest_root)?;
                let db = &mut self.workspace.context.doc.db;
                let report =
                    asset_lineage_bridge::verify_and_import_bundle(&bundle_dir, &dest_root, db)
                        .map_err(|e| e.to_string())?;
                let store_clean = report.store_audit.as_ref().is_some_and(|a| a.is_clean);
                self.mode_status = format!(
                    "Imported {bundle_id}: {} assets, {} files",
                    report.imported_asset_count, report.imported_artifact_count
                );
                Ok(format!(
                    "dir=imported/{bundle_id};assets={};edges={};artifacts={};bytes={};store_clean={store_clean};manifest_sha256={}",
                    report.imported_asset_count,
                    report.imported_edge_count,
                    report.imported_artifact_count,
                    report.bytes_copied,
                    report.manifest_sha256
                ))
            }
            ["dev_asset_bundle_import", ..] => {
                Err("usage: dev_asset_bundle_import <bundle_id>".into())
            }
            _ => Err(format!("unknown IW6 verb '{}'", tokens.join(" "))),
        }
    }

    /// Runs one IW6 workflow verb.
    pub(crate) fn iw6_workflow_command(
        &mut self,
        tokens: &[&str],
        out: &mut studio_shell::ScriptOutput,
    ) -> Result<String, String> {
        match tokens {
            [WORKFLOW_RUN_CACHED_VERB, manifest, journal] => {
                self.workflow_run_cached(Path::new(manifest), Path::new(journal), out)
            }
            [WORKFLOW_RUN_CACHED_VERB, ..] => {
                Err("usage: workflow_run_cached <manifest.json> <journal.json>".into())
            }
            [WORKFLOW_DIFF_VERB, before, after] => {
                let before = read_journal(Path::new(before))?;
                let after = read_journal(Path::new(after))?;
                let diff = diff_workflow_runs(&before, &after);
                let changed = diff
                    .changed_steps
                    .iter()
                    .map(|s| s.id.as_str())
                    .collect::<Vec<_>>()
                    .join("|");
                let rerun = diff
                    .changed_steps
                    .iter()
                    .filter(|s| s.cache_key_changed)
                    .count();
                self.mode_status = format!(
                    "Workflow diff: {} changed steps, cache hits {:+}",
                    diff.changed_steps.len(),
                    diff.cache_hit_delta()
                );
                Ok(format!(
                    "manifest_changed={};added={};removed={};changed={changed};key_changes={rerun};cache_hits_before={};cache_hits_after={};cache_hit_delta={};empty={}",
                    diff.manifest_changed,
                    diff.added_steps.join("|"),
                    diff.removed_steps.join("|"),
                    diff.cache_hits_before,
                    diff.cache_hits_after,
                    diff.cache_hit_delta(),
                    diff.is_empty()
                ))
            }
            [WORKFLOW_DIFF_VERB, ..] => {
                Err("usage: workflow_diff [name] <before.json> <after.json>".into())
            }
            [WORKFLOW_INSPECT_VERB, manifest] => {
                let root = self.iw6_workflow_root();
                let plan = WorkflowPlanInspector::default()
                    .summarize_file(&root, manifest)
                    .map_err(|e| format!("workflow: {e}"))?;
                let studios = plan
                    .studio_counts
                    .iter()
                    .map(|(studio, n)| format!("{studio}:{n}"))
                    .collect::<Vec<_>>()
                    .join("|");
                self.mode_status = format!(
                    "Workflow plan '{}': {} steps in {} waves",
                    plan.name, plan.step_count, plan.wave_count
                );
                Ok(format!(
                    "name={};steps={};waves={};max_parallelism={};produced={};studios={studios};order={};plan_sha256={};evidence=plan;ran=0",
                    clean(&plan.name),
                    plan.step_count,
                    plan.wave_count,
                    plan.max_parallelism,
                    plan.produced_count,
                    plan.execution_order.join("|"),
                    plan.plan_sha256
                ))
            }
            [WORKFLOW_INSPECT_VERB, ..] => Err("usage: workflow_inspect <manifest.json>".into()),
            _ => Err(format!("unknown workflow verb '{}'", tokens.join(" "))),
        }
    }

    /// Runs `manifest` with a step cache: steps whose cache key matches a
    /// completed step in the journal at `journal_path` are not run again.
    ///
    /// The journal is rewritten after every run, also a failed one, so a
    /// fixed manifest resumes from the steps that already completed. Steps
    /// that call a `workflow_*` verb, or that do not produce every URI they
    /// declare, fail. A failed run is an error after the journal is written.
    fn workflow_run_cached(
        &mut self,
        manifest_path: &Path,
        journal_path: &Path,
        out: &mut studio_shell::ScriptOutput,
    ) -> Result<String, String> {
        let manifest =
            WorkflowManifest::from_path(manifest_path).map_err(|e| format!("workflow: {e}"))?;
        let previous = match fs::symlink_metadata(journal_path) {
            Ok(_) => Some(read_journal(journal_path)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(format!("journal {}: {e}", journal_path.display())),
        };
        if let Some(step) = manifest.steps.iter().find(|s| is_workflow_verb(&s.verb)) {
            return Err(format!(
                "workflow: step '{}' may not nest {}",
                step.id, step.verb
            ));
        }

        let journal = WorkflowRunner::new()
            .execute_with(&manifest, previous.as_ref(), |step| {
                self.workflow_cached_step(step, out)
            })
            .map_err(|e| format!("workflow: {e}"))?;
        let saved = journal
            .to_json()
            .map_err(|e| format!("workflow: {e}"))
            .and_then(|text| write_atomic(journal_path, text.as_bytes()));

        let ran = journal.count(StepStatus::Succeeded);
        let cached = journal.count(StepStatus::Cached);
        let failed = journal.count(StepStatus::Failed);
        let skipped = journal.count(StepStatus::Skipped);
        let evidence = self.cached_evidence(&manifest, &journal);
        let outcome = journal.outcome();
        if outcome != RunOutcome::Succeeded || saved.is_err() {
            let reason = journal
                .steps
                .iter()
                .find(|r| r.status == StepStatus::Failed)
                .map_or_else(
                    || {
                        if outcome == RunOutcome::Succeeded {
                            "completed".to_owned()
                        } else {
                            "steps did not run".to_owned()
                        }
                    },
                    |r| format!("step '{}' failed: {}", r.id, r.summary),
                );
            let mut message = format!(
                "workflow '{}': {reason} ({ran} ran, {cached} cached, {skipped} skipped) {evidence}",
                manifest.name
            );
            if let Err(error) = saved {
                message.push_str(&format!(
                    ". The journal was not saved at {}. Executed steps were not rolled back. {error}",
                    journal_path.display()
                ));
            }
            return Err(message);
        }
        self.mode_status = format!(
            "Workflow '{}': {ran} ran, {cached} journal hits (no files verified on hits)",
            manifest.name
        );
        Ok(format!(
            "name={};steps={};ran={ran};cached={cached};failed={failed};skipped={skipped};manifest_sha256={};{evidence}",
            clean(&manifest.name),
            journal.steps.len(),
            journal.manifest_sha256
        ))
    }

    /// Hits copy summaries and digests. Compare declared URIs with the live DB at the
    /// end of this run, including records that already existed or came from other steps.
    /// These payloads say nothing about files on disk. Journal artifact keys are logical
    /// identifiers, so never open them as paths or replay a cached action here.
    fn cached_evidence(&self, manifest: &WorkflowManifest, journal: &WorkflowRunJournal) -> String {
        let db = &self.workspace.context.doc.db;
        let mut digests = 0;
        let mut uris = 0;
        let mut present = 0;
        let mut matching = 0;
        for step in &manifest.steps {
            let Some(hit) = journal
                .step(&step.id)
                .filter(|r| r.status == StepStatus::Cached)
            else {
                continue;
            };
            digests += hit.artifacts.len();
            uris += step.produces.len();
            for uri in &step.produces {
                if let Some(asset) = db.get_by_uri(uri) {
                    present += 1;
                    if let Some(expected) = hit.artifacts.get(&artifact_path_for_uri(uri))
                        && *expected == sha256_hex(&asset.payload)
                    {
                        matching += 1;
                    }
                }
            }
        }
        format!(
            "cached_digests={digests};cached_uris={uris};cached_db_present={present};cached_db_matches={matching};cached_effects_restored=0;cached_files_verified=0"
        )
    }

    /// Executes one workflow step through the script interpreter and records
    /// every produced asset's payload digest as a journal artifact.
    fn workflow_cached_step(
        &mut self,
        step: &WorkflowStep,
        out: &mut studio_shell::ScriptOutput,
    ) -> Result<StepExecutionOutput, String> {
        if is_workflow_verb(&step.verb) {
            return Err(format!("may not nest {}", step.verb));
        }
        let mut line = step.verb.clone();
        for arg in &step.args {
            line.push(' ');
            line.push_str(arg);
        }
        let sub = self.run_script_text(&line)?;
        out.executed_commands += sub.executed_commands;
        let summary = sub
            .queries
            .iter()
            .map(|(_, reply)| reply.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        out.queries.extend(sub.queries);
        let mut artifacts = BTreeMap::new();
        for uri in &step.produces {
            let record = self
                .workspace
                .context
                .doc
                .db
                .get_by_uri(uri)
                .ok_or_else(|| format!("did not produce '{uri}'"))?;
            artifacts.insert(artifact_path_for_uri(uri), sha256_hex(&record.payload));
        }
        let mut output = StepExecutionOutput::new(summary);
        for (path, digest) in artifacts {
            output = output.with_artifact_digest(path, digest);
        }
        Ok(output)
    }
}

#[cfg(test)]
mod workflow_publication {
    use super::*;

    struct Fixture {
        root: PathBuf,
        app: DesktopStudioApp,
    }

    impl Fixture {
        fn new() -> Self {
            let root = crate::scratch::create_dir(std::env::temp_dir(), "workflow-products");
            let mut app = DesktopStudioApp::new_cpu_preview();
            app.save_project_as(&root.join("job.bssession")).unwrap();
            Self { root, app }
        }

        fn catalog(&self) -> PathBuf {
            self.root.join("job_artifacts").join("catalog")
        }
        fn stage(&self) -> PathBuf {
            fs::read_dir(self.catalog())
                .unwrap()
                .map(|e| e.unwrap().path())
                .find(|p| {
                    p.file_name()
                        .unwrap()
                        .to_string_lossy()
                        .starts_with(".bridge.publish-")
                })
                .unwrap()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    const CATALOG: &str = "workflow_catalog pack cad_to_fem_and_bom";
    const MEMBERS: [&str; 3] = [
        "pack.catalog.json",
        "pack.validation.json",
        "pack.workflow.json",
    ];

    #[test]
    fn missing_second_report_rolls_back_a_fresh_install_and_an_existing_set() {
        let mut f = Fixture::new();
        let input = f.root.join("job.json");
        let command = format!("workflow_report doc \"{}\"", input.display());
        let manifest = |name: &str| {
            format!(
                r#"{{"schema":"forge.workflow.v1","name":"{name}","steps":[{{"id":"a","studio":"dcc","verb":"set_biome","args":["forest"]}}]}}"#
            )
        };
        let reports = f.root.join("job_artifacts/reports");
        let remove_second = |dir: &Path, index: usize, staged: &Path| {
            if index == 1 {
                assert!(
                    fs::read_to_string(dir.join("doc.report.json"))
                        .unwrap()
                        .contains("new run")
                );
                assert!(staged.ends_with("doc.report.md"));
                fs::remove_file(staged).unwrap();
            }
        };
        fs::write(&input, manifest("new run")).unwrap();
        BEFORE_INSTALL.set(Some(remove_second));
        let err = f.app.run_script_text(&command).unwrap_err();
        assert!(err.contains("previous files restored"), "{err}");
        assert_eq!(fs::read_dir(&reports).unwrap().count(), 0);

        fs::write(&input, manifest("old run")).unwrap();
        f.app.run_script_text(&command).unwrap();
        let paths = ["json", "md", "dot"].map(|ext| reports.join(format!("doc.report.{ext}")));
        let prior = paths.each_ref().map(|p| fs::read(p).unwrap());
        fs::write(&input, manifest("new run")).unwrap();
        BEFORE_INSTALL.set(Some(remove_second));
        let err = f.app.run_script_text(&command).unwrap_err();
        assert!(err.contains("previous files restored"), "{err}");
        assert_eq!(paths.each_ref().map(|p| fs::read(p).unwrap()), prior);
        assert_eq!(fs::read_dir(&reports).unwrap().count(), 3);
        f.app.run_script_text(&command).unwrap();
        assert_ne!(fs::read(&paths[0]).unwrap(), prior[0]);
    }

    #[test]
    fn missing_third_catalog_member_restores_previous_bytes_and_allows_retry() {
        let mut f = Fixture::new();
        fs::create_dir_all(f.catalog()).unwrap();
        for name in MEMBERS {
            fs::write(f.catalog().join(name), name).unwrap();
        }
        BEFORE_INSTALL.set(Some(|dir, index, staged| {
            if index == 2 {
                assert!(staged.ends_with(MEMBERS[2]));
                for name in &MEMBERS[..2] {
                    assert_ne!(fs::read_to_string(dir.join(name)).unwrap(), *name);
                }
                fs::remove_file(staged).unwrap();
            }
        }));
        let err = f.app.run_script_text(CATALOG).unwrap_err();
        assert!(err.contains("previous files restored"), "{err}");
        for name in MEMBERS {
            assert_eq!(fs::read_to_string(f.catalog().join(name)).unwrap(), name);
        }
        assert_eq!(fs::read_dir(f.catalog()).unwrap().count(), 3);
        f.app.run_script_text(CATALOG).unwrap();
        for name in MEMBERS {
            assert_ne!(fs::read_to_string(f.catalog().join(name)).unwrap(), name);
        }
    }

    #[test]
    fn occupied_restore_target_preserves_the_foreign_file_and_names_the_backup() {
        let mut f = Fixture::new();
        fs::create_dir_all(f.catalog()).unwrap();
        for name in MEMBERS {
            fs::write(f.catalog().join(name), name).unwrap();
        }
        BEFORE_INSTALL.set(Some(|dir, index, _| {
            if index == 2 {
                assert!(!dir.join(MEMBERS[2]).exists());
                fs::write(dir.join(MEMBERS[2]), b"foreign").unwrap();
            }
        }));
        let err = f.app.run_script_text(CATALOG).unwrap_err();
        let backup = f.stage().join("backup").join(MEMBERS[2]);
        assert!(
            err.contains("manual inspection") && err.contains(&backup.display().to_string()),
            "{err}"
        );
        assert_eq!(fs::read_to_string(backup).unwrap(), MEMBERS[2]);
        assert_eq!(fs::read(f.catalog().join(MEMBERS[2])).unwrap(), b"foreign");
        for name in &MEMBERS[..2] {
            assert_eq!(fs::read_to_string(f.catalog().join(name)).unwrap(), *name);
        }
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_warning_reports_committed_files_without_failing_the_workflow() {
        use std::os::unix::fs::PermissionsExt;
        let mut f = Fixture::new();
        BEFORE_INSTALL.set(Some(|_, index, staged| {
            if index == 2 {
                let stage = staged.parent().unwrap().parent().unwrap();
                fs::set_permissions(stage, fs::Permissions::from_mode(0o555)).unwrap();
            }
        }));
        let result = f.app.run_script_text(CATALOG);
        let stage = f.stage();
        fs::set_permissions(&stage, fs::Permissions::from_mode(0o755)).unwrap();
        let reply = result.unwrap().queries.remove(0).1;
        assert!(
            reply.contains(";cleanup_warning=")
                && reply.contains(&clean(&stage.display().to_string())),
            "{reply}"
        );
        for name in MEMBERS {
            let text = fs::read_to_string(f.catalog().join(name)).unwrap();
            foundation::json::parse_json(&text).unwrap();
        }
    }
}
