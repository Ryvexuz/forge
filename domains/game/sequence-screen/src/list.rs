//! The tracks on the left: what they are called, what they say at the playhead,
//! and what can be turned off or locked.

use std::collections::BTreeSet;
use std::sync::Arc;

use live_link::level_document::AssetKind;
use sequence::{RoleDef, Track};
use studio_ui::controls::drag;
use studio_ui::controls::menu::context_menu;
use studio_ui::controls::number::{NumberField, NumberSpec};
use studio_ui::controls::property::AssetDrag;
use studio_ui::controls::text::{TextField, select_all};
use studio_ui::egui::text::{LayoutJob, TextWrapping};
use studio_ui::egui::{Popup, StrokeKind, UiBuilder, WidgetInfo};
use studio_ui::{
    Align2, Color32, CursorIcon, Icon, Id, Key, Modifiers, Palette, PointerButton, Pos2, Rect,
    Response, Sense, Shape, Stroke, Ui, Vec2, accesskit, pos2, theme, vec2,
};

use crate::film::{CurveId, Film, Kind, is_color, is_switch};
use crate::lanes::{color_of, keep_arrows};
use crate::ops;
use crate::rows::{HEIGHT, Row, RowId, roles_in};
use crate::ruler::Grab;
use crate::{Around, SequenceScreen, commands, paths};

/// How far each track is moved to the right of the one that it is in.
const STEP: f32 = 14.0;
/// Width of a switch.
const SWITCH: f32 = 18.0;
/// Width of the number at the playhead.
const VALUE: f32 = 58.0;

pub struct List {
    pub id: Option<Id>,
    pub width: f32,
    /// Where the search field is.
    pub search: Option<Rect>,
    /// Where the numbers are.
    pub values: Option<Rect>,
    /// Whether the track that the keyboard is on has to come into view.
    pub reveal: bool,
    /// What is dragged on the ruler.
    pub(crate) grab: Option<Grab>,
    /// Where a choice of several tracks began.
    anchor: Option<RowId>,
    /// Roles that are dragged to another place, and the folder if it is one.
    carried: Option<Carried>,
    renamed: Option<Renamed>,
}

impl Default for List {
    fn default() -> Self {
        Self {
            id: None,
            width: 250.0,
            search: None,
            values: None,
            reveal: false,
            grab: None,
            anchor: None,
            carried: None,
            renamed: None,
        }
    }
}

struct Carried {
    roles: BTreeSet<usize>,
    folder: Option<String>,
}

struct Renamed {
    row: RowId,
    text: String,
    /// Whether the field was shown already.
    begun: bool,
}

/// Where roles come to when they are let go.
#[derive(Clone, Debug, PartialEq)]
struct Goal {
    before: Option<usize>,
    folder: String,
    /// Where the line is, or which track is lit.
    line: Result<f32, Rect>,
}

/// A command that puts something new on a track.
pub(crate) fn add_command(row: &RowId) -> Option<&'static str> {
    Some(match row {
        RowId::Own(Track::Cuts) => "add_cut",
        RowId::Own(Track::Marks) => "add_mark",
        RowId::Own(Track::Lines) => "add_line",
        RowId::Own(Track::Sounds) => "add_sound",
        RowId::Own(Track::Shots) => "add_shot",
        RowId::Clips(_) => "add_clip",
        RowId::Holds(_) => "add_hold",
        _ => return None,
    })
}

/// One line of text that ends in `…` when there is no room for all of it.
pub(crate) fn line(ui: &Ui, text: &str, width: f32, ink: Color32) -> Arc<studio_ui::egui::Galley> {
    let mut job = LayoutJob::simple_singleline(text.to_owned(), theme::body(), ink);
    job.wrap = TextWrapping::truncate_at_width(width.max(1.0));
    ui.painter().layout_job(job)
}

/// The numbers of a curve in a field.
pub(crate) fn spec_of(film: &Film, id: CurveId) -> NumberSpec {
    use studio_ui::units::Unit;
    let spec = NumberSpec::default().decimals(0, 3);
    match id {
        CurveId::Move { which: 0..3, .. } => spec.unit(Unit::LENGTH).speed(0.02),
        CurveId::Move { which: 3..6, .. } => spec.unit(Unit::DEGREES).speed(0.5),
        CurveId::Move { .. } => spec.speed(0.01),
        CurveId::Fade | CurveId::Bars => NumberSpec::percent().range(0.0, 1.0),
        CurveId::Value { .. } => match film.value_of(id) {
            Some(value) if is_switch(&value.of) => {
                NumberSpec::default().decimals(0, 0).range(0.0, 1.0)
            }
            Some(value) if is_color(&value.of, value.parts.len()) => spec.speed(0.005),
            _ => spec.speed(0.02),
        },
    }
}

impl SequenceScreen {
    pub(crate) fn show_list(
        &mut self,
        ui: &mut Ui,
        area: Rect,
        around: &mut Around<'_>,
    ) -> Option<&'static str> {
        let p = Palette::of(ui);
        ui.painter().rect_filled(area, 0.0, p.panel);
        let id = ui.make_persistent_id("cutscene tracks");
        self.list.id = Some(id);
        let back = ui.interact(area, id, Sense::click_and_drag());
        back.widget_info(|| WidgetInfo::labeled(accesskit::Role::Tree, true, "Tracks"));
        if back.has_focus() {
            keep_arrows(ui, id);
            self.walk(ui);
        }
        let over = ui.input(|input| input.pointer.hover_pos());
        if over.is_some_and(|at| area.contains(at)) && back.contains_pointer() {
            let way = ui.input_mut(|input| std::mem::take(&mut input.smooth_scroll_delta));
            self.lanes.scroll -= way.y;
        }
        if std::mem::take(&mut self.list.reveal) {
            let row = self.cursor.as_ref().and_then(|at| self.row_of(at));
            if let Some((top, bottom)) = row.map(|row| (row.top, row.top + HEIGHT)) {
                let scroll = self.lanes.scroll;
                self.lanes.scroll = scroll.min(top).max(bottom - area.height());
            }
        }

        let interact = back.interact_pointer_pos();
        let held = ui.input(|input| input.modifiers);
        if back.clicked() || back.secondary_clicked() || back.drag_started() {
            back.request_focus();
        }
        if back.double_clicked()
            && let Some(row) = interact.and_then(|at| self.row_at(area, at.y).cloned())
        {
            self.begin_name(&row.id);
        } else if back.clicked()
            && let Some(at) = interact
        {
            let row = self.row_at(area, at.y).map(|row| row.id.clone());
            self.click_track(row, held.command, held.shift);
        }
        if back.secondary_clicked()
            && let Some(row) = interact.and_then(|at| self.row_at(area, at.y).cloned())
            && !self.tracks.contains(&row.id)
        {
            self.click_track(Some(row.id), false, false);
        }
        let menu = commands::on_tracks();
        let mut picked = context_menu(&back, &mut self.commands, &menu);
        self.carry(ui, area, &back);
        self.drop_files(ui, &back);

        let right = area.right() - 3.0 * SWITCH - 4.0;
        let numbers = Rect::from_x_y_ranges(right - VALUE..=right, area.y_range());
        self.list.values = Some(numbers);
        let pointer = over.filter(|_| back.contains_pointer());
        for at in self.visible_rows(area) {
            let row = self.layout.rows[at].clone();
            let top = area.top() + row.top - self.lanes.scroll;
            let rect = Rect::from_min_size(pos2(area.left(), top), vec2(area.width(), HEIGHT));
            let whole = rect.with_max_y(top + row.height());
            let hovered = pointer.is_some_and(|at| whole.contains(at));
            let found = self.show_track(ui, &row, rect, whole, hovered, around);
            picked = picked.or(found);
        }
        if let Some(goal) = self.goal(ui, area) {
            let stroke = Stroke::new(2.0, p.accent);
            match goal.line {
                Ok(y) => {
                    ui.painter().hline(area.x_range(), y, stroke);
                }
                Err(rect) => {
                    let inside = StrokeKind::Inside;
                    ui.painter().rect_stroke(rect, 2.0, stroke, inside);
                }
            }
        }
        if back.has_focus() {
            let ring = Stroke::new(theme::size::FOCUS_RING, p.focus);
            ui.painter()
                .rect_stroke(area, 0.0, ring, StrokeKind::Inside);
        }
        picked
    }

    fn row_of(&self, id: &RowId) -> Option<&Row> {
        self.layout.rows.iter().find(|row| row.id == *id)
    }

    // --- One track ---------------------------------------------------------

    fn show_track(
        &mut self,
        ui: &mut Ui,
        row: &Row,
        rect: Rect,
        whole: Rect,
        hovered: bool,
        around: &mut Around<'_>,
    ) -> Option<&'static str> {
        let p = Palette::of(ui);
        let film = self.document.now();
        let label = row.id.label(film);
        let on = self.tracks.contains(&row.id);
        let id = ui.scope_id().with(&row.id);
        let node = ui.interact(whole, id, Sense::hover());
        node.widget_info(|| {
            WidgetInfo::selected(accesskit::Role::TreeItem, true, on, label.clone())
        });
        ui.ctx().accesskit_node_builder(id, |node| {
            node.set_level(row.depth + 1);
            node.set_selected(on);
            node.add_action(accesskit::Action::Click);
            if let Some(open) = row.open {
                node.set_expanded(open);
                node.add_action(match open {
                    true => accesskit::Action::Collapse,
                    false => accesskit::Action::Expand,
                });
            }
        });
        let asked = |action| ui.input(|input| input.has_accesskit_action_request(id, action));
        let clicked = asked(accesskit::Action::Click);
        let turned = asked(accesskit::Action::Collapse) || asked(accesskit::Action::Expand);

        let fill = match (on, hovered) {
            (true, _) => Some(p.selection_idle),
            (false, true) => Some(p.row_hover),
            _ => None,
        };
        let painter = ui.painter().clone();
        if let Some(fill) = fill {
            painter.rect_filled(whole, 0.0, fill);
        }
        let edge = painter.round_to_pixel_center(whole.bottom() - 0.5);
        let stroke = Stroke::new(1.0, p.border.gamma_multiply(0.6));
        painter.hline(whole.x_range(), edge, stroke);
        if self.cursor.as_ref() == Some(&row.id) && !on {
            let stroke = Stroke::new(1.0, p.focus.gamma_multiply(0.6));
            painter.rect_stroke(whole.shrink(1.0), 0.0, stroke, StrokeKind::Inside);
        }

        // The small arrow, the picture and the name.
        let plays = row.id.plays(film);
        let ink = if plays { p.text } else { p.text_disabled };
        let mut x = rect.left() + 4.0 + row.depth as f32 * STEP;
        let middle = rect.center().y;
        let square = |x: f32| Rect::from_center_size(pos2(x + 7.0, middle), Vec2::splat(12.0));
        let mut opens = turned;
        if let Some(open) = row.open {
            let icon = if open {
                Icon::ChevronDown
            } else {
                Icon::ChevronRight
            };
            let place = Rect::from_center_size(pos2(x + 7.0, middle), vec2(16.0, HEIGHT));
            // The arrow keys do the same, so that Tab need not stop here.
            let arrow = ui.interact(place, id.with("open"), Sense::CLICK);
            let name = format!("{} {label}", if open { "Close" } else { "Open" });
            arrow.widget_info(|| WidgetInfo::labeled(accesskit::Role::Button, true, &name));
            let ink = if arrow.hovered() { p.text } else { p.text_weak };
            icon.paint(&painter, square(x), ink);
            opens |= arrow.clicked();
        }
        x += 16.0;
        let color = row.id.role().filter(|_| matches!(row.id, RowId::Role(_)));
        let color = color.and_then(|role| film.roles[role].color).map(color_of);
        row.icon
            .paint(&painter, square(x), color.unwrap_or(p.text_weak));
        x += 18.0;
        let curves = row.id.curves(film);
        let number = match (&row.id, &curves[..]) {
            (RowId::Role(_) | RowId::Folder(_), _) => None,
            (_, [one]) => Some(*one),
            _ => None,
        };
        let switches = rect.right() - 3.0 * SWITCH - 4.0;
        let end = if number.is_some() {
            switches - VALUE
        } else {
            switches
        };
        let name = Rect::from_min_max(pos2(x, rect.top()), pos2(end - 4.0, rect.bottom()));
        let is_named = |renamed: &Renamed| renamed.row == row.id;
        if self.list.renamed.as_ref().is_some_and(is_named) {
            self.name_field(ui, name.with_max_x(rect.right() - 4.0), id);
            return None;
        }
        let galley = line(ui, &row.name, name.width(), ink);
        let at = Align2::LEFT_CENTER.anchor_size(name.left_center(), galley.size());
        painter.galley(at.min, galley, ink);

        // What it says at the playhead.
        if let Some(curve) = number {
            let place = Rect::from_min_max(
                pos2(switches - VALUE, rect.top() + 2.0),
                pos2(switches - 2.0, rect.bottom() - 2.0),
            );
            self.number(ui, place, id.with("value"), curve, &label, around);
        }
        let picked = self.switches(ui, rect, id, row, &label, hovered || on);

        if clicked {
            self.click_track(Some(row.id.clone()), false, false);
        }
        if opens {
            self.turn(&row.id, !row.open.unwrap_or(false));
        }
        picked
    }

    /// A number that becomes a key when it is changed.
    fn number(
        &mut self,
        ui: &mut Ui,
        place: Rect,
        id: Id,
        curve: CurveId,
        label: &str,
        around: &mut Around<'_>,
    ) {
        let film = self.document.now();
        if film.is_curve_locked(curve) {
            return;
        }
        let value = film.curve(curve).and_then(|c| c.at(self.time));
        let Some(value) = value.or_else(|| self.value_now(around.stage, curve)) else {
            return;
        };
        let spec = spec_of(film, curve);
        let mut values = [f64::from(value)];
        let mut child = ui.new_child(UiBuilder::new().max_rect(place).id_salt(id));
        let field = NumberField::new(label, spec).width(place.width()).id(id);
        let edit = field.show(&mut child, &mut values).edit;
        let at = self.times().tidy(self.time);
        self.document.apply("Key", edit, |film| {
            ops::set_key(film, curve, at, values[0] as f32);
            Ok(())
        });
    }

    /// Key or new, on or off, and lock.
    fn switches(
        &mut self,
        ui: &Ui,
        rect: Rect,
        id: Id,
        row: &Row,
        label: &str,
        strong: bool,
    ) -> Option<&'static str> {
        let p = Palette::of(ui);
        let mut left = rect.right() - 3.0 * SWITCH - 4.0;
        let mut button = |name: String, icon: Option<Icon>, lit: bool| -> (bool, Rect) {
            let place = Rect::from_min_size(pos2(left, rect.top()), vec2(SWITCH, HEIGHT));
            left += SWITCH;
            let button = ui.interact(place, id.with(&name), Sense::CLICK);
            let role = accesskit::Role::Button;
            button.widget_info(|| WidgetInfo::labeled(role, true, &name));
            let ink = match (button.hovered(), lit, strong) {
                (true, ..) => p.text,
                (_, true, _) => p.warning,
                (_, _, true) => p.text_weak,
                _ => p.text_disabled.gamma_multiply(0.6),
            };
            let place = Rect::from_center_size(place.center(), Vec2::splat(12.0));
            if let Some(icon) = icon {
                icon.paint(ui.painter(), place, ink);
            }
            (button.on_hover_text(name).clicked(), place)
        };
        let mut picked = None;
        let has_curves = row.id.kind().is_none();
        if has_curves {
            let (clicked, place) = button(format!("Key {label}"), None, false);
            let times = self.key_times(&row.id);
            let at = self.times().tidy(self.time);
            let next = times.partition_point(|time| *time < at);
            let here = times.get(next) == Some(&at);
            let c = place.center();
            let points = [
                vec2(0.0, -4.5),
                vec2(4.5, 0.0),
                vec2(0.0, 4.5),
                vec2(-4.5, 0.0),
            ];
            let fill = if here { p.accent } else { Color32::TRANSPARENT };
            let edge = match (here, strong) {
                (true, _) => p.accent,
                (_, true) => p.text_weak,
                _ => p.text_disabled.gamma_multiply(0.6),
            };
            let points = points.map(|by| c + by).to_vec();
            let line = Stroke::new(1.0, edge);
            ui.painter().add(Shape::convex_polygon(points, fill, line));
            if clicked {
                self.click_track(Some(row.id.clone()), false, false);
                picked = Some("key");
            }
        } else if let Some(command) = add_command(&row.id) {
            if button(format!("Add to {label}"), Some(Icon::Plus), false).0 {
                self.click_track(Some(row.id.clone()), false, false);
                picked = Some(command);
            }
        }
        let film = self.document.now();
        let (off, locked) = (row.id.is_off(film), row.id.is_locked(film));
        let left = rect.right() - 2.0 * SWITCH - 4.0;
        let mut change = None;
        for (at, lock, state) in [(0.0, false, off), (1.0, true, locked)] {
            let Some(state) = state else {
                continue;
            };
            let (icon, word) = match (lock, state) {
                (false, false) => (Icon::Visible, "Turn Off"),
                (false, true) => (Icon::Hidden, "Turn On"),
                (true, false) => (Icon::Unlocked, "Lock"),
                (true, true) => (Icon::Locked, "Unlock"),
            };
            let place =
                Rect::from_min_size(pos2(left + at * SWITCH, rect.top()), vec2(SWITCH, HEIGHT));
            let name = format!("{word} {label}");
            let button = ui.interact(place, id.with(("switch", lock)), Sense::CLICK);
            button.widget_info(|| WidgetInfo::labeled(accesskit::Role::Button, true, &name));
            let ink = match (button.hovered(), state, strong) {
                (true, ..) => p.text,
                (_, true, _) => p.warning,
                (_, _, true) => p.text_weak,
                _ => p.text_disabled.gamma_multiply(0.6),
            };
            let place = Rect::from_center_size(place.center(), Vec2::splat(12.0));
            icon.paint(ui.painter(), place, ink);
            if button.on_hover_text(name).clicked() {
                change = Some((lock, !state));
            }
        }
        if let Some((lock, on)) = change {
            // Together with the others that are chosen, if it is one of them.
            let tracks: Vec<RowId> = match self.tracks.contains(&row.id) {
                true => self.tracks.iter().cloned().collect(),
                false => vec![row.id.clone()],
            };
            self.set_switch(&tracks, lock, on);
        }
        picked
    }

    // --- Choosing ----------------------------------------------------------

    /// Ctrl adds or takes away, and Shift takes everything up to there.
    pub(crate) fn click_track(&mut self, row: Option<RowId>, toggles: bool, reaches: bool) {
        let Some(row) = row else {
            if !toggles && !reaches {
                self.tracks.clear();
                self.chosen.clear();
            }
            return;
        };
        self.chosen.clear();
        let place = |id: &RowId| self.layout.rows.iter().position(|row| row.id == *id);
        let from = self
            .list
            .anchor
            .as_ref()
            .and_then(place)
            .filter(|_| reaches);
        if let Some((from, to)) = from.zip(place(&row)) {
            let rows = &self.layout.rows[from.min(to)..=from.max(to)];
            self.tracks = rows.iter().map(|row| row.id.clone()).collect();
        } else {
            if !toggles {
                self.tracks.clear();
            }
            if toggles && self.tracks.contains(&row) {
                self.tracks.remove(&row);
            } else {
                self.tracks.insert(row.clone());
            }
            self.list.anchor = Some(row.clone());
        }
        self.cursor = Some(row);
        self.pin();
    }

    fn turn(&mut self, row: &RowId, open: bool) {
        let key = row.key(self.document.now());
        match open {
            true => self.open.insert(key),
            false => self.open.remove(&key),
        };
    }

    /// The keyboard on the list.
    fn walk(&mut self, ui: &Ui) {
        let take = |held, key| ui.input_mut(|input| input.consume_key(held, key));
        if take(Modifiers::NONE, Key::F2)
            && let Some(row) = self.cursor.clone()
        {
            self.begin_name(&row);
        }
        for (key, up) in [(Key::ArrowUp, true), (Key::ArrowDown, false)] {
            if take(Modifiers::ALT, key) {
                self.step_roles(up);
            }
        }
        let rows = self.layout.rows.len();
        if rows == 0 {
            return;
        }
        let here = self.cursor.as_ref();
        let here = here.and_then(|id| self.layout.rows.iter().position(|row| row.id == *id));
        let mut to = None;
        for (held, reaches) in [(Modifiers::NONE, false), (Modifiers::SHIFT, true)] {
            for (key, at) in [
                (Key::ArrowUp, here.map_or(0, |at| at.saturating_sub(1))),
                (Key::ArrowDown, here.map_or(0, |at| (at + 1).min(rows - 1))),
                (Key::Home, 0),
                (Key::End, rows - 1),
            ] {
                if take(held, key) {
                    to = Some((at, reaches));
                }
            }
        }
        if let Some(at) = here {
            let row = self.layout.rows[at].clone();
            if take(Modifiers::NONE, Key::ArrowLeft) {
                if row.open == Some(true) {
                    self.turn(&row.id, false);
                } else {
                    let above = self.layout.rows[..at].iter();
                    let parent = above.rev().position(|other| other.depth < row.depth);
                    to = parent.map(|up| (at - 1 - up, false));
                }
            }
            if take(Modifiers::NONE, Key::ArrowRight) {
                match row.open {
                    Some(false) => self.turn(&row.id, true),
                    Some(true) => to = Some(((at + 1).min(rows - 1), false)),
                    None => {}
                }
            }
        }
        if let Some((at, reaches)) = to {
            let row = self.layout.rows[at].id.clone();
            self.click_track(Some(row), false, reaches);
            self.list.reveal = true;
        }
    }

    // --- Names -------------------------------------------------------------

    pub(crate) fn begin_name(&mut self, row: &RowId) {
        let film = self.document.now();
        let text = match row {
            RowId::Role(role) => film.roles.get(*role).map(|role| role.name.clone()),
            RowId::Folder(folder) => folder.rsplit('/').next().map(str::to_owned),
            _ => None,
        };
        self.list.renamed = text.map(|text| Renamed {
            row: row.clone(),
            text,
            begun: false,
        });
    }

    fn name_field(&mut self, ui: &mut Ui, place: Rect, id: Id) {
        let Some(mut renamed) = self.list.renamed.take() else {
            return;
        };
        let id = id.with("name");
        let place = place.shrink2(vec2(0.0, 1.0));
        let mut child = ui.new_child(UiBuilder::new().max_rect(place).id_salt(id));
        let field = TextField::new("New Name").width(place.width()).id(id);
        let outcome = field.show(&mut child, &mut renamed.text);
        if !renamed.begun {
            renamed.begun = true;
            outcome.response.request_focus();
            select_all(ui, id, &renamed.text);
            self.list.renamed = Some(renamed);
            ui.request_repaint();
            return;
        }
        let given_up = ui.input(|input| input.key_pressed(Key::Escape));
        if outcome.response.has_focus() && !given_up {
            self.list.renamed = Some(renamed);
            return;
        }
        if !given_up {
            self.rename(&renamed.row, &renamed.text);
        }
        if let Some(list) = self.list.id {
            ui.memory_mut(|memory| memory.request_focus(list));
        }
    }

    pub(crate) fn rename(&mut self, row: &RowId, to: &str) {
        let to = to.trim();
        match row {
            RowId::Role(role) => {
                let film = self.document.now();
                let was_open = self.open.contains(&row.key(film));
                let solo = film.roles.get(*role).map(|role| role.name.clone());
                let done = (self.document).edit("Rename Role", |film| ops::rename(film, *role, to));
                if done {
                    let key = row.key(self.document.now());
                    if was_open {
                        self.open.insert(key);
                    }
                    if let Some(name) = solo {
                        if self.only.remove(&name) {
                            self.only.insert(to.to_owned());
                        }
                        self.casting
                            .push(crate::Casting::Renamed(name, to.to_owned()));
                    }
                }
            }
            RowId::Folder(folder) => {
                let name = to.replace('/', " ");
                if name.is_empty() {
                    self.document.problem = Some("a folder needs a name".to_owned());
                    return;
                }
                let above = paths::folder(folder);
                let new = join(above, &name);
                let film = self.document.now();
                let was_open = self.open.contains(&row.key(film));
                let folder = folder.clone();
                let done = self.document.edit("Rename Folder", |film| {
                    for role in roles_in(film, &folder) {
                        if let Some(role) = film.role_mut(role) {
                            role.folder = format!("{new}{}", &role.folder[folder.len()..]);
                        }
                    }
                    Ok(())
                });
                if done {
                    let row = RowId::Folder(new);
                    if was_open {
                        self.open.insert(row.key(self.document.now()));
                    }
                    self.tracks = [row.clone()].into();
                    self.cursor = Some(row);
                }
            }
            _ => {}
        }
    }

    /// Roles whose tracks are chosen, and those in chosen folders.
    pub(crate) fn chosen_roles(&self) -> BTreeSet<usize> {
        let film = self.film();
        let mut roles = BTreeSet::new();
        for track in &self.tracks {
            match track {
                RowId::Role(role) => {
                    roles.insert(*role);
                }
                RowId::Folder(folder) => roles.extend(roles_in(film, folder)),
                _ => {}
            }
        }
        roles
    }

    /// Puts the chosen roles in a new folder and asks for its name.
    pub(crate) fn group(&mut self) {
        let roles = self.chosen_roles();
        let film = self.document.now();
        let Some(first) = roles.iter().next().and_then(|&role| film.roles.get(role)) else {
            return;
        };
        let above = match self
            .tracks
            .iter()
            .find(|track| matches!(track, RowId::Folder(_)))
        {
            Some(RowId::Folder(folder)) => paths::folder(folder).to_owned(),
            _ => first.folder.clone(),
        };
        let taken = |path: &String| !roles_in(film, path).is_empty();
        let names = std::iter::once("Folder".to_owned());
        let names = names.chain((2..).map(|number| format!("Folder {number}")));
        let mut paths = names.map(|name| join(&above, &name));
        let Some(folder) = paths.find(|path| !taken(path)) else {
            return;
        };
        let done = self.document.edit("Put in a Folder", |film| {
            for &role in &roles {
                if let Some(role) = film.role_mut(role) {
                    // Folders keep what is in them.
                    let inside = is_inside(&role.folder, &above) || above.is_empty();
                    let rest = if inside {
                        &role.folder[above.len()..]
                    } else {
                        ""
                    };
                    role.folder = join(&folder, rest.trim_start_matches('/'));
                }
            }
            Ok(())
        });
        if done {
            let mut path = String::new();
            for part in folder.split('/') {
                path = join(&path, part);
                let key = RowId::Folder(path.clone()).key(self.document.now());
                self.open.insert(key);
            }
            let row = RowId::Folder(folder);
            self.tracks = [row.clone()].into();
            self.cursor = Some(row.clone());
            self.list.reveal = true;
            self.begin_name(&row);
        }
    }

    // --- Order -------------------------------------------------------------

    /// One place up or down, among those in the same folder.
    fn step_roles(&mut self, up: bool) {
        let roles = self.chosen_roles();
        let film = self.document.now();
        let (Some(&first), Some(&last)) = (roles.first(), roles.last()) else {
            return;
        };
        let folder = film.roles[first].folder.clone();
        let beside = |role: &usize| film.roles[*role].folder == folder && !roles.contains(role);
        let before = match up {
            true => (0..first).rev().find(beside),
            false => match (last + 1..film.roles.len()).find(beside) {
                Some(next) => Some(next + 1).filter(|next| *next < film.roles.len()),
                None => return,
            },
        };
        if up && before.is_none() {
            return;
        }
        // One that is moved itself is no place to go before.
        let before = before.and_then(|at| (at..film.roles.len()).find(|r| !roles.contains(r)));
        self.move_roles(&roles, before, None, &folder);
    }

    fn move_roles(
        &mut self,
        roles: &BTreeSet<usize>,
        before: Option<usize>,
        carried: Option<&str>,
        to: &str,
    ) {
        let film = self.document.now();
        // A folder comes along with those inside it.
        let folders: Vec<String> = roles
            .iter()
            .filter_map(|&role| {
                let own = film.roles.get(role)?.folder.as_str();
                Some(match carried {
                    Some(folder) => {
                        let above = paths::folder(folder);
                        let rest = own.strip_prefix(above).unwrap_or(own);
                        join(to, rest.trim_start_matches('/'))
                    }
                    None => to.to_owned(),
                })
            })
            .collect();
        let mut now = BTreeSet::new();
        let done = self.document.edit("Move Tracks", |film| {
            now = ops::move_roles(film, roles, before, to);
            for (&role, folder) in now.iter().zip(folders) {
                if let Some(role) = film.role_mut(role).filter(|role| role.folder != folder) {
                    role.folder = folder;
                }
            }
            Ok(())
        });
        if !done {
            return;
        }
        self.tracks = match carried {
            Some(folder) => {
                let name = folder.rsplit('/').next().unwrap_or(folder);
                [RowId::Folder(join(to, name))].into()
            }
            None => now.into_iter().map(RowId::Role).collect(),
        };
        self.cursor = self.tracks.first().cloned();
        self.pinned.clear();
        self.pin();
    }

    fn carry(&mut self, ui: &Ui, area: Rect, back: &Response) {
        if back.drag_started_by(PointerButton::Primary)
            && let Some(from) = ui.input(|input| input.pointer.press_origin())
            && let Some(row) = self.row_at(area, from.y).map(|row| row.id.clone())
            && matches!(row, RowId::Role(_) | RowId::Folder(_))
        {
            if !self.tracks.contains(&row) {
                self.click_track(Some(row.clone()), false, false);
            }
            let folder = match (&row, self.tracks.len()) {
                (RowId::Folder(folder), 1) => Some(folder.clone()),
                _ => None,
            };
            self.list.carried = Some(Carried {
                roles: self.chosen_roles(),
                folder,
            });
        }
        if self.list.carried.is_none() {
            return;
        }
        if ui.input(|input| input.key_pressed(Key::Escape)) {
            self.list.carried = None;
            ui.ctx().stop_dragging();
            return;
        }
        ui.set_cursor_icon(CursorIcon::Grabbing);
        // At the edges the list goes on.
        if let Some(at) = ui.input(|input| input.pointer.latest_pos()) {
            let by = (at.y - area.bottom() + 12.0).max(0.0) - (area.top() + 12.0 - at.y).max(0.0);
            if by != 0.0 {
                self.lanes.scroll += by.clamp(-12.0, 12.0) * 0.5;
                ui.request_repaint();
            }
        }
        if !back.dragged() {
            let goal = self.goal(ui, area);
            if let (Some(goal), Some(carried)) = (goal, self.list.carried.take()) {
                let folder = carried.folder.as_deref();
                self.move_roles(&carried.roles, goal.before, folder, &goal.folder);
            }
            self.list.carried = None;
        }
    }

    /// Where the roles that are dragged would come to.
    fn goal(&self, ui: &Ui, area: Rect) -> Option<Goal> {
        let carried = self.list.carried.as_ref()?;
        let at: Pos2 = ui.input(|input| input.pointer.latest_pos())?;
        let film = self.film();
        let rows = &self.layout.rows;
        let y = at.y - area.top() + self.lanes.scroll;
        let under = rows.partition_point(|row| row.bottom() <= y);
        let place = |y: f32| area.top() + y - self.lanes.scroll;
        let mut next = under;
        if let Some(row) = rows.get(under) {
            let share = (y - row.top) / row.height();
            if let RowId::Folder(folder) = &row.id
                && (0.25..=0.75).contains(&share)
            {
                let own = carried.folder.as_deref();
                if own.is_some_and(|own| is_inside(folder, own)) {
                    return None;
                }
                let rect =
                    Rect::from_x_y_ranges(area.x_range(), place(row.top)..=place(row.bottom()));
                return Some(Goal {
                    before: None,
                    folder: folder.clone(),
                    line: Err(rect),
                });
            }
            next += usize::from(share > 0.5);
        }
        // Between tracks of one role is behind the role.
        let is_place = |row: &Row| matches!(row.id, RowId::Role(_) | RowId::Folder(_));
        while rows.get(next).is_some_and(|row| !is_place(row)) {
            next += 1;
        }
        let line = rows.get(next).map(|row| row.top);
        let line = line.or(rows.last().map(Row::bottom)).unwrap_or(0.0);
        let (before, folder) = match rows.get(next).map(|row| &row.id) {
            Some(RowId::Role(role)) => (Some(*role), film.roles[*role].folder.clone()),
            Some(RowId::Folder(folder)) => (
                roles_in(film, folder).first().copied(),
                paths::folder(folder).to_owned(),
            ),
            _ => (None, String::new()),
        };
        if carried
            .folder
            .as_deref()
            .is_some_and(|own| is_inside(&folder, own))
        {
            return None;
        }
        // Roles that are moved themselves are no place to go before.
        let count = film.roles.len();
        let before = before.and_then(|at| (at..count).find(|r| !carried.roles.contains(r)));
        Some(Goal {
            before,
            folder,
            line: Ok(place(line)),
        })
    }

    /// Sounds and other sequences from the project come to the playhead.
    fn drop_files(&mut self, ui: &Ui, back: &Response) {
        let kind_of = |file: &AssetDrag| match file.kind.as_str() {
            kind if kind == AssetKind::Sound.as_str() => Some(Kind::Sound),
            kind if kind == AssetKind::Sequence.as_str() => Some(Kind::Shot),
            _ => None,
        };
        let fits = |file: &AssetDrag| kind_of(file).is_some();
        let accepts = |carried: &drag::Carried| {
            let files = carried.items::<AssetDrag>();
            files.is_some_and(|files| files.iter().all(fits))
        };
        let mut files = Vec::new();
        if let Some(over) = drag::over(ui, back, accepts) {
            if over.dropped {
                files = over.carried.items::<AssetDrag>().unwrap_or(&[]).to_vec();
            }
        } else if back
            .dnd_hover_payload::<AssetDrag>()
            .is_some_and(|file| fits(&file))
            && let Some(file) = back.dnd_release_payload::<AssetDrag>()
        {
            files.push((*file).clone());
        }
        for file in files {
            if let Some(kind) = kind_of(&file) {
                self.add_file(kind, &file.path, self.time, None);
            }
        }
    }

    /// A role that is made from a prefab of the level when it plays.
    pub(crate) fn add_figure(&mut self, prefab: &str) {
        let mut new = 0;
        let done = self.document.edit("Add Role", |film| {
            let name = ops::free_name(film, prefab);
            film.roles.push(Arc::new(RoleDef {
                name,
                spawn: Some(prefab.to_owned()),
                ..RoleDef::default()
            }));
            new = film.roles.len() - 1;
            Ok(())
        });
        if done {
            self.click_track(Some(RowId::Role(new)), false, false);
            self.turn(&RowId::Role(new), true);
            self.list.reveal = true;
        }
    }

    /// Whether something is typed in the list, so that keys are not commands.
    pub(crate) fn is_naming(&self, ctx: &studio_ui::Context) -> bool {
        self.list.renamed.is_some() && !Popup::is_any_open(ctx)
    }
}

/// A folder in another one.
fn join(above: &str, name: &str) -> String {
    match (above, name) {
        ("", name) => name.to_owned(),
        (above, "") => above.to_owned(),
        (above, name) => format!("{above}/{name}"),
    }
}

/// Whether a folder is another one or in it.
fn is_inside(folder: &str, outer: &str) -> bool {
    folder
        .strip_prefix(outer)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}
