//! Colours along a line, such as over the life of a spark: a bar that shows
//! them, with a handle for each colour that somebody chose.

use egui::accesskit::Role;
use egui::epaint::Mesh;
use egui::{
    Color32, Id, Key, Modifiers, Rect, Sense, Shape, Stroke, StrokeKind, Ui, UiBuilder, WidgetInfo,
    pos2, vec2,
};

use super::color::{ColorSpec, LinearRgba, checkerboard, color_field, to_hex, to_screen};
use super::number::{NumberField, NumberSpec};
use super::{Edit, Outcome, describe, focus_ring, keep_keys, load, store, take_key};
use crate::theme::{Palette, space};

/// A place from 0 to 1 and the colour there.
pub type Stop = (f32, LinearRgba);

/// The colour at a place. Before the first and after the last it stays.
pub fn color_at(stops: &[Stop], at: f32) -> LinearRgba {
    let next = stops.partition_point(|stop| stop.0 <= at);
    let Some(&(to, b)) = stops.get(next) else {
        return stops.last().map_or([0.0; 4], |stop| stop.1);
    };
    let Some(&(from, a)) = next.checked_sub(1).and_then(|before| stops.get(before)) else {
        return b;
    };
    let part = (at - from) / (to - from);
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * part)
}

/// Shows colours along a line and lets people change them. There is always at
/// least one, and none passes its neighbour.
#[must_use = "show it with .show(ui, stops)"]
pub struct Gradient<'a> {
    name: &'a str,
    spec: ColorSpec,
    most: usize,
}

#[derive(Clone, Debug, Default)]
struct Held {
    chosen: usize,
    /// All of them as they were before the drag under way.
    drag: Option<Vec<Stop>>,
    moved: bool,
}

const BAR: f32 = 22.0;
const HANDLES: f32 = 14.0;
const REACH: f32 = 8.0;
/// Neighbours do not come closer than this.
const APART: f32 = 0.001;

impl<'a> Gradient<'a> {
    pub fn new(name: &'a str, spec: ColorSpec) -> Self {
        Self {
            name,
            spec,
            most: usize::MAX,
        }
    }

    /// No more colours than this.
    pub fn most(mut self, most: usize) -> Self {
        self.most = most;
        self
    }

    fn put(&self, stops: &mut [Stop], index: usize, at: f32) {
        let low = (index.checked_sub(1)).map_or(0.0, |before| stops[before].0 + APART);
        let high = stops.get(index + 1).map_or(1.0, |next| next.0 - APART);
        stops[index].0 = at.clamp(low, high.max(low));
    }

    /// Adds the colour that is there already.
    fn add(&self, stops: &mut Vec<Stop>, at: f32) -> Option<usize> {
        let at = (at * 1000.0).round() / 1000.0;
        let close = stops.iter().any(|stop| (stop.0 - at).abs() < APART);
        if stops.len() >= self.most || close {
            return None;
        }
        let index = stops.partition_point(|stop| stop.0 <= at);
        stops.insert(index, (at, color_at(stops, at)));
        Some(index)
    }

    pub fn show(self, ui: &mut Ui, stops: &mut Vec<Stop>) -> Outcome {
        let id = ui.make_persistent_id(self.name);
        let (_, rect) = ui.allocate_space(vec2(ui.available_width(), BAR + HANDLES));
        // Handles at the ends stay whole.
        let bar = Rect::from_min_size(rect.min, vec2(rect.width(), BAR)).shrink2(vec2(6.0, 0.0));
        if stops.is_empty() {
            stops.push((0.0, [1.0; 4]));
        }
        let mut held: Held = load(ui, id);
        held.chosen = held.chosen.min(stops.len() - 1);
        let focused = ui.memory(|memory| memory.has_focus(id));
        let mut edit = Edit::NONE;
        if focused && ui.is_enabled() && held.drag.is_none() {
            edit |= self.keyboard(ui, stops, &mut held);
        }
        let response = ui.interact(rect, id, Sense::click_and_drag());
        if focused {
            keep_keys(ui, id, true, false, held.drag.is_some());
        }
        edit |= self.pointer(ui, bar, &response, stops, &mut held);
        held.chosen = held.chosen.min(stops.len() - 1);
        let enabled = ui.is_enabled();
        response.widget_info(|| WidgetInfo::labeled(Role::ListBox, enabled, self.name));
        self.paint(ui, (id, rect, bar), stops, &held, focused);

        ui.add_space(space::XS);
        ui.horizontal(|ui| {
            let width = (ui.available_width() - ui.spacing().item_spacing.x) / 2.0;
            let mut at = [f64::from(stops[held.chosen].0)];
            let name = format!("{} place", self.name);
            let field = NumberField::new(&name, NumberSpec::percent().range(0.0, 1.0));
            let done = field.width(width).id(id.with("place")).show(ui, &mut at);
            if done.edit.value_changed() {
                self.put(stops, held.chosen, at[0] as f32);
            }
            edit |= done.edit;
            let mut color = [stops[held.chosen].1];
            let name = format!("{} colour", self.name);
            // Each colour has a picker of its own.
            let done = ui.push_id((id, held.chosen), |ui| {
                color_field(ui, &name, &mut color, self.spec, width)
            });
            if done.inner.edit.value_changed() {
                stops[held.chosen].1 = color[0];
            }
            edit |= done.inner.edit;
        });
        store(ui, id, held);
        Outcome { response, edit }
    }

    fn keyboard(&self, ui: &Ui, stops: &mut Vec<Stop>, held: &mut Held) -> Edit {
        let ctx = ui.ctx();
        let step = |modifiers| {
            take_key(ctx, modifiers, Key::ArrowRight) as i64
                - take_key(ctx, modifiers, Key::ArrowLeft) as i64
        };
        let last = stops.len() as i64 - 1;
        held.chosen = (held.chosen as i64 + step(Modifiers::NONE)).clamp(0, last) as usize;
        let before = stops.clone();
        let by = step(Modifiers::ALT);
        if by != 0 {
            let to = stops[held.chosen].0 + by as f32 * 0.01;
            self.put(stops, held.chosen, to);
        }
        if take_key(ctx, Modifiers::NONE, Key::Insert) > 0 {
            // In the middle of the piece after the chosen colour.
            let from = stops[held.chosen].0;
            let to = stops.get(held.chosen + 1).map_or(1.0, |next| next.0);
            if let Some(index) = self.add(stops, (from + to) / 2.0) {
                held.chosen = index;
            }
        }
        if take_key(ctx, Modifiers::NONE, Key::Delete) > 0 && stops.len() > 1 {
            stops.remove(held.chosen);
        }
        Edit::instant_if(*stops != before)
    }

    fn pointer(
        &self,
        ui: &Ui,
        bar: Rect,
        response: &egui::Response,
        stops: &mut Vec<Stop>,
        held: &mut Held,
    ) -> Edit {
        let mut edit = Edit::NONE;
        let Some(pointer) = ui.input(|input| input.pointer.interact_pos()) else {
            return edit;
        };
        let at = (pointer.x - bar.left()) / bar.width();
        let near = || {
            let far = |index: usize| (stops[index].0 - at).abs() * bar.width();
            let nearest = (0..stops.len()).min_by(|&a, &b| far(a).total_cmp(&far(b)));
            nearest.filter(|&index| far(index) < REACH)
        };
        let pressed = ui.input(|input| input.pointer.primary_pressed());
        if pressed && response.contains_pointer() {
            response.request_focus();
            if let Some(index) = near() {
                held.chosen = index;
                held.drag = Some(stops.clone());
                held.moved = false;
            }
        }
        if response.double_clicked() && near().is_none() {
            if let Some(index) = self.add(stops, at.clamp(0.0, 1.0)) {
                held.chosen = index;
                edit = Edit::INSTANT;
            }
            held.drag = None;
            return edit;
        }
        let Some(before) = held.drag.clone() else {
            return edit;
        };
        if ui.input(|input| input.key_pressed(Key::Escape)) {
            *stops = before;
            edit.cancelled = held.moved;
            held.drag = None;
            return edit;
        }
        if response.dragged() && response.drag_delta().x != 0.0 {
            let last = stops[held.chosen].0;
            self.put(stops, held.chosen, (at * 1000.0).round() / 1000.0);
            if stops[held.chosen].0 != last {
                edit.began = !held.moved;
                edit.live = true;
                held.moved = true;
            }
        }
        if !ui.input(|input| input.pointer.primary_down()) {
            edit.committed = held.moved;
            held.drag = None;
        }
        edit
    }

    fn paint(
        &self,
        ui: &mut Ui,
        (id, rect, bar): (Id, Rect, Rect),
        stops: &[Stop],
        held: &Held,
        focused: bool,
    ) {
        let p = Palette::of(ui);
        let list = UiBuilder::new()
            .id_salt((id, "stops"))
            .max_rect(rect)
            .accessibility_parent(id);
        let mut inner = ui.new_child(list);
        inner.shrink_clip_rect(rect);
        let place = |at: f32| bar.left() + at * bar.width();
        for (index, &(at, color)) in stops.iter().enumerate() {
            let middle = pos2(place(at), bar.bottom() + HANDLES / 2.0);
            let area = Rect::from_center_size(middle, vec2(10.0, HANDLES));
            let each = id.with(("stop", index));
            inner.interact(area, each, Sense::hover());
            let said = format!(
                "{}, {}",
                NumberSpec::percent().text(f64::from(at)),
                to_hex(color, self.spec.alpha)
            );
            describe(inner.ctx(), each, area, |node| {
                node.set_role(Role::ListBoxOption);
                node.set_label(format!("Colour {}", index + 1));
                node.set_value(said);
                node.set_selected(index == held.chosen);
                node.set_position_in_set(index);
                node.set_size_of_set(stops.len());
            });
        }
        let on = id.with(("stop", held.chosen));
        inner.ctx().accesskit_node_builder(id, |node| {
            node.set_active_descendant(on.accesskit_id());
        });
        if !ui.is_rect_visible(rect) {
            return;
        }

        if self.spec.alpha {
            checkerboard(&inner, bar);
        }
        // Bent often enough that the mix looks as light adds up.
        let mut places: Vec<f32> = (0..=64).map(|i| i as f32 / 64.0).collect();
        places.extend(stops.iter().map(|stop| stop.0));
        places.sort_by(f32::total_cmp);
        let mut mesh = Mesh::default();
        for (n, &at) in places.iter().enumerate() {
            let color = color_at(stops, at);
            let opacity = if self.spec.alpha { color[3] } else { 1.0 };
            let color = to_screen(color).gamma_multiply(opacity.clamp(0.0, 1.0));
            mesh.colored_vertex(pos2(place(at), bar.top()), color);
            mesh.colored_vertex(pos2(place(at), bar.bottom()), color);
            if n > 0 {
                let i = n as u32 * 2;
                mesh.add_triangle(i - 2, i - 1, i);
                mesh.add_triangle(i, i - 1, i + 1);
            }
        }
        let painter = inner.painter();
        painter.add(Shape::mesh(mesh));
        painter.rect_stroke(bar, 0.0, Stroke::new(1.0, p.border), StrokeKind::Inside);
        // The chosen one is on top of its neighbours.
        let others = (0..stops.len()).filter(|index| *index != held.chosen);
        for index in others.chain([held.chosen]) {
            let (at, color) = stops[index];
            let on = index == held.chosen;
            let ring = if on { p.text } else { p.text_weak };
            let x = painter.round_to_pixel_center(place(at));
            let top = bar.bottom() - 3.0;
            let body =
                Rect::from_min_max(pos2(x - 5.0, top + 5.0), pos2(x + 5.0, rect.bottom() - 1.0));
            let tip = vec![
                pos2(x, top),
                pos2(x + 5.0, top + 5.5),
                pos2(x - 5.0, top + 5.5),
            ];
            painter.add(Shape::convex_polygon(tip, ring, Stroke::NONE));
            painter.rect(
                body,
                1.0,
                to_screen(color),
                Stroke::new(if on { 2.0 } else { 1.0 }, ring),
                StrokeKind::Inside,
            );
            painter.vline(
                x,
                bar.y_range(),
                Stroke::new(1.0, Color32::from_white_alpha(if on { 160 } else { 60 })),
            );
        }
        if focused {
            focus_ring(ui, rect.expand(1.0));
        }
    }
}
