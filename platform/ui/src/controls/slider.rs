//! A slider for values with a clear range.

use egui::accesskit::{Action, Role};
use egui::{CursorIcon, Key, Modifiers, Rect, Sense, Ui, WidgetInfo, pos2, vec2};

use super::number::NumberSpec;
use super::{Edit, Outcome, focus_ring, keep_keys, load, store, take_key};
use crate::theme::{Palette, size};

#[derive(Clone, Default)]
struct State {
    /// The value from before a drag.
    start: Option<f64>,
    stepping: bool,
}

/// Shows a slider over the whole range of `spec`, which has to be finite.
///
/// Arrow keys move by a hundredth of the range, Page Up and Down by a tenth,
/// Home and End to the ends. Shift is ten times finer.
pub fn slider(ui: &mut Ui, name: &str, value: &mut f64, spec: &NumberSpec, width: f32) -> Outcome {
    debug_assert!(
        spec.min.is_finite() && spec.max.is_finite() && spec.min < spec.max,
        "a slider needs a finite range"
    );
    let p = Palette::of(ui);
    let enabled = ui.is_enabled();
    let (rect, response) =
        ui.allocate_exact_size(vec2(width, size::CONTROL), Sense::click_and_drag());
    let id = response.id;
    let mut state: State = load(ui, id);
    let mut edit = Edit::NONE;
    let range = spec.max - spec.min;
    let rail = Rect::from_min_max(
        pos2(rect.left() + 8.0, rect.center().y - 2.0),
        pos2(rect.right() - 8.0, rect.center().y + 2.0),
    );

    let change = |value: &mut f64, new: f64, edit: &mut Edit| {
        let new = new.clamp(spec.min, spec.max);
        edit.live |= new != *value;
        *value = new;
    };
    if enabled {
        if response.is_pointer_button_down_on()
            && (state.start.is_some() || ui.input(|input| input.pointer.primary_pressed()))
        {
            if state.start.is_none() {
                state.start = Some(*value);
                edit.began = true;
                response.request_focus();
            }
            if let Some(pointer) = response.interact_pointer_pos() {
                let t = f64::from((pointer.x - rail.left()) / rail.width());
                change(value, spec.min + t * range, &mut edit);
            }
        }
        if let Some(start) = state.start {
            if take_key(ui.ctx(), Modifiers::NONE, Key::Escape) > 0 {
                change(value, start, &mut edit);
                edit = Edit {
                    cancelled: true,
                    ..Edit::NONE
                };
                state.start = None;
                ui.stop_dragging();
            } else if !ui.input(|input| input.pointer.primary_down()) {
                state.start = None;
                edit.committed = true;
            }
        }
        let mut steps = 0.0;
        if response.has_focus() {
            keep_keys(ui, id, true, true, state.start.is_some());
            for (modifiers, factor) in [(Modifiers::NONE, 1.0), (Modifiers::SHIFT, 0.1)] {
                for (key, amount) in [
                    (Key::ArrowRight, 1.0),
                    (Key::ArrowUp, 1.0),
                    (Key::ArrowLeft, -1.0),
                    (Key::ArrowDown, -1.0),
                    (Key::PageUp, 10.0),
                    (Key::PageDown, -10.0),
                    (Key::Home, -1e6),
                    (Key::End, 1e6),
                ] {
                    steps += take_key(ui.ctx(), modifiers, key) as f64 * amount * factor;
                }
            }
        }
        steps += ui.input(|input| {
            input.num_accesskit_action_requests(id, Action::Increment) as f64
                - input.num_accesskit_action_requests(id, Action::Decrement) as f64
        });
        if steps != 0.0 {
            edit.began |= !state.stepping;
            state.stepping = true;
            let new = *value + steps * range / 100.0;
            change(value, new, &mut edit);
        }
        if state.stepping
            && !ui.input(|input| {
                [
                    Key::ArrowRight,
                    Key::ArrowUp,
                    Key::ArrowLeft,
                    Key::ArrowDown,
                    Key::PageUp,
                    Key::PageDown,
                ]
                .iter()
                .any(|&key| input.key_down(key))
            })
        {
            state.stepping = false;
            edit.committed = true;
        }
    }
    store(ui, id, state);

    let shown = *value / spec.unit.scale;
    response.widget_info(|| WidgetInfo::slider(enabled, shown, name));
    ui.ctx().accesskit_node_builder(id, |node| {
        node.set_role(Role::Slider);
        node.set_min_numeric_value(spec.min / spec.unit.scale);
        node.set_max_numeric_value(spec.max / spec.unit.scale);
        node.set_numeric_value_step(range / 100.0 / spec.unit.scale);
        if enabled {
            node.add_action(Action::Increment);
            node.add_action(Action::Decrement);
        }
    });

    if ui.is_rect_visible(rect) {
        let t = ((*value - spec.min) / range).clamp(0.0, 1.0) as f32;
        let x = rail.left() + t * rail.width();
        let (fill, knob) = match (enabled, response.hovered() || response.has_focus()) {
            (false, _) => (p.border, p.text_disabled),
            (true, true) => (p.accent, p.text),
            (true, false) => (p.accent, p.text_weak),
        };
        let painter = ui.painter();
        painter.rect_filled(rail, 2.0, if enabled { p.button } else { p.border });
        painter.rect_filled(rail.with_max_x(x), 2.0, fill);
        painter.circle_filled(pos2(x, rect.center().y), 6.0, knob);
        if response.has_focus() {
            focus_ring(ui, rect);
        }
    }
    let response = response.on_hover_cursor(CursorIcon::PointingHand);
    Outcome { response, edit }
}
