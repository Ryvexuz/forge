//! Deliverable exports: CAD, geo, image and DCC files, playable levels and the
//! deliverables bundle.

mod art;
mod audio;
mod board;
mod editorial;
mod level;
mod map;
mod portfolio;
mod preset;

pub use portfolio::{export_deliverables_bundle, export_deliverables_bundle_with_session};

use std::path::{Path, PathBuf};

use crate::modes_ui::resolve_scratch_file;
use crate::path_requests::{write_bytes_atomic, write_folder_staged};
use crate::{DesktopStudioApp, cad_workspace};

/// Exports of the authored documents to a path chosen in the path prompt.
/// File exports replace an existing file only with `allow_overwrite`. Folder
/// exports never replace anything.
impl DesktopStudioApp {
    /// The open CAD part, evaluated first if its project was opened without OCCT.
    fn open_cad_part_for_export(&mut self) -> Result<&cad_workspace::CadWorkspace, String> {
        const NO_PART: &str = "no CAD part is open";
        if self.showing_study() {
            return Err("Use Study CAM for this project or return to the CAD preset".into());
        }
        let deferred = self.active_cad_part().ok_or(NO_PART)?.as_deferred();
        if let Some(live) = deferred.map(|part| part.upgrade_to_live()).transpose()? {
            self.set_cad_workspace(live);
        }
        self.cad_workspace().ok_or_else(|| NO_PART.to_owned())
    }

    /// Exports the open CAD part, not the panel's preset solid, as STEP AP214.
    pub(crate) fn export_cad_part_step_to_path(
        &mut self,
        out_path: &Path,
        create_missing_parents: bool,
        allow_overwrite: bool,
    ) -> Result<(), String> {
        let step = self.open_cad_part_for_export()?.export_step_ap214()?;
        write_bytes_atomic(
            out_path,
            &step.step_bytes,
            create_missing_parents,
            allow_overwrite,
        )?;
        self.last_step_export_path = Some(out_path.to_path_buf());
        self.mode_status = format!(
            "STEP {} ({}B, {} faces)",
            step.part_id,
            step.step_bytes.len(),
            step.counts.faces
        );
        Ok(())
    }

    /// Exports top, front and right views of the open CAD part as DXF R12.
    pub(crate) fn export_cad_part_dxf_to_path(
        &mut self,
        out_path: &Path,
        create_missing_parents: bool,
        allow_overwrite: bool,
    ) -> Result<(), String> {
        let dxf = self.open_cad_part_for_export()?.export_dxf_r12(
            &[
                assemblies_drawings::ViewKind::Top,
                assemblies_drawings::ViewKind::Front,
                assemblies_drawings::ViewKind::Right,
            ],
            &assemblies_drawings::OcctProjectionOptions::default(),
        )?;
        write_bytes_atomic(
            out_path,
            dxf.dxf_text.as_bytes(),
            create_missing_parents,
            allow_overwrite,
        )?;
        self.mode_status = format!("DXF {} ({}B)", dxf.part_id, dxf.dxf_text.len());
        Ok(())
    }

    /// Saves the shown editable model, which then belongs to `path`.
    pub(crate) fn save_model_to_path(
        &mut self,
        path: &Path,
        create_missing_parents: bool,
        allow_overwrite: bool,
    ) -> Result<(), String> {
        // Reports why there is no model to save, for example a hidden one.
        self.model_command("query model")?;
        let text = self.model.as_ref().ok_or("no editable model")?.serialize();
        write_bytes_atomic(
            path,
            text.as_bytes(),
            create_missing_parents,
            allow_overwrite,
        )?;
        self.model_saved = Some((path.to_path_buf(), text));
        self.mode_status = format!("Saved {}", path.display());
        Ok(())
    }

    /// Exports a verified portable game package to a new folder.
    pub(crate) fn export_game_package_to_folder(
        &mut self,
        dir: &Path,
        create_missing_parents: bool,
    ) -> Result<(), String> {
        write_folder_staged(dir, create_missing_parents, |staged| {
            self.export_portable_game_package(staged, None)
        })?;
        self.mode_status = format!("Exported game to {}", dir.display());
        Ok(())
    }
}

fn write_scratch_bytes(filename: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    let out_path = resolve_scratch_file(filename);
    if let Some(parent) = out_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create scratch output dir: {e}"))?;
    }
    std::fs::write(&out_path, bytes)
        .map_err(|e| format!("failed to write {}: {e}", out_path.display()))?;
    Ok(out_path)
}

pub(crate) fn write_scratch_text(filename: &str, contents: &str) -> Result<PathBuf, String> {
    write_scratch_bytes(filename, contents.as_bytes())
}
