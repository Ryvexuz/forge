//! The times above the timeline, and how the parts of the editor lie beside
//! each other.

use studio_ui::controls::button::Button;
use studio_ui::controls::scroll::scrollbar;
use studio_ui::controls::text::TextField;
use studio_ui::egui::{Painter, StrokeKind, UiBuilder, WidgetInfo};
use studio_ui::{
    Align2, Color32, CursorIcon, Icon, Id, Key, Palette, PointerButton, Rect, Sense, Shape, Stroke,
    Ui, Vec2, accesskit, pos2, theme, vec2,
};

use crate::film::{Chosen, Item, Kind};
use crate::lanes::{color_of, ink};
use crate::{Around, SequenceScreen};

const RULER: f32 = 40.0;
/// The upper part of the ruler has the notes and the loop.
const STRIP: f32 = 14.0;
/// What the list of tracks leaves for the timeline, at least.
const LEAST: f32 = 220.0;
const BAR: f32 = theme::size::SCROLLBAR;

/// What is dragged on the ruler.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Grab {
    Playhead,
    /// A new range from here.
    Range(f64),
    RangeStart,
    RangeEnd,
    /// The end of the sequence, in the step with this number.
    End(u64),
}

impl SequenceScreen {
    /// The list of tracks, the ruler, the tracks and the curves.
    pub(crate) fn timeline(
        &mut self,
        ui: &mut Ui,
        around: &mut Around<'_>,
    ) -> Option<&'static str> {
        let all = ui.available_rect_before_wrap();
        let most = (all.width() - LEAST).max(120.0);
        let width = self.list.width.clamp(120.0, most.max(120.0));
        let edge = all.left() + width;
        let split = Rect::from_x_y_ranges(edge - 2.0..=edge + 2.0, all.y_range());

        let bottom = all.bottom() - BAR;
        let height = (bottom - all.top() - RULER).max(60.0);
        let share = self.curves.as_ref().map_or(0.0, |pane| pane.share);
        let below = (height * share).round();
        let middle = bottom - below;
        let head = Rect::from_min_max(all.min, pos2(edge, all.top() + RULER));
        let list = Rect::from_min_max(head.left_bottom(), pos2(edge, middle));
        let right = all.right() - BAR;
        let ruler = Rect::from_min_max(pos2(edge, all.top()), pos2(right, all.top() + RULER));
        let lanes = Rect::from_min_max(ruler.left_bottom(), pos2(right, middle));

        if !self.framed && lanes.width() > 50.0 {
            self.framed = true;
            self.lanes.area = lanes;
            self.show_everything();
        }
        if self.run.is_some() && self.follow {
            // A page further, so that the picture stands still in between.
            let frame = self.times().frame(self.time);
            let x = self.view.x_of(lanes, frame);
            if x > lanes.right() - 8.0 || x < lanes.left() {
                self.view.start = frame - 24.0 / self.view.zoom;
            }
        }
        let clip = |ui: &mut Ui, area: Rect, id: &str| {
            let mut child = ui.new_child(UiBuilder::new().id_salt(id).max_rect(area));
            child.shrink_clip_rect(area);
            child
        };
        self.show_head(&mut clip(ui, head, "head"), head);
        let mut picked = self.show_lanes(&mut clip(ui, lanes, "lanes"), lanes);
        self.show_ruler(&mut clip(ui, ruler, "ruler"), ruler);
        let found = self.show_list(&mut clip(ui, list, "list"), list, around);
        picked = picked.or(found);
        if self.curves.is_some() {
            let legend = Rect::from_min_max(pos2(all.left(), middle), pos2(edge, bottom));
            let curves = Rect::from_min_max(pos2(edge, middle), pos2(all.right(), bottom));
            let mut child = clip(ui, legend.union(curves), "curves");
            let area = curves.with_max_x(right);
            let found = self.show_curves(&mut child, legend, area);
            picked = picked.or(found);
        }

        // Scroll bars.
        let tall = self
            .layout
            .rows
            .last()
            .map_or(0.0, crate::rows::Row::bottom)
            + 8.0;
        let mut offset = f64::from(self.lanes.scroll);
        let bar = Rect::from_min_max(lanes.right_top(), pos2(all.right(), lanes.bottom()));
        if tall > lanes.height() {
            let way = accesskit::Orientation::Vertical;
            scrollbar(
                ui,
                ui.scope_id().with("tracks bar"),
                bar,
                way,
                &mut offset,
                tall.into(),
            );
            self.lanes.scroll = offset as f32;
        }
        let zoom = self.view.zoom;
        let first = self.view.start.min(0.0);
        let shown = f64::from(lanes.width()) / zoom;
        let end = self.times().frame(self.length()) * 1.02;
        let last = (self.view.start + shown).max(end);
        let mut offset = (self.view.start - first) * zoom;
        let before = offset;
        let bar = Rect::from_min_max(pos2(edge, bottom), pos2(right, all.bottom()));
        ui.painter().rect_filled(
            Rect::from_min_max(pos2(all.left(), bottom), all.max),
            0.0,
            Palette::of(ui).bar,
        );
        let way = accesskit::Orientation::Horizontal;
        scrollbar(
            ui,
            ui.scope_id().with("time bar"),
            bar,
            way,
            &mut offset,
            (last - first) * zoom,
        );
        if (offset - before).abs() > 1e-6 {
            self.view.start = first + offset / zoom;
        }

        // The lines between the parts can be moved.
        let line = ui.interact(split, ui.scope_id().with("list width"), Sense::drag());
        let line = line.on_hover_cursor(CursorIcon::ResizeColumn);
        if line.dragged() {
            self.list.width = width + line.drag_delta().x;
        }
        let p = Palette::of(ui);
        let busy = line.hovered() || line.dragged();
        let stroke = Stroke::new(1.0, if busy { p.focus } else { p.border });
        ui.painter().vline(edge, all.y_range(), stroke);
        if let Some(pane) = &mut self.curves {
            let split = Rect::from_x_y_ranges(all.x_range(), middle - 2.0..=middle + 2.0);
            let line = ui.interact(split, ui.scope_id().with("curves height"), Sense::drag());
            let line = line.on_hover_cursor(CursorIcon::ResizeRow);
            if line.dragged() {
                pane.share = ((below - line.drag_delta().y) / height).clamp(0.15, 0.85);
            }
            let busy = line.hovered() || line.dragged();
            let stroke = Stroke::new(1.0, if busy { p.focus } else { p.border });
            ui.painter().hline(all.x_range(), middle, stroke);
        }
        picked
    }

    pub(crate) fn ruler_label_width(&self, painter: &Painter) -> f32 {
        let text = self.times().text(self.length());
        let galley = painter.layout_no_wrap(text, theme::small(), Color32::PLACEHOLDER);
        galley.size().x + 16.0
    }

    /// The time at the playhead, to be read and typed, and frames per second.
    pub(crate) fn time_field(&mut self, ui: &mut Ui) {
        let clock = self.times();
        let id = ui.scope_id().with("time field");
        let typing = ui.memory(|memory| memory.has_focus(id));
        let mut text = match typing {
            true => ui.data(|data| data.get_temp(id)).unwrap_or_default(),
            false => clock.text(self.time),
        };
        let field = TextField::new("Time").width(92.0).id(id);
        let outcome = field.show(ui, &mut text);
        if typing || outcome.edit.any() {
            ui.data_mut(|data| data.insert_temp(id, text.clone()));
        } else {
            ui.data_mut(|data| data.insert_temp(id, clock.text(self.time)));
        }
        if outcome.edit.committed {
            match clock.read(&text) {
                Some(time) => {
                    self.run = None;
                    self.go(time);
                }
                None if text.trim().is_empty() => {}
                None => self.document.problem = Some(format!("`{text}` is not a time")),
            }
        }
        let name = self.shown.name();
        let button = Button::new(name).hint("Shows time another way");
        if ui.add(button).clicked() {
            self.shown = self.shown.next();
        }
    }

    // --- The ruler ---------------------------------------------------------

    fn show_ruler(&mut self, ui: &mut Ui, area: Rect) {
        let id = ui.make_persistent_id("cutscene ruler");
        let response = ui.interact(area, id, Sense::click_and_drag());
        if response.has_focus() {
            crate::lanes::keep_arrows(ui, id);
        }
        self.view.follow_wheel(ui, area);
        let clock = self.times();
        let film = self.document.now();
        let strip = area.with_max_y(area.top() + STRIP);
        let end_at = f64::from(film.own.length);
        let x = |view: &studio_ui::controls::ruler::TimeView, time: f64| {
            view.x_of(area, clock.frame(time))
        };
        // Notes lie in the strip, and are chosen there.
        let notes: Vec<(Item, Rect, String)> = (film.own.notes.iter().enumerate())
            .map(|(at, note)| {
                let left = x(&self.view, note.at.into());
                let letters = note.text.chars().count() as f32;
                let size = vec2((12.0 + letters * 6.0).min(110.0), STRIP - 2.0);
                let rect = Rect::from_min_size(pos2(left, area.top() + 1.0), size);
                let item = Item {
                    kind: Kind::Note,
                    role: 0,
                    at,
                };
                (item, rect, note.text.clone())
            })
            .filter(|(_, rect, _)| rect.right() > area.left() && rect.left() < area.right())
            .collect();
        for (item, rect, text) in &notes {
            let note = ui.interact(
                rect.intersect(area),
                id.with(("item", item)),
                Sense::click_and_drag(),
            );
            let on = self.chosen.items.contains(item);
            note.widget_info(|| {
                let role = accesskit::Role::ListBoxOption;
                WidgetInfo::selected(role, true, on, format!("Note {text}"))
            });
            (ui.ctx()).accesskit_node_builder(note.id, |node| node.set_selected(on));
            if note.clicked() || note.drag_started() {
                let held = ui.input(|input| input.modifiers);
                if !on || note.clicked() {
                    self.click(Chosen::item(*item), held.command, held.shift);
                }
            }
            if note.double_clicked() {
                let at = self.film().at(*item).unwrap_or_default();
                self.go(at.into());
            }
            if note.drag_started()
                && let Some(from) = ui.input(|input| input.pointer.press_origin())
            {
                let grabbed = clock.seconds(self.view.time_at(area, from.x));
                self.begin_act(crate::lanes::Act::Move, grabbed, false);
            }
        }

        // What has a handle of its own: the ends of the loop and of the sequence.
        let mut handles = Vec::new();
        if let Some((from, to)) = self.range {
            handles.push((Grab::RangeStart, "Loop Start", from, strip));
            handles.push((Grab::RangeEnd, "Loop End", to, strip));
        }
        let low = area.with_min_y(strip.bottom());
        handles.push((Grab::End(0), "End of the Sequence", end_at, low));
        for (grab, name, time, band) in handles {
            let place = x(&self.view, time);
            if place < area.left() - 4.0 || place > area.right() + 4.0 {
                continue;
            }
            let rect =
                Rect::from_center_size(pos2(place, band.center().y), vec2(9.0, band.height()));
            let handle = ui.interact(rect, id.with(name), Sense::click_and_drag());
            let handle = handle.on_hover_cursor(CursorIcon::ResizeHorizontal);
            handle.widget_info(|| WidgetInfo::slider(true, clock.frame(time), name));
            ui.ctx().accesskit_node_builder(handle.id, |node| {
                node.set_value(clock.text(time));
            });
            let steps = self.steps_on(ui, handle.id, handle.has_focus());
            if steps != 0 {
                let to = clock.on_frame(time) + clock.seconds(steps as f64);
                let grab = match grab {
                    Grab::End(_) => Grab::End(self.document.token()),
                    grab => grab,
                };
                self.grab(grab, to);
            }
            if handle.drag_started_by(PointerButton::Primary) {
                self.list.grab = Some(match grab {
                    Grab::End(_) => Grab::End(self.document.token()),
                    grab => grab,
                });
            }
        }

        // The rest moves the playhead, or with Shift sets a new range.
        let down =
            response.is_pointer_button_down_on() && ui.input(|input| input.pointer.primary_down());
        let pointer = ui.input(|input| input.pointer.latest_pos());
        if down && self.list.grab.is_none() {
            let from = pointer.map_or(0.0, |at| clock.seconds(self.view.time_at(area, at.x)));
            let shift = ui.input(|input| input.modifiers.shift);
            self.list.grab = Some(if shift {
                Grab::Range(from)
            } else {
                Grab::Playhead
            });
            response.request_focus();
        }
        let held = ui.input(|input| input.pointer.primary_down());
        if let (Some(grab), Some(at)) = (self.list.grab, pointer) {
            let escape = ui.input(|input| input.key_pressed(Key::Escape));
            match grab {
                Grab::End(token) if escape => self.document.take_back(token),
                _ => {
                    let time = clock.seconds(self.view.time_at(area, at.x));
                    let time =
                        self.snapped_time(time, ui.input(|input| input.modifiers.shift), grab);
                    self.grab(grab, time);
                    if at.x < area.left() + 4.0 || at.x > area.right() - 4.0 {
                        self.view.reveal(area, clock.frame(time));
                        ui.request_repaint();
                    }
                }
            }
            if !held || escape {
                self.list.grab = None;
            }
        }

        let steps = self.steps_on(ui, id, response.has_focus());
        if steps != 0 {
            self.run = None;
            self.go(clock.on_frame(self.time) + clock.seconds(steps as f64));
        }
        let (time, length) = (self.time, self.length());
        response.widget_info(|| WidgetInfo::slider(true, clock.frame(time), "Playhead"));
        ui.ctx().accesskit_node_builder(id, |node| {
            node.set_value(clock.text(time));
            node.set_min_numeric_value(0.0);
            node.set_max_numeric_value(clock.frame(length));
            node.set_numeric_value_step(1.0);
        });
        if ui.is_rect_visible(area) {
            self.paint_ruler(ui, area, &notes);
            if response.has_focus() {
                let ring = Stroke::new(theme::size::FOCUS_RING, Palette::of(ui).focus);
                ui.painter()
                    .rect_stroke(area, 0.0, ring, StrokeKind::Inside);
            }
        }
    }

    /// Frames that a screen reader or the keyboard asks to go on.
    fn steps_on(&self, ui: &Ui, id: Id, focused: bool) -> i64 {
        use accesskit::Action;
        let asked =
            |action| ui.input(|input| input.num_accesskit_action_requests(id, action)) as i64;
        ui.ctx().accesskit_node_builder(id, |node| {
            node.add_action(Action::Increment);
            node.add_action(Action::Decrement);
        });
        let mut steps = asked(Action::Increment) - asked(Action::Decrement);
        if focused {
            let none = studio_ui::Modifiers::NONE;
            let count = |key| {
                let count = ui.input_mut(|input| input.count_and_consume_key(none, key));
                i64::try_from(count).unwrap_or(0)
            };
            steps += count(Key::ArrowRight) - count(Key::ArrowLeft);
        }
        steps
    }

    /// The playhead snaps to frames, and with Shift also to keys and edges.
    fn snapped_time(&mut self, time: f64, things: bool, grab: Grab) -> f64 {
        let on_things = things && grab == Grab::Playhead || grab != Grab::Playhead;
        let targets = match on_things && self.snap.on {
            true => {
                let mut times = self.targets(&Chosen::default());
                if grab == Grab::Playhead {
                    times.retain(|at| *at != self.time);
                }
                times
            }
            false => Vec::new(),
        };
        self.snapped(&[time], &targets, 0.0) + time
    }

    fn grab(&mut self, grab: Grab, time: f64) {
        let clock = self.times();
        let length = self.length();
        match grab {
            Grab::Playhead => self.put(time),
            Grab::Range(from) => {
                let from = clock.on_frame(from);
                self.set_range(Some((from.min(time), from.max(time))));
            }
            Grab::RangeStart => {
                if let Some((_, to)) = self.range {
                    let from = time.min(to - clock.seconds(1.0));
                    self.set_range(Some((from, to)));
                }
            }
            Grab::RangeEnd => {
                if let Some((from, _)) = self.range {
                    let to = time.max(from + clock.seconds(1.0)).min(length);
                    self.set_range(Some((from, to)));
                }
            }
            Grab::End(token) => {
                let length = clock.tidy(time.max(clock.seconds(1.0)));
                self.document.change("Length", token, |film| {
                    film.own.length = length;
                    Ok(())
                });
            }
        }
    }

    fn paint_ruler(&self, ui: &Ui, area: Rect, notes: &[(Item, Rect, String)]) {
        let p = Palette::of(ui);
        let painter = ui.painter().with_clip_rect(area);
        painter.rect_filled(area, 0.0, p.bar);
        let clock = self.times();
        let x = |time: f64| self.view.x_of(area, clock.frame(time));
        let strip = area.with_max_y(area.top() + STRIP);
        if let Some((from, to)) = self.range {
            let band =
                Rect::from_x_y_ranges(x(from)..=x(to), strip.y_range()).shrink2(vec2(0.0, 2.0));
            let ink = if self.again { p.accent } else { p.text_weak };
            painter.rect_filled(band, 2.0, ink.gamma_multiply(0.35));
            for end in [band.left(), band.right()] {
                painter.vline(end, strip.y_range(), Stroke::new(2.0, ink));
            }
        }
        let end = self.length();
        let outside = Rect::from_x_y_ranges(x(end).max(area.left())..=area.right(), area.y_range());
        if outside.is_positive() {
            painter.rect_filled(outside, 0.0, p.window.gamma_multiply(0.7));
        }
        let (step, parts) = self
            .view
            .steps(clock.whole_rate(), self.ruler_label_width(&painter));
        let small = (step / parts).max(1);
        let from = (self.view.start / small as f64).floor() as i64;
        let to = (self.view.time_at(area, area.right()) / small as f64).ceil() as i64;
        for tick in from.max(0)..=to {
            let frame = tick * small;
            let place = painter.round_to_pixel_center(self.view.x_of(area, frame as f64));
            let main = tick.rem_euclid(parts) == 0;
            let inside = clock.seconds(frame as f64) <= end + 1e-6;
            let ink = if inside {
                p.text_weak
            } else {
                p.control_border.gamma_multiply(0.6)
            };
            let height = if main { 9.0 } else { 5.0 };
            let stroke = Stroke::new(1.0, ink.gamma_multiply(if main { 1.0 } else { 0.6 }));
            painter.vline(place, area.bottom() - height..=area.bottom(), stroke);
            if main && inside {
                let text = clock.text(clock.seconds(frame as f64));
                let at = pos2(place + 4.0, area.bottom() - 14.0);
                painter.text(at, Align2::LEFT_CENTER, text, theme::small(), ink);
            }
        }
        for (item, rect, text) in notes {
            let on = self.chosen.items.contains(item);
            let own = self
                .film()
                .own
                .notes
                .get(item.at)
                .and_then(|note| note.color);
            let ink = own.map_or(ink(p, Kind::Note), color_of);
            painter.rect_filled(*rect, 2.0, if on { p.selection } else { p.panel });
            painter.vline(rect.left() + 1.0, rect.y_range(), Stroke::new(2.0, ink));
            let color = if on { p.on_selection } else { p.text };
            let inside = painter.with_clip_rect(rect.intersect(area));
            let at = rect.left_center() + vec2(5.0, 0.0);
            inside.text(at, Align2::LEFT_CENTER, text, theme::small(), color);
        }
        // The end of the sequence.
        let place = painter.round_to_pixel_center(x(end));
        let low = strip.bottom()..=area.bottom();
        painter.vline(place, low, Stroke::new(2.0, p.warning));
        let line = painter.round_to_pixel_center(area.bottom() - 0.5);
        painter.hline(area.x_range(), line, Stroke::new(1.0, p.border));
        // The playhead.
        let now = painter.round_to_pixel_center(x(self.time));
        painter.vline(
            now,
            strip.bottom()..=area.bottom(),
            Stroke::new(1.0, p.accent),
        );
        let top = strip.bottom() + 1.0;
        painter.add(Shape::convex_polygon(
            vec![
                pos2(now - 5.0, top),
                pos2(now + 5.0, top),
                pos2(now + 5.0, top + 5.0),
                pos2(now, top + 10.0),
                pos2(now - 5.0, top + 5.0),
            ],
            p.accent,
            Stroke::NONE,
        ));
    }

    /// What is over the list: search, and which tracks show.
    fn show_head(&mut self, ui: &mut Ui, area: Rect) {
        let p = Palette::of(ui);
        ui.painter().rect_filled(area, 0.0, p.bar);
        let line = ui.painter().round_to_pixel_center(area.bottom() - 0.5);
        ui.painter()
            .hline(area.x_range(), line, Stroke::new(1.0, p.border));
        let inner = area.shrink2(vec2(6.0, 8.0));
        self.list.search = Some(area);
        let builder = UiBuilder::new()
            .max_rect(inner)
            .layout(studio_ui::Layout::left_to_right(studio_ui::Align::Center));
        ui.scope_builder(builder, |ui| {
            ui.spacing_mut().item_spacing = Vec2::splat(4.0);
            let field = TextField::new("Search Tracks")
                .hint("Search tracks")
                .icon(Icon::Search)
                .width((inner.width() - 30.0).max(40.0));
            let _ = field.show(ui, &mut self.filter.text);
            let name = "Only Tracks With Something On Them";
            let button = Button::icon_only(Icon::Visible, name).selected(self.filter.used);
            if ui.add(button).clicked() {
                self.filter.used = !self.filter.used;
            }
        });
    }
}
