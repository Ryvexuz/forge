//! Command palette, document runs and background job controls.

use super::*;
use crate::app::script_dispatch::CommandOrigin;

impl DesktopStudioApp {
    /// Whether the command palette or the jobs panel has the keyboard.
    pub(crate) fn overlay_open(&self) -> bool {
        self.command_palette.is_open() || self.jobs_panel.is_open()
    }

    pub(crate) fn toggle_command_palette(&mut self) {
        if self.command_palette.is_open() {
            self.command_palette.close();
            return;
        }
        self.cancel_contact();
        self.jobs_panel.close();
        let bindings = self.active_bindings().clone();
        self.command_palette.set_hotkeys(&bindings);
        self.command_palette.toggle();
    }

    /// Opens the palette at the arguments of `verb`, with `args` typed in.
    pub(super) fn ask_for_arguments(&mut self, verb: &str, args: &str) -> Result<(), String> {
        self.command_palette.close();
        self.toggle_command_palette();
        self.command_palette.type_text(verb);
        let row = self
            .command_palette
            .results()
            .iter()
            .position(|item| item.name == verb)
            .ok_or_else(|| format!("no command '{verb}'"))?;
        self.select_palette_row(row);
        self.palette_key("Tab");
        self.command_palette.type_text(args);
        Ok(())
    }

    pub(crate) fn select_palette_row(&mut self, row: usize) {
        while self.command_palette.selected() != row {
            let before = self.command_palette.selected();
            self.palette_key(if before < row { "Down" } else { "Up" });
            if self.command_palette.selected() == before {
                return;
            }
        }
    }

    pub(crate) fn palette_key(&mut self, chord: &str) {
        if let Ok(chord) = Chord::parse(chord) {
            self.palette_chord(&chord);
        }
    }

    /// Feeds one chord to the palette and runs the command it accepts. A
    /// failure brings the palette back, which shows the whole message.
    pub(crate) fn palette_chord(&mut self, chord: &Chord) {
        // Accepting a line closes the prompt. Carry that prompt's selection
        // through this invocation only, including after editing the arguments.
        let mesh = self.command_palette.selected_mesh().cloned();
        if let PaletteOutcome::Run(line) = self.command_palette.handle_chord(chord)
            && let Err(message) = self.run_ui_command(&line, CommandOrigin::Palette, mesh.as_ref())
        {
            self.show_ui_error("Command failed", &message);
            if !self.overlay_open() && !self.project_prompt_active() {
                self.toggle_command_palette();
            }
        }
    }

    /// Runs one script line for the UI and reports its result in the status.
    /// A live verb only starts here. Its result arrives in a later frame.
    pub(crate) fn run_command_line(&mut self, line: &str) -> Result<(), String> {
        self.run_ui_command(line, CommandOrigin::Ui, None)
    }

    fn run_ui_command(
        &mut self,
        line: &str,
        origin: CommandOrigin,
        mesh: Option<&msh_study::MeshSelection>,
    ) -> Result<(), String> {
        // Opening a project replaces the app. The command history stays.
        let palette = std::mem::take(&mut self.command_palette);
        self.mode_status.clear();
        let verb = line.split_whitespace().next().unwrap_or_default();
        let run = |app: &mut Self| app.run_script_from(line, origin, mesh);
        let result = if verb == "eda_doc_open" {
            // Opening a different file cannot be an undoable edit to the old one.
            run(self)
        } else if verb.starts_with("eda_doc_") || verb == "eda_route" || verb == "eda_layer" {
            self.with_eda_history(run)
        } else {
            // Only the live verbs named in `live_runs` run in the background,
            // so a mesh study goes by the name of the other Sim study.
            let live = if verb == MSH_STUDY_VERB {
                "sim_live_case"
            } else {
                line
            };
            self.with_background_live_runs(live, run)
        };
        self.command_palette = palette;
        let out = result.map_err(|e| {
            e.strip_prefix("script line 1: ")
                .map_or(e.clone(), str::to_string)
        })?;
        if self.mode_status.is_empty() {
            let replies: Vec<String> = out
                .queries
                .into_iter()
                .map(|(key, value)| format!("{key}: {value}"))
                .collect();
            self.mode_status = if replies.is_empty() {
                format!("Ran {line}")
            } else {
                replies.join(", ")
            };
        }
        Ok(())
    }

    pub(super) fn run_on_document(&mut self) -> Result<(), String> {
        let (verb, args, needs_input) = self
            .live_document_verb()
            .ok_or("This studio has no document to run on")?;
        if needs_input {
            return self.ask_for_arguments(verb, args);
        }
        self.run_command_line(&format!("{verb} {args}"))?;
        if self.jobs_panel.is_open() {
            self.refresh_jobs_panel()?;
        }
        Ok(())
    }

    pub(crate) fn refresh_jobs_panel(&mut self) -> Result<(), String> {
        let mut panel = std::mem::take(&mut self.jobs_panel);
        let result = panel.refresh_owned(self);
        self.jobs_panel = panel;
        result
    }

    pub(super) fn jobs_panel_action(&mut self, action: JobsPanelAction) -> Result<(), String> {
        match action {
            JobsPanelAction::Toggle => {
                if !self.jobs_panel.toggle() {
                    return Ok(());
                }
                self.cancel_contact();
                self.command_palette.close();
                self.refresh_jobs_panel()?;
                if self.jobs_panel.selected().is_none() {
                    self.select_jobs_row(0);
                }
            }
            JobsPanelAction::ShowJobs => self.jobs_panel.set_active_tab(JobsPanelTab::Jobs),
            JobsPanelAction::ShowArtifacts => {
                self.jobs_panel.set_active_tab(JobsPanelTab::Artifacts);
            }
            JobsPanelAction::Refresh => {
                self.refresh_jobs_panel()?;
                self.show_jobs_panel_status();
            }
            JobsPanelAction::Verify => {
                let project = self
                    .project_path()
                    .ok_or("save the project before checking its artifacts")?;
                let index = self.artifact_index()?;
                let folder = project
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or(Path::new("."));
                self.jobs_panel.set_active_tab(JobsPanelTab::Artifacts);
                self.jobs_panel.verify_artifacts(&index, folder)?;
                self.show_jobs_panel_status();
            }
            JobsPanelAction::Cancel => {
                if self.jobs_panel.can_cancel_selected()
                    && self.jobs_panel.cancel_selected_in_pool(&self.bg_pool)
                {
                    self.show_jobs_panel_status();
                }
            }
            JobsPanelAction::SelectPrevious => self.move_jobs_selection(-1),
            JobsPanelAction::SelectNext => self.move_jobs_selection(1),
            JobsPanelAction::SelectRow(row) => self.select_jobs_row(row),
        }
        Ok(())
    }

    fn show_jobs_panel_status(&mut self) {
        if let Some(status) = self.jobs_panel.last_status() {
            self.mode_status = status.to_string();
        }
    }

    fn move_jobs_selection(&mut self, delta: isize) {
        let (total, selected) = jobs_panel_rows(&self.jobs_panel);
        if total == 0 {
            return;
        }
        let row = selected.map_or(0, |row| row.saturating_add_signed(delta).min(total - 1));
        self.select_jobs_row(row);
    }

    fn select_jobs_row(&mut self, row: usize) {
        match self.jobs_panel.active_tab() {
            JobsPanelTab::Jobs => {
                if let Some(id) = self.jobs_panel.jobs().get(row).map(|job| job.job_id) {
                    self.jobs_panel.select_job(id);
                }
            }
            JobsPanelTab::Artifacts => {
                let uri = self.jobs_panel.artifacts().get(row).map(|a| a.uri.clone());
                if let Some(uri) = uri {
                    self.jobs_panel.select_artifact(&uri);
                }
            }
        }
    }

    pub(crate) fn set_background_jobs(&mut self, on: bool) {
        self.set_background_mesh_imports(on);
        self.set_background_ui_actions(on);
        self.mode_status = if on {
            "Background jobs on: F9 lists them"
        } else {
            "Background jobs off"
        }
        .into();
    }
}
