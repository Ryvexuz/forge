//! Keeps the place of the keyboard after a click.
//!
//! In egui a click takes the keyboard away from what had it, and the next Tab
//! starts at the top of the window. Here Tab goes on from the control that was
//! clicked or had the keyboard last, forwards and backwards. The clicked control
//! itself does not take the keyboard, so Space and Enter still belong to the
//! application after a click on a toolbar.
//!
//! When a dialog closes, the keyboard goes back to what had it before.
//!
//! Typing ends before a button that goes down somewhere else counts. It can
//! choose something else, and the field would then give its text to that.

use egui::{
    Context, Event, Id, Key, LayerId, Modifiers, Order, Plugin, PointerButton, Pos2, RawInput, Ui,
    ViewportIdMap,
};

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

/// Takes the keyboard from a text field when a button goes down elsewhere.
///
/// The press itself waits for the next pass. Lists choose on the press, and the
/// field has to give its text to what was chosen before.
#[derive(Default)]
struct FinishTyping {
    held: ViewportIdMap<Held>,
}

enum Held {
    /// The press that ends the typing, and what came with it.
    Press(Vec<Event>),
    /// What came one pass later. The press has a pass of its own, because egui
    /// looks for what is under the mouse at the end of all moves.
    Rest(Vec<Event>),
}

impl Plugin for FinishTyping {
    fn debug_name(&self) -> &'static str {
        "finish typing"
    }

    fn input_hook(&mut self, ctx: &Context, input: &mut RawInput) {
        let window = input.viewport_id;
        match self.held.remove(&window) {
            Some(Held::Press(events)) => {
                let rest = std::mem::replace(&mut input.events, events);
                if !rest.is_empty() {
                    self.held.insert(window, Held::Rest(rest));
                }
                return;
            }
            Some(Held::Rest(mut events)) => {
                events.append(&mut input.events);
                input.events = events;
            }
            None => {}
        }
        let press = (input.events.iter())
            .position(|event| pressed_at(event).is_some_and(|pos| leaves_text(ctx, pos)));
        if let Some(press) = press {
            let later = input.events.split_off(press);
            self.held.insert(window, Held::Press(later));
        }
    }

    fn on_begin_pass(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx();
        let Some(held) = self.held.get(&ctx.viewport_id()) else {
            return;
        };
        if matches!(held, Held::Press(_)) {
            ctx.memory_mut(|memory| memory.stop_text_input());
        }
        ctx.request_repaint();
    }
}

/// The buttons that choose things.
fn pressed_at(event: &Event) -> Option<Pos2> {
    match event {
        Event::PointerButton {
            pos,
            button: PointerButton::Primary | PointerButton::Secondary,
            pressed: true,
            ..
        } => Some(*pos),
        _ => None,
    }
}

/// Whether a press there is outside the text field that has the keyboard, and
/// not in something that field opened, such as its list of suggestions.
fn leaves_text(ctx: &Context, pos: Pos2) -> bool {
    if !ctx.text_edit_focused() {
        return false;
    }
    let Some(field) = ctx
        .memory(|memory| memory.focused())
        .and_then(|id| ctx.read_response(id))
    else {
        return false;
    };
    let layer = ctx.layer_id_at(pos).unwrap_or_else(LayerId::background);
    if layer == field.layer_id {
        return !field.interact_rect.contains(pos);
    }
    layer.order <= field.layer_id.order || layer.order < Order::Foreground
}

pub(crate) fn install(ctx: &Context) {
    ctx.add_plugin(FinishTyping::default());
    ctx.add_plugin(KeepPlace::default());
}
