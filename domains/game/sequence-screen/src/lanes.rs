//! What lies on the tracks, over time.

use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::f32::consts::{FRAC_PI_4, SQRT_2};
use std::sync::Arc;

use live_link::level_document::AssetKind;
use sequence::{Blend, ClipDef, Ease, Fill, RoleTrack, Track};
use studio_ui::controls::drag;
use studio_ui::controls::menu::context_menu;
use studio_ui::controls::property::AssetDrag;
use studio_ui::egui::epaint::RectShape;
use studio_ui::egui::{EventFilter, Painter, StrokeKind, WidgetInfo};
use studio_ui::{
    Align2, Color32, CursorIcon, Icon, Id, Key, Palette, PointerButton, Pos2, Rect, Response,
    Sense, Shape, Stroke, Ui, Vec2, accesskit, pos2, theme, vec2,
};

use crate::film::{Chosen, Film, Item, Kind};
use crate::ops::{self, Side, Way};
use crate::others::{self, Others};
use crate::rows::{HEIGHT, Row, RowId};
use crate::time::meet;
use crate::{SequenceScreen, commands};

/// How near to an edge the pointer takes hold of it, in points.
const EDGE: f32 = 6.0;
/// Items narrower than this can only be moved.
const NARROW: f32 = 20.0;
/// How far something jumps to meet something else, in points.
const REACH: f64 = 7.0;
/// Keys closer together than this are drawn as one.
const TOGETHER: f32 = 5.0;
/// Keys closer together than this have no name of their own.
const APART: f32 = 8.0;
/// Size of a key.
const KEY: f32 = 5.0;

/// What a drag on the timeline does. All begin again from the same film in every
/// frame, so that nothing adds up.
pub(crate) enum Drag {
    /// A rectangle, from its first corner: a time and a height in the list.
    Around { from: (f64, f32), before: Chosen },
    Items {
        /// Where the pointer took hold.
        grabbed: f64,
        act: Act,
        start: Box<Film>,
        chosen: Chosen,
        /// Ends of items that do not say so themselves.
        ends: BTreeMap<Item, f64>,
        /// Times that things jump to.
        targets: Vec<f64>,
        token: u64,
        /// Copies are moved, and what they are copies of stays.
        copies: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Act {
    Move,
    Trim(Side),
    /// Of one item.
    Retime(Item, Side),
    Blend(Item, Side),
}

pub struct Lanes {
    pub id: Option<Id>,
    /// Where the timeline is.
    pub area: Rect,
    /// Where the properties are.
    pub details: Option<Rect>,
    /// How far the list is scrolled, in points.
    pub scroll: f32,
    pub(crate) drag: Option<Drag>,
    /// Commands from outside that wait for the next frame.
    pub waiting: Vec<&'static str>,
    pub copied: Option<Film>,
    pub pasted: Option<String>,
}

impl Default for Lanes {
    fn default() -> Self {
        Self {
            id: None,
            // It has a size before the first frame, too.
            area: Rect::from_min_size(Pos2::ZERO, vec2(800.0, 300.0)),
            details: None,
            scroll: 0.0,
            drag: None,
            waiting: Vec::new(),
            copied: None,
            pasted: None,
        }
    }
}

/// What is under the pointer.
#[derive(Clone, Debug, PartialEq)]
enum Hit {
    Item(Item),
    Edge(Item, Side),
    /// The place at which a clip begins to blend.
    Blend(Item, Side),
    Key(RowId, f32),
}

/// An item as it is drawn.
#[derive(Clone, Copy)]
pub(crate) struct Block {
    pub item: Item,
    pub rect: Rect,
    /// Seconds.
    pub from: f64,
    pub to: f64,
    /// Whether it has two edges, or only a place.
    pub long: bool,
}

/// The colour of things of a kind.
pub(crate) fn ink(p: &Palette, kind: Kind) -> Color32 {
    match kind {
        Kind::Clip => p.axis[2],
        Kind::Hold => p.axis[3],
        Kind::Cut => p.axis[1],
        Kind::Shot => p.warning,
        Kind::Sound => p.success,
        Kind::Mark => p.axis[0],
        Kind::Line => p.accent,
        Kind::Note => p.warning,
    }
}

pub(crate) fn color_of([r, g, b]: [f32; 3]) -> Color32 {
    let part = |v: f32| studio_ui::egui::ecolor::gamma_u8_from_linear_f32(v.clamp(0.0, 1.0));
    Color32::from_rgb(part(r), part(g), part(b))
}

/// Takes the keys that would move the keyboard to another control.
pub(crate) fn keep_arrows(ui: &Ui, id: Id) {
    let filter = EventFilter {
        horizontal_arrows: true,
        vertical_arrows: true,
        ..EventFilter::default()
    };
    ui.memory_mut(|memory| memory.set_focus_lock_filter(id, filter));
}

impl SequenceScreen {
    /// Where an item is on the screen. `None` if it is outside.
    pub(crate) fn block(&self, area: Rect, row: &Row, item: Item) -> Option<Block> {
        let film = self.film();
        let clock = self.times();
        let from = f64::from(film.at(item)?);
        let x = |time: f64| self.view.x_of(area, clock.frame(time));
        let left = x(from);
        if left > area.right() + 200.0 {
            return None;
        }
        let end = self.end_of(item);
        let to = end.unwrap_or(from);
        let long = end.is_some();
        let lane = self.layout.lane_of.get(&item).copied().unwrap_or(0);
        let top = area.top() + row.top - self.lanes.scroll + lane as f32 * HEIGHT + 1.0;
        let right = if long {
            x(to).max(left + 3.0)
        } else {
            // A flag with its name on it.
            left + (14.0 + self.film().words(item)?.chars().count() as f32 * 6.0).min(120.0)
        };
        let rect = Rect::from_min_max(pos2(left, top), pos2(right, top + HEIGHT - 3.0));
        (rect.right() >= area.left()).then_some(Block {
            item,
            rect,
            from,
            to,
            long,
        })
    }

    /// The tracks that are in view.
    pub(crate) fn visible_rows(&self, area: Rect) -> std::ops::Range<usize> {
        let rows = &self.layout.rows;
        let (top, bottom) = (self.lanes.scroll, self.lanes.scroll + area.height());
        let first = rows.partition_point(|row| row.bottom() <= top);
        let last = rows.partition_point(|row| row.top < bottom);
        first..last.max(first)
    }

    pub(crate) fn row_at(&self, area: Rect, y: f32) -> Option<&Row> {
        let y = y - area.top() + self.lanes.scroll;
        let rows = &self.layout.rows;
        let at = rows.partition_point(|row| row.bottom() <= y);
        rows.get(at).filter(|row| row.top <= y)
    }

    fn hit(&mut self, area: Rect, at: Pos2) -> Option<Hit> {
        let row = self.row_at(area, at.y)?.clone();
        let film = self.film();
        // The last one is on top.
        let items: Vec<Item> = row.id.items(film).collect();
        for item in items.into_iter().rev() {
            let Some(block) = self.block(area, &row, item) else {
                continue;
            };
            if !block.rect.expand2(vec2(2.0, 1.0)).contains(at) {
                continue;
            }
            if block.long && block.rect.width() > NARROW {
                if let Some(side) = self.blend_at(area, &block, at) {
                    return Some(Hit::Blend(item, side));
                }
                if at.x < block.rect.left() + EDGE {
                    return Some(Hit::Edge(item, Side::Start));
                }
                if at.x > block.rect.right() - EDGE && item.kind != Kind::Cut {
                    return Some(Hit::Edge(item, Side::End));
                }
            }
            return Some(Hit::Item(item));
        }
        let clock = self.times();
        let times = self.key_times(&row.id);
        let time = clock.seconds(self.view.time_at(area, at.x)) as f32;
        let next = times.partition_point(|at| *at < time);
        let near = [next.checked_sub(1), Some(next)].into_iter().flatten();
        let near = near.filter_map(|at| times.get(at)).map(|&key| {
            let x = self.view.x_of(area, clock.frame(key.into()));
            ((x - at.x).abs(), key)
        });
        let (off, key) = near.min_by(|a, b| a.0.total_cmp(&b.0))?;
        (off <= KEY + 2.0).then_some(Hit::Key(row.id, key))
    }

    /// Seconds of the ramps of a clip.
    fn blends(&self, item: Item) -> Option<[f32; 2]> {
        let clip = self.film().roles.get(item.role)?.clips.get(item.at)?;
        (item.kind == Kind::Clip).then_some([clip.blend_in, clip.blend_out])
    }

    /// Whether the pointer is on one of the two points at the top of a clip that
    /// say how long it blends.
    fn blend_at(&self, area: Rect, block: &Block, at: Pos2) -> Option<Side> {
        let blends = self.blends(block.item)?;
        if at.y > block.rect.top() + 8.0 {
            return None;
        }
        let places = self.blend_places(area, block, blends);
        let near = |x: f32| (at.x - x).abs() <= EDGE;
        match places {
            [a, _] if near(a) => Some(Side::Start),
            [_, b] if near(b) => Some(Side::End),
            _ => None,
        }
    }

    fn blend_places(&self, area: Rect, block: &Block, blends: [f32; 2]) -> [f32; 2] {
        let clock = self.times();
        let x = |time: f64| self.view.x_of(area, clock.frame(time));
        // Without any they are a little inside, away from the edges.
        let inside = 9.0_f32.min(block.rect.width() / 3.0);
        let [a, b] = blends.map(f64::from);
        [
            x(block.from + a).max(block.rect.left() + inside),
            x(block.to - b).min(block.rect.right() - inside),
        ]
    }

    /// Everything that is where `hit` is.
    fn found(&self, hit: &Hit) -> Chosen {
        match hit {
            Hit::Item(item) | Hit::Edge(item, _) | Hit::Blend(item, _) => Chosen::item(*item),
            Hit::Key(row, at) => self.keys_at(row, *at),
        }
    }

    /// Times that something which is dragged can jump to. `without` does not
    /// count.
    pub(crate) fn targets(&self, without: &Chosen) -> Vec<f64> {
        let mut times = Vec::new();
        let film = self.film();
        if self.snap.on && self.snap.playhead {
            times.push(self.time);
        }
        if self.snap.on && self.snap.things {
            times.extend([0.0, self.length()]);
            times.extend(self.range.into_iter().flat_map(|(a, b)| [a, b]));
            for item in film.items(&Kind::ALL) {
                if !without.items.contains(&item) {
                    times.extend(film.at(item).map(f64::from));
                    times.extend(self.end_of(item));
                }
            }
            for id in film.curves() {
                let chosen = without.keys.of(id);
                let keys = film.curve(id).map_or(&[][..], |curve| &curve.0);
                let others = keys.iter().enumerate();
                let others = others.filter(|(at, _)| chosen.binary_search(at).is_err());
                times.extend(others.map(|(_, key)| f64::from(key.at)));
            }
        }
        times.sort_by(f64::total_cmp);
        times.dedup();
        times
    }

    /// How far to move `anchors` when the pointer moved by `by` seconds.
    pub(crate) fn snapped(&mut self, anchors: &[f64], targets: &[f64], by: f64) -> f64 {
        let clock = self.times();
        if !self.snap.on {
            return by;
        }
        let reach = clock.seconds(REACH / self.view.zoom);
        if let Some((by, place)) = meet(anchors, targets, by, reach) {
            self.guide = Some(place);
            return by;
        }
        match anchors.first() {
            Some(first) if self.snap.frames => clock.on_frame(first + by) - first,
            _ => by,
        }
    }

    /// Shows the tracks over time and lets the pointer and the keyboard work on
    /// them. Says which command was picked from the menu.
    pub(crate) fn show_lanes(&mut self, ui: &mut Ui, area: Rect) -> Option<&'static str> {
        let id = ui.make_persistent_id("cutscene lanes");
        self.lanes.id = Some(id);
        self.lanes.area = area;
        let back = ui.interact(area, id, Sense::click_and_drag());
        back.widget_info(|| WidgetInfo::labeled(accesskit::Role::Canvas, true, "Timeline"));
        if back.has_focus() {
            keep_arrows(ui, id);
        }
        self.look_around(ui, area, &back);

        let pointer = ui.input(|input| input.pointer.latest_pos());
        let held = ui.input(|input| input.modifiers);
        let hovered = back.hovered() || back.dragged();
        let over = pointer.filter(|at| hovered && area.contains(*at));
        let hover = over.and_then(|at| self.hit(area, at));
        if self.lanes.drag.is_none() {
            match &hover {
                Some(Hit::Edge(..)) => ui.set_cursor_icon(CursorIcon::ResizeHorizontal),
                Some(Hit::Blend(..)) => ui.set_cursor_icon(CursorIcon::ResizeColumn),
                _ => {}
            }
        }
        if back.clicked() || back.secondary_clicked() || back.drag_started() {
            ui.memory_mut(|memory| memory.request_focus(id));
        }
        if back.double_clicked()
            && let Some(at) = back.interact_pointer_pos()
        {
            self.open_or_add(area, at, hover.as_ref());
        } else if back.clicked()
            && let Some(at) = back.interact_pointer_pos()
        {
            let hit = self.hit(area, at);
            let found = hit.map(|hit| self.found(&hit)).unwrap_or_default();
            self.click(found, held.command, held.shift);
        }
        if back.secondary_clicked()
            && let Some(at) = back.interact_pointer_pos()
            && let Some(hit) = self.hit(area, at)
        {
            let found = self.found(&hit);
            if !self.chosen.holds(&found) {
                self.click(found, false, false);
            }
        }
        let menu = commands::on_items();
        let picked = context_menu(&back, &mut self.commands, &menu);
        if back.drag_started_by(PointerButton::Primary)
            && let Some(from) = ui.input(|input| input.pointer.press_origin())
        {
            self.begin(area, from, held);
        }
        self.dragged(ui, area, pointer, &back);
        self.dropped(ui, area, &back);
        self.name_things(ui, area, id);

        if ui.is_rect_visible(area) {
            self.paint_lanes(ui, area, hover.as_ref());
            if back.has_focus() {
                let ring = Stroke::new(theme::size::FOCUS_RING, Palette::of(ui).focus);
                let inside = StrokeKind::Inside;
                ui.painter().rect_stroke(area, 0.0, ring, inside);
            }
        }
        picked
    }

    /// The wheel scrolls the list, with Shift it scrolls in time and with Ctrl it
    /// zooms at the pointer. The middle button moves everything.
    fn look_around(&mut self, ui: &Ui, area: Rect, back: &Response) {
        if back.dragged_by(PointerButton::Middle) {
            let way = back.drag_delta();
            self.view.start -= f64::from(way.x) / self.view.zoom;
            self.lanes.scroll -= way.y;
        }
        let over = ui.input(|input| input.pointer.hover_pos());
        if let Some(at) = over.filter(|at| area.contains(*at) && back.contains_pointer()) {
            let zoom = ui.input(studio_ui::egui::InputState::zoom_delta);
            if zoom != 1.0 {
                self.view.zoom_around(area, at.x, zoom.into());
            }
            let way = ui.input_mut(|input| std::mem::take(&mut input.smooth_scroll_delta));
            if zoom == 1.0 {
                self.lanes.scroll -= way.y;
                self.view.start -= f64::from(way.x) / self.view.zoom;
            }
        }
        // At an edge, a drag goes on.
        if self.lanes.drag.is_some()
            && let Some(at) = ui.input(|input| input.pointer.latest_pos())
        {
            let beyond = |at: f32, low: f32, high: f32| (at - high).max(0.0) - (low - at).max(0.0);
            let speed = vec2(
                beyond(at.x, area.left() + 8.0, area.right() - 8.0),
                beyond(at.y, area.top() + 8.0, area.bottom() - 8.0),
            );
            if speed != Vec2::ZERO {
                let passed = ui.input(|input| input.stable_dt).min(0.1) * 12.0;
                let speed = speed.clamp(vec2(-60.0, -60.0), vec2(60.0, 60.0)) * passed;
                self.view.start += f64::from(speed.x) / self.view.zoom;
                self.lanes.scroll += speed.y;
                ui.request_repaint();
            }
        }
        let clock = self.times();
        let shown = f64::from(area.width()) / self.view.zoom;
        // Some room before the beginning, and nothing far after the end.
        let last = clock.frame(self.length().max(1.0)) + shown * 0.75;
        let first = -24.0 / self.view.zoom;
        self.view.start = self.view.start.min(last - shown * 0.25).max(first);
        let all = self.layout.rows.last().map_or(0.0, Row::bottom) + 8.0;
        let most = (all - area.height()).max(0.0);
        self.lanes.scroll = self.lanes.scroll.clamp(0.0, most);
    }

    /// Shift adds to what is chosen, Ctrl adds or takes away.
    pub(crate) fn click(&mut self, mut found: Chosen, toggles: bool, adds: bool) {
        found.keep(self.document.now());
        if !toggles && !adds {
            return self.choose(found);
        }
        let mut all = self.chosen.clone();
        if toggles && !found.is_empty() && all.holds(&found) {
            all.take_away(&found);
        } else {
            all.add(&found);
        }
        self.choose(all);
    }

    /// A double click opens a shot, and puts a key or a cut where there is none.
    fn open_or_add(&mut self, area: Rect, at: Pos2, hit: Option<&Hit>) {
        if let Some(Hit::Item(item) | Hit::Edge(item, _) | Hit::Blend(item, _)) = hit {
            if item.kind == Kind::Shot {
                self.choose(Chosen::item(*item));
                self.lanes.waiting.push("open_shot");
            }
            return;
        }
        let Some(row) = self.row_at(area, at.y).map(|row| row.id.clone()) else {
            return;
        };
        if hit.is_some() {
            return;
        }
        let clock = self.times();
        let mut time = clock.seconds(self.view.time_at(area, at.x)).max(0.0);
        if self.snap.on && self.snap.frames {
            time = clock.on_frame(time);
        }
        let film = self.film();
        let curves = row.curves(film);
        let new: Vec<_> = (curves.into_iter())
            .filter_map(|id| Some((id, film.curve(id)?.at(time)?)))
            .collect();
        if !new.is_empty() {
            self.set_keys("Add Key", clock.tidy(time), &new);
            return;
        }
        let command = match row {
            // Without any keys there is nothing to add one to.
            RowId::Own(Track::Fade | Track::Bars) => "key",
            _ => match crate::list::add_command(&row) {
                Some(command) => command,
                None => return,
            },
        };
        self.chosen.clear();
        self.tracks = [row].into();
        self.go(time);
        self.lanes.waiting.push(command);
    }

    // --- Dragging ----------------------------------------------------------

    fn begin(&mut self, area: Rect, from: Pos2, held: studio_ui::Modifiers) {
        let clock = self.times();
        let grabbed = clock.seconds(self.view.time_at(area, from.x));
        let Some(hit) = self.hit(area, from) else {
            let height = from.y - area.top() + self.lanes.scroll;
            let keeps = held.command || held.shift;
            self.lanes.drag = Some(Drag::Around {
                from: (grabbed, height),
                before: if keeps {
                    self.chosen.clone()
                } else {
                    Chosen::default()
                },
            });
            return;
        };
        let mut found = self.found(&hit);
        found.keep(self.document.now());
        if found.is_empty() {
            // It is locked.
            return;
        }
        if !self.chosen.holds(&found) {
            self.click(found, false, held.shift);
        }
        let act = match hit {
            Hit::Edge(item, side)
                if held.command && matches!(item.kind, Kind::Clip | Kind::Shot) =>
            {
                Act::Retime(item, side)
            }
            Hit::Edge(_, side) => Act::Trim(side),
            Hit::Blend(item, side) => Act::Blend(item, side),
            Hit::Item(_) | Hit::Key(..) => Act::Move,
        };
        self.begin_act(act, grabbed, held.alt && act == Act::Move);
    }

    pub(crate) fn begin_act(&mut self, act: Act, grabbed: f64, copies: bool) {
        let chosen = match act {
            // Keys have no edges.
            Act::Trim(_) => Chosen {
                items: self.chosen.items.clone(),
                ..Chosen::default()
            },
            Act::Retime(item, _) | Act::Blend(item, _) => Chosen::item(item),
            Act::Move => self.chosen.clone(),
        };
        let film = self.film();
        let ends = film.items(&Kind::ALL);
        let ends = ends.filter(|&item| film.length(item).is_none());
        let ends = ends.filter_map(|item| Some((item, self.end_of(item)?)));
        self.lanes.drag = Some(Drag::Items {
            grabbed,
            act,
            targets: match copies {
                true => self.targets(&Chosen::default()),
                false => self.targets(&chosen),
            },
            ends: ends.collect(),
            start: Box::new(film.clone()),
            chosen,
            token: self.document.token(),
            copies,
        });
    }

    fn dragged(&mut self, ui: &Ui, area: Rect, pointer: Option<Pos2>, back: &Response) {
        let Some(mut drag) = self.lanes.drag.take() else {
            return;
        };
        if ui.input(|input| input.key_pressed(Key::Escape)) {
            ui.ctx().stop_dragging();
            match drag {
                Drag::Around { before, .. } => self.choose(before),
                Drag::Items { token, chosen, .. } => {
                    self.document.take_back(token);
                    self.chosen = chosen;
                }
            }
            return;
        }
        let Some(at) = pointer else {
            return;
        };
        let clock = self.times();
        let time = clock.seconds(self.view.time_at(area, at.x));
        match &mut drag {
            Drag::Around { from, before } => {
                let to = (time, at.y - area.top() + self.lanes.scroll);
                let mut found = before.clone();
                found.add(&self.within(*from, to));
                found.keep(self.document.now());
                if found != self.chosen {
                    self.choose(found);
                }
            }
            Drag::Items {
                grabbed,
                act,
                start,
                chosen,
                ends,
                targets,
                token,
                copies,
            } => {
                let target = self.row_at(area, at.y).map(|row| row.id.clone());
                let onto = match target {
                    Some(RowId::Clips(role) | RowId::Role(role)) => Some(role),
                    _ => None,
                };
                let by = time - *grabbed;
                self.act(
                    *act, start, chosen, ends, targets, *token, *copies, by, onto,
                );
            }
        }
        if back.dragged_by(PointerButton::Primary) {
            self.lanes.drag = Some(drag);
        }
    }

    /// Everything between two corners.
    fn within(&self, a: (f64, f32), b: (f64, f32)) -> Chosen {
        let (from, to) = (a.0.min(b.0), a.0.max(b.0));
        let (top, bottom) = (a.1.min(b.1), a.1.max(b.1));
        let mut found = Chosen::default();
        let rows = self.layout.rows.clone();
        let rows = rows.iter().filter(|r| r.bottom() > top && r.top < bottom);
        for row in rows {
            let items: Vec<Item> = row.id.items(self.film()).collect();
            for item in items {
                let Some(start) = self.film().at(item).map(f64::from) else {
                    continue;
                };
                let end = match item.kind {
                    // A cut lasts until the next one, but is where it begins.
                    Kind::Cut => start,
                    _ => self.end_of(item).unwrap_or(start),
                };
                let lane = self.layout.lane_of.get(&item).copied().unwrap_or(0);
                let high = row.top + lane as f32 * HEIGHT;
                if start <= to && end >= from && high < bottom && high + HEIGHT > top {
                    found.items.insert(item);
                }
            }
            // The middle of a key has to be inside.
            let middle = row.top + HEIGHT / 2.0;
            if row.id.kind().is_none() && middle >= top && middle <= bottom {
                let film = self.document.now();
                for id in row.id.curves(film) {
                    let keys = film.curve(id).map_or(&[][..], |curve| &curve.0);
                    let first = keys.partition_point(|key| f64::from(key.at) < from);
                    let last = keys.partition_point(|key| f64::from(key.at) <= to);
                    for at in first..last {
                        found.keys.insert(id, at);
                    }
                }
            }
        }
        found
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "all of them are parts of one drag"
    )]
    fn act(
        &mut self,
        act: Act,
        start: &Film,
        chosen: &Chosen,
        ends: &BTreeMap<Item, f64>,
        targets: &[f64],
        token: u64,
        copies: bool,
        by: f64,
        onto: Option<usize>,
    ) {
        let clock = self.times();
        let until = |item: Item| ends.get(&item).copied();
        let place = |item: Item, side: Side| match side {
            Side::Start => start.at(item).map(f64::from),
            Side::End => ops::end(start, item, until),
        };
        let anchors: Vec<f64> = match act {
            Act::Move => {
                let items = chosen.items.iter().flat_map(|&item| {
                    let end = (item.kind != Kind::Cut).then(|| place(item, Side::End));
                    [place(item, Side::Start), end.flatten()]
                });
                let keys = chosen.keys.curves().flat_map(|(curve, places)| {
                    let keys = start.curve(curve).map_or(&[][..], |curve| &curve.0);
                    let keys = places.iter().filter_map(|at| keys.get(*at));
                    keys.map(|key| Some(f64::from(key.at))).collect::<Vec<_>>()
                });
                items.chain(keys).flatten().collect()
            }
            Act::Trim(side) => {
                let items = chosen.items.iter();
                items.filter_map(|&item| place(item, side)).collect()
            }
            Act::Retime(item, side) => place(item, side).into_iter().collect(),
            Act::Blend(item, side) => {
                let clip = start
                    .roles
                    .get(item.role)
                    .and_then(|r| r.clips.get(item.at));
                let blend = clip.map(|clip| match side {
                    Side::Start => clip.at + clip.blend_in,
                    Side::End => clip.end() - clip.blend_out,
                });
                blend.map(f64::from).into_iter().collect()
            }
        };
        let by = self.snapped(&anchors, targets, by);
        let anchor = anchors.first().copied().unwrap_or(0.0);
        let label = match (act, copies) {
            (Act::Move, true) => "Duplicate",
            (Act::Move, false) => "Move",
            (Act::Trim(_), _) => "Trim",
            (Act::Retime(..), _) => "Change Speed",
            (Act::Blend(..), _) => "Blend",
        };
        let (mode, ends_now) = (self.others, self.ends_of_all());
        let mut now = chosen.clone();
        let result = &mut now;
        let done = self.document.change(label, token, |film| {
            film.clone_from(start);
            match act {
                Act::Move if copies => {
                    let first = chosen.span(start).map_or(0.0, |(from, _)| f64::from(from));
                    let copied = ops::copy(start, chosen);
                    *result = ops::paste(film, &copied, clock, (first + by).max(0.0), None)?;
                    *result = mode.settle(film, result, clock, &ends_now);
                }
                Act::Move => {
                    // Clips of one role can go to another one.
                    let mut roles = chosen.items.iter().map(|item| item.role);
                    let only_clips = chosen.keys.is_empty()
                        && chosen.items.iter().all(|item| item.kind == Kind::Clip);
                    let from = roles.next();
                    let onto = onto.filter(|&onto| {
                        only_clips
                            && from
                                .is_some_and(|from| from != onto && roles.all(|role| role == from))
                            && !film.is_item_locked(Item {
                                kind: Kind::Clip,
                                role: onto,
                                at: 0,
                            })
                    });
                    *result = match (onto, mode) {
                        (Some(onto), _) => {
                            let moved = ops::shift(film, chosen, clock, by);
                            let moved = ops::hand_over(film, &moved, onto);
                            mode.settle(film, &moved, clock, &ends_now)
                        }
                        (None, Others::Push) => others::push(film, chosen, clock, by),
                        (None, _) => {
                            let moved = ops::shift(film, chosen, clock, by);
                            match mode {
                                Others::Replace => others::replace(film, &moved, &ends_now),
                                _ => moved,
                            }
                        }
                    };
                }
                Act::Trim(side) => {
                    let to = |at: f64| at + by;
                    *result = match mode {
                        Others::Push => others::trim(film, chosen, clock, side, to, until),
                        _ => ops::trim(film, chosen, clock, side, to, until),
                    };
                    if mode == Others::Replace {
                        *result = others::replace(film, result, &ends_now);
                    }
                }
                Act::Retime(item, side) => {
                    let before = ops::end(film, item, until);
                    let (side, to) = match (mode, side, before, film.at(item)) {
                        // It stays where it begins, and what follows goes along.
                        (Others::Push, Side::Start, Some(end), Some(start)) => {
                            (Side::End, end + f64::from(start) - anchor - by)
                        }
                        _ => (side, anchor + by),
                    };
                    *result = ops::retime(film, item, clock, side, to);
                    let after = ops::end(film, item, until);
                    match (mode, before, after) {
                        (Others::Push, Some(before), Some(after)) => {
                            others::follow(film, item, clock, after - before);
                        }
                        (Others::Replace, ..) => {
                            *result = others::replace(film, result, &ends_now);
                        }
                        _ => {}
                    }
                }
                Act::Blend(item, side) => {
                    let role = film.role_mut(item.role);
                    if let Some(clip) = role.and_then(|role| role.clips.get_mut(item.at)) {
                        let to = anchor + by;
                        let (from, end) = (f64::from(clip.at), f64::from(clip.end()));
                        let most = end - from;
                        match side {
                            Side::Start => {
                                clip.blend_in = clock.tidy((to - from).clamp(0.0, most));
                            }
                            Side::End => {
                                clip.blend_out = clock.tidy((end - to).clamp(0.0, most));
                            }
                        }
                    }
                }
            }
            Ok(())
        });
        if done {
            self.chosen = now;
        }
    }

    /// Files from the project become sounds and shots, clips from a model clips.
    fn dropped(&mut self, ui: &Ui, area: Rect, back: &Response) {
        let kind = |file: &AssetDrag| -> Option<Kind> {
            if file.kind == AssetKind::Sound.as_str() {
                Some(Kind::Sound)
            } else if file.path.ends_with(&format!(".{}", crate::ENDING)) {
                Some(Kind::Shot)
            } else {
                None
            }
        };
        let mut found: Option<(Vec<AssetDrag>, Pos2, bool)> = None;
        let accepts = |carried: &drag::Carried| {
            let files = carried.items::<AssetDrag>();
            files.is_some_and(|files| files.iter().all(|file| kind(file).is_some()))
        };
        if let Some(over) = drag::over(ui, back, accepts) {
            let files = over.carried.items::<AssetDrag>().map(<[_]>::to_vec);
            found = files.map(|files| (files, over.pos, over.dropped));
        } else if let Some(file) = back.dnd_hover_payload::<AssetDrag>()
            && kind(&file).is_some()
            && let Some(at) = ui.input(|input| input.pointer.latest_pos())
        {
            let dropped = back.dnd_release_payload::<AssetDrag>().is_some();
            found = Some((vec![(*file).clone()], at, dropped));
        }
        let Some((files, at, dropped)) = found else {
            return;
        };
        let clock = self.times();
        let time = clock.seconds(self.view.time_at(area, at.x)).max(0.0);
        let time = match self.snap.on && self.snap.frames {
            true => clock.on_frame(time),
            false => time,
        };
        self.guide = Some(time);
        if dropped {
            let role = self.row_at(area, at.y).and_then(|row| row.id.role());
            for file in files {
                if let Some(kind) = kind(&file) {
                    self.add_file(kind, &file.path, time, role);
                }
            }
        }
    }

    // --- Names -------------------------------------------------------------

    /// Everything that is in view has a name, for screen readers and tests, and
    /// can be chosen by them.
    fn name_things(&mut self, ui: &mut Ui, area: Rect, id: Id) {
        let clock = self.times();
        let mut picked = None;
        let say =
            |ui: &mut Ui, rect: Rect, id: Id, on: bool, text: &dyn Fn() -> (String, String)| {
                let rect = rect.intersect(area);
                let response = ui.interact(rect, id, Sense::hover());
                let said = OnceCell::new();
                let text = || said.get_or_init(text);
                response.widget_info(|| {
                    let role = accesskit::Role::ListBoxOption;
                    WidgetInfo::selected(role, true, on, &text().0)
                });
                ui.ctx().accesskit_node_builder(id, |node| {
                    node.set_value(text().1.as_str());
                    node.set_selected(on);
                    node.add_action(accesskit::Action::Click);
                });
                let action = accesskit::Action::Click;
                ui.input(|input| input.has_accesskit_action_request(id, action))
            };
        let rows = self.layout.rows.clone();
        for row in &rows[self.visible_rows(area)] {
            let items: Vec<Item> = row.id.items(self.film()).collect();
            for item in items {
                let Some(block) = self.block(area, row, item) else {
                    continue;
                };
                let on = self.chosen.items.contains(&item);
                let film = self.document.now();
                let text = || {
                    let whose = film.roles.get(item.role).filter(|_| item.kind.is_of_role());
                    let name = match whose {
                        Some(role) => format!("{} {}", role.name, film.title(item)),
                        None => film.title(item),
                    };
                    let (from, to) = (clock.text(block.from), clock.text(block.to));
                    (
                        name,
                        if block.long {
                            format!("{from} to {to}")
                        } else {
                            from
                        },
                    )
                };
                if say(ui, block.rect, id.with(("item", item)), on, &text) {
                    picked = Some(Hit::Item(item));
                }
            }
            if row.id.kind().is_some() {
                continue;
            }
            let times = self.key_times(&row.id);
            let y = area.top() + row.top - self.lanes.scroll + HEIGHT / 2.0;
            let mut last = f32::NEG_INFINITY;
            for &time in in_view(&times, area, &self.view, clock) {
                let x = self.view.x_of(area, clock.frame(time.into()));
                if x - last < APART {
                    continue;
                }
                last = x;
                let film = self.document.now();
                let on = self.is_key_chosen(&row.id, time);
                let text = || {
                    let name = row.id.label(film);
                    let one = match &row.id {
                        RowId::Curve(curve) => film.curve(*curve),
                        RowId::Own(Track::Fade) => Some(&film.own.fade),
                        RowId::Own(Track::Bars) => Some(&film.own.bars),
                        _ => None,
                    };
                    let value = one.and_then(|curve| curve.at(time.into()));
                    let value = value.map_or(String::new(), |value| format!("{value:.3}"));
                    (format!("{name} Key {}", clock.text(time.into())), value)
                };
                let rect = Rect::from_center_size(pos2(x, y), Vec2::splat(KEY * 2.0));
                let key = id.with(("key", &row.id, time.to_bits()));
                if say(ui, rect, key, on, &text) {
                    picked = Some(Hit::Key(row.id.clone(), time));
                }
            }
        }
        if let Some(hit) = picked {
            let found = self.found(&hit);
            self.click(found, false, false);
        }
    }

    fn is_key_chosen(&self, row: &RowId, time: f32) -> bool {
        if self.chosen.keys.is_empty() {
            return false;
        }
        let film = self.film();
        row.curves(film).into_iter().any(|id| {
            let chosen = self.chosen.keys.of(id);
            let keys = film.curve(id).map_or(&[][..], |curve| &curve.0);
            let at = keys.partition_point(|key| key.at < time);
            keys.get(at).is_some_and(|key| key.at == time) && chosen.binary_search(&at).is_ok()
        })
    }

    // --- Painting ----------------------------------------------------------

    fn paint_lanes(&mut self, ui: &Ui, area: Rect, hover: Option<&Hit>) {
        let p = Palette::of(ui);
        let painter = ui.painter().with_clip_rect(area);
        painter.rect_filled(area, 0.0, p.field);
        let clock = self.times();
        let view = self.view;
        let x = |time: f64| view.x_of(area, clock.frame(time));
        // Beyond the end nothing plays.
        let (start, end) = (x(0.0), x(self.length()));
        for outside in [
            Rect::from_x_y_ranges(area.left()..=start.min(area.right()), area.y_range()),
            Rect::from_x_y_ranges(end.max(area.left())..=area.right(), area.y_range()),
        ] {
            if outside.is_positive() {
                painter.rect_filled(outside, 0.0, p.window);
            }
        }
        // Lines at the times that the ruler names.
        let rate = clock.whole_rate();
        let (step, _) = self.view.steps(rate, self.ruler_label_width(&painter));
        let first = (self.view.start / step as f64).floor() as i64;
        let last = (self.view.time_at(area, area.right()) / step as f64).ceil() as i64;
        for line in first.max(0)..=last {
            let x = self.view.x_of(area, (line * step) as f64);
            let x = painter.round_to_pixel_center(x);
            let stroke = Stroke::new(1.0, p.border.gamma_multiply(0.5));
            painter.vline(x, area.y_range(), stroke);
        }
        if let Some((from, to)) = self.range {
            let inside = Rect::from_x_y_ranges(x(from)..=x(to), area.y_range());
            let tint = if self.again { 0.08 } else { 0.03 };
            painter.rect_filled(inside, 0.0, p.accent.gamma_multiply(tint));
        }

        let rows = self.layout.rows.clone();
        for row in &rows[self.visible_rows(area)] {
            let top = area.top() + row.top - self.lanes.scroll;
            let whole =
                Rect::from_min_size(pos2(area.left(), top), vec2(area.width(), row.height()));
            if self.tracks.contains(&row.id) {
                painter.rect_filled(whole, 0.0, p.selection_idle.gamma_multiply(0.6));
            }
            let line = painter.round_to_pixel_center(whole.bottom() - 0.5);
            painter.hline(
                whole.x_range(),
                line,
                Stroke::new(1.0, p.border.gamma_multiply(0.6)),
            );
            let strength = if row.id.plays(self.document.now()) {
                1.0
            } else {
                0.35
            };
            if row.id.kind().is_some() {
                self.paint_items(ui, &painter, area, row, strength, hover);
            } else {
                self.paint_keys(p, &painter, area, row, strength, hover);
            }
            let film = self.document.now();
            if row.id.is_locked(film) == Some(true)
                || row
                    .id
                    .role()
                    .is_some_and(|role| film.roles[role].locked.contains(&RoleTrack::All))
            {
                // Stripes over what cannot be changed.
                let mut x = whole.left();
                let stroke = Stroke::new(1.0, p.border.gamma_multiply(0.8));
                let clip = painter.with_clip_rect(whole.intersect(area));
                while x < whole.right() + whole.height() {
                    clip.line_segment(
                        [
                            pos2(x, whole.top()),
                            pos2(x - whole.height(), whole.bottom()),
                        ],
                        stroke,
                    );
                    x += 14.0;
                }
            }
        }
        if let Some(Drag::Around { from, .. }) = &self.lanes.drag
            && let Some(to) = ui.input(|input| input.pointer.latest_pos())
        {
            let from = pos2(x(from.0), area.top() + from.1 - self.lanes.scroll);
            let around = Rect::from_two_pos(from, to);
            painter.rect_filled(around, 0.0, p.accent.gamma_multiply(0.12));
            painter.rect_stroke(around, 0.0, Stroke::new(1.0, p.accent), StrokeKind::Inside);
        }
        self.paint_times(p, &painter, area);
    }

    /// The playhead, and where something snapped to.
    pub(crate) fn paint_times(&self, p: &Palette, painter: &Painter, area: Rect) {
        let clock = self.times();
        let x = |time: f64| painter.round_to_pixel_center(self.view.x_of(area, clock.frame(time)));
        if let Some(guide) = self.guide {
            let stroke = Stroke::new(1.0, p.warning);
            let dashes = [pos2(x(guide), area.top()), pos2(x(guide), area.bottom())];
            painter.extend(Shape::dashed_line(&dashes, stroke, 4.0, 3.0));
        }
        let now = x(self.time);
        painter.vline(now, area.y_range(), Stroke::new(1.0, p.accent));
    }

    fn paint_items(
        &mut self,
        ui: &Ui,
        painter: &Painter,
        area: Rect,
        row: &Row,
        strength: f32,
        hover: Option<&Hit>,
    ) {
        let p = Palette::of(ui);
        if let RowId::Clips(role) = row.id {
            let own = self.film().roles.get(role).and_then(|role| role.color);
            let ink = own.map_or(ink(p, Kind::Clip), color_of);
            self.paint_fills(painter, area, row, role, ink.gamma_multiply(strength));
        }
        let items: Vec<Item> = row.id.items(self.film()).collect();
        for item in items {
            let Some(block) = self.block(area, row, item) else {
                continue;
            };
            let film = self.document.now();
            let own = (film.roles.get(item.role).filter(|_| item.kind.is_of_role()))
                .and_then(|role| role.color);
            let own = match item.kind {
                Kind::Note => film.own.notes.get(item.at).and_then(|note| note.color),
                _ => own,
            };
            let ink = own
                .map_or(ink(p, item.kind), color_of)
                .gamma_multiply(strength);
            let on = self.chosen.items.contains(&item);
            let hovered = matches!(hover, Some(Hit::Item(i) | Hit::Edge(i, _) | Hit::Blend(i, _)) if *i == item);
            let rect = block.rect;
            let shown = rect.intersect(area);
            let inside = painter.with_clip_rect(shown);
            let text = if on { p.on_selection } else { p.text };
            let text = text.gamma_multiply(strength.max(0.6));
            if !block.long {
                self.paint_flag(p, painter, &block, ink, on, strength);
                continue;
            }
            let fill = if on {
                p.selection
            } else {
                blend(p.field, ink, if hovered { 0.38 } else { 0.28 })
            };
            painter.rect_filled(rect, 3.0, fill);
            match item.kind {
                Kind::Sound => self.paint_wave(ui, &inside, area, &block, ink),
                Kind::Clip => self.paint_clip(p, &inside, area, &block, ink, on),
                Kind::Cut => {
                    let film = self.document.now();
                    let ramp = film.own.cuts.get(item.at).map_or(0.0, |cut| cut.blend);
                    let clock = self.times();
                    let to = self
                        .view
                        .x_of(area, clock.frame(block.from + f64::from(ramp)));
                    slope(
                        &inside,
                        rect,
                        rect.left(),
                        to,
                        |t| Blend::Soft.at(t),
                        p.window.gamma_multiply(0.7),
                    );
                }
                Kind::Shot => {
                    let film = self.document.now();
                    let shot = film.own.shots.get(item.at);
                    let speed = shot.map_or(1.0, |shot| shot.speed);
                    paint_speed(&inside, shown, speed, text);
                }
                _ => {}
            }
            let edge = if on { p.accent } else { ink };
            let width = if on { 1.5 } else { 1.0 };
            let inside_edge = StrokeKind::Inside;
            painter.rect_stroke(rect, 3.0, Stroke::new(width, edge), inside_edge);
            // The name stays in view as long as some of the item does.
            let left = shown.left().max(area.left());
            if shown.right() - left > 22.0 {
                let icon = match item.kind {
                    Kind::Sound => Some(Icon::Sound),
                    Kind::Hold => Some(Icon::Link),
                    Kind::Cut => Some(Icon::Camera),
                    _ => None,
                };
                let mut x = left + 6.0;
                if let Some(icon) = icon.filter(|_| shown.width() > 44.0) {
                    let place =
                        Rect::from_center_size(pos2(x + 5.0, rect.center().y), Vec2::splat(12.0));
                    icon.paint(&inside, place, text);
                    x += 15.0;
                }
                let words = self.film().words(item).unwrap_or_default();
                let middle = Align2::LEFT_CENTER;
                // Over a picture of a sound, letters need something behind them.
                let galley = inside.layout_no_wrap(words.into_owned(), theme::small(), text);
                let place = middle.anchor_size(pos2(x, rect.center().y), galley.size());
                if item.kind == Kind::Sound {
                    inside.rect_filled(place.expand(1.0), 2.0, fill.gamma_multiply(0.75));
                }
                inside.galley(place.min, galley, text);
            }
        }
    }

    /// A mark or a note, or a sound whose length nobody knows.
    fn paint_flag(
        &self,
        p: &Palette,
        painter: &Painter,
        block: &Block,
        ink: Color32,
        on: bool,
        strength: f32,
    ) {
        let rect = block.rect;
        let left = painter.round_to_pixel_center(rect.left());
        let flag = Rect::from_min_max(
            pos2(left, rect.top() + 2.0),
            pos2(rect.right(), rect.bottom() - 2.0),
        );
        let fill = if on {
            p.selection
        } else {
            blend(p.field, ink, 0.28)
        };
        painter.rect_filled(flag, 2.0, fill);
        let line = Stroke::new(if on { 3.0 } else { 2.0 }, if on { p.accent } else { ink });
        painter.vline(left, rect.y_range(), line);
        let text = if on { p.on_selection } else { p.text }.gamma_multiply(strength.max(0.6));
        let words = self.film().words(block.item).unwrap_or_default();
        let inside = painter.with_clip_rect(flag.intersect(painter.clip_rect()));
        let at = pos2(left + 6.0, flag.center().y);
        inside.text(at, Align2::LEFT_CENTER, words, theme::small(), text);
    }

    /// What clips fill around themselves: a line while the figure stands still, dashes while the
    /// clip goes on.
    fn paint_fills(&self, painter: &Painter, area: Rect, row: &Row, role: usize, ink: Color32) {
        let Some(role) = self.film().roles.get(role) else {
            return;
        };
        let clock = self.times();
        let x = |time: f32| self.view.x_of(area, clock.frame(time.into()));
        let y = area.top() + row.top - self.lanes.scroll + HEIGHT / 2.0;
        let y = painter.round_to_pixel_center(y);
        let fill = |how: Fill, from: f32, to: f32| {
            let line = [
                pos2(from.max(area.left()), y),
                pos2(to.min(area.right()), y),
            ];
            if line[0].x >= line[1].x {
                return;
            }
            let stroke = Stroke::new(1.5, ink.gamma_multiply(0.7));
            match how {
                Fill::Nothing => {}
                Fill::Stay => {
                    painter.line_segment(line, stroke);
                }
                Fill::On => {
                    painter.extend(Shape::dashed_line(&line, stroke, 5.0, 3.0));
                }
            }
        };
        let mut before: Option<&ClipDef> = None;
        for (at, clip) in role.clips.iter().enumerate() {
            // The one before counts more.
            if before.is_none_or(|before| before.after == Fill::Nothing) {
                fill(clip.before, x(before.map_or(0.0, ClipDef::end)), x(clip.at));
            }
            let next = role.clips.get(at + 1);
            fill(
                clip.after,
                x(clip.end()),
                next.map_or(area.right(), |next| x(next.at)),
            );
            before = Some(clip);
        }
    }

    /// Ramps, the places where it begins again, and how it goes over into the
    /// next one.
    fn paint_clip(
        &self,
        p: &Palette,
        painter: &Painter,
        area: Rect,
        block: &Block,
        ink: Color32,
        on: bool,
    ) {
        let film = self.film();
        let Some(role) = film.roles.get(block.item.role) else {
            return;
        };
        let Some(clip) = role.clips.get(block.item.at) else {
            return;
        };
        let clock = self.times();
        let x = |time: f64| self.view.x_of(area, clock.frame(time));
        let rect = block.rect;
        let next = role
            .clips
            .get(block.item.at + 1)
            .map(|next| f64::from(next.at));
        let before = block
            .item
            .at
            .checked_sub(1)
            .map(|at| f64::from(role.clips[at].end()));
        let comes = f64::from(clip.blend_in).max(before.map_or(0.0, |end| end - block.from));
        let goes = f64::from(clip.blend_out).max(next.map_or(0.0, |at| block.to - at));
        let dark = p.window.gamma_multiply(0.7);
        if comes > 0.0 {
            let to = x((block.from + comes).min(block.to));
            slope(painter, rect, rect.left(), to, |t| clip.blend.at(t), dark);
        }
        if goes > 0.0 {
            let from = x((block.to - goes).max(block.from));
            let taken = role.clips.get(block.item.at + 1);
            let taken = taken.filter(|next| f64::from(next.at) < block.to);
            let how = taken.map_or(clip.blend, |next| next.blend);
            slope(painter, rect, from, rect.right(), |t| 1.0 - how.at(t), dark);
        }
        if clip.looping
            && let Some(length) = self.clip_length(&role.name, clip)
        {
            let length = f64::from(length) / f64::from(clip.speed);
            let skipped = f64::from(clip.start) / f64::from(clip.speed);
            let first = (skipped / length).floor() + 1.0;
            let apart = f64::from(x(block.from + length) - x(block.from));
            // Too many to be told apart are not drawn.
            if apart >= 4.0 {
                let mut time = block.from + first * length - skipped;
                while time < block.to - 1e-6 {
                    let x = painter.round_to_pixel_center(x(time));
                    let stroke = Stroke::new(1.0, ink);
                    painter.extend(Shape::dashed_line(
                        &[pos2(x, rect.top()), pos2(x, rect.bottom())],
                        stroke,
                        3.0,
                        2.0,
                    ));
                    time += length;
                }
            }
        } else if let Some(length) = self.clip_length(&role.name, clip) {
            // After its end it stands still.
            let left = (f64::from(length) - f64::from(clip.start)) / f64::from(clip.speed);
            let end = block.from + left.max(0.0);
            if end < block.to - 1e-3 {
                let still = Rect::from_x_y_ranges(x(end)..=rect.right(), rect.y_range());
                painter.rect_filled(still, 0.0, p.window.gamma_multiply(0.45));
            }
        }
        paint_speed(painter, rect.intersect(area), clip.speed, p.text);
        if on && rect.width() > NARROW {
            for x in self.blend_places(area, block, [clip.blend_in, clip.blend_out]) {
                painter.circle(
                    pos2(x, rect.top() + 4.0),
                    3.0,
                    p.panel,
                    Stroke::new(1.5, p.accent),
                );
            }
        }
    }

    fn paint_wave(&mut self, ui: &Ui, painter: &Painter, area: Rect, block: &Block, ink: Color32) {
        let film = self.document.now();
        let Some(sound) = film.own.sounds.get(block.item.at) else {
            return;
        };
        let (skipped, fade) = (f64::from(sound.start), sound.fade);
        let ends = sound.length.is_some();
        let Some(Some(path)) = self.layout.heard.get(&sound.sound) else {
            return;
        };
        let Some(Ok(sound)) = self.library.get(ui.ctx(), path) else {
            return;
        };
        let clock = self.times();
        let all = sound.data.duration_secs();
        let peaks = &sound.peaks;
        if all <= 0.0 || peaks.is_empty() {
            return;
        }
        let rect = block.rect.intersect(area);
        let (middle, half) = (block.rect.center().y, block.rect.height() / 2.0 - 2.0);
        let stroke = Stroke::new(1.0, ink);
        // The pieces of a file are all as long but the last one.
        let per_second = peaks.len() as f64 / all;
        let piece = |x: f32| {
            let time = clock.seconds(self.view.time_at(area, x)) - block.from + skipped;
            time * per_second
        };
        let mut x = rect.left().floor() + 0.5;
        while x < rect.right() {
            let (from, to) = (piece(x), piece(x + 1.0));
            if from >= peaks.len() as f64 {
                break;
            }
            let from = from.max(0.0) as usize;
            let to = (to.max(0.0) as usize).clamp(from + 1, peaks.len().max(from + 1));
            let parts = peaks[from..to.min(peaks.len())].iter();
            let (low, high) = parts.fold((0.0_f32, 0.0_f32), |(low, high), part| {
                (low.min(part[0]), high.max(part[1]))
            });
            let ys = middle - high.min(1.0) * half..=middle - low.max(-1.0) * half + 0.5;
            painter.vline(x, ys, stroke);
            x += 1.0;
        }
        if ends && fade > 0.0 {
            let from = self
                .view
                .x_of(area, clock.frame(block.to - f64::from(fade)));
            let dark = Palette::of(ui).window.gamma_multiply(0.7);
            let there = |share| 1.0 - share;
            slope(painter, block.rect, from, block.rect.right(), there, dark);
        }
    }

    fn paint_keys(
        &mut self,
        p: &Palette,
        painter: &Painter,
        area: Rect,
        row: &Row,
        strength: f32,
        hover: Option<&Hit>,
    ) {
        let clock = self.times();
        let middle = area.top() + row.top - self.lanes.scroll + HEIGHT / 2.0;
        let film = self.document.now();
        let curves = row.id.curves(film);
        // One curve shows its way behind its keys.
        if let [only] = curves[..]
            && let Some(curve) = film.curve(only).filter(|curve| curve.0.len() > 1)
        {
            let color = p.text_weak.gamma_multiply(0.45 * strength);
            self.paint_way(painter, area, middle, curve, color);
        }
        let times = self.key_times(&row.id);
        let film = self.document.now();
        let small = curves.len() > 1;
        let ink = p.text_weak.gamma_multiply(strength);
        let mut last = f32::NEG_INFINITY;
        let chosen_here = curves.iter().any(|id| !self.chosen.keys.of(*id).is_empty());
        let mut picked = Vec::new();
        for &time in in_view(&times, area, &self.view, clock) {
            let x = self.view.x_of(area, clock.frame(time.into()));
            let on = chosen_here && self.is_key_chosen(&row.id, time);
            if on {
                picked.push((x, time));
                continue;
            }
            if x - last < TOGETHER {
                continue;
            }
            last = x;
            let hovered = matches!(hover, Some(Hit::Key(id, at)) if *id == row.id && *at == time);
            let way = match curves[..] {
                [only] => film.curve(only).and_then(|curve| way_at(curve, time)),
                _ => None,
            };
            let ink = if hovered { p.text } else { ink };
            paint_key(painter, pos2(x, middle), way, small, ink, p.field);
        }
        // Chosen ones are on top.
        let mut last = f32::NEG_INFINITY;
        for (x, time) in picked {
            if x - last < 2.0 {
                continue;
            }
            last = x;
            let way = match curves[..] {
                [only] => film.curve(only).and_then(|curve| way_at(curve, time)),
                _ => None,
            };
            paint_key(painter, pos2(x, middle), way, small, p.accent, p.text);
        }
    }

    fn paint_way(
        &self,
        painter: &Painter,
        area: Rect,
        middle: f32,
        curve: &sequence::Curve,
        color: Color32,
    ) {
        let clock = self.times();
        let (low, high) = curve
            .0
            .iter()
            .fold((f32::MAX, f32::MIN), |(low, high), key| {
                (low.min(key.value), high.max(key.value))
            });
        if high <= low {
            return;
        }
        let half = HEIGHT / 2.0 - 4.0;
        let points = (0..=(area.width() / 4.0) as usize).filter_map(|step| {
            let x = area.left() + step as f32 * 4.0;
            let value = curve.at(clock.seconds(self.view.time_at(area, x)))?;
            let share = (value - low) / (high - low);
            Some(pos2(x, middle + half - share.clamp(-0.2, 1.2) * half * 2.0))
        });
        painter.add(Shape::line(points.collect(), Stroke::new(1.0, color)));
    }
}

fn way_at(curve: &sequence::Curve, time: f32) -> Option<Ease> {
    let at = curve.0.partition_point(|key| key.at < time);
    curve.0.get(at).map(|key| key.ease)
}

/// Those of rising times that are on the screen.
fn in_view<'a>(
    times: &'a Arc<Vec<f32>>,
    area: Rect,
    view: &studio_ui::controls::ruler::TimeView,
    clock: crate::time::Clock,
) -> &'a [f32] {
    let from = clock.seconds(view.time_at(area, area.left() - KEY)) as f32;
    let to = clock.seconds(view.time_at(area, area.right() + KEY)) as f32;
    let first = times.partition_point(|at| *at < from);
    let last = times.partition_point(|at| *at <= to);
    &times[first..last.max(first)]
}

/// A square that stands on a corner, `size` from the middle to each corner.
pub(crate) fn diamond(at: Pos2, size: f32, fill: Color32, line: Stroke) -> RectShape {
    let square = Rect::from_center_size(at, Vec2::splat(size * SQRT_2));
    RectShape::new(square, 0.0, fill, line, StrokeKind::Middle)
        .with_round_to_pixels(false)
        .with_angle(FRAC_PI_4)
}

/// A key: round is smooth, a diamond is linear, a square holds, and a drop is by
/// hand. Several at once are a small diamond.
fn paint_key(
    painter: &Painter,
    at: Pos2,
    way: Option<Ease>,
    small: bool,
    ink: Color32,
    edge: Color32,
) {
    let size = if small { KEY - 1.0 } else { KEY };
    let line = Stroke::new(1.0, edge);
    let shape = |points: Vec<Pos2>| Shape::convex_polygon(points, ink, line);
    match way.map(Way::of) {
        None | Some(Way::Linear) => {
            painter.add(diamond(at, size, ink, line));
        }
        Some(Way::Smooth) => {
            painter.circle(at, size - 0.5, ink, line);
        }
        Some(Way::Hold) => {
            let square = Rect::from_center_size(at, Vec2::splat(size * 1.7));
            painter.rect(square, 1.0, ink, line, StrokeKind::Middle);
        }
        Some(Way::Hand) => {
            painter.add(shape(vec![
                at + vec2(-size, -size * 0.8),
                at + vec2(size, -size * 0.8),
                at + vec2(size * 0.5, size * 0.9),
                at + vec2(-size * 0.5, size * 0.9),
            ]));
        }
    }
}

/// Darkens how much of something is not there yet, or not any more.
fn slope(
    painter: &Painter,
    rect: Rect,
    from: f32,
    to: f32,
    there: impl Fn(f64) -> f64,
    color: Color32,
) {
    const PARTS: u8 = 12;
    if to - from < 1.0 {
        return;
    }
    let mut dark = studio_ui::egui::Mesh::default();
    let mut line = Vec::new();
    for part in 0..=PARTS {
        let share = f32::from(part) / f32::from(PARTS);
        let x = from + (to - from) * share;
        let y = rect.bottom() - rect.height() * there(share.into()) as f32;
        dark.colored_vertex(pos2(x, rect.top()), color);
        dark.colored_vertex(pos2(x, y), color);
        line.push(pos2(x, y));
    }
    for part in 0..u32::from(PARTS) {
        let corner = part * 2;
        dark.add_triangle(corner, corner + 1, corner + 2);
        dark.add_triangle(corner + 1, corner + 2, corner + 3);
    }
    painter.add(Shape::mesh(dark));
    painter.add(Shape::line(line, Stroke::new(1.0, color)));
}

fn paint_speed(painter: &Painter, shown: Rect, speed: f32, ink: Color32) {
    if (speed - 1.0).abs() < 1e-3 || shown.width() < 70.0 {
        return;
    }
    let at = shown.right_center() - vec2(6.0, 0.0);
    let text = format!("{:.0}%", speed * 100.0);
    painter.text(at, Align2::RIGHT_CENTER, text, theme::small(), ink);
}

/// `under` with some of `over` on it, without letting anything shine through.
fn blend(under: Color32, over: Color32, share: f32) -> Color32 {
    under.lerp_to_gamma(over, share)
}

impl RowId {
    /// The whole name of a track.
    pub fn label(&self, film: &Film) -> String {
        let name = |role: usize| film.roles.get(role).map_or("", |role| role.name.as_str());
        match self {
            Self::Own(track) => {
                let own = crate::rows::OWN.iter().find(|(own, ..)| own == track);
                own.map_or(String::new(), |(_, name, _)| (*name).to_owned())
            }
            Self::Folder(folder) => format!("Folder {folder}"),
            Self::Role(role) => name(*role).to_owned(),
            Self::Move(role, first) => {
                format!(
                    "{} {}",
                    name(*role),
                    ["Position", "Turn", "Size"][first / 3]
                )
            }
            Self::Curve(curve) => film.curve_name(*curve),
            Self::Clips(role) => format!("{} Clips", name(*role)),
            Self::Holds(role) => format!("{} Holds On To", name(*role)),
            Self::Value(role, value) => {
                let value = film.roles.get(*role).and_then(|r| r.values.get(*value));
                format!("{} {}", name(*role), value.map_or("", |value| &value.of))
            }
        }
    }
}
