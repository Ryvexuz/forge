//! Guard unsaved editors even when another Studio tab is active.
use crate::{
    DesktopStudioApp,
    modes_ui::{UiRect, draw_button},
    viewport::rgb,
    win32_host::HostEvent,
};

const KEEP: UiRect = UiRect::new(388, 410, 224, 44);
const DISCARD: UiRect = UiRect::new(652, 410, 240, 44);

#[derive(Clone, Copy, Default, PartialEq)]
pub(super) enum Prompt {
    #[default]
    Hidden,
    // Don't accept a click queued before the prompt was drawn.
    Opening,
    Visible,
    Keeping,
    Discarding,
}

impl DesktopStudioApp {
    /// Every editor and studio document with changes that are not saved.
    pub fn unsaved_documents(&self) -> Vec<&'static str> {
        let mut editors = Vec::new();
        if self.graph_draft.is_some() {
            editors.push("Graph draft");
        }
        if self.has_pending_math_graph() {
            editors.push("Math graph");
        }
        if self.habit.as_ref().is_some_and(|editor| editor.dirty()) {
            editors.push("Level");
        }
        if self.model_dirty() {
            editors.push("Model");
        }
        if self.mix.as_ref().is_some_and(|mix| mix.dirty()) {
            editors.push("Audio mix");
        }
        if self.has_pending_recording() {
            editors.push("DAW recording");
        }
        if self.cut_editor.as_ref().is_some_and(|cut| cut.dirty()) {
            editors.push("Media cut");
        }
        if self.notebook.as_ref().is_some_and(|book| book.dirty()) {
            editors.push("Sim notebook");
        }
        if self
            .workspace
            .interactive
            .dev
            .require_clean_buffers()
            .is_err()
        {
            editors.push("Dev source");
        }
        editors.extend(self.dirty_documents().into_iter().map(|doc| doc.label()));
        editors
    }

    pub(super) fn confirming_close(&self) -> bool {
        self.close_prompt != Prompt::Hidden
    }

    /// Return whether Studio should keep running. Only an explicit, complete
    /// left-button gesture on the discard control closes a dirty session.
    pub(super) fn confirm_close_event(&mut self, event: HostEvent) -> bool {
        use HostEvent as E;
        use Prompt::*;
        if self.close_prompt == Hidden {
            if !self.remember_close_names() {
                return false;
            }
            self.close_prompt = Opening;
            return true;
        }
        if self.close_prompt == Opening {
            return true;
        }
        self.close_prompt = match event {
            E::TextEnter | E::TextEscape => Hidden,
            E::ViewportPointerDown {
                x,
                y,
                right_button: false,
                ..
            } if KEEP.contains(x, y) => Keeping,
            E::ViewportPointerDown {
                x,
                y,
                right_button: false,
                ..
            } if DISCARD.contains(x, y) => Discarding,
            E::ViewportPointerDrag {
                x,
                y,
                right_button: false,
                ..
            } if self.close_prompt == Keeping && KEEP.contains(x, y) => Keeping,
            E::ViewportPointerDrag {
                x,
                y,
                right_button: false,
                ..
            } if self.close_prompt == Discarding && DISCARD.contains(x, y) => Discarding,
            E::ViewportPointerUp if self.close_prompt == Keeping => Hidden,
            E::ViewportPointerUp if self.close_prompt == Discarding => return false,
            E::PointerCancel
            | E::Close
            | E::ViewportPointerDown { .. }
            | E::ViewportPointerDrag { .. } => Visible,
            _ => self.close_prompt,
        };
        true
    }

    pub(super) fn draw_close_prompt(&mut self) -> u64 {
        if self.close_prompt == Prompt::Opening {
            self.close_prompt = Prompt::Visible;
        }
        let names = self.close_names();
        let fb = &mut self.framebuffer;
        let ink = rgb(237, 242, 250);
        let muted = rgb(173, 195, 221);
        let accent = rgb(255, 188, 63);
        fb.fill_rect(0, 0, 1280, 720, rgb(13, 19, 30));
        fb.fill_rounded_rect(348, 206, 584, 298, 12, rgb(25, 34, 49));
        fb.draw_text(388, 241, 1, "B R O A D S W O R D    /    E X I T", accent);
        fb.draw_text(388, 275, 2, "Unsaved changes", ink);
        // Wrap the list so every unsaved document stays inside the panel.
        let mut lines = vec![String::new()];
        for name in names {
            let line = lines.last_mut().expect("one line");
            let next = if line.is_empty() {
                name.to_string()
            } else {
                format!("{line}  /  {name}")
            };
            if !line.is_empty() && fb.measure_text_w(&next, 1) > 500 {
                lines.push(name.to_string());
            } else {
                *line = next;
            }
        }
        let top = 326 - 7 * lines.len().min(3) as i32;
        for (i, line) in lines.iter().take(3).enumerate() {
            fb.draw_text(388, top + 14 * i as i32, 1, line, muted);
        }
        fb.draw_text(
            388,
            357,
            1,
            "Keep editing to save your work before closing Studio.",
            ink,
        );
        draw_button(fb, KEEP, "KEEP EDITING  [ENTER]", accent, true);
        draw_button(
            fb,
            DISCARD,
            "DISCARD AND EXIT",
            rgb(255, 135, 114),
            self.close_prompt == Prompt::Discarding,
        );
        fb.fnv1a_hash()
    }
}
