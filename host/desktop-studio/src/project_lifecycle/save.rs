//! Named project saves, confirmed overwrites and the untitled quicksave slot.

use super::{QUICKSAVE, file_label, kept_docs};
use crate::{
    DesktopStudioApp,
    modes_ui::resolve_scratch_file,
    path_requests::{
        PathRequestKind, check_parent_folder, check_writable_target, normalize_request_path,
    },
    session::{IMPORTED_MESH_DOC, StudioSessionData, storage::ProjectPath},
};
use std::path::{Path, PathBuf};

/// Studio adds `.bssession` when the typed name has no extension.
fn project_file(raw: &str) -> Result<PathBuf, String> {
    normalize_request_path(PathRequestKind::ProjectSaveAs, raw)
}

impl DesktopStudioApp {
    pub(super) fn save_project_via_prompt(
        &mut self,
        path: &Path,
        allow_overwrite: bool,
        create_missing_parents: bool,
    ) -> Result<PathBuf, String> {
        check_parent_folder(path, create_missing_parents)?;
        check_writable_target(path)?;
        if allow_overwrite {
            self.save_replacing_project(path)
        } else {
            self.save_project_as(path)
        }
    }

    pub(crate) fn project_destination(&self, path: &Path) -> Result<ProjectPath, String> {
        self.check_math_replacement()?;
        if let Some(policy) = &self.session_files.policy {
            policy.check_project(path)?;
            let folder = path.parent().ok_or("Missing project folder")?;
            self.artifact_index()?.check_paths(folder, policy)?;
        }
        let project = ProjectPath::for_save(path, self.needs_material_library())?;
        if let Some(policy) = &self.session_files.policy {
            policy.check(project.key())?;
            policy.check_folder(&self.material_library_dir())?;
        }
        self.check_material_library_at(project.key().parent().ok_or("Missing project folder")?)?;
        // A project may replace its own file. Its saved clip bindings must
        // still point to footage after a confirmed overwrite or quicksave.
        self.bound_footage_sources()
            .check_outputs([project.key()])?;
        Ok(project)
    }

    /// Only a confirmed overwrite or the Studio-owned untitled quicksave slot.
    fn save_replacing_project(&mut self, path: &Path) -> Result<PathBuf, String> {
        self.commit_project(path, true)
    }

    /// Record a project file as the current one after a save. Undo history is
    /// kept, and undoing back to this point is clean again.
    fn adopt_project(&mut self, path: &Path, data: &StudioSessionData) {
        *self.project.path.borrow_mut() = Some(path.to_owned());
        self.replace_retained_docs(kept_docs(data));
        self.project_saved_as(data);
        // A mesh that was too large to store is still unsaved.
        let stored = data.studio_doc(IMPORTED_MESH_DOC).is_some();
        self.project
            .imported_mesh
            .set(self.imported_mesh_revision().filter(|_| stored));
        self.mark_all_documents_saved();
    }

    fn saved_status(
        &self,
        path: &Path,
        data: &StudioSessionData,
        omitted_mesh: Option<&str>,
    ) -> String {
        let mut status = format!("Saved project {}", file_label(path));
        if let (Some(model), Some((file, saved))) = (&self.model, &self.model_saved)
            && model.serialize() != *saved
        {
            status.push_str(&format!(
                ". Model edits are in the project; {} is unchanged until model_save",
                file_label(file)
            ));
        }
        if let Some(notice) = omitted_mesh {
            status.push_str(". ");
            status.push_str(notice);
        }
        if let Some(notice) = self.session_notice(data) {
            status.push_str(". ");
            status.push_str(&notice);
        }
        status
    }

    /// Late imports and live runs may replace an ordinary Save or F6
    /// confirmation. Model, mesh and dependency warnings take priority.
    pub(crate) fn showing_plain_project_save(&self) -> bool {
        let Some(notice) = self.mode_status.strip_prefix("Saved project ") else {
            return false;
        };
        let Some(path) = self.project_path() else {
            return false;
        };
        let label = file_label(&path);
        notice == label || notice.strip_suffix(" (F6)") == Some(label.as_str())
    }

    pub(crate) fn showing_project_save_warning(&self) -> bool {
        self.mode_status.starts_with("Project save failed: ")
            || (self.mode_status.starts_with("Saved project ")
                && !self.showing_plain_project_save())
    }

    /// Save to the current project. Unnamed projects need Save As first.
    pub fn save_project(&mut self) -> Result<PathBuf, String> {
        let path = self
            .project_path()
            .ok_or("Untitled project. Use Save As (Ctrl+Shift+S) or project_save_as <path>")?;
        self.save_project_to(&path)
    }

    /// Save to a new name and make it the current project. An existing file
    /// other than the open project is never replaced, even one this session
    /// opened or saved earlier.
    pub fn save_project_as(&mut self, path: &Path) -> Result<PathBuf, String> {
        let path = project_file(&path.to_string_lossy())?;
        self.save_project_to(&path)
    }

    /// F6: save the current project, or the Studio quicksave slot when untitled.
    pub(crate) fn quick_save(&mut self) {
        let result = match self.project_path() {
            Some(_) => self.save_project(),
            None => self.save_replacing_project(&resolve_scratch_file(QUICKSAVE)),
        };
        match result {
            Ok(_) => self.mode_status.push_str(" (F6)"),
            Err(error) if self.project_path().is_none() && self.needs_material_library() => {
                self.mode_status = format!(
                    "Project save failed: {error}. Use Save As beside the linked material groups."
                );
            }
            Err(error) => self.mode_status = format!("Project save failed: {error}"),
        }
    }

    /// Save to an observed project or create a new file exclusively.
    fn save_project_to(&mut self, path: &Path) -> Result<PathBuf, String> {
        self.commit_project(path, false)
    }

    fn commit_project(&mut self, path: &Path, replace: bool) -> Result<PathBuf, String> {
        let path = &self.named_path(path);
        self.flush_pending_paint()?;
        let capture = self.capture_project_to(Some(path))?;
        let project = self.project_destination(path)?;
        let key = project.key().to_owned();
        let sources = self.daw_io.sources.clone();
        let mut current = sources.current();
        if replace {
            self.session_files.save_replacing(project, &capture.data)?;
        } else {
            self.session_files.save_project(
                project,
                self.project_path().as_deref(),
                &capture.data,
            )?;
        }
        self.note_project_model(&capture.data);
        if self.project_path().as_deref() != Some(path)
            && self.material_panel.folder() != key.parent()
        {
            self.material_panel.beside(&key);
        }
        self.adopt_project(path, &capture.data);
        *current = self.export_sources();
        drop(current);
        self.mode_status = self.saved_status(path, &capture.data, capture.omitted_mesh.as_deref());
        let _ = self.report_project_dependencies();
        Ok(path.to_owned())
    }
}
