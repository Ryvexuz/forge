//! Keeps the place of the keyboard after a click.
//!
//! In egui a click takes the keyboard away from what had it, and the next Tab
//! starts at the top of the window. Here Tab goes on from the control that was
//! clicked or had the keyboard last, forwards and backwards. The clicked control
//! itself does not take the keyboard, so Space and Enter still belong to the
//! application after a click on a toolbar.
//!
//! When a dialog closes, the keyboard goes back to what had it before.

use egui::{Context, Event, Id, Key, Modifiers, Plugin, Ui, ViewportIdMap};

/// More than one, because the last control can be gone, such as a menu entry.
const REMEMBERED: usize = 8;

struct Place {
    id: Id,
    /// The controls in front of it, the closest one first. They stand in for a
    /// control that goes away when it is clicked, such as one that resets a
    /// value.
    before: Vec<Id>,
}

#[derive(Default)]
struct KeepPlace {
    /// Per window, the latest place last.
    places: ViewportIdMap<Vec<Place>>,
    behind: ViewportIdMap<Behind>,
}

#[derive(Default)]
struct Behind {
    /// What had the keyboard last while no dialog was open.
    id: Option<Id>,
    dialog: bool,
}

impl Plugin for KeepPlace {
    fn debug_name(&self) -> &'static str {
        "keyboard place"
    }

    fn on_begin_pass(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx();
        self.leave_dialogs(ctx);
        let moves = ctx.input(|input| {
            input.events.iter().any(|event| {
                matches!(
                    event,
                    Event::Key { key: Key::Tab, pressed: true, modifiers, .. }
                        if !modifiers.any() || modifiers.matches_exact(Modifiers::SHIFT)
                )
            })
        });
        if !moves || ctx.memory(|memory| memory.focused().is_some()) {
            return;
        }
        let places = self.places.get(&ctx.viewport_id());
        let place = places
            .into_iter()
            .flatten()
            .rev()
            .flat_map(|place| std::iter::once(&place.id).chain(&place.before))
            .copied()
            .find(|&id| takes_keyboard(ctx, id));
        // egui moves on from what has the keyboard when it meets it.
        if let Some(id) = place {
            ctx.memory_mut(|memory| memory.request_focus(id));
        }
    }

    fn on_end_pass(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx();
        let used = ctx.interaction_snapshot(|now| now.clicked.or(now.drag_started));
        let focused = ctx.memory(|memory| memory.focused());
        // A click can hand the keyboard on, for example to a field that opens.
        for id in used.into_iter().chain(focused) {
            if self.last(ctx) != Some(id) && takes_keyboard(ctx, id) {
                let places = self.places.entry(ctx.viewport_id()).or_default();
                places.retain(|known| known.id != id);
                if places.len() == REMEMBERED {
                    places.remove(0);
                }
                places.push(Place {
                    id,
                    before: in_front_of(ctx, id),
                });
            }
        }
        if self.behind.len() > 1 {
            ctx.input(|input| {
                let open = &input.raw.viewports;
                self.places.retain(|id, _| open.contains_key(id));
                self.behind.retain(|id, _| open.contains_key(id));
            });
        }
    }
}

impl KeepPlace {
    /// Give the keyboard back after the last dialog of a window.
    fn leave_dialogs(&mut self, ctx: &Context) {
        let (dialog, focused) =
            ctx.memory(|memory| (memory.top_modal_layer().is_some(), memory.focused()));
        let behind = self.behind.entry(ctx.viewport_id()).or_default();
        if dialog {
            behind.dialog = true;
            return;
        }
        let closed = std::mem::take(&mut behind.dialog);
        if closed && focused.is_none() {
            if let Some(id) = behind.id.filter(|&id| takes_keyboard(ctx, id)) {
                ctx.memory_mut(|memory| memory.request_focus(id));
            }
        } else {
            behind.id = focused;
        }
    }

    fn last(&self, ctx: &Context) -> Option<Id> {
        Some(self.places.get(&ctx.viewport_id())?.last()?.id)
    }
}

/// The controls Tab would have met before this one.
fn in_front_of(ctx: &Context, id: Id) -> Vec<Id> {
    ctx.viewport(|viewport| {
        [&viewport.this_pass.widgets, &viewport.prev_pass.widgets]
            .into_iter()
            .find_map(|widgets| {
                let (layer, _) = widgets.order(id)?;
                let mut before: Vec<Id> = widgets
                    .get_layer(layer)
                    .take_while(|widget| widget.id != id)
                    .filter(|widget| widget.enabled && widget.sense.is_focusable())
                    .map(|widget| widget.id)
                    .collect();
                before.reverse();
                before.truncate(REMEMBERED);
                Some(before)
            })
            .unwrap_or_default()
    })
}

/// Whether a control is there, switched on, and not behind a dialog.
fn takes_keyboard(ctx: &Context, id: Id) -> bool {
    ctx.read_response(id).is_some_and(|response| {
        response.enabled()
            && response.sense.is_focusable()
            && ctx.memory(|memory| memory.allows_interaction(response.layer_id))
    })
}

pub(crate) fn install(ctx: &Context) {
    ctx.add_plugin(KeepPlace::default());
}
