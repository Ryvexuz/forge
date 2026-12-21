//! Studio `.bs` script dispatch: the per-line verb routing in
//! [`DesktopStudioApp::run_script_text`] and the headless script file runners.

use std::path::Path;

use live_link::level::LevelBiome;

use crate::app::package::StudioCliInputs;
use crate::studio_shell::{self, StudioId};
use crate::{DesktopStudioApp, iw5_script, iw6_script, iw7_script, iw8_script, session};

impl DesktopStudioApp {
    pub fn run_script_text(&mut self, script: &str) -> Result<studio_shell::ScriptOutput, String> {
        let mut out = studio_shell::ScriptOutput::default();
        for (idx, raw_line) in script.lines().enumerate() {
            let line_no = idx + 1;
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let tokens: Vec<&str> = line.split_whitespace().collect();
            if self.showing_habit() && !matches!(tokens[0], "query" | "switch_mode") {
                return Err(format!("script line {line_no}: leave Level Editor first"));
            }
            if tokens[0].starts_with("study_") || tokens == ["query", "study"] {
                let reply = self
                    .study_command(line)
                    .map_err(|e| format!("script line {line_no}: {e}"))?;
                if tokens[0] == "query" {
                    out.queries.push(("study".into(), reply));
                }
                out.executed_commands += 1;
                continue;
            }
            if self.showing_study() && !matches!(tokens[0], "query" | "switch_mode") {
                return Err(format!(
                    "script line {line_no}: use study_hide to return to CAD first"
                ));
            }
            if iw8_script::bridge_verb(tokens[0]).is_some() {
                let reply = self
                    .iw8_bridge_command(&tokens)
                    .map_err(|e| format!("script line {line_no}: {e}"))?;
                out.queries.push((tokens[0].into(), reply));
                out.executed_commands += 1;
                continue;
            }
            if iw8_script::is_iw8_workflow_command(&tokens) {
                let reply = self
                    .iw8_workflow_command(&tokens)
                    .map_err(|e| format!("script line {line_no}: {e}"))?;
                out.queries.push((tokens[0].into(), reply));
                out.executed_commands += 1;
                continue;
            }
            if iw6_script::IW6_BRIDGE_VERBS.contains(&tokens[0]) {
                let reply = self
                    .iw6_bridge_command(&tokens)
                    .map_err(|e| format!("script line {line_no}: {e}"))?;
                out.queries.push((tokens[0].into(), reply));
                out.executed_commands += 1;
                continue;
            }
            if iw6_script::IW6_WORKFLOW_VERBS.contains(&tokens[0]) {
                let reply = self
                    .iw6_workflow_command(&tokens, &mut out)
                    .map_err(|e| format!("script line {line_no}: {e}"))?;
                out.queries.push((tokens[0].into(), reply));
                out.executed_commands += 1;
                continue;
            }
            if iw7_script::IW7_BRIDGE_VERBS.contains(&tokens[0]) {
                let reply = self
                    .iw7_bridge_command(&tokens)
                    .map_err(|e| format!("script line {line_no}: {e}"))?;
                out.queries.push((tokens[0].into(), reply));
                out.executed_commands += 1;
                continue;
            }
            if iw7_script::IW7_WORKFLOW_VERBS.contains(&tokens[0]) {
                let reply = self
                    .iw7_workflow_command(&tokens, &mut out)
                    .map_err(|e| format!("script line {line_no}: {e}"))?;
                out.queries.push((tokens[0].into(), reply));
                out.executed_commands += 1;
                continue;
            }
            if tokens[0].starts_with("eda_")
                || tokens == ["query", "eda"]
                || tokens == ["query", "eda_doc"]
            {
                let reply = self
                    .eda_command(line)
                    .map_err(|e| format!("script line {line_no}: {e}"))?;
                if tokens[0] == "query" {
                    let key = if tokens.get(1) == Some(&"eda_doc") {
                        "eda_doc"
                    } else {
                        "eda"
                    };
                    out.queries.push((key.into(), reply));
                }
                out.executed_commands += 1;
                continue;
            }
            if tokens.len() == 2
                && tokens[0] == "run_studio"
                && tokens[1].eq_ignore_ascii_case("eda")
            {
                self.select_studio(StudioId::Eda);
                self.run_active_preset()
                    .map_err(|e| format!("script line {line_no}: {e}"))?;
                out.executed_commands += 1;
                continue;
            }
            if tokens[0].starts_with("model_") || tokens == ["query", "model"] {
                let reply = self
                    .model_command(line)
                    .map_err(|e| format!("script line {line_no}: {e}"))?;
                if tokens[0] == "query" {
                    out.queries.push(("model".into(), reply));
                }
                out.executed_commands += 1;
                continue;
            }
            if tokens[0].starts_with("daw_") || tokens == ["query", "daw"] {
                let reply = self
                    .daw_command(line)
                    .map_err(|e| format!("script line {line_no}: {e}"))?;
                if tokens[0] == "query" {
                    out.queries.push(("daw".into(), reply));
                }
                out.executed_commands += 1;
                continue;
            }
            if tokens[0].starts_with("asset_gen_")
                || tokens == ["query", "asset_gen"]
                || tokens == ["query", "asset_gen_panel"]
            {
                let reply = self
                    .asset_gen_command(&tokens)
                    .map_err(|e| format!("script line {line_no}: {e}"))?;
                let key = if tokens[0] == "query" {
                    tokens[1]
                } else {
                    tokens[0]
                };
                out.queries.push((key.into(), reply));
                out.executed_commands += 1;
                continue;
            }
            if tokens[0].starts_with("math_graph_") || tokens == ["query", "math_graph"] {
                if let Some(reply) = self
                    .math_graph_script(&tokens)
                    .map_err(|e| format!("script line {line_no}: {e}"))?
                {
                    let key = if tokens[0] == "query" {
                        "math_graph"
                    } else {
                        tokens[0]
                    };
                    out.queries.push((key.into(), reply));
                }
                out.executed_commands += 1;
                continue;
            }
            if iw5_script::IW5_BRIDGE_VERBS.contains(&tokens[0]) {
                let reply = self
                    .iw5_bridge_command(&tokens)
                    .map_err(|e| format!("script line {line_no}: {e}"))?;
                out.queries.push((tokens[0].into(), reply));
                out.executed_commands += 1;
                continue;
            }
            if tokens[0] == iw5_script::WORKFLOW_RUN_VERB {
                let reply = self
                    .workflow_run_command(&tokens, &mut out)
                    .map_err(|e| format!("script line {line_no}: {e}"))?;
                out.queries.push((tokens[0].into(), reply));
                out.executed_commands += 1;
                continue;
            }
            if tokens == ["query", "project_docs"] {
                let reply = self
                    .project_docs_query()
                    .map_err(|e| format!("script line {line_no}: {e}"))?;
                out.queries.push(("project_docs".into(), reply));
                out.executed_commands += 1;
                continue;
            }
            if tokens[0] == "media_deliver" {
                let reply = self
                    .media_deliver_command(&tokens)
                    .map_err(|e| format!("script line {line_no}: {e}"))?;
                out.queries.push(("media_deliver".into(), reply));
                out.executed_commands += 1;
                continue;
            }
            if tokens[0].starts_with("graph_") || tokens == ["query", "graph"] {
                if let Some(result) = self
                    .graph_script(&tokens)
                    .map_err(|e| format!("script line {line_no}: {e}"))?
                {
                    out.queries.push((
                        if tokens[0] == "query" {
                            "graph"
                        } else {
                            tokens[0]
                        }
                        .into(),
                        result,
                    ));
                }
                out.executed_commands += 1;
                continue;
            }
            match tokens[0] {
                "load_session" if tokens.len() == 2 => {
                    self.load_session_from_path(Path::new(tokens[1]))?;
                    out.executed_commands += 1;
                }
                "project_new" | "project_open" | "project_save" | "project_save_as"
                | "save_workspace" => {
                    let reply = self
                        .project_command(&tokens)
                        .map_err(|e| format!("script line {line_no}: {e}"))?;
                    out.queries.push(("project".into(), reply));
                    out.executed_commands += 1;
                }
                "query" if tokens == ["query", "project"] => {
                    let reply = self.project_command(&tokens)?;
                    out.queries.push(("project".into(), reply));
                    out.executed_commands += 1;
                }
                "checkpoint_session" if tokens.len() == 2 => {
                    let mut recovery = session::recovery::Recovery::new(Path::new(tokens[1]));
                    recovery.checkpoint(self)?;
                    let copy = recovery.path().ok_or("missing recovery copy")?;
                    out.queries
                        .push(("checkpoint".into(), copy.display().to_string()));
                    out.executed_commands += 1;
                }
                "set_biome" => {
                    if tokens.len() != 2 {
                        return Err(format!(
                            "script line {line_no}: usage: set_biome <alpine|forest|volcanic>"
                        ));
                    }
                    let biome = LevelBiome::parse(tokens[1])
                        .map_err(|e| format!("script line {line_no}: {e}"))?;
                    self.active_biome = biome;
                    self.apply_biome_palette();
                    out.executed_commands += 1;
                }
                "set_nodegraph" => {
                    if tokens.len() != 3 {
                        return Err(format!(
                            "script line {line_no}: usage: set_nodegraph <blend> <solid>"
                        ));
                    }
                    let blend: f64 = tokens[1]
                        .parse()
                        .map_err(|_| format!("script line {line_no}: bad blend '{}'", tokens[1]))?;
                    let solid: f64 = tokens[2]
                        .parse()
                        .map_err(|_| format!("script line {line_no}: bad solid '{}'", tokens[2]))?;
                    self.check_graph_edit()?;
                    if !blend.is_finite() || !solid.is_finite() {
                        return Err(format!("script line {line_no}: nonfinite graph parameters"));
                    }
                    if self.proc_graph.authored {
                        let graph = &mut self.proc_graph;
                        if !(0.0..=1.0).contains(&blend) || !(0.0..=1.0).contains(&solid) {
                            return Err(format!(
                                "script line {line_no}: graph parameters outside [0,1]"
                            ));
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
                            .map_err(|e| format!("script line {line_no}: {e}"))?;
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
                    out.executed_commands += 1;
                }
                "save_session" => {
                    if tokens.len() != 2 {
                        return Err(format!("script line {line_no}: usage: save_session <path>"));
                    }
                    self.save_session_to_path(Path::new(tokens[1]))?;
                    out.executed_commands += 1;
                }
                "package_game" => {
                    if tokens.len() != 2 {
                        return Err(format!("script line {line_no}: usage: package_game <dir>"));
                    }
                    let _ = self.export_portable_game_package(Path::new(tokens[1]), None)?;
                    out.executed_commands += 1;
                }
                "query" if tokens.len() == 2 && tokens[1] == "biome" => {
                    out.queries
                        .push(("biome".to_string(), self.active_biome.as_str().to_string()));
                    out.executed_commands += 1;
                }
                "query" if tokens.len() == 2 && tokens[1] == "nodegraph" => {
                    let summary = format!(
                        "blend={:.2};solid={:.2};evals={}",
                        self.proc_graph.blend_factor(),
                        self.proc_graph.solid_luma(),
                        self.proc_graph.eval_calls()
                    );
                    out.queries.push(("nodegraph".to_string(), summary));
                    out.executed_commands += 1;
                }
                _ => {
                    let sub = studio_shell::exec_script(&mut self.workspace, line)
                        .map_err(|e| format!("script line {line_no}: {e}"))?;
                    self.sync_active_studio_from_workspace_mode();
                    out.executed_commands += sub.executed_commands;
                    out.queries.extend(sub.queries);
                }
            }
        }
        self.sync_active_studio_from_workspace_mode();
        self.verify_invariants()?;
        Ok(out)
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
