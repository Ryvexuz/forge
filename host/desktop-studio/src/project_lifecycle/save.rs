//! Named project saves, confirmed overwrites and the untitled quicksave slot.

use super::{QUICKSAVE, file_label, kept_docs};
use crate::{
    DesktopStudioApp, material_graph_session,
    modes_ui::resolve_scratch_file,
    path_requests::{
        PathRequestKind, check_parent_folder, check_writable_target, normalize_request_path,
    },
    project_docs,
    session::{IMPORTED_MESH_DOC, StudioSessionData},
};
use foundation::sha256::sha256;
use std::path::{Path, PathBuf};

/// Studio adds `.bssession` when the typed name has no extension.
fn project_file(raw: &str) -> Result<PathBuf, String> {
    normalize_request_path(PathRequestKind::ProjectSaveAs, raw)
}

impl DesktopStudioApp {
    fn capture_project_with_optional_draft(&self) -> Result<StudioSessionData, String> {
        let Some(draft) = &self.graph_draft else {
            return self.capture_project();
        };
        let dir = self.material_library_dir();
        let mut base = self.capture_session();
        if self.proc_graph.authored {
            self.workspace
                .interactive
                .paint
                .check_source(&self.workspace.context.doc.db)?;
        }
        base.attach_material(
            &self.proc_graph,
            &self.workspace.interactive.paint,
            &self.workspace.context.doc.db,
            &dir,
        )?;
        base.model = self
            .model
            .as_ref()
            .map(|m| (self.model_visible, m.serialize()));
        project_docs::capture_all(self, &mut base)?;
        let envelope = material_graph_session::capture_with_draft(&base, draft, &dir)?;
        let mut data = StudioSessionData::from_text_in(&envelope, &dir)?;
        self.attach_imported_mesh(&mut data);
        self.note_material_capture(&data);
        Ok(data)
    }

    pub(super) fn save_project_via_prompt(
        &mut self,
        path: &Path,
        allow_overwrite: bool,
        create_missing_parents: bool,
    ) -> Result<PathBuf, String> {
        check_parent_folder(path, create_missing_parents)?;
        check_writable_target(path)?;
        if allow_overwrite {
            self.flush_pending_paint()?;
            let data = self.capture_project_with_optional_draft()?;
            self.session_files.save_replacing(path, &data)?;
            self.project_model_digest
                .set(data.model.as_ref().map(|(_, text)| sha256(text.as_bytes())));
            self.adopt_project(path, &data);
            self.mode_status = self.saved_status(path);
            Ok(path.to_owned())
        } else {
            self.save_project_as(path)
        }
    }

    /// Record a project file as the current one after a save. Undo history is
    /// kept, and undoing back to this point is clean again.
    fn adopt_project(&mut self, path: &Path, data: &StudioSessionData) {
        *self.project.path.borrow_mut() = Some(path.to_owned());
        *self.project.docs.borrow_mut() = kept_docs(data);
        self.project_saved_as(data);
        // A mesh that was too large to store is still unsaved.
        let stored = data.studio_doc(IMPORTED_MESH_DOC).is_some();
        self.project
            .imported_mesh
            .set(self.imported_mesh_revision().filter(|_| stored));
        self.mark_all_documents_saved();
    }

    fn saved_status(&self, path: &Path) -> String {
        let mut status = format!("Saved project {}", file_label(path));
        if let (Some(model), Some((file, saved))) = (&self.model, &self.model_saved)
            && model.serialize() != *saved
        {
            status.push_str(&format!(
                ". Model edits are in the project; {} is unchanged until model_save",
                file_label(file)
            ));
        }
        if let Some(mesh) = &self.imported_mesh
            && self.imported_mesh_dirty()
        {
            status.push_str(&format!(". {}", mesh.too_large_notice()));
        }
        status
    }

    /// Save to the current project. Unnamed projects need Save As first.
    pub fn save_project(&mut self) -> Result<PathBuf, String> {
        let path = self
            .project_path()
            .ok_or("Untitled project. Use Save As (Ctrl+Shift+S) or project_save_as <path>")?;
        self.flush_pending_paint()?;
        self.save_project_to(&path)?;
        self.mode_status = self.saved_status(&path);
        Ok(path)
    }

    /// Save to a new name and make it the current project. An existing file
    /// other than the open project is never replaced, even one this session
    /// opened or saved earlier.
    pub fn save_project_as(&mut self, path: &Path) -> Result<PathBuf, String> {
        let path = project_file(&path.to_string_lossy())?;
        self.flush_pending_paint()?;
        self.save_project_to(&path)?;
        self.mode_status = self.saved_status(&path);
        Ok(path)
    }

    /// F6: save the current project, or the Studio quicksave slot when untitled.
    pub(crate) fn quick_save(&mut self) {
        let result = match self.project_path() {
            Some(_) => self.save_project(),
            None => {
                let path = resolve_scratch_file(QUICKSAVE);
                self.flush_pending_paint()
                    .and_then(|_| self.capture_project())
                    .and_then(|data| {
                        self.session_files.save_replacing(&path, &data)?;
                        self.project_model_digest
                            .set(data.model.as_ref().map(|(_, text)| sha256(text.as_bytes())));
                        self.adopt_project(&path, &data);
                        Ok(path)
                    })
            }
        };
        self.mode_status = match result {
            Ok(path) => format!("{} (F6)", self.saved_status(&path)),
            Err(error) => format!("Project save failed: {error}"),
        };
    }

    /// Save to `path` and make it the current project.
    fn save_project_to(&mut self, path: &Path) -> Result<(), String> {
        let data = self.write_project(path)?;
        self.adopt_project(path, &data);
        Ok(())
    }
}
