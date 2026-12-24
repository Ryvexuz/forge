//! Input for Cut, Offline Mix and the DAW workspace.

use crate::{
    DesktopStudioApp, daw_workspace,
    modes_ui::{self, ModeUiAction},
    win32_host::HostEvent,
};

impl DesktopStudioApp {
    /// Only tab selection, function keys, clicks, close and an allowed DAW
    /// session reload continue to the shell.
    pub(super) fn cut_or_audio_event(&mut self, ev: HostEvent) -> Result<bool, String> {
        match ev {
            HostEvent::SelectStudio(_)
            | HostEvent::FunctionKey(_)
            | HostEvent::Click { .. }
            | HostEvent::Close => {}
            HostEvent::QuickLoadSession if self.showing_daw_workspace() => {
                if let Err(reason) = self.check_daw_song_change() {
                    self.mode_status = reason;
                    return Ok(true);
                }
            }
            HostEvent::ViewportPointerDown {
                x,
                y,
                right_button: false,
                shift,
            } => {
                // Shift+click on BOUNCE or EXPORT asks for the path.
                if shift
                    && self.showing_daw_workspace()
                    && let Some(kind) = daw_workspace::hit(x, y)
                        .map(ModeUiAction::AudioDaw)
                        .and_then(modes_ui::authoring_path_for)
                {
                    self.dispatch_ui_action(ModeUiAction::RequestAuthoringPath(kind))?;
                } else {
                    self.click_mode_ui(x, y)?;
                }
                return Ok(true);
            }
            HostEvent::Undo | HostEvent::Redo if self.showing_cut() => {
                self.dispatch_ui_action(if ev == HostEvent::Undo {
                    ModeUiAction::MediaCutUndo
                } else {
                    ModeUiAction::MediaCutRedo
                })?;
                return Ok(true);
            }
            HostEvent::Undo | HostEvent::Redo => {
                self.step_document_history(ev == HostEvent::Redo);
                return Ok(true);
            }
            // The DAW v2 workspace has no mix to render here.
            HostEvent::SaveLevel if self.showing_cut() || self.showing_mix() => {
                self.dispatch_ui_action(if self.showing_cut() {
                    ModeUiAction::MediaSaveCut
                } else {
                    ModeUiAction::AudioRenderMix
                })?;
                return Ok(true);
            }
            _ => return Ok(true),
        }
        Ok(false)
    }
}
