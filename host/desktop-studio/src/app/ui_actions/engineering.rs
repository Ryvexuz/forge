//! CAD, EDA and simulation edits and document history.

use super::*;

impl DesktopStudioApp {
    /// Stage against the latest proposed inputs. A sequence of rapid presses
    /// produces a single accepted command, including its solved after-state.
    fn edit_simulation(&mut self, edit: SimEdit) -> Result<bool, String> {
        if self.sim_edit_group_active() {
            return Err("A Sim edit group is already active".into());
        }
        let current = &self.workspace.interactive.sim;
        let background = self.background_ui_actions();
        let basis = if background {
            self.proposed_beam().unwrap_or(current)
        } else {
            current
        };
        let target = crate::document_undo::stage_sim_edit(basis, &edit)?;
        if crate::document_undo::sim_authored_eq(basis, &target) {
            return Ok(background && self.proposed_beam().is_some());
        }
        if background {
            self.propose_beam_edit(edit, target)?;
            return Ok(true);
        }
        self.accept_sim_edit(edit, target, |sim, doc| {
            capability_pipeline::execute_real_fem_solve(sim, doc).map(drop)
        })?;
        Ok(false)
    }

    /// Begin and end on the owner thread. The undo stack is touched only
    /// after the atomic document publication has succeeded. In particular a
    /// failed solve cannot consume an existing redo branch.
    pub(crate) fn accept_sim_edit(
        &mut self,
        edit: SimEdit,
        mut next: crate::studio_shell::SimStudioState,
        publish: impl FnOnce(
            &mut crate::studio_shell::SimStudioState,
            &mut live_link::LiveDocument,
        ) -> Result<(), String>,
    ) -> Result<(), String> {
        self.sim_begin_undo_group("Sim edit")?;
        let accepted = publish(&mut next, &mut self.workspace.context.doc)
            .and_then(|()| self.record_sim_edit(edit, next));
        if let Err(error) = accepted {
            self.sim_abort_undo_group()?;
            return Err(error);
        }
        self.sim_commit_undo_group()
    }

    /// Undoes or redoes the open CAD, EDA, Sim or Audio pattern document and
    /// says what happened in the status. Returns `false` for a studio that has
    /// none of them, whose own history then applies.
    pub(crate) fn step_document_history(&mut self, redo: bool) -> bool {
        let sim_before = if self.active_undo_document() == Some(DocumentKind::Sim) {
            if self.background_ui_actions() {
                if let Err(message) = self.propose_sim_history(redo) {
                    self.show_ui_error("Solve failed", &message);
                }
                return true;
            }
            Some(self.workspace.interactive.sim.clone())
        } else {
            None
        };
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
                    && let Some(before) = sim_before
                    && let Err(message) = self.refresh_beam_after_history()
                {
                    let reason = match self.restore_beam_history(if redo { 1 } else { -1 }, before)
                    {
                        Ok(()) => message,
                        Err(rollback) => format!("{message}. {rollback}"),
                    };
                    self.show_ui_error("Solve failed", &reason);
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
    pub(super) fn with_eda_history<T>(
        &mut self,
        run: impl FnOnce(&mut Self) -> Result<T, String>,
    ) -> Result<T, String> {
        let grid = self.workspace.interactive.eda.clone();
        let board = self.eda_board_doc.clone();
        // A direct command can change the active layer before routing or
        // reporting fails. Restore the originals on any failure before the
        // accepted edit reaches history, including revision validation.
        let checked = run(self).and_then(|reply| {
            let revision = |doc: &Option<EdaBoardDocument>| {
                doc.as_ref()
                    .map(EdaBoardDocument::revision_sha256)
                    .transpose()
            };
            let board_changed =
                board != self.eda_board_doc && revision(&board)? != revision(&self.eda_board_doc)?;
            Ok((reply, board_changed))
        });
        let (reply, board_changed) = match checked {
            Ok(result) => result,
            Err(error) => {
                self.eda_board_doc = board;
                self.workspace.interactive.eda = grid;
                return Err(error);
            }
        };
        let status = self.mode_status.clone();
        // Each command targets one surface. A DRC check updates only a
        // report and must leave the history selection unchanged.
        if board_changed {
            let edited = std::mem::replace(&mut self.eda_board_doc, board);
            self.eda_apply_undoable_edit(EdaEdit::replace_board(edited))?;
        }
        let edited: &EdaStudioState = &self.workspace.interactive.eda;
        if (
            edited.active_layer,
            &edited.top_copper,
            &edited.bottom_copper,
        ) != (grid.active_layer, &grid.top_copper, &grid.bottom_copper)
        {
            let edited = std::mem::replace(&mut self.workspace.interactive.eda, grid);
            self.record_grid_edit(edited)?;
        }
        self.mode_status = status;
        Ok(reply)
    }

    pub(super) fn cad_part_action(&mut self, action: CadPartAction) -> Result<(), String> {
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

    pub(super) fn eda_board_action(&mut self, action: EdaBoardAction) -> Result<(), String> {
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

    pub(super) fn ui_cad_cycle_solid(&mut self) -> Result<(), String> {
        self.workspace.switch_mode(StudioMode::Cad);
        self.cad_apply_panel_edit(CadPanelEdit::CycleSolid)?;
        self.mode_status = format!("solid: {}", self.workspace.interactive.cad.solid_name());
        Ok(())
    }

    pub(super) fn ui_cad_adjust_fillet(&mut self, delta: f32) -> Result<(), String> {
        self.cad_apply_panel_edit(CadPanelEdit::AdjustFillet(delta))?;
        let mm = self.workspace.interactive.cad.fillet_r_m * 1000.0;
        self.mode_status = format!("fillet: {mm:.1}mm");
        Ok(())
    }

    pub(super) fn ui_eda_toggle_layer(&mut self) -> Result<(), String> {
        self.eda_apply_undoable_edit(EdaEdit::ToggleLayer)?;
        self.mode_status = if self.workspace.interactive.eda.active_layer == 0 {
            "EDA layer: TOP".to_string()
        } else {
            "EDA layer: BOT".to_string()
        };
        Ok(())
    }

    pub(super) fn ui_motor(&mut self, command: motor_panel::MotorAction) -> Result<(), String> {
        if self.active_studio != StudioId::SimAnalysis || self.playtest.is_some() {
            return Err("switch to Sim to edit a motor diagram".into());
        }
        self.mode_status = self.workspace.interactive.motor.apply(command)?;
        Ok(())
    }

    pub(super) fn ui_sim_suite(
        &mut self,
        action: sim_suite_panel::SimSuiteAction,
    ) -> Result<(), String> {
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
        Ok(())
    }

    pub(super) fn ui_sim_cycle_preset(&mut self) -> Result<(), String> {
        if self.edit_simulation(SimEdit::CyclePreset)? {
            return Ok(());
        }
        self.mode_status = format!("sim: {}", self.workspace.interactive.sim.preset_name());
        Ok(())
    }

    pub(super) fn ui_sim_toggle_footprint(&mut self) -> Result<(), String> {
        if self
            .proposed_beam()
            .unwrap_or(&self.workspace.interactive.sim)
            .preset_idx
            == 1
        {
            if self.edit_simulation(SimEdit::ToggleSupportedStrip)? {
                return Ok(());
            }
            self.mode_status = if self.workspace.interactive.sim.supported_strip {
                "Uniform load over middle quarter".into()
            } else {
                "Midspan line load".into()
            };
        }
        Ok(())
    }

    pub(super) fn ui_sim_adjust_load(&mut self, delta: f32) -> Result<(), String> {
        if self.edit_simulation(SimEdit::AdjustLoad(delta))? {
            return Ok(());
        }
        self.mode_status = format!("load: {:.0} kN", self.workspace.interactive.sim.load_kn);
        Ok(())
    }

    pub(super) fn ui_sim_adjust_stiffness(&mut self, delta: f32) -> Result<(), String> {
        if self.edit_simulation(SimEdit::AdjustStiffness(delta))? {
            return Ok(());
        }
        self.mode_status = format!("E: {:.0} GPa", self.workspace.interactive.sim.stiffness_gpa);
        Ok(())
    }
}
