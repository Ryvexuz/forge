//! IW8 `--script` user-action verbs: each bridge verb runs an IW8 studio
//! bridge into the project's asset DB (`app.workspace.context.doc.db`) and
//! writes its files under the project's artifact folder; `workflow_diff` with
//! a name exports a graded `forge.workflow-diff.v1` comparison of two saved
//! runs, and `workflow_catalog` exports the built-in
//! `forge.workflow-catalog.v1` capability catalog, its validation report and,
//! on request, one recipe compiled to a runnable workflow manifest.
//!
//! | verb | namespaced alias | bridge |
//! |---|---|---|
//! | `destruction_fracture_bridge <name> [impactor_speed_mps]` | `physics_destruction_fracture` | [`destruction_fracture_bridge::run_destruction_fracture_bridge`] |
//! | `fluid_sim_bridge <name> [smoke\|fire\|flip\|sph]` | `sim_fluid` | [`fluid_sim_bridge::run_fluid_sim_bridge`] |
//! | `adaptive_render_bridge <name> [triangle_budget]` | `lookdev_adaptive_render` | [`adaptive_render_bridge::run_adaptive_render_bridge`] |
//! | `crash_race_bridge <name> [laps]` | `sim_crash_race` | [`crash_race_bridge::run_crash_race_bridge`] |
//! | `crash_io_bridge <name> [steps]` | `sim_crash_io` | [`crash_io_bridge::run_crash_io_bridge`] |
//! | `sculpt_path_tracer_bridge <name> [angles]` | `dcc_sculpt_turntable` | [`sculpt_path_tracer_bridge::run_sculpt_path_tracer_bridge`] |
//! | `gis_cam_bridge <name> [vertical_exaggeration]` | `geo_relief_cam` | [`gis_cam_bridge::run_gis_cam_bridge`] |
//! | `daw_mixdown_bridge <name> [target_lufs]` | `audio_daw_mixdown` | [`daw_mixdown_bridge::run_daw_mixdown_bridge`] |
//! | `workflow_diff <name> <before.json> <after.json>` | | `agent_api::workflow_diff` |
//! | `workflow_catalog <name> [recipe_id]` | | `agent_model::workflow_catalog` |
//!
//! The aliases sit in their studio's namespace under the strict
//! `workflow_mcp` verb policy, so `workflow_inspect` accepts manifests that
//! chain them. No `workflow_*` verb may run as a workflow or schedule step.
//!
//! `workflow_diff` without a name keeps its IW6 meaning: a summary of two run
//! journals that writes no file.
//!
//! Files go to `<project folder>/<project stem>_artifacts/<area>/`, or to the
//! scratch folder's `iw8_artifacts/` when no project is open. Artifact paths
//! in replies are relative to that folder. Replies are `key=value` pairs
//! joined by `;` (no commas), so they read back from the `queries=[...]`
//! summary line.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use agent_api::workflow_diff::{
    DiffOptions, DiffSeverity, MAX_SNAPSHOT_BYTES, RUN_SNAPSHOT_SCHEMA, RunSnapshot,
    diff_workflow_runs,
};
use agent_api::workflow_runner::{MAX_RUN_JOURNAL_BYTES, WorkflowRunJournal};
use agent_model::workflow_catalog::builtin_studio_catalog;
use foundation::json::parse_json;

use crate::DesktopStudioApp;
use crate::adaptive_render_bridge::{self, AdaptiveRenderBridgeSpec};
use crate::crash_io_bridge::{self, CrashIoBridgeSpec};
use crate::crash_race_bridge::{self, CrashRaceBridgeSpec};
use crate::daw_mixdown_bridge::{self, DawMixdownSpec};
use crate::destruction_fracture_bridge::{self, DestructionFractureSpec};
use crate::fluid_sim_bridge::{self, FluidSimBridgeSpec};
use crate::gis_cam_bridge::{self, GisCamBridgeSpec};
use crate::iw6_script::{
    WORKFLOW_DIFF_VERB, clean, ensure_real_dir, parse_count, parse_f64, publish_workflow_files,
    safe_name, write_atomic,
};
use crate::iw7_script::{read_bounded, rel_path};
use crate::sculpt_path_tracer_bridge::{self, SculptPathTracerSpec};

/// `(bridge verb, namespaced alias)` for every verb handled by
/// [`DesktopStudioApp::iw8_bridge_command`].
pub(crate) const IW8_BRIDGE_VERBS: &[(&str, &str)] = &[
    (
        "destruction_fracture_bridge",
        "physics_destruction_fracture",
    ),
    ("fluid_sim_bridge", "sim_fluid"),
    ("adaptive_render_bridge", "lookdev_adaptive_render"),
    ("crash_race_bridge", "sim_crash_race"),
    ("crash_io_bridge", "sim_crash_io"),
    ("sculpt_path_tracer_bridge", "dcc_sculpt_turntable"),
    ("gis_cam_bridge", "geo_relief_cam"),
    ("daw_mixdown_bridge", "audio_daw_mixdown"),
];

/// Verb that exports the built-in capability catalog.
pub(crate) const WORKFLOW_CATALOG_VERB: &str = "workflow_catalog";

/// The bridge verb that `verb` names, directly or through its alias.
pub(crate) fn bridge_verb(verb: &str) -> Option<&'static str> {
    IW8_BRIDGE_VERBS
        .iter()
        .find(|(name, alias)| *name == verb || *alias == verb)
        .map(|(name, _)| *name)
}

/// `workflow_catalog`, or `workflow_diff` in its three-argument form. The
/// two-argument journal summary belongs to `iw6_script`.
pub(crate) fn is_iw8_workflow_command(tokens: &[&str]) -> bool {
    matches!(
        tokens,
        [WORKFLOW_CATALOG_VERB, ..] | [WORKFLOW_DIFF_VERB, _, _, _]
    )
}

/// Parses an optional integer argument into the type the spec field uses.
fn parse_int<T: std::str::FromStr>(
    value: Option<&&str>,
    what: &str,
    default: T,
) -> Result<T, String> {
    value.map_or(Ok(default), |raw| {
        raw.parse().map_err(|_| format!("bad {what} '{raw}'"))
    })
}

/// Reads one side of a diff: a `forge.workflow-run-snapshot.v1` document, or a
/// run journal captured under its file stem as the run id.
fn read_run(path: &Path) -> Result<RunSnapshot, String> {
    let shown = path.display();
    let text = read_bounded(path, MAX_SNAPSHOT_BYTES.max(MAX_RUN_JOURNAL_BYTES), "run")?;
    let value = parse_json(&text).map_err(|e| format!("run {shown}: {e}"))?;
    if value.get("schema").and_then(|v| v.as_str()) == Some(RUN_SNAPSHOT_SCHEMA) {
        return RunSnapshot::from_json_str(&text).map_err(|e| format!("run {shown}: {e}"));
    }
    let journal =
        WorkflowRunJournal::from_json_str(&text).map_err(|e| format!("run {shown}: {e}"))?;
    let run_id = path
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| format!("bad run path {shown}"))?;
    RunSnapshot::from_journal(run_id, &journal, BTreeMap::new())
        .map_err(|e| format!("run {shown}: {e}"))
}

impl DesktopStudioApp {
    /// Folder that IW8 verbs write into: `<project stem>_artifacts` beside the
    /// open project, or `iw8_artifacts` in the scratch folder.
    fn iw8_output_root(&self) -> Result<PathBuf, String> {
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
            None => crate::modes_ui::resolve_scratch_file("iw8_artifacts"),
        };
        ensure_real_dir(&root)?;
        Ok(root)
    }

    /// `(<output root>, <output root>/<area>)`, created and checked.
    fn iw8_output_dir(&self, area: &str) -> Result<(PathBuf, PathBuf), String> {
        let root = self.iw8_output_root()?;
        let dir = root.join(area);
        ensure_real_dir(&dir)?;
        Ok((root, dir))
    }

    /// Runs one IW8 bridge verb into the project asset DB and returns its
    /// `key=value;...` summary.
    pub(crate) fn iw8_bridge_command(&mut self, tokens: &[&str]) -> Result<String, String> {
        let unknown = || format!("unknown IW8 verb '{}'", tokens.join(" "));
        let (typed, args) = tokens.split_first().ok_or_else(unknown)?;
        let verb = bridge_verb(typed).ok_or_else(unknown)?;
        let (name, arg) = match args {
            [name] => (*name, None),
            [name, arg] => (*name, Some(arg)),
            _ => {
                let option = match verb {
                    "destruction_fracture_bridge" => "impactor_speed_mps",
                    "fluid_sim_bridge" => "smoke|fire|flip|sph",
                    "adaptive_render_bridge" => "triangle_budget",
                    "crash_race_bridge" => "laps",
                    "crash_io_bridge" => "steps",
                    "sculpt_path_tracer_bridge" => "angles",
                    "gis_cam_bridge" => "vertical_exaggeration",
                    _ => "target_lufs",
                };
                return Err(format!("usage: {typed} <name> [{option}]"));
            }
        };
        let name = safe_name(name, "name")?;
        match verb {
            "destruction_fracture_bridge" => {
                let mut spec = DestructionFractureSpec::demo(name);
                if let Some(speed) = arg {
                    spec.impactor_speed = parse_f64(speed, "impactor_speed_mps")?;
                }
                let (root, out_dir) = self.iw8_output_dir("fracture")?;
                let db = &mut self.workspace.context.doc.db;
                let out = destruction_fracture_bridge::run_destruction_fracture_bridge(
                    &spec, &out_dir, db,
                )
                .map_err(|e| e.to_string())?;
                let path = |role: &str| {
                    out.artifact(role)
                        .map_or_else(String::new, |a| rel_path(&root, &a.path))
                };
                self.mode_status = format!(
                    "Fracture {}: {} chunks, {} islands",
                    out.name,
                    out.chunks.len(),
                    out.islands.len()
                );
                Ok(format!(
                    "report={};preview={};manifest={};fractured={};chunks={};welds={};islands={};settled={};mass_error={:.3e}",
                    path("report"),
                    path("preview"),
                    path("manifest"),
                    out.griffith.fractured,
                    out.chunks.len(),
                    out.welds.len(),
                    out.islands.len(),
                    out.settled(),
                    out.mass_error
                ))
            }
            "fluid_sim_bridge" => {
                let spec = match arg.copied() {
                    None | Some("smoke") => FluidSimBridgeSpec::smoke_plume(name),
                    Some("fire") => FluidSimBridgeSpec::fire_plume(name),
                    Some("flip") => FluidSimBridgeSpec::flip_dam_break(name),
                    Some("sph") => FluidSimBridgeSpec::sph_dam_break(name),
                    Some(mode) => {
                        return Err(format!("bad mode '{mode}' (expected smoke|fire|flip|sph)"));
                    }
                };
                let (root, out_dir) = self.iw8_output_dir("fluid")?;
                let db = &mut self.workspace.context.doc.db;
                let out = fluid_sim_bridge::run_fluid_sim_bridge(&spec, &out_dir, db)
                    .map_err(|e| e.to_string())?;
                let path = |role: &str| {
                    out.artifact(role)
                        .map_or_else(String::new, |a| rel_path(&root, &a.path))
                };
                self.mode_status = format!(
                    "Fluid {}: {} for {} steps",
                    out.name, out.mode, out.steps_executed
                );
                Ok(format!(
                    "volume={};preview={};metrics={};manifest={};mode={};steps={};sim_time_s={:.4};cfd_max_divergence={:.3e}",
                    path("volume_ppm"),
                    path("preview_png"),
                    path("metrics_json"),
                    path("manifest"),
                    out.mode,
                    out.steps_executed,
                    out.sim_time_s,
                    out.cfd_cross_check.max_divergence
                ))
            }
            "adaptive_render_bridge" => {
                let mut spec = AdaptiveRenderBridgeSpec::demo(name);
                spec.triangle_budget = parse_int(arg, "triangle_budget", spec.triangle_budget)?;
                let (root, out_dir) = self.iw8_output_dir("render")?;
                let db = &mut self.workspace.context.doc.db;
                let out = adaptive_render_bridge::run_adaptive_render_bridge(&spec, &out_dir, db)
                    .map_err(|e| e.to_string())?;
                let path = |role: &str| {
                    out.artifact(role)
                        .map_or_else(String::new, |a| rel_path(&root, &a.path))
                };
                self.mode_status = format!(
                    "Adaptive render {}: {} clusters, {} triangles",
                    out.name,
                    out.clusters.len(),
                    out.total_budgeted_triangles
                );
                Ok(format!(
                    "preview={};telemetry={};manifest={};clusters={};tiles={};triangle_budget={};budgeted_triangles={};unconstrained_triangles={}",
                    path("preview"),
                    path("telemetry"),
                    path("manifest"),
                    out.clusters.len(),
                    out.tile_dispatch_order.len(),
                    out.triangle_budget,
                    out.total_budgeted_triangles,
                    out.total_unconstrained_triangles
                ))
            }
            "crash_race_bridge" => {
                let mut spec = CrashRaceBridgeSpec::sprint(name);
                spec.laps = parse_int(arg, "laps", spec.laps)?;
                let (root, out_dir) = self.iw8_output_dir("race")?;
                let db = &mut self.workspace.context.doc.db;
                let out = crash_race_bridge::run_crash_race_bridge(&spec, &out_dir, db)
                    .map_err(|e| e.to_string())?;
                let path = |role: &str| {
                    out.artifact(role)
                        .map_or_else(String::new, |a| rel_path(&root, &a.path))
                };
                let order = out
                    .standings
                    .iter()
                    .map(|s| s.car_id.to_string())
                    .collect::<Vec<_>>()
                    .join("|");
                self.mode_status = format!(
                    "Race {}: {} cars, {} incidents",
                    out.name,
                    out.cars.len(),
                    out.incidents.len()
                );
                Ok(format!(
                    "telemetry={};summary={};manifest={};cars={};incidents={};retired={};standings={order};frames={};replay_exact={}",
                    path("telemetry"),
                    path("summary"),
                    path("manifest"),
                    out.cars.len(),
                    out.incidents.len(),
                    out.incidents.iter().filter(|i| i.retired).count(),
                    out.frame_count,
                    out.replay.byte_exact
                ))
            }
            "crash_io_bridge" => {
                let mut spec = CrashIoBridgeSpec::demo(name);
                spec.steps = parse_count(arg, "steps", spec.steps)?;
                let (root, out_dir) = self.iw8_output_dir("crash_io")?;
                let db = &mut self.workspace.context.doc.db;
                let out = crash_io_bridge::run_crash_io_bridge(&spec, &out_dir, db)
                    .map_err(|e| e.to_string())?;
                let path = |role: &str| {
                    out.artifact(role)
                        .map_or_else(String::new, |a| rel_path(&root, &a.path))
                };
                self.mode_status = format!(
                    "Crash IO {}: {} nodes, {} samples",
                    out.name, out.node_count, out.sample_count
                );
                Ok(format!(
                    "bsn={};replay={};trajectory={};gltf={};verification={};manifest={};nodes={};beams={};samples={};sim_exact={};bsn_exact={}",
                    path("body_bsn"),
                    path("replay_rpl"),
                    path("trajectory_csv"),
                    path("gltf_mesh"),
                    path("verification"),
                    path("manifest"),
                    out.node_count,
                    out.beam_count,
                    out.sample_count,
                    out.fidelity.sim_roundtrip_bit_exact,
                    out.fidelity.bsn_canonical_byte_exact
                ))
            }
            "sculpt_path_tracer_bridge" => {
                let mut spec = SculptPathTracerSpec::new(name);
                spec.turntable_angles = parse_count(arg, "angles", spec.turntable_angles)?;
                spec.turntable_columns = spec.turntable_columns.min(spec.turntable_angles);
                let (root, out_dir) = self.iw8_output_dir("sculpt")?;
                let db = &mut self.workspace.context.doc.db;
                let out =
                    sculpt_path_tracer_bridge::run_sculpt_path_tracer_bridge(&spec, &out_dir, db)
                        .map_err(|e| e.to_string())?;
                let path = |role: &str| {
                    out.artifacts
                        .iter()
                        .find(|a| a.role == role)
                        .map_or_else(String::new, |a| rel_path(&root, &a.path))
                };
                self.mode_status = format!(
                    "Sculpt turntable {}: {} angles, {} triangles",
                    out.name,
                    out.frames.len(),
                    out.character.triangle_count
                );
                Ok(format!(
                    "mesh={};beauty={};sheet={};metadata={};manifest={};angles={};size={}x{};triangles={}",
                    path("character_mesh"),
                    path("beauty_png"),
                    path("contact_sheet_png"),
                    path("turntable_metadata"),
                    path("manifest"),
                    out.frames.len(),
                    out.sheet_width,
                    out.sheet_height,
                    out.character.triangle_count
                ))
            }
            "gis_cam_bridge" => {
                let mut spec = GisCamBridgeSpec::demo(name);
                if let Some(scale) = arg {
                    spec.vertical_exaggeration = parse_f64(scale, "vertical_exaggeration")?;
                }
                let (root, out_dir) = self.iw8_output_dir("gis_cam")?;
                let db = &mut self.workspace.context.doc.db;
                let out = gis_cam_bridge::run_gis_cam_bridge(&spec, &out_dir, db)
                    .map_err(|e| e.to_string())?;
                let path = |role: &str| {
                    out.artifact(role)
                        .map_or_else(String::new, |a| rel_path(&root, &a.path))
                };
                self.mode_status = format!(
                    "Terrain relief {}: {:.0} mm cut, {:.1} min",
                    out.name, out.toolpath.cut_length_mm, out.toolpath.estimated_cut_minutes
                );
                Ok(format!(
                    "elevation={};gcode={};toolpath={};manifest={};gcode_lines={};feed_moves={};gouges={};rapid_crashes={};cut_length_mm={:.3}",
                    path("elevation"),
                    path("gcode"),
                    path("toolpath"),
                    path("manifest"),
                    out.toolpath.gcode_lines,
                    out.toolpath.feed_moves,
                    out.toolpath.backplot_gouges,
                    out.toolpath.backplot_rapid_crashes,
                    out.toolpath.cut_length_mm
                ))
            }
            "daw_mixdown_bridge" => {
                let mut spec = DawMixdownSpec::demo(name);
                if let Some(lufs) = arg {
                    spec.target_lufs = parse_f64(lufs, "target_lufs")?;
                }
                let (root, out_dir) = self.iw8_output_dir("mixdown")?;
                let db = &mut self.workspace.context.doc.db;
                let out = daw_mixdown_bridge::run_daw_mixdown_bridge(&spec, &out_dir, db)
                    .map_err(|e| e.to_string())?;
                let path = |role: &str| {
                    out.artifact(role)
                        .map_or_else(String::new, |a| rel_path(&root, &a.path))
                };
                let loudness = &out.master_loudness;
                self.mode_status = format!(
                    "Mixdown {}: {} stems, {:.2} LUFS",
                    out.name,
                    out.stems.len(),
                    loudness.integrated_lufs
                );
                Ok(format!(
                    "master={};report={};manifest={};stems={};lufs={:.3};true_peak_dbtp={:.3};peak_limited={};clipped={}",
                    path("master_wav"),
                    path("delivery_report"),
                    path("manifest"),
                    out.stems.len(),
                    loudness.integrated_lufs,
                    loudness.true_peak_dbtp,
                    loudness.peak_limited,
                    loudness.clipped_samples
                ))
            }
            _ => Err(unknown()),
        }
    }

    /// Runs one IW8 workflow verb.
    pub(crate) fn iw8_workflow_command(&mut self, tokens: &[&str]) -> Result<String, String> {
        match tokens {
            [WORKFLOW_DIFF_VERB, name, before, after] => {
                self.workflow_diff_export(name, Path::new(before), Path::new(after))
            }
            [WORKFLOW_CATALOG_VERB, name, rest @ ..] if rest.len() <= 1 => {
                self.workflow_catalog_export(name, rest.first().copied())
            }
            [WORKFLOW_CATALOG_VERB, ..] => Err("usage: workflow_catalog <name> [recipe_id]".into()),
            _ => Err(format!("unknown workflow verb '{}'", tokens.join(" "))),
        }
    }

    /// Compares two saved runs under the default [`DiffOptions`] and writes
    /// the graded diff to `reports/<name>.diff.json`. A regression is reported
    /// in the reply, not as an error.
    fn workflow_diff_export(
        &mut self,
        name: &str,
        before: &Path,
        after: &Path,
    ) -> Result<String, String> {
        let name = safe_name(name, "name")?;
        let before = read_run(before)?;
        let after = read_run(after)?;
        let diff = diff_workflow_runs(&before, &after, &DiffOptions::default())
            .map_err(|e| format!("diff: {e}"))?;
        let text = diff.to_json().map_err(|e| format!("diff: {e}"))?;
        let (root, dir) = self.iw8_output_dir("reports")?;
        let file = dir.join(format!("{name}.diff.json"));
        write_atomic(&file, text.as_bytes())?;
        self.mode_status = format!(
            "Workflow diff {} -> {}: {}",
            diff.before_run_id,
            diff.after_run_id,
            diff.severity()
        );
        Ok(format!(
            "json={};before={};after={};severity={};regressions={};warnings={};steps={};artifacts={};metrics={};manifest_changed={};empty={}",
            rel_path(&root, &file),
            diff.before_run_id,
            diff.after_run_id,
            diff.severity(),
            diff.count(DiffSeverity::Regression),
            diff.count(DiffSeverity::Warning),
            diff.steps.len(),
            diff.artifacts.len(),
            diff.metrics.len(),
            diff.manifest_changed,
            diff.is_empty()
        ))
    }

    /// Validates the built-in catalog and writes it with its validation report
    /// to `catalog/<name>.{catalog,validation}.json`. With a recipe id, the
    /// compiled manifest goes to `catalog/<name>.workflow.json`.
    fn workflow_catalog_export(
        &mut self,
        name: &str,
        recipe: Option<&str>,
    ) -> Result<String, String> {
        let name = safe_name(name, "name")?;
        let catalog = builtin_studio_catalog();
        let report = catalog.validate();
        if !report.valid {
            return Err(format!(
                "catalog: {} validation errors",
                report.error_count()
            ));
        }
        let text = catalog.export_json().map_err(|e| format!("catalog: {e}"))?;
        let digest = catalog.sha256_hex().map_err(|e| format!("catalog: {e}"))?;
        let compiled = recipe
            .map(|id| {
                let manifest = catalog
                    .compile_recipe_manifest(id)
                    .map_err(|e| format!("catalog: {e}"))?;
                let json = manifest.to_json();
                Ok::<_, String>((manifest.steps.len(), json))
            })
            .transpose()?;

        let (_, dir) = self.iw8_output_dir("catalog")?;
        let mut files = vec![
            (format!("{name}.catalog.json"), text),
            (format!("{name}.validation.json"), report.render_json()),
        ];
        let (manifest, steps) = match compiled {
            Some((steps, json)) => {
                let file = format!("{name}.workflow.json");
                let rel = format!("catalog/{file}");
                files.push((file, json));
                (rel, steps)
            }
            None => (String::new(), 0),
        };
        let warning = publish_workflow_files(&dir, &files).map_err(|e| format!("catalog: {e}"))?;
        self.mode_status = format!(
            "Workflow catalog: {} capabilities, {} recipes",
            report.capability_count, report.recipe_count
        );
        Ok(format!(
            "json=catalog/{};validation=catalog/{};manifest={manifest};name={};capabilities={};recipes={};warnings={};steps={steps};catalog_sha256={digest}{warning}",
            files[0].0,
            files[1].0,
            clean(&catalog.name),
            report.capability_count,
            report.recipe_count,
            report.warning_count()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_api::workflow_manifest::StudioKind;
    use agent_model::workflow_mcp::is_valid_studio_verb;

    #[test]
    fn aliases_resolve_and_pass_the_strict_verb_policy() {
        for (verb, alias) in IW8_BRIDGE_VERBS {
            assert_eq!(bridge_verb(verb), Some(*verb));
            assert_eq!(bridge_verb(alias), Some(*verb));
            assert!(
                StudioKind::ALL
                    .iter()
                    .any(|studio| is_valid_studio_verb(*studio, alias)),
                "{alias} is outside every studio namespace"
            );
        }
        assert_eq!(bridge_verb("workflow_diff"), None);
    }

    #[test]
    fn only_the_named_diff_form_is_an_iw8_command() {
        assert!(is_iw8_workflow_command(&["workflow_catalog"]));
        assert!(is_iw8_workflow_command(&[
            "workflow_diff",
            "n",
            "a.json",
            "b.json"
        ]));
        assert!(!is_iw8_workflow_command(&[
            "workflow_diff",
            "a.json",
            "b.json"
        ]));
        assert!(!is_iw8_workflow_command(&["workflow_run", "a.json"]));
    }
}
