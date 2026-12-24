//! Dev text input and source history.

use crate::{
    DesktopStudioApp,
    dev_editor::{RenameReview, RenameStep},
    modes_ui::{self, ModeUiAction},
    project_docs::dev_workspace::MAX_QUERY_BYTES,
    studio_shell::StudioId,
    win32_host::HostEvent,
};

impl DesktopStudioApp {
    pub(crate) fn dev_rename_open(&self) -> bool {
        self.active_studio == StudioId::DevSelfHost
            && self.debug.is_none()
            && self.workspace.interactive.dev.code.rename.is_some()
    }

    /// While reviewing, never send a typed character, shortcut or click to
    /// the source buffer underneath. Switching studios retires the review.
    pub(crate) fn dev_rename_event(&mut self, event: HostEvent) -> bool {
        if !self.dev_rename_open() || matches!(event, HostEvent::SelectStudio(_)) {
            return false;
        }
        let Some(mut review) = self.workspace.interactive.dev.code.rename.take() else {
            return false;
        };
        let input = match event {
            HostEvent::Key(key) if !key.repeat => key.default_event(),
            HostEvent::ViewportPointerDown {
                x,
                y,
                right_button: false,
                ..
            } => review.pointer_input(x, y),
            event => Some(event),
        };
        let result = match input {
            Some(HostEvent::TextEscape) => {
                self.mode_status = "Rename cancelled".into();
                return true;
            }
            Some(HostEvent::TextEnter) if review.overflow => {
                Err("Name exceeds the Dev query limit. Backspace to correct it".into())
            }
            Some(HostEvent::TextEnter) => self.dev_rename_root().and_then(|root| {
                review.advance(
                    &mut self.workspace.interactive.dev,
                    &root,
                    &mut self.bg_pool,
                )
            }),
            Some(HostEvent::TextChar(ch)) if !ch.is_control() => {
                review.type_char(ch).map(|()| None)
            }
            Some(HostEvent::TextBackspace) => {
                review.back();
                Ok(None)
            }
            Some(HostEvent::TextCursorMove(delta)) => {
                if let RenameStep::Preview(view) = &mut review.step {
                    view.cursor = view.cursor.saturating_add_signed(delta).min(view.len() - 1);
                    view.confirming = false;
                }
                Ok(None)
            }
            _ => {
                self.workspace.interactive.dev.code.rename = Some(review);
                return true;
            }
        };
        self.mode_status = match result {
            Ok(Some(applied)) => {
                self.mode_status = applied;
                return true;
            }
            Ok(None) => review.status(),
            Err(message) => {
                if let RenameStep::Preview(view) = &mut review.step {
                    view.confirming = false;
                }
                message
            }
        };
        self.workspace.interactive.dev.code.rename = Some(review);
        true
    }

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
            HostEvent::DevJumpError if self.active_studio == StudioId::DevSelfHost => {
                self.execute_mode_ui_action(ModeUiAction::DevJumpError)?;
            }
            _ => {}
        }
        Ok(())
    }
}

impl RenameReview {
    fn type_char(&mut self, ch: char) -> Result<(), String> {
        let field = match &mut self.step {
            RenameStep::Current => &mut self.old,
            RenameStep::Replacement => &mut self.new,
            RenameStep::Preview(view) if ch == ' ' => return view.toggle(),
            RenameStep::Planning(_) | RenameStep::Unverified(_) | RenameStep::Preview(_) => {
                return Ok(());
            }
        };
        if self.overflow || field.len() + ch.len_utf8() > MAX_QUERY_BYTES {
            self.overflow = true;
            return Err("Name exceeds the Dev query limit. Backspace to correct it".into());
        }
        field.push(ch);
        Ok(())
    }

    fn back(&mut self) {
        self.overflow = false;
        match &mut self.step {
            RenameStep::Current => {
                self.old.pop();
            }
            RenameStep::Replacement if !self.new.is_empty() => {
                self.new.pop();
            }
            RenameStep::Replacement => self.step = RenameStep::Current,
            // Leaving drops the job, which cancels it.
            RenameStep::Planning(_) | RenameStep::Unverified(_) => {
                self.step = RenameStep::Replacement;
            }
            RenameStep::Preview(view) if view.confirming => view.confirming = false,
            RenameStep::Preview(_) => self.step = RenameStep::Replacement,
        }
    }

    fn pointer_input(&mut self, x: i32, y: i32) -> Option<HostEvent> {
        if modes_ui::RENAME_CANCEL.contains(x, y) {
            return Some(HostEvent::TextEscape);
        }
        if modes_ui::RENAME_ADVANCE.contains(x, y) {
            return Some(HostEvent::TextEnter);
        }
        if let RenameStep::Preview(view) = &mut self.step {
            if modes_ui::RENAME_TOGGLE.contains(x, y) {
                return Some(HostEvent::TextChar(' '));
            }
            if let Some(row) = modes_ui::rename_row_at(view, x, y) {
                view.cursor = row;
                view.confirming = false;
                return Some(HostEvent::TextCursorMove(0));
            }
        }
        None
    }
}
