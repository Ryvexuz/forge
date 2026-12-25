//! IW7 `--script` user-action verbs: each bridge verb runs an IW7 studio
//! bridge into the project's asset DB (`app.workspace.context.doc.db`) and
//! writes its files under the project's artifact folder; `workflow_schedule`
//! expands and runs a `forge.workflow-schedule.v1` parameter matrix with
//! artifact verification, and `workflow_report` exports a
//! `forge.workflow-report.v1` execution report as JSON, Markdown and DOT.
//!
//! | verb | bridge |
//! |---|---|
//! | `media_nle_delivery <name> [target_lufs]` | [`nle_delivery_bridge::run_nle_delivery_bridge`] |
//! | `cad_fem_study <name> [tip_force_n]` | [`cad_fem_bridge::run_cad_fem_bridge`] |
//! | `dcc_lod_chain <name> [subdivision_level]` | [`dcc_lod_bridge::run_dcc_lod_bridge`] |
//! | `sim_matrix_sweep <name> [steps]` | [`sim_matrix_sweep_bridge::run_sim_matrix_sweep_bridge`] |
//! | `sim_crash_telemetry <name> [speed_mps]` | [`crash_telemetry_bridge::run_crash_telemetry_bridge`] |
//! | `image_color_sheet <name> [exposure_stops]` | [`image_color_sheet_bridge::run_image_color_sheet_bridge`] |
//! | `audio_spectral <name> [pre_gain_db]` | [`audio_spectral_bridge::run_audio_spectral_bridge`] |
//! | `dev_diagnostics <name>` | [`dev_diagnostics_bridge::run_dev_diagnostics_bridge`] |
//! | `workflow_schedule <schedule.json>` | `agent_api::workflow_schedule` |
//! | `workflow_report <name> <manifest.json> [journal.json]` | `agent_model::workflow_export` |
//!
//! Every bridge verb sits in its studio's namespace under the strict
//! `workflow_mcp` verb policy, so manifests and schedules can chain them.
//! No `workflow_*` verb may run as a workflow or schedule step.
//!
//! Files go to `<project folder>/<project stem>_artifacts/<area>/`, or to the
//! scratch folder's `iw7_artifacts/` when no project is open. Artifact paths
//! in replies are relative to that folder, which is also the artifact root a
//! schedule's artifact policies are verified against. Replies are
//! `key=value` pairs joined by `;` (no commas), so they read back from the
//! `queries=[...]` summary line.

use std::fs;
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};

use agent_api::workflow_manifest::WorkflowManifest;
use agent_api::workflow_schedule::{MAX_SCHEDULE_BYTES, WorkflowSchedule, verify_step_artifacts};
use agent_model::workflow_export::{ReportFormat, WorkflowExecutionReport};

use crate::audio_spectral_bridge::{self, AudioSpectralSpec};
use crate::cad_fem_bridge::{self, CadFemBridgeSpec};
use crate::crash_telemetry_bridge::{self, CrashTelemetrySpec};
use crate::dcc_lod_bridge::{self, DccLodBridgeSpec};
use crate::dev_diagnostics_bridge::{self, DevDiagnosticsSpec, DevSourceFile};
use crate::image_color_sheet_bridge::{self, ImageColorSheetSpec, SheetArtifactKind};
use crate::iw6_script::{
    clean, ensure_real_dir, is_workflow_verb, parse_count, parse_f64, publish_workflow_files,
    read_journal, safe_name, write_atomic,
};
use crate::nle_delivery_bridge::{self, NleDeliverySpec};
use crate::sim_matrix_sweep_bridge::{self, ConvergenceSpec, SimMatrixSweepSpec, SweepRange};
use crate::{DesktopStudioApp, studio_shell};

/// Script verbs handled by [`DesktopStudioApp::iw7_bridge_command`].
pub(crate) const IW7_BRIDGE_VERBS: &[&str] = &[
    "media_nle_delivery",
    "cad_fem_study",
    "dcc_lod_chain",
    "sim_matrix_sweep",
    "sim_crash_telemetry",
    "image_color_sheet",
    "audio_spectral",
    "dev_diagnostics",
];

/// Verb that expands and runs a parameter-matrix schedule.
pub(crate) const WORKFLOW_SCHEDULE_VERB: &str = "workflow_schedule";
/// Verb that exports a cross-studio execution report.
pub(crate) const WORKFLOW_REPORT_VERB: &str = "workflow_report";

/// Verbs handled by [`DesktopStudioApp::iw7_workflow_command`].
pub(crate) const IW7_WORKFLOW_VERBS: &[&str] = &[WORKFLOW_SCHEDULE_VERB, WORKFLOW_REPORT_VERB];

/// Default sweep length for `sim_matrix_sweep`.
const DEFAULT_SWEEP_STEPS: usize = 4;

/// Source extensions `dev_diagnostics` reads from the project folder.
const DIAGNOSTIC_EXTENSIONS: &[&str] = &["rs", "py", "pyi", "json", "ll", "toml", "md"];

/// `path` relative to `root` with `/` separators, or the full path when it is
/// not below `root`. Both sides are compared as given and canonicalized.
pub(crate) fn rel_path(root: &Path, path: &Path) -> String {
    let canon_root = foundation::path::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let canon_path = foundation::path::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let stripped = canon_path
        .strip_prefix(&canon_root)
        .or_else(|_| path.strip_prefix(root));
    match stripped {
        Ok(rel) => rel
            .components()
            .filter_map(|c| match c {
                Component::Normal(seg) => Some(seg.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("/"),
        Err(_) => path.display().to_string(),
    }
}

/// Reads a regular, non-symlink UTF-8 file of at most `limit` bytes.
pub(crate) fn read_bounded(path: &Path, limit: usize, what: &str) -> Result<String, String> {
    let shown = path.display();
    let meta = fs::symlink_metadata(path).map_err(|e| format!("{what} {shown}: {e}"))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(format!("{what} {shown} is not a regular file"));
    }
    let limit = limit as u64;
    let oversized = || format!("{what} {shown} exceeds {limit} bytes");
    if meta.len() > limit {
        return Err(oversized());
    }
    // A file can grow between metadata inspection and the end of the read.
    let mut text = String::new();
    fs::File::open(path)
        .map_err(|e| format!("{what} {shown}: {e}"))?
        .take(limit.saturating_add(1))
        .read_to_string(&mut text)
        .map_err(|e| format!("{what} {shown}: {e}"))?;
    if text.len() as u64 > limit {
        return Err(oversized());
    }
    Ok(text)
}

/// Regular, non-symlink source files directly inside `dir` with a known
/// extension, sorted by name and capped at the diagnostics bridge's file and
/// byte limits. Unreadable, non-UTF-8 or oversized files are skipped.
fn diagnostic_sources(dir: &Path) -> Vec<DevSourceFile> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| {
            Path::new(name)
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| DIAGNOSTIC_EXTENSIONS.contains(&e))
        })
        .collect();
    names.sort();
    let mut files = Vec::new();
    let mut total = 0usize;
    for name in names {
        if files.len() == dev_diagnostics_bridge::MAX_FILES {
            break;
        }
        let limit = dev_diagnostics_bridge::DEFAULT_MAX_FILE_BYTES
            .min(dev_diagnostics_bridge::MAX_TOTAL_SOURCE_BYTES - total);
        let Ok(text) = read_bounded(&dir.join(&name), limit, "diagnostic source") else {
            continue;
        };
        total += text.len();
        files.push(DevSourceFile::new(name, text));
    }
    files
}

/// Second-order convergence study `y = 2.5 + 1.2 h^2` over `steps` halvings
/// of the grid spacing `h`, starting at `0.4`.
fn convergence_sweep(name: &str, steps: usize) -> Result<SimMatrixSweepSpec, String> {
    if !(sim_matrix_sweep_bridge::MIN_SWEEP_STEPS..=sim_matrix_sweep_bridge::MAX_SWEEP_STEPS)
        .contains(&steps)
    {
        return Err(format!(
            "bad steps '{steps}' (expected {}..={})",
            sim_matrix_sweep_bridge::MIN_SWEEP_STEPS,
            sim_matrix_sweep_bridge::MAX_SWEEP_STEPS
        ));
    }
    let values = (0..steps)
        .map(|i| 0.4 / f64::powi(2.0, i32::try_from(i).unwrap_or(i32::MAX)))
        .collect();
    let mut spec = SimMatrixSweepSpec::new(
        name,
        "h",
        SweepRange::Explicit { values },
        "err = 1.2 * h * h\ny = 2.5 + err\n",
        "y",
    );
    spec.residual_var = Some("err".to_owned());
    spec.convergence = ConvergenceSpec {
        require_monotonic_residual: true,
        ..ConvergenceSpec::default()
    };
    Ok(spec)
}

impl DesktopStudioApp {
    /// Folder that IW7 verbs write into: `<project stem>_artifacts` beside the
    /// open project, or `iw7_artifacts` in the scratch folder.
    fn iw7_output_root(&self) -> Result<PathBuf, String> {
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
            None => crate::modes_ui::resolve_scratch_file("iw7_artifacts"),
        };
        ensure_real_dir(&root)?;
        Ok(root)
    }

    /// `<output root>/<area>`, created and checked.
    fn iw7_output_dir(&self, area: &str) -> Result<(PathBuf, PathBuf), String> {
        let root = self.iw7_output_root()?;
        let dir = root.join(area);
        ensure_real_dir(&dir)?;
        Ok((root, dir))
    }

    /// The open project's folder, or the working directory without a project.
    fn iw7_project_dir(&self) -> PathBuf {
        self.project_path()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| PathBuf::from("."))
    }

    /// Runs one IW7 bridge verb into the project asset DB and returns its
    /// `key=value;...` summary.
    pub(crate) fn iw7_bridge_command(&mut self, tokens: &[&str]) -> Result<String, String> {
        match tokens {
            ["media_nle_delivery", name, rest @ ..] if rest.len() <= 1 => {
                let mut spec = NleDeliverySpec::demo(safe_name(name, "name")?);
                if let Some(lufs) = rest.first() {
                    spec.target_lufs = parse_f64(lufs, "target_lufs")?;
                }
                let (root, out_dir) = self.iw7_output_dir("media")?;
                let db = &mut self.workspace.context.doc.db;
                let out = nle_delivery_bridge::run_nle_delivery_bridge(&spec, &out_dir, db)
                    .map_err(|e| e.to_string())?;
                let path = |role: &str| {
                    out.artifact(role)
                        .map_or_else(String::new, |a| rel_path(&root, &a.path))
                };
                self.mode_status = format!(
                    "NLE delivery {}: {} events, {:.2} LUFS",
                    out.name,
                    out.events.len(),
                    out.loudness.integrated_lufs
                );
                Ok(format!(
                    "edl={};mix={};poster={};manifest={};events={};frames={};lufs={:.3};true_peak_dbtp={:.3}",
                    path("edl"),
                    path("mix"),
                    path("poster"),
                    path("manifest"),
                    out.events.len(),
                    out.program_frames,
                    out.loudness.integrated_lufs,
                    out.loudness.true_peak_dbtp
                ))
            }
            ["media_nle_delivery", ..] => {
                Err("usage: media_nle_delivery <name> [target_lufs]".into())
            }
            ["cad_fem_study", name, rest @ ..] if rest.len() <= 1 => {
                let mut spec = CadFemBridgeSpec {
                    part_name: safe_name(name, "name")?.to_owned(),
                    ..CadFemBridgeSpec::default()
                };
                if let Some(force) = rest.first() {
                    spec.load.tip_force_n = [0.0, 0.0, -parse_f64(force, "tip_force_n")?];
                }
                let (root, out_dir) = self.iw7_output_dir("cad")?;
                let db = &mut self.workspace.context.doc.db;
                let out = cad_fem_bridge::run_cad_fem_bridge(&spec, &out_dir, db)
                    .map_err(|e| e.to_string())?;
                self.mode_status = format!(
                    "CAD -> FEM {}: SF {:.2}, {}",
                    out.part_name,
                    out.safety_factor,
                    if out.passed { "pass" } else { "fail" }
                );
                Ok(format!(
                    "part={};csv={};heatmap={};report={};tets={};passed={};safety_factor={:.4};max_disp_m={:.6e};peak_vm_pa={:.6e}",
                    out.cad_artifact.uri,
                    rel_path(&root, &out.csv_artifact.path),
                    rel_path(&root, &out.heatmap_artifact.path),
                    rel_path(&root, &out.report_artifact.path),
                    out.mesh.tet_count,
                    out.passed,
                    out.safety_factor,
                    out.max_displacement_m,
                    out.peak_von_mises_pa
                ))
            }
            ["cad_fem_study", ..] => Err("usage: cad_fem_study <name> [tip_force_n]".into()),
            ["dcc_lod_chain", name, rest @ ..] if rest.len() <= 1 => {
                let mut spec = DccLodBridgeSpec::new(safe_name(name, "name")?);
                if let Some(level) = rest.first() {
                    spec.subdivision_level = level
                        .parse::<u32>()
                        .map_err(|_| format!("bad subdivision_level '{level}'"))?;
                }
                let (root, out_dir) = self.iw7_output_dir("dcc")?;
                let db = &mut self.workspace.context.doc.db;
                let out = dcc_lod_bridge::run_dcc_lod_bridge(&spec, &out_dir, db)
                    .map_err(|e| e.to_string())?;
                let path = |role: &str| {
                    out.artifact(role)
                        .map_or_else(String::new, |a| rel_path(&root, &a.path))
                };
                let triangles = out
                    .lods
                    .iter()
                    .map(|l| l.metrics.triangle_count.to_string())
                    .collect::<Vec<_>>()
                    .join("|");
                self.mode_status = format!("LOD chain {}: {} levels", out.name, out.lods.len());
                Ok(format!(
                    "manifest={};metrics={};preview={};lod0={};lods={};triangles={triangles};artifacts={}",
                    path("manifest"),
                    path("metrics_csv"),
                    path("preview_png"),
                    path("lod0"),
                    out.lods.len(),
                    out.artifacts.len()
                ))
            }
            ["dcc_lod_chain", ..] => Err("usage: dcc_lod_chain <name> [subdivision_level]".into()),
            ["sim_matrix_sweep", name, rest @ ..] if rest.len() <= 1 => {
                let steps = parse_count(rest.first(), "steps", DEFAULT_SWEEP_STEPS)?;
                let spec = convergence_sweep(safe_name(name, "name")?, steps)?;
                let (root, out_dir) = self.iw7_output_dir("sim")?;
                let db = &mut self.workspace.context.doc.db;
                let out = sim_matrix_sweep_bridge::run_sim_matrix_sweep_bridge(&spec, &out_dir, db)
                    .map_err(|e| e.to_string())?;
                self.mode_status = format!(
                    "Sweep {}: {} steps, {}",
                    out.study_name,
                    out.steps.len(),
                    if out.convergence.passed {
                        "converged"
                    } else {
                        "not converged"
                    }
                );
                Ok(format!(
                    "csv={};plot_svg={};plot_png={};report={};steps={};converged={};final_residual={:.6e};report_sha256={}",
                    rel_path(&root, &out.csv.path),
                    rel_path(&root, &out.plot_svg.path),
                    rel_path(&root, &out.plot_png.path),
                    rel_path(&root, &out.report_json.path),
                    out.steps.len(),
                    out.convergence.passed,
                    out.stats.final_residual.unwrap_or(f64::NAN),
                    out.report_json.sha256
                ))
            }
            ["sim_matrix_sweep", ..] => Err("usage: sim_matrix_sweep <name> [steps]".into()),
            ["sim_crash_telemetry", name, rest @ ..] if rest.len() <= 1 => {
                let mut spec = CrashTelemetrySpec::frontal(safe_name(name, "name")?);
                if let Some(speed) = rest.first() {
                    spec.initial_speed_mps = parse_f64(speed, "speed_mps")?;
                }
                let (root, out_dir) = self.iw7_output_dir("crash")?;
                let db = &mut self.workspace.context.doc.db;
                let out = crash_telemetry_bridge::run_crash_telemetry_bridge(&spec, &out_dir, db)
                    .map_err(|e| e.to_string())?;
                let path = |role: &str| {
                    out.artifact(role)
                        .map_or_else(String::new, |a| rel_path(&root, &a.path))
                };
                self.mode_status = format!(
                    "Crash {}: {:.1} g peak, HIC15 {:.0}",
                    out.name, out.pulse.peak_g, out.injury.hic15
                );
                Ok(format!(
                    "telemetry={};plot={};report={};samples={};peak_g={:.3};hic15={:.3};asi_class={};bit_exact={};safety_passed={}",
                    path("telemetry"),
                    path("pulse_plot"),
                    path("crash_report"),
                    out.sample_count,
                    out.pulse.peak_g,
                    out.injury.hic15,
                    out.injury.asi_class,
                    out.replay.bit_exact,
                    out.safety_passed
                ))
            }
            ["sim_crash_telemetry", ..] => {
                Err("usage: sim_crash_telemetry <name> [speed_mps]".into())
            }
            ["image_color_sheet", name, rest @ ..] if rest.len() <= 1 => {
                let mut spec = ImageColorSheetSpec {
                    sheet_name: safe_name(name, "name")?.to_owned(),
                    ..ImageColorSheetSpec::default()
                };
                if let Some(stops) = rest.first() {
                    spec.exposure_stops = parse_f64(stops, "exposure_stops")?;
                }
                let (root, out_dir) = self.iw7_output_dir("image")?;
                let db = &mut self.workspace.context.doc.db;
                let out =
                    image_color_sheet_bridge::run_image_color_sheet_bridge(&spec, &out_dir, db)
                        .map_err(|e| e.to_string())?;
                let path = |kind: SheetArtifactKind| {
                    out.artifact(kind)
                        .map_or_else(String::new, |a| rel_path(&root, &a.path))
                };
                let c = &out.compliance;
                self.mode_status = format!(
                    "Color sheet {}: {}/{} swatches pass",
                    out.sheet_name, c.passed_swatches, c.total_swatches
                );
                Ok(format!(
                    "png={};svg={};csv={};report={};swatches={};passed={};compliant={};max_delta_e={:.4};pixel_sha256={}",
                    path(SheetArtifactKind::ProofPng),
                    path(SheetArtifactKind::OverlaySvg),
                    path(SheetArtifactKind::AuditCsv),
                    path(SheetArtifactKind::ComplianceJson),
                    c.total_swatches,
                    c.passed_swatches,
                    c.all_compliant,
                    c.max_observed_delta_e,
                    out.proof_pixel_sha256
                ))
            }
            ["image_color_sheet", ..] => {
                Err("usage: image_color_sheet <name> [exposure_stops]".into())
            }
            ["audio_spectral", name, rest @ ..] if rest.len() <= 1 => {
                let mut spec = AudioSpectralSpec::demo(safe_name(name, "name")?);
                if let Some(gain) = rest.first() {
                    spec.pre_gain_db = parse_f64(gain, "pre_gain_db")?;
                }
                let (root, out_dir) = self.iw7_output_dir("audio")?;
                let db = &mut self.workspace.context.doc.db;
                let out = audio_spectral_bridge::run_audio_spectral_bridge(&spec, &out_dir, db)
                    .map_err(|e| e.to_string())?;
                self.mode_status = format!(
                    "Spectral master {}: {:.2} LUFS, {}",
                    out.name,
                    out.wav_metrics.integrated_lufs,
                    if out.compliance.passed {
                        "compliant"
                    } else {
                        "non-compliant"
                    }
                );
                Ok(format!(
                    "wav={};bands={};spectrogram={};report={};frames={};lufs={:.3};true_peak_dbtp={:.3};compliant={}",
                    rel_path(&root, &out.wav.path),
                    rel_path(&root, &out.bands_csv.path),
                    rel_path(&root, &out.spectrogram_png.path),
                    rel_path(&root, &out.diagnostics_json.path),
                    out.frames,
                    out.wav_metrics.integrated_lufs,
                    out.wav_metrics.true_peak_dbtp,
                    out.compliance.passed
                ))
            }
            ["audio_spectral", ..] => Err("usage: audio_spectral <name> [pre_gain_db]".into()),
            ["dev_diagnostics", name] => {
                let name = safe_name(name, "name")?;
                let sources = diagnostic_sources(&self.iw7_project_dir());
                if sources.is_empty() {
                    return Err("dev_diagnostics: no source files in the project folder".into());
                }
                let spec = DevDiagnosticsSpec::new(name, sources);
                let (root, area) = self.iw7_output_dir("dev")?;
                let out_dir = area.join(name);
                ensure_real_dir(&out_dir)?;
                let db = &mut self.workspace.context.doc.db;
                let out = dev_diagnostics_bridge::run_dev_diagnostics_bridge(&spec, &out_dir, db)
                    .map_err(|e| e.to_string())?;
                self.mode_status = format!(
                    "Diagnostics {}: {} files, {} errors, {} warnings",
                    out.project_name, out.file_count, out.error_count, out.warning_count
                );
                Ok(format!(
                    "sarif={};hotspots={};summary={};files={};errors={};warnings={};notes={};sarif_sha256={}",
                    rel_path(&root, &out.sarif_artifact.path),
                    rel_path(&root, &out.hotspot_csv_artifact.path),
                    rel_path(&root, &out.summary_json_artifact.path),
                    out.file_count,
                    out.error_count,
                    out.warning_count,
                    out.note_count,
                    out.sarif_artifact.sha256
                ))
            }
            ["dev_diagnostics", ..] => Err("usage: dev_diagnostics <name>".into()),
            _ => Err(format!("unknown IW7 verb '{}'", tokens.join(" "))),
        }
    }

    /// Runs one IW7 workflow verb.
    pub(crate) fn iw7_workflow_command(
        &mut self,
        tokens: &[&str],
        out: &mut studio_shell::ScriptOutput,
    ) -> Result<String, String> {
        match tokens {
            [WORKFLOW_SCHEDULE_VERB, schedule] => {
                self.workflow_schedule_run(Path::new(schedule), out)
            }
            [WORKFLOW_SCHEDULE_VERB, ..] => Err("usage: workflow_schedule <schedule.json>".into()),
            [WORKFLOW_REPORT_VERB, name, manifest, rest @ ..] if rest.len() <= 1 => {
                self.workflow_report_export(name, Path::new(manifest), rest.first().map(Path::new))
            }
            [WORKFLOW_REPORT_VERB, ..] => {
                Err("usage: workflow_report <name> <manifest.json> [journal.json]".into())
            }
            _ => Err(format!("unknown workflow verb '{}'", tokens.join(" "))),
        }
    }

    /// Expands the schedule's parameter matrix into waves and runs every
    /// planned step sequentially through the script interpreter, wave by wave. The verified
    /// count covers policy checks immediately after each step. An existing file can pass a
    /// check and a subsequent step can still replace it.
    ///
    /// The plan is refused before any step runs when a template step calls a
    /// `workflow_*` verb. After each step every URI it declares in `produces`
    /// must be in the asset DB, and its artifact policy is verified fail-closed
    /// below the IW7 output folder. The plan is written to
    /// `schedules/<file stem>.plan.json` before execution.
    fn workflow_schedule_run(
        &mut self,
        path: &Path,
        out: &mut studio_shell::ScriptOutput,
    ) -> Result<String, String> {
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or_else(|| format!("bad schedule path {}", path.display()))?;
        let stem = safe_name(stem, "schedule file stem")?.to_owned();
        let text = read_bounded(path, MAX_SCHEDULE_BYTES, "schedule")?;
        let schedule = WorkflowSchedule::from_json(&text).map_err(|e| format!("schedule: {e}"))?;
        if let Some(step) = schedule
            .base
            .steps
            .iter()
            .find(|s| is_workflow_verb(&s.verb))
        {
            return Err(format!(
                "schedule: step '{}' may not nest {}",
                step.id, step.verb
            ));
        }
        let plan = schedule.plan().map_err(|e| format!("schedule: {e}"))?;
        if let Some(step) = plan
            .waves
            .iter()
            .flat_map(|w| w.steps.iter())
            .find(|s| is_workflow_verb(&s.verb))
        {
            return Err(format!(
                "schedule: step '{}' may not nest {}",
                step.id, step.verb
            ));
        }

        let (root, plan_dir) = self.iw7_output_dir("schedules")?;
        let plan_json = plan.to_json().map_err(|e| format!("schedule: {e}"))?;
        let plan_name = format!("{stem}.plan.json");
        write_atomic(&plan_dir.join(&plan_name), plan_json.as_bytes())?;

        let mut ran = 0usize;
        let mut verified = 0usize;
        let mut artifact_bytes = 0u64;
        for wave in &plan.waves {
            for step in &wave.steps {
                let mut line = step.verb.clone();
                for arg in &step.args {
                    line.push(' ');
                    line.push_str(arg);
                }
                let sub = self
                    .run_script_text(&line)
                    .map_err(|e| format!("schedule step '{}': {e}", step.id))?;
                out.executed_commands += sub.executed_commands;
                out.queries.extend(sub.queries);
                for uri in &step.produces {
                    if self.workspace.context.doc.db.get_by_uri(uri).is_none() {
                        return Err(format!(
                            "schedule step '{}' did not produce '{uri}'",
                            step.id
                        ));
                    }
                }
                if !step.artifacts.artifacts.is_empty() {
                    let report = verify_step_artifacts(&step.artifacts, &root)
                        .map_err(|e| format!("schedule step '{}': {e}", step.id))?;
                    verified += report.artifacts.len();
                    artifact_bytes = artifact_bytes.saturating_add(report.total_bytes);
                }
                ran += 1;
            }
        }
        let planned_width = plan
            .waves
            .iter()
            .map(|wave| wave.steps.len())
            .max()
            .unwrap_or(0);
        self.mode_status = format!(
            "Schedule '{}': {} cases, {ran} sequential steps in {} planned waves",
            schedule.name,
            plan.cases.len(),
            plan.waves.len()
        );
        Ok(format!(
            "name={};cases={};waves={};steps={};ran={ran};verified={verified};artifact_bytes={artifact_bytes};plan=schedules/{plan_name};schedule_sha256={};execution=sequential;planned_width={planned_width};verification=after_each_step",
            clean(&schedule.name),
            plan.cases.len(),
            plan.waves.len(),
            plan.step_count(),
            plan.schedule_sha256
        ))
    }

    /// Builds a `forge.workflow-report.v1` report for `manifest_path` (and the
    /// run journal, when given) and writes it as JSON, Markdown and DOT to
    /// `reports/<name>.report.*` inside the IW7 output folder.
    fn workflow_report_export(
        &mut self,
        name: &str,
        manifest_path: &Path,
        journal_path: Option<&Path>,
    ) -> Result<String, String> {
        let name = safe_name(name, "name")?;
        let manifest =
            WorkflowManifest::from_path(manifest_path).map_err(|e| format!("workflow: {e}"))?;
        let journal = journal_path.map(read_journal).transpose()?;
        let report = WorkflowExecutionReport::generate(&manifest, journal.as_ref())
            .map_err(|e| format!("report: {e}"))?;
        let (_, dir) = self.iw7_output_dir("reports")?;
        let files = [
            ReportFormat::Json,
            ReportFormat::Markdown,
            ReportFormat::Dot,
        ]
        .map(|format| {
            (
                format!("{name}.report.{}", format.extension()),
                report.render(format),
            )
        });
        let digest = foundation::sha256::sha256_hex(files[0].1.as_bytes());
        let warning = publish_workflow_files(&dir, &files).map_err(|e| format!("report: {e}"))?;
        let studios = report
            .studio_counts
            .iter()
            .map(|(studio, n)| format!("{studio}:{n}"))
            .collect::<Vec<_>>()
            .join("|");
        let evidence = if report.has_journal {
            "journal"
        } else {
            "plan"
        };
        self.mode_status = format!(
            "Workflow report '{}': {} steps, {} ({evidence})",
            report.workflow_name, report.step_count, report.outcome
        );
        Ok(format!(
            "json=reports/{};md=reports/{};dot=reports/{};name={};steps={};waves={};outcome={};journal={};critical_path={};studios={studios};json_sha256={digest};evidence={evidence};workflow_files_verified=0{warning}",
            files[0].0,
            files[1].0,
            files[2].0,
            clean(&report.workflow_name),
            report.step_count,
            report.wave_count,
            clean(&report.outcome.to_string()),
            report.has_journal,
            report.critical_path.join("|")
        ))
    }
}

#[cfg(test)]
mod diagnostic_source_tests {
    use super::*;
    use dev_diagnostics_bridge::{DEFAULT_MAX_FILE_BYTES, MAX_TOTAL_SOURCE_BYTES};

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            Self(crate::scratch::create_dir(
                foundation::native::resolve_scratch_dir(None),
                "diagnostic-sources",
            ))
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[cfg(target_os = "linux")]
    fn mark_unread(path: &Path) -> std::time::SystemTime {
        use std::time::{Duration, SystemTime};
        let past = SystemTime::UNIX_EPOCH + Duration::from_secs(1_234_567_890);
        fs::File::open(path)
            .unwrap()
            .set_times(fs::FileTimes::new().set_accessed(past))
            .unwrap();
        fs::metadata(path).unwrap().accessed().unwrap()
    }

    #[test]
    fn diagnostics_skips_known_oversize_without_reading_its_payload() {
        let dir = Scratch::new();
        let mut app = DesktopStudioApp::new_cpu_preview();
        app.save_project_as(&dir.0.join("source.bssession"))
            .unwrap();
        let large = dir.0.join("a.md");
        fs::write(&large, vec![b'x'; DEFAULT_MAX_FILE_BYTES + 1]).unwrap();
        fs::write(dir.0.join("b.rs"), [0xff]).unwrap();
        let text = "pub fn answer() -> u8 { 42 }\n";
        fs::write(dir.0.join("c.rs"), text).unwrap();
        #[cfg(target_os = "linux")]
        let before = mark_unread(&large);

        let output = app.run_script_text("dev_diagnostics local").unwrap();
        let reply = &output.queries[0].1;
        assert!(reply.split(';').any(|item| item == "files=1"), "{reply}");
        let db = &app.workspace.context.doc.db;
        let source = db
            .get_by_uri("dev://diagnostics/local/sources/c.rs")
            .unwrap();
        assert_eq!(source.payload.as_slice(), text.as_bytes());
        assert!(
            db.get_by_uri("dev://diagnostics/local/sources/a.md")
                .is_none()
        );
        assert!(
            db.get_by_uri("dev://diagnostics/local/sources/b.rs")
                .is_none()
        );
        #[cfg(target_os = "linux")]
        assert_eq!(fs::metadata(large).unwrap().accessed().unwrap(), before);
    }

    #[test]
    fn remaining_budget_skips_a_larger_source_and_accepts_the_exact_fit() {
        let dir = Scratch::new();
        let fill = vec![b'x'; DEFAULT_MAX_FILE_BYTES];
        let mut remaining = MAX_TOTAL_SOURCE_BYTES - 5;
        let mut count = 0;
        while remaining > 0 {
            let size = remaining.min(fill.len());
            fs::write(dir.0.join(format!("fill{count:03}.md")), &fill[..size]).unwrap();
            remaining -= size;
            count += 1;
        }
        let too_big = dir.0.join("one.md");
        fs::write(&too_big, "excess").unwrap();
        fs::write(dir.0.join("two.md"), "exact").unwrap();
        fs::write(dir.0.join("zero.md"), "").unwrap();
        #[cfg(target_os = "linux")]
        let before = mark_unread(&too_big);

        let files = diagnostic_sources(&dir.0);
        assert_eq!(files.len(), count + 2);
        assert_eq!(files[0].content.len(), DEFAULT_MAX_FILE_BYTES);
        assert_eq!(files[count], DevSourceFile::new("two.md", "exact"));
        assert_eq!(files[count + 1], DevSourceFile::new("zero.md", ""));
        assert_eq!(
            files.iter().map(|f| f.content.len()).sum::<usize>(),
            MAX_TOTAL_SOURCE_BYTES
        );
        #[cfg(target_os = "linux")]
        assert_eq!(fs::metadata(too_big).unwrap().accessed().unwrap(), before);
    }
}
