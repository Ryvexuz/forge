//! Keyboard routing between project actions and individual editors.

use crate::{DesktopStudioApp, path_requests::PathRequestKind, win32_host::HostEvent};
use std::path::Path;

impl DesktopStudioApp {
    /// Editors with their own document keep Ctrl+S and Ctrl+O.
    fn editor_shortcut(&self, ev: HostEvent) -> Option<HostEvent> {
        // The DAW v2 workspace has no file of its own behind Ctrl+S, so it
        // saves the project like the other studios.
        let own_save = self.showing_habit()
            || self.showing_notebook()
            || self.showing_cut()
            || self.showing_mix()
            || self.showing_eda()
            || self.showing_study();
        let own_open = self.showing_habit() || self.showing_eda() || self.showing_study();
        match ev {
            HostEvent::SaveProject if own_save => Some(HostEvent::SaveLevel),
            HostEvent::SaveProject
                if self.active_studio == crate::studio_shell::StudioId::DevSelfHost =>
            {
                Some(HostEvent::DevSaveFile)
            }
            HostEvent::OpenProject if own_open => Some(HostEvent::LoadLevel),
            _ => None,
        }
    }

    /// Handle project shortcuts and the typed path prompt. `None` passes the
    /// event on to the active studio.
    pub(crate) fn project_event(&mut self, ev: HostEvent) -> Result<Option<bool>, String> {
        if self.project.prompt.is_some() {
            self.prompt_event(ev);
            return Ok(Some(true));
        }
        if self.path_requests.is_active() {
            self.path_request_event(ev);
            return Ok(Some(true));
        }
        if !matches!(
            ev,
            HostEvent::SaveProject
                | HostEvent::SaveProjectAs
                | HostEvent::OpenProject
                | HostEvent::NewProject
        ) {
            return Ok(None);
        }
        // Preserve the original keys for the authored board. Translating to
        // SaveLevel/LoadLevel would make them indistinguishable from the
        // explicit Ctrl+L / Ctrl+Shift+L scratch grid shortcuts.
        if self.showing_eda()
            && self.eda_board_doc().is_some()
            && matches!(ev, HostEvent::SaveProject | HostEvent::OpenProject)
        {
            return Ok(None);
        }
        if let Some(own) = self.editor_shortcut(ev) {
            return self.dispatch_host_event(own).map(Some);
        }
        if self.showing_habit() {
            self.mode_status = "Leave Level Editor before changing the project".into();
            return Ok(Some(true));
        }
        let current = self.project_path();
        match ev {
            HostEvent::SaveProject if current.is_some() => {
                if let Err(error) = self.save_project() {
                    self.mode_status = format!("Project save failed: {error}");
                }
            }
            HostEvent::SaveProject | HostEvent::SaveProjectAs => {
                self.open_path_request(
                    PathRequestKind::ProjectSaveAs,
                    current.map(|p| p.display().to_string()).unwrap_or_default(),
                );
            }
            HostEvent::OpenProject if self.graph_draft.is_some() => {
                self.mode_status = "Assign or discard the graph draft first".into();
            }
            HostEvent::OpenProject => {
                let folder = current
                    .as_deref()
                    .and_then(Path::parent)
                    .filter(|p| !p.as_os_str().is_empty())
                    .map(|p| format!("{}/", p.display()))
                    .unwrap_or_default();
                self.open_path_request(PathRequestKind::ProjectOpen, folder);
            }
            _ if self.project_is_dirty() => self.open_confirm_new(),
            _ => self.reset_project(),
        }
        Ok(Some(true))
    }
}
