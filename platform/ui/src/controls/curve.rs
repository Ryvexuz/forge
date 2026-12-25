//! Curves for animation and response: keys with handles between them.
//!
//! | Pointer | |
//! |---|---|
//! | click, Shift or Ctrl and click | select a key, or add and remove it |
//! | drag in the empty area | select every key in a rectangle |
//! | drag a key or a handle | move it; Shift keeps to one direction |
//! | double click | add a key on the curve |
//! | wheel, Ctrl and wheel | scroll in time, zoom |
//! | drag with the middle button | move the view |
//!
//! | Key | |
//! |---|---|
//! | Left, Right | previous and next key; with Shift extend the selection |
//! | Alt+arrows | move the selected keys by a frame or a small step |
//! | Insert | add a key at the playhead |
//! | Delete | remove the selected keys |
//! | Ctrl+A | select all keys |
//! | T | change the shape: smooth, straight, steps, free |
//! | F | show the whole curve |

use std::collections::BTreeSet;

use egui::accesskit::Role;
use egui::epaint::PathShape;
use egui::{
    CursorIcon, Id, Key, Modifiers, PointerButton, Pos2, Rect, Response, Sense, Shape, Stroke,
    StrokeKind, Ui, UiBuilder, WidgetInfo, pos2, vec2,
};

use super::ruler::{TimeView, paint_playhead};
use super::{Edit, Outcome, describe, focus_ring, keep_keys, load, store, take_key, text_at};
use crate::theme::{Palette, RADIUS, small};

/// How the curve runs from one key to the next.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum CurveShape {
    /// Smooth, without going past the keys.
    #[default]
    Smooth,
    Linear,
    /// Stays until the next key.
    Step,
    /// As the handles say.
    Free,
}

impl CurveShape {
    pub fn name(self) -> &'static str {
        match self {
            Self::Smooth => "Smooth",
            Self::Linear => "Straight",
            Self::Step => "Steps",
            Self::Free => "Free",
        }
    }

    fn next(self) -> Self {
        match self {
            Self::Smooth => Self::Linear,
            Self::Linear => Self::Step,
            Self::Step => Self::Free,
            Self::Free => Self::Smooth,
        }
    }
}

/// A point the curve goes through.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CurveKey {
    /// In frames.
    pub time: f64,
    pub value: f64,
    /// How the curve goes on from here.
    pub shape: CurveShape,
    /// Where the curve comes from and goes to, as time and value from the key.
    /// Only free keys use them.
    pub before: [f64; 2],
    pub after: [f64; 2],
}

impl CurveKey {
    pub fn new(time: f64, value: f64) -> Self {
        Self {
            time,
            value,
            shape: CurveShape::Smooth,
            before: [-1.0, 0.0],
            after: [1.0, 0.0],
        }
    }

    pub fn shape(mut self, shape: CurveShape) -> Self {
        self.shape = shape;
        self
    }
}

/// Keys in order of time. Before the first and after the last one the value
/// stays.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Curve {
    keys: Vec<CurveKey>,
}

impl Curve {
    /// Puts keys in order. Of keys at the same time, the last one counts.
    pub fn new(keys: impl IntoIterator<Item = CurveKey>) -> Self {
        let mut curve = Self::default();
        for key in keys {
            curve.insert(key);
        }
        curve
    }

    pub fn keys(&self) -> &[CurveKey] {
        &self.keys
    }

    /// Adds a key, or replaces the one at the same time. Returns its place.
    pub fn insert(&mut self, key: CurveKey) -> usize {
        let at = self.keys.partition_point(|k| k.time < key.time);
        if self.keys.get(at).is_some_and(|k| k.time == key.time) {
            self.keys[at] = key;
        } else {
            self.keys.insert(at, key);
        }
        at
    }

    /// The slope of a smooth key. It is flat at peaks and never steep enough to
    /// swing past a neighbour (Fritsch and Carlson's condition).
    fn slope(&self, at: usize) -> f64 {
        let (Some(before), Some(after)) = (
            at.checked_sub(1).map(|i| self.keys[i]),
            self.keys.get(at + 1),
        ) else {
            return 0.0;
        };
        let key = self.keys[at];
        let left = (key.value - before.value) / (key.time - before.time);
        let right = (after.value - key.value) / (after.time - key.time);
        if left * right <= 0.0 {
            return 0.0;
        }
        let across = (after.value - before.value) / (after.time - before.time);
        across.signum() * across.abs().min(3.0 * left.abs()).min(3.0 * right.abs())
    }

    /// The handles of a key as they act, in time and value from the key.
    pub fn handles(&self, at: usize) -> [[f64; 2]; 2] {
        let key = self.keys[at];
        let left = at
            .checked_sub(1)
            .map_or(3.0, |i| key.time - self.keys[i].time);
        let right = self.keys.get(at + 1).map_or(3.0, |k| k.time - key.time);
        if key.shape == CurveShape::Free {
            // Never further than the neighbour, or time would run back.
            let limit = |[time, value]: [f64; 2], most: f64| {
                let long = time.abs();
                if long > most {
                    [time * most / long, value * most / long]
                } else {
                    [time, value]
                }
            };
            return [limit(key.before, left), limit(key.after, right)];
        }
        let slope = self.slope(at);
        [
            [-left / 3.0, -left / 3.0 * slope],
            [right / 3.0, right / 3.0 * slope],
        ]
    }

    /// The four points of the piece after key `at`.
    fn piece(&self, at: usize) -> Option<[[f64; 2]; 4]> {
        let (a, b) = (*self.keys.get(at)?, *self.keys.get(at + 1)?);
        let start = [a.time, a.value];
        let end = [b.time, b.value];
        let third = |from: [f64; 2], to: [f64; 2]| {
            [
                from[0] + (to[0] - from[0]) / 3.0,
                from[1] + (to[1] - from[1]) / 3.0,
            ]
        };
        let add = |a: [f64; 2], b: [f64; 2]| [a[0] + b[0], a[1] + b[1]];
        // A straight key ends its piece straight, too.
        let leave = match a.shape {
            CurveShape::Linear => third(start, end),
            _ => add(start, self.handles(at)[1]),
        };
        let arrive = match (a.shape, b.shape) {
            (CurveShape::Linear, _) | (_, CurveShape::Linear) => third(end, start),
            _ => add(end, self.handles(at + 1)[0]),
        };
        Some([start, leave, arrive, end])
    }

    pub fn value_at(&self, time: f64) -> f64 {
        let next = self.keys.partition_point(|key| key.time <= time);
        let Some(at) = next.checked_sub(1) else {
            return self.keys.first().map_or(0.0, |key| key.value);
        };
        let key = self.keys[at];
        let Some(points) = self.piece(at).filter(|_| key.shape != CurveShape::Step) else {
            return key.value;
        };
        // Time only ever grows along a piece, so halving always finds it.
        let (mut low, mut high) = (0.0, 1.0);
        for _ in 0..50 {
            let middle = (low + high) / 2.0;
            if bezier(points, middle)[0] < time {
                low = middle;
            } else {
                high = middle;
            }
        }
        bezier(points, (low + high) / 2.0)[1]
    }

    /// The lowest and highest value of all keys and handles.
    fn bounds(&self) -> Option<(f64, f64)> {
        let mut values = (0..self.keys.len()).flat_map(|at| {
            let key = self.keys[at];
            let handles = self.handles(at).map(|handle| key.value + handle[1]);
            [key.value, handles[0], handles[1]]
        });
        let first = values.next()?;
        Some(values.fold((first, first), |(low, high), v| (low.min(v), high.max(v))))
    }
}

fn bezier(points: [[f64; 2]; 4], t: f64) -> [f64; 2] {
    let u = 1.0 - t;
    let weights = [u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t];
    let sum = |axis: usize| (0..4).map(|i| weights[i] * points[i][axis]).sum();
    [sum(0), sum(1)]
}

/// Which values show, and which keys are selected. Belongs to the application.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CurveState {
    /// The value in the middle, and points for a value of 1. Zero until the
    /// curve is first shown, which fits it into the view.
    pub middle: f64,
    pub zoom: f64,
    pub selected: BTreeSet<usize>,
    /// The key the keyboard is on.
    pub cursor: Option<usize>,
}

#[derive(Clone, Debug, Default)]
struct Dragging {
    what: Option<Grab>,
    from: Pos2,
    /// The curve and the selection when the drag began.
    curve: Curve,
    selected: BTreeSet<usize>,
    moved: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Grab {
    Keys(usize),
    /// Handle 0 lies before the key, 1 after it.
    Handle(usize, usize),
    Rectangle,
}

/// Shows one curve and lets people change it.
#[must_use = "show it with .show(ui, time, state, curve)"]
pub struct CurveEditor<'a> {
    name: &'a str,
    height: Option<f32>,
    playhead: Option<i64>,
    limits: (f64, f64),
}

const KEY_SIZE: f32 = 4.5;
const REACH: f32 = 8.0;

impl<'a> CurveEditor<'a> {
    pub fn new(name: &'a str) -> Self {
        Self {
            name,
            height: None,
            playhead: None,
            limits: (f64::NEG_INFINITY, f64::INFINITY),
        }
    }

    pub fn height(mut self, height: f32) -> Self {
        self.height = Some(height);
        self
    }

    pub fn playhead(mut self, frame: i64) -> Self {
        self.playhead = Some(frame);
        self
    }

    /// Keys stay between these values.
    pub fn limits(mut self, low: f64, high: f64) -> Self {
        self.limits = (low, high);
        self
    }

    pub fn show(
        self,
        ui: &mut Ui,
        time: &mut TimeView,
        state: &mut CurveState,
        curve: &mut Curve,
    ) -> Outcome {
        let id = ui.make_persistent_id(self.name);
        let height = self.height.unwrap_or_else(|| ui.available_height());
        let (_, rect) = ui.allocate_space(vec2(ui.available_width(), height));
        let count = curve.keys.len();
        state.selected.retain(|&key| key < count);
        state.cursor = state.cursor.filter(|&key| key < count);
        if state.zoom <= 0.0 {
            fit(rect, time, state, curve, false);
        }

        let mut edit = Edit::NONE;
        let focused = ui.memory(|memory| memory.has_focus(id));
        let mut dragging: Dragging = load(ui, id);
        if focused && ui.is_enabled() && dragging.what.is_none() {
            edit |= self.keyboard(ui, rect, time, state, curve);
        }
        let response = ui.interact(rect, id, Sense::click_and_drag());
        if focused {
            keep_keys(ui, id, true, true, dragging.what.is_some());
        }
        time.follow_wheel(ui, rect);
        if response.dragged_by(PointerButton::Middle) {
            let moved = response.drag_delta();
            time.start -= f64::from(moved.x) / time.zoom;
            state.middle += f64::from(moved.y) / state.zoom;
            ui.set_cursor_icon(CursorIcon::Grabbing);
        }
        edit |= self.pointer(ui, rect, &response, time, state, curve, &mut dragging);

        let enabled = ui.is_enabled();
        response.widget_info(|| WidgetInfo::labeled(Role::ListBox, enabled, self.name));
        ui.ctx()
            .accesskit_node_builder(id, |node| node.set_multiselectable());
        let map = Map {
            rect,
            time: *time,
            middle: state.middle,
            zoom: state.zoom,
        };
        self.paint(ui, id, &map, state, curve, &dragging, focused);
        store(ui, id, dragging);
        Outcome { response, edit }
    }

    fn clamp(&self, value: f64) -> f64 {
        value.clamp(self.limits.0, self.limits.1)
    }

    fn keyboard(
        &self,
        ui: &Ui,
        rect: Rect,
        time: &mut TimeView,
        state: &mut CurveState,
        curve: &mut Curve,
    ) -> Edit {
        let ctx = ui.ctx();
        let last = curve.keys.len().checked_sub(1);
        for modifiers in [Modifiers::NONE, Modifiers::SHIFT] {
            let step = take_key(ctx, modifiers, Key::ArrowRight) as i64
                - take_key(ctx, modifiers, Key::ArrowLeft) as i64;
            if let Some(last) = last
                && step != 0
            {
                let next = state
                    .cursor
                    .map_or(0, |at| (at as i64 + step).clamp(0, last as i64) as usize);
                if !modifiers.shift {
                    state.selected.clear();
                }
                state.selected.insert(next);
                state.cursor = Some(next);
                time.reveal(rect, curve.keys[next].time);
            }
        }
        if take_key(ctx, Modifiers::COMMAND, Key::A) > 0 {
            state.selected = (0..curve.keys.len()).collect();
        }
        if take_key(ctx, Modifiers::NONE, Key::F) > 0 {
            fit(rect, time, state, curve, true);
        }
        let before = curve.clone();
        let alt = |key| take_key(ctx, Modifiers::ALT, key) as f64;
        let (dx, dy) = (
            alt(Key::ArrowRight) - alt(Key::ArrowLeft),
            alt(Key::ArrowUp) - alt(Key::ArrowDown),
        );
        if dx != 0.0 || dy != 0.0 {
            // Four points on the screen, rounded to 1, 2 or 5.
            let small_step = round_step(4.0 / state.zoom);
            self.move_keys(&before, state, curve, dx, dy * small_step);
        }
        if take_key(ctx, Modifiers::NONE, Key::Insert) > 0 {
            let at = self
                .playhead
                .map_or_else(|| time.time_at(rect, rect.center().x).round(), |p| p as f64);
            self.add_key(state, curve, at, None);
        }
        if take_key(ctx, Modifiers::NONE, Key::Delete) > 0 {
            let mut at = 0;
            curve.keys.retain(|_| {
                at += 1;
                !state.selected.contains(&(at - 1))
            });
            state.selected.clear();
            state.cursor = None;
        }
        if take_key(ctx, Modifiers::NONE, Key::T) > 0
            && let Some(&first) = state.selected.first()
        {
            let shape = curve.keys[first].shape.next();
            for &at in &state.selected {
                if shape == CurveShape::Free {
                    // Starts out looking the same.
                    let [before, after] = curve.handles(at);
                    curve.keys[at].before = before;
                    curve.keys[at].after = after;
                }
            }
            for &at in &state.selected {
                curve.keys[at].shape = shape;
            }
        }
        Edit::instant_if(*curve != before)
    }

    fn add_key(&self, state: &mut CurveState, curve: &mut Curve, time: f64, value: Option<f64>) {
        let value = self.clamp(value.unwrap_or_else(|| curve.value_at(time)));
        let at = curve.insert(CurveKey::new(time, value));
        state.selected = BTreeSet::from([at]);
        state.cursor = Some(at);
    }

    /// Moves the selected keys from where they are in `before`. They do not
    /// pass or meet the keys that stay.
    fn move_keys(&self, before: &Curve, state: &CurveState, curve: &mut Curve, dx: f64, dy: f64) {
        let (mut least, mut most) = (f64::NEG_INFINITY, f64::INFINITY);
        for &at in &state.selected {
            let key = before.keys[at];
            if at > 0 && !state.selected.contains(&(at - 1)) {
                least = least.max(before.keys[at - 1].time + 1.0 - key.time);
            }
            if at + 1 < before.keys.len() && !state.selected.contains(&(at + 1)) {
                most = most.min(before.keys[at + 1].time - 1.0 - key.time);
            }
        }
        let dx = dx.round().min(most).max(least);
        for &at in &state.selected {
            curve.keys[at].time = before.keys[at].time + dx;
            curve.keys[at].value = self.clamp(before.keys[at].value + dy);
        }
    }

    #[expect(clippy::too_many_arguments)]
    fn pointer(
        &self,
        ui: &Ui,
        rect: Rect,
        response: &Response,
        time: &TimeView,
        state: &mut CurveState,
        curve: &mut Curve,
        dragging: &mut Dragging,
    ) -> Edit {
        let map = Map {
            rect,
            time: *time,
            middle: state.middle,
            zoom: state.zoom,
        };
        let mut edit = Edit::NONE;
        let modifiers = ui.input(|input| input.modifiers);
        let Some(pointer) = ui.input(|input| input.pointer.interact_pos()) else {
            return edit;
        };
        let pressed = ui.input(|input| input.pointer.button_pressed(PointerButton::Primary));
        if pressed && response.contains_pointer() {
            response.request_focus();
            let grab = find(&map, state, curve, pointer).unwrap_or(Grab::Rectangle);
            match grab {
                Grab::Keys(at) => {
                    if modifiers.command || modifiers.shift {
                        if !state.selected.remove(&at) {
                            state.selected.insert(at);
                        }
                    } else if !state.selected.contains(&at) {
                        state.selected = BTreeSet::from([at]);
                    }
                    state.cursor = Some(at);
                }
                Grab::Handle(at, _) => state.cursor = Some(at),
                Grab::Rectangle => {
                    if !modifiers.command && !modifiers.shift {
                        state.selected.clear();
                    }
                }
            }
            *dragging = Dragging {
                what: Some(grab),
                from: pointer,
                curve: curve.clone(),
                selected: state.selected.clone(),
                moved: false,
            };
        }
        if response.double_clicked() && dragging.what.is_none_or(|w| w == Grab::Rectangle) {
            let at = map.time.time_at(rect, pointer.x).round();
            let value = map.value_at(pointer.y);
            // Near the curve the new key keeps its form.
            let on_curve = (map.at(at, curve.value_at(at)).y - pointer.y).abs() < 2.0 * REACH;
            self.add_key(state, curve, at, (!on_curve).then_some(value));
            *dragging = Dragging::default();
            return Edit::INSTANT;
        }
        let Some(what) = dragging.what else {
            return edit;
        };
        if ui.input(|input| input.key_pressed(Key::Escape)) {
            *curve = std::mem::take(&mut dragging.curve);
            state.selected = std::mem::take(&mut dragging.selected);
            edit.cancelled = dragging.moved && what != Grab::Rectangle;
            *dragging = Dragging::default();
            return edit;
        }
        let mut offset = pointer - dragging.from;
        if response.dragged_by(PointerButton::Primary) {
            if modifiers.shift && what != Grab::Rectangle {
                if offset.x.abs() > offset.y.abs() {
                    offset.y = 0.0;
                } else {
                    offset.x = 0.0;
                }
            }
            let dx = f64::from(offset.x) / time.zoom;
            let dy = -f64::from(offset.y) / state.zoom;
            let last = curve.clone();
            match what {
                Grab::Keys(_) => self.move_keys(&dragging.curve, state, curve, dx, dy),
                Grab::Handle(at, side) => {
                    let handles = dragging.curve.handles(at);
                    let key = &mut curve.keys[at];
                    key.shape = CurveShape::Free;
                    key.before = handles[0];
                    key.after = handles[1];
                    let moved = [handles[side][0] + dx, handles[side][1] + dy];
                    let shortest = 0.5 / time.zoom;
                    if side == 0 {
                        key.before = [moved[0].min(-shortest), moved[1]];
                    } else {
                        key.after = [moved[0].max(shortest), moved[1]];
                    }
                    if !modifiers.alt {
                        // The other side turns along and keeps its length.
                        let (from, to) = if side == 0 {
                            (key.before, &mut key.after)
                        } else {
                            (key.after, &mut key.before)
                        };
                        to[1] = to[0] * from[1] / from[0];
                    }
                }
                Grab::Rectangle => {
                    let area = Rect::from_two_pos(dragging.from, pointer);
                    state.selected = dragging.selected.clone();
                    let inside = curve.keys.iter().enumerate();
                    state.selected.extend(
                        inside
                            .filter(|(_, key)| area.contains(map.at(key.time, key.value)))
                            .map(|(at, _)| at),
                    );
                }
            }
            if *curve != last {
                edit.began = !dragging.moved;
                edit.live = true;
                dragging.moved = true;
            }
        }
        if !ui.input(|input| input.pointer.primary_down()) {
            edit.committed = dragging.moved;
            // A click on one of several selected keys leaves only that one.
            if let Grab::Keys(at) = what
                && !dragging.moved
                && response.clicked()
                && !modifiers.command
                && !modifiers.shift
            {
                state.selected = BTreeSet::from([at]);
            }
            *dragging = Dragging::default();
        }
        edit
    }

    #[expect(clippy::too_many_arguments)]
    fn paint(
        &self,
        ui: &mut Ui,
        id: Id,
        map: &Map,
        state: &CurveState,
        curve: &Curve,
        dragging: &Dragging,
        focused: bool,
    ) {
        let rect = map.rect;
        let p = Palette::of(ui);
        let mut inner = ui.new_child(
            UiBuilder::new()
                .id_salt((id, "keys"))
                .max_rect(rect)
                .accessibility_parent(id),
        );
        inner.shrink_clip_rect(rect);
        let mut on_cursor = None;
        for (at, key) in curve.keys.iter().enumerate() {
            let center = map.at(key.time, key.value);
            if !rect.expand(KEY_SIZE).contains(center) && state.cursor != Some(at) {
                continue;
            }
            let key_id = id.with(("key", at));
            let area = Rect::from_center_size(center, vec2(2.0 * KEY_SIZE, 2.0 * KEY_SIZE));
            inner.interact(area, key_id, Sense::hover());
            let name = format!("Key at frame {}", key.time);
            describe(inner.ctx(), key_id, area, |node| {
                node.set_role(Role::ListBoxOption);
                node.set_label(name);
                node.set_value(format!("{:.3}, {}", key.value, key.shape.name()));
                node.set_selected(state.selected.contains(&at));
                node.set_position_in_set(at);
                node.set_size_of_set(curve.keys.len());
            });
            if state.cursor == Some(at) {
                on_cursor = Some(key_id);
            }
        }
        if let Some(key_id) = on_cursor {
            inner.ctx().accesskit_node_builder(id, |node| {
                node.set_active_descendant(key_id.accesskit_id());
            });
        }

        let painter = inner.painter().clone();
        painter.rect_filled(rect, 0.0, p.field);
        let step = round_step(36.0 / map.zoom);
        let low = (map.value_at(rect.bottom()) / step).floor() as i64;
        let high = (map.value_at(rect.top()) / step).ceil() as i64;
        let decimals = (-step.log10().floor()).max(0.0) as usize;
        let mut labels = Vec::new();
        for line in low..=high {
            let value = line as f64 * step;
            let y = painter.round_to_pixel_center(map.at(0.0, value).y);
            let color = if line == 0 {
                p.control_border
            } else {
                p.border
            };
            painter.hline(
                rect.x_range(),
                y,
                Stroke::new(1.0, color.gamma_multiply(if line == 0 { 0.7 } else { 0.6 })),
            );
            labels.push((y, format!("{value:.decimals$}")));
        }

        if !curve.keys.is_empty() {
            let line = Stroke::new(1.5, p.accent);
            painter.add(PathShape::line(outline(map, curve), line));
        }
        // Over the curve and under the keys, which have to stay in reach.
        for (y, label) in labels {
            let galley = painter.layout_no_wrap(label, small(), p.text_weak);
            let back = Rect::from_min_size(
                // From the very edge: a bit of curve before the number would
                // look like a minus sign.
                pos2(rect.left(), y - galley.size().y / 2.0),
                galley.size() + vec2(8.0, 0.0),
            );
            if back.top() > rect.top() && back.bottom() < rect.bottom() {
                painter.rect_filled(back, 0.0, p.field);
                text_at(&painter, rect.left() + 5.0, y, galley);
            }
        }
        for &at in &state.selected {
            let key = curve.keys[at];
            if matches!(key.shape, CurveShape::Smooth | CurveShape::Free) {
                let center = map.at(key.time, key.value);
                for (side, [dt, dv]) in curve.handles(at).into_iter().enumerate() {
                    if !has_handle(curve, at, side) {
                        continue;
                    }
                    let end = map.at(key.time + dt, key.value + dv);
                    painter.line_segment([center, end], Stroke::new(1.0, p.text_weak));
                    painter.circle(end, 3.0, p.field, Stroke::new(1.0, p.text));
                }
            }
        }
        for (at, key) in curve.keys.iter().enumerate() {
            let center = map.at(key.time, key.value);
            let selected = state.selected.contains(&at);
            let diamond = |size: f32| {
                vec![
                    center + vec2(0.0, -size),
                    center + vec2(size, 0.0),
                    center + vec2(0.0, size),
                    center + vec2(-size, 0.0),
                ]
            };
            let fill = if selected { p.text } else { p.field };
            let ring = if selected { p.text } else { p.accent };
            painter.add(Shape::convex_polygon(
                diamond(KEY_SIZE),
                fill,
                Stroke::new(1.5, ring),
            ));
            if focused && state.cursor == Some(at) {
                painter.add(Shape::closed_line(
                    diamond(KEY_SIZE + 4.0),
                    Stroke::new(1.5, p.focus),
                ));
            }
        }
        if let Some(playhead) = self.playhead {
            paint_playhead(ui, &painter, rect, &map.time, playhead, false);
        }
        if dragging.what == Some(Grab::Rectangle)
            && let Some(pointer) = ui.input(|input| input.pointer.interact_pos())
        {
            let area = Rect::from_two_pos(dragging.from, pointer);
            painter.rect(
                area,
                0.0,
                p.accent.gamma_multiply(0.15),
                Stroke::new(1.0, p.accent),
                StrokeKind::Inside,
            );
        }
        ui.painter()
            .rect_stroke(rect, RADIUS, Stroke::new(1.0, p.border), StrokeKind::Inside);
        if focused {
            focus_ring(ui, rect);
        }
    }
}

/// From time and value to the screen.
struct Map {
    rect: Rect,
    time: TimeView,
    middle: f64,
    zoom: f64,
}

impl Map {
    fn at(&self, time: f64, value: f64) -> Pos2 {
        let y = f64::from(self.rect.center().y) - (value - self.middle) * self.zoom;
        pos2(self.time.x_of(self.rect, time), y as f32)
    }

    fn value_at(&self, y: f32) -> f64 {
        self.middle - f64::from(y - self.rect.center().y) / self.zoom
    }
}

/// The curve as a line on the screen, across the whole view.
fn outline(map: &Map, curve: &Curve) -> Vec<Pos2> {
    let (Some(first), Some(last)) = (curve.keys.first(), curve.keys.last()) else {
        return Vec::new();
    };
    let start = map.at(first.time, first.value);
    let end = map.at(last.time, last.value);
    let mut points = vec![pos2(start.x.min(map.rect.left()), start.y), start];
    for at in 0..curve.keys.len() - 1 {
        let (a, b) = (curve.keys[at], curve.keys[at + 1]);
        let from = map.at(a.time, a.value);
        let to = map.at(b.time, b.value);
        if to.x < map.rect.left() || from.x > map.rect.right() {
            points.push(to);
            continue;
        }
        match a.shape {
            CurveShape::Step => points.extend([pos2(to.x, from.y), to]),
            CurveShape::Linear => points.push(to),
            CurveShape::Smooth | CurveShape::Free => {
                let piece = curve.piece(at).expect("two keys");
                let steps = ((to.x - from.x).abs() / 3.0).clamp(8.0, 200.0) as usize;
                points.extend((1..=steps).map(|i| {
                    let [time, value] = bezier(piece, i as f64 / steps as f64);
                    map.at(time, value)
                }));
            }
        }
    }
    points.push(pos2(end.x.max(map.rect.right()), end.y));
    points
}

/// Whether the curve on that side of a key follows its handle.
fn has_handle(curve: &Curve, at: usize, side: usize) -> bool {
    if side == 1 {
        at + 1 < curve.keys.len()
    } else {
        at.checked_sub(1).is_some_and(|before| {
            matches!(
                curve.keys[before].shape,
                CurveShape::Smooth | CurveShape::Free
            )
        })
    }
}

/// What lies under the pointer. Handles of selected keys come first.
fn find(map: &Map, state: &CurveState, curve: &Curve, pointer: Pos2) -> Option<Grab> {
    let mut best: Option<(f32, Grab)> = None;
    let mut offer = |at: Pos2, grab: Grab| {
        let distance = at.distance(pointer);
        if distance <= REACH && best.is_none_or(|(least, _)| distance < least) {
            best = Some((distance, grab));
        }
    };
    for (at, key) in curve.keys.iter().enumerate() {
        offer(map.at(key.time, key.value), Grab::Keys(at));
        let shows = state.selected.contains(&at)
            && matches!(key.shape, CurveShape::Smooth | CurveShape::Free);
        if shows {
            for (side, [dt, dv]) in curve.handles(at).into_iter().enumerate() {
                if has_handle(curve, at, side) {
                    offer(
                        map.at(key.time + dt, key.value + dv),
                        Grab::Handle(at, side),
                    );
                }
            }
        }
    }
    best.map(|(_, grab)| grab)
}

/// Shows all keys, with room around them.
fn fit(rect: Rect, time: &mut TimeView, state: &mut CurveState, curve: &Curve, times: bool) {
    let (low, high) = curve.bounds().unwrap_or((0.0, 1.0));
    let range = if high - low > 1e-9 { high - low } else { 1.0 };
    state.middle = (low + high) / 2.0;
    state.zoom = f64::from(rect.height().max(20.0)) / (range * 1.3);
    if times && let (Some(first), Some(last)) = (curve.keys.first(), curve.keys.last()) {
        time.fit(rect, first.time, last.time);
    }
}

/// The next step up from `least` out of 1, 2, 5, 10, 20, 50 and so on.
fn round_step(least: f64) -> f64 {
    let power = 10_f64.powf(least.log10().floor());
    let factor = [1.0, 2.0, 5.0, 10.0]
        .into_iter()
        .find(|factor| factor * power >= least * 0.999_999)
        .unwrap_or(10.0);
    factor * power
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_curve_goes_through_its_keys_and_stays_between_them() {
        let curve = Curve::new([
            CurveKey::new(20.0, 1.0),
            CurveKey::new(0.0, 0.0),
            CurveKey::new(30.0, 1.2),
            CurveKey::new(60.0, -3.0),
        ]);
        for key in curve.keys() {
            assert!((curve.value_at(key.time) - key.value).abs() < 1e-9);
        }
        for pair in curve.keys().windows(2) {
            let (low, high) = (
                pair[0].value.min(pair[1].value),
                pair[0].value.max(pair[1].value),
            );
            for i in 0..=100 {
                let time = pair[0].time + (pair[1].time - pair[0].time) * f64::from(i) / 100.0;
                let value = curve.value_at(time);
                assert!(
                    (low - 1e-9..=high + 1e-9).contains(&value),
                    "{time}: {value}"
                );
            }
        }
        assert_eq!(curve.value_at(-5.0), 0.0);
        assert_eq!(curve.value_at(99.0), -3.0);
    }

    #[test]
    fn straight_and_stepped_pieces() {
        let curve = Curve::new([
            CurveKey::new(0.0, 0.0).shape(CurveShape::Linear),
            CurveKey::new(10.0, 5.0).shape(CurveShape::Step),
            CurveKey::new(20.0, 9.0),
        ]);
        for i in 0..=10 {
            let time = f64::from(i);
            assert!((curve.value_at(time) - time / 2.0).abs() < 1e-9);
        }
        assert_eq!(curve.value_at(19.999), 5.0);
        assert_eq!(curve.value_at(20.0), 9.0);
    }

    #[test]
    fn time_never_runs_back_with_long_handles() {
        let mut key = CurveKey::new(0.0, 0.0).shape(CurveShape::Free);
        key.after = [500.0, 100.0];
        let mut other = CurveKey::new(10.0, 1.0).shape(CurveShape::Free);
        other.before = [-500.0, 80.0];
        let curve = Curve::new([key, other]);
        let piece = curve.piece(0).expect("two keys");
        let mut last = f64::NEG_INFINITY;
        for i in 0..=1000 {
            let time = bezier(piece, f64::from(i) / 1000.0)[0];
            assert!(time >= last - 1e-12);
            last = time;
        }
    }

    #[test]
    fn steps_are_round() {
        for (least, step) in [(0.03, 0.05), (1.0, 1.0), (1.1, 2.0), (70.0, 100.0)] {
            assert!((round_step(least) / step - 1.0).abs() < 1e-9, "{least}");
        }
    }
}
