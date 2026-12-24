//! Background job controls shared by scripts and Studio tools.

use std::path::Path;

use super::{CommandOrigin, DesktopStudioApp, ScriptLine, on_or_off};
use crate::background_actions::{BackgroundAction, MeshFormat};

impl DesktopStudioApp {
    /// The palette uses the same parsed destination and update contract as
    /// the blocking verb. A bound script line still completes immediately.
    pub(super) fn package_game_verb(
        &mut self,
        origin: CommandOrigin,
        dir: &Path,
    ) -> Result<(), String> {
        if origin == CommandOrigin::Palette && self.background_ui_actions() {
            self.start_game_package(dir, None).map(drop)
        } else {
            self.export_portable_game_package(dir, None).map(drop)
        }
    }

    pub(super) fn viewport_mesh_verb(
        &mut self,
        origin: CommandOrigin,
        path: &Path,
    ) -> Result<(), String> {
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
        match origin {
            CommandOrigin::Script => self.import_mesh_now(format, path),
            CommandOrigin::Palette | CommandOrigin::Ui => {
                self.import_mesh_from_prompt(format, path)
            }
        }
    }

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
