//! Number fields: drag, type, calculate, step.
//!
//! - Drag sideways to change. Shift is ten times finer, Ctrl ten times coarser.
//! - Click, press Enter or start typing to enter a value or a small sum.
//!   `+=5` adds to every selected object, see [`crate::units`].
//! - On Linux the middle mouse button puts in the text that is selected.
//! - Up and Down change by one step. Backspace goes back to the default.
//!
//! A field edits one value or the same property of many objects. When they
//! differ it says so, and a drag moves them all by the same amount.

use egui::accesskit::{Action, ActionData, Role};
use egui::text_edit::TextEditState;
use egui::{
    Color32, CursorIcon, Event, Id, Key, Modifiers, PointerButton, Response, Sense, Stroke,
    StrokeKind, TextEdit, Ui, WidgetInfo, vec2,
};

use super::text::{caret_to_end, select_all};
use super::{Edit, Outcome, elided, focus_ring, keep_keys, load, store, take_key, text_at};
use crate::input::middle_click_paste;
use crate::theme::{Palette, RADIUS, body, size};
use crate::units::{Unit, format, parse};

/// How a number behaves: its limits, step, decimals and unit. All values are in
/// stored units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NumberSpec {
    pub min: f64,
    pub max: f64,
    /// Change per point dragged, and ten times that per arrow key.
    pub speed: f64,
    /// Always shown, even when zero.
    pub min_decimals: usize,
    pub max_decimals: usize,
    pub unit: Unit,
}

impl Default for NumberSpec {
    fn default() -> Self {
        Self {
            min: f64::NEG_INFINITY,
            max: f64::INFINITY,
            speed: 0.01,
            min_decimals: 0,
            max_decimals: 3,
            unit: Unit::NONE,
        }
    }
}

impl NumberSpec {
    pub const fn range(mut self, min: f64, max: f64) -> Self {
        self.min = min;
        self.max = max;
        self
    }

    pub const fn speed(mut self, speed: f64) -> Self {
        self.speed = speed;
        self
    }

    pub const fn decimals(mut self, min: usize, max: usize) -> Self {
        self.min_decimals = min;
        self.max_decimals = max;
        self
    }

    /// Also sets the speed to a hundredth of the shown unit.
    pub fn unit(mut self, unit: Unit) -> Self {
        self.speed *= unit.scale / self.unit.scale;
        self.unit = unit;
        self
    }

    /// A whole number, such as a count.
    pub fn whole() -> Self {
        Self::default().speed(0.1).decimals(0, 0)
    }

    /// From 0 to 1, shown as a percentage.
    pub fn percent() -> Self {
        Self::default()
            .range(0.0, 1.0)
            .speed(0.005)
            .decimals(0, 1)
            .with_unit(Unit::PERCENT)
    }

    /// Degrees shown, radians stored.
    pub fn angle() -> Self {
        Self::default()
            .speed(0.5 * Unit::ANGLE.scale)
            .decimals(0, 2)
            .with_unit(Unit::ANGLE)
    }

    pub fn length() -> Self {
        Self::default().with_unit(Unit::LENGTH)
    }

    const fn with_unit(mut self, unit: Unit) -> Self {
        self.unit = unit;
        self
    }

    pub fn text(&self, value: f64) -> String {
        format(value, &self.unit, self.min_decimals, self.max_decimals)
    }

    /// Rounds to the last decimal shown and keeps to the limits.
    fn tidy(&self, value: f64) -> f64 {
        let shown = value / self.unit.scale;
        let factor = 10_f64.powi(self.max_decimals as i32);
        let rounded = (shown * factor).round() / factor;
        // Far from zero there is nothing left to round.
        let rounded = if rounded.is_finite() { rounded } else { shown };
        self.clamp(rounded * self.unit.scale)
    }

    fn clamp(&self, value: f64) -> f64 {
        value.max(self.min).min(self.max)
    }
}

#[derive(Clone, Default)]
struct State {
    /// Text being typed, and what is wrong with it.
    typing: Option<String>,
    problem: Option<String>,
    /// Values from before a drag, and how far it has gone.
    drag: Option<(Vec<f64>, f64)>,
    /// An arrow key is held down.
    stepping: bool,
}

/// A number field. Show it with [`NumberField::show`].
#[must_use = "show it with .show(ui, values)"]
pub struct NumberField<'a> {
    name: &'a str,
    spec: NumberSpec,
    default: Option<f64>,
    width: Option<f32>,
    /// A letter and colour in front, for the parts of a vector.
    axis: Option<(&'a str, Color32)>,
    id: Option<Id>,
}

impl<'a> NumberField<'a> {
    pub fn new(name: &'a str, spec: NumberSpec) -> Self {
        Self {
            name,
            spec,
            default: None,
            width: None,
            axis: None,
            id: None,
        }
    }

    /// The value Backspace goes back to.
    pub fn default_value(mut self, default: Option<f64>) -> Self {
        self.default = default;
        self
    }

    pub fn width(mut self, width: f32) -> Self {
        self.width = Some(width);
        self
    }

    pub fn axis(mut self, letter: &'a str, color: Color32) -> Self {
        self.axis = Some((letter, color));
        self
    }

    pub fn id(mut self, id: Id) -> Self {
        self.id = Some(id);
        self
    }

    /// Shows the field for one or more values.
    pub fn show(self, ui: &mut Ui, values: &mut [f64]) -> Outcome {
        let id = self.id.unwrap_or_else(|| ui.next_auto_id());
        let width = self.width.unwrap_or_else(|| ui.available_width());
        let mut state: State = load(ui, id);
        // Someone else took the focus, or the field was switched off.
        if state.typing.is_some() && !ui.is_enabled() {
            state = State::default();
        }
        let outcome = if state.typing.is_some() {
            self.show_typing(ui, id, width, &mut state, values)
        } else {
            self.show_value(ui, id, width, &mut state, values)
        };
        self.describe(ui, id, &state, values);
        store(ui, id, state);
        outcome
    }

    fn show_value(
        &self,
        ui: &mut Ui,
        id: Id,
        width: f32,
        state: &mut State,
        values: &mut [f64],
    ) -> Outcome {
        let (_, rect) = ui.allocate_space(vec2(width, size::CONTROL));
        let response = ui.interact(rect, id, Sense::click_and_drag());
        let mut edit = Edit::NONE;
        if !values.is_empty() && ui.is_enabled() {
            edit |= self.drag(ui, &response, state, values);
            edit |= self.assistive(ui, id, values);
            if response.has_focus() {
                edit |= self.keys(ui, id, state, values);
            } else if state.stepping {
                state.stepping = false;
                edit.committed = true;
            }
            if response.contains_pointer()
                && ui.input(|input| input.pointer.button_pressed(PointerButton::Middle))
                && let Some(text) = middle_click_paste(ui.ctx())
                && let Ok(entry) = parse(&text, &self.spec.unit)
            {
                edit |= set_all(values, |value| self.spec.clamp(entry.apply(value)));
            }
            if response.clicked() && state.typing.is_none() {
                self.start_typing(ui, id, state, values, None);
            }
        }
        self.paint(ui, rect, &response, values, state.drag.is_some());
        let response = if ui.is_enabled() {
            response.on_hover_and_drag_cursor(CursorIcon::ResizeHorizontal)
        } else {
            response
        };
        Outcome { response, edit }
    }

    fn drag(&self, ui: &Ui, response: &Response, state: &mut State, values: &mut [f64]) -> Edit {
        let mut edit = Edit::NONE;
        if response.drag_started_by(egui::PointerButton::Primary) {
            response.request_focus();
            state.drag = Some((values.to_vec(), 0.0));
            edit.began = true;
        }
        let Some((start, moved)) = &mut state.drag else {
            return edit;
        };
        if start.len() != values.len() {
            // The selection changed under the drag.
            state.drag = None;
            edit.cancelled = true;
            return edit;
        }
        if take_key(ui.ctx(), Modifiers::NONE, Key::Escape) > 0 {
            values.copy_from_slice(start);
            state.drag = None;
            ui.stop_dragging();
            edit.cancelled = true;
            return edit;
        }
        // The first move already covers the distance egui waited for.
        let delta = if edit.began {
            response.total_drag_delta().unwrap_or_default().x
        } else {
            response.drag_delta().x
        };
        if delta != 0.0 {
            let factor = ui.input(|input| pace(input.modifiers));
            *moved += f64::from(delta) * self.spec.speed * factor;
            for (value, start) in values.iter_mut().zip(start.iter()) {
                let new = self.spec.tidy(start + *moved);
                edit.live |= new != *value;
                *value = new;
            }
        }
        if response.drag_stopped() || !(response.dragged() || edit.began) {
            state.drag = None;
            edit.committed = true;
        }
        edit
    }

    fn keys(&self, ui: &Ui, id: Id, state: &mut State, values: &mut [f64]) -> Edit {
        keep_keys(ui, id, false, true, state.drag.is_some());
        let ctx = ui.ctx();
        let mut edit = Edit::NONE;

        let mut steps = 0.0;
        for modifiers in [Modifiers::NONE, Modifiers::SHIFT, Modifiers::COMMAND] {
            let presses = take_key(ctx, modifiers, Key::ArrowUp) as f64
                - take_key(ctx, modifiers, Key::ArrowDown) as f64;
            steps += presses * pace(modifiers);
        }
        if steps != 0.0 {
            edit.began = !state.stepping;
            state.stepping = true;
            for value in values.iter_mut() {
                let new = self.spec.tidy(*value + steps * 10.0 * self.spec.speed);
                edit.live |= new != *value;
                *value = new;
            }
        }
        // Holding the key is one change, however far it goes.
        if state.stepping
            && !ui.input(|input| input.key_down(Key::ArrowUp) || input.key_down(Key::ArrowDown))
        {
            state.stepping = false;
            edit.committed = true;
        }

        if let Some(default) = self.default
            && take_key(ctx, Modifiers::NONE, Key::Backspace)
                + take_key(ctx, Modifiers::NONE, Key::Delete)
                > 0
        {
            edit |= set_all(values, |_| default);
        }

        let events = ui.input(|input| input.events.clone());
        for event in &events {
            match event {
                Event::Copy => ctx.copy_text(self.spec.text(values[0])),
                Event::Paste(text) => {
                    if let Ok(entry) = parse(text, &self.spec.unit) {
                        edit |= set_all(values, |value| self.spec.clamp(entry.apply(value)));
                    }
                }
                Event::Text(text)
                    if text.starts_with(|c: char| {
                        c.is_ascii_digit() || matches!(c, '-' | '+' | '.' | ',' | '(' | '*' | '/')
                    }) =>
                {
                    let first = text.clone();
                    ui.input_mut(|input| {
                        input
                            .events
                            .retain(|e| !matches!(e, Event::Text(t) if *t == first));
                    });
                    self.start_typing(ui, id, state, values, Some(first));
                    return edit;
                }
                _ => {}
            }
        }
        if take_key(ctx, Modifiers::NONE, Key::Enter) + take_key(ctx, Modifiers::NONE, Key::F2) > 0
        {
            self.start_typing(ui, id, state, values, None);
        }
        edit
    }

    /// What screen readers can ask for.
    fn assistive(&self, ui: &Ui, id: Id, values: &mut [f64]) -> Edit {
        let (steps, exact) = ui.input(|input| {
            let steps = input.num_accesskit_action_requests(id, Action::Increment) as f64
                - input.num_accesskit_action_requests(id, Action::Decrement) as f64;
            let exact = input
                .accesskit_action_requests(id, Action::SetValue)
                .filter_map(|request| match &request.data {
                    Some(ActionData::NumericValue(value)) => Some(value * self.spec.unit.scale),
                    Some(ActionData::Value(text)) => match parse(text, &self.spec.unit) {
                        Ok(crate::units::Entry::Set(value)) => Some(value),
                        _ => None,
                    },
                    _ => None,
                })
                .last();
            (steps, exact)
        });
        let mut edit = Edit::NONE;
        if steps != 0.0 {
            edit |= set_all(values, |value| {
                self.spec.tidy(value + steps * 10.0 * self.spec.speed)
            });
        }
        if let Some(exact) = exact {
            edit |= set_all(values, |_| self.spec.clamp(exact));
        }
        edit
    }

    fn start_typing(
        &self,
        ui: &Ui,
        id: Id,
        state: &mut State,
        values: &[f64],
        first: Option<String>,
    ) {
        let replaces = first.is_some();
        let text = first.unwrap_or_else(|| {
            if same(values) {
                self.spec.text(values[0])
            } else {
                String::new()
            }
        });
        if replaces {
            caret_to_end(ui, id, &text);
        } else {
            select_all(ui, id, &text);
        }
        state.typing = Some(text);
        state.problem = None;
        state.drag = None;
        ui.memory_mut(|memory| memory.request_focus(id));
        ui.request_repaint();
    }

    fn show_typing(
        &self,
        ui: &mut Ui,
        id: Id,
        width: f32,
        state: &mut State,
        values: &mut [f64],
    ) -> Outcome {
        let p = Palette::of(ui);
        let mut text = state.typing.take().unwrap_or_default();
        let row = ui.fonts_mut(|fonts| fonts.row_height(&body()));
        let vertical = ((size::CONTROL - row) / 2.0).floor() as i8;
        let response = ui.add(
            TextEdit::singleline(&mut text)
                .id(id)
                .font(body())
                .text_color(p.text)
                .hint_text(egui::RichText::new("Mixed").color(p.text_weak))
                .desired_width(width - 12.0)
                .min_size(vec2(0.0, size::CONTROL))
                .frame(
                    egui::Frame::new()
                        .fill(p.field)
                        .corner_radius(RADIUS)
                        .inner_margin(egui::Margin::symmetric(6, vertical)),
                ),
        );
        let mut edit = Edit::NONE;
        let entered = ui.input(|input| input.key_pressed(Key::Enter));
        let escaped = ui.input(|input| input.key_pressed(Key::Escape));
        if response.changed() {
            state.problem = None;
        }
        if response.lost_focus() {
            let parsed = parse(&text, &self.spec.unit);
            match parsed {
                _ if escaped => {}
                Ok(entry) => {
                    edit = set_all(values, |value| self.spec.clamp(entry.apply(value)));
                }
                // An empty field was left as it was.
                Err(crate::units::ExpressionError::Empty) => {}
                Err(problem) if entered => {
                    // Stay, so the mistake can be put right.
                    state.problem = Some(problem.to_string());
                    state.typing = Some(text);
                    ui.memory_mut(|memory| memory.request_focus(id));
                }
                Err(_) => {}
            }
            if (entered || escaped) && state.typing.is_none() {
                // Stay on the field, ready for the next key.
                ui.memory_mut(|memory| memory.request_focus(id));
                take_key(ui.ctx(), Modifiers::NONE, Key::Enter);
            }
        } else {
            state.typing = Some(text);
        }
        if state.typing.is_none() {
            // egui takes a control with this state for a text field. Then the
            // field would keep Ctrl+Z and Delete to itself from now on.
            ui.data_mut(|data| data.remove::<TextEditState>(id));
        }

        if state.problem.is_some() {
            ui.painter().rect_stroke(
                response.rect,
                RADIUS,
                Stroke::new(1.5, p.error),
                StrokeKind::Inside,
            );
        } else {
            focus_ring(ui, response.rect);
        }
        if let Some(problem) = &state.problem {
            response.show_tooltip_text(egui::RichText::new(problem).color(p.error));
        }
        Outcome { response, edit }
    }

    fn describe(&self, ui: &Ui, id: Id, state: &State, values: &[f64]) {
        let enabled = ui.is_enabled();
        if state.typing.is_none() {
            let Some(response) = ui.ctx().read_response(id) else {
                return;
            };
            response.widget_info(|| WidgetInfo::labeled(Role::SpinButton, enabled, self.name));
        }
        ui.ctx().accesskit_node_builder(id, |node| {
            node.set_label(self.name);
            if let Some(problem) = &state.problem {
                node.set_invalid(egui::accesskit::Invalid::True);
                node.set_description(problem.as_str());
            }
            if state.typing.is_some() {
                return;
            }
            if same(values) {
                let scale = self.spec.unit.scale;
                node.set_numeric_value(values[0] / scale);
                node.set_value(with_unit(&self.spec, values[0]));
                if self.spec.min.is_finite() {
                    node.set_min_numeric_value(self.spec.min / scale);
                }
                if self.spec.max.is_finite() {
                    node.set_max_numeric_value(self.spec.max / scale);
                }
                node.set_numeric_value_step(10.0 * self.spec.speed / scale);
            } else {
                node.set_value("Mixed values");
            }
            if enabled {
                node.add_action(Action::SetValue);
                node.add_action(Action::Increment);
                node.add_action(Action::Decrement);
            }
        });
    }

    fn paint(
        &self,
        ui: &Ui,
        rect: egui::Rect,
        response: &Response,
        values: &[f64],
        dragging: bool,
    ) {
        if !ui.is_rect_visible(rect) {
            return;
        }
        let p = Palette::of(ui);
        let enabled = ui.is_enabled();
        let hovered = enabled && (response.hovered() || dragging);
        let fill = if enabled { p.field } else { p.panel };
        let outline = if hovered { p.control_border } else { p.border };
        ui.painter().rect(
            rect,
            RADIUS,
            fill,
            Stroke::new(1.0, outline),
            StrokeKind::Inside,
        );
        let ink = if enabled { p.text } else { p.text_disabled };
        let weak = if enabled {
            p.text_weak
        } else {
            p.text_disabled
        };
        let text = same(values).then(|| self.spec.text(values[0]));
        let shown = text.as_deref().unwrap_or("Mixed");
        let ink = if text.is_some() { ink } else { weak };
        let number = elided(ui.painter(), shown, body(), ink, f32::INFINITY);
        let unit = Some(self.spec.unit.shown).filter(|unit| !unit.is_empty() && text.is_some());
        let unit = unit.map(|unit| {
            let gap = if matches!(unit, "°" | "%") { 1.0 } else { 3.0 };
            (elided(ui.painter(), unit, body(), weak, 40.0), gap)
        });
        let unit_wide = unit.as_ref().map_or(0.0, |(unit, gap)| unit.size().x + gap);
        let look = Fit::new(
            rect.width(),
            number.size().x,
            unit_wide,
            self.axis.is_some(),
        );

        let mut left = rect.left() + look.margin;
        if let Some((letter, color)) = self.axis.filter(|_| look.letter > 0.0) {
            let color = if enabled { color } else { p.text_disabled };
            let galley = elided(ui.painter(), letter, body(), color, 12.0);
            text_at(ui.painter(), left, rect.center().y, galley);
            left += look.letter;
        }
        let mut right = rect.right() - look.margin;
        if let Some((unit, gap)) = unit.filter(|_| look.unit) {
            right -= unit.size().x;
            text_at(ui.painter(), right, rect.center().y, unit);
            right -= gap;
        }
        if !values.is_empty() {
            let number = match number.size().x <= right - left {
                true => number,
                false => elided(ui.painter(), shown, body(), ink, right - left),
            };
            let left = right - number.size().x;
            text_at(ui.painter(), left, rect.center().y, number);
        }
        if response.has_focus() {
            focus_ring(ui, rect);
        }
    }
}

/// What a field has room for. The number matters most: in a narrow field the margins shrink and
/// the unit goes, then the letter of the axis, and only then is the number cut short.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Fit {
    margin: f32,
    /// How much room the letter gets.
    letter: f32,
    unit: bool,
}

impl Fit {
    fn new(width: f32, number: f32, unit: f32, axis: bool) -> Self {
        let choices = [
            (6.0, 14.0, true),
            (3.0, 11.0, true),
            (3.0, 11.0, false),
            (3.0, 0.0, false),
        ];
        let choices = choices.map(|(margin, letter, unit)| Self {
            margin,
            letter: if axis { letter } else { 0.0 },
            unit,
        });
        let fits = |fit: &Self| {
            let unit = if fit.unit { unit } else { 0.0 };
            2.0 * fit.margin + fit.letter + unit + number <= width
        };
        let last = choices[choices.len() - 1];
        choices.into_iter().find(fits).unwrap_or(last)
    }
}

fn with_unit(spec: &NumberSpec, value: f64) -> String {
    let text = spec.text(value);
    match spec.unit.shown {
        "" => text,
        unit @ ("°" | "%") => format!("{text}{unit}"),
        unit => format!("{text} {unit}"),
    }
}

fn pace(modifiers: Modifiers) -> f64 {
    if modifiers.shift {
        0.1
    } else if modifiers.command || modifiers.ctrl {
        10.0
    } else {
        1.0
    }
}

fn set_all(values: &mut [f64], new: impl Fn(f64) -> f64) -> Edit {
    let mut changed = false;
    for value in values {
        let next = new(*value);
        changed |= next != *value;
        *value = next;
    }
    Edit::instant_if(changed)
}

/// Whether all values are the same. False when there are none.
pub(crate) fn same<T: PartialEq>(values: &[T]) -> bool {
    values
        .split_first()
        .is_some_and(|(first, rest)| rest.iter().all(|value| value == first))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_narrow_field_gives_up_the_unit_before_the_letter_and_both_before_the_number() {
        let of = |width: f32| {
            let fit = Fit::new(width, 30.0, 12.0, true);
            (fit.margin, fit.letter > 0.0, fit.unit)
        };
        assert_eq!(of(100.0), (6.0, true, true));
        assert_eq!(of(68.0), (6.0, true, true), "just fits");
        assert_eq!(of(60.0), (3.0, true, true));
        assert_eq!(of(50.0), (3.0, true, false));
        assert_eq!(of(40.0), (3.0, false, false));
        assert_eq!(of(20.0), (3.0, false, false), "the number is cut short");
    }
}
