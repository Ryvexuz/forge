//! Menus, lists and other popups that somebody opens show in the frame that opens them.
//!
//! egui has to know how large a popup is before it can place it, so in its first frame it only
//! measures it, and the person sees it one frame later. This asks for that frame once more, right
//! away and without input, so that the measured popup is in the same picture. It costs one more
//! run of the interface when a popup opens, and nothing otherwise. A tip comes by itself after the
//! pointer has rested for a while, so for a tip one frame more is not worth that.

use egui::{Order, Plugin, Ui};

use crate::input::put_window_events;

pub(crate) struct AtOnce;

impl Plugin for AtOnce {
    fn debug_name(&self) -> &'static str {
        "popups at once"
    }

    fn on_begin_pass(&mut self, ui: &mut Ui) {
        // egui keeps its own input for the first run of a frame. A game must not get a key or a
        // movement of the mouse twice either.
        if ui.ctx().current_pass_index() > 0 {
            put_window_events(ui.ctx(), ui.ctx().viewport_id(), Vec::new());
        }
    }

    fn on_end_pass(&mut self, ui: &mut Ui) {
        let new = ui.memory(|memory| {
            let areas = memory.areas();
            // These are the ones of this frame and of the last one.
            let mut layers = areas.visible_layer_ids().into_iter();
            layers.any(|layer| layer.order != Order::Tooltip && !areas.visible_last_frame(&layer))
        });
        if new {
            ui.ctx().request_discard("a popup was only measured");
        }
    }
}
