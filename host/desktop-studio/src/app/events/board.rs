//! Input for the EDA board.

use crate::{
    DesktopStudioApp, modes_ui::ModeUiAction, path_requests::AuthoringPathKind,
    win32_host::HostEvent,
};

impl DesktopStudioApp {
    /// Keep unhandled board input from reaching the terrain underneath.
    pub(super) fn eda_event(&mut self, ev: HostEvent) -> Result<bool, String> {
        let action = match ev {
            HostEvent::SelectStudio(_)
            | HostEvent::FunctionKey(_)
            | HostEvent::Click { .. }
            | HostEvent::Close => None,
            HostEvent::ViewportPointerDown {
                x,
                y,
                right_button: false,
                ..
            } => {
                self.click_mode_ui(x, y)?;
                return Ok(true);
            }
            HostEvent::SaveProject => Some(ModeUiAction::RequestAuthoringPath(
                AuthoringPathKind::SaveEdaBoard,
            )),
            HostEvent::OpenProject => Some(ModeUiAction::RequestAuthoringPath(
                AuthoringPathKind::OpenEdaBoard,
            )),
            HostEvent::SaveLevel => Some(ModeUiAction::EdaProject("eda_save")),
            HostEvent::LoadLevel => Some(ModeUiAction::EdaProject("eda_open")),
            HostEvent::RunPreset => Some(ModeUiAction::EdaRunDrc),
            HostEvent::Undo => Some(ModeUiAction::DocumentUndo),
            HostEvent::Redo => Some(ModeUiAction::DocumentRedo),
            _ => return Ok(true),
        };
        if let Some(action) = action {
            self.dispatch_ui_action(action)?;
            return Ok(true);
        }
        Ok(false)
    }
}
