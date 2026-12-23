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

use crate::DesktopStudioApp;
use crate::modes_ui::resolve_scratch_file;
use crate::path_requests::{
    check_parent_folder, check_writable_target, target_exists, write_bytes_atomic,
};

/// Exports of the authored documents to a path chosen in the path prompt.
/// File exports replace an existing file only with `allow_overwrite`. Folder
/// exports never replace anything.
impl DesktopStudioApp {
    /// Copies the open part to STEP AP214 at exactly the requested path.
    /// A bound script output uses an existing parent and forbids overwrites.
    /// The path prompt may separately confirm folder creation or replacement.
    pub(crate) fn export_cad_part_step_to_path(
        &mut self,
        out_path: &Path,
        create_missing_parents: bool,
        allow_overwrite: bool,
    ) -> Result<(), String> {
        // Refuse a bad destination before asking OCCT to evaluate a deferred
        // part. Publication below still checks for a competing creator.
        check_parent_folder(out_path, create_missing_parents)?;
        if !allow_overwrite && target_exists(out_path) {
            return Err(format!(
                "Target exists — refusing to overwrite {}",
                out_path.display()
            ));
        }
        check_writable_target(out_path)?;
        let step = self.with_cad_part_for_export(|part| {
            let step = part.export_step_ap214()?;
            write_bytes_atomic(
                out_path,
                &step.step_bytes,
                create_missing_parents,
                allow_overwrite,
            )?;
            Ok(step)
        })?;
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
        let dxf = self.with_cad_part_for_export(|part| {
            let dxf = part.export_dxf_r12(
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
            Ok(dxf)
        })?;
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
        self.mode_status = self.export_game_package_to_new_folder(dir, create_missing_parents)?;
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
