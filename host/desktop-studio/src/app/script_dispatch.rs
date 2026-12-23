//! Studio `.bs` script dispatch: [`DesktopStudioApp::run_script_text`] looks up
//! each line's verb in the [`verb_registry`], tokenizes the line and routes it to
//! the handler of the verb's area. The headless script file runners live here too.
//!
//! Lines are tokenized by [`script_lexer`], except where the text after the verb
//! has always been taken as written:
//!
//! - Verbs that end in free text (`create_asset`, `build_level`, `media_mograph`,
//!   `asset_gen_generate`) keep quotes and `#` as part of that text.
//! - Study, EDA and model verbs that end in a path, `daw_import` and `daw_export`
//!   take the rest of the line as that path, spaces included, unless it starts
//!   with a quote.
//!
//! `help` and `query` answer even while the level editor or study panel holds
//! the script.

use std::borrow::Cow;
use std::path::Path;

use live_link::level::LevelBiome;

use crate::app::package::StudioCliInputs;
use crate::background_actions::{BackgroundAction, MeshFormat};
use crate::bridge_support::is_windows_reserved_name;
use crate::cad_fem_bridge::StructuralMaterialSpec;
use crate::cad_workspace::OcctBrepPreset;
use crate::image_import::default_decode_limits;
use crate::iw6_script::{parse_f64, safe_name};
use crate::live_script::{LiveOutput, LiveRun};
use crate::modes_ui::ViewportMaterial;
use crate::msh_study::{self, BoxSide, LengthUnit, Load, MshStudySpec, Region, Support};
use crate::script_lexer::{self, LexError};
use crate::studio_shell::{self, ScriptOutput, StudioId};
use crate::verb_registry::{self, VerbArea, VerbSpec};
use crate::{
    DesktopStudioApp, iw5_script, iw6_script, iw7_script, iw8_script, live_script, session,
};

/// The elastic study of an imported `.msh` file. The other `VerbArea::Live`
/// verbs belong to [`live_script`].
pub(crate) const MSH_STUDY_VERB: &str = "sim_live_msh";

/// Areas that report their own unregistered verbs, by verb prefix. Any other
/// unregistered verb is reported by the workspace shell.
const VERB_FAMILIES: &[(&str, VerbArea)] = &[
    ("study_", VerbArea::Study),
    ("eda_", VerbArea::Eda),
    ("model_", VerbArea::Model),
    ("daw_", VerbArea::Daw),
    ("asset_gen_", VerbArea::AssetGen),
    ("math_graph_", VerbArea::MathGraph),
    ("graph_", VerbArea::MaterialGraph),
];

/// `query <subject>` lines answered outside the workspace shell.
const QUERY_SUBJECTS: &[(&str, VerbArea)] = &[
    ("study", VerbArea::Study),
    ("eda", VerbArea::Eda),
    ("eda_doc", VerbArea::Eda),
    ("model", VerbArea::Model),
    ("daw", VerbArea::Daw),
    ("asset_gen", VerbArea::AssetGen),
    ("asset_gen_panel", VerbArea::AssetGen),
    ("math_graph", VerbArea::MathGraph),
    ("graph", VerbArea::MaterialGraph),
    ("project", VerbArea::Project),
    ("project_docs", VerbArea::Project),
    ("artifacts", VerbArea::Live),
    ("viewport", VerbArea::Viewport),
    ("biome", VerbArea::Level),
    ("nodegraph", VerbArea::Level),
];

// Dispatch sends a bridge verb to the handler of its registered area, so a verb
// a bridge handles but the registry lacks or misfiles fails the build.
const _: () = {
    assert!(all_registered(
        iw5_script::IW5_BRIDGE_VERBS,
        VerbArea::Iw5Bridge
    ));
    assert!(all_registered(
        iw6_script::IW6_BRIDGE_VERBS,
        VerbArea::Iw6Bridge
    ));
    assert!(all_registered(
        iw7_script::IW7_BRIDGE_VERBS,
        VerbArea::Iw7Bridge
    ));
    assert!(all_registered(live_script::LIVE_VERBS, VerbArea::Live));
};

const fn all_registered(names: &[&str], area: VerbArea) -> bool {
    let mut n = 0;
    while n < names.len() {
        let mut v = 0;
        loop {
            if v == verb_registry::VERBS.len() {
                return false;
            }
            let spec = &verb_registry::VERBS[v];
            if spec.area as u8 == area as u8 && same_text(spec.name, names[n]) {
                break;
            }
            v += 1;
        }
        n += 1;
    }
    true
}

const fn same_text(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// The area whose handler runs `tokens`.
fn area_of(spec: Option<&VerbSpec>, tokens: &[&str]) -> VerbArea {
    if let ["query", subject] = tokens {
        return QUERY_SUBJECTS
            .iter()
            .find(|(name, _)| name == subject)
            .map_or(VerbArea::Shell, |&(_, area)| area);
    }
    spec.map_or_else(|| family_of(tokens[0]), |spec| spec.area)
}

fn family_of(verb: &str) -> VerbArea {
    VERB_FAMILIES
        .iter()
        .find(|(prefix, _)| verb.starts_with(prefix))
        .map_or(VerbArea::Shell, |&(_, area)| area)
}

/// The verb's last argument is free text, such as `<payload...>`.
fn ends_in_free_text(spec: &VerbSpec) -> bool {
    spec.usage.ends_with("...>")
}

/// The verb's handler takes the rest of the line as one path.
fn ends_in_line_path(spec: &VerbSpec) -> bool {
    let takes_line = matches!(spec.area, VerbArea::Study | VerbArea::Eda | VerbArea::Model)
        || matches!(spec.name, "daw_import" | "daw_export");
    takes_line
        && ["<path>", "[path]", "<dir>", "[dir]"]
            .iter()
            .any(|arg| spec.usage.ends_with(arg))
}

/// The verb's handler reads a name with spaces between the verb and its last
/// argument.
fn takes_spaced_name(spec: &VerbSpec) -> bool {
    matches!(spec.name, "daw_track_gain" | "daw_track_mute")
}

/// Splits a non-blank line into the verb and its arguments.
fn tokenize<'a>(raw: &'a str, spec: Option<&VerbSpec>) -> Result<Vec<Cow<'a, str>>, LexError> {
    let mut words = raw.split_whitespace();
    let as_written = match spec {
        // The handler reports an unregistered verb, whatever follows it.
        None => true,
        Some(spec) if ends_in_free_text(spec) => true,
        Some(spec) if ends_in_line_path(spec) => !words
            .nth(1)
            .is_some_and(|path| path.starts_with(['"', '\''])),
        Some(_) => false,
    };
    if as_written {
        return Ok(raw.split_whitespace().map(Cow::Borrowed).collect());
    }
    let tokens = script_lexer::tokenize(raw)?;
    Ok(tokens.into_iter().map(Cow::Owned).collect())
}

/// The line for a handler that splits its own arguments. Fails when an unquoted
/// argument would not survive that split.
fn handler_line<'a>(
    line: &'a str,
    tokens: &[&str],
    spec: Option<&VerbSpec>,
) -> Result<Cow<'a, str>, String> {
    if line.split_whitespace().eq(tokens.iter().copied()) {
        return Ok(Cow::Borrowed(line));
    }
    let verb = tokens[0];
    if let Some(spec) = spec.filter(|spec| ends_in_line_path(spec)) {
        return match tokens {
            [_, path] if !path.is_empty() && path.trim() == *path => {
                Ok(Cow::Owned(format!("{verb} {path}")))
            }
            _ => Err(format!("usage: {}", spec.usage)),
        };
    }
    if let [_, name, value] = tokens
        && spec.is_some_and(takes_spaced_name)
        && !name.is_empty()
        && name.trim() == *name
        && !value.is_empty()
        && !value.contains(char::is_whitespace)
    {
        return Ok(Cow::Owned(format!("{verb} {name} {value}")));
    }
    match tokens
        .iter()
        .find(|token| token.is_empty() || token.contains(char::is_whitespace))
    {
        Some(token) => Err(format!(
            "{verb} does not accept the empty or spaced argument '{token}'"
        )),
        None => Ok(Cow::Owned(tokens.join(" "))),
    }
}

/// One tokenized script line.
struct ScriptLine<'a> {
    number: usize,
    /// The trimmed source text.
    text: &'a str,
    /// The verb and its arguments, never empty.
    tokens: &'a [&'a str],
    spec: Option<&'static VerbSpec>,
}

impl ScriptLine<'_> {
    fn error(&self, error: impl std::fmt::Display) -> String {
        format!("script line {}: {error}", self.number)
    }

    fn usage(&self) -> String {
        format!("usage: {}", self.spec.map_or("", |spec| spec.usage))
    }

    fn is_query(&self) -> bool {
        self.tokens[0] == "query"
    }

    /// The query subject, or the verb itself.
    fn reply_key(&self) -> String {
        self.tokens[usize::from(self.is_query())].into()
    }

    fn handler_line(&self) -> Result<Cow<'_, str>, String> {
        handler_line(self.text, self.tokens, self.spec).map_err(|e| self.error(e))
    }
}

impl DesktopStudioApp {
    pub fn run_script_text(&mut self, script: &str) -> Result<ScriptOutput, String> {
        self.flush_pending_paint()?;
        let mut out = ScriptOutput::default();
        for (idx, raw_line) in script.lines().enumerate() {
            let number = idx + 1;
            let text = raw_line.trim();
            if text.starts_with('#') {
                continue;
            }
            let Some(verb) = text.split_whitespace().next() else {
                continue;
            };
            let spec = verb_registry::find(verb);
            self.check_script_verb_allowed(verb, spec)
                .map_err(|e| format!("script line {number}: {e}"))?;
            let tokens =
                tokenize(raw_line, spec).map_err(|e| format!("script line {number}: {e}"))?;
            let tokens: Vec<&str> = tokens.iter().map(AsRef::as_ref).collect();
            let line = ScriptLine {
                number,
                text,
                tokens: &tokens,
                spec,
            };
            self.run_script_line(&line, &mut out)?;
            out.executed_commands += 1;
        }
        self.sync_active_studio_from_workspace_mode();
        self.verify_invariants()?;
        Ok(out)
    }

    /// The level editor and the study panel hold the script until it leaves them.
    fn check_script_verb_allowed(
        &self,
        verb: &str,
        spec: Option<&VerbSpec>,
    ) -> Result<(), &'static str> {
        if matches!(verb, "query" | "switch_mode" | "help") {
            return Ok(());
        }
        if self.showing_habit() {
            return Err("leave Level Editor first");
        }
        let area = spec.map_or_else(|| family_of(verb), |spec| spec.area);
        if area != VerbArea::Study && self.showing_study() {
            return Err("use study_hide to return to CAD first");
        }
        Ok(())
    }

    fn run_script_line(
        &mut self,
        line: &ScriptLine<'_>,
        out: &mut ScriptOutput,
    ) -> Result<(), String> {
        let tokens = line.tokens;
        let at = |e: String| line.error(e);
        // Editors with their own status line answer only queries in the output.
        let reply = match area_of(line.spec, tokens) {
            VerbArea::Study => {
                let reply = self.study_command(&line.handler_line()?).map_err(at)?;
                line.is_query().then_some(reply)
            }
            VerbArea::Eda => {
                let reply = self.eda_command(&line.handler_line()?).map_err(at)?;
                line.is_query().then_some(reply)
            }
            VerbArea::Model => {
                let reply = self.model_command(&line.handler_line()?).map_err(at)?;
                line.is_query().then_some(reply)
            }
            VerbArea::Daw => {
                let reply = self.daw_command(&line.handler_line()?).map_err(at)?;
                line.is_query().then_some(reply)
            }
            VerbArea::AssetGen => Some(self.asset_gen_command(tokens).map_err(at)?),
            VerbArea::MathGraph => self.math_graph_script(tokens).map_err(at)?,
            VerbArea::MaterialGraph => self.graph_script(tokens).map_err(at)?,
            VerbArea::Cad => Some(self.cad_part_verb(line).map_err(at)?),
            VerbArea::Image => Some(self.image_import_verb(line).map_err(at)?),
            VerbArea::Media => Some(self.media_verb(line).map_err(at)?),
            VerbArea::Iw5Bridge => Some(self.iw5_bridge_command(tokens).map_err(at)?),
            VerbArea::Iw6Bridge => Some(self.iw6_bridge_command(tokens).map_err(at)?),
            VerbArea::Iw7Bridge => Some(self.iw7_bridge_command(tokens).map_err(at)?),
            VerbArea::Iw8Bridge => Some(self.iw8_bridge_command(tokens).map_err(at)?),
            VerbArea::Live if tokens[0] == MSH_STUDY_VERB => {
                let run = prepare_msh_study(line).map_err(at)?;
                Some(self.run_live(run).map_err(at)?)
            }
            VerbArea::Live => Some(self.live_command(tokens).map_err(at)?),
            VerbArea::Viewport => Some(self.viewport_verb(line).map_err(at)?),
            VerbArea::Workflow => Some(self.run_workflow_verb(tokens, out).map_err(at)?),
            VerbArea::Project => {
                let reply = match tokens {
                    ["query", "project_docs"] => self.project_docs_query().map_err(at)?,
                    ["query", _] => self.project_command(tokens)?,
                    _ => self.project_command(tokens).map_err(at)?,
                };
                let key = match tokens {
                    ["query", "project_docs"] => "project_docs",
                    _ => "project",
                };
                out.queries.push((key.into(), reply));
                None
            }
            VerbArea::Session => return self.run_session_verb(line, out),
            VerbArea::Level => return self.run_level_verb(line, out),
            VerbArea::Shell => return self.run_shell_verb(line, out),
        };
        if let Some(reply) = reply {
            out.queries.push((line.reply_key(), reply));
        }
        Ok(())
    }

    fn cad_part_verb(&mut self, line: &ScriptLine<'_>) -> Result<String, String> {
        match line.tokens {
            ["cad_new", preset] => self.create_cad_part(OcctBrepPreset::from_name(preset)?)?,
            ["cad_dimensions"] => {
                let dimensions: Vec<_> = self
                    .cad_part_dimensions()?
                    .iter()
                    .map(|d| format!("{}={}", d.key, d.value_mm))
                    .collect();
                return Ok(dimensions.join(";"));
            }
            ["cad_edit", dimension, value] => {
                let value_mm = value
                    .parse()
                    .map_err(|_| format!("bad dimension value '{value}'"))?;
                self.edit_cad_part_dimension(dimension, value_mm)?;
            }
            ["cad_undo"] => self.undo_cad_part()?,
            ["cad_redo"] => self.redo_cad_part()?,
            ["cad_close"] => self.close_cad_part()?,
            _ => return Err(line.usage()),
        }
        Ok(self.mode_status.clone())
    }

    fn viewport_verb(&mut self, line: &ScriptLine<'_>) -> Result<String, String> {
        match line.tokens {
            ["query", _] => return Ok(self.viewport_report()),
            ["viewport_mesh", path] => {
                let path = Path::new(path);
                let is = |ext: &str| {
                    path.extension()
                        .is_some_and(|e| e.eq_ignore_ascii_case(ext))
                };
                let format = if is("obj") {
                    MeshFormat::Obj
                } else if is("glb") {
                    MeshFormat::Glb
                } else {
                    return Err(format!("{} is not an .obj or .glb file", path.display()));
                };
                self.import_mesh_from_prompt(format, path)?;
            }
            ["viewport_path_trace", state] => self.set_path_tracing(on_or_off(state)?)?,
            ["viewport_env", path] => self.load_viewport_environment(Path::new(path))?,
            ["viewport_env_clear"] => self.clear_viewport_environment()?,
            ["viewport_material", source] => {
                self.set_viewport_material(ViewportMaterial::parse(source)?)?;
            }
            _ => return Err(line.usage()),
        }
        Ok(self.mode_status.clone())
    }

    fn background_verb(&mut self, line: &ScriptLine<'_>) -> Result<String, String> {
        match line.tokens {
            ["background_jobs", state] => self.set_background_jobs(on_or_off(state)?),
            ["background_cancel", job] => {
                let (what, cancelled) = match *job {
                    "mesh" => ("mesh import", self.cancel_mesh_import()),
                    "mp4" => (
                        "MP4 export",
                        self.cancel_background_action(BackgroundAction::ExportMp4),
                    ),
                    "package" => (
                        "game package",
                        self.cancel_background_action(BackgroundAction::PackageGame),
                    ),
                    "fem" => (
                        "FEM solve",
                        self.cancel_background_action(BackgroundAction::SolveFem),
                    ),
                    _ => return Err(line.usage()),
                };
                if !cancelled {
                    return Err(format!("no {what} is running"));
                }
            }
            _ => return Err(line.usage()),
        }
        Ok(self.mode_status.clone())
    }

    fn image_import_verb(&mut self, line: &ScriptLine<'_>) -> Result<String, String> {
        self.mode_status = match line.tokens {
            ["image_import", path] => {
                let layer = self
                    .import_image_file(Path::new(path), &default_decode_limits())
                    .map_err(|e| e.to_string())?;
                format!(
                    "Imported {} '{}' as layer {} ({}x{})",
                    layer.format.label(),
                    layer.layer_name,
                    layer.layer_index,
                    layer.width,
                    layer.height
                )
            }
            ["image_import_undo"] => {
                let layer = self.undo_image_import().map_err(|e| e.to_string())?;
                format!("Removed imported layer '{}'", layer.name)
            }
            _ => return Err(line.usage()),
        };
        Ok(self.mode_status.clone())
    }

    fn media_verb(&mut self, line: &ScriptLine<'_>) -> Result<String, String> {
        let clip_id = |text: &str| {
            text.parse::<u32>()
                .map_err(|_| format!("bad clip id '{text}'"))
        };
        match line.tokens {
            ["media_deliver", ..] => self.deliver_media_movie(line.tokens),
            ["media_footage"] => Ok(self.media_footage_report()),
            ["media_bind", id, path] => {
                let info = self.bind_media_clip(clip_id(id)?, Path::new(path))?;
                let mut reply = format!("clip={id};codec={}", info.codec);
                if let Some((width, height)) = info.size {
                    reply.push_str(&format!(";size={width}x{height}"));
                }
                if let Some(rate) = info.sample_rate {
                    reply.push_str(&format!(";sample_rate={rate}"));
                }
                if let Some(seconds) = info.duration_sec {
                    reply.push_str(&format!(";seconds={seconds:.3}"));
                }
                Ok(reply)
            }
            ["media_unbind", id] => {
                let was_bound = self.unbind_media_clip(clip_id(id)?)?;
                Ok(format!("clip={id};was_bound={was_bound}"))
            }
            _ => Err(line.usage()),
        }
    }

    fn run_workflow_verb(
        &mut self,
        tokens: &[&str],
        out: &mut ScriptOutput,
    ) -> Result<String, String> {
        // `workflow_diff` with a name is the IW8 graded diff.
        if iw8_script::is_iw8_workflow_command(tokens) {
            self.iw8_workflow_command(tokens)
        } else if iw7_script::IW7_WORKFLOW_VERBS.contains(&tokens[0]) {
            self.iw7_workflow_command(tokens, out)
        } else if iw6_script::IW6_WORKFLOW_VERBS.contains(&tokens[0]) {
            self.iw6_workflow_command(tokens, out)
        } else if tokens[0] == iw5_script::WORKFLOW_RUN_VERB {
            self.workflow_run_command(tokens, out)
        } else {
            Err(format!("no handler for workflow verb '{}'", tokens[0]))
        }
    }

    fn run_shell_verb(
        &mut self,
        line: &ScriptLine<'_>,
        out: &mut ScriptOutput,
    ) -> Result<(), String> {
        if line.tokens[0] == "help" {
            let text = match line.tokens {
                [_] => verb_registry::help(None),
                [_, topic] => verb_registry::help(Some(topic)),
                _ => Err(line.usage()),
            };
            out.queries
                .push(("help".into(), text.map_err(|e| line.error(e))?));
            return Ok(());
        }
        if matches!(line.tokens[0], "background_jobs" | "background_cancel") {
            let reply = self.background_verb(line).map_err(|e| line.error(e))?;
            out.queries.push((line.reply_key(), reply));
            return Ok(());
        }
        // EDA and Sim publish through the same provider as the UI, not the
        // shell's preset.
        if let ["run_studio", name] = line.tokens
            && let Some(studio) = provider_studio(name)
        {
            self.select_studio(studio);
            return self
                .run_active_preset()
                .map(drop)
                .map_err(|e| line.error(e));
        }
        let sub = studio_shell::exec_script(&mut self.workspace, &line.handler_line()?)
            .map_err(|e| line.error(e))?;
        self.sync_active_studio_from_workspace_mode();
        out.queries.extend(sub.queries);
        Ok(())
    }

    fn run_session_verb(
        &mut self,
        line: &ScriptLine<'_>,
        out: &mut ScriptOutput,
    ) -> Result<(), String> {
        match line.tokens {
            ["load_session", path] => self.load_session_from_path(Path::new(path)).map(drop),
            ["checkpoint_session", path] => {
                let mut recovery = session::recovery::Recovery::new(Path::new(path));
                recovery.checkpoint(self)?;
                let copy = recovery.path().ok_or("missing recovery copy")?;
                out.queries
                    .push(("checkpoint".into(), copy.display().to_string()));
                Ok(())
            }
            ["save_session", path] => self.save_session_to_path(Path::new(path)),
            ["save_session", ..] => Err(line.error("usage: save_session <path>")),
            // Scripts have always seen the other two reported as unknown commands.
            [verb, ..] => Err(line.error(format!("script line 1: unknown command '{verb}'"))),
            [] => Ok(()),
        }
    }

    fn run_level_verb(
        &mut self,
        line: &ScriptLine<'_>,
        out: &mut ScriptOutput,
    ) -> Result<(), String> {
        match line.tokens {
            ["query", "biome"] => {
                out.queries
                    .push(("biome".into(), self.active_biome.as_str().to_string()));
            }
            ["query", "nodegraph"] => {
                let summary = format!(
                    "blend={:.2};solid={:.2};evals={}",
                    self.proc_graph.blend_factor(),
                    self.proc_graph.solid_luma(),
                    self.proc_graph.eval_calls()
                );
                out.queries.push(("nodegraph".into(), summary));
            }
            ["set_biome", biome] => {
                self.active_biome = LevelBiome::parse(biome).map_err(|e| line.error(e))?;
                self.apply_biome_palette();
            }
            ["set_nodegraph", blend, solid] => self.set_nodegraph(line, blend, solid)?,
            ["package_game", dir] => {
                self.export_portable_game_package(Path::new(dir), None)?;
            }
            _ => {
                return Err(line.error(line.usage()));
            }
        }
        Ok(())
    }

    fn set_nodegraph(
        &mut self,
        line: &ScriptLine<'_>,
        blend: &str,
        solid: &str,
    ) -> Result<(), String> {
        let number = |what: &str, text: &str| -> Result<f64, String> {
            text.parse()
                .map_err(|_| line.error(format!("bad {what} '{text}'")))
        };
        let blend = number("blend", blend)?;
        let solid = number("solid", solid)?;
        self.check_graph_edit()?;
        if !blend.is_finite() || !solid.is_finite() {
            return Err(line.error("nonfinite graph parameters"));
        }
        if self.proc_graph.authored {
            let graph = &mut self.proc_graph;
            if !(0.0..=1.0).contains(&blend) || !(0.0..=1.0).contains(&solid) {
                return Err(line.error("graph parameters outside [0,1]"));
            }
            graph
                .document
                .edit(|e| {
                    e.set_param(
                        graph.blend_node,
                        "factor",
                        nodegraph::value::Value::F64(blend),
                    )?;
                    e.set_param(
                        graph.solid_node,
                        "value",
                        nodegraph::value::Value::F64(solid),
                    )
                })
                .map_err(|e| line.error(e))?;
        } else {
            self.proc_graph.set_blend_factor(blend)?;
            self.proc_graph.set_solid_luma(solid)?;
        }
        self.refresh_canvas_from_proc_graph(&format!(
            "nodegraph B={:.2} S={:.2}",
            self.proc_graph.blend_factor(),
            self.proc_graph.solid_luma()
        ))?;
        self.sync_active_studio_from_workspace_mode();
        Ok(())
    }
}

fn on_or_off(text: &str) -> Result<bool, String> {
    match text {
        "on" => Ok(true),
        "off" => Ok(false),
        _ => Err(format!("bad setting '{text}' (expected on|off)")),
    }
}

/// The elastic study of a `.msh` file. The mesh is read on the worker.
fn prepare_msh_study(line: &ScriptLine<'_>) -> Result<LiveRun, String> {
    let [_, name, path, material, args @ ..] = line.tokens else {
        return Err(line.usage());
    };
    let name = safe_name(name, "name")?;
    if name.starts_with('-') || is_windows_reserved_name(name) {
        return Err(format!(
            "bad name '{name}' (reserved, or starts with a dash)"
        ));
    }
    let material = match *material {
        "steel" => StructuralMaterialSpec::steel_1018(),
        "aluminum" => StructuralMaterialSpec::aluminum_6061(),
        "titanium" => StructuralMaterialSpec::titanium_ti6al4v(),
        _ => {
            return Err(format!(
                "bad material '{material}' (expected steel|aluminum|titanium)"
            ));
        }
    };
    let side = |text: &str| {
        BoxSide::parse(text)
            .map(Region::Side)
            .map_err(|e| e.to_string())
    };
    let mut unit = None;
    let (mut supports, mut loads) = (Vec::new(), Vec::new());
    for arg in args {
        let (key, value) = arg.split_once('=').ok_or_else(|| {
            format!("bad argument '{arg}' (expected unit=mm, fix=side or side=fx:fy:fz)")
        })?;
        match key {
            "unit" => {
                let parsed = LengthUnit::parse(value).map_err(|e| e.to_string())?;
                if unit.replace(parsed).is_some() {
                    return Err("'unit' is given twice".into());
                }
            }
            "fix" => supports.push(Support::clamp(format!("fix_{value}"), side(value)?)),
            _ => {
                let force = value
                    .split(':')
                    .map(|axis| parse_f64(axis, "force"))
                    .collect::<Result<Vec<_>, _>>()?;
                loads.push(Load {
                    name: format!("load_{key}"),
                    region: side(key)?,
                    force_n: force.try_into().map_err(|_| {
                        format!("bad force '{value}' (expected fx:fy:fz in newtons)")
                    })?,
                });
            }
        }
    }
    let spec = MshStudySpec {
        name: name.to_owned(),
        // Guessing here would scale every result.
        length_unit: unit.ok_or("a .msh file has no length unit: add unit=m or unit=mm")?,
        reorient_inverted: true,
        material_name: material.name,
        youngs_pa: material.youngs_pa,
        poisson: material.poisson,
        supports,
        loads,
    };
    spec.validate().map_err(|e| e.to_string())?;
    let path = std::path::absolute(path).map_err(|e| format!("bad mesh path '{path}': {e}"))?;
    if !path.is_file() {
        return Err(format!("No MSH file at {}", path.display()));
    }
    Ok(LiveRun {
        area: "msh",
        name: name.to_owned(),
        bridge: Box::new(move |ctx, dir, db| {
            ctx.live_step(0.1, "loading and solving the MSH study")?;
            let out =
                msh_study::run_msh_file_study(&path, &spec, dir, db).map_err(|e| e.to_string())?;
            ctx.live_step(0.8, "collecting MSH results")?;
            let solution = &out.solution;
            Ok(LiveOutput {
                reply: format!(
                    "report={};mesh={};tets={};max_displacement_mm={:.6};peak_mpa={:.3}",
                    out.report.uri,
                    out.result_mesh.uri,
                    solution.mesh.tets.len(),
                    solution.max_displacement_m * 1e3,
                    solution.peak_von_mises_pa / 1e6
                ),
                status: out.status,
                files: vec![
                    (out.report.uri, out.report.path),
                    (out.result_mesh.uri, out.result_mesh.path),
                ],
            })
        }),
    })
}

fn provider_studio(name: &str) -> Option<StudioId> {
    match name.to_ascii_lowercase().as_str() {
        "eda" => Some(StudioId::Eda),
        "sim" | "sim_analysis" => Some(StudioId::SimAnalysis),
        _ => None,
    }
}

/// Executes a headless `.bs` studio automation script against a fresh `DesktopStudioApp`.
pub fn run_studio_script_file(path: &Path) -> Result<String, String> {
    run_studio_script_file_with_inputs(path, StudioCliInputs::default())
}

/// Like [`run_studio_script_file`], after loading the CLI project inputs.
/// `project_save` in the script then writes back to `--session`.
pub fn run_studio_script_file_with_inputs(
    path: &Path,
    inputs: StudioCliInputs<'_>,
) -> Result<String, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read script {}: {e}", path.display()))?;
    let mut app = DesktopStudioApp::new();
    app.load_cli_inputs(inputs)?;
    let out = app.run_script_text(&text)?;
    let queries: Vec<String> = out
        .queries
        .into_iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    Ok(format!(
        "script_ok cmds={} core_copies={} queries=[{}]",
        out.executed_commands,
        app.workspace.context.core_copies,
        queries.join(",")
    ))
}
