//! Background job controls shared by scripts and Studio tools.

use super::{DesktopStudioApp, ScriptLine, on_or_off};
use crate::background_actions::BackgroundAction;

impl DesktopStudioApp {
    pub(super) fn background_verb(&mut self, line: &ScriptLine<'_>) -> Result<String, String> {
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
}
