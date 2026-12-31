//! The 3D view: the picture of the level, handles and markers over it, and the
//! mouse and keyboard in it.

use std::collections::BTreeSet;

use foundation::aabb::DAabb3;
use foundation::mat::DMat4;
use foundation::vec::DVec3;
use game_editor::commands::{Step, changes};
use game_editor::level_edit::{
    Button, EditError, Keys, MarkOptions, Marks, PathMarkKind, Role, Shapes, State, Viewport,
};
use game_editor::session::{Session, kind_of};
use reflect::command::Loose;
use studio_ui::controls::drag::{self, Carried};
use studio_ui::controls::menu::context_menu;
use studio_ui::controls::property::AssetDrag;
use studio_ui::egui::epaint::RectShape;
use studio_ui::egui::{Event, MouseWheelUnit, Painter, Shape as Drawn};
use studio_ui::lines;
use studio_ui::stamps::Stamps;
use studio_ui::{
    Align2, Color32, CommandSet, Icon, Id, Key, Modifiers, Palette, PointerButton, Pos2, Rect,
    Sense, Stroke, TextureId, Ui, Vec2, accesskit, pos2, theme, vec2,
};
use viewport_tools::{Axis, Handle, View};

use crate::breaking;
use crate::cutscene::Staging;
use crate::navigation::{self, Overlay};
use crate::{commands, outline};

/// Metres a second at first, and the limits of what the wheel makes of it.
const SPEED: f64 = 8.0;
const SPEEDS: [f64; 2] = [0.1, 1000.0];
/// How much faster Shift is.
const HURRY: f64 = 4.0;
/// Points of smooth scrolling that make one wheel step.
const WHEEL: f64 = 50.0;
/// The width and height of an icon with its back.
const SIGN: f32 = 24.0;
/// A slow frame should not throw the camera across the level.
const LONGEST: f64 = 0.1;

pub struct ViewPanel {
    pub grid: bool,
    pub all_colliders: bool,
    /// Icons of what has no look of its own, and lines around it.
    pub marks: bool,
    /// What can be taken hold of with the mouse.
    pub handles: bool,
    pub navigation: Overlay,
    pub cuts: breaking::Overlay,
    /// The icons and lines of the level, and what they are of.
    marked: Option<(Marked, Marks)>,
    /// The icons with their backs.
    signs: Stamps<(Icon, Color32, Color32)>,
    /// Flying, in metres a second.
    speed: f64,
    /// When the wheel last changed the speed, to show it for a moment.
    speed_changed: f64,
    /// Buttons that went down in the view and are still held.
    held: Option<PointerButton>,
    /// Only the camera moves, because a script works on the level.
    pub locked: bool,
    pub id: Option<Id>,
    /// Pixels the picture should have.
    pub pixels: [u32; 2],
}

impl Default for ViewPanel {
    fn default() -> Self {
        Self {
            grid: true,
            all_colliders: false,
            marks: true,
            handles: true,
            navigation: Overlay::default(),
            cuts: breaking::Overlay::default(),
            marked: None,
            signs: Stamps::new(SIGN),
            speed: SPEED,
            speed_changed: f64::NEG_INFINITY,
            held: None,
            locked: false,
            id: None,
            pixels: [1, 1],
        }
    }
}

/// Everything that icons and lines depend on.
#[derive(PartialEq)]
struct Marked {
    state: State,
    chosen: BTreeSet<u64>,
    options: MarkOptions,
}

/// What the view shows.
#[derive(Clone, Copy)]
pub struct Picture<'a> {
    /// Of the level, as a [`crate::Stage`] drew it.
    pub level: Option<TextureId>,
    pub staging: &'a Staging,
}

/// What the view did in one frame.
#[derive(Default)]
pub struct Seen {
    pub picked: Option<&'static str>,
    pub problems: Vec<EditError>,
    /// The part of the ground that a brush changed.
    pub ground: Option<[[f64; 2]; 2]>,
    /// The place in the level under the mouse.
    pub under: Option<DVec3>,
}

fn keys(held: Modifiers) -> Keys {
    Keys {
        shift: held.shift,
        ctrl: held.ctrl || held.command,
        alt: held.alt,
    }
}

fn button(from: PointerButton) -> Option<Button> {
    match from {
        PointerButton::Primary => Some(Button::Primary),
        PointerButton::Middle => Some(Button::Middle),
        PointerButton::Secondary => Some(Button::Secondary),
        _ => None,
    }
}

impl ViewPanel {
    pub fn show(
        &mut self,
        ui: &mut Ui,
        session: &mut Session,
        viewport: &mut Viewport,
        commands: &mut CommandSet,
        picture: Picture<'_>,
    ) -> Seen {
        let mut seen = Seen::default();
        let rect = ui.available_rect_before_wrap();
        let id = ui.make_persistent_id("3D view");
        let response = ui.interact(rect, id, Sense::click_and_drag());
        self.id = Some(id);
        self.measure(ui, rect);
        response.widget_info(|| {
            studio_ui::egui::WidgetInfo::labeled(accesskit::Role::Canvas, true, "3D view")
        });
        // Points keep handles the same size on every screen. Only the picture
        // needs to know about pixels.
        viewport.resize([rect.width().into(), rect.height().into()]);

        let covered = !response.contains_pointer();
        self.input(ui, id, (rect, covered), session, viewport, &mut seen);
        if response.clicked_by(PointerButton::Secondary)
            && let Some(at) = response.interact_pointer_pos()
        {
            let under = viewport.under(&session.editor, session.shapes(), inside(rect, at));
            let chosen = |id: &u64| session.editor.selection().contains(id);
            if !under.iter().any(chosen)
                && let Some(&first) = under.first()
            {
                let whole = session.editor.instance_of(first).unwrap_or(first);
                let ids = Loose::List(vec![(whole as f64).into()]);
                let done = changes::ask(session, "object.choose", [("ids", ids)], Step::default());
                seen.problems.extend(done.err());
            }
        }
        seen.picked = context_menu(&response, commands, &commands::on_objects());

        let held = drag::over(ui, &response, |carried| placeable(carried).is_some());
        let dropped = held.as_ref().filter(|held| held.dropped && !self.locked);
        let pointer = ui.input(|input| input.pointer.latest_pos());
        let over = pointer.filter(|_| response.contains_pointer() || dropped.is_some());
        seen.under = over.and_then(|at| session.surface(viewport, inside(rect, at)));
        if dropped.is_some() {
            // Undo is meant for the level now, and not for the files.
            response.request_focus();
        }
        for file in dropped
            .and_then(|held| placeable(&held.carried))
            .unwrap_or_default()
        {
            let at = seen.under.unwrap_or(viewport.camera.pivot);
            let inputs = [
                ("path", file.path.as_str().into()),
                ("at", at.to_array().into()),
            ];
            let step = Step::default();
            if let Err(error) = changes::ask(session, "object.from_file", inputs, step) {
                seen.problems.push(error);
            }
        }
        let dragged = held.is_some_and(|held| !held.dropped);
        self.navigation.update(ui, session, viewport.camera.pivot);
        self.cuts.update(ui, session);

        if ui.is_rect_visible(rect) {
            let painter = ui.painter().with_clip_rect(rect);
            self.paint(&painter, ui, rect, session, viewport, picture.level);
            if picture.staging.recording {
                recording(&painter, rect, Palette::of(ui));
            }
            if dragged
                && let Some((view, at)) = viewport.view().zip(seen.under)
                && let Some(at) = view.project(at)
            {
                let stroke = Stroke::new(2.0, Palette::of(ui).accent);
                painter.circle_stroke(outside(rect, at), 8.0, stroke);
            }
        }
        if response.has_focus() && !response.is_pointer_button_down_on() {
            let ring = Stroke::new(1.0, Palette::of(ui).focus);
            let inner = rect.shrink(0.5);
            ui.painter()
                .rect_stroke(inner, 0.0, ring, studio_ui::egui::StrokeKind::Inside);
        }
        seen
    }

    /// Note how large the picture has to be.
    pub fn measure(&mut self, ui: &Ui, rect: Rect) {
        let scale = ui.pixels_per_point();
        self.pixels = [rect.width(), rect.height()].map(|side| (side * scale).round() as u32);
    }

    fn input(
        &mut self,
        ui: &Ui,
        id: Id,
        (rect, covered): (Rect, bool),
        session: &mut Session,
        viewport: &mut Viewport,
        seen: &mut Seen,
    ) {
        let (events, held, time, passed) = ui.input(|input| {
            let passed = f64::from(input.stable_dt).min(LONGEST);
            (input.events.clone(), input.modifiers, input.time, passed)
        });
        let now = keys(held);
        for event in events {
            match event {
                Event::PointerMoved(at) => {
                    viewport.moved(&mut session.editor, inside(rect, at), now);
                }
                Event::PointerButton {
                    pos,
                    button: which,
                    pressed: true,
                    modifiers,
                } if !covered && rect.contains(pos) && self.held.is_none() => {
                    let Some(pressed) = button(which) else {
                        continue;
                    };
                    if self.locked && pressed == Button::Primary && !modifiers.alt {
                        continue;
                    }
                    ui.memory_mut(|memory| memory.request_focus(id));
                    self.held = Some(which);
                    let at = inside(rect, pos);
                    let done = viewport.press(&mut session.editor, pressed, at, keys(modifiers));
                    seen.problems.extend(done.err());
                    session.note_deeds(viewport.take_deeds());
                }
                Event::PointerButton {
                    button: which,
                    pressed: false,
                    ..
                } if self.held == Some(which) => {
                    self.held = None;
                    let Some(released) = button(which) else {
                        continue;
                    };
                    // The session lends out its shapes and its editor at once.
                    let shapes = session.shapes().clone();
                    let done = viewport.release(&mut session.editor, &shapes, released);
                    seen.problems.extend(done.err());
                    session.note_deeds(viewport.take_deeds());
                }
                Event::Key {
                    key: Key::Escape,
                    pressed: true,
                    ..
                } => {
                    self.held = None;
                    viewport.escape(&mut session.editor);
                }
                Event::WindowFocused(false) => {
                    self.held = None;
                    viewport.cancel(&mut session.editor);
                }
                _ => {}
            }
        }

        let over = ui.input(|input| input.pointer.latest_pos());
        let over = over.filter(|&at| !covered && rect.contains(at));
        let steps = ui.input_mut(|input| {
            if over.is_none() {
                return 0.0;
            }
            // Wheels with steps count in lines, touch pads in points.
            let mut steps = 0.0;
            let mut smooth = false;
            for event in &input.events {
                if let Event::MouseWheel { unit, delta, .. } = event {
                    match unit {
                        MouseWheelUnit::Line | MouseWheelUnit::Page => steps += f64::from(delta.y),
                        MouseWheelUnit::Point => smooth = true,
                    }
                }
            }
            if smooth {
                steps += f64::from(input.smooth_scroll_delta.y) / WHEEL;
            }
            input.smooth_scroll_delta = vec2(0.0, 0.0);
            steps
        });
        if steps != 0.0
            && let Some(at) = over
        {
            if viewport.flying() {
                self.speed = (self.speed * 1.2f64.powf(steps)).clamp(SPEEDS[0], SPEEDS[1]);
                self.speed_changed = time;
            } else {
                viewport.scroll(steps, inside(rect, at));
            }
        }

        if viewport.flying() {
            let down = |key| ui.input(|input| input.key_down(key));
            let along = |ahead, back| f64::from(down(ahead)) - f64::from(down(back));
            let way = [
                along(Key::D, Key::A),
                along(Key::E, Key::Q),
                along(Key::W, Key::S),
            ];
            let far = self.speed * passed * if held.shift { HURRY } else { 1.0 };
            viewport.fly(way.map(|part| part * far));
        }
        seen.ground = viewport.tick(&mut session.editor, passed);
        if self.held.is_some() {
            // Brushes work and the camera flies while the mouse rests.
            ui.ctx().request_repaint();
        }
    }

    /// Whether the letter keys fly the camera now.
    pub fn takes_letters(&self, viewport: &Viewport) -> bool {
        viewport.flying()
    }

    fn paint(
        &mut self,
        painter: &Painter,
        ui: &Ui,
        rect: Rect,
        session: &Session,
        viewport: &Viewport,
        picture: Option<TextureId>,
    ) {
        let p = Palette::of(ui);
        painter.rect_filled(rect, 0.0, p.window);
        let Some(view) = viewport.view() else {
            return;
        };
        let pen = Pen {
            painter,
            rect,
            view,
        };
        if let Some(picture) = picture {
            whole(painter, picture, rect);
        } else {
            pen.sketch(session, viewport, self.grid, p);
        }
        self.navigation
            .paint(painter, rect, &pen.view, &session.editor);
        self.cuts.paint(painter, rect, &pen.view);

        let options = MarkOptions {
            all_colliders: self.all_colliders,
            ..MarkOptions::default()
        };
        let editor = &session.editor;
        let same = self.marked.as_ref().is_some_and(|(of, _)| {
            of.state == editor.state() && of.options == options && of.chosen == *editor.selection()
        });
        if !self.marks {
            self.marked = None;
        } else if !same {
            let of = Marked {
                state: editor.state(),
                chosen: editor.selection().clone(),
                options,
            };
            self.marked = Some((of, editor.marks(session.shapes(), options)));
        }
        let none = Marks::default();
        let marks = self.marked.as_ref().map_or(&none, |(_, marks)| marks);
        let color = |role| match role {
            Role::Selection => p.warning,
            Role::Solid => p.success,
            Role::Trigger => p.axis[3],
            Role::Light => p.warning.gamma_multiply(0.7),
            Role::Sound => p.accent,
            Role::Camera | Role::Facing => p.text,
            Role::Navigation => p.warning,
            Role::Moving | Role::Path => p.accent,
        };
        let view = &pen.view;
        // With a whole level chosen these are more than a hundred thousand.
        lines::paint(painter, &marks.lines, |mark, line| {
            let stroke = Stroke::new(1.0, color(mark.role));
            for ends in &mark.lines {
                if let Some(ends) = ends_in(rect, view, ends) {
                    line(ends, stroke);
                }
            }
        });
        let signs: Vec<_> = (marks.icons.iter())
            .filter_map(|mark| {
                let at = outside(rect, view.project(mark.at)?);
                let place = Rect::from_center_size(at, vec2(SIGN, SIGN));
                let (back, ink) = if mark.selected {
                    (p.selection, p.on_selection)
                } else {
                    (p.bar.gamma_multiply(0.75), p.text)
                };
                let sign = (outline::icon(mark.icon), back, ink);
                rect.intersects(place).then_some((sign, at))
            })
            .collect();
        (self.signs).paint(painter, &signs, |(icon, back, ink), scale, place, add| {
            add(RectShape::filled(place, theme::RADIUS, back).into());
            icon.shapes(scale, place.shrink(4.0), ink, add);
        });
        if let Some((_, ring)) = viewport.brush_ring(&session.editor) {
            let ends = ring.iter().zip(ring.iter().cycle().skip(1));
            let lines: Vec<_> = ends.map(|(&a, &b)| [a, b]).collect();
            pen.lines(&lines, Stroke::new(3.0, Color32::from_black_alpha(140)));
            pen.lines(&lines, Stroke::new(1.5, p.warning));
        }
        if self.handles {
            self.handles(&pen, session, viewport, p);
            navigation::end_handle(ui, painter, rect, viewport, &session.editor);
            pen.path(session, viewport, p);
        }
        if let Some(region) = viewport.rectangle() {
            let [least, most] = region.ends().map(|at| outside(rect, at));
            let area = Rect::from_min_max(least, most);
            painter.rect_filled(area, 0.0, p.accent.gamma_multiply(0.15));
            let edge = Stroke::new(1.0, p.accent);
            painter.rect_stroke(area, 0.0, edge, studio_ui::egui::StrokeKind::Inside);
        }

        let time = ui.input(|input| input.time);
        if viewport.flying() && time - self.speed_changed < 1.5 {
            let text = format!("{:.1} m/s", self.speed);
            let at = rect.center_bottom() - vec2(0.0, 16.0);
            painter.text(at, Align2::CENTER_BOTTOM, text, theme::body(), p.text);
        }
    }

    fn handles(&self, pen: &Pen<'_>, session: &Session, viewport: &Viewport, p: &Palette) {
        let hot = viewport.active_handle();
        for shape in viewport.handles(&session.editor) {
            let color = match shape.handle {
                _ if hot == Some(shape.handle) => p.warning,
                Handle::Axis(axis) | Handle::Plane(axis) => match axis {
                    Axis::X => p.axis[0],
                    Axis::Y => p.axis[1],
                    Axis::Z => p.axis[2],
                },
                Handle::View => p.text,
            };
            let points: Vec<Pos2> = (shape.points.iter())
                .map(|&at| outside(pen.rect, at))
                .collect();
            if shape.filled {
                let edge = Stroke::new(1.0, color);
                let fill = color.gamma_multiply(0.45);
                pen.painter.add(Drawn::convex_polygon(points, fill, edge));
            } else {
                // A dark edge keeps the handles visible on any picture.
                let shade = Stroke::new(4.0, Color32::from_black_alpha(110));
                pen.painter.add(Drawn::line(points.clone(), shade));
                pen.painter
                    .add(Drawn::line(points, Stroke::new(2.0, color)));
            }
        }
    }
}

/// Says that what somebody moves goes into a cutscene.
fn recording(painter: &Painter, rect: Rect, p: &Palette) {
    let edge = Stroke::new(2.0, p.error);
    let inside = studio_ui::egui::StrokeKind::Inside;
    painter.rect_stroke(rect, 0.0, edge, inside);
}

/// Fill `rect` with a picture.
pub fn whole(painter: &Painter, picture: TextureId, rect: Rect) {
    let all = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    painter.image(picture, rect, all, Color32::WHITE);
}

/// The dragged files, if a level can use every one of them.
fn placeable(carried: &Carried) -> Option<&[AssetDrag]> {
    let files = carried.items::<AssetDrag>()?;
    files
        .iter()
        .all(|file| kind_of(&file.path).is_some())
        .then_some(files)
}

/// From the window into the view, whose corner is the origin.
fn inside(rect: Rect, at: Pos2) -> [f64; 2] {
    let at = at - rect.min;
    [at.x.into(), at.y.into()]
}

fn outside(rect: Rect, at: [f64; 2]) -> Pos2 {
    rect.min + vec2(at[0] as f32, at[1] as f32)
}

/// Where a line of the level is in the view, if it can be seen there.
fn ends_in(rect: Rect, view: &View, &[a, b]: &[DVec3; 2]) -> Option<[Pos2; 2]> {
    let ends = within(rect.size(), view.project_line(a, b)?)?;
    Some(ends.map(|at| outside(rect, at)))
}

/// The part of a line that can show in a view of this size. A line from behind the camera ends
/// hundreds of millions of points away, too far for anything to draw it exactly.
fn within(size: Vec2, [a, b]: [[f64; 2]; 2]) -> Option<[[f64; 2]; 2]> {
    // Beyond the edge of the view, so that the ends of a thick line do not show.
    const AROUND: f64 = 16.0;
    let (mut from, mut to) = (0.0f64, 1.0f64);
    for (axis, side) in [size.x, size.y].into_iter().enumerate() {
        let (start, way) = (a[axis], b[axis] - a[axis]);
        let edges = [-AROUND, f64::from(side) + AROUND];
        if way == 0.0 {
            if start < edges[0] || start > edges[1] {
                return None;
            }
            continue;
        }
        let [one, other] = edges.map(|edge| (edge - start) / way);
        from = from.max(one.min(other));
        to = to.min(one.max(other));
    }
    let at = |along: f64| [0, 1].map(|axis| a[axis] + (b[axis] - a[axis]) * along);
    let ends = [
        if from > 0.0 { at(from) } else { a },
        if to < 1.0 { at(to) } else { b },
    ];
    (from <= to).then_some(ends)
}

/// Draws lines of the level into the view.
struct Pen<'a> {
    painter: &'a Painter,
    rect: Rect,
    view: View,
}

impl Pen<'_> {
    /// What of the selected path can be taken hold of, and where the next point would come.
    fn path(&self, session: &Session, viewport: &Viewport, p: &Palette) {
        let bends = viewport.bend_lines(&session.editor);
        self.lines(&bends, Stroke::new(1.0, p.warning));
        let edge = Stroke::new(1.0, Color32::from_black_alpha(160));
        for mark in viewport.path_marks(&session.editor) {
            let at = outside(self.rect, mark.at);
            let fill = if mark.held { p.warning } else { p.selection };
            match mark.kind {
                PathMarkKind::Point => {
                    let place = Rect::from_center_size(at, vec2(11.0, 11.0));
                    self.painter.rect_filled(place, 2.0, fill);
                    let outside = studio_ui::egui::StrokeKind::Outside;
                    self.painter.rect_stroke(place, 2.0, edge, outside);
                }
                PathMarkKind::Bend => {
                    self.painter.circle(at, 5.0, fill, edge);
                }
                PathMarkKind::Between => {
                    let back = Color32::from_black_alpha(130);
                    self.painter.circle(at, 6.0, back, edge);
                    let line = Stroke::new(1.5, p.text);
                    for arm in [vec2(3.5, 0.0), vec2(0.0, 3.5)] {
                        self.painter.line_segment([at - arm, at + arm], line);
                    }
                }
            }
        }
        if let Some([from, to]) = viewport.draft(&session.editor, session.shapes()) {
            self.lines(&[[from, to]], Stroke::new(2.0, p.warning));
            if let Some(at) = self.view.project(to) {
                let at = outside(self.rect, at);
                self.painter.circle(at, 5.0, p.warning, edge);
            }
        }
    }

    fn lines(&self, lines: &[[DVec3; 2]], stroke: Stroke) {
        for line in lines {
            if let Some(ends) = ends_in(self.rect, &self.view, line) {
                self.painter.line_segment(ends, stroke);
            }
        }
    }

    /// The level as lines, for as long as there is no picture of it.
    fn sketch(&self, session: &Session, viewport: &Viewport, grid: bool, p: &Palette) {
        let editor = &session.editor;
        if let Some(ground) = &editor.level().terrain {
            const SIDE: u32 = 32;
            let size = f64::from(ground.size);
            let at = |step: u32| (f64::from(step) / f64::from(SIDE) - 0.5) * size;
            let places = (0..=SIDE).flat_map(|row| (0..=SIDE).map(move |c| [at(c), at(row)]));
            let heights = editor.rough_ground_at(places);
            let side = SIDE as usize + 1;
            let mut lines = Vec::new();
            for (index, &here) in heights.iter().enumerate() {
                if (index + 1) % side != 0 {
                    lines.push([here, heights[index + 1]]);
                }
                if let Some(&below) = heights.get(index + side) {
                    lines.push([here, below]);
                }
            }
            self.lines(&lines, Stroke::new(1.0, p.success.gamma_multiply(0.45)));
        } else if grid {
            self.floor(viewport, p);
        }
        for id in editor.objects() {
            if let Some(bounds) = session.shapes().bounds(editor, id) {
                let edges = edges(bounds, editor.world_matrix(id));
                self.lines(&edges, Stroke::new(1.0, p.text_weak));
            }
        }
    }

    /// Lines on height zero, wider apart the further away the camera is.
    fn floor(&self, viewport: &Viewport, p: &Palette) {
        const LINES: i32 = 20;
        let camera = &viewport.camera;
        let apart = 10f64.powf((camera.distance() / 8.0).log10().floor());
        let middle = [camera.pivot.x, camera.pivot.z].map(|at| (at / apart).round());
        let far = f64::from(LINES) * apart;
        for step in -LINES..=LINES {
            let [x, z] = middle.map(|at| at + f64::from(step));
            for (line, across) in [(x, 0), (z, 1)] {
                let at = line * apart;
                let from = middle[1 - across] * apart;
                let ends = [from - far, from + far].map(|along| {
                    if across == 0 {
                        DVec3::new(at, 0.0, along)
                    } else {
                        DVec3::new(along, 0.0, at)
                    }
                });
                let (width, color) = if line == 0.0 {
                    (1.5, p.axis[if across == 0 { 2 } else { 0 }])
                } else if line % 10.0 == 0.0 {
                    (1.0, p.control_border.gamma_multiply(0.8))
                } else {
                    (1.0, p.border)
                };
                self.lines(&[ends], Stroke::new(width, color));
            }
        }
    }
}

/// The edges of a box in its object's space.
fn edges(bounds: DAabb3, to_world: DMat4) -> Vec<[DVec3; 2]> {
    let corner = |index: usize| {
        let pick = |axis: usize| {
            let ends = [bounds.min, bounds.max].map(|end| end.to_array()[axis]);
            ends[index >> axis & 1]
        };
        to_world.transform_point(DVec3::new(pick(0), pick(1), pick(2)))
    };
    (0..8)
        .flat_map(|from| (0..3).map(move |axis| (from, from | 1 << axis)))
        .filter(|(from, to)| from != to)
        .map(|(from, to)| [corner(from), corner(to)])
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_end_near_the_view() {
        let size = vec2(800.0, 600.0);
        let inside = [[10.0, 20.0], [700.5, 1.25]];
        assert_eq!(within(size, inside), Some(inside));
        // From inside to very far away: the same start, the same direction.
        let far = [[400.0, 300.0], [4e8, 2e8]];
        let [start, end] = within(size, far).expect("it shows");
        assert_eq!(start, far[0]);
        assert_eq!(end[0], 816.0);
        assert!((end[1] - 508.0).abs() < 1e-3, "{end:?}");
        // Through the view with both ends outside, either way round.
        let [start, end] = within(size, [[400.0, 1e9], [400.0, -1e9]]).expect("it shows");
        assert!((start[1] - 616.0).abs() < 1e-3 && (end[1] + 16.0).abs() < 1e-3);
        // Past a corner, beside it, and a point.
        assert_eq!(within(size, [[-500.0, 100.0], [100.0, -500.0]]), None);
        assert_eq!(within(size, [[900.0, 0.0], [900.0, 600.0]]), None);
        assert_eq!(within(size, [[5.0, 5.0]; 2]), Some([[5.0, 5.0]; 2]));
    }
}
