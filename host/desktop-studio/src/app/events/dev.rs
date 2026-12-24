//! Dev text input and source history.

use crate::{
    DesktopStudioApp, modes_ui::ModeUiAction, studio_shell::StudioId, win32_host::HostEvent,
};

impl DesktopStudioApp {
    /// The shell selects the history owner and guards debugger shortcuts.
    /// Vertical navigation and search stay available in read-only views.
    pub(super) fn dev_text_event(&mut self, ev: HostEvent) -> Result<(), String> {
        match ev {
            HostEvent::Undo => {
                if self.workspace.interactive.dev.undo_edit() {
                    self.mode_status = "dev edit undo".into();
                }
            }
            HostEvent::Redo => {
                if self.workspace.interactive.dev.redo_edit() {
                    self.mode_status = "dev edit redo".into();
                }
            }
            HostEvent::TextChar(ch) => {
                if self.is_dev_text_editing() {
                    self.workspace.interactive.dev.insert_char(ch);
                }
            }
            HostEvent::TextBackspace => {
                if self.is_dev_text_editing() {
                    self.workspace.interactive.dev.backspace();
                }
            }
            HostEvent::TextEnter => {
                if self.is_dev_text_editing() {
                    self.workspace.interactive.dev.insert_newline();
                }
            }
            HostEvent::TextEscape => {
                if self.is_dev_text_editing() {
                    self.workspace.interactive.dev.toggle_editing();
                    self.mode_status = "dev: read-only".to_string();
                }
            }
            HostEvent::TextCursorMove(delta) => {
                if self.active_studio == StudioId::DevSelfHost {
                    self.workspace.interactive.dev.move_cursor(delta);
                }
            }
            HostEvent::TextColMove(delta) => {
                if self.is_dev_text_editing() {
                    self.workspace.interactive.dev.move_col(delta);
                }
            }
            HostEvent::TextHome => {
                if self.is_dev_text_editing() {
                    self.workspace.interactive.dev.cursor_home();
                }
            }
            HostEvent::TextEnd => {
                if self.is_dev_text_editing() {
                    self.workspace.interactive.dev.cursor_end();
                }
            }
            HostEvent::DevFindNext => {
                if self.active_studio == StudioId::DevSelfHost {
                    let q = if self.workspace.interactive.dev.search_query.is_empty() {
                        "fn ".to_string()
                    } else {
                        self.workspace.interactive.dev.search_query.clone()
                    };
                    if let Some(ln) = self.workspace.interactive.dev.find_next(&q) {
                        self.mode_status = format!("match '{q}' line {}", ln + 1);
                    } else {
                        self.mode_status = format!("no match for '{q}'");
                    }
                }
            }
            HostEvent::DevSaveFile => {
                if self.active_studio == StudioId::DevSelfHost {
                    self.dispatch_ui_action(ModeUiAction::DevSaveFile)?;
                }
            }
            HostEvent::DevJumpError => {
                if self.active_studio == StudioId::DevSelfHost {
                    self.execute_mode_ui_action(ModeUiAction::DevJumpError)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}
