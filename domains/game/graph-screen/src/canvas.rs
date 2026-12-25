//! One state machine as boxes and arrows.

use std::collections::{BTreeMap, BTreeSet};

use animation_core::graph_def::{MachineDef, MotionDef, StateDef, TransitionDef};
use animation_core::graph_edit::Part;
use game_runtime::world::Animation;
use nodegraph::autolayout::{LayoutInput, LayoutOptions, NodeBox, layout};
use studio_ui::controls::menu::{MenuEntry, context_menu};
use studio_ui::egui::{Painter, StrokeKind, WidgetInfo};
use studio_ui::{
    Align2, CommandSet, CursorIcon, FontId, Icon, Id, Palette, PointerButton, Pos2, Rect, Response,
    Sense, Shape, Stroke, Ui, Vec2, accesskit, pos2, theme, vec2,
};

use crate::document::Document;
use crate::{Chosen, words};

/// Size of a state, in units of the canvas.
pub const STATE: Vec2 = vec2(168.0, 48.0);
/// States keep to multiples of this.
const GRID: f32 = 8.0;
const ZOOMS: [f32; 2] = [0.2, 2.5];
/// Points of smooth scrolling that make the canvas e times as large.
const WHEEL: f32 = 260.0;
/// How far arrows between the same two states are apart.
const BESIDE: f32 = 16.0;
/// How close to an arrow a click has to be, in points.
const NEAR: f32 = 6.0;
/// Text smaller than this cannot be read, so it is not drawn.
const READABLE: f32 = 6.0;

enum Drag {
    Pan,
    /// A rectangle around states, from its first corner on the canvas.
    Around {
        from: Pos2,
        before: BTreeSet<String>,
    },
    States {
        from: Pos2,
        starts: BTreeMap<String, Pos2>,
        token: u64,
    },
    /// A new transition, from this state to the pointer.
    Arrow {
        from: String,
    },
}

pub struct Canvas {
    /// What is in the middle.
    centre: Pos2,
    zoom: f32,
    drag: Option<Drag>,
    /// The machine that was brought into view when it was opened.
    framed: Option<String>,
    /// Where the menu was opened.
    pub place: Pos2,
    pub id: Option<Id>,
}

impl Default for Canvas {
    fn default() -> Self {
        Self {
            centre: Pos2::ZERO,
            zoom: 1.0,
            drag: None,
            framed: None,
            place: Pos2::ZERO,
            id: None,
        }
    }
}

/// Where the states of a machine are drawn. Those without a place get one that
/// shows how they follow each other.
pub fn places(machine: &MachineDef) -> Vec<Pos2> {
    let given: Vec<Option<Pos2>> = (machine.states.iter())
        .map(|state| state.at.map(|[x, y]| pos2(x as f32, y as f32)))
        .collect();
    if given.iter().all(Option::is_some) {
        return given.into_iter().flatten().collect();
    }
    let arranged = arranged(machine);
    // New ones go below those that someone placed.
    let below = given.iter().flatten().map(|at| at.y + STATE.y * 2.0);
    let below = below.fold(0.0, f32::max);
    (given.into_iter().zip(arranged))
        .map(|(given, at)| given.unwrap_or(at + vec2(0.0, below)))
        .collect()
}

/// The states in the order in which they follow the first one.
pub fn arranged(machine: &MachineDef) -> Vec<Pos2> {
    let states = &machine.states;
    let place = |name: &str| states.iter().position(|state| state.name == name);
    let nodes = (0..states.len()).map(|at| NodeBox {
        id: at as u64,
        w: STATE.x,
        h: STATE.y,
    });
    let mut edges: Vec<(u64, u64)> = Vec::new();
    // The entry comes first, so that it is on the left.
    let entry = |t: &&TransitionDef| t.from.as_ref() != Some(&machine.entry);
    let mut transitions: Vec<&TransitionDef> = machine.transitions.iter().collect();
    transitions.sort_by_key(entry);
    for transition in transitions {
        let from = transition.from.as_deref().and_then(place);
        if let Some((from, to)) = from.zip(place(&transition.to))
            && from != to
            // There and back is one line.
            && !edges.contains(&(to as u64, from as u64))
            && !edges.contains(&(from as u64, to as u64))
        {
            edges.push((from as u64, to as u64));
        }
    }
    let input = LayoutInput {
        nodes: nodes.collect(),
        edges,
    };
    let options = LayoutOptions {
        layer_gap: 120.0,
        node_gap: 48.0,
        ..LayoutOptions::default()
    };
    let done = layout(&input, &options);
    (0..states.len())
        .map(|at| {
            let found = done
                .as_ref()
                .ok()
                .and_then(|l| l.positions.get(&(at as u64)));
            let [x, y] = found.copied().unwrap_or([0.0, at as f32 * STATE.y * 2.0]);
            snapped(pos2(x, y))
        })
        .collect()
}

pub fn snapped(at: Pos2) -> Pos2 {
    (at / GRID).round() * GRID
}

pub fn to_file(at: Pos2) -> Option<[f64; 2]> {
    Some([at.x.into(), at.y.into()])
}

/// Gives every state the place where it is drawn, before one of them moves.
pub fn settle(machine: &mut MachineDef) {
    let places = places(machine);
    for (state, at) in machine.states.iter_mut().zip(places) {
        state.at = to_file(at);
    }
}

fn about(motion: &MotionDef) -> (&'static str, &str) {
    match motion {
        MotionDef::Clip(name) => ("Clip", name),
        MotionDef::BlendSpace(name) => ("Blend space", name),
        MotionDef::Machine(name) => ("Machine", name),
        MotionDef::Search(name) => ("Search", name),
    }
}

/// What makes a transition happen, in a few words.
pub fn reason(transition: &TransitionDef) -> String {
    let mut parts: Vec<String> = transition.when.iter().map(words::condition).collect();
    if let Some(phase) = transition.exit_time {
        parts.push(format!("after {:.0}%", phase * 100.0));
    }
    if parts.is_empty() {
        return "at once".to_owned();
    }
    parts.join(" and ")
}

/// Where a line from the middle of `area` toward `to` leaves it.
fn edge(area: Rect, from: Pos2, to: Pos2) -> Pos2 {
    let way = to - from;
    let reach = |way: f32, low: f32, high: f32| {
        if way > 1e-3 {
            high / way
        } else if way < -1e-3 {
            low / way
        } else {
            f32::INFINITY
        }
    };
    let x = reach(way.x, area.left() - from.x, area.right() - from.x);
    let y = reach(way.y, area.top() - from.y, area.bottom() - from.y);
    from + way * x.min(y).clamp(0.0, 1.0)
}

fn distance_to_line(at: Pos2, [a, b]: [Pos2; 2]) -> f32 {
    let way = b - a;
    let part = ((at - a).dot(way) / way.length_sq().max(1e-6)).clamp(0.0, 1.0);
    at.distance(a + way * part)
}

/// An arrow on the screen.
struct Arrow {
    index: usize,
    line: [Pos2; 2],
    /// Where its handle is, and which way it points.
    middle: Pos2,
    way: Vec2,
    /// Comes from any state.
    any: bool,
}

/// Everything that the canvas shows and changes.
pub struct Shown<'a> {
    pub document: &'a mut Document,
    pub machine: &'a str,
    pub chosen: &'a mut Chosen,
    pub commands: &'a mut CommandSet,
    pub moves: Option<&'a Animation>,
}

impl Canvas {
    fn to_screen(&self, area: Rect, at: Pos2) -> Pos2 {
        area.center() + (at - self.centre) * self.zoom
    }

    pub fn zoom(&self) -> f32 {
        self.zoom
    }

    pub fn to_canvas(&self, area: Rect, at: Pos2) -> Pos2 {
        self.centre + (at - area.center()) / self.zoom
    }

    /// Bring everything into view, with the next frame.
    pub fn show_all(&mut self) {
        self.framed = None;
    }

    fn frame(&mut self, area: Rect, places: &[Pos2]) {
        let all = places.iter().fold(Rect::NOTHING, |all, &at| {
            all.union(Rect::from_min_size(at, STATE))
        });
        if all.is_positive() {
            let room = area.size() / (all.size() + vec2(80.0, 80.0));
            self.zoom = room.min_elem().clamp(ZOOMS[0], 1.0);
            self.centre = all.center();
        }
    }

    pub fn show(&mut self, ui: &mut Ui, shown: Shown<'_>) -> Option<&'static str> {
        let Shown {
            document,
            machine: name,
            chosen,
            commands,
            moves,
        } = shown;
        let area = ui.available_rect_before_wrap();
        let id = ui.make_persistent_id("graph canvas");
        self.id = Some(id);
        let back = ui.interact(area, id, Sense::click_and_drag());
        let title = format!("Machine {name}");
        back.widget_info(|| WidgetInfo::labeled(accesskit::Role::Canvas, true, &title));
        let machine = document.now().machine(name)?.clone();
        let mut places = places(&machine);
        if self.framed.as_deref() != Some(name) {
            self.framed = Some(name.to_owned());
            self.drag = None;
            self.frame(area, &places);
        }
        self.look_around(ui, area, &back);

        let pointer = ui.input(|input| input.pointer.latest_pos());
        let mut picked = None;
        // Arrows are below states, and their handles get clicks before the
        // canvas does.
        let mut handles = Vec::new();
        for arrow in self.arrows(area, &machine, &places) {
            let size = Vec2::splat((16.0 * self.zoom).clamp(8.0, 20.0));
            let handle = Rect::from_center_size(arrow.middle, size);
            let id = id.with(("transition", arrow.index));
            let response = ui.interact(handle, id, Sense::click());
            let transition = &machine.transitions[arrow.index];
            let from = transition.from.as_deref().unwrap_or("any state");
            let label = format!("Transition {from} to {}", transition.to);
            let on = *chosen == Chosen::Transition(arrow.index);
            say(&response, &label, on);
            if response.clicked() || response.secondary_clicked() {
                *chosen = Chosen::Transition(arrow.index);
            }
            picked = picked.or(context_menu(&response, commands, &ON_TRANSITION));
            handles.push((arrow, response));
        }
        let mut boxes = Vec::new();
        for (state, at) in machine.states.iter().zip(&places) {
            let rect = Rect::from_min_size(self.to_screen(area, *at), STATE * self.zoom);
            let response = ui.interact(rect, id.with(&state.name), Sense::click_and_drag());
            let on = chosen.has_state(&state.name);
            say(&response, &format!("State {}", state.name), on);
            let entry = state.name == machine.entry;
            if entry {
                ui.ctx().accesskit_node_builder(response.id, |node| {
                    node.set_description("The first state");
                });
            }
            let toggles = ui.input(|input| input.modifiers.command || input.modifiers.shift);
            if response.clicked() {
                chosen.click(&state.name, toggles);
            }
            if response.secondary_clicked() && !on {
                chosen.click(&state.name, false);
            }
            if response.double_clicked()
                && let MotionDef::Machine(inner) = &state.motion
            {
                *chosen = Chosen::Machine(inner.clone());
            }
            if response.drag_started_by(PointerButton::Primary)
                && let Some(from) = ui.input(|input| input.pointer.press_origin())
            {
                if !on {
                    chosen.click(&state.name, toggles);
                }
                self.drag = Some(Drag::States {
                    from: self.to_canvas(area, from),
                    starts: (machine.states.iter().zip(&places))
                        .filter(|(state, _)| chosen.has_state(&state.name))
                        .map(|(state, at)| (state.name.clone(), *at))
                        .collect(),
                    token: document.token(),
                });
            }
            // New transitions start at the right edge.
            let port = pos2(rect.right(), rect.center().y);
            let port = Rect::from_center_size(port, Vec2::splat((14.0 * self.zoom).max(10.0)));
            let start = ui
                .interact(port, response.id.with("port"), Sense::drag())
                .on_hover_cursor(CursorIcon::Crosshair);
            if start.drag_started() {
                self.drag = Some(Drag::Arrow {
                    from: state.name.clone(),
                });
            }
            let near = pointer.is_some_and(|at| rect.expand(8.0).contains(at));
            picked = picked.or(context_menu(&response, commands, &ON_STATE));
            boxes.push((rect, response, near.then_some(port)));
        }

        // Only what lies free can be clicked here.
        let at = pointer.unwrap_or(area.center());
        let clicked = back.clicked() || back.secondary_clicked();
        if clicked {
            let near = (handles.iter())
                .map(|(arrow, _)| (distance_to_line(at, arrow.line), arrow.index))
                .filter(|(distance, _)| *distance <= NEAR)
                .min_by(|a, b| a.0.total_cmp(&b.0));
            *chosen = near.map_or(Chosen::Graph, |(_, index)| Chosen::Transition(index));
            self.place = self.to_canvas(area, at);
            ui.memory_mut(|memory| memory.request_focus(id));
        }
        let on_arrow = matches!(chosen, Chosen::Transition(_));
        let menu: &[MenuEntry] = if on_arrow { &ON_TRANSITION } else { &ON_CANVAS };
        picked = picked.or(context_menu(&back, commands, menu));
        if back.drag_started_by(PointerButton::Primary)
            && let Some(from) = ui.input(|input| input.pointer.press_origin())
        {
            let keep = ui.input(|input| input.modifiers.command || input.modifiers.shift);
            self.drag = Some(Drag::Around {
                from: self.to_canvas(area, from),
                before: chosen
                    .states()
                    .filter(|_| keep)
                    .cloned()
                    .unwrap_or_default(),
            });
        }
        let over = |at: Pos2| boxes.iter().position(|(rect, ..)| rect.contains(at));
        self.dragged(ui, area, at, &machine, &over, document, name, chosen);
        if let Some(now) = document.now().machine(name) {
            places = self::places(now);
        }

        if ui.is_rect_visible(area) {
            let p = Palette::of(ui);
            let painter = ui.painter().with_clip_rect(area);
            painter.rect_filled(area, 0.0, p.field);
            self.dots(&painter, area, p);
            // Moved states take their arrows along at once.
            let arrows = self.arrows(area, &machine, &places);
            for (arrow, (_, response)) in arrows.iter().zip(&handles) {
                let transition = &machine.transitions[arrow.index];
                let look = Look {
                    on: *chosen == Chosen::Transition(arrow.index),
                    hovered: response.hovered(),
                    focused: response.has_focus(),
                };
                self.paint_arrow(&painter, p, arrow, transition, look);
            }
            let blending = moves.map_or_else(Vec::new, |moves| moves.blending(name));
            for ((state, at), (_, response, port)) in machine.states.iter().zip(&places).zip(&boxes)
            {
                let rect = Rect::from_min_size(self.to_screen(area, *at), STATE * self.zoom);
                let runs = blending
                    .iter()
                    .filter(|(running, ..)| *running == state.name);
                let runs = runs.fold(None, |all: Option<(f64, f64)>, (_, share, phase)| {
                    Some((all.map_or(0.0, |all| all.0) + share, *phase))
                });
                let look = Look {
                    on: chosen.has_state(&state.name),
                    hovered: response.hovered(),
                    focused: response.has_focus(),
                };
                self.paint_state(&painter, p, rect, state, look, runs);
                if state.name == machine.entry {
                    self.paint_entry(&painter, p, rect);
                }
                if let Some(port) = port
                    && !matches!(self.drag, Some(Drag::States { .. } | Drag::Around { .. }))
                {
                    painter.circle(port.center(), 4.5, p.panel, Stroke::new(1.5, p.accent));
                }
            }
            match &self.drag {
                Some(Drag::Around { from, .. }) => {
                    let around = Rect::from_two_pos(self.to_screen(area, *from), at);
                    painter.rect_filled(around, 0.0, p.accent.gamma_multiply(0.15));
                    let line = Stroke::new(1.0, p.accent);
                    painter.rect_stroke(around, 0.0, line, StrokeKind::Inside);
                }
                Some(Drag::Arrow { from }) => {
                    let start = machine.states.iter().position(|state| state.name == *from);
                    if let Some((rect, ..)) = start.and_then(|start| boxes.get(start)) {
                        let line = Stroke::new(2.0, p.accent);
                        painter.line_segment([pos2(rect.right(), rect.center().y), at], line);
                    }
                    if let Some((rect, ..)) = over(at).and_then(|over| boxes.get(over)) {
                        let line = Stroke::new(2.0, p.accent);
                        painter.rect_stroke(*rect, 4.0, line, StrokeKind::Outside);
                    }
                }
                _ => {}
            }
        }
        if back.has_focus() && !back.is_pointer_button_down_on() {
            let ring = Stroke::new(1.0, Palette::of(ui).focus);
            let inner = area.shrink(0.5);
            ui.painter()
                .rect_stroke(inner, 0.0, ring, StrokeKind::Inside);
        }
        picked
    }

    /// The wheel zooms, the other buttons move the canvas.
    fn look_around(&mut self, ui: &Ui, area: Rect, back: &Response) {
        let (scroll, zoom, at, held, by, released) = ui.input(|input| {
            let pointer = &input.pointer;
            (
                input.smooth_scroll_delta.y,
                input.zoom_delta(),
                pointer.latest_pos(),
                pointer.middle_down() || pointer.secondary_down(),
                pointer.delta(),
                pointer.any_released(),
            )
        });
        let inside = ui.rect_contains_pointer(area);
        if let Some(at) = at.filter(|_| inside) {
            let factor = zoom * (scroll / WHEEL).exp();
            if (factor - 1.0).abs() > 1e-4 {
                let under = self.to_canvas(area, at);
                self.zoom = (self.zoom * factor).clamp(ZOOMS[0], ZOOMS[1]);
                self.centre += under - self.to_canvas(area, at);
            }
        }
        let starts = back.drag_started_by(PointerButton::Middle)
            || back.drag_started_by(PointerButton::Secondary);
        if starts || (inside && self.drag.is_none() && ui.input(|i| i.pointer.middle_down())) {
            self.drag = Some(Drag::Pan);
        }
        if matches!(self.drag, Some(Drag::Pan)) {
            if held {
                self.centre -= by / self.zoom;
            }
            if released || !held {
                self.drag = None;
            }
        }
    }

    #[expect(clippy::too_many_arguments, reason = "the parts of one gesture")]
    fn dragged(
        &mut self,
        ui: &Ui,
        area: Rect,
        at: Pos2,
        machine: &MachineDef,
        over: &dyn Fn(Pos2) -> Option<usize>,
        document: &mut Document,
        name: &str,
        chosen: &mut Chosen,
    ) {
        let (down, given_up) = ui.input(|input| {
            let escape = input.key_pressed(studio_ui::Key::Escape);
            (input.pointer.primary_down(), escape)
        });
        let here = self.to_canvas(area, at);
        let mut over_now = !down;
        match &self.drag {
            None | Some(Drag::Pan) => return,
            Some(Drag::Around { from, before }) => {
                let around = Rect::from_two_pos(*from, here);
                let caught = (machine.states.iter().zip(places(machine)))
                    .filter(|(_, at)| around.intersects(Rect::from_min_size(*at, STATE)))
                    .map(|(state, _)| state.name.clone());
                let all: BTreeSet<String> = before.iter().cloned().chain(caught).collect();
                *chosen = Chosen::of_states(all);
            }
            Some(Drag::States {
                from,
                starts,
                token,
            }) => {
                if given_up {
                    document.take_back(*token);
                    over_now = true;
                } else {
                    let by = here - *from;
                    document.change("Move", *token, |graph| {
                        let Some(machine) = graph.machine_mut(name) else {
                            return Ok(());
                        };
                        settle(machine);
                        for state in &mut machine.states {
                            if let Some(start) = starts.get(&state.name) {
                                state.at = to_file(snapped(*start + by));
                            }
                        }
                        Ok(())
                    });
                }
            }
            Some(Drag::Arrow { from }) => {
                if !down
                    && !given_up
                    && let Some(to) = over(at).and_then(|over| machine.states.get(over))
                {
                    add_transition(document, name, from, &to.name, chosen);
                }
                over_now |= given_up;
            }
        }
        if over_now {
            self.drag = None;
        }
    }

    fn arrows(&self, area: Rect, machine: &MachineDef, places: &[Pos2]) -> Vec<Arrow> {
        let place = |name: &str| {
            let at = machine.states.iter().position(|state| state.name == name)?;
            let corner = self.to_screen(area, *places.get(at)?);
            Some(Rect::from_min_size(corner, STATE * self.zoom))
        };
        // How many arrows there are already between two states.
        let mut beside: BTreeMap<(&str, &str), u8> = BTreeMap::new();
        let mut out = Vec::new();
        for (index, transition) in machine.transitions.iter().enumerate() {
            let Some(to) = place(&transition.to) else {
                continue;
            };
            let from = transition.from.as_deref();
            let number = beside
                .entry((from.unwrap_or_default(), &transition.to))
                .and_modify(|number| *number += 1)
                .or_default();
            let number = f32::from(*number);
            let own = from == Some(transition.to.as_str());
            let Some(from) = from.and_then(place).filter(|_| !own) else {
                // A short arrow into the top. One that starts where it ends
                // comes in at the right.
                let side = if own { to.right() } else { to.left() };
                let step = if own { -number - 1.0 } else { number + 1.0 } * 28.0 * self.zoom;
                let end = pos2(side + step, to.top());
                let start = end - vec2(0.0, 34.0 * self.zoom);
                out.push(Arrow {
                    index,
                    line: [start, end],
                    middle: end - vec2(0.0, 9.0 * self.zoom),
                    way: Vec2::DOWN,
                    any: transition.from.is_none(),
                });
                continue;
            };
            let way = (to.center() - from.center()).normalized();
            // To the right of its way, so that there and back lie side by side.
            let aside = way.rot90() * -(number + 0.5) * BESIDE * self.zoom;
            let (a, b) = (from.center() + aside, to.center() + aside);
            let line = [edge(from, a, b), edge(to, b, a)];
            out.push(Arrow {
                index,
                line,
                middle: line[0].lerp(line[1], 0.5),
                way,
                any: false,
            });
        }
        out
    }

    fn dots(&self, painter: &Painter, area: Rect, p: &Palette) {
        let mut step = GRID * 4.0;
        while step * self.zoom < 18.0 {
            step *= 2.0;
        }
        let first = self.to_canvas(area, area.min) / step;
        let first = pos2(first.x.floor(), first.y.floor()) * step;
        let spacing = step * self.zoom;
        let start = self.to_screen(area, first);
        let color = p.border.gamma_multiply(0.8);
        let columns = (area.width() / spacing) as usize + 2;
        let rows = (area.height() / spacing) as usize + 2;
        for (x, y) in (0..columns).flat_map(|x| (0..rows).map(move |y| (x, y))) {
            let at = start + vec2(x as f32, y as f32) * spacing;
            painter.rect_filled(Rect::from_center_size(at, Vec2::splat(1.5)), 0.0, color);
        }
    }

    fn paint_arrow(
        &self,
        painter: &Painter,
        p: &Palette,
        arrow: &Arrow,
        transition: &TransitionDef,
        look: Look,
    ) {
        let color = match () {
            () if look.on => p.accent,
            () if look.hovered || look.focused => p.text,
            () => p.text_weak,
        };
        let width = if look.on { 2.5 } else { 1.5 };
        painter.line_segment(arrow.line, Stroke::new(width, color));
        let size = (7.0 * self.zoom).clamp(3.5, 9.0);
        let (way, side) = (arrow.way * size, arrow.way.rot90() * size * 0.8);
        let tip = [
            arrow.middle + way,
            arrow.middle - way + side,
            arrow.middle - way - side,
        ];
        painter.add(Shape::convex_polygon(tip.to_vec(), color, Stroke::NONE));
        if look.focused {
            painter.circle_stroke(arrow.middle, size * 1.8, Stroke::new(1.5, p.focus));
        }
        let text = 11.0 * self.zoom.min(1.2);
        if text < READABLE {
            return;
        }
        if arrow.any {
            let font = FontId::new(text, theme::medium());
            let at = arrow.line[0] - vec2(0.0, 1.0);
            painter.text(at, Align2::CENTER_BOTTOM, "Any", font, color);
        }
        let room = arrow.line[0].distance(arrow.line[1]);
        if (arrow.any || room < 60.0) && !look.on && !look.hovered {
            return;
        }
        // Beside the arrow, on its own side.
        let font = FontId::new(text, theme::body().family);
        let words = shortened(&reason(transition), 40);
        let galley = painter.layout_no_wrap(words, font, color);
        let out = arrow.way.rot90() * -1.0;
        let half = galley.size() / 2.0;
        let reach = out.x.abs() * half.x + out.y.abs() * half.y + size + 3.0;
        let at = arrow.middle + out * reach;
        let area = Rect::from_center_size(at, galley.size()).expand2(vec2(3.0, 1.0));
        painter.rect_filled(area, 3.0, p.field.gamma_multiply(0.85));
        painter.galley(at - half, galley, color);
    }

    fn paint_state(
        &self,
        painter: &Painter,
        p: &Palette,
        rect: Rect,
        state: &StateDef,
        look: Look,
        runs: Option<(f64, f64)>,
    ) {
        let round = 5.0 * self.zoom;
        let fill = if look.hovered {
            p.button_hover
        } else {
            p.button
        };
        painter.rect_filled(rect, round, fill);
        if let Some((share, phase)) = runs {
            // How far it is, and how much of the figure's movement it makes up.
            let shade = p.success.gamma_multiply(0.12 + 0.3 * share as f32);
            painter.rect_filled(rect, round, shade);
            let height = (4.0 * self.zoom).max(2.0);
            let mut bar = rect.shrink2(vec2(round, 0.0));
            bar.set_top(bar.bottom() - height);
            bar.set_right(bar.left() + bar.width() * phase.clamp(0.0, 1.0) as f32);
            painter.rect_filled(bar, 0.0, p.success);
        }
        let border = match () {
            () if look.on => Stroke::new(2.0, p.accent),
            () if runs.is_some() => Stroke::new(1.5, p.success),
            () => Stroke::new(1.0, p.control_border),
        };
        painter.rect_stroke(rect, round, border, StrokeKind::Inside);
        if look.focused {
            let ring = Stroke::new(theme::size::FOCUS_RING, p.focus);
            painter.rect_stroke(rect.expand(2.0), round + 2.0, ring, StrokeKind::Outside);
        }
        let text = 13.0 * self.zoom;
        if text < READABLE {
            return;
        }
        let inner = painter.with_clip_rect(rect.shrink(4.0 * self.zoom));
        let left = rect.left() + 10.0 * self.zoom;
        let line = |y: f32| pos2(left, rect.top() + y * self.zoom);
        let font = FontId::new(text, theme::medium());
        inner.text(line(17.0), Align2::LEFT_CENTER, &state.name, font, p.text);
        let (kind, name) = about(&state.motion);
        let small = FontId::new(11.0 * self.zoom, theme::body().family);
        let text = format!("{kind}: {name}");
        inner.text(line(34.0), Align2::LEFT_CENTER, text, small, p.text_weak);
    }

    /// A flag in the corner of the state in which the machine begins.
    fn paint_entry(&self, painter: &Painter, p: &Palette, rect: Rect) {
        let size = Vec2::splat(14.0 * self.zoom);
        let at = pos2(
            rect.right() - 14.0 * self.zoom,
            rect.top() + 14.0 * self.zoom,
        );
        Icon::Flag.paint(painter, Rect::from_center_size(at, size), p.success);
    }
}

#[derive(Clone, Copy)]
struct Look {
    on: bool,
    hovered: bool,
    focused: bool,
}

pub fn shortened(text: &str, most: usize) -> String {
    if text.chars().count() <= most {
        return text.to_owned();
    }
    let start: String = text.chars().take(most - 1).collect();
    format!("{}…", start.trim_end())
}

/// A button for screen readers, which says whether it is selected.
fn say(response: &Response, label: &str, on: bool) {
    response.widget_info(|| WidgetInfo::labeled(accesskit::Role::Button, true, label));
    (response.ctx).accesskit_node_builder(response.id, |node| node.set_selected(on));
}

/// A new transition, selected so that its conditions can be set.
pub fn add_transition(
    document: &mut Document,
    machine: &str,
    from: &str,
    to: &str,
    chosen: &mut Chosen,
) {
    let mut index = 0;
    let done = document.edit("Add Transition", |graph| {
        if let Some(machine) = graph.machine_mut(machine) {
            index = machine.transitions.len();
            let mut new = TransitionDef::new(Some(from), to);
            // Without a reason it would go on in the first moment. A machine
            // has no end to wait for, so there someone has to say more.
            let old = machine.states.iter().find(|state| state.name == from);
            let ends = old.is_some_and(|s| !matches!(s.motion, MotionDef::Machine(_)));
            new.exit_time = ends.then_some(1.0);
            machine.transitions.push(new);
        }
        Ok(())
    });
    if done {
        *chosen = Chosen::Transition(index);
    }
}

/// A new state for `motion` at a place of the canvas.
pub fn add_state(
    document: &mut Document,
    machine: &str,
    motion: MotionDef,
    at: Pos2,
    chosen: &mut Chosen,
) {
    let like = about(&motion).1.to_owned();
    let name = document.now().free_name(Part::State {
        machine,
        name: &like,
    });
    let new = StateDef {
        name: name.clone(),
        motion,
        speed: 1.0,
        speed_param: None,
        at: to_file(snapped(at - STATE / 2.0)),
    };
    let done = document.edit("Add State", |graph| {
        if let Some(machine) = graph.machine_mut(machine) {
            settle(machine);
            machine.states.push(new);
        }
        Ok(())
    });
    if done {
        *chosen = Chosen::of_states([name].into());
    }
}

const ON_CANVAS: [MenuEntry; 5] = [
    MenuEntry::Command("add_state"),
    MenuEntry::Separator,
    MenuEntry::Command("select_all"),
    MenuEntry::Command("arrange"),
    MenuEntry::Command("frame"),
];
const ON_STATE: [MenuEntry; 5] = [
    MenuEntry::Command("start_here"),
    MenuEntry::Command("from_any"),
    MenuEntry::Command("duplicate"),
    MenuEntry::Separator,
    MenuEntry::Command("delete"),
];
const ON_TRANSITION: [MenuEntry; 3] = [
    MenuEntry::Command("turn_around"),
    MenuEntry::Separator,
    MenuEntry::Command("delete"),
];
