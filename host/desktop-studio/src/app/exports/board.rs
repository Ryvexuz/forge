use std::path::Path;

use crate::DesktopStudioApp;
use crate::path_requests::{write_bytes_atomic, write_folder_staged};

impl DesktopStudioApp {
    /// Exports the verified fabrication bundle of the open `.bspcb2` board, or
    /// the review bundle of the grid board when no board document is open.
    pub(crate) fn export_eda_gerber_to_folder(
        &mut self,
        dir: &Path,
        create_missing_parents: bool,
    ) -> Result<(), String> {
        let command = if self.eda_board_doc().is_some() {
            "eda_doc_export"
        } else {
            "eda_export"
        };
        write_folder_staged(dir, create_missing_parents, |staged| {
            self.eda_command(&format!("{command} {}", staged.display()))
        })?;
        self.mode_status = format!("Exported Gerber files to {}", dir.display());
        Ok(())
    }

    /// Saves the open board document as `.bspcb2`.
    pub(crate) fn save_eda_board_to_path(
        &mut self,
        path: &Path,
        create_missing_parents: bool,
        allow_overwrite: bool,
    ) -> Result<(), String> {
        let board = self
            .eda_board_doc()
            .ok_or("No active .bspcb2 board document")?;
        let name = board.name.clone();
        let text = board.encode_bspcb2()?;
        write_bytes_atomic(
            path,
            text.as_bytes(),
            create_missing_parents,
            allow_overwrite,
        )?;
        self.mark_eda_doc_saved();
        self.mode_status = format!("Saved board {name}");
        Ok(())
    }
}
