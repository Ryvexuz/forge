//! Creating and editing the CAD part open in Studio.
//!
//! A part comes from an [`OcctBrepPreset`] sized by the CAD panel. Its named dimensions can then
//! be edited, undone and redone until it is closed. Every action works on the one open
//! [`CadWorkspace`], so exports, FEM and the saved project all see the edited part.
//!
//! An action that fails returns an error and changes nothing. All of them except closing need the
//! native OCCT library and say so when it is missing.

use crate::DesktopStudioApp;
use crate::cad_workspace::{ActiveCadPart, CadDimension, CadWorkspace, OcctBrepPreset};
use crate::project_lifecycle::StudioDoc;
use crate::studio_shell::StudioMode;

/// The open part itself is `DesktopStudioApp::cad_part`, and its undo history is part of it.
#[derive(Debug, Default)]
pub(crate) struct State {}

const NO_PART: &str = "no CAD part is open";

/// Status line for a finished CAD FEM run, marked as approximate.
///
/// The solver uses a voxel mesh. That is good enough to compare designs and for displacement, but
/// not to judge peak surface stress. The mark comes first because panels cut long status lines.
pub fn approximate_fem_status(status: &str) -> String {
    if status.contains("approximate") {
        return status.to_owned();
    }
    let detail = status.strip_prefix("Live CAD FEM ").unwrap_or(status);
    format!("approximate FEM {detail}")
}

impl DesktopStudioApp {
    /// Opens a new part built from `preset` with the CAD panel's dimensions and fillet radius.
    ///
    /// Refuses while another part is open, so unsaved edits are never replaced silently.
    pub fn create_cad_part(&mut self, preset: OcctBrepPreset) -> Result<(), String> {
        if self.showing_study() {
            return Err("Use Study CAM for this project or return to the CAD preset".into());
        }
        if let Some(open) = self.active_cad_part() {
            return Err(format!(
                "CAD part `{}` is already open; close it first",
                open.part_id()
            ));
        }
        let part = CadWorkspace::from_occt_brep_preset(preset, &self.workspace.interactive.cad)?;
        let volume_mm3 = part.mass_properties()?.volume_mm3;
        self.set_cad_workspace(part);
        self.workspace.switch_mode(StudioMode::Cad);
        self.mode_status = format!("CAD new {}: {volume_mm3:.0} mm3", preset.name());
        Ok(())
    }

    /// The named dimensions of the open part. Works without OCCT.
    pub fn cad_part_dimensions(&self) -> Result<Vec<CadDimension>, String> {
        self.active_cad_part()
            .map(ActiveCadPart::named_dimensions)
            .ok_or_else(|| NO_PART.to_owned())
    }

    /// Sets the dimension `key` (see [`CadDimension::key`]) of the open part.
    pub fn edit_cad_part_dimension(&mut self, key: &str, value_mm: f64) -> Result<(), String> {
        let before = self
            .live_cad_part()?
            .edit_named_dimension(key, value_mm)?
            .value_mm;
        self.mode_status = format!("CAD {key}: {before:.3} -> {value_mm:.3} mm");
        Ok(())
    }

    /// Reverts the latest edit of the open part.
    pub fn undo_cad_part(&mut self) -> Result<(), String> {
        self.live_cad_part()?.undo()?;
        self.mode_status = "CAD undo".to_owned();
        Ok(())
    }

    /// Applies the latest undone edit of the open part again.
    pub fn redo_cad_part(&mut self) -> Result<(), String> {
        self.live_cad_part()?.redo()?;
        self.mode_status = "CAD redo".to_owned();
        Ok(())
    }

    /// Closes the open part. The saved project keeps its copy until the next save.
    pub fn close_cad_part(&mut self) -> Result<(), String> {
        let part_id = self.active_cad_part().ok_or(NO_PART)?.part_id().to_owned();
        let unsaved = self.dirty_documents().contains(&StudioDoc::Cad);
        self.set_active_cad_part(None);
        let note = if unsaved { " (unsaved)" } else { "" };
        self.mode_status = format!("CAD closed {part_id}{note}");
        Ok(())
    }

    /// Runs `cad_live_fem` on the open part and marks the status line as approximate.
    ///
    /// `args` are the verb's own: `fix=side`, `side=fx:fy:fz` in newtons and `cells=n`.
    pub fn run_cad_part_fem(
        &mut self,
        name: &str,
        material: &str,
        args: &[&str],
    ) -> Result<String, String> {
        let mut tokens = vec!["cad_live_fem", name, material];
        tokens.extend(args);
        let reply = self.live_command(&tokens)?;
        self.mode_status = approximate_fem_status(&self.mode_status);
        Ok(reply)
    }

    /// The open part, evaluated first if its project was opened without OCCT.
    fn live_cad_part(&mut self) -> Result<&mut CadWorkspace, String> {
        let upgraded = match self.active_cad_part().ok_or(NO_PART)? {
            ActiveCadPart::Live(_) => None,
            ActiveCadPart::Deferred(part) => Some(part.upgrade_to_live()?),
        };
        if let Some(part) = upgraded {
            self.set_cad_workspace(part);
        }
        self.cad_workspace_mut().ok_or_else(|| NO_PART.to_owned())
    }
}
