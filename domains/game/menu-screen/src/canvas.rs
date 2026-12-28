//! The picture of the screen with handles over it: parts are chosen, moved,
//! sized and put in another order where they are.

use game_ui::{Input, Key as Typed, Part, PartDef, ScreenDef, Seen, Value};
use studio_ui::controls::property::AssetDrag;
use studio_ui::controls::text::{TextField, select_all};
use studio_ui::egui::{self, DragAndDrop, Event, Painter, StrokeKind, UiBuilder, WidgetInfo};
use studio_ui::{
    Color32, CursorIcon, Icon, Key, Palette, PointerButton, Pos2, Rect, Response, Sense, Stroke,
    TextureId, Ui, accesskit, pos2, theme, vec2,
};

use crate::document::Document;
use crate::parts::{self, get, get_mut, new_part, outermost, parent_of};
use crate::trial::Trial;
use crate::{Chosen, inspector, trial};

/// Handles are taken from this far away, in points.
const REACH: f32 = 7.0;
/// Moved parts jump to edges and middles that are this near, in points.
const SNAP: f32 = 6.0;

/// Sides that a handle pulls at: -1 is left or top, 1 right or bottom.
type Handle = [i8; 2];

const HANDLES: [Handle; 8] = [
    [-1, -1],
    [0, -1],
    [1, -1],
    [1, 0],
    [1, 1],
    [0, 1],
    [-1, 1],
    [-1, 0],
];

/// Where dragged parts would go: into a part, in front of one inside.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Target {
    parent: u32,
    before: Option<u32>,
}

/// Something under way with the mouse. Points and lengths are pixels of the
/// panel.
enum Drag {
    Pan,
    /// Parts that lie freely go where the mouse goes.
    Move {
        token: u64,
        from: [f32; 2],
        /// The parts as they were, with where they were seen.
        before: Vec<(PartDef, Seen, Seen)>,
        guides: [Option<f32>; 2],
    },
    /// Parts in a row or column look for another place in one.
    Order {
        ids: Vec<u32>,
        target: Option<Target>,
    },
    Size {
        token: u64,
        from: [f32; 2],
        handle: Handle,
        before: Box<(PartDef, Seen, Seen)>,
    },
}

#[derive(Default)]
pub struct Canvas {
    drag: Option<Drag>,
    /// The text that is being written in its place.
    writing: Option<(u32, String, bool)>,
}

pub struct Work<'a> {
    pub document: &'a mut Document,
    pub trial: &'a mut Trial,
    pub chosen: &'a mut Chosen,
}

fn apart(a: [f32; 2], b: [f32; 2]) -> f32 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

/// A step of the mouse in the directions of a part that may be turned.
fn along(seen: &Seen, by: [f32; 2]) -> [f32; 2] {
    let Some(back) = seen.place.inverse() else {
        return by;
    };
    let ([x, y], [from_x, from_y]) = (back.at(by), back.at([0.0; 2]));
    [x - from_x, y - from_y]
}

/// Whether it only lies somewhere and is not turned or sized.
fn is_straight(seen: &Seen) -> bool {
    let [a, b, c, d, ..] = seen.place.0;
    [a - 1.0, b, c, d - 1.0].iter().all(|v| v.abs() < 1e-4)
}

fn on_panel(seen: &Seen) -> [f32; 4] {
    let [left, top, width, height] = seen.rect;
    let [x, y] = seen.place.at([left, top]);
    [x, y, width, height]
}

const EDGES: [[&str; 2]; 2] = [["left", "right"], ["top", "bottom"]];
const SIZES: [&str; 2] = ["width", "height"];

/// Whether a part is out of the flow of its parent.
fn is_free(part: &PartDef) -> bool {
    EDGES
        .iter()
        .flatten()
        .any(|edge| part.values.contains_key(*edge))
}

/// Units in whole numbers, which are nicer to read.
fn round(units: f32) -> Value {
    Value::Number(units.round() + 0.0)
}

/// Makes a length longer by `units`, where `whole` is what shares are of.
fn longer(value: &Value, units: f32, whole: f32) -> Option<Value> {
    match value {
        Value::Number(old) => Some(round(old + units)),
        Value::Text(text) => {
            let share: f32 = text.strip_suffix('%')?.trim().parse().ok()?;
            let share = share + units / whole.max(1.0) * 100.0;
            Some(Value::Text(format!("{}%", (share * 10.0).round() / 10.0)))
        }
        _ => None,
    }
}

/// Moves a part by `units`. `seen` is where it was.
fn moved(part: &PartDef, seen: &Seen, parent: &Seen, units: [f32; 2], scale: f32) -> PartDef {
    let mut part = part.clone();
    for axis in 0..2 {
        let whole = parent.rect[axis + 2] / scale;
        let [near, far] = EDGES[axis];
        let mut held = false;
        for (edge, by) in [(near, units[axis]), (far, -units[axis])] {
            let there = part.values.get(edge).and_then(|v| longer(v, by, whole));
            if let Some(there) = there {
                part.values.insert(edge.to_owned(), there);
                held = true;
            }
        }
        if !held {
            let now = (seen.rect[axis] - parent.rect[axis]) / scale;
            part.values
                .insert(near.to_owned(), round(now + units[axis]));
        }
    }
    part
}

/// Pulls a side or a corner by `units`.
fn sized(
    part: &PartDef,
    seen: &Seen,
    parent: &Seen,
    (handle, units, keep_shape): (Handle, [f32; 2], bool),
    scale: f32,
) -> PartDef {
    let mut part = part.clone();
    let old = [seen.rect[2] / scale, seen.rect[3] / scale];
    let mut new: [f32; 2] =
        std::array::from_fn(|axis| (old[axis] + f32::from(handle[axis]) * units[axis]).max(1.0));
    if keep_shape && old.iter().all(|side| *side > 0.0) {
        let grown = [new[0] / old[0], new[1] / old[1]];
        let factor = match handle {
            [0, _] => grown[1],
            [_, 0] => grown[0],
            _ => grown[0].max(grown[1]),
        };
        new = old.map(|side| side * factor);
    }
    for axis in 0..2 {
        let grown = new[axis] - old[axis];
        if grown == 0.0 && (handle[axis] == 0 || !keep_shape) {
            continue;
        }
        let whole = parent.rect[axis + 2] / scale;
        let [near, far] = EDGES[axis];
        let both = [near, far]
            .iter()
            .all(|edge| part.values.contains_key(*edge));
        let by_edges = both && !part.values.contains_key(SIZES[axis]);
        if !by_edges {
            let size = match part.values.get(SIZES[axis]) {
                Some(old @ Value::Text(text)) if text.ends_with('%') => longer(old, grown, whole),
                _ => None,
            };
            let size = size.unwrap_or_else(|| round(new[axis]));
            part.values.insert(SIZES[axis].to_owned(), size);
        }
        // The other side stays where it is.
        let pulled = if handle[axis] < 0 { near } else { far };
        let moves = by_edges
            || part
                .values
                .get(pulled)
                .is_some_and(|_| !both || handle[axis] < 0);
        let edge = part.values.get(pulled).filter(|_| moves);
        if let Some(edge) = edge.and_then(|edge| longer(edge, -grown, whole)) {
            part.values.insert(pulled.to_owned(), edge);
        }
    }
    part
}

impl Canvas {
    pub fn is_busy(&self) -> bool {
        self.drag.is_some() || self.is_writing()
    }

    /// The keyboard is in a text on the picture.
    pub fn is_writing(&self) -> bool {
        self.writing.is_some()
    }

    /// The picture with everything over it. `panel` is what
    /// [`Trial::update`] was told.
    pub fn show(
        &mut self,
        ui: &mut Ui,
        work: &mut Work<'_>,
        picture: Option<TextureId>,
    ) -> Response {
        let size = ui.available_size().max(vec2(1.0, 1.0));
        let (area, response) = ui.allocate_exact_size(size, Sense::click_and_drag());
        response.widget_info(|| WidgetInfo::labeled(accesskit::Role::Canvas, true, "Screen"));
        let painter = ui.painter().with_clip_rect(area);
        painter.rect_filled(area, 0.0, Palette::of(ui).window);
        if let Some(picture) = picture {
            let whole = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
            painter.image(picture, area, whole, Color32::WHITE);
        }
        let view = View {
            area,
            pixels: ui.pixels_per_point(),
        };
        self.look_around(ui, work.trial, &response, view);
        if work.trial.playing {
            self.drag = self.drag.take().filter(|drag| matches!(drag, Drag::Pan));
            self.writing = None;
            play(ui, work.trial, &response, view);
        } else {
            self.edit(ui, work, &response, view);
            self.paint(ui, work, &response, view, &painter);
            self.write(ui, work, view);
            drop_file(ui, work, &response, view);
        }
        response
    }

    /// The wheel makes it larger, and the middle button pulls it.
    fn look_around(&mut self, ui: &Ui, trial: &mut Trial, response: &Response, view: View) {
        if response.drag_started_by(PointerButton::Middle) {
            self.drag = Some(Drag::Pan);
        }
        if matches!(self.drag, Some(Drag::Pan)) {
            let by = response.drag_delta() * view.pixels;
            trial.pan([by.x, by.y]);
            ui.set_cursor_icon(CursorIcon::Grabbing);
            if response.drag_stopped() {
                self.drag = None;
            }
            ui.ctx().request_repaint();
        }
        let over = response.hover_pos().filter(|_| response.contains_pointer());
        if let Some(at) = over
            && (!trial.playing || ui.input(|input| input.modifiers.ctrl))
        {
            let steps = ui.input_mut(|input| {
                let scroll = std::mem::take(&mut input.smooth_scroll_delta).y;
                scroll / 50.0 + (input.zoom_delta().ln() / 1.2_f32.ln())
            });
            if steps != 0.0 {
                trial.zoom_at(steps, view.pixel(at));
                ui.ctx().request_repaint();
            }
        }
    }

    fn edit(&mut self, ui: &Ui, work: &mut Work<'_>, response: &Response, view: View) {
        let modifiers = ui.input(|input| input.modifiers);
        if response.double_clicked()
            && let Some(at) = response.interact_pointer_pos()
        {
            self.begin_writing(work, view.pixel(at));
        } else if response.clicked()
            && let Some(at) = response.interact_pointer_pos()
        {
            let hit = work.trial.hit(view.pixel(at));
            choose(work.chosen, hit, modifiers.shift || modifiers.command);
        }
        if response.drag_started_by(PointerButton::Primary)
            && let Some(from) = ui.input(|input| input.pointer.press_origin())
        {
            self.begin(work, view.pixel(from), view);
        }
        let Some(drag) = &mut self.drag else {
            self.nudge(ui, work, response);
            return;
        };
        if ui.input(|input| input.key_pressed(Key::Escape)) {
            if let Drag::Move { token, .. } | Drag::Size { token, .. } = drag {
                work.document.take_back(*token);
            }
            self.drag = None;
            return;
        }
        let Some(at) = response.interact_pointer_pos().map(|at| view.pixel(at)) else {
            self.drag = None;
            return;
        };
        let scale = work.trial.scale();
        match drag {
            Drag::Pan => {}
            Drag::Move {
                token,
                from,
                before,
                guides,
            } => {
                ui.set_cursor_icon(CursorIcon::Grabbing);
                let mut by = [at[0] - from[0], at[1] - from[1]];
                if modifiers.shift {
                    // Along one direction only.
                    let less = usize::from(by[0].abs() > by[1].abs());
                    by[less] = 0.0;
                }
                *guides = [None; 2];
                if !modifiers.ctrl {
                    let near = SNAP * view.pixels;
                    snap(work, before, &mut by, guides, near);
                }
                let all = before.iter();
                let new: Vec<PartDef> = all
                    .map(|(part, seen, parent)| {
                        let by = along(parent, by).map(|v| v / scale);
                        moved(part, seen, parent, by, scale)
                    })
                    .collect();
                put(work.document, "Move", *token, new);
            }
            Drag::Size {
                token,
                from,
                handle,
                before,
            } => {
                ui.set_cursor_icon(cursor(*handle));
                let (part, seen, parent) = &**before;
                let by = along(seen, [at[0] - from[0], at[1] - from[1]]);
                let pull = (*handle, by.map(|v| v / scale), modifiers.shift);
                let new = sized(part, seen, parent, pull, scale);
                put(work.document, "Size", *token, vec![new]);
            }
            Drag::Order { ids, target } => {
                ui.set_cursor_icon(CursorIcon::Grabbing);
                *target = target_at(work.document.now(), work.trial, ids, at);
            }
        }
        if response.drag_stopped() {
            if let Some(Drag::Order {
                ids,
                target: Some(target),
            }) = self.drag.take()
            {
                work.document.edit("Move", |screen| {
                    parts::move_to(screen, &ids, target.parent, target.before)
                });
            }
            self.drag = None;
        }
    }

    /// Takes a handle, or the part under the mouse.
    fn begin(&mut self, work: &mut Work<'_>, from: [f32; 2], view: View) {
        self.writing = None;
        if let Some((id, handle)) = handle_at(work, from, view) {
            if let Some(before) = as_seen(work, id) {
                self.drag = Some(Drag::Size {
                    token: work.document.token(),
                    from,
                    handle,
                    before: Box::new(before),
                });
            }
            return;
        }
        let Some(hit) = work.trial.hit(from) else {
            return;
        };
        // A press inside something that is chosen takes that.
        let screen = work.document.now();
        let mut inside = false;
        if let Chosen::Parts(ids) = &*work.chosen {
            for id in ids.iter().filter(|id| **id != screen.root.id) {
                if let Some(part) = get(screen, *id) {
                    part.walk(&mut |_, part| inside |= part.id == hit);
                }
            }
        }
        if !inside {
            choose(work.chosen, Some(hit), false);
        }
        let Chosen::Parts(ids) = &*work.chosen else {
            return;
        };
        let screen = work.document.now();
        let ids = outermost(screen, ids);
        let Some(&first) = ids.first() else {
            return;
        };
        let in_stack = |id| parent_of(screen, id).is_some_and(|(p, _)| p.part == Part::Stack);
        let free = |id: u32| in_stack(id) || get(screen, id).is_some_and(is_free);
        if ids.iter().copied().all(free) {
            let before = ids.iter().filter_map(|id| as_seen(work, *id)).collect();
            self.drag = Some(Drag::Move {
                token: work.document.token(),
                from,
                before,
                guides: [None; 2],
            });
        } else if !free(first) {
            self.drag = Some(Drag::Order { ids, target: None });
        }
    }

    /// The arrow keys move what lies freely.
    fn nudge(&mut self, ui: &Ui, work: &mut Work<'_>, response: &Response) {
        if !response.has_focus() {
            return;
        }
        // They would also take the keyboard to what is beside the picture.
        let arrows = egui::EventFilter {
            horizontal_arrows: true,
            vertical_arrows: true,
            ..egui::EventFilter::default()
        };
        ui.memory_mut(|memory| memory.set_focus_lock_filter(response.id, arrows));
        let by = ui.input_mut(|input| {
            let step = if input.modifiers.shift { 10.0 } else { 1.0 };
            let mut by = [0.0; 2];
            for (key, axis, way) in [
                (Key::ArrowLeft, 0, -1.0),
                (Key::ArrowRight, 0, 1.0),
                (Key::ArrowUp, 1, -1.0),
                (Key::ArrowDown, 1, 1.0),
            ] {
                let presses = input.count_and_consume_key(input.modifiers, key);
                by[axis] += way * step * presses as f32;
            }
            by
        });
        let Chosen::Parts(ids) = &*work.chosen else {
            return;
        };
        if by == [0.0; 2] {
            return;
        }
        let ids = outermost(work.document.now(), ids);
        let scale = work.trial.scale();
        let before = ids.iter().filter_map(|id| as_seen(work, *id));
        let new = before.filter(|(part, ..)| is_free(part));
        let new: Vec<PartDef> = new
            .map(|(part, seen, parent)| moved(&part, &seen, &parent, by, scale))
            .collect();
        if !new.is_empty() {
            let token = work.document.token();
            put(work.document, "Move", token, new);
        }
    }

    fn begin_writing(&mut self, work: &mut Work<'_>, at: [f32; 2]) {
        let hit = work.trial.hit(at);
        let part = hit.and_then(|id| get(work.document.now(), id));
        // Several pieces with looks of their own are changed on the right.
        if let Some(part) = part
            && part.part == Part::Label
            && part.text.len() <= 1
        {
            let text = part.text.first().map_or("", |piece| &piece.text);
            *work.chosen = Chosen::Parts(vec![part.id]);
            // One with a key belongs to all languages, and the properties have its key.
            if !words::is_live(text) {
                self.writing = Some((part.id, text.to_owned(), true));
            }
        }
    }

    /// A text field in the place of the text.
    fn write(&mut self, ui: &mut Ui, work: &mut Work<'_>, view: View) {
        let Some((id, text, new)) = &mut self.writing else {
            return;
        };
        let Some(seen) = work.trial.place(*id) else {
            self.writing = None;
            return;
        };
        let [left, top, width, height] = on_panel(seen);
        let place = Rect::from_min_size(view.point([left, top]), vec2(width, height) / view.pixels);
        let size = vec2(place.width().max(160.0), theme::size::CONTROL);
        let place = Rect::from_center_size(place.center(), size);
        let field = ui.scope_id().with("write");
        let builder = UiBuilder::new().max_rect(place);
        // The click that brings it would take the keyboard away again.
        let clicked = ui.input(|input| input.pointer.any_click());
        if *new && !clicked {
            select_all(ui, field, text);
            ui.memory_mut(|memory| memory.request_focus(field));
        }
        let waits = std::mem::replace(new, *new && clicked);
        let out = ui
            .scope_builder(builder, |ui| {
                let field = TextField::new("Words").width(size.x).id(field);
                field.show(ui, text)
            })
            .inner;
        if waits {
            ui.ctx().request_repaint();
            return;
        }
        if out.edit.committed {
            let (id, text) = (*id, std::mem::take(text));
            work.document.edit("Text", |screen| {
                if let Some(part) = get_mut(screen, id) {
                    inspector::set_text(part, &text);
                }
                Ok(())
            });
        }
        if out.edit.committed || out.edit.cancelled || !out.response.has_focus() {
            self.writing = None;
        }
    }

    fn paint(&self, ui: &Ui, work: &Work<'_>, response: &Response, view: View, painter: &Painter) {
        let p = &Palette::of(ui);
        let trial = &*work.trial;
        let screen = work.document.now();
        // What the player will not see is darker.
        let [left, top, width, height] = trial.frame();
        let frame = Rect::from_min_size(view.point([left, top]), vec2(width, height) / view.pixels);
        let shade = p.window.gamma_multiply(0.7);
        let area = view.area;
        for outside in [
            area.with_max_y(frame.top()),
            area.with_min_y(frame.bottom()),
            Rect::from_x_y_ranges(area.left()..=frame.left(), frame.y_range()),
            Rect::from_x_y_ranges(frame.right()..=area.right(), frame.y_range()),
        ] {
            if outside.is_positive() {
                painter.rect_filled(outside, 0.0, shade);
            }
        }
        let outline = |seen: &Seen, stroke: Stroke| {
            let points = seen.corners().map(|at| view.point(at));
            painter.add(egui::Shape::closed_line(points.to_vec(), stroke));
        };
        // Pictures that nobody has chosen yet could not be seen at all.
        screen.root.walk(&mut |_, part| {
            let empty = part.part == Part::Image && !part.values.contains_key("picture");
            if let Some(seen) = trial.place(part.id).filter(|_| empty) {
                outline(seen, Stroke::new(1.0, p.text_weak));
                let [left, top, width, height] = on_panel(seen);
                let middle = view.point([left + width / 2.0, top + height / 2.0]);
                let place = Rect::from_center_size(middle, vec2(20.0, 20.0));
                Icon::Image.paint(painter, place, p.text_weak);
            }
        });
        let dragging = self.drag.is_some();
        let over = response.hover_pos().filter(|_| !dragging);
        let over = over.and_then(|at| trial.hit(view.pixel(at)));
        if let Some(seen) = over.and_then(|id| trial.place(id)) {
            outline(seen, Stroke::new(1.0, p.accent.gamma_multiply(0.6)));
        }
        let ids: &[u32] = match &*work.chosen {
            Chosen::Parts(ids) => ids,
            _ => &[],
        };
        for id in ids {
            // Where it is in, so that edges and shares make sense.
            let parent = parent_of(screen, *id).and_then(|(parent, _)| trial.place(parent.id));
            if let Some(seen) = parent {
                outline(seen, Stroke::new(1.0, p.accent.gamma_multiply(0.35)));
            }
        }
        for id in ids {
            if let Some(seen) = trial.place(*id) {
                outline(seen, Stroke::new(1.5, p.accent));
            }
        }
        if let [id] = ids
            && let Some(seen) = trial.place(*id)
            && *id != screen.root.id
        {
            if !matches!(self.drag, Some(Drag::Order { .. } | Drag::Move { .. })) {
                for handle in HANDLES {
                    let place = Rect::from_center_size(
                        view.point(handle_place(seen, handle)),
                        vec2(7.0, 7.0),
                    );
                    painter.rect_filled(place, 1.0, p.window);
                    let line = Stroke::new(1.0, p.accent);
                    painter.rect_stroke(place, 1.0, line, StrokeKind::Inside);
                }
            }
            let scale = trial.scale();
            // What is written, unless something else decides. On the picture
            // sides are whole pixels, which can be less than a unit off.
            let side = |axis: usize| {
                let shown = seen.rect[axis + 2] / scale;
                let written = get(screen, *id).and_then(|part| part.values.get(SIZES[axis]));
                match written {
                    Some(Value::Number(v)) if (v - shown).abs() * scale <= 1.0 => v.round(),
                    _ => shown.round(),
                }
            };
            let (width, height) = (side(0), side(1));
            let lowest = seen.corners().map(|at| view.point(at));
            let bottom = lowest.iter().map(|at| at.y).fold(f32::MIN, f32::max);
            let middle = lowest.iter().map(|at| at.x).sum::<f32>() / 4.0;
            tag(
                painter,
                p,
                pos2(middle, bottom + 6.0),
                &format!("{width} × {height}"),
            );
        }
        match &self.drag {
            Some(Drag::Move { guides, .. }) => {
                let line = Stroke::new(1.0, p.warning);
                if let Some(x) = guides[0] {
                    painter.vline(view.point([x, 0.0]).x, area.y_range(), line);
                }
                if let Some(y) = guides[1] {
                    painter.hline(area.x_range(), view.point([0.0, y]).y, line);
                }
            }
            Some(Drag::Order {
                ids,
                target: Some(target),
            }) => self.paint_target(work, ids, *target, view, painter),
            _ => {}
        }
        if over.is_some_and(|_| self.drag.is_none())
            && let Some(at) = response.hover_pos()
            && let Some((_, handle)) = handle_at(work, view.pixel(at), view)
        {
            ui.set_cursor_icon(cursor(handle));
        }
    }

    /// A line where the parts would go, and the part that they would be in.
    fn paint_target(
        &self,
        work: &Work<'_>,
        ids: &[u32],
        target: Target,
        view: View,
        painter: &Painter,
    ) {
        let ink = Stroke::new(2.0, Color32::from_rgb(255, 180, 60));
        let (screen, trial) = (work.document.now(), &*work.trial);
        let Some((parent, seen)) = get(screen, target.parent).zip(trial.place(target.parent))
        else {
            return;
        };
        let points = seen.corners().map(|at| view.point(at)).to_vec();
        painter.add(egui::Shape::closed_line(
            points,
            Stroke::new(1.0, ink.color),
        ));
        let children = parent.children.iter().map(|child| child.id);
        let children: Vec<u32> = children.filter(|id| !ids.contains(id)).collect();
        if children.is_empty() || parent.part == Part::Stack {
            return;
        }
        let at = target
            .before
            .and_then(|id| children.iter().position(|c| *c == id));
        let at = at.unwrap_or(children.len());
        let rect = |at: usize| trial.place(children[at]).map(on_panel);
        let before = at.checked_sub(1).and_then(rect);
        let after = (at < children.len()).then(|| rect(at)).flatten();
        let axis = usize::from(!is_across(parent));
        let end = |r: [f32; 4]| r[axis] + r[axis + 2];
        let line = match (before, after) {
            (Some(a), Some(b)) if end(a) <= b[axis] => (end(a) + b[axis]) / 2.0,
            (_, Some(b)) => b[axis] - 3.0,
            (Some(a), None) => end(a) + 3.0,
            (None, None) => return,
        };
        let beside = after.or(before).unwrap_or_default();
        let (from, to) = (beside[1 - axis], beside[1 - axis] + beside[3 - axis]);
        let ends = match axis {
            0 => [[line, from], [line, to]],
            _ => [[from, line], [to, line]],
        };
        painter.line_segment(ends.map(|at| view.point(at)), ink);
    }
}

/// Between points of the interface and pixels of the panel.
#[derive(Clone, Copy)]
struct View {
    area: Rect,
    pixels: f32,
}

impl View {
    fn pixel(&self, at: Pos2) -> [f32; 2] {
        let from = (at - self.area.min) * self.pixels;
        [from.x, from.y]
    }

    fn point(&self, [x, y]: [f32; 2]) -> Pos2 {
        self.area.min + vec2(x, y) / self.pixels
    }
}

fn tag(painter: &Painter, p: &Palette, at: Pos2, text: &str) {
    let galley = painter.layout_no_wrap(text.to_owned(), theme::small(), p.on_selection);
    let size = galley.size() + vec2(8.0, 2.0);
    let place = Rect::from_min_size(pos2(at.x - size.x / 2.0, at.y), size);
    painter.rect_filled(place, 3.0, p.selection);
    painter.galley(place.min + vec2(4.0, 1.0), galley, p.on_selection);
}

fn choose(chosen: &mut Chosen, hit: Option<u32>, more: bool) {
    let Some(hit) = hit else {
        if !more {
            *chosen = Chosen::Screen;
        }
        return;
    };
    match chosen {
        Chosen::Parts(ids) if more => {
            if let Some(at) = ids.iter().position(|id| *id == hit) {
                ids.remove(at);
            } else {
                ids.insert(0, hit);
            }
            if ids.is_empty() {
                *chosen = Chosen::Screen;
            }
        }
        _ => *chosen = Chosen::Parts(vec![hit]),
    }
}

/// A part with where it and its parent are.
fn as_seen(work: &Work<'_>, id: u32) -> Option<(PartDef, Seen, Seen)> {
    let screen = work.document.now();
    let (parent, _) = parent_of(screen, id)?;
    let part = get(screen, id)?.clone();
    let place = |id| work.trial.place(id).cloned();
    Some((part, place(id)?, place(parent.id)?))
}

/// Puts changed parts in the place of those with their ids.
fn put(document: &mut Document, label: &str, token: u64, new: Vec<PartDef>) {
    document.change(label, token, |screen| {
        for part in new {
            if let Some(old) = get_mut(screen, part.id) {
                *old = part;
            }
        }
        Ok(())
    });
}

fn handle_place(seen: &Seen, [x, y]: Handle) -> [f32; 2] {
    let [left, top, width, height] = seen.rect;
    let at = |side: i8, from: f32, size: f32| from + size * (f32::from(side) + 1.0) / 2.0;
    seen.place.at([at(x, left, width), at(y, top, height)])
}

fn handle_at(work: &Work<'_>, at: [f32; 2], view: View) -> Option<(u32, Handle)> {
    let Chosen::Parts(ids) = &*work.chosen else {
        return None;
    };
    let [id] = ids[..] else {
        return None;
    };
    if id == work.document.now().root.id {
        return None;
    }
    let seen = work.trial.place(id)?;
    // Small parts have to be taken in the middle, too.
    let small = seen.rect[2].min(seen.rect[3]) * seen.place.scale();
    let reach = (REACH * view.pixels).min(small / 3.0).max(3.0);
    let near = HANDLES.map(|handle| (apart(handle_place(seen, handle), at), handle));
    let near = near.into_iter().min_by(|a, b| a.0.total_cmp(&b.0));
    near.filter(|(far, _)| *far <= reach)
        .map(|(_, handle)| (id, handle))
}

fn cursor(handle: Handle) -> CursorIcon {
    match handle {
        [0, _] => CursorIcon::ResizeVertical,
        [_, 0] => CursorIcon::ResizeHorizontal,
        [a, b] if a == b => CursorIcon::ResizeNwSe,
        _ => CursorIcon::ResizeNeSw,
    }
}

/// Whether children go side by side.
fn is_across(part: &PartDef) -> bool {
    let sideways = part.values.get("across") == Some(&Value::Flag(true));
    matches!(part.part, Part::Row | Part::Button | Part::Grid)
        || (part.part == Part::Scroll && sideways)
}

/// Where parts would go that are let go here.
fn target_at(screen: &ScreenDef, trial: &Trial, ids: &[u32], at: [f32; 2]) -> Option<Target> {
    let mut moving = Vec::new();
    for id in ids {
        if let Some(part) = get(screen, *id) {
            part.walk(&mut |_, part| moving.push(part.id));
        }
    }
    let under = trial.seen().iter().rev();
    let mut under = under.filter(|(id, seen)| seen.holds(at) && !moving.contains(id));
    let parent = under.find_map(|(id, _)| {
        let part = get(screen, *id)?;
        // Things rarely go into a button that is dragged over.
        (part.part.holds() && part.part != Part::Button).then_some(part)
    })?;
    let axis = usize::from(!is_across(parent));
    let before = parent
        .children
        .iter()
        .filter(|child| !ids.contains(&child.id));
    let before = before.filter(|child| !is_free(child)).find(|child| {
        let Some([left, top, width, height]) = trial.place(child.id).map(on_panel) else {
            return false;
        };
        if parent.part == Part::Grid {
            // In reading order.
            let same_line = at[1] < top + height;
            return at[1] < top || (same_line && at[0] < left + width / 2.0);
        }
        let middle = [left + width / 2.0, top + height / 2.0];
        at[axis] < middle[axis]
    });
    Some(Target {
        parent: parent.id,
        before: before.map(|child| child.id),
    })
}

/// Lets moved parts jump to the edges and middles of what is around them.
fn snap(
    work: &Work<'_>,
    before: &[(PartDef, Seen, Seen)],
    by: &mut [f32; 2],
    guides: &mut [Option<f32>; 2],
    near: f32,
) {
    let [(part, seen, parent)] = before else {
        return;
    };
    if !is_straight(seen) || !is_straight(parent) {
        return;
    }
    let mut around = vec![on_panel(parent)];
    if let Some((parent, _)) = parent_of(work.document.now(), part.id) {
        let others = parent.children.iter().filter(|child| child.id != part.id);
        let others = others.filter_map(|child| work.trial.place(child.id));
        around.extend(others.filter(|seen| is_straight(seen)).map(on_panel));
    }
    let own = on_panel(seen);
    for axis in 0..2 {
        let lines = |rect: [f32; 4]| {
            let (from, size) = (rect[axis], rect[axis + 2]);
            [from, from + size / 2.0, from + size]
        };
        let mut best = near;
        for line in around.iter().flat_map(|rect| lines(*rect)) {
            for edge in lines(own) {
                let way = line - (edge + by[axis]);
                if way.abs() < best.abs() {
                    best = way;
                    guides[axis] = Some(line);
                }
            }
        }
        if guides[axis].is_some() {
            by[axis] += best;
        }
    }
}

/// A picture from the list of files becomes a part.
fn drop_file(ui: &Ui, work: &mut Work<'_>, response: &Response, view: View) {
    let held = DragAndDrop::payload::<AssetDrag>(ui.ctx());
    if held.is_none_or(|held| held.kind != "texture") {
        return;
    }
    let Some(at) = response
        .hover_pos()
        .or(ui.input(|input| input.pointer.hover_pos()))
    else {
        return;
    };
    if !view.area.contains(at) {
        return;
    }
    ui.set_cursor_icon(CursorIcon::Copy);
    let Some(file) = response.dnd_release_payload::<AssetDrag>() else {
        return;
    };
    let screen = work.document.now();
    let target = target_at(screen, work.trial, &[], view.pixel(at));
    let target = target.unwrap_or(Target {
        parent: screen.root.id,
        before: None,
    });
    let folder = trial::folder(work.document.path()).to_owned();
    let picture = asset_db::catalog::relative_uri(&folder, &file.path);
    let mut ids = Vec::new();
    let done = work.document.edit("Add Picture", |screen| {
        let parent = get(screen, target.parent).ok_or("the part is gone")?;
        let place = |id| parent.children.iter().position(|child| child.id == id);
        let at = target
            .before
            .and_then(place)
            .unwrap_or(parent.children.len());
        let new = new_part(Part::Image).with("picture", &*picture);
        ids = parts::insert(screen, target.parent, at, vec![new])?;
        Ok(())
    });
    if done {
        *work.chosen = Chosen::Parts(ids);
    }
}

/// The mouse and the keys go to the screen.
fn play(ui: &Ui, trial: &mut Trial, response: &Response, view: View) {
    let events = ui.input(|input| input.events.clone());
    let over = response.contains_pointer();
    if !over {
        trial.input(Input::Gone);
    }
    let keys = response.has_focus();
    for event in events {
        match event {
            Event::PointerMoved(at) if over => trial.input(Input::Pointer(view.pixel(at))),
            Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                ..
            } if over => {
                trial.input(Input::Pointer(view.pixel(pos)));
                trial.input(Input::Button(pressed));
            }
            Event::MouseWheel { delta, .. } if over => trial.input(Input::Wheel(delta.y)),
            Event::Text(text) if keys && trial.is_typing() => trial.input(Input::Text(text)),
            Event::Key { key, pressed, .. } if keys => press(trial, key, pressed),
            _ => {}
        }
    }
    if response.has_focus() {
        // Arrows and Tab belong to the screen now.
        let all = egui::EventFilter {
            tab: true,
            horizontal_arrows: true,
            vertical_arrows: true,
            escape: true,
        };
        ui.memory_mut(|memory| memory.set_focus_lock_filter(response.id, all));
    }
    ui.ctx().request_repaint();
}

fn press(trial: &mut Trial, key: Key, down: bool) {
    use game_ui::Go;
    let go = match key {
        Key::ArrowLeft => Some((Go::Left, Typed::Left)),
        Key::ArrowRight => Some((Go::Right, Typed::Right)),
        Key::ArrowUp => Some((Go::Up, Typed::Home)),
        Key::ArrowDown => Some((Go::Down, Typed::End)),
        _ => None,
    };
    let typing = trial.is_typing();
    match (key, go) {
        (_, Some((_, typed))) if typing && matches!(typed, Typed::Left | Typed::Right) => {
            if down {
                trial.input(Input::Key(typed));
            }
        }
        (_, Some((go, _))) => trial.input(Input::Go(go, down)),
        (Key::Tab, _) => trial.input(Input::Go(Go::Next, down)),
        (Key::Escape, _) if down => trial.input(Input::Back),
        (Key::Enter, _) if typing => {
            if down {
                trial.input(Input::Key(Typed::Enter));
            }
        }
        (Key::Enter, _) => trial.input(Input::Accept(down)),
        (Key::Space, _) if !typing => trial.input(Input::Accept(down)),
        _ if typing && down => {
            let typed = match key {
                Key::Backspace => Typed::Backspace,
                Key::Delete => Typed::Delete,
                Key::Home => Typed::Home,
                Key::End => Typed::End,
                _ => return,
            };
            trial.input(Input::Key(typed));
        }
        _ => {}
    }
}
