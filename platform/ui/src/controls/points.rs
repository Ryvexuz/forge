//! A curve of straight pieces between points, inside fixed limits. It says how
//! one value follows another, such as loudness over distance.
//!
//! - Drag a point. Double-click the area to add one, Delete removes it.
//! - Left and Right choose a point, Alt and the arrows move it, Insert adds one.
//! - The fields below take exact values.

use egui::accesskit::Role;
use egui::epaint::PathShape;
use egui::{
    Id, Key, Modifiers, Pos2, Rect, Sense, Shape, Stroke, StrokeKind, Ui, UiBuilder, WidgetInfo,
    pos2, vec2,
};

use super::number::{NumberField, NumberSpec};
use super::{Edit, Outcome, describe, focus_ring, keep_keys, load, store, take_key};
use crate::theme::{Palette, RADIUS, small, space};

/// One direction of the area: what it is called, its limits and how its
/// numbers are written.
#[derive(Clone, Copy, Debug)]
pub struct Axis<'a> {
    pub name: &'a str,
    pub spec: NumberSpec,
    /// Every doubling takes the same room. For pitch and the like, whose
    /// limits are above zero.
    pub doubles: bool,
    /// See [`Self::fits`].
    fits: Option<f64>,
    /// The highest value there is room for, if that is not the highest there may be.
    top: Option<f64>,
}

impl<'a> Axis<'a> {
    /// `spec` needs a lowest and a highest value.
    pub fn new(name: &'a str, spec: NumberSpec) -> Self {
        Self {
            name,
            spec,
            doubles: false,
            fits: None,
            top: None,
        }
    }

    pub fn doubles(mut self) -> Self {
        self.doubles = true;
        self
    }

    /// Shows only as far up as the points need, with some room above them, and
    /// at least up to `least`. For values that may be very large but seldom
    /// are. Larger ones than there is room for can be typed.
    pub fn fits(mut self, least: f64) -> Self {
        self.fits = Some(least);
        self
    }

    fn top(&self) -> f64 {
        self.top.unwrap_or(self.spec.max)
    }

    fn span(&self) -> f64 {
        (self.top() - self.spec.min).max(1e-9)
    }

    /// From 0 at the lowest value to 1 at the highest.
    fn share(&self, value: f64) -> f64 {
        if self.doubles {
            (value.max(1e-9) / self.spec.min).ln() / (self.top() / self.spec.min).ln()
        } else {
            (value - self.spec.min) / self.span()
        }
    }

    fn value(&self, share: f64) -> f64 {
        let share = share.clamp(0.0, 1.0);
        if self.doubles {
            self.spec.min * (self.top() / self.spec.min).powf(share)
        } else {
            self.spec.min + share * self.span()
        }
    }

    /// A value as it would be typed, fine enough for the width of the area.
    fn neat(&self, value: f64, points: f64) -> f64 {
        let near = if self.doubles { value } else { self.span() };
        let step = 10_f64.powf((near / points.max(1.0)).log10().floor());
        ((value / step).round() * step).clamp(self.spec.min, self.spec.max)
    }
}

#[derive(Clone, Debug, Default)]
struct Held {
    chosen: usize,
    /// The point under way, and all of them as they were.
    drag: Option<Vec<[f64; 2]>>,
    moved: bool,
    /// The highest value there is room for. It stays during a drag.
    top: Option<f64>,
}

/// 1, 2 or 5 times a power of ten that leaves some room above a value.
fn roomy(value: f64) -> f64 {
    let ten = 10_f64.powf((value * 1.05).max(1e-9).log10().floor());
    let steps = [1.0, 2.0, 5.0, 10.0].map(|step| step * ten);
    let enough = steps.into_iter().find(|step| *step >= value * 1.05);
    enough.unwrap_or(value * 2.0)
}

/// Shows points and lets people change them. There is always at least one,
/// and none passes its neighbour.
#[must_use = "show it with .show(ui, points)"]
pub struct Points<'a> {
    name: &'a str,
    across: Axis<'a>,
    up: Axis<'a>,
    height: f32,
    most: usize,
    now: Option<f64>,
}

const SIZE: f32 = 4.5;
const REACH: f32 = 9.0;

impl<'a> Points<'a> {
    pub fn new(name: &'a str, across: Axis<'a>, up: Axis<'a>) -> Self {
        Self {
            name,
            across,
            up,
            height: 120.0,
            most: usize::MAX,
            now: None,
        }
    }

    pub fn height(mut self, height: f32) -> Self {
        self.height = height;
        self
    }

    /// No more points than this.
    pub fn most(mut self, most: usize) -> Self {
        self.most = most;
        self
    }

    /// Marks the value that counts at the moment.
    pub fn now(mut self, across: Option<f64>) -> Self {
        self.now = across;
        self
    }

    fn at(&self, area: Rect, [x, y]: [f64; 2]) -> Pos2 {
        pos2(
            area.left() + area.width() * self.across.share(x) as f32,
            area.bottom() - area.height() * self.up.share(y) as f32,
        )
    }

    fn from(&self, area: Rect, at: Pos2) -> [f64; 2] {
        let x = f64::from((at.x - area.left()) / area.width());
        let y = f64::from((area.bottom() - at.y) / area.height());
        let [w, h] = [area.width(), area.height()].map(f64::from);
        [
            self.across.neat(self.across.value(x), w),
            self.up.neat(self.up.value(y), h),
        ]
    }

    /// Where point `index` may be, between its neighbours.
    fn put(&self, points: &mut [[f64; 2]], index: usize, [x, y]: [f64; 2]) {
        let low = match index.checked_sub(1) {
            Some(before) => points[before][0],
            None => self.across.spec.min,
        };
        let high = points.get(index + 1).map_or(self.across.spec.max, |p| p[0]);
        let y = y.clamp(self.up.spec.min, self.up.spec.max);
        points[index] = [x.clamp(low, high.max(low)), y];
    }

    fn add(&self, points: &mut Vec<[f64; 2]>, at: [f64; 2]) -> Option<usize> {
        if points.len() >= self.most {
            return None;
        }
        let index = points.partition_point(|point| point[0] <= at[0]);
        points.insert(index, at);
        Some(index)
    }

    pub fn show(mut self, ui: &mut Ui, points: &mut Vec<[f64; 2]>) -> Outcome {
        let id = ui.make_persistent_id(self.name);
        let (_, rect) = ui.allocate_space(vec2(ui.available_width(), self.height));
        // Points at the limits stay whole.
        let area = rect.shrink(SIZE + 3.0);
        if points.is_empty() {
            points.push([self.across.spec.min, self.up.spec.min]);
        }
        let mut held: Held = load(ui, id);
        held.chosen = held.chosen.min(points.len() - 1);
        if let Some(least) = self.up.fits {
            if held.drag.is_none() || held.top.is_none() {
                let highest = points.iter().map(|point| point[1]).fold(0.0, f64::max);
                held.top = Some(roomy(highest).max(least).min(self.up.spec.max));
            }
            self.up.top = held.top;
        }
        let focused = ui.memory(|memory| memory.has_focus(id));
        let mut edit = Edit::NONE;
        if focused && ui.is_enabled() && held.drag.is_none() {
            edit |= self.keyboard(ui, area, points, &mut held);
        }
        let response = ui.interact(rect, id, Sense::click_and_drag());
        if focused {
            keep_keys(ui, id, true, true, held.drag.is_some());
        }
        edit |= self.pointer(ui, area, &response, points, &mut held);
        held.chosen = held.chosen.min(points.len() - 1);
        let enabled = ui.is_enabled();
        response.widget_info(|| WidgetInfo::labeled(Role::ListBox, enabled, self.name));
        self.paint(ui, id, rect, area, points, &held, focused);

        ui.add_space(space::XS);
        ui.horizontal(|ui| {
            let width = (ui.available_width() - ui.spacing().item_spacing.x) / 2.0;
            for (place, axis) in [self.across, self.up].into_iter().enumerate() {
                let mut value = [points[held.chosen][place]];
                let field = NumberField::new(axis.name, axis.spec)
                    .width(width)
                    .id(id.with(axis.name));
                let done = field.show(ui, &mut value);
                if done.edit.value_changed() {
                    let mut to = points[held.chosen];
                    to[place] = value[0];
                    self.put(points, held.chosen, to);
                }
                edit |= done.edit;
            }
        });
        store(ui, id, held);
        Outcome { response, edit }
    }

    fn keyboard(&self, ui: &Ui, area: Rect, points: &mut Vec<[f64; 2]>, held: &mut Held) -> Edit {
        let ctx = ui.ctx();
        let step = |modifiers, more, less| {
            take_key(ctx, modifiers, more) as i64 - take_key(ctx, modifiers, less) as i64
        };
        let by = step(Modifiers::NONE, Key::ArrowRight, Key::ArrowLeft);
        let last = points.len() as i64 - 1;
        held.chosen = (held.chosen as i64 + by).clamp(0, last) as usize;
        let before = points.clone();
        let by = [
            step(Modifiers::ALT, Key::ArrowRight, Key::ArrowLeft),
            step(Modifiers::ALT, Key::ArrowUp, Key::ArrowDown),
        ];
        if by != [0, 0] {
            let from = self.at(area, points[held.chosen]);
            let mut to = self.from(area, from + vec2(4.0 * by[0] as f32, -4.0 * by[1] as f32));
            for axis in 0..2 {
                if by[axis] == 0 {
                    to[axis] = points[held.chosen][axis];
                }
            }
            self.put(points, held.chosen, to);
        }
        if take_key(ctx, Modifiers::NONE, Key::Insert) > 0 {
            // In the middle of the piece after the chosen point.
            let here = points[held.chosen];
            let next = points.get(held.chosen + 1);
            let next = next.copied().unwrap_or([self.across.spec.max, here[1]]);
            let middle = [(here[0] + next[0]) / 2.0, (here[1] + next[1]) / 2.0];
            if let Some(index) = self.add(points, middle) {
                held.chosen = index;
            }
        }
        if take_key(ctx, Modifiers::NONE, Key::Delete) > 0 && points.len() > 1 {
            points.remove(held.chosen);
        }
        Edit::instant_if(*points != before)
    }

    fn pointer(
        &self,
        ui: &Ui,
        area: Rect,
        response: &egui::Response,
        points: &mut Vec<[f64; 2]>,
        held: &mut Held,
    ) -> Edit {
        let mut edit = Edit::NONE;
        let Some(pointer) = ui.input(|input| input.pointer.interact_pos()) else {
            return edit;
        };
        let near = || {
            let far = |index: usize| self.at(area, points[index]).distance(pointer);
            let nearest = (0..points.len()).min_by(|&a, &b| far(a).total_cmp(&far(b)));
            nearest.filter(|&index| far(index) < REACH)
        };
        let pressed = ui.input(|input| input.pointer.primary_pressed());
        if pressed && response.contains_pointer() {
            response.request_focus();
            if let Some(index) = near() {
                held.chosen = index;
                held.drag = Some(points.clone());
                held.moved = false;
            }
        }
        if response.double_clicked() && near().is_none() {
            if let Some(index) = self.add(points, self.from(area, pointer)) {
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
            *points = before;
            edit.cancelled = held.moved;
            held.drag = None;
            return edit;
        }
        if response.dragged() && response.drag_delta() != vec2(0.0, 0.0) {
            let last = points.clone();
            self.put(points, held.chosen, self.from(area, pointer));
            if *points != last {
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

    #[expect(clippy::too_many_arguments)]
    fn paint(
        &self,
        ui: &mut Ui,
        id: Id,
        rect: Rect,
        area: Rect,
        points: &[[f64; 2]],
        held: &Held,
        focused: bool,
    ) {
        let p = Palette::of(ui);
        let list = UiBuilder::new()
            .id_salt((id, "points"))
            .max_rect(rect)
            .accessibility_parent(id);
        let mut inner = ui.new_child(list);
        inner.shrink_clip_rect(rect);
        for (index, &point) in points.iter().enumerate() {
            let area = Rect::from_center_size(self.at(area, point), vec2(2.0, 2.0) * SIZE);
            let each = id.with(("point", index));
            inner.interact(area, each, Sense::hover());
            let [x, y] = point;
            let said = format!("{}, {}", self.across.spec.text(x), self.up.spec.text(y));
            describe(inner.ctx(), each, area, |node| {
                node.set_role(Role::ListBoxOption);
                node.set_label(format!("Point {}", index + 1));
                node.set_value(said);
                node.set_selected(index == held.chosen);
                node.set_position_in_set(index);
                node.set_size_of_set(points.len());
            });
        }
        let on = id.with(("point", held.chosen));
        inner.ctx().accesskit_node_builder(id, |node| {
            node.set_active_descendant(on.accesskit_id());
        });

        let painter = inner.painter().clone();
        painter.rect_filled(rect, RADIUS, p.field);
        let thin = Stroke::new(1.0, p.border.gamma_multiply(0.6));
        for quarter in 1..4 {
            let share = quarter as f32 / 4.0;
            let y = painter.round_to_pixel_center(area.top() + area.height() * share);
            let x = painter.round_to_pixel_center(area.left() + area.width() * share);
            painter.hline(rect.x_range(), y, thin);
            painter.vline(x, rect.y_range(), thin);
        }
        // The ends go on level.
        let mut line: Vec<Pos2> = Vec::new();
        for pair in points.windows(2) {
            // A straight piece is bent where the scale doubles.
            let bends = if self.up.doubles || self.across.doubles {
                24
            } else {
                1
            };
            for part in 0..bends {
                let share = f64::from(part) / f64::from(bends);
                let between = |axis: usize| pair[0][axis] + (pair[1][axis] - pair[0][axis]) * share;
                line.push(self.at(area, [between(0), between(1)]));
            }
        }
        line.extend(points.last().map(|&last| self.at(area, last)));
        if let (Some(&first), Some(&last)) = (line.first(), line.last()) {
            line.insert(0, pos2(rect.left(), first.y));
            line.push(pos2(rect.right(), last.y));
        }
        painter.add(PathShape::line(line, Stroke::new(1.5, p.accent)));
        if let Some(now) = self.now {
            let x = self.at(area, [now, self.up.spec.min]).x;
            let x = x.clamp(rect.left(), rect.right());
            let x = painter.round_to_pixel_center(x);
            painter.vline(x, rect.y_range(), Stroke::new(1.0, p.warning));
        }
        for (index, &point) in points.iter().enumerate() {
            let center = self.at(area, point);
            let fill = if index == held.chosen {
                p.text
            } else {
                p.field
            };
            let ring = if index == held.chosen {
                p.text
            } else {
                p.accent
            };
            painter.circle(center, SIZE, fill, Stroke::new(1.5, ring));
            if focused && index == held.chosen {
                painter.add(Shape::circle_stroke(
                    center,
                    SIZE + 4.0,
                    Stroke::new(1.5, p.focus),
                ));
            }
        }
        let corner = |at: Pos2, align: egui::Align2, value: String| {
            painter.text(at, align, value, small(), p.text_weak);
        };
        let up = &self.up.spec;
        let inside = rect.shrink2(vec2(5.0, 3.0));
        let top = up.text(self.up.top());
        corner(inside.left_top(), egui::Align2::LEFT_TOP, top);
        corner(
            inside.left_bottom(),
            egui::Align2::LEFT_BOTTOM,
            up.text(up.min),
        );
        let across = &self.across.spec;
        corner(
            inside.right_bottom(),
            egui::Align2::RIGHT_BOTTOM,
            across.text(across.max),
        );
        painter.rect_stroke(rect, RADIUS, Stroke::new(1.0, p.border), StrokeKind::Inside);
        if focused {
            focus_ring(ui, rect);
        }
    }
}
