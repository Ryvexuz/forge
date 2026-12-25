//! The curves of the chosen tracks on top of each other, with handles to pull
//! and a frame to stretch several keys by.

use std::collections::{BTreeMap, BTreeSet};

use sequence::{Curve, Ease, Then};
use studio_ui::controls::menu::context_menu;
use studio_ui::egui::{Painter, StrokeKind, UiBuilder, WidgetInfo};
use studio_ui::{
    Align2, Color32, CursorIcon, Icon, Id, Key, Modifiers, Palette, PointerButton, Pos2, Rect,
    Response, ScrollArea, Sense, Shape, Stroke, Ui, Vec2, accesskit, pos2, theme, vec2,
};

use crate::film::{Chosen, CurveId, Film, Keys};
use crate::lanes::keep_arrows;
use crate::list::line;
use crate::ops::{self, Side, Way};
use crate::rows::RowId;
use crate::{SequenceScreen, commands};

/// More curves than this at once are only a tangle.
const MOST: usize = 64;
/// Keys and handles are taken hold of from this far, in points.
const NEAR: f32 = 7.0;
const KEY: f32 = 4.0;
/// How far the frame is away from the keys in it.
const AWAY: f32 = 14.0;
/// This many keys have a name for screen readers. More are not told apart.
const NAMED: usize = 400;

/// What to bring into view with the next frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Fit {
    #[default]
    Everything,
    Chosen,
    Nothing,
}

pub struct CurvePane {
    pub id: Option<Id>,
    /// Its part of the height.
    pub share: f32,
    /// Whether each curve fills all of the height.
    pub own_size: bool,
    /// The values at the lower and the upper edge.
    low: f64,
    high: f64,
    fit: Fit,
    hidden: BTreeSet<CurveId>,
    /// What 0 and 1 are for each curve that is in its own size.
    sizes: BTreeMap<CurveId, (f64, f64)>,
    pull: Option<Pull>,
}

impl Default for CurvePane {
    fn default() -> Self {
        Self {
            id: None,
            share: 0.45,
            own_size: false,
            low: -1.0,
            high: 1.0,
            fit: Fit::Everything,
            hidden: BTreeSet::new(),
            sizes: BTreeMap::new(),
            pull: None,
        }
    }
}

/// A drag. All but the box begin again from the same film in every frame.
struct Pull {
    act: Act,
    /// Seconds and height where it began.
    from: (f64, f64),
    start: Film,
    chosen: Chosen,
    targets: Vec<f64>,
    token: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Act {
    Around,
    Move,
    Handle {
        curve: CurveId,
        at: usize,
        side: Side,
    },
    Stretch {
        time: Option<Side>,
        value: Option<Side>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Hit {
    Key(CurveId, usize),
    Handle(CurveId, usize, Side),
    Edge(Option<Side>, Option<Side>),
    Line(CurveId),
}

impl CurvePane {
    pub fn fit(&mut self) {
        self.fit = Fit::Everything;
    }

    pub fn fit_chosen(&mut self) {
        self.fit = Fit::Chosen;
    }

    /// The height of a value, before it is on the screen.
    fn height(&self, curve: CurveId, value: f64) -> f64 {
        let (low, span) = self.sizes.get(&curve).copied().unwrap_or((0.0, 1.0));
        (value - low) / span
    }

    fn value(&self, curve: CurveId, height: f64) -> f64 {
        let (low, span) = self.sizes.get(&curve).copied().unwrap_or((0.0, 1.0));
        low + height * span
    }

    fn y_of(&self, area: Rect, height: f64) -> f32 {
        let share = (height - self.low) / (self.high - self.low);
        let y = f64::from(area.bottom()) - share * f64::from(area.height());
        // What is far outside must not be too much for whoever paints it.
        y.clamp(-1e5, 1e5) as f32
    }

    fn height_at(&self, area: Rect, y: f32) -> f64 {
        let share = f64::from(area.bottom() - y) / f64::from(area.height());
        self.low + share * (self.high - self.low)
    }

    fn zoom_around(&mut self, height: f64, by: f64) {
        let span = (self.high - self.low) / by;
        if !(1e-6..=1e9).contains(&span) {
            return;
        }
        self.low = height - (height - self.low) / by;
        self.high = self.low + span;
    }

    /// What 0 and 1 are for each curve.
    fn measure(&mut self, film: &Film, shown: &[CurveId]) {
        self.sizes.clear();
        if !self.own_size {
            return;
        }
        for &id in shown {
            let Some(curve) = film.curve(id) else {
                continue;
            };
            let (low, high) = extent(curve.0.iter().map(|key| f64::from(key.value)));
            // What does not change lies in the middle.
            let (low, span) = match high - low {
                span if span > 1e-9 => (low, span),
                _ => (low - 0.5, 1.0),
            };
            self.sizes.insert(id, (low, span));
        }
    }

    fn look(&mut self, film: &Film, shown: &[CurveId], chosen: &Keys) {
        let only = self.fit == Fit::Chosen && shown.iter().any(|id| !chosen.of(*id).is_empty());
        if std::mem::replace(&mut self.fit, Fit::Nothing) == Fit::Nothing {
            return;
        }
        let mut heights = Vec::new();
        for &id in shown {
            let keys = film.curve(id).map_or(&[][..], |curve| &curve.0);
            let height = |at: usize| Some(self.height(id, keys.get(at)?.value.into()));
            match only {
                true => heights.extend(chosen.of(id).iter().filter_map(|at| height(*at))),
                false => heights.extend((0..keys.len()).filter_map(height)),
            }
        }
        let (mut low, mut high) = extent(heights.into_iter());
        if high < low {
            (low, high) = (0.0, 1.0);
        }
        let least = if self.own_size { 1.0 } else { 0.1 };
        if high - low < least {
            let middle = (low + high) / 2.0;
            (low, high) = (middle - least / 2.0, middle + least / 2.0);
        }
        let room = (high - low) * 0.15;
        (self.low, self.high) = (low - room, high + room);
    }
}

/// The lowest and the highest. The other way round if there is nothing.
fn extent(values: impl Iterator<Item = f64>) -> (f64, f64) {
    values.fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), value| {
        (low.min(value), high.max(value))
    })
}

/// Lines at round numbers that are at least `least` apart.
fn step(least: f64) -> f64 {
    let whole = 10_f64.powf(least.max(1e-12).log10().floor());
    let steps = [1.0, 2.0, 5.0, 10.0].map(|by| by * whole);
    steps
        .into_iter()
        .find(|step| *step >= least * 0.999)
        .unwrap_or(whole * 10.0)
}

/// Where the end of a handle is, as time and value. `None` if the curve takes no
/// notice of it.
fn handle(curve: &Curve, at: usize, side: Side) -> Option<(f64, f64)> {
    let key = curve.0.get(at)?;
    let bends = |key: &sequence::Key| key.ease.then().is_none();
    let (other, handle) = match side {
        Side::Start => {
            let before = curve.0.get(at.checked_sub(1)?)?;
            if !bends(before) {
                return None;
            }
            (before, curve.handles(at)[0])
        }
        Side::End => {
            if !bends(key) {
                return None;
            }
            (curve.0.get(at + 1)?, curve.handles(at)[1])
        }
    };
    let way = (f64::from(other.at) - f64::from(key.at)) * f64::from(handle.reach);
    let up = way * f64::from(handle.slope);
    Some((f64::from(key.at) + way, f64::from(key.value) + up))
}

/// Pulls a handle to a time and a value. The other one stays in line with it
/// if it was, unless `breaks`. After a key that is linear or holds, nothing changes.
fn pull(curve: &mut Curve, at: usize, side: Side, to: (f64, f64), breaks: bool, level: bool) {
    let then = curve.0.get(at).and_then(|key| key.ease.then());
    let Ease::Free {
        mut arrive,
        mut leave,
    } = ops::by_hand(curve, at)
    else {
        return;
    };
    let key = curve.0[at];
    let other = match side {
        Side::Start => at.checked_sub(1).and_then(|at| curve.0.get(at)),
        Side::End => curve.0.get(at + 1),
    };
    let Some(all) = other.map(|other| f64::from(other.at) - f64::from(key.at)) else {
        return;
    };
    let joined = (arrive.slope - leave.slope).abs() <= 1e-3 * arrive.slope.abs().max(1.0);
    let reach = ((to.0 - f64::from(key.at)) / all).clamp(0.02, 1.0);
    let slope = match level {
        true => 0.0,
        false => ((to.1 - f64::from(key.value)) / (reach * all)) as f32,
    };
    let (own, opposite) = match side {
        Side::Start => (&mut arrive, &mut leave),
        Side::End => (&mut leave, &mut arrive),
    };
    (own.slope, own.reach) = (slope, reach as f32);
    if joined && !breaks {
        opposite.slope = slope;
    }
    curve.0[at].ease = match then {
        Some(then) => Ease::Into { arrive, then },
        None => Ease::Free { arrive, leave },
    };
}

impl SequenceScreen {
    /// The colour of a curve: of its axis, and brighter for each more role.
    fn curve_ink(&self, p: &Palette, id: CurveId, others: &[CurveId]) -> Color32 {
        let base = match id {
            CurveId::Move { which, .. } => p.axis[which % 3],
            CurveId::Value { part, .. } => match self.document.now().curve_name(id) {
                name if name.ends_with(" R") => p.axis[0],
                name if name.ends_with(" G") => p.axis[1],
                name if name.ends_with(" B") => p.axis[2],
                _ => p.axis[(part + 3) % 4],
            },
            CurveId::Fade => p.warning,
            CurveId::Bars => p.accent,
        };
        let mut roles: Vec<usize> = others.iter().filter_map(|id| id.role()).collect();
        roles.dedup();
        let place = id
            .role()
            .and_then(|role| roles.iter().position(|other| *other == role));
        let share = place.map_or(0.0, |place| (place % 4) as f32 * 0.2);
        base.lerp_to_gamma(p.text, share)
    }

    /// The curves in `area`, and what they are called in `legend`.
    pub(crate) fn show_curves(
        &mut self,
        ui: &mut Ui,
        legend: Rect,
        area: Rect,
    ) -> Option<&'static str> {
        let mut pane = self.curves.take()?;
        let pinned = self.pinned.clone();
        let picked = self.curves_in(ui, legend, area, &mut pane);
        // What was chosen here does not change which curves are shown.
        self.pinned = pinned;
        self.curves = Some(pane);
        picked
    }

    fn curves_in(
        &mut self,
        ui: &mut Ui,
        legend: Rect,
        area: Rect,
        pane: &mut CurvePane,
    ) -> Option<&'static str> {
        let all: Vec<CurveId> = self.pinned.iter().copied().take(MOST).collect();
        self.legend(ui, legend, pane, &all);
        let shown = all.iter().copied().filter(|id| !pane.hidden.contains(id));
        let shown: Vec<CurveId> = shown.collect();
        let film = self.document.now();
        if pane.pull.is_none() {
            pane.measure(film, &shown);
        }
        pane.look(film, &shown, &self.chosen.keys);

        let id = ui.make_persistent_id("cutscene curves");
        pane.id = Some(id);
        let back = ui.interact(area, id, Sense::click_and_drag());
        back.widget_info(|| WidgetInfo::labeled(accesskit::Role::Canvas, true, "Curves"));
        if back.has_focus() {
            keep_arrows(ui, id);
            self.lift(ui, pane);
        }
        self.look_at_curves(ui, area, &back, pane);

        let pointer = ui.input(|input| input.pointer.latest_pos());
        let held = ui.input(|input| input.modifiers);
        let over = pointer.filter(|at| back.contains_pointer() && area.contains(*at));
        let hover = over.and_then(|at| self.hit_curves(area, pane, &shown, at));
        if pane.pull.is_none() {
            match hover {
                Some(Hit::Edge(Some(_), None)) => ui.set_cursor_icon(CursorIcon::ResizeHorizontal),
                Some(Hit::Edge(None, Some(_))) => ui.set_cursor_icon(CursorIcon::ResizeVertical),
                Some(Hit::Edge(a, b)) => ui.set_cursor_icon(match a == b {
                    true => CursorIcon::ResizeNeSw,
                    false => CursorIcon::ResizeNwSe,
                }),
                Some(Hit::Handle(..)) => ui.set_cursor_icon(CursorIcon::Grab),
                _ => {}
            }
        }
        if back.clicked() || back.secondary_clicked() || back.drag_started() {
            back.request_focus();
        }
        let clicked = back.interact_pointer_pos();
        if back.double_clicked()
            && let Some(at) = clicked
        {
            self.new_key(area, pane, &shown, at, hover);
        } else if back.clicked()
            && let Some(at) = clicked
        {
            let hit = self.hit_curves(area, pane, &shown, at);
            if !matches!(hit, Some(Hit::Handle(..) | Hit::Edge(..))) {
                let found = self.found_on_curves(hit);
                self.click(found, held.command, held.shift);
            }
        }
        if back.secondary_clicked()
            && let Some(hit @ Hit::Key(..)) = hover
        {
            let found = self.found_on_curves(Some(hit));
            if !self.chosen.holds(&found) {
                self.click(found, false, false);
            }
        }
        let menu = commands::on_items();
        let picked = context_menu(&back, &mut self.commands, &menu);
        if back.drag_started_by(PointerButton::Primary)
            && let Some(from) = ui.input(|input| input.pointer.press_origin())
        {
            self.begin_pull(area, pane, &shown, from, held);
        }
        self.pulled(ui, area, pane, &shown, pointer, &back);
        self.name_curve_keys(ui, area, pane, &shown, id);
        if ui.is_rect_visible(area) {
            self.paint_curves(ui, area, pane, &shown, hover);
            if back.has_focus() {
                let ring = Stroke::new(theme::size::FOCUS_RING, Palette::of(ui).focus);
                ui.painter()
                    .rect_stroke(area, 0.0, ring, StrokeKind::Inside);
            }
        }
        picked
    }

    /// Names in the colours of the curves, with a switch for each.
    fn legend(&mut self, ui: &mut Ui, area: Rect, pane: &mut CurvePane, all: &[CurveId]) {
        let p = Palette::of(ui);
        ui.painter().rect_filled(area, 0.0, p.panel);
        let mut child = ui.new_child(UiBuilder::new().max_rect(area).id_salt("legend"));
        child.shrink_clip_rect(area);
        let mut picked = None;
        let height = 20.0;
        ScrollArea::vertical()
            .id_salt("curve names")
            .auto_shrink([false, false])
            .show(&mut child, |ui| {
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                if all.is_empty() {
                    let text = "Choose tracks with keys to see their curves.";
                    let galley = ui.painter().layout(
                        text.to_owned(),
                        theme::body(),
                        p.text_weak,
                        area.width() - 16.0,
                    );
                    let at = area.min + vec2(8.0, 6.0);
                    ui.painter().galley(at, galley, p.text_weak);
                }
                for &id in all {
                    let film = self.document.now();
                    let name = film.curve_name(id);
                    let hidden = pane.hidden.contains(&id);
                    let size = vec2(ui.available_width(), height);
                    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
                    let row = ui.interact(rect, ui.scope_id().with(("curve", id)), Sense::CLICK);
                    let on = !self.chosen.keys.of(id).is_empty();
                    row.widget_info(|| {
                        let text = format!("{name} Curve");
                        WidgetInfo::selected(accesskit::Role::ListBoxOption, true, on, text)
                    });
                    (ui.ctx()).accesskit_node_builder(row.id, |node| node.set_selected(on));
                    if row.clicked() {
                        picked = Some((id, ui.input(|input| input.modifiers)));
                    }
                    if row.hovered() {
                        ui.painter().rect_filled(rect, 0.0, p.row_hover);
                    }
                    let ink = self.curve_ink(p, id, all);
                    let ink = if hidden { p.text_disabled } else { ink };
                    let swatch = pos2(rect.left() + 12.0, rect.center().y);
                    ui.painter().circle_filled(swatch, 4.0, ink);
                    let color = if hidden { p.text_disabled } else { p.text };
                    let galley = line(ui, &name, rect.width() - 46.0, color);
                    let at = pos2(rect.left() + 22.0, rect.center().y);
                    let at = Align2::LEFT_CENTER.anchor_size(at, galley.size());
                    ui.painter().galley(at.min, galley, color);
                    let eye = Rect::from_min_size(
                        pos2(rect.right() - 22.0, rect.top()),
                        vec2(20.0, height),
                    );
                    let button = ui.interact(eye, ui.scope_id().with(("hide", id)), Sense::CLICK);
                    let word = if hidden { "Show" } else { "Hide" };
                    let text = format!("{word} {name}");
                    let role = accesskit::Role::Button;
                    button.widget_info(|| WidgetInfo::labeled(role, true, &text));
                    let icon = if hidden { Icon::Hidden } else { Icon::Visible };
                    let place = Rect::from_center_size(eye.center(), Vec2::splat(12.0));
                    let ink = if button.hovered() {
                        p.text
                    } else {
                        p.text_weak
                    };
                    icon.paint(ui.painter(), place, ink);
                    if button.on_hover_text(text).clicked() {
                        match hidden {
                            true => pane.hidden.remove(&id),
                            false => pane.hidden.insert(id),
                        };
                    }
                }
            });
        if let Some((id, held)) = picked {
            let found = self.found_on_curves(Some(Hit::Line(id)));
            self.click(found, held.command, held.shift);
        }
    }

    /// Up and Down change the values of chosen keys, with Shift ten times as
    /// much. With Alt they zoom.
    fn lift(&mut self, ui: &Ui, pane: &mut CurvePane) {
        let count = |held, key| {
            let count = ui.input_mut(|input| input.count_and_consume_key(held, key));
            i32::try_from(count).unwrap_or(0)
        };
        let ways = |held| count(held, Key::ArrowUp) - count(held, Key::ArrowDown);
        let zoom = ways(Modifiers::ALT);
        if zoom != 0 {
            let middle = (pane.low + pane.high) / 2.0;
            pane.zoom_around(middle, 1.25_f64.powi(zoom));
        }
        let steps = ways(Modifiers::NONE) + ways(Modifiers::SHIFT) * 10;
        if steps != 0 && !self.chosen.keys.is_empty() {
            let by = step((pane.high - pane.low) / 200.0) * f64::from(steps);
            let keys = self.chosen.keys.clone();
            self.document.edit("Change Values", |film| {
                raise(film, &keys, pane, by);
                Ok(())
            });
        }
    }

    /// The wheel moves up and down, with Alt it zooms the values and with Ctrl
    /// the time. The middle button moves everything.
    fn look_at_curves(&mut self, ui: &Ui, area: Rect, back: &Response, pane: &mut CurvePane) {
        let per_point = (pane.high - pane.low) / f64::from(area.height());
        if back.dragged_by(PointerButton::Middle) {
            let way = back.drag_delta();
            self.view.start -= f64::from(way.x) / self.view.zoom;
            pane.low += f64::from(way.y) * per_point;
            pane.high += f64::from(way.y) * per_point;
        }
        let over = ui.input(|input| input.pointer.hover_pos());
        let Some(at) = over.filter(|at| area.contains(*at) && back.contains_pointer()) else {
            return;
        };
        let zoom = ui.input(studio_ui::egui::InputState::zoom_delta);
        if zoom != 1.0 {
            self.view.zoom_around(area, at.x, zoom.into());
            return;
        }
        let way = ui.input_mut(|input| std::mem::take(&mut input.smooth_scroll_delta));
        if ui.input(|input| input.modifiers.alt) {
            let by = f64::from((way.x + way.y) / 200.0).exp();
            pane.zoom_around(pane.height_at(area, at.y), by);
        } else {
            self.view.start -= f64::from(way.x) / self.view.zoom;
            pane.low += f64::from(way.y) * per_point;
            pane.high += f64::from(way.y) * per_point;
        }
    }

    // --- What is where -----------------------------------------------------

    fn spot(&self, area: Rect, pane: &CurvePane, id: CurveId, time: f64, value: f64) -> Pos2 {
        let x = self.view.x_of(area, self.times().frame(time));
        pos2(x, pane.y_of(area, pane.height(id, value)))
    }

    /// The keys of a curve that are in view.
    fn keys_in_view(&self, area: Rect, id: CurveId) -> std::ops::Range<usize> {
        let clock = self.times();
        let from = clock.seconds(self.view.time_at(area, area.left() - NEAR));
        let to = clock.seconds(self.view.time_at(area, area.right() + NEAR));
        let keys = self.film().curve(id).map_or(&[][..], |curve| &curve.0);
        let first = keys.partition_point(|key| f64::from(key.at) < from);
        let last = keys.partition_point(|key| f64::from(key.at) <= to);
        first..last.max(first)
    }

    /// The frame around several chosen keys.
    fn frame(&self, area: Rect, pane: &CurvePane, shown: &[CurveId]) -> Option<Rect> {
        if self.chosen.keys.len() < 2 {
            return None;
        }
        let mut frame = Rect::NOTHING;
        for &id in shown {
            let Some(curve) = self.film().curve(id) else {
                continue;
            };
            for key in self
                .chosen
                .keys
                .of(id)
                .iter()
                .filter_map(|at| curve.0.get(*at))
            {
                frame.extend_with(self.spot(area, pane, id, key.at.into(), key.value.into()));
            }
        }
        let wide = frame.width() > 1.0 || frame.height() > 1.0;
        (frame.is_finite() && wide).then(|| frame.expand(AWAY))
    }

    /// Handles are there for the chosen keys, if they are not too many.
    fn handles(&self, id: CurveId) -> impl Iterator<Item = (usize, Side, (f64, f64))> {
        let curve = self
            .film()
            .curve(id)
            .filter(|_| self.chosen.keys.len() <= 200);
        let keys = self.chosen.keys.of(id).iter().copied();
        curve.into_iter().flat_map(move |curve| {
            keys.clone().flat_map(move |at| {
                [Side::Start, Side::End]
                    .into_iter()
                    .filter_map(move |side| Some((at, side, handle(curve, at, side)?)))
            })
        })
    }

    fn hit_curves(&self, area: Rect, pane: &CurvePane, shown: &[CurveId], at: Pos2) -> Option<Hit> {
        let near = |place: Pos2| (place - at).length();
        let mut best: Option<(f32, Hit)> = None;
        let mut offer = |off: f32, hit: Hit| {
            if off <= NEAR && best.as_ref().is_none_or(|(least, _)| off < *least) {
                best = Some((off, hit));
            }
        };
        let film = self.film();
        for &id in shown {
            let Some(curve) = film.curve(id) else {
                continue;
            };
            for key in self.keys_in_view(area, id) {
                let place = curve.0[key];
                let place = self.spot(area, pane, id, place.at.into(), place.value.into());
                // Chosen ones come first, as they are on top.
                let on = self.chosen.keys.contains(id, key);
                offer(near(place) - if on { 0.5 } else { 0.0 }, Hit::Key(id, key));
            }
            for (key, side, (time, value)) in self.handles(id) {
                let place = self.spot(area, pane, id, time, value);
                offer(near(place) + 0.5, Hit::Handle(id, key, side));
            }
        }
        if let Some((_, hit)) = best {
            return Some(hit);
        }
        if let Some(frame) = self.frame(area, pane, shown) {
            let side = |at: f32, low: f32, high: f32| match () {
                () if (at - low).abs() <= 5.0 => Some(Side::Start),
                () if (at - high).abs() <= 5.0 => Some(Side::End),
                () => None,
            };
            let time = side(at.x, frame.left(), frame.right());
            // Upwards is more.
            let value = side(-at.y, -frame.bottom(), -frame.top());
            if frame.expand(5.0).contains(at) && (time.is_some() || value.is_some()) {
                return Some(Hit::Edge(time, value));
            }
        }
        let time = self.times().seconds(self.view.time_at(area, at.x));
        let lines = shown.iter().filter_map(|&id| {
            let curve = film.curve(id)?;
            // Along a steep part the nearest place is beside the pointer.
            let clock = self.times();
            let aside = clock.seconds(2.0 / self.view.zoom);
            let ys = [time - aside, time, time + aside].into_iter();
            let ys = ys
                .filter_map(|time| Some(self.spot(area, pane, id, time, curve.at(time)?.into()).y));
            let (low, high) = ys.fold((f32::MAX, f32::MIN), |(a, b), y| (a.min(y), b.max(y)));
            let off = (low - at.y).max(at.y - high).max(0.0);
            (off <= 5.0).then_some((off, id))
        });
        let line = lines.min_by(|a, b| a.0.total_cmp(&b.0));
        line.map(|(_, id)| Hit::Line(id))
    }

    fn found_on_curves(&self, hit: Option<Hit>) -> Chosen {
        let mut found = Chosen::default();
        match hit {
            Some(Hit::Key(id, at)) => found.keys.insert(id, at),
            Some(Hit::Line(id)) => {
                let count = self.film().curve(id).map_or(0, |curve| curve.0.len());
                found.keys.set(id, (0..count).collect());
            }
            _ => {}
        }
        found
    }

    /// A double click on a curve adds a key that leaves it as it is. Where only
    /// one curve is shown, it adds one anywhere.
    fn new_key(
        &mut self,
        area: Rect,
        pane: &CurvePane,
        shown: &[CurveId],
        at: Pos2,
        hit: Option<Hit>,
    ) {
        let clock = self.times();
        let mut time = clock.seconds(self.view.time_at(area, at.x)).max(0.0);
        if self.snap.on && self.snap.frames {
            time = clock.on_frame(time);
        }
        let time = clock.tidy(time);
        match (hit, shown) {
            (Some(Hit::Line(id)), _) if !self.film().is_curve_locked(id) => {
                self.edit("Add Key", |film, chosen| {
                    if let Some(at) = film.curve_mut(id).and_then(|curve| curve.add(time)) {
                        chosen.clear();
                        chosen.keys.insert(id, at);
                    }
                    Ok(())
                });
            }
            (None, [only]) => {
                let value = pane.value(*only, pane.height_at(area, at.y));
                self.set_keys("Add Key", time, &[(*only, value as f32)]);
            }
            _ => {}
        }
    }

    // --- Dragging ----------------------------------------------------------

    fn begin_pull(
        &mut self,
        area: Rect,
        pane: &mut CurvePane,
        shown: &[CurveId],
        from: Pos2,
        held: Modifiers,
    ) {
        let clock = self.times();
        let hit = self.hit_curves(area, pane, shown, from);
        let mut before = self.chosen.clone();
        let act = match hit {
            None => {
                if !held.command && !held.shift {
                    before.clear();
                }
                Act::Around
            }
            Some(Hit::Handle(curve, at, side)) => Act::Handle { curve, at, side },
            Some(Hit::Edge(time, value)) => Act::Stretch { time, value },
            Some(Hit::Key(..) | Hit::Line(_)) => {
                let mut found = self.found_on_curves(hit);
                found.keep(self.document.now());
                if found.is_empty() {
                    // It is locked.
                    return;
                }
                if !self.chosen.holds(&found) {
                    self.click(found, false, held.shift);
                }
                before = self.chosen.clone();
                Act::Move
            }
        };
        if act != Act::Around {
            // Only keys that are seen here move with them.
            before.items.clear();
        }
        let time = clock.seconds(self.view.time_at(area, from.x));
        pane.pull = Some(Pull {
            act,
            from: (time, pane.height_at(area, from.y)),
            start: self.film().clone(),
            targets: match act {
                Act::Around => Vec::new(),
                _ => self.targets(&before),
            },
            chosen: before,
            token: self.document.token(),
        });
    }

    fn pulled(
        &mut self,
        ui: &Ui,
        area: Rect,
        pane: &mut CurvePane,
        shown: &[CurveId],
        pointer: Option<Pos2>,
        back: &Response,
    ) {
        let Some(pull) = pane.pull.take() else {
            return;
        };
        if ui.input(|input| input.key_pressed(Key::Escape)) {
            ui.ctx().stop_dragging();
            if pull.act != Act::Around {
                self.document.take_back(pull.token);
            }
            self.chosen = pull.chosen;
            return;
        }
        let Some(at) = pointer else {
            return;
        };
        let held = ui.input(|input| input.modifiers);
        let to = (
            self.times().seconds(self.view.time_at(area, at.x)),
            pane.height_at(area, at.y),
        );
        match pull.act {
            Act::Around => {
                let mut found = pull.chosen.clone();
                found.add(&self.keys_between(pane, shown, pull.from, to));
                found.keep(self.document.now());
                self.chosen = found;
                self.tracks.clear();
            }
            Act::Move => self.move_keys(area, pane, &pull, at, to, held),
            Act::Handle { curve, at, side } => {
                let value = pane.value(curve, to.1);
                let start = &pull.start;
                self.document.change("Pull Handle", pull.token, |film| {
                    film.clone_from(start);
                    if let Some(curve) = film.curve_mut(curve) {
                        self::pull(curve, at, side, (to.0, value), held.alt, held.shift);
                    }
                    Ok(())
                });
            }
            Act::Stretch { time, value } => self.stretch_keys(pane, &pull, (time, value), to),
        }
        if back.dragged_by(PointerButton::Primary) {
            pane.pull = Some(pull);
        }
    }

    fn keys_between(
        &self,
        pane: &CurvePane,
        shown: &[CurveId],
        a: (f64, f64),
        b: (f64, f64),
    ) -> Chosen {
        let mut found = Chosen::default();
        let (from, to) = (a.0.min(b.0), a.0.max(b.0));
        let (low, high) = (a.1.min(b.1), a.1.max(b.1));
        for &id in shown {
            let keys = self.film().curve(id).map_or(&[][..], |curve| &curve.0);
            for (at, key) in keys.iter().enumerate() {
                let height = pane.height(id, key.value.into());
                let time = f64::from(key.at);
                if time >= from && time <= to && height >= low && height <= high {
                    found.keys.insert(id, at);
                }
            }
        }
        found
    }

    /// Shift keeps to one direction, and Ctrl to round values.
    fn move_keys(
        &mut self,
        area: Rect,
        pane: &CurvePane,
        pull: &Pull,
        pointer: Pos2,
        to: (f64, f64),
        held: Modifiers,
    ) {
        let clock = self.times();
        let (mut by, mut up) = (to.0 - pull.from.0, to.1 - pull.from.1);
        if held.shift {
            let from = pos2(
                self.view.x_of(area, clock.frame(pull.from.0)),
                pane.y_of(area, pull.from.1),
            );
            let way = pointer - from;
            match way.x.abs() > way.y.abs() {
                true => up = 0.0,
                false => by = 0.0,
            }
        }
        let start = &pull.start;
        let first = pull.chosen.keys.curves().next();
        let first = first.and_then(|(id, keys)| {
            let key = start.curve(id)?.0.get(*keys.first()?)?;
            Some(pane.height(id, key.value.into()))
        });
        if held.command
            && let Some(first) = first
        {
            let round = step((pane.high - pane.low) / 40.0);
            up = ((first + up) / round).round() * round - first;
        }
        if by != 0.0 {
            let keys = pull.chosen.keys.curves().flat_map(|(id, places)| {
                let keys = start.curve(id).map_or(&[][..], |curve| &curve.0);
                places.iter().filter_map(|at| keys.get(*at))
            });
            let anchors: Vec<f64> = keys.map(|key| key.at.into()).collect();
            by = self.snapped(&anchors, &pull.targets, by);
        }
        let mut now = pull.chosen.clone();
        let result = &mut now;
        let done = self.document.change("Move Keys", pull.token, |film| {
            film.clone_from(start);
            // Before keys change their places.
            raise(film, &pull.chosen.keys, pane, up);
            if by != 0.0 {
                *result = ops::shift(film, &pull.chosen, clock, by);
            }
            Ok(())
        });
        if done {
            self.chosen = now;
        }
    }

    fn stretch_keys(
        &mut self,
        pane: &CurvePane,
        pull: &Pull,
        sides: (Option<Side>, Option<Side>),
        to: (f64, f64),
    ) {
        let clock = self.times();
        let start = &pull.start;
        let (mut times, mut heights) = (Vec::new(), Vec::new());
        for (id, places) in pull.chosen.keys.curves() {
            let keys = start.curve(id).map_or(&[][..], |curve| &curve.0);
            for key in places.iter().filter_map(|at| keys.get(*at)) {
                times.push(f64::from(key.at));
                heights.push(pane.height(id, key.value.into()));
            }
        }
        // The other side stays, and the pointer pulls this one.
        let scale = |side: Option<Side>, all: Vec<f64>, by: f64, least: f64| {
            let (low, high) = extent(all.into_iter());
            let (stays, moves) = match side {
                Some(Side::Start) => (high, low),
                _ => (low, high),
            };
            let span = moves - stays;
            let by = match side.is_some() && span.abs() > 1e-9 {
                true => (span + by) / span,
                false => 1.0,
            };
            (stays, by.max(least))
        };
        let mut by = to.0 - pull.from.0;
        if let Some(side) = sides.0 {
            let ends = extent(times.iter().copied());
            let anchor = if side == Side::Start { ends.0 } else { ends.1 };
            by = self.snapped(&[anchor], &pull.targets, by);
        }
        let (around, wider) = scale(sides.0, times, by, 0.001);
        let (level, higher) = scale(sides.1, heights, to.1 - pull.from.1, f64::NEG_INFINITY);
        let mut now = pull.chosen.clone();
        let result = &mut now;
        let done = self.document.change("Stretch Keys", pull.token, |film| {
            film.clone_from(start);
            if higher != 1.0 {
                for (id, places) in pull.chosen.keys.curves() {
                    let mut one = Keys::default();
                    one.set(id, places.to_vec());
                    let level = pane.value(id, level);
                    ops::reshape(film, &one, higher, level * (1.0 - higher));
                }
            }
            if wider != 1.0 {
                *result = ops::stretch(film, &pull.chosen, clock, around, wider);
            }
            Ok(())
        });
        if done {
            self.chosen = now;
        }
    }

    // --- Names -------------------------------------------------------------

    fn name_curve_keys(
        &mut self,
        ui: &Ui,
        area: Rect,
        pane: &CurvePane,
        shown: &[CurveId],
        id: Id,
    ) {
        let clock = self.times();
        let film = self.document.now();
        let mut left = NAMED;
        let mut picked = None;
        let say = |place: Pos2, id: Id, name: String, value: String, on: bool| {
            let rect = Rect::from_center_size(place, Vec2::splat(KEY * 2.0)).intersect(area);
            if !rect.is_positive() {
                return false;
            }
            let node = ui.interact(rect, id, Sense::hover());
            let role = accesskit::Role::ListBoxOption;
            node.widget_info(|| WidgetInfo::selected(role, true, on, &name));
            let action = accesskit::Action::Click;
            ui.ctx().accesskit_node_builder(id, |node| {
                node.set_value(value.as_str());
                node.set_selected(on);
                node.add_action(action);
            });
            ui.input(|input| input.has_accesskit_action_request(id, action))
        };
        for &curve_id in shown {
            let Some(curve) = film.curve(curve_id) else {
                continue;
            };
            let label = film.curve_name(curve_id);
            for at in self.keys_in_view(area, curve_id) {
                let Some(rest) = left.checked_sub(1) else {
                    break;
                };
                left = rest;
                let key = curve.0[at];
                let place = self.spot(area, pane, curve_id, key.at.into(), key.value.into());
                let name = format!("{label} Curve Key {}", clock.text(key.at.into()));
                let on = self.chosen.keys.contains(curve_id, at);
                let id = id.with(("key", curve_id, key.at.to_bits()));
                if say(place, id, name, format!("{:.3}", key.value), on) {
                    picked = Some(Hit::Key(curve_id, at));
                }
            }
            for (at, side, (time, value)) in self.handles(curve_id) {
                let place = self.spot(area, pane, curve_id, time, value);
                let word = if side == Side::Start {
                    "Before"
                } else {
                    "After"
                };
                let time = clock.text(curve.0[at].at.into());
                let id = id.with(("handle", curve_id, at, word));
                let name = format!("{label} Handle {word} {time}");
                let _ = say(place, id, name, format!("{value:.3}"), false);
            }
        }
        if picked.is_some() {
            let found = self.found_on_curves(picked);
            self.click(found, false, false);
        }
    }

    // --- Painting ----------------------------------------------------------

    fn paint_curves(
        &self,
        ui: &Ui,
        area: Rect,
        pane: &CurvePane,
        shown: &[CurveId],
        hover: Option<Hit>,
    ) {
        let p = Palette::of(ui);
        let painter = ui.painter().with_clip_rect(area);
        painter.rect_filled(area, 0.0, p.field);
        let clock = self.times();
        let x = |time: f64| self.view.x_of(area, clock.frame(time));
        let end = x(self.length()).max(area.left());
        let outside = Rect::from_x_y_ranges(end..=area.right(), area.y_range());
        if outside.is_positive() {
            painter.rect_filled(outside, 0.0, p.window);
        }
        let faint = Stroke::new(1.0, p.border.gamma_multiply(0.5));
        let (every, _) = self
            .view
            .steps(clock.whole_rate(), self.ruler_label_width(&painter));
        let first = (self.view.start / every as f64).floor() as i64;
        let last = (self.view.time_at(area, area.right()) / every as f64).ceil() as i64;
        for line in first.max(0)..=last {
            let x = self.view.x_of(area, (line * every) as f64);
            painter.vline(painter.round_to_pixel_center(x), area.y_range(), faint);
        }
        let span = pane.high - pane.low;
        let every = step(span / f64::from(area.height()) * 32.0);
        let (first, last) = ((pane.low / every).ceil(), (pane.high / every).floor());
        for line in 0..=((last - first).max(-1.0) as i64) {
            let height = (first + line as f64) * every;
            let y = painter.round_to_pixel_center(pane.y_of(area, height));
            let zero = height.abs() < every * 1e-6;
            let ink = p.border.gamma_multiply(if zero { 1.4 } else { 0.5 });
            painter.hline(area.x_range(), y, Stroke::new(1.0, ink));
            // In their own sizes all have other values here.
            if !pane.own_size {
                let decimals = (-every.log10().floor()).clamp(0.0, 6.0) as usize;
                let text = format!("{height:.decimals$}");
                let at = pos2(area.left() + 4.0, y - 1.0);
                painter.text(at, Align2::LEFT_BOTTOM, text, theme::small(), p.text_weak);
            }
        }
        let film = self.film();
        for &id in shown.iter().filter(|_| !self.kept.is_empty()) {
            let Some(old) = self.kept.get(&RowId::Curve(id).key(film)) else {
                continue;
            };
            let ink = self.curve_ink(p, id, shown).gamma_multiply(0.45);
            let points = self.way(area, pane, id, old);
            painter.extend(Shape::dashed_line(
                &points,
                Stroke::new(1.25, ink),
                4.0,
                3.0,
            ));
        }
        for &id in shown {
            let Some(curve) = film.curve(id) else {
                continue;
            };
            let ink = self.curve_ink(p, id, shown);
            let ink = if film.is_curve_off(id) {
                ink.gamma_multiply(0.4)
            } else {
                ink
            };
            let lit = hover == Some(Hit::Line(id)) || !self.chosen.keys.of(id).is_empty();
            let stroke = Stroke::new(if lit { 2.0 } else { 1.25 }, ink);
            let points = self.way(area, pane, id, curve);
            painter.add(Shape::line(points, stroke));
        }
        if let Some(frame) = self.frame(area, pane, shown) {
            let stroke = Stroke::new(1.0, p.accent.gamma_multiply(0.7));
            painter.rect_stroke(frame, 0.0, stroke, StrokeKind::Middle);
            let (a, b, c) = (frame.left(), frame.center().x, frame.right());
            let (d, e, f) = (frame.top(), frame.center().y, frame.bottom());
            for (x, y) in [
                (a, d),
                (b, d),
                (c, d),
                (a, e),
                (c, e),
                (a, f),
                (b, f),
                (c, f),
            ] {
                let grip = Rect::from_center_size(pos2(x, y), Vec2::splat(6.0));
                painter.rect(grip, 0.0, p.panel, stroke, StrokeKind::Middle);
            }
        }
        for &id in shown {
            if let Some(curve) = film.curve(id) {
                let ink = self.curve_ink(p, id, shown);
                self.paint_curve_keys(p, &painter, area, pane, (id, curve), ink, hover);
            }
        }
        if let Some(pull) = &pane.pull
            && pull.act == Act::Around
            && let Some(to) = ui.input(|input| input.pointer.latest_pos())
        {
            let from = pos2(x(pull.from.0), pane.y_of(area, pull.from.1));
            let around = Rect::from_two_pos(from, to);
            painter.rect_filled(around, 0.0, p.accent.gamma_multiply(0.12));
            painter.rect_stroke(around, 0.0, Stroke::new(1.0, p.accent), StrokeKind::Inside);
        }
        self.paint_times(p, &painter, area);
        self.paint_words(p, &painter, area, pane);
    }

    /// What the pulled key says, beside it.
    fn paint_words(&self, p: &Palette, painter: &Painter, area: Rect, pane: &CurvePane) {
        let film = self.film();
        let Some(pull) = pane.pull.as_ref().filter(|pull| pull.act != Act::Around) else {
            return;
        };
        let (id, at) = match pull.act {
            Act::Handle { curve, at, .. } => (curve, at),
            _ => match self.chosen.keys.iter().next() {
                Some(first) => first,
                None => return,
            },
        };
        let Some(key) = film.curve(id).and_then(|curve| curve.0.get(at)) else {
            return;
        };
        let place = self.spot(area, pane, id, key.at.into(), key.value.into());
        let text = format!("{}   {:.3}", self.times().text(key.at.into()), key.value);
        let galley = painter.layout_no_wrap(text, theme::small(), p.text);
        let size = galley.size() + vec2(8.0, 4.0);
        let corner = area.max - size - Vec2::splat(2.0);
        let at = (place + vec2(10.0, -26.0))
            .max(area.min + Vec2::splat(2.0))
            .min(corner);
        painter.rect(
            Rect::from_min_size(at, size),
            3.0,
            p.panel,
            Stroke::new(1.0, p.border),
            StrokeKind::Inside,
        );
        painter.galley(at + vec2(4.0, 2.0), galley, p.text);
    }

    /// The points of a curve on the screen. Where keys are closer together than
    /// points, the lowest and the highest are there.
    fn way(&self, area: Rect, pane: &CurvePane, id: CurveId, curve: &Curve) -> Vec<Pos2> {
        const WIDE: f32 = 3.0;
        let clock = self.times();
        let time_at = |x: f32| clock.seconds(self.view.time_at(area, x));
        let mut points = Vec::new();
        let mut key = (curve.0).partition_point(|key| f64::from(key.at) <= time_at(area.left()));
        let mut x = area.left();
        while x <= area.right() + WIDE {
            let value = curve.at(time_at(x));
            points.extend(value.map(|value| self.spot(area, pane, id, time_at(x), value.into())));
            x += WIDE;
            let next = time_at(x);
            let first = key;
            while curve.0.get(key).is_some_and(|key| f64::from(key.at) < next) {
                key += 1;
            }
            if key - first <= 3 {
                for at in first..key {
                    let new = curve.0[at];
                    let before = at.checked_sub(1).map(|at| curve.0[at]);
                    // One that holds goes up or down all at once.
                    let before = before.filter(|before| before.ease.then() == Some(Then::Hold));
                    for value in before.map(|key| key.value).into_iter().chain([new.value]) {
                        points.push(self.spot(area, pane, id, new.at.into(), value.into()));
                    }
                }
            } else {
                let keys = curve.0[first..key].iter().map(|key| f64::from(key.value));
                let (low, high) = extent(keys);
                points.push(self.spot(area, pane, id, time_at(x - WIDE), low));
                points.push(self.spot(area, pane, id, time_at(x - WIDE), high));
            }
        }
        points
    }

    #[expect(clippy::too_many_arguments, reason = "all of them are about one curve")]
    fn paint_curve_keys(
        &self,
        p: &Palette,
        painter: &Painter,
        area: Rect,
        pane: &CurvePane,
        (id, curve): (CurveId, &Curve),
        ink: Color32,
        hover: Option<Hit>,
    ) {
        let edge = Stroke::new(1.0, p.field);
        for (at, side, (time, value)) in self.handles(id) {
            let key = curve.0[at];
            let from = self.spot(area, pane, id, key.at.into(), key.value.into());
            let to = self.spot(area, pane, id, time, value);
            let lit = hover == Some(Hit::Handle(id, at, side));
            let ink = if lit { p.text } else { p.text_weak };
            painter.line_segment([from, to], Stroke::new(1.0, ink));
            let own = matches!(key.ease, Ease::Free { .. } | Ease::Into { .. });
            let fill = if own { ink } else { p.field };
            painter.circle(to, 3.0, fill, Stroke::new(1.0, ink));
        }
        let mut last = Pos2::new(f32::NEG_INFINITY, 0.0);
        for at in self.keys_in_view(area, id) {
            let key = curve.0[at];
            let place = self.spot(area, pane, id, key.at.into(), key.value.into());
            let on = self.chosen.keys.contains(id, at);
            if !on && (place - last).length() < 3.0 {
                continue;
            }
            last = place;
            let lit = hover == Some(Hit::Key(id, at));
            let size = if on || lit { KEY + 1.0 } else { KEY };
            let line = if on { Stroke::new(2.0, p.text) } else { edge };
            let fill = if on { p.accent } else { ink };
            match Way::of(key.ease) {
                Way::Smooth | Way::Hand => {
                    painter.circle(place, size, fill, line);
                }
                Way::Linear | Way::Hold => {
                    let square = Rect::from_center_size(place, Vec2::splat(size * 1.8));
                    painter.rect(square, 1.0, fill, line, StrokeKind::Middle);
                }
            }
        }
    }
}

/// Moves values of keys up by a height on the screen, which can be another
/// amount for each curve.
fn raise(film: &mut Film, keys: &Keys, pane: &CurvePane, by: f64) {
    if by == 0.0 {
        return;
    }
    for (id, places) in keys.curves() {
        let mut one = Keys::default();
        one.set(id, places.to_vec());
        let span = pane.sizes.get(&id).map_or(1.0, |(_, span)| *span);
        ops::reshape(film, &one, 1.0, by * span);
    }
}

#[cfg(test)]
mod tests {
    use sequence::Key as CurveKey;

    use super::*;

    #[test]
    fn steps_are_round() {
        for (least, wanted) in [
            (0.3, 0.5),
            (1.0, 1.0),
            (1.1, 2.0),
            (6.0, 10.0),
            (0.011, 0.02),
        ] {
            assert!(
                (step(least) - wanted).abs() < 1e-9,
                "{least}: {}",
                step(least)
            );
        }
    }

    #[test]
    fn a_handle_goes_where_it_is_pulled() {
        let keys = [(0.0, 0.0), (1.0, 2.0), (2.0, 0.0)];
        let mut curve = Curve::new(keys.map(|(at, value)| CurveKey::new(at, value)).to_vec());
        pull(&mut curve, 1, Side::End, (1.5, 3.0), false, false);
        let near = |a: (f64, f64), b: (f64, f64)| {
            assert!(
                (a.0 - b.0).abs() < 1e-5 && (a.1 - b.1).abs() < 1e-5,
                "{a:?} {b:?}"
            );
        };
        near(handle(&curve, 1, Side::End).unwrap(), (1.5, 3.0));
        // The other one is in line with it.
        let (time, value) = handle(&curve, 1, Side::Start).unwrap();
        near(((value - 2.0) / (time - 1.0), 0.0), (2.0, 0.0));
        pull(&mut curve, 1, Side::Start, (0.5, 2.5), true, false);
        near(handle(&curve, 1, Side::End).unwrap(), (1.5, 3.0));
        near(handle(&curve, 1, Side::Start).unwrap(), (0.5, 2.5));
        // They are not in line any more, and stay so.
        pull(&mut curve, 1, Side::End, (1.2, 9.0), false, true);
        near(handle(&curve, 1, Side::End).unwrap(), (1.2, 2.0));
        near(handle(&curve, 1, Side::Start).unwrap(), (0.5, 2.5));
        // Before a key that is linear a handle can be pulled, and the line stays one.
        curve.go_on(1, Then::Linear);
        assert_eq!(handle(&curve, 1, Side::End), None);
        pull(&mut curve, 1, Side::Start, (0.6, 1.0), false, false);
        near(handle(&curve, 1, Side::Start).unwrap(), (0.6, 1.0));
        near((1.5, curve.at(1.5).unwrap().into()), (1.5, 1.0));
        // The ends have only one, and it cannot go past the next key.
        assert_eq!(handle(&curve, 0, Side::Start), None);
        pull(&mut curve, 0, Side::End, (5.0, 1.0), false, false);
        near(handle(&curve, 0, Side::End).unwrap(), (1.0, 1.0));
    }
}
