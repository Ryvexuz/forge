//! IW5 `--script` user-action verbs: each one runs an IW5 studio bridge into
//! the project's asset DB (`app.workspace.context.doc.db`), and `workflow_run`
//! executes a validated `forge.workflow.v1` manifest through the same script
//! interpreter.
//!
//! | verb | bridge |
//! |---|---|
//! | `cad_sketch_cam <name> <w_mm> <h_mm> <t_mm>` | [`cad_sketch_cam::run_sketch_to_cam_pipeline`] |
//! | `dcc_character_bundle <name> [frames]` | [`dcc_character_bridge::build_character_bundle`] |
//! | `sim_field_study <name> <cfd\|thermal>` | [`sim_field_bridge::run_field_study`] |
//! | `physics_sandbox <name> [steps]` | [`physics_sandbox_bridge::run_physics_sandbox`] |
//! | `lookdev_turntable <name> [angles]` | [`lookdev_turntable::render_lookdev_turntable`] |
//! | `dev_intel_snapshot <name> [symbol...]` | [`dev_intel_bridge::run_dev_intel_snapshot`] |
//! | `media_mograph <name> <title...>` | [`media_mograph_bridge::render_mograph_sequence`] |
//! | `workflow_run <manifest.json>` | `agent_api::workflow_manifest` |
//!
//! Replies are `key=value` pairs joined by `;` (no commas), so they read back
//! from the `queries=[...]` summary line.

use std::path::Path;
use std::time::Instant;

use agent_api::workflow_manifest::WorkflowManifest;

use crate::cad_sketch_cam::{self, PocketSpec, SketchPlateSpec};
use crate::dcc_character_bridge::{self, CharacterBundleSpec};
use crate::dev_intel_bridge::{self, DevIntelRequest, SpanSampleInput};
use crate::lookdev_turntable::{self, TurntableConfig};
use crate::media_mograph_bridge::{self, MographSequenceSpec};
use crate::physics_sandbox_bridge::{self, PhysicsSandboxConfig};
use crate::sim_field_bridge::{self, Colormap, FieldProbe, FieldStudyKind};
use crate::{DesktopStudioApp, project_docs, studio_shell};

/// Script verbs handled by [`DesktopStudioApp::iw5_bridge_command`].
pub(crate) const IW5_BRIDGE_VERBS: &[&str] = &[
    "cad_sketch_cam",
    "dcc_character_bundle",
    "sim_field_study",
    "physics_sandbox",
    "lookdev_turntable",
    "dev_intel_snapshot",
    "media_mograph",
];

/// Verb that runs a workflow manifest. No `workflow_*` verb may appear inside a workflow.
pub(crate) const WORKFLOW_RUN_VERB: &str = "workflow_run";

/// Per-frame budget the dev-intel snapshot checks recorded bridge runs against.
const DEV_INTEL_FRAME_BUDGET_MS: f64 = 1000.0;

/// Source extensions the dev-intel snapshot indexes from the project folder.
const DEV_INTEL_EXTENSIONS: &[&str] = &["rs", "py", "pyi", "json", "ll"];

fn parse_f64(value: &str, what: &str) -> Result<f64, String> {
    value
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
        .ok_or_else(|| format!("bad {what} '{value}'"))
}

fn parse_count(value: Option<&&str>, what: &str, default: usize) -> Result<usize, String> {
    match value {
        None => Ok(default),
        Some(raw) => raw
            .parse::<usize>()
            .map_err(|_| format!("bad {what} '{raw}'")),
    }
}

/// A centred blind pocket half the plate's size and half its depth, milled
/// with a cutter an eighth of the short edge, leaving that much wall.
fn plate_spec(name: &str, width_mm: f64, height_mm: f64, thickness_mm: f64) -> SketchPlateSpec {
    let short = width_mm.min(height_mm);
    SketchPlateSpec {
        part_name: name.to_owned(),
        width_mm,
        height_mm,
        thickness_mm,
        pocket: PocketSpec {
            center_x_mm: 0.5 * width_mm,
            center_y_mm: 0.5 * height_mm,
            width_mm: 0.5 * width_mm,
            height_mm: 0.5 * height_mm,
            depth_mm: 0.5 * thickness_mm,
        },
        holes: Vec::new(),
        min_wall_mm: short / 8.0,
        tool_diameter_mm: short / 8.0,
        stepdown_mm: 0.25 * thickness_mm,
        feed_rate_mm_min: 900.0,
    }
}

fn field_study_kind(kind: &str) -> Result<(FieldStudyKind, Colormap), String> {
    match kind {
        "cfd" => Ok((
            FieldStudyKind::CfdCavity {
                grid_n: 24,
                reynolds: 100.0,
                steps: 150,
            },
            Colormap::Viridis,
        )),
        "thermal" => Ok((
            FieldStudyKind::ThermalElastic {
                grid_n: 8,
                hot_temp_k: 420.0,
                cold_temp_k: 300.0,
                slice_z: 0.5,
            },
            Colormap::Inferno,
        )),
        other => Err(format!(
            "unknown field study '{other}' (expected cfd|thermal)"
        )),
    }
}

fn field_probes() -> Vec<FieldProbe> {
    [
        ("center", 0.5, 0.5),
        ("near", 0.25, 0.5),
        ("far", 0.75, 0.5),
    ]
    .into_iter()
    .map(|(label, u, v)| FieldProbe {
        label: label.to_owned(),
        u,
        v,
    })
    .collect()
}

/// Supported source files directly inside `dir`, sorted by name and capped
/// at the bridge's file and byte limits. Unreadable, non-UTF-8 or oversized
/// files are skipped.
fn project_sources(dir: &Path) -> Vec<(String, String)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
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
                .is_some_and(|e| DEV_INTEL_EXTENSIONS.contains(&e))
        })
        .collect();
    names.sort();
    let mut files = Vec::new();
    let mut total = 0usize;
    for name in names {
        if files.len() == dev_intel_bridge::MAX_FILES {
            break;
        }
        let Ok(text) = std::fs::read_to_string(dir.join(&name)) else {
            continue;
        };
        if text.len() > dev_intel_bridge::MAX_FILE_BYTES
            || total + text.len() > dev_intel_bridge::MAX_TOTAL_SOURCE_BYTES
        {
            continue;
        }
        total += text.len();
        files.push((name, text));
    }
    files
}

impl DesktopStudioApp {
    /// Runs one IW5 bridge verb into the project asset DB and returns its
    /// `key=value;...` summary.
    pub(crate) fn iw5_bridge_command(&mut self, tokens: &[&str]) -> Result<String, String> {
        let started = Instant::now();
        let reply = self.iw5_bridge_dispatch(tokens)?;
        self.record_bridge_span(tokens[0], started.elapsed().as_secs_f64() * 1000.0);
        Ok(reply)
    }

    fn record_bridge_span(&mut self, verb: &str, duration_ms: f64) {
        if self.iw5_bridge_spans.len() >= dev_intel_bridge::MAX_SPAN_SAMPLES {
            self.iw5_bridge_spans.remove(0);
        }
        let frame_index = self
            .iw5_bridge_spans
            .last()
            .map_or(0, |s| s.frame_index + 1);
        self.iw5_bridge_spans.push(SpanSampleInput {
            stack: vec!["iw5_bridge".to_owned(), verb.to_owned()],
            duration_ms: duration_ms.min(dev_intel_bridge::MAX_SPAN_DURATION_MS),
            frame_index,
        });
    }

    fn iw5_bridge_dispatch(&mut self, tokens: &[&str]) -> Result<String, String> {
        let db = &mut self.workspace.context.doc.db;
        match tokens {
            ["cad_sketch_cam", name, w, h, t] => {
                let spec = plate_spec(
                    name,
                    parse_f64(w, "width_mm")?,
                    parse_f64(h, "height_mm")?,
                    parse_f64(t, "thickness_mm")?,
                );
                spec.validate()?;
                let out = cad_sketch_cam::run_sketch_to_cam_pipeline(&spec, db)?;
                self.mode_status = format!(
                    "Sketch -> CAM: {} ({} motion blocks)",
                    spec.part_name, out.motion_count
                );
                Ok(format!(
                    "step={};gcode={};manifest={};step_faces={};motions={};dof={}",
                    out.step.uri,
                    out.gcode_artifact.uri,
                    out.manifest.uri,
                    out.step_face_count,
                    out.motion_count,
                    out.sketch.dof
                ))
            }
            ["cad_sketch_cam", ..] => {
                Err("usage: cad_sketch_cam <name> <w_mm> <h_mm> <t_mm>".into())
            }
            ["dcc_character_bundle", name, rest @ ..] if rest.len() <= 1 => {
                let defaults = CharacterBundleSpec::default();
                let spec = CharacterBundleSpec {
                    character_name: (*name).to_owned(),
                    frame_count: parse_count(rest.first(), "frames", defaults.frame_count)?,
                    ..defaults
                };
                let out = dcc_character_bridge::build_character_bundle(&spec, db)?;
                self.mode_status = format!(
                    "Character bundle {}: {} bones, {} frames",
                    spec.character_name, out.bone_count, spec.frame_count
                );
                Ok(format!(
                    "rig={};clip={};bones={};frames={};rig_sha256={}",
                    out.rig_uri, out.clip_uri, out.bone_count, spec.frame_count, out.rig_sha256
                ))
            }
            ["dcc_character_bundle", ..] => {
                Err("usage: dcc_character_bundle <name> [frames]".into())
            }
            ["sim_field_study", name, kind] => {
                let (kind, colormap) = field_study_kind(kind)?;
                let out =
                    sim_field_bridge::run_field_study(name, &kind, colormap, &field_probes(), db)?;
                self.mode_status = format!(
                    "Field study {}: {} min {:.4} max {:.4}",
                    out.name,
                    kind.id(),
                    out.stats.min,
                    out.stats.max
                );
                Ok(format!(
                    "kind={};png={};report={};csv={};min={:.6};max={:.6}",
                    kind.id(),
                    out.png_uri,
                    out.report_uri,
                    out.csv_uri,
                    out.stats.min,
                    out.stats.max
                ))
            }
            ["sim_field_study", ..] => Err("usage: sim_field_study <name> <cfd|thermal>".into()),
            ["physics_sandbox", name, rest @ ..] if rest.len() <= 1 => {
                let defaults = PhysicsSandboxConfig::default();
                let cfg = PhysicsSandboxConfig {
                    scene_name: (*name).to_owned(),
                    steps: parse_count(rest.first(), "steps", defaults.steps)?,
                    ..defaults
                };
                let out = physics_sandbox_bridge::run_physics_sandbox(&cfg, db)?;
                self.mode_status = format!(
                    "Physics sandbox {}: {} steps, {} contacts",
                    out.scene_name, out.steps_executed, out.total_coupled_contacts
                );
                Ok(format!(
                    "report={};steps={};contacts={};replay_sha256={}",
                    out.asset_uri,
                    out.steps_executed,
                    out.total_coupled_contacts,
                    out.replay_sha256
                ))
            }
            ["physics_sandbox", ..] => Err("usage: physics_sandbox <name> [steps]".into()),
            ["lookdev_turntable", name, rest @ ..] if rest.len() <= 1 => {
                let defaults = TurntableConfig::default();
                let cfg = TurntableConfig {
                    asset_name: (*name).to_owned(),
                    angles: parse_count(rest.first(), "angles", defaults.angles)?,
                    ..defaults
                };
                let out = lookdev_turntable::render_lookdev_turntable(&cfg, db)?;
                self.mode_status = format!(
                    "Lookdev turntable {}: {} angles",
                    out.asset_name,
                    out.frames.len()
                );
                Ok(format!(
                    "contact_sheet={};manifest={};angles={};distinct={}",
                    out.contact_sheet_uri,
                    out.manifest_uri,
                    out.frames.len(),
                    out.all_angles_distinct
                ))
            }
            ["lookdev_turntable", ..] => Err("usage: lookdev_turntable <name> [angles]".into()),
            ["dev_intel_snapshot", name, symbols @ ..] => {
                let folder = self
                    .project_path()
                    .and_then(|p| p.parent().map(Path::to_path_buf))
                    .unwrap_or_else(|| std::path::PathBuf::from("."));
                let req = DevIntelRequest {
                    project_name: (*name).to_owned(),
                    files: project_sources(&folder),
                    symbol_queries: symbols.iter().map(|s| (*s).to_owned()).collect(),
                    frame_budget_ms: DEV_INTEL_FRAME_BUDGET_MS,
                    span_samples: self.iw5_bridge_spans.clone(),
                };
                let db = &mut self.workspace.context.doc.db;
                let out = dev_intel_bridge::run_dev_intel_snapshot(&req, db)?;
                self.mode_status = format!(
                    "Dev intel {}: {} files, {} bridge runs",
                    out.project_name, out.file_count, out.profiler.frame_count
                );
                Ok(format!(
                    "json={};summary={};files={};definitions={};frames={};overrun={}",
                    out.json_uri,
                    out.summary_uri,
                    out.file_count,
                    out.total_definitions,
                    out.profiler.frame_count,
                    out.profiler.budget_overrun
                ))
            }
            ["dev_intel_snapshot"] => Err("usage: dev_intel_snapshot <name> [symbol...]".into()),
            ["media_mograph", name, title @ ..] if !title.is_empty() => {
                let spec = MographSequenceSpec {
                    sequence_name: (*name).to_owned(),
                    title_text: title.join(" "),
                    subtitle_text: String::new(),
                    width: 320,
                    height: 180,
                    fps: 24,
                    frame_count: 8,
                    bg_rgba: [12, 18, 28, 255],
                    accent_rgba: [244, 128, 32, 255],
                };
                let out = media_mograph_bridge::render_mograph_sequence(&spec, db)?;
                self.mode_status =
                    format!("Mograph {}: {} frames", out.sequence_name, out.frame_count);
                Ok(format!(
                    "manifest={};frames={};keyframes={};hash={:016x}",
                    out.manifest_uri,
                    out.frame_count,
                    out.keyframe_pngs.len(),
                    out.sequence_hash
                ))
            }
            ["media_mograph", ..] => Err("usage: media_mograph <name> <title...>".into()),
            _ => Err(format!("unknown IW5 verb '{}'", tokens.join(" "))),
        }
    }

    /// Loads and validates a `forge.workflow.v1` manifest, compiles it into
    /// script lines and runs each step through the script interpreter.
    ///
    /// A workflow that itself calls `workflow_run` is refused before any step
    /// runs. After each step every URI it declares in `produces` must be in
    /// the asset DB, or the run stops with that step's id.
    pub(crate) fn workflow_run_command(
        &mut self,
        tokens: &[&str],
        out: &mut studio_shell::ScriptOutput,
    ) -> Result<String, String> {
        let [_, path] = tokens else {
            return Err("usage: workflow_run <manifest.json>".into());
        };
        let manifest =
            WorkflowManifest::from_path(Path::new(path)).map_err(|e| format!("workflow: {e}"))?;
        let script = manifest
            .compile_script()
            .map_err(|e| format!("workflow: {e}"))?;
        let order = manifest
            .execution_order()
            .map_err(|e| format!("workflow: {e}"))?;
        let commands: Vec<&str> = script
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .collect();
        if commands.len() != order.len() {
            return Err(format!(
                "workflow: compiled {} commands for {} steps",
                commands.len(),
                order.len()
            ));
        }
        if let Some(step) = order
            .iter()
            .find(|s| crate::iw6_script::is_workflow_verb(&s.verb))
        {
            return Err(format!(
                "workflow: step '{}' may not nest {}",
                step.id, step.verb
            ));
        }
        let mut produced = 0usize;
        for (step, command) in order.iter().zip(commands) {
            let sub = self
                .run_script_text(command)
                .map_err(|e| format!("workflow step '{}': {e}", step.id))?;
            out.executed_commands += sub.executed_commands;
            out.queries.extend(sub.queries);
            for uri in &step.produces {
                if self.workspace.context.doc.db.get_by_uri(uri).is_none() {
                    return Err(format!(
                        "workflow step '{}' did not produce '{uri}'",
                        step.id
                    ));
                }
                produced += 1;
            }
        }
        self.mode_status = format!(
            "Workflow '{}': {} steps, {produced} artifacts",
            manifest.name,
            order.len()
        );
        Ok(format!(
            "name={};steps={};produced={produced}",
            manifest.name.replace([',', ';'], "_"),
            order.len()
        ))
    }

    /// `query project_docs`: the managed document count and the dirty digest
    /// of the IW5 Audio and Geo documents (`none` when untouched).
    pub(crate) fn project_docs_query(&self) -> Result<String, String> {
        let audio = project_docs::audio_daw::dirty_digest(self)?;
        let geo = project_docs::geo_scene::dirty_digest(self)?;
        Ok(format!(
            "managed={};audio_daw={};geo_scene={}",
            project_docs::MANAGED_DOC_KEYS.len(),
            audio.as_deref().unwrap_or("none"),
            geo.as_deref().unwrap_or("none")
        ))
    }
}
