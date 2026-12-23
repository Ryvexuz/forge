//! Studio UI action dispatch: every [`ModeUiAction`] verb, panel hit testing and
//! the image-document dab the paint actions share.

use std::path::Path;

use editor_shell::hotkey::Chord;
use editor_shell::viewport_state::ViewportQualityMode;

use crate::app::exports::write_scratch_text;
use crate::app::script_dispatch::MSH_STUDY_VERB;
use crate::background_actions::BackgroundAction;
use crate::cad_workspace::OcctBrepPreset;
use crate::command_palette::PaletteOutcome;
use crate::daw_workspace::DawAction;
use crate::dcc_lookdev::LookdevMeshInput;
use crate::document_undo::{
    AudioPatternEdit, CadPanelEdit, DocumentKind, EdaEdit, SimEdit, UndoDispatchOutcome,
};
use crate::eda_board_doc::EdaBoardDocument;
use crate::jobs_panel::JobsPanelTab;
use crate::live_viewport::LiveViewportEngine;
use crate::live_viewport::captured_env::CapturedEnvironment;
use crate::live_viewport::user_scene::UserMaterial;
use crate::modes_ui::{
    CadPartAction, EdaBoardAction, JobsPanelAction, ModeUiAction, ViewportAction, ViewportMaterial,
    hit_test_document_button, hit_test_mode_ui_in, jobs_panel_rows, resolve_forge_and_repo_roots,
    resolve_scratch_file,
};
use crate::msh_study;
use crate::path_requests::{AuthoringPathKind, PathKind, PathRequestKind};
use crate::project_lifecycle::StudioDoc;
use crate::studio_shell::{
    self, EdaStudioState, StudioAction, StudioId, StudioMode, apply_studio_action,
};
use crate::{
    DesktopStudioApp, VisBufferSceneSource, audio_mix, bridge_support::is_windows_reserved_name,
    capability_pipeline, daw_workspace, dev_jobs, eda_project, geo_real_import, habit_editor,
    media_cut, modes_ui, motor_panel, pen_input, script_lexer, sim_notebook, sim_suite_panel,
    study_panel,
};

impl DesktopStudioApp {
    /// Applies one undoable Sim edit and solves the edited beam. If it cannot be
    /// solved, neither the beam nor its history changes.
    fn edit_simulation(&mut self, edit: SimEdit) -> Result<(), String> {
        self.sim_begin_undo_group("Sim edit")?;
        let edited = self
            .sim_apply_undoable_edit(edit)
            .and_then(|_| self.solve_simulation());
        if let Err(error) = edited {
            self.sim_abort_undo_group()?;
            return Err(error);
        }
        self.sim_commit_undo_group()
    }

    fn solve_simulation(&mut self) -> Result<(), String> {
        let mut next = self.workspace.interactive.sim.clone();
        capability_pipeline::execute_real_fem_solve(&mut next, &mut self.workspace.context.doc)?;
        self.workspace.interactive.sim = next;
        Ok(())
    }

    /// Undoes or redoes the open CAD, EDA, Sim or Audio pattern document and
    /// says what happened in the status. Returns `false` for a studio that has
    /// none of them, whose own history then applies.
    pub(crate) fn step_document_history(&mut self, redo: bool) -> bool {
        let (outcome, what) = if redo {
            (self.dispatch_document_redo(), "Redo failed")
        } else {
            (self.dispatch_document_undo(), "Undo failed")
        };
        match outcome {
            Ok(UndoDispatchOutcome::NotOwned) => return false,
            Ok(UndoDispatchOutcome::Applied { document }) => {
                // The history keeps the inputs. The stress result must match them.
                if document == DocumentKind::Sim
                    && let Err(message) = self.solve_simulation()
                {
                    self.show_ui_error("Solve failed", &message);
                }
            }
            Ok(UndoDispatchOutcome::NothingToApply { document }) => {
                let verb = if redo { "redo" } else { "undo" };
                self.mode_status = if self.active_undo_document().is_some() {
                    format!("Nothing to {verb} in {}", document.label())
                } else {
                    format!("This view has no {verb}")
                };
            }
            Err(message) => self.show_ui_error(what, &message),
        }
        true
    }

    /// Runs `run`, a command that edits the EDA documents directly, and makes
    /// what it changed one undoable step.
    fn with_eda_history<T>(
        &mut self,
        run: impl FnOnce(&mut Self) -> Result<T, String>,
    ) -> Result<T, String> {
        let grid = self.workspace.interactive.eda.clone();
        let board = self.eda_board_doc.clone();
        let reply = run(self)?;
        let status = self.mode_status.clone();

        let revision = |doc: &Option<EdaBoardDocument>| {
            doc.as_ref()
                .map(EdaBoardDocument::revision_sha256)
                .transpose()
        };
        // A check of the board stores its report but edits nothing.
        if revision(&board)? != revision(&self.eda_board_doc)? {
            let edited = std::mem::replace(&mut self.eda_board_doc, board);
            self.eda_apply_undoable_edit(EdaEdit::replace_board(edited))?;
        }
        let edited = &self.workspace.interactive.eda;
        if (
            edited.active_layer,
            &edited.top_copper,
            &edited.bottom_copper,
        ) != (grid.active_layer, &grid.top_copper, &grid.bottom_copper)
        {
            let edited = std::mem::replace(&mut self.workspace.interactive.eda, grid);
            self.eda_begin_undo_group("EDA route")?;
            if let Err(error) = self.replay_grid_edits(&edited) {
                self.eda_abort_undo_group()?;
                return Err(error);
            }
            self.eda_commit_undo_group()?;
        }
        self.mode_status = status;
        Ok(reply)
    }

    /// Turns the grid board into `target` with undoable edits.
    fn replay_grid_edits(&mut self, target: &EdaStudioState) -> Result<(), String> {
        let first = self.workspace.interactive.eda.active_layer;
        for layer in [first, u8::from(first == 0)] {
            let eda = &self.workspace.interactive.eda;
            let (now, wanted) = if layer == 0 {
                (&eda.top_copper, &target.top_copper)
            } else {
                (&eda.bottom_copper, &target.bottom_copper)
            };
            let width = eda.width;
            let cells: Vec<usize> = (0..now.len()).filter(|&i| now[i] != wanted[i]).collect();
            if cells.is_empty() {
                continue;
            }
            self.show_grid_layer(layer)?;
            for cell in cells {
                self.eda_apply_undoable_edit(EdaEdit::ToggleTrace {
                    gx: cell % width,
                    gy: cell / width,
                })?;
            }
        }
        self.show_grid_layer(target.active_layer)
    }

    fn show_grid_layer(&mut self, layer: u8) -> Result<(), String> {
        if self.workspace.interactive.eda.active_layer != layer {
            self.eda_apply_undoable_edit(EdaEdit::ToggleLayer)?;
        }
        Ok(())
    }

    fn cad_part_action(&mut self, action: CadPartAction) -> Result<(), String> {
        const UNSAVED: &str = "Unsaved part. CLOSE again drops its edits";
        const NO_PART: &str = "No CAD part is open. Use NEW PART first";
        match action {
            CadPartAction::New => {
                if let Some(open) = self.active_cad_part() {
                    return Err(format!("Close part {} first", open.part_id()));
                }
                let solid = format!("occt_{}", self.workspace.interactive.cad.solid_name());
                let preset = OcctBrepPreset::from_name(&solid)
                    .unwrap_or_else(|_| OcctBrepPreset::from_index(0));
                self.mode_status = "Choose a preset, then press Enter".into();
                self.ask_for_arguments("cad_new", preset.name())
            }
            CadPartAction::EditDimension => {
                self.active_cad_part().ok_or(NO_PART)?;
                let dimensions = self.cad_part_dimensions()?;
                let first = dimensions
                    .first()
                    .ok_or("This part has no named dimensions")?;
                let args = format!("{} {}", first.key, first.value_mm);
                let list: Vec<String> = dimensions
                    .iter()
                    .map(|d| format!("{}={}", d.key, d.value_mm))
                    .collect();
                self.mode_status = format!("Dimensions in mm: {}", list.join(", "));
                self.ask_for_arguments("cad_edit", &args)
            }
            CadPartAction::Close => {
                self.active_cad_part().ok_or(NO_PART)?;
                if self.dirty_documents().contains(&StudioDoc::Cad) && self.mode_status != UNSAVED {
                    self.mode_status = UNSAVED.into();
                    return Ok(());
                }
                self.close_cad_part()
            }
        }
    }

    fn eda_board_action(&mut self, action: EdaBoardAction) -> Result<(), String> {
        const NO_BOARD: &str = "No board is open. Use NEW BOARD or OPEN BOARD first";
        if !self.showing_eda() {
            return Err("Switch to EDA before editing the board".into());
        }
        if action == EdaBoardAction::New {
            return self.ask_for_arguments("eda_doc_new", "board 60 40");
        }
        let board = self.eda_board_doc().ok_or(NO_BOARD)?;
        let last_placed = || {
            board
                .board
                .placements
                .last()
                .map(|placed| placed.refdes.clone())
                .ok_or("No part is placed yet. Use PLACE first")
        };
        let (verb, args) = match action {
            EdaBoardAction::New => unreachable!("handled above"),
            EdaBoardAction::Route => return self.run_command_line("eda_doc_route"),
            EdaBoardAction::Drc => return self.run_command_line("eda_doc_drc"),
            EdaBoardAction::AddComponent => {
                let name = unused_name("R", |name| board.component(name).is_some());
                ("eda_doc_add_comp", format!("{name} 0805 10k 1 2"))
            }
            EdaBoardAction::Place => {
                let components = &board.schematic.components;
                let part = components
                    .iter()
                    .find(|part| board.placement(&part.refdes).is_none())
                    .ok_or(if components.is_empty() {
                        "The board has no parts. Use ADD PART first"
                    } else {
                        "Every part is placed. Use MOVE instead"
                    })?;
                // Columns 10 mm apart across the board, then the next row.
                let columns = ((board.width_mm / 10.0) as usize).saturating_sub(1).max(1);
                let index = board.board.placements.len();
                let x = 10 * (index % columns + 1);
                let y = 10 * (index / columns + 1);
                ("eda_doc_place", format!("{} {x} {y} 0 top", part.refdes))
            }
            EdaBoardAction::AddNet => {
                let nets = &board.schematic.nets;
                let is_free = |refdes: &str, pin: &str| {
                    !nets
                        .iter()
                        .flat_map(|net| &net.pins)
                        .any(|used| used.refdes == refdes && used.pin == pin)
                };
                // One free pin each of two parts.
                let pins: Vec<String> = board
                    .schematic
                    .components
                    .iter()
                    .filter_map(|part| {
                        let pin = part.pins.iter().find(|p| is_free(&part.refdes, &p.name))?;
                        Some(format!("{}.{}", part.refdes, pin.name))
                    })
                    .take(2)
                    .collect();
                if pins.len() < 2 {
                    return Err("A net needs free pins on two parts. Use ADD PART first".into());
                }
                let name = unused_name("NET", |name| board.net(name).is_some());
                ("eda_doc_add_net", format!("{name} {}", pins.join(" ")))
            }
            EdaBoardAction::Move => ("eda_doc_translate", format!("{} 5 0", last_placed()?)),
            EdaBoardAction::Rotate => ("eda_doc_rotate_by", format!("{} 90", last_placed()?)),
            EdaBoardAction::Keepout => ("eda_doc_keepout", "1 1 5 5 all".into()),
            EdaBoardAction::MountingHole => {
                let (x, y) = (board.width_mm - 5.0, board.height_mm - 5.0);
                ("eda_doc_mounting_hole", format!("{x} {y} 3.2"))
            }
        };
        self.ask_for_arguments(verb, &args)
    }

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
    fn ask_for_arguments(&mut self, verb: &str, args: &str) -> Result<(), String> {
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
        if let PaletteOutcome::Run(line) = self.command_palette.handle_chord(chord)
            && let Err(message) = self.run_command_line(&line)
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
        // Opening a project replaces the app. The command history stays.
        let palette = std::mem::take(&mut self.command_palette);
        self.mode_status.clear();
        let verb = line.split_whitespace().next().unwrap_or_default();
        let result = if verb.starts_with("eda_doc_") || verb == "eda_route" || verb == "eda_layer" {
            self.with_eda_history(|app| app.run_script_text(line))
        } else {
            // Only the live verbs named in `live_runs` run in the background,
            // so a mesh study goes by the name of the other Sim study.
            let live = if verb == MSH_STUDY_VERB {
                "sim_live_case"
            } else {
                line
            };
            self.with_background_live_runs(live, |app| app.run_script_text(line))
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

    fn run_on_document(&mut self) -> Result<(), String> {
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
        let result = panel.refresh_from_app(self);
        self.jobs_panel = panel;
        result
    }

    fn jobs_panel_action(&mut self, action: JobsPanelAction) -> Result<(), String> {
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
                self.jobs_panel.cancel_selected_in_pool(&self.bg_pool);
                self.show_jobs_panel_status();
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

    /// Opens the typed path prompt with a suggestion in the project's folder,
    /// or in the scratch folder while the project is untitled.
    fn request_path(&mut self, kind: PathRequestKind) -> Result<(), String> {
        if let PathRequestKind::Authoring(kind) = kind {
            return self.request_authoring_path(kind);
        }
        if self.showing_habit() {
            return Err("leave Level Editor before choosing files".into());
        }
        if kind == PathRequestKind::ProjectOpen && self.graph_draft.is_some() {
            return Err("assign or discard the graph draft first".into());
        }
        let name = self.studio_file_name(kind);
        self.suggest_path(kind, name)
    }

    /// Opens the path prompt for the document of an authoring studio. Says at
    /// once when there is no document to write.
    fn request_authoring_path(&mut self, kind: AuthoringPathKind) -> Result<(), String> {
        use AuthoringPathKind as A;
        const NO_PART: &str = "No CAD part is open. Use NEW PART first";
        const NO_BOARD: &str = "No board is open. Use NEW BOARD or OPEN BOARD first";
        const NO_SONG: &str = "No song is open. Use DAW V2 or OPEN first";
        if self.showing_habit() {
            return Err("leave Level Editor before choosing files".into());
        }
        let part_id = self
            .active_cad_part()
            .map(|part| part.part_id().to_owned())
            .ok_or(NO_PART);
        let board = self
            .eda_board_doc()
            .map(|board| board.name.replace(['/', '\\'], "_"));
        let name = match kind {
            A::ExportCadPartStep => format!("{}.step", part_id?),
            A::ExportCadPartDxf => format!("{}.dxf", part_id?),
            A::SaveEdaBoard => format!("{}.bspcb2", board.ok_or(NO_BOARD)?),
            // Without a board document the grid board is exported.
            A::ExportEdaGerber => format!("{}-gerber", board.as_deref().unwrap_or("grid-board")),
            A::SaveDawSong | A::ExportDawWav | A::ExportDawStems => {
                if !self.showing_daw_workspace() {
                    return Err(NO_SONG.into());
                }
                let song = self.daw_workspace().and_then(|ws| ws.path());
                match kind {
                    A::SaveDawSong => song
                        .and_then(Path::file_name)
                        .map_or("song.daw".into(), |name| name.to_string_lossy().into()),
                    A::ExportDawWav => "master.wav".into(),
                    _ => "stems".into(),
                }
            }
            A::ExportMediaMp4 => "reel_master.mp4".into(),
            A::ExportMediaEdl => "media-master.edl".into(),
            A::SaveModel => {
                if self.model.is_none() {
                    return Err("No model is open. Use NEW BUILDING or OPEN first".into());
                }
                "building.model".into()
            }
            A::ExportGamePackage => "game-package".into(),
            A::ImportDawWav | A::OpenDawSong => {
                // The song they fill belongs to the DAW workspace.
                self.open_daw_workspace()?;
                String::new()
            }
            A::ImportFootage
            | A::ImportPicture
            | A::OpenEdaBoard
            | A::OpenModel
            | A::ImportEnvironment
            | A::ImportMshMesh => String::new(),
        };
        self.suggest_path(kind, name)
    }

    /// Checks the mesh at `path`, then asks in the palette how it is held and
    /// loaded. The study runs from there.
    pub(crate) fn set_up_msh_study(&mut self, path: &Path) -> Result<(), String> {
        let text = path
            .to_str()
            .ok_or("this mesh path is not valid Unicode and cannot be used in a command")?;
        let mesh = msh_study::load_msh_file(path, true).map_err(|e| e.to_string())?;
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        let mut name: String = stem
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .take(msh_study::MAX_NAME_LEN)
            .collect();
        if is_windows_reserved_name(&name) {
            name.insert_str(0, "mesh_");
        }
        let path = quote_argument(text)
            .ok_or("this mesh path mixes both kinds of quotes; rename the file to study it")?;
        let args = format!("{name} {path} steel unit=mm fix=x_min x_max=0:0:-1000");
        self.ask_for_arguments(MSH_STUDY_VERB, &args)?;
        self.mode_status = format!(
            "{} tets. Check the unit, supports and loads, then Enter",
            mesh.tets.len()
        );
        Ok(())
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

    fn viewport_action(&mut self, action: ViewportAction) -> Result<(), String> {
        match action {
            ViewportAction::TogglePathTrace => {
                self.set_path_tracing(!self.viewport_inspector.quality_mode.is_path_traced())
            }
            ViewportAction::ClearEnvironment => self.clear_viewport_environment(),
            ViewportAction::Material(source) => self.set_viewport_material(source),
        }
    }

    /// Path traces the project's mesh, hero or model, or the built-in showcase
    /// without one. Turning it on again picks up a changed scene.
    pub(crate) fn set_path_tracing(&mut self, on: bool) -> Result<(), String> {
        self.set_viewport_quality_mode(if on {
            ViewportQualityMode::PathTraced
        } else {
            ViewportQualityMode::Preview
        })
    }

    /// Lights the path traced viewport with the panorama at `path`. A file that
    /// cannot be used keeps the lighting as it is.
    pub(crate) fn load_viewport_environment(&mut self, path: &Path) -> Result<(), String> {
        let captured = CapturedEnvironment::from_exr_file(path)?;
        let loaded = format!(
            "EXR light {}x{} {}",
            captured.width, captured.height, captured.label
        );
        self.ensure_live_viewport()?.set_captured_env(captured)?;
        self.viewport_inspector.mark_material_or_lighting_changed();
        self.mode_status = if self.viewport_inspector.quality_mode.is_path_traced() {
            loaded
        } else {
            format!("{loaded}. Path trace (T) to see it")
        };
        Ok(())
    }

    pub(crate) fn clear_viewport_environment(&mut self) -> Result<(), String> {
        let cleared = match &mut self.live_viewport {
            Some(engine) => engine.clear_captured_env()?,
            None => false,
        };
        if cleared {
            self.viewport_inspector.mark_material_or_lighting_changed();
        }
        self.mode_status = if cleared {
            "Default studio lighting"
        } else {
            "No EXR light is loaded"
        }
        .into();
        Ok(())
    }

    /// Path traces every object of the project's scene with one material.
    pub(crate) fn set_viewport_material(&mut self, source: ViewportMaterial) -> Result<(), String> {
        if self.vis_scene_source != VisBufferSceneSource::ImportedMesh {
            return Err("Import a mesh or show the hero or model first".into());
        }
        let (material, name) = match source {
            ViewportMaterial::Default => (None, "default".to_string()),
            ViewportMaterial::Image => {
                let doc = self
                    .workspace
                    .interactive
                    .image_doc
                    .as_ref()
                    .ok_or("Open a layered image in the Image studio first")?;
                (
                    Some(UserMaterial::from_image_document(doc)?),
                    "image layers".to_string(),
                )
            }
            ViewportMaterial::Lookdev => {
                let stage = self.workspace.interactive.dcc.ensure_session()?;
                let geometry = stage.active_lookdev_geometry().map_err(|e| e.to_string())?;
                let subject = LookdevMeshInput::from_stage_geometry(&geometry);
                // One material covers the scene, so take the largest part's.
                let part = subject
                    .submeshes
                    .iter()
                    .max_by_key(|part| part.indices.len())
                    .ok_or("The DCC stage has no mesh")?;
                (
                    Some(UserMaterial::from_lookdev_material(&part.material)?),
                    format!("lookdev {}", part.material.name),
                )
            }
        };
        // Also brings a changed scene up to date, so the material lands on it.
        self.set_path_tracing(true)?;
        let engine = self.ensure_live_viewport()?;
        match material {
            Some(material) => engine.set_user_material(None, material)?,
            None => {
                engine.clear_user_material(None)?;
            }
        }
        self.viewport_inspector.mark_material_or_lighting_changed();
        self.mode_status = format!("Viewport material: {name}");
        Ok(())
    }

    /// What `query viewport` answers.
    pub(crate) fn viewport_report(&self) -> String {
        let engine = self.live_viewport.as_ref();
        let material = engine.is_some_and(|engine| {
            engine
                .default_object_id()
                .is_some_and(|id| engine.user_material(id).is_some())
        });
        format!(
            "path_traced={};scene={};environment={};material={}",
            self.viewport_inspector.quality_mode.is_path_traced(),
            engine
                .and_then(LiveViewportEngine::user_scene_label)
                .unwrap_or("none"),
            engine
                .and_then(LiveViewportEngine::captured_env)
                .map_or("default", |env| env.label.as_str()),
            if material { "project" } else { "default" }
        )
    }

    fn suggest_path(&mut self, kind: impl Into<PathKind>, name: String) -> Result<(), String> {
        let folder = match self.project_path() {
            Some(project) => project.parent().map(Path::to_path_buf).unwrap_or_default(),
            None => {
                let scratch = resolve_scratch_file("");
                std::fs::create_dir_all(&scratch)
                    .map_err(|e| format!("{}: {e}", scratch.display()))?;
                scratch
            }
        };
        self.jobs_panel.close();
        self.command_palette.close();
        // Joining an empty name leaves a trailing separator to type after.
        let suggestion = if folder.as_os_str().is_empty() {
            name
        } else {
            folder.join(name).display().to_string()
        };
        self.open_path_request(kind, suggestion);
        Ok(())
    }

    fn studio_file_name(&self, kind: PathRequestKind) -> String {
        let solid = self.workspace.interactive.cad.solid_name();
        match kind {
            PathRequestKind::ProjectSaveAs => {
                self.project_path().map_or_else(String::new, |project| {
                    project
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default()
                })
            }
            PathRequestKind::ExportCadStep => format!("{solid}.step"),
            PathRequestKind::ExportCadStl => format!("{solid}.stl"),
            PathRequestKind::ExportCadGcode => format!("{solid}.nc"),
            PathRequestKind::ExportGeoSvg => {
                format!("{}_map.svg", self.workspace.interactive.geo.preset_name())
            }
            PathRequestKind::ExportImagePng => "hero_albedo.png".into(),
            PathRequestKind::ExportDccHeroGlb => "hero.glb".into(),
            PathRequestKind::ExportPlayableLevel => "studio-level.bslevel".into(),
            PathRequestKind::ProjectOpen
            | PathRequestKind::ImportDem
            | PathRequestKind::ImportObj
            | PathRequestKind::ImportGlb
            | PathRequestKind::Authoring(_) => String::new(),
        }
    }

    /// Runs `action` if it belongs to the shell. These work over every studio
    /// and editor, so the editors' own guards do not apply.
    fn shell_ui_action(&mut self, action: ModeUiAction) -> Option<Result<(), String>> {
        Some(match action {
            ModeUiAction::ToggleCommandPalette => {
                self.toggle_command_palette();
                Ok(())
            }
            ModeUiAction::JobsPanel(action) => self.jobs_panel_action(action),
            ModeUiAction::RequestPath(kind) => self.request_path(kind),
            ModeUiAction::RequestAuthoringPath(kind) => self.request_authoring_path(kind),
            ModeUiAction::RunOnDocument => self.run_on_document(),
            ModeUiAction::Viewport(action) => self.viewport_action(action),
            ModeUiAction::BackgroundJobs(on) => {
                self.set_background_jobs(on);
                Ok(())
            }
            // As Ctrl+Z and Ctrl+Y do there. Other studios have their own guards.
            ModeUiAction::DocumentUndo | ModeUiAction::DocumentRedo
                if self.showing_daw_workspace() || self.showing_mix() =>
            {
                self.step_document_history(action == ModeUiAction::DocumentRedo);
                Ok(())
            }
            _ => return None,
        })
    }

    /// Executes a mode-specific interactive UI action cleanly with `core_copies == 0`.
    pub fn execute_mode_ui_action(&mut self, action: ModeUiAction) -> Result<(), String> {
        if !matches!(action, ModeUiAction::ImagePaintDrag { .. }) {
            self.flush_pending_paint()?;
        }
        if let Some(result) = self.shell_ui_action(action) {
            return result;
        }
        if self.showing_habit() && !matches!(action, ModeUiAction::Habit(_)) {
            return Err("Return to Preview or switch Studio first".into());
        }
        if self.showing_notebook() && !matches!(action, ModeUiAction::Notebook(_)) {
            return Err("Return to FEM or switch Studio first".into());
        }
        if self.showing_cut() {
            return self.cut_action(action);
        }
        if self.cut_editor.is_some()
            && matches!(
                action,
                ModeUiAction::MediaTogglePlay
                    | ModeUiAction::MediaNextClip
                    | ModeUiAction::MediaTrimSelected(_)
                    | ModeUiAction::MediaSplitClip
                    | ModeUiAction::MediaAdjustGain(_)
                    | ModeUiAction::MediaScrub(_)
                    | ModeUiAction::MediaExportEdl
                    | ModeUiAction::MediaExportMp4
            )
        {
            return Err("Close the cut before editing the timeline".into());
        }
        if self.showing_mix() {
            return self.mix_action(action);
        }
        if self.showing_daw_workspace() && !matches!(action, ModeUiAction::AudioDaw(_)) {
            return Err("Close DAW v2 Workspace or switch Studio first".into());
        }
        if self.mix.is_some()
            && matches!(
                action,
                ModeUiAction::AudioToggleMute(_)
                    | ModeUiAction::AudioAdjustSelectedGain(_)
                    | ModeUiAction::AudioSelectNextTrack
                    | ModeUiAction::AudioAdjustBpm(_)
                    | ModeUiAction::AudioTogglePlay
                    | ModeUiAction::AudioCycleMasterFx
                    | ModeUiAction::AudioToggleStereo
                    | ModeUiAction::AudioToggleStep { .. }
                    | ModeUiAction::AudioPublishWav
            )
        {
            return Err("Return to Audio Studio to edit the mix".into());
        }
        if matches!(
            action,
            ModeUiAction::EdaToggleLayer
                | ModeUiAction::EdaToggleCell { .. }
                | ModeUiAction::EdaClearTraces
                | ModeUiAction::EdaRunDrc
                | ModeUiAction::EdaExportGerber
        ) {
            if !self.showing_eda() {
                return Err("Switch to EDA before editing the board".into());
            }
            eda_project::validate(&self.workspace.interactive.eda)?;
        }
        if self.showing_study() && !matches!(action, ModeUiAction::StudyCommand(_)) {
            return Err("Leave Study first".into());
        }
        if self.proc_graph.authored {
            let needs_source_guard = match action {
                ModeUiAction::ImageCommitAssetDb
                | ModeUiAction::ImageSyncToHabit
                | ModeUiAction::ImageApplyToHero3d
                | ModeUiAction::ImageExportPng => true,
                ModeUiAction::ImageToggleLayerMode => {
                    self.workspace.interactive.image_doc_has_pending_sync()
                }
                ModeUiAction::ImagePaintStart { .. }
                | ModeUiAction::ImagePaintDrag { .. }
                | ModeUiAction::ImageUndo
                | ModeUiAction::ImageRedo => !self.workspace.interactive.image_doc_active(),
                _ => false,
            };
            if needs_source_guard {
                if matches!(action, ModeUiAction::ImagePaintDrag { .. })
                    && self.workspace.interactive.paint.has_pending_commit()
                {
                    self.workspace
                        .interactive
                        .paint
                        .check_source_for_stroke_drag(&self.workspace.context.doc.db)?;
                } else {
                    self.workspace
                        .interactive
                        .paint
                        .check_source(&self.workspace.context.doc.db)?;
                }
            }
        }
        match action {
            ModeUiAction::ToggleCommandPalette
            | ModeUiAction::JobsPanel(_)
            | ModeUiAction::RequestPath(_)
            | ModeUiAction::RequestAuthoringPath(_)
            | ModeUiAction::RunOnDocument
            | ModeUiAction::Viewport(_)
            | ModeUiAction::BackgroundJobs(_) => unreachable!("handled by shell_ui_action"),
            ModeUiAction::Habit(action) => self.habit_action_tracked(action)?,
            ModeUiAction::StudyCommand(command) => {
                self.study_command(command)?;
            }
            ModeUiAction::ModelCommand(command) => {
                self.model_command(command)?;
            }
            ModeUiAction::DccStageScrubNext => {
                let _ = self.dcc_stage_scrub_next()?;
            }
            ModeUiAction::DccStageToggleFootIk => {
                let _ = self.dcc_stage_toggle_foot_ik()?;
            }
            ModeUiAction::DccStageInspectUsd => {
                let _ = self.dcc_stage_inspect_default_usd()?;
            }
            ModeUiAction::DccStageRenderLookdev => {
                let _ = self.dcc_stage_render_lookdev_to_scratch()?;
            }
            ModeUiAction::DocumentUndo | ModeUiAction::DocumentRedo => {
                self.step_document_history(action == ModeUiAction::DocumentRedo);
            }
            ModeUiAction::CadPart(action) => self.cad_part_action(action)?,
            ModeUiAction::CadCycleSolid => {
                self.workspace.switch_mode(StudioMode::Cad);
                self.cad_apply_panel_edit(CadPanelEdit::CycleSolid)?;
                self.mode_status =
                    format!("solid: {}", self.workspace.interactive.cad.solid_name());
            }
            ModeUiAction::CadAdjustFillet(delta) => {
                self.cad_apply_panel_edit(CadPanelEdit::AdjustFillet(delta))?;
                let mm = self.workspace.interactive.cad.fillet_r_m * 1000.0;
                self.mode_status = format!("fillet: {mm:.1}mm");
            }
            ModeUiAction::CadExportStep => {
                let _ = self.export_cad_step_to_scratch()?;
            }
            ModeUiAction::CadExportStl => {
                let _ = self.export_cad_stl_to_scratch()?;
            }
            ModeUiAction::CadExportGcode => {
                let _ = self.export_cad_gcode_to_scratch()?;
            }
            ModeUiAction::CadImportVisBuffer => {
                self.load_parametric_cad_to_visbuffer()?;
            }
            ModeUiAction::ReturnToTerrain => {
                self.restore_terrain_to_visbuffer();
            }
            ModeUiAction::GeoCyclePreset => {
                let name = apply_studio_action(&mut self.workspace, StudioAction::GeoCyclePreset)?;
                self.mode_status = format!("preset: {name}");
            }
            ModeUiAction::GeoAdjustElevation(delta) => {
                self.workspace.interactive.geo.adjust_elevation(delta);
                self.mode_status = format!(
                    "elev scale: {:.1}m",
                    self.workspace.interactive.geo.elevation_scale
                );
            }
            ModeUiAction::GeoApplyDemToTerrain => {
                let _ = self.apply_geo_dem_to_terrain()?;
            }
            ModeUiAction::GeoExportSvg => {
                let _ = self.export_geo_svg_to_scratch()?;
            }
            ModeUiAction::GeoCycleBiome => {
                let _ = self.cycle_biome();
            }
            ModeUiAction::GeoPackageGame => self.package_game_from_ui()?,
            ModeUiAction::GeoImportRealDem => {
                let cfg = geo_real_import::default_fixture_config_auto().ok_or_else(|| {
                    "no real GeoTIFF fixture found in domains/geo/gis-core/test_data".to_string()
                })?;
                let _ = self.import_real_geo_and_export_map(&cfg)?;
            }
            ModeUiAction::ImagePaintStart { u, v } => {
                self.activate_paint_tools();
                if self.workspace.interactive.image_doc_active() {
                    self.paint_image_doc_dab(u, v, true)?;
                } else {
                    self.workspace.interactive.paint.begin_stroke();
                    self.workspace.interactive.paint.paint_dab_with_pressure(
                        u,
                        v,
                        self.pen_pressure,
                    );
                    self.workspace.interactive.paint.mark_pending_commit();
                    self.workspace.context.selected_uri =
                        Some("textures://hero/painted_albedo.png".to_string());
                    self.refresh_active_hero();
                    self.mode_status = format!(
                        "paint stroke #{} (pending)",
                        self.workspace.interactive.paint.stroke_count
                    );
                }
            }
            ModeUiAction::ImagePaintDrag { u, v } => {
                self.activate_paint_tools();
                if self.workspace.interactive.image_doc_active() {
                    self.paint_image_doc_dab(u, v, false)?;
                } else {
                    self.workspace.interactive.paint.paint_dab_with_pressure(
                        u,
                        v,
                        self.pen_pressure,
                    );
                    self.workspace.interactive.paint.mark_pending_commit();
                    self.refresh_active_hero();
                    self.mode_status = format!(
                        "paint dab #{} (pending)",
                        self.workspace.interactive.paint.stroke_count
                    );
                }
            }
            ModeUiAction::ImageCycleColor => {
                self.workspace.interactive.paint.cycle_color();
                self.mode_status = "cycled paint color".to_string();
            }
            ModeUiAction::ImageUndo => {
                if let Some(doc) = self.workspace.interactive.image_doc.as_mut() {
                    if doc.has_active_stroke() {
                        let _ = doc.finish_interactive_stroke();
                    }
                    if doc.undo().is_some() {
                        self.mode_status = format!(
                            "image layer undo (undo={} redo={})",
                            doc.undo_len(),
                            doc.redo_len()
                        );
                    }
                } else if self.workspace.interactive.paint.undo() {
                    let ver = self
                        .workspace
                        .interactive
                        .paint
                        .commit_to_asset_db(&mut self.workspace.context.doc.db)?;
                    self.refresh_active_hero();
                    self.mode_status = format!("paint undo -> v{ver}");
                }
            }
            ModeUiAction::ImageRedo => {
                if let Some(doc) = self.workspace.interactive.image_doc.as_mut() {
                    if doc.has_active_stroke() {
                        let _ = doc.finish_interactive_stroke();
                    }
                    if doc.redo().is_some() {
                        self.mode_status = format!(
                            "image layer redo (undo={} redo={})",
                            doc.undo_len(),
                            doc.redo_len()
                        );
                    }
                } else if self.workspace.interactive.paint.redo() {
                    let ver = self
                        .workspace
                        .interactive
                        .paint
                        .commit_to_asset_db(&mut self.workspace.context.doc.db)?;
                    self.refresh_active_hero();
                    self.mode_status = format!("paint redo -> v{ver}");
                }
            }
            ModeUiAction::ImageAdjustRadius(delta) => {
                self.workspace.interactive.paint.adjust_radius(delta);
                self.mode_status = format!(
                    "brush radius {:.0}px",
                    self.workspace.interactive.paint.brush_radius
                );
            }
            ModeUiAction::ImageToggleEraser => {
                self.workspace.interactive.paint.toggle_eraser();
                self.mode_status = if self.workspace.interactive.paint.eraser {
                    "eraser active".to_string()
                } else {
                    "brush active".to_string()
                };
            }
            ModeUiAction::ImageCommitAssetDb => {
                if self.workspace.interactive.image_doc_active() {
                    self.workspace
                        .interactive
                        .sync_image_doc_to_habit_canvas()?;
                }
                let ver = self
                    .workspace
                    .interactive
                    .paint
                    .commit_to_asset_db(&mut self.workspace.context.doc.db)?;
                self.workspace.context.selected_uri =
                    Some("textures://hero/painted_albedo.png".to_string());
                self.mode_status = format!("committed AssetDb v{ver}");
            }
            ModeUiAction::ImageExportPng => {
                if self.workspace.interactive.image_doc_active() {
                    self.workspace
                        .interactive
                        .paint
                        .check_source(&self.workspace.context.doc.db)?;
                    let synced = self
                        .workspace
                        .interactive
                        .sync_image_doc_to_habit_canvas_returning_changed()?;
                    if synced {
                        let _ = self
                            .workspace
                            .interactive
                            .paint
                            .commit_to_asset_db(&mut self.workspace.context.doc.db)?;
                        self.refresh_active_hero();
                    }
                }
                let _ = self.export_image_png_to_scratch()?;
            }
            ModeUiAction::ImageToggleGamePreview => {
                let enabled = !self.game_preview().is_some_and(|p| p.enabled());
                self.select_view(if enabled {
                    StudioMode::Engine
                } else {
                    StudioMode::Paint
                });
                self.mode_status = if enabled {
                    if self.playtest.is_some() {
                        "End playtest to view the runner"
                    } else {
                        "Game view on"
                    }
                } else {
                    "Game view off"
                }
                .into();
            }
            ModeUiAction::ImageApplyToHero3d => {
                if self.workspace.interactive.image_doc_active() {
                    self.workspace
                        .interactive
                        .sync_image_doc_to_habit_canvas()?;
                    let _ = self
                        .workspace
                        .interactive
                        .paint
                        .commit_to_asset_db(&mut self.workspace.context.doc.db)?;
                }
                self.select_view(StudioMode::Paint);
                let _ = self.load_hero_mesh_to_visbuffer()?;
            }
            ModeUiAction::ImageApplyProcGraph => {
                let _ = self.apply_procedural_nodegraph_to_canvas()?;
            }
            ModeUiAction::ImageCycleProcSolid => {
                let _ = self.cycle_procedural_nodegraph_solid()?;
            }
            ModeUiAction::ImageProcUndo => {
                let _ = self.undo_procedural_nodegraph()?;
            }
            ModeUiAction::ImageProcRedo => {
                let _ = self.redo_procedural_nodegraph()?;
            }
            ModeUiAction::ImageToggleLayerMode => {
                if self.workspace.interactive.image_doc_active() {
                    let synced = self
                        .workspace
                        .interactive
                        .disable_image_doc_returning_synced()?;
                    if synced {
                        let ver = self
                            .workspace
                            .interactive
                            .paint
                            .commit_to_asset_db(&mut self.workspace.context.doc.db)?;
                        self.workspace.context.selected_uri =
                            Some("textures://hero/painted_albedo.png".to_string());
                        self.refresh_active_hero();
                        self.mode_status = format!("64x64 Habit canvas mode (synced v{ver})");
                    } else {
                        self.mode_status = "64x64 Habit canvas mode".to_string();
                    }
                } else {
                    let dim = studio_shell::DEFAULT_IMAGE_DOC_DIM;
                    self.workspace.interactive.ensure_image_doc(dim, dim)?;
                    self.workspace.interactive.sync_image_doc_preview()?;
                    self.mode_status = format!("multi-layer {dim}x{dim} active");
                }
            }
            ModeUiAction::ImageLayerAdd => {
                let idx = self.workspace.interactive.add_image_layer(
                    None,
                    raster::layer::BlendMode::Normal,
                    1.0,
                )?;
                let name = self
                    .workspace
                    .interactive
                    .image_doc
                    .as_ref()
                    .and_then(|d| d.layer(idx))
                    .map_or("Layer", |l| l.name.as_str())
                    .to_string();
                self.mode_status = format!("added layer #{idx} ({name})");
            }
            ModeUiAction::ImageLayerPrev => {
                if self.workspace.interactive.image_doc_active() {
                    let idx = self.workspace.interactive.cycle_image_layer(-1)?;
                    self.mode_status = format!("active layer #{idx}");
                }
            }
            ModeUiAction::ImageLayerNext => {
                if self.workspace.interactive.image_doc_active() {
                    let idx = self.workspace.interactive.cycle_image_layer(1)?;
                    self.mode_status = format!("active layer #{idx}");
                }
            }
            ModeUiAction::ImageLayerSelect(index) => {
                let idx = self.workspace.interactive.select_image_layer(index)?;
                self.mode_status = format!("active layer #{idx}");
            }
            ModeUiAction::ImageLayerToggleVisible => {
                if self.workspace.interactive.image_doc_active() {
                    let visible = self
                        .workspace
                        .interactive
                        .toggle_active_image_layer_visibility()?;
                    let idx = self.workspace.interactive.active_image_layer_index();
                    self.mode_status = format!(
                        "layer #{idx} {}",
                        if visible { "visible" } else { "hidden" }
                    );
                }
            }
            ModeUiAction::ImageCyclePbrChannel => {
                let ch = self.workspace.interactive.cycle_image_preview_channel();
                self.mode_status = format!("preview channel: {}", ch.label());
            }
            ModeUiAction::ImageSetPbrChannel(channel) => {
                self.workspace
                    .interactive
                    .set_image_preview_channel(channel);
                self.mode_status = format!("preview channel: {}", channel.label());
            }
            ModeUiAction::ImageSyncToHabit => {
                if self.workspace.interactive.image_doc_active() {
                    self.workspace
                        .interactive
                        .sync_image_doc_to_habit_canvas()?;
                    let ver = self
                        .workspace
                        .interactive
                        .paint
                        .commit_to_asset_db(&mut self.workspace.context.doc.db)?;
                    self.refresh_active_hero();
                    self.mode_status = format!("synced multi-layer -> Habit v{ver}");
                }
            }
            ModeUiAction::DevScanWorkspace => {
                let _ = self.scan_dev_workspace()?;
            }
            ModeUiAction::DevBuildDebug
            | ModeUiAction::DevDiff
            | ModeUiAction::DevBookmark
            | ModeUiAction::DevReopen
            | ModeUiAction::DevGoToDefinition
            | ModeUiAction::DevSafeRename => self.dev_session_action(action)?,
            ModeUiAction::DevPrevCrate => {
                if let Some((forge_root, _)) = resolve_forge_and_repo_roots() {
                    let dev = &mut self.workspace.interactive.dev;
                    if !dev.crates.is_empty() {
                        let next = if dev.selected_crate_idx == 0 {
                            dev.crates.len() - 1
                        } else {
                            dev.selected_crate_idx - 1
                        };
                        dev.select_crate(next, &forge_root);
                    }
                }
            }
            ModeUiAction::DevNextCrate => {
                if let Some((forge_root, _)) = resolve_forge_and_repo_roots() {
                    let dev = &mut self.workspace.interactive.dev;
                    if !dev.crates.is_empty() {
                        let next = (dev.selected_crate_idx + 1) % dev.crates.len();
                        dev.select_crate(next, &forge_root);
                    }
                }
            }
            ModeUiAction::DevPrevFile => {
                if let Some((forge_root, _)) = resolve_forge_and_repo_roots() {
                    let dev = &mut self.workspace.interactive.dev;
                    if !dev.files.is_empty() {
                        let next = if dev.selected_file_idx == 0 {
                            dev.files.len() - 1
                        } else {
                            dev.selected_file_idx - 1
                        };
                        dev.select_file(next, &forge_root);
                    }
                }
            }
            ModeUiAction::DevNextFile => {
                if let Some((forge_root, _)) = resolve_forge_and_repo_roots() {
                    let dev = &mut self.workspace.interactive.dev;
                    if !dev.files.is_empty() {
                        let next = (dev.selected_file_idx + 1) % dev.files.len();
                        dev.select_file(next, &forge_root);
                    }
                }
            }
            ModeUiAction::DevJumpNextSymbol => {
                if let Some((line_idx, sym)) = self.workspace.interactive.dev.jump_next_symbol() {
                    self.mode_status = format!("sym: {sym} L{}", line_idx + 1);
                } else {
                    self.mode_status = "no rust symbol in file".to_string();
                }
            }
            ModeUiAction::DevJumpError => {
                let Some((forge_root, _)) = resolve_forge_and_repo_roots() else {
                    return Err("could not locate projects/forge root for error jump".to_string());
                };
                match self
                    .workspace
                    .interactive
                    .dev
                    .jump_to_first_error(&forge_root)
                {
                    Ok((path, line, col)) => {
                        self.mode_status = format!("jump {path}:{line}:{col}");
                    }
                    Err(msg) => {
                        self.mode_status = msg;
                    }
                }
            }
            ModeUiAction::DevRunCheck => {
                let Some((_, repo_root)) = resolve_forge_and_repo_roots() else {
                    return Err("could not locate repository root for check".to_string());
                };
                if self.workspace.interactive.dev.crates.is_empty() {
                    let _ = self.scan_dev_workspace()?;
                }
                self.start_dev_cargo(repo_root, dev_jobs::DevCargoKind::Check)?;
            }
            ModeUiAction::DevRunTest => {
                let Some((_, repo_root)) = resolve_forge_and_repo_roots() else {
                    return Err("could not locate repository root for test".to_string());
                };
                if self.workspace.interactive.dev.crates.is_empty() {
                    let _ = self.scan_dev_workspace()?;
                }
                self.start_dev_cargo(repo_root, dev_jobs::DevCargoKind::Test)?;
            }
            ModeUiAction::DevRunClippy => {
                let Some((_, repo_root)) = resolve_forge_and_repo_roots() else {
                    return Err("could not locate repository root for clippy".to_string());
                };
                if self.workspace.interactive.dev.crates.is_empty() {
                    let _ = self.scan_dev_workspace()?;
                }
                self.start_dev_cargo(repo_root, dev_jobs::DevCargoKind::Clippy)?;
            }
            ModeUiAction::DevToggleEdit => {
                self.workspace.interactive.dev.toggle_editing();
                self.mode_status = if self.workspace.interactive.dev.editing {
                    "dev: editing (Ctrl+S save)".to_string()
                } else {
                    "dev: read-only".to_string()
                };
            }
            ModeUiAction::DevToggleLog => {
                self.workspace.interactive.dev.toggle_output_view();
                self.mode_status = if self.workspace.interactive.dev.show_output {
                    "dev: build/test log".to_string()
                } else {
                    "dev: source editor".to_string()
                };
            }
            ModeUiAction::DevCursorUp => {
                self.workspace.interactive.dev.move_cursor(-1);
            }
            ModeUiAction::DevCursorDown => {
                self.workspace.interactive.dev.move_cursor(1);
            }
            ModeUiAction::DevSaveFile => {
                let Some((forge_root, _)) = resolve_forge_and_repo_roots() else {
                    return Err("could not locate projects/forge root for save".to_string());
                };
                let saved = self
                    .workspace
                    .interactive
                    .dev
                    .save_current_file(&forge_root)?;
                let name = saved.file_name().and_then(|s| s.to_str()).unwrap_or("file");
                self.mode_status = format!("saved {name}");
            }
            ModeUiAction::AudioOpenMix
            | ModeUiAction::AudioRenderMix
            | ModeUiAction::AudioCloseMix => return self.mix_action(action),
            ModeUiAction::AudioDaw(sub) => {
                self.daw_action(sub)?;
                if sub == DawAction::Open {
                    // The workspace has no file buttons of its own.
                    self.mode_status =
                        "DAW v2 Workspace ready. Press F9 to import, open, save or export".into();
                }
            }
            ModeUiAction::AudioTogglePlay => {
                self.workspace.interactive.audio.toggle_play();
                self.mode_status = if self.workspace.interactive.audio.playing {
                    "audio playing".to_string()
                } else {
                    "audio stopped".to_string()
                };
            }
            ModeUiAction::AudioAdjustBpm(delta) => {
                self.audio_pattern_apply_undoable_edit(AudioPatternEdit::AdjustBpm(delta))?;
                self.mode_status = format!("bpm {:.0}", self.workspace.interactive.audio.bpm);
            }
            ModeUiAction::AudioToggleMute(track) => {
                self.audio_pattern_apply_undoable_edit(AudioPatternEdit::ToggleTrackMute {
                    track,
                })?;
                let muted = self
                    .workspace
                    .interactive
                    .audio
                    .track_muted
                    .get(track)
                    .copied()
                    .unwrap_or(false);
                self.mode_status = if muted {
                    format!("track T{track} muted")
                } else {
                    format!("track T{track} active")
                };
            }
            ModeUiAction::AudioSelectNextTrack => {
                self.audio_pattern_apply_undoable_edit(AudioPatternEdit::SelectNextTrack)?;
                let t = self.workspace.interactive.audio.selected_track;
                self.mode_status = format!(
                    "audio track: {} ({:.0}%)",
                    studio_shell::AudioPatternState::track_name(t),
                    self.workspace.interactive.audio.track_gain[t] * 100.0
                );
            }
            ModeUiAction::AudioAdjustSelectedGain(delta) => {
                let t = self.workspace.interactive.audio.selected_track;
                self.audio_pattern_apply_undoable_edit(AudioPatternEdit::AdjustTrackGain {
                    track: t,
                    delta,
                })?;
                self.mode_status = format!(
                    "{} gain {:.0}%",
                    studio_shell::AudioPatternState::track_name(t),
                    self.workspace.interactive.audio.track_gain[t] * 100.0
                );
            }
            ModeUiAction::AudioCycleMasterFx => {
                self.audio_pattern_apply_undoable_edit(AudioPatternEdit::CycleMasterFx)?;
                let fx = self.workspace.interactive.audio.master_fx;
                self.mode_status = format!("audio fx: {}", fx.as_str());
            }
            ModeUiAction::AudioToggleStereo => {
                self.audio_pattern_apply_undoable_edit(AudioPatternEdit::ToggleStereoExport)?;
                self.mode_status = if self.workspace.interactive.audio.stereo_export {
                    "audio: STEREO".to_string()
                } else {
                    "audio: MONO".to_string()
                };
            }
            ModeUiAction::AudioToggleStep { track, step } => {
                self.workspace.switch_mode(StudioMode::Audio);
                self.audio_pattern_apply_undoable_edit(AudioPatternEdit::ToggleStep {
                    track,
                    step,
                })?;
                self.mode_status = format!("pad T{track}:S{step}");
            }
            ModeUiAction::AudioPublishWav => {
                if self.workspace.interactive.audio.stereo_export {
                    let dsp = capability_pipeline::execute_real_audio_dsp_wav(
                        &mut self.workspace.interactive.audio,
                        &mut self.workspace.context.doc.db,
                    )?;
                    self.workspace.context.selected_uri =
                        Some("audio://masters/track_01_master.wav".to_string());
                    self.mode_status = format!(
                        "audio-dsp wav ({}B, {} nodes)",
                        dsp.wav_bytes.len(),
                        dsp.graph_eval_order.len()
                    );
                } else {
                    let uri =
                        apply_studio_action(&mut self.workspace, StudioAction::AudioSynthesizeWav)?;
                    self.mode_status = format!(
                        "wav {} ({}B)",
                        uri, self.workspace.interactive.audio.last_wav_bytes
                    );
                }
            }
            ModeUiAction::MediaOpenCut
            | ModeUiAction::MediaCloseCut
            | ModeUiAction::MediaSelectShot(_)
            | ModeUiAction::MediaAdjustDissolve(_)
            | ModeUiAction::MediaCutUndo
            | ModeUiAction::MediaCutRedo
            | ModeUiAction::MediaSaveCut
            | ModeUiAction::MediaRenderCut => return self.cut_action(action),
            ModeUiAction::MediaTogglePlay => {
                self.workspace.interactive.media.toggle_play();
                self.mode_status = if self.workspace.interactive.media.playing {
                    "media playing".to_string()
                } else {
                    "media paused".to_string()
                };
            }
            ModeUiAction::MediaNextClip => {
                self.workspace.interactive.media.select_next_clip();
                if let Some(c) = self
                    .workspace
                    .interactive
                    .media
                    .clips
                    .get(self.workspace.interactive.media.selected_clip_idx)
                {
                    self.mode_status = format!("clip: {}", c.name);
                }
            }
            ModeUiAction::MediaTrimSelected(delta) => {
                self.adjust_media_clip(|media| media.trim_selected(delta))?;
                if let Some(c) = self
                    .workspace
                    .interactive
                    .media
                    .clips
                    .get(self.workspace.interactive.media.selected_clip_idx)
                {
                    self.mode_status = format!("trim {} -> {:.1}s", c.name, c.duration_sec);
                }
            }
            ModeUiAction::MediaSplitClip => {
                if self.split_media_clip()? {
                    self.mode_status = format!(
                        "split -> {} clips",
                        self.workspace.interactive.media.clips.len()
                    );
                } else {
                    self.mode_status = "clip too short to split".to_string();
                }
            }
            ModeUiAction::MediaAdjustGain(delta) => {
                self.adjust_media_clip(|media| media.adjust_gain(delta))?;
                if let Some(c) = self
                    .workspace
                    .interactive
                    .media
                    .clips
                    .get(self.workspace.interactive.media.selected_clip_idx)
                {
                    self.mode_status = format!("gain {:+.1} dB", c.gain_db);
                }
            }
            ModeUiAction::MediaScrub(norm) => {
                let len = self.workspace.interactive.media.timeline_len_sec;
                self.workspace.interactive.media.scrub_to(norm * len);
                self.sync_timeline_playhead_from_media();
                self.mode_status = format!(
                    "playhead {:.2}s",
                    self.workspace.interactive.media.playhead_sec
                );
            }
            ModeUiAction::MediaExportEdl => {
                let (uri, edl) = self
                    .workspace
                    .interactive
                    .media
                    .export_edl_and_publish(&mut self.workspace.context.doc)?;
                self.workspace.context.selected_uri = Some(uri.clone());
                let _ = write_scratch_text("media-master.edl", &edl)?;
                self.mode_status = format!("EDL {} ({}B)", uri, edl.len());
            }
            ModeUiAction::MediaExportMp4 => self.export_mp4_from_ui()?,
            ModeUiAction::EdaBoard(action) => self.eda_board_action(action)?,
            // A board opened from a file starts a new history.
            ModeUiAction::EdaProject(command) if command.starts_with("eda_route") => {
                self.with_eda_history(|app| app.eda_command(command))?;
            }
            ModeUiAction::EdaProject(command) => {
                self.eda_command(command)?;
            }
            ModeUiAction::EdaToggleLayer => {
                self.eda_apply_undoable_edit(EdaEdit::ToggleLayer)?;
                self.mode_status = if self.workspace.interactive.eda.active_layer == 0 {
                    "EDA layer: TOP".to_string()
                } else {
                    "EDA layer: BOT".to_string()
                };
            }
            ModeUiAction::EdaToggleCell { gx, gy } => {
                self.eda_apply_undoable_edit(EdaEdit::ToggleTrace { gx, gy })?;
                self.mode_status = format!("trace ({gx},{gy})");
            }
            ModeUiAction::EdaRunDrc => {
                let v =
                    capability_pipeline::execute_real_eda_drc(&mut self.workspace.interactive.eda)?;
                self.mode_status = format!("DRC: {v} violations (eda-pcb)");
            }
            ModeUiAction::EdaClearTraces => {
                self.eda_apply_undoable_edit(EdaEdit::ClearTraces)?;
                self.mode_status = "EDA traces cleared".to_string();
            }
            ModeUiAction::EdaExportGerber => {
                self.eda_command("eda_export")?;
            }
            ModeUiAction::Notebook(command) => self.notebook_action(command)?,
            ModeUiAction::Motor(command) => {
                if self.active_studio != StudioId::SimAnalysis || self.playtest.is_some() {
                    return Err("switch to Sim to edit a motor diagram".into());
                }
                self.mode_status = self.workspace.interactive.motor.apply(command)?;
            }
            ModeUiAction::SimSuite(action) => {
                if self.active_studio != StudioId::SimAnalysis || self.playtest.is_some() {
                    return Err("switch to Sim to use the Simulation Suite".into());
                }
                let status = self
                    .workspace
                    .interactive
                    .sim_suite
                    .apply(action, &mut self.workspace.context.doc)?;
                if matches!(action, sim_suite_panel::SimSuiteAction::RunSuite) {
                    self.workspace.context.selected_uri =
                        Some(sim_suite_panel::SIM_SUITE_REPORT_URI.to_string());
                }
                self.mode_status = status;
            }
            ModeUiAction::SimCyclePreset => {
                self.edit_simulation(SimEdit::CyclePreset)?;
                self.mode_status = format!("sim: {}", self.workspace.interactive.sim.preset_name());
            }
            ModeUiAction::SimToggleFootprint => {
                if self.workspace.interactive.sim.preset_idx == 1 {
                    self.edit_simulation(SimEdit::ToggleSupportedStrip)?;
                    self.mode_status = if self.workspace.interactive.sim.supported_strip {
                        "Uniform load over middle quarter".into()
                    } else {
                        "Midspan line load".into()
                    };
                }
            }
            ModeUiAction::SimCheckMesh => self.solve_beam_from_ui(true)?,
            ModeUiAction::SimAdjustLoad(delta) => {
                self.edit_simulation(SimEdit::AdjustLoad(delta))?;
                self.mode_status =
                    format!("load: {:.0} kN", self.workspace.interactive.sim.load_kn);
            }
            ModeUiAction::SimAdjustStiffness(delta) => {
                self.edit_simulation(SimEdit::AdjustStiffness(delta))?;
                self.mode_status =
                    format!("E: {:.0} GPa", self.workspace.interactive.sim.stiffness_gpa);
            }
            ModeUiAction::SimSolveAndPublish => self.solve_beam_from_ui(false)?,
        }
        Ok(())
    }

    // A failed save must not unwind the window loop and strand other drafts.
    // Keep the programmatic action fallible for scripts and callers.
    pub(crate) fn dispatch_ui_action(&mut self, action: ModeUiAction) -> Result<(), String> {
        if let Some(result) = self.shell_ui_action(action) {
            if let Err(message) = result {
                let what = match action {
                    ModeUiAction::RunOnDocument => "Document run failed",
                    ModeUiAction::RequestPath(_) | ModeUiAction::RequestAuthoringPath(_) => {
                        "File request failed"
                    }
                    ModeUiAction::Viewport(_) => "Viewport failed",
                    _ => "Jobs panel failed",
                };
                self.show_ui_error(what, &message);
            }
            return Ok(());
        }
        match self.execute_mode_ui_action(action) {
            Err(message)
                if self.graph_draft.is_some()
                    && matches!(
                        action,
                        ModeUiAction::ImageApplyProcGraph
                            | ModeUiAction::ImageCycleProcSolid
                            | ModeUiAction::ImageProcUndo
                            | ModeUiAction::ImageProcRedo
                    ) =>
            {
                self.mode_status = message;
                Ok(())
            }
            Err(message) if matches!(action, ModeUiAction::Habit(_)) => {
                self.mode_status = format!("Level error: {message}");
                Ok(())
            }
            Err(message) if matches!(action, ModeUiAction::Notebook(_)) => {
                self.mode_status = format!("Notebook error: {message}");
                Ok(())
            }
            Err(message) if self.showing_cut() || action == ModeUiAction::MediaOpenCut => {
                self.mode_status = format!("Cut error: {message}");
                Ok(())
            }
            Err(message) if self.showing_mix() || action == ModeUiAction::AudioOpenMix => {
                self.mode_status = format!("Mix error: {message}");
                Ok(())
            }
            Err(message) if matches!(action, ModeUiAction::AudioDaw(_)) => {
                self.mode_status = format!("DAW error: {message}");
                Ok(())
            }
            Err(message) if self.showing_eda() => {
                self.mode_status = format!("Board error: {message}");
                Ok(())
            }
            Err(message) if matches!(action, ModeUiAction::CadPart(_)) => {
                self.mode_status = format!("Part error: {message}");
                Ok(())
            }
            Err(message) if matches!(action, ModeUiAction::Motor(_)) => {
                self.mode_status = format!("Motor error: {message}");
                Ok(())
            }
            Err(message)
                if matches!(
                    action,
                    ModeUiAction::ModelCommand(_)
                        | ModeUiAction::StudyCommand(_)
                        | ModeUiAction::DccStageScrubNext
                        | ModeUiAction::DccStageToggleFootIk
                        | ModeUiAction::DccStageInspectUsd
                        | ModeUiAction::DccStageRenderLookdev
                ) =>
            {
                self.mode_status = message;
                Ok(())
            }
            // The same words as when the background job fails.
            Err(message) if let Some(background) = background_action_for(action) => {
                self.show_ui_error(&format!("{} failed", background.label()), &message);
                Ok(())
            }
            Err(message) if action == ModeUiAction::DevSaveFile => {
                self.mode_status = format!("Save failed: {message}");
                self.workspace.interactive.dev.save_error = Some(self.mode_status.clone());
                Ok(())
            }
            Err(message) if self.active_studio == StudioId::DevSelfHost => {
                self.mode_status = format!("Dev error: {message}");
                Ok(())
            }
            result => result,
        }
    }

    fn paint_image_doc_dab(&mut self, u: f32, v: f32, start_stroke: bool) -> Result<(), String> {
        let active_pen = self.pointer.active_pen();
        let brush_color = if self.workspace.interactive.paint.eraser {
            [216, 198, 174, 255]
        } else {
            self.workspace.interactive.paint.brush_color
        };
        let brush_radius = self.workspace.interactive.paint.brush_radius;
        let stabilize = self.workspace.interactive.image_stabilize;
        let layer_idx = self.workspace.interactive.active_image_layer_index();
        let canvas = self.mode_ui_frame().rect(modes_ui::IMG_CANVAS_RECT);
        let Some(doc) = self.workspace.interactive.image_doc.as_mut() else {
            return Ok(());
        };
        let doc_w = doc.width();
        let doc_h = doc.height();
        let dab = active_pen
            .and_then(|pen| pen_input::pen_sample_to_stylus_dab_auto(pen, canvas, doc_w, doc_h))
            .unwrap_or_else(|| {
                let cx = f64::from(u.clamp(0.0, 1.0)) * f64::from(doc_w.saturating_sub(1));
                let cy = f64::from(v.clamp(0.0, 1.0)) * f64::from(doc_h.saturating_sub(1));
                let pressure = if self.pen_pressure.is_finite() {
                    self.pen_pressure.clamp(0.05, 1.0)
                } else {
                    1.0
                };
                raster::paint::StylusDab::new([cx, cy], pressure, 0.0, 0.0, 0.0)
            });
        let min_dim = f64::from(doc_w.min(doc_h));
        let size_scale =
            (f64::from(brush_radius.max(0.5)) / 4.0) * (min_dim / 256.0).clamp(0.15, 2.0) * 0.45;
        let options = raster::paint::BrushOptions {
            size_scale,
            hardness: 0.75,
            opacity_scale: 0.95,
            stabilize,
        };
        if start_stroke {
            if doc.has_active_stroke() {
                let _ = doc.finish_interactive_stroke();
            }
            doc.begin_interactive_stroke(layer_idx, brush_color, options)
                .map_err(|e| e.to_string())?;
        } else if !doc.has_active_stroke() {
            doc.begin_interactive_stroke(layer_idx, brush_color, options)
                .map_err(|e| e.to_string())?;
        }
        let change = doc.push_interactive_dab(dab).map_err(|e| e.to_string())?;
        self.mode_status = format!(
            "layer #{layer_idx} {} ({} tiles)",
            if start_stroke { "stroke" } else { "dab" },
            change.tiles.len()
        );
        Ok(())
    }

    pub fn click_mode_ui(&mut self, x: i32, y: i32) -> Result<bool, String> {
        if self.material_click(x, y) {
            return Ok(true);
        }
        if self.active_studio == StudioId::DevSelfHost && self.debug.is_some() {
            self.click_debug_panel(x, y);
            return Ok(true);
        }
        let action = if self.showing_habit() {
            self.habit
                .as_deref()
                .and_then(|editor| habit_editor::hit(editor, x, y))
                .map(ModeUiAction::Habit)
        } else if self.showing_game() && habit_editor::ENTRY.contains(x, y) {
            Some(ModeUiAction::Habit(habit_editor::Action::Enter))
        } else if self.showing_notebook() {
            sim_notebook::hit(x, y).map(ModeUiAction::Notebook)
        } else if self.showing_cut() {
            media_cut::hit(x, y)
        } else if self.showing_mix() {
            audio_mix::AudioMix::hit(x, y)
        } else if self.showing_daw_workspace() {
            daw_workspace::hit(x, y).map(ModeUiAction::AudioDaw)
        } else if self.showing_study() {
            study_panel::StudyPanel::hit(x, y).map(ModeUiAction::StudyCommand)
        } else if self.showing_sim_suite() {
            sim_suite_panel::hit(x, y).map(ModeUiAction::SimSuite)
        } else if self.showing_motor() {
            // The FILES button above the diagram stays in reach.
            motor_panel::hit(x, y).map(ModeUiAction::Motor).or_else(|| {
                hit_test_document_button(self.mode_ui_frame(), self.active_studio, x, y)
            })
        } else {
            hit_test_mode_ui_in(self.mode_ui_frame(), self.active_studio, x, y, false).filter(
                |act| {
                    !((self.showing_game() || !self.workspace.interactive.image_doc_active())
                        && matches!(
                            act,
                            ModeUiAction::ImageLayerAdd
                                | ModeUiAction::ImageLayerPrev
                                | ModeUiAction::ImageLayerNext
                                | ModeUiAction::ImageLayerToggleVisible
                                | ModeUiAction::ImageCyclePbrChannel
                                | ModeUiAction::ImageSyncToHabit
                        ))
                },
            )
        };
        if let Some(action) = action {
            self.dispatch_ui_action(action)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }
}

/// The background job that a button starts.
const fn background_action_for(action: ModeUiAction) -> Option<BackgroundAction> {
    Some(match action {
        ModeUiAction::MediaExportMp4 => BackgroundAction::ExportMp4,
        ModeUiAction::GeoPackageGame => BackgroundAction::PackageGame,
        ModeUiAction::SimSolveAndPublish | ModeUiAction::SimCheckMesh => BackgroundAction::SolveFem,
        _ => return None,
    })
}

/// `text` as one quoted script argument. `None` if no quoting reads back as
/// `text`.
fn quote_argument(text: &str) -> Option<String> {
    ['\'', '"'].into_iter().find_map(|quote| {
        let line = format!("{quote}{text}{quote}");
        let read = script_lexer::tokenize(&line).ok()?;
        (read == [text]).then_some(line)
    })
}

/// `prefix1`, `prefix2` and so on, whichever is not taken yet.
fn unused_name(prefix: &str, taken: impl Fn(&str) -> bool) -> String {
    (1..)
        .map(|n| format!("{prefix}{n}"))
        .find(|name| !taken(name))
        .expect("names never run out")
}
