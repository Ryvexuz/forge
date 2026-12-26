//! The nodes of a material as boxes with wires between them.

use std::collections::{BTreeMap, BTreeSet};

use materials::{
    Fault, GROUPS, Input, MaterialDef, Node, Port, Usual, Width, Wire, gives, inputs_of, kind_of,
    outputs_of, widths,
};
use nodegraph::autolayout::{LayoutInput, LayoutOptions, NodeBox, layout};
use studio_ui::controls::board::Board;
use studio_ui::controls::menu::{MenuEntry, context_menu};
use studio_ui::egui::epaint::CubicBezierShape;
use studio_ui::egui::{Event, Painter, StrokeKind, WidgetInfo};
use studio_ui::{
    Align2, Color32, CommandSet, CursorIcon, FontId, Icon, Id, Key, Palette, PointerButton, Pos2,
    Rect, Response, Sense, Stroke, Ui, Vec2, accesskit, pos2, theme, vec2,
};

use crate::Chosen;
use crate::document::{Document, nodes};
use crate::finder::{Finder, Link};
use crate::words;

/// Units of the canvas. They are points when nothing is zoomed.
const WIDTH: f32 = 188.0;
const HEAD: f32 = 26.0;
const ROW: f32 = 20.0;
const FOOT: f32 = 6.0;
/// Nodes keep to multiples of this.
const GRID: f32 = 8.0;
/// The heading of a note.
const NOTE: f32 = 26.0;
/// How far a note reaches around the nodes that it is made for.
const AROUND: f32 = 20.0;
/// The least size of a note.
const SMALLEST: Vec2 = vec2(120.0, 60.0);
/// Text smaller than this cannot be read, so it is not drawn.
const READABLE: f32 = 6.0;

/// Where a node is and what it has.
struct Shape {
    id: u32,
    rect: Rect,
    /// It has a line for what is chosen in it.
    below: bool,
    outputs: &'static [Port],
    inputs: Vec<(String, Input)>,
}

impl Shape {
    fn new(node: &Node) -> Self {
        let below = kind_of(&node.kind).is_some_and(|kind| !kind.options.is_empty());
        let (outputs, inputs) = (outputs_of(node), inputs_of(node));
        let rows = usize::from(below) + outputs.len() + inputs.len();
        let size = vec2(WIDTH, HEAD + rows as f32 * ROW + FOOT);
        Self {
            id: node.id,
            rect: Rect::from_min_size(node.at.into(), size),
            below,
            outputs,
            inputs,
        }
    }

    /// How far down the middle of a row is.
    fn row(&self, row: usize) -> f32 {
        self.rect.top() + HEAD + (usize::from(self.below) + row) as f32 * ROW + ROW / 2.0
    }

    fn output(&self, name: &str) -> Option<Pos2> {
        let at = match name {
            "" => 0,
            _ => self.outputs.iter().position(|port| port.name == name)?,
        };
        Some(pos2(self.rect.right(), self.row(at)))
    }

    fn input(&self, name: &str) -> Option<Pos2> {
        let at = self.inputs.iter().position(|(known, _)| known == name)?;
        Some(pos2(self.rect.left(), self.row(self.outputs.len() + at)))
    }

    /// The row at a place of the canvas: an output or an input.
    fn port_at(&self, at: Pos2) -> Option<End> {
        let near = self.rect.expand2(vec2(14.0, 0.0));
        if !near.contains(at) {
            return None;
        }
        let row = ((at.y - self.row(0)) / ROW).round();
        let row = (row >= 0.0).then_some(row as usize)?;
        if let Some(port) = self.outputs.get(row) {
            return Some(End::Output(port.name));
        }
        let (name, _) = self.inputs.get(row - self.outputs.len())?;
        Some(End::Input(name.clone()))
    }
}

enum End {
    Output(&'static str),
    Input(String),
}

enum Drag {
    /// A rectangle around nodes, from its first corner on the canvas.
    Around { from: Pos2, before: BTreeSet<u32> },
    Boxes {
        from: Pos2,
        nodes: BTreeMap<u32, Pos2>,
        note: Option<(usize, Pos2)>,
        token: u64,
    },
    /// The lower right corner of a note.
    Corner { note: usize, token: u64 },
    /// The free end of a wire.
    Wire {
        link: Link,
        /// Where its other end is.
        from: Pos2,
        /// The step in which it was taken off an input.
        taken: Option<u64>,
        token: u64,
    },
}

/// What is known of the nodes until they change.
#[derive(Default)]
struct Known {
    revision: u64,
    widths: BTreeMap<u32, usize>,
    /// Those that the material needs.
    used: BTreeSet<u32>,
}

#[derive(Default)]
pub struct Canvas {
    board: Board,
    drag: Option<Drag>,
    /// Everything was brought into view once.
    framed: bool,
    known: Known,
    /// The list to add something from, while it is open.
    pub finder: Option<Finder>,
    /// The keyboard is here, so letters are commands.
    pub listens: bool,
    /// What somebody pasted in this frame.
    pub pasted: Option<String>,
    /// Where the pointer was last, or the middle of what shows.
    pub place: Pos2,
    area: Option<Rect>,
    id: Option<Id>,
}

/// Everything that the canvas shows and changes.
pub struct Shown<'a> {
    pub document: &'a mut Document,
    pub chosen: &'a mut Chosen,
    pub commands: &'a mut CommandSet,
    pub fault: Option<&'a Fault>,
    /// The output that the picture shows instead of the material.
    pub looks_at: Option<&'a Wire>,
}

#[derive(Clone, Copy)]
struct Look {
    on: bool,
    hovered: bool,
    focused: bool,
}

impl Look {
    fn of(response: &Response, on: bool) -> Self {
        Self {
            on,
            hovered: response.hovered(),
            focused: response.has_focus(),
        }
    }

    fn border(self, p: &Palette) -> Stroke {
        match self {
            Self { on: true, .. } => Stroke::new(2.0, p.accent),
            Self { hovered: true, .. } => Stroke::new(1.0, p.text_weak),
            _ => Stroke::new(1.0, p.control_border),
        }
    }
}

pub fn snapped(at: Pos2) -> Pos2 {
    (at / GRID).round() * GRID
}

/// The colour of values with so many numbers.
fn hue(p: &Palette, width: usize) -> Color32 {
    match width {
        1 => p.text_weak,
        2 => p.axis[1],
        3 => p.warning,
        _ => p.accent,
    }
}

fn group_color(p: &Palette, node: &Node) -> Color32 {
    let group = kind_of(&node.kind).map_or("", |kind| kind.group);
    match GROUPS.iter().position(|known| *known == group) {
        Some(0) => p.axis[1],
        Some(1) => p.axis[2],
        Some(2) => p.warning,
        Some(3) => p.axis[3],
        Some(4) => p.text_weak,
        Some(5) => p.axis[0],
        _ => p.success,
    }
}

/// The nodes that lead to the output.
fn used(def: &MaterialDef) -> BTreeSet<u32> {
    let mut found = BTreeSet::new();
    let mut open = vec![0];
    while let Some(id) = open.pop() {
        if found.insert(id)
            && let Some(node) = def.node(id)
        {
            open.extend(node.wires.values().map(|wire| wire.node));
        }
    }
    found
}

/// A place for each node so that all wires go to the right.
pub fn arrange(def: &mut MaterialDef) {
    let shapes: Vec<Shape> = def.all().map(Shape::new).collect();
    let boxes = shapes.iter().map(|shape| NodeBox {
        id: shape.id.into(),
        w: shape.rect.width(),
        h: shape.rect.height(),
    });
    let wires = (def.all()).flat_map(|node| {
        let from = node.wires.values().map(|wire| u64::from(wire.node));
        from.map(|from| (from, u64::from(node.id)))
    });
    let input = LayoutInput {
        nodes: boxes.collect(),
        edges: wires.collect::<BTreeSet<_>>().into_iter().collect(),
    };
    let options = LayoutOptions {
        layer_gap: 72.0,
        node_gap: 24.0,
        ..LayoutOptions::default()
    };
    let Ok(done) = layout(&input, &options) else {
        return;
    };
    // The output stays where it is.
    let at = |id: u32| done.positions.get(&u64::from(id)).copied();
    let [x, y] = at(0).unwrap_or_default();
    let by = vec2(def.output.at[0] - x, def.output.at[1] - y);
    for node in &mut def.nodes {
        if let Some([x, y]) = at(node.id) {
            node.at = snapped(pos2(x, y) + by).into();
        }
    }
}

/// The rectangle of a note around some nodes.
pub fn around(def: &MaterialDef, ids: &BTreeSet<u32>) -> Rect {
    let all = def.all().filter(|node| ids.contains(&node.id));
    let all = all.fold(Rect::NOTHING, |all, node| all.union(Shape::new(node).rect));
    let mut all = all.expand(AROUND);
    all.min.y -= NOTE;
    all
}

/// The input of a node that a wire goes to if nobody says which.
pub fn first_free(node: &Node) -> Option<String> {
    let inputs = inputs_of(node);
    let free = inputs
        .iter()
        .find(|(name, _)| !node.wires.contains_key(name));
    free.or(inputs.first()).map(|(name, _)| name.clone())
}

fn curve(from: Pos2, to: Pos2, zoom: f32) -> [Pos2; 4] {
    let reach = ((to.x - from.x).abs() * 0.5).clamp(24.0 * zoom, 160.0 * zoom);
    [from, from + vec2(reach, 0.0), to - vec2(reach, 0.0), to]
}

/// Something for screen readers, which says whether it is selected.
fn say(response: &Response, label: &str, on: bool) {
    response.widget_info(|| WidgetInfo::labeled(accesskit::Role::Button, true, label));
    (response.ctx).accesskit_node_builder(response.id, |node| node.set_selected(on));
}

impl Canvas {
    pub fn to_canvas(&self, at: Pos2) -> Pos2 {
        self.area
            .map_or(Pos2::ZERO, |area| self.board.to_board(area, at))
    }

    /// Bring everything into view, with the next frame.
    pub fn show_all(&mut self) {
        self.framed = false;
    }

    /// Opens the list of everything that can be added.
    pub fn find(&mut self, link: Option<Link>, at: Option<Pos2>) {
        let Some(area) = self.area else {
            return;
        };
        let at = at.unwrap_or_else(|| {
            let at = self.board.to_screen(area, self.place);
            if area.contains(at) { at } else { area.center() }
        });
        self.finder = Some(Finder::new(at, self.board.to_board(area, at), link));
    }

    fn know(&mut self, def: &MaterialDef, revision: u64) {
        if self.known.revision != revision {
            self.known = Known {
                revision,
                widths: widths(def),
                used: used(def),
            };
        }
    }

    /// Letters are commands again.
    pub fn listen(&self, ui: &Ui) {
        if let Some(id) = self.id {
            ui.memory_mut(|memory| memory.request_focus(id));
        }
    }

    /// What was picked from a menu, and what lies behind the nodes. Nothing for an instance.
    pub fn show(
        &mut self,
        ui: &mut Ui,
        shown: Shown<'_>,
    ) -> Option<(Option<&'static str>, Response)> {
        let Shown {
            document,
            chosen,
            commands,
            fault,
            looks_at,
        } = shown;
        let materials::MaterialFile::Nodes(def) = document.now() else {
            return None;
        };
        let def = def.clone();
        self.know(&def, document.revision());
        let area = ui.available_rect_before_wrap();
        self.area = Some(area);
        let id = ui.make_persistent_id("material canvas");
        self.id = Some(id);
        let back = ui.interact(area, id, Sense::click_and_drag());
        back.widget_info(|| WidgetInfo::labeled(accesskit::Role::Canvas, true, "Nodes"));
        let shapes: Vec<Shape> = def.all().map(Shape::new).collect();
        if !self.framed && area.is_positive() {
            self.framed = true;
            self.drag = None;
            let notes = def.notes.iter().map(note_rect);
            let all = shapes.iter().map(|shape| shape.rect).chain(notes);
            self.board
                .frame(area, all.fold(Rect::NOTHING, |all, one| all.union(one)));
        }
        let busy = self.drag.is_some();
        self.board.look_around(ui, area, &back, busy);
        let zoom = self.board.zoom();
        let pointer = ui.input(|input| input.pointer.latest_pos());
        let pressed = ui.input(|input| input.pointer.press_origin());
        let toggles = ui.input(|input| input.modifiers.command || input.modifiers.shift);
        let mut picked = None;
        let mut listens = back.has_focus();

        // Notes are below everything else.
        let mut notes = Vec::new();
        for (index, note) in def.notes.iter().enumerate() {
            let rect = self.board.rect(area, note_rect(note));
            let mut head = rect;
            head.set_height(NOTE * zoom);
            let response = ui.interact(head, id.with(("note", index)), Sense::click_and_drag());
            let on = *chosen == Chosen::Note(index);
            say(&response, &format!("Note {}: {}", index + 1, note.text), on);
            listens |= response.has_focus();
            if response.clicked() || response.secondary_clicked() {
                *chosen = Chosen::Note(index);
                response.request_focus();
            }
            if response.drag_started_by(PointerButton::Primary)
                && let Some(from) = pressed
            {
                *chosen = Chosen::Note(index);
                let whole = note_rect(note);
                let inside = shapes.iter().filter(|s| whole.contains_rect(s.rect));
                self.drag = Some(Drag::Boxes {
                    from: self.board.to_board(area, from),
                    nodes: inside.map(|s| (s.id, s.rect.min)).collect(),
                    note: Some((index, whole.min)),
                    token: document.token(),
                });
            }
            let corner = Rect::from_center_size(rect.max, Vec2::splat((18.0 * zoom).max(12.0)));
            let corner = ui
                .interact(corner, id.with(("corner", index)), Sense::DRAG)
                .on_hover_cursor(CursorIcon::ResizeNwSe);
            if corner.drag_started_by(PointerButton::Primary) {
                *chosen = Chosen::Note(index);
                self.drag = Some(Drag::Corner {
                    note: index,
                    token: document.token(),
                });
            }
            picked = picked.or(context_menu(&response, commands, &ON_NOTE));
            notes.push((rect, Look::of(&response, on)));
        }

        let mut looks = Vec::new();
        for (node, shape) in def.all().zip(&shapes) {
            let rect = self.board.rect(area, shape.rect);
            let response = ui.interact(rect, id.with(node.id), Sense::click_and_drag());
            let on = chosen.has(node.id);
            say(&response, &format!("Node {}", words::full_title(node)), on);
            let wrong = fault.filter(|fault| fault.node == Some(node.id));
            if let Some(fault) = wrong {
                ui.ctx().accesskit_node_builder(response.id, |known| {
                    known.set_description(fault.text.as_str());
                });
            }
            listens |= response.has_focus();
            if response.clicked() {
                response.request_focus();
                chosen.click(node.id, toggles);
            }
            if response.secondary_clicked() && !on {
                chosen.click(node.id, false);
            }
            if response.double_clicked() {
                picked = Some("look");
            }
            if response.drag_started_by(PointerButton::Primary)
                && let Some(from) = pressed
            {
                if !on {
                    chosen.click(node.id, toggles);
                }
                self.drag = Some(Drag::Boxes {
                    from: self.board.to_board(area, from),
                    nodes: (shapes.iter().filter(|s| chosen.has(s.id)))
                        .map(|s| (s.id, s.rect.min))
                        .collect(),
                    note: None,
                    token: document.token(),
                });
            }
            let menu: &[MenuEntry] = if node.id == 0 { &ON_OUTPUT } else { &ON_NODE };
            picked = picked.or(context_menu(&response, commands, menu));
            looks.push(Look::of(&response, on));
            let response = match kind_of(&node.kind) {
                Some(kind) => response.on_hover_text(kind.about),
                None => response,
            };
            self.ports(ui, area, response.id, node, shape, &shapes, document);
        }

        let at = pointer.unwrap_or(area.center());
        if area.contains(at) && pointer.is_some() {
            self.place = self.board.to_board(area, at);
        }
        if back.clicked() || back.secondary_clicked() {
            *chosen = Chosen::Material;
            ui.memory_mut(|memory| memory.request_focus(id));
        }
        if back.double_clicked() {
            self.find(None, Some(at));
        }
        picked = picked.or(context_menu(&back, commands, &ON_CANVAS));
        if back.drag_started_by(PointerButton::Primary)
            && let Some(from) = pressed
        {
            self.drag = Some(Drag::Around {
                from: self.board.to_board(area, from),
                before: match chosen {
                    Chosen::Nodes(ids) if toggles => ids.clone(),
                    _ => BTreeSet::new(),
                },
            });
        }
        self.dragged(ui, area, at, &shapes, document, chosen);
        self.listens = listens && !ui.ctx().text_edit_focused();
        picked = picked.or(self.copies(ui));

        if ui.is_rect_visible(area) {
            // What just moved shows where it is now.
            let now = match document.now() {
                materials::MaterialFile::Nodes(now) => now,
                materials::MaterialFile::Instance(_) => return None,
            };
            let p = Palette::of(ui);
            let painter = ui.painter().with_clip_rect(area);
            painter.rect_filled(area, 0.0, p.field);
            self.board.dots(&painter, area, p, GRID * 4.0);
            for (note, (_, look)) in now.notes.iter().zip(&notes) {
                self.paint_note(&painter, p, area, note, *look);
            }
            let shapes: Vec<Shape> = now.all().map(Shape::new).collect();
            self.paint_wires(&painter, p, area, now, &shapes);
            for ((node, shape), look) in now.all().zip(&shapes).zip(&looks) {
                let rect = self.board.rect(area, shape.rect);
                if !rect.expand(12.0).intersects(area) {
                    continue;
                }
                let wrong = fault.is_some_and(|fault| fault.node == Some(node.id));
                let seen = looks_at.is_some_and(|wire| wire.node == node.id);
                self.paint_node(&painter, p, area, now, (node, shape), *look, (wrong, seen));
            }
            self.paint_drag(&painter, p, area, at, &shapes);
        }
        if back.has_focus() && !back.is_pointer_button_down_on() {
            let ring = Stroke::new(1.0, Palette::of(ui).focus);
            let inner = area.shrink(0.5);
            ui.painter()
                .rect_stroke(inner, 0.0, ring, StrokeKind::Inside);
        }
        Some((picked, back))
    }

    /// Windows send these as what they mean, besides the keys.
    fn copies(&mut self, ui: &Ui) -> Option<&'static str> {
        if !self.listens {
            return None;
        }
        let mut found = None;
        ui.input_mut(|input| {
            input.events.retain(|event| {
                found = Some(match event {
                    Event::Copy => "copy",
                    Event::Cut => "cut",
                    Event::Paste(text) => {
                        self.pasted = Some(text.clone());
                        "paste"
                    }
                    _ => return true,
                });
                false
            });
        });
        found
    }

    /// Where wires begin and end. They can only be dragged: with the keyboard the properties of a
    /// node connect it.
    #[expect(clippy::too_many_arguments, reason = "a node and what is around it")]
    fn ports(
        &mut self,
        ui: &Ui,
        area: Rect,
        id: Id,
        node: &Node,
        shape: &Shape,
        shapes: &[Shape],
        document: &mut Document,
    ) {
        let size = Vec2::splat((16.0 * self.board.zoom()).max(12.0));
        let outputs = shape.outputs.iter().map(|port| (port.name, true));
        let inputs = shape.inputs.iter().map(|(name, _)| (name.as_str(), false));
        for (name, is_output) in outputs.chain(inputs) {
            let at = match is_output {
                true => shape.output(name),
                false => shape.input(name),
            };
            let Some(at) = at else { continue };
            let rect = Rect::from_center_size(self.board.to_screen(area, at), size);
            let port = ui
                .interact(rect, id.with((name, is_output)), Sense::DRAG)
                .on_hover_cursor(CursorIcon::Crosshair);
            if !port.drag_started_by(PointerButton::Primary) {
                continue;
            }
            let token = document.token();
            let old = node.wires.get(name).filter(|_| !is_output);
            let start = |wire: &Wire| {
                let from = shapes.iter().find(|shape| shape.id == wire.node)?;
                from.output(&wire.output)
            };
            self.drag = Some(match old.and_then(|wire| Some((wire, start(wire)?))) {
                Some((wire, from)) => {
                    let (to, input) = (node.id, name.to_owned());
                    let free = nodes(move |def| {
                        if let Some(node) = def.node_mut(to) {
                            node.wires.remove(&input);
                        }
                        Ok(())
                    });
                    document.change("Take Wire Off", token, free);
                    Drag::Wire {
                        link: Link::From(wire.clone()),
                        from,
                        taken: Some(token),
                        token,
                    }
                }
                None => Drag::Wire {
                    link: match is_output {
                        true => Link::From(Wire {
                            node: node.id,
                            output: name.to_owned(),
                        }),
                        false => Link::To(node.id, name.to_owned()),
                    },
                    from: at,
                    taken: None,
                    token,
                },
            });
        }
    }

    fn dragged(
        &mut self,
        ui: &Ui,
        area: Rect,
        at: Pos2,
        shapes: &[Shape],
        document: &mut Document,
        chosen: &mut Chosen,
    ) {
        let (down, given_up) =
            ui.input(|input| (input.pointer.primary_down(), input.key_pressed(Key::Escape)));
        let here = self.board.to_board(area, at);
        let mut open = None;
        match &self.drag {
            None => return,
            Some(Drag::Around { from, before }) => {
                let around = Rect::from_two_pos(*from, here);
                let caught = shapes.iter().filter(|s| around.intersects(s.rect));
                let all = before.iter().copied().chain(caught.map(|s| s.id)).collect();
                *chosen = Chosen::of(all);
            }
            Some(Drag::Boxes {
                from,
                nodes: starts,
                note,
                token,
            }) => {
                let by = here - *from;
                if given_up {
                    document.take_back(*token);
                } else {
                    let moved = nodes(|def| {
                        for (id, start) in starts {
                            if let Some(node) = def.node_mut(*id) {
                                node.at = snapped(*start + by).into();
                            }
                        }
                        if let Some((index, start)) = note
                            && let Some(note) = def.notes.get_mut(*index)
                        {
                            note.at = snapped(*start + by).into();
                        }
                        Ok(())
                    });
                    document.change("Move", *token, moved);
                }
            }
            Some(Drag::Corner { note, token }) => {
                if given_up {
                    document.take_back(*token);
                } else {
                    let sized = nodes(|def| {
                        if let Some(note) = def.notes.get_mut(*note) {
                            let size = snapped(here) - Pos2::from(note.at);
                            note.size = size.max(SMALLEST).into();
                        }
                        Ok(())
                    });
                    document.change("Resize Note", *token, sized);
                }
            }
            Some(Drag::Wire {
                link, taken, token, ..
            }) => {
                if given_up {
                    if let Some(taken) = taken {
                        document.take_back(*taken);
                    }
                } else if !down {
                    // Those on top come last.
                    let over = shapes
                        .iter()
                        .rev()
                        .find(|s| s.rect.expand(8.0).contains(here));
                    match over {
                        Some(shape) => connect(document, link, shape, here, *token),
                        None if taken.is_none() && area.contains(at) => {
                            open = Some(link.clone());
                        }
                        None => {}
                    }
                }
            }
        }
        if let Some(link) = open {
            self.find(Some(link), Some(at));
        }
        if !down || given_up {
            self.drag = None;
        }
    }

    fn paint_note(
        &self,
        painter: &Painter,
        p: &Palette,
        area: Rect,
        note: &materials::Note,
        look: Look,
    ) {
        let rect = self.board.rect(area, note_rect(note));
        let zoom = self.board.zoom();
        let color = words::shade(&note.color);
        let round = 4.0 * zoom;
        painter.rect_filled(rect, round, color.gamma_multiply(0.14));
        let mut head = rect;
        head.set_height(NOTE * zoom);
        painter.rect_filled(head, round, color.gamma_multiply(0.35));
        let line = match look {
            Look { on: true, .. } => Stroke::new(2.0, p.accent),
            _ => Stroke::new(1.0, color.gamma_multiply(0.7)),
        };
        painter.rect_stroke(rect, round, line, StrokeKind::Inside);
        self.ring(painter, p, rect, look);
        let text = 13.0 * zoom;
        if text >= READABLE {
            let font = FontId::new(text, theme::medium());
            let inner = painter.with_clip_rect(rect.intersect(painter.clip_rect()));
            let at = head.left_center() + vec2(8.0 * zoom, 0.0);
            inner.text(at, Align2::LEFT_CENTER, &note.text, font, p.text);
        }
    }

    fn ring(&self, painter: &Painter, p: &Palette, rect: Rect, look: Look) {
        if look.focused {
            let ring = Stroke::new(theme::size::FOCUS_RING, p.focus);
            painter.rect_stroke(rect.expand(2.0), 6.0, ring, StrokeKind::Outside);
        }
    }

    fn paint_wires(
        &self,
        painter: &Painter,
        p: &Palette,
        area: Rect,
        def: &MaterialDef,
        shapes: &[Shape],
    ) {
        let zoom = self.board.zoom();
        let places: BTreeMap<u32, &Shape> = shapes.iter().map(|s| (s.id, s)).collect();
        for (node, shape) in def.all().zip(shapes) {
            for (input, wire) in &node.wires {
                let ends = places
                    .get(&wire.node)
                    .and_then(|from| Some([from.output(&wire.output)?, shape.input(input)?]));
                let Some([from, to]) = ends.map(|e| e.map(|at| self.board.to_screen(area, at)))
                else {
                    continue;
                };
                if !Rect::from_two_pos(from, to)
                    .expand(160.0 * zoom)
                    .intersects(area)
                {
                    continue;
                }
                let mut color = self.hue_of(p, def, wire);
                if !self.known.used.contains(&node.id) {
                    color = color.gamma_multiply(0.4);
                }
                let line = Stroke::new((2.0 * zoom).max(1.0), color);
                painter.add(bezier(curve(from, to, zoom), line));
            }
        }
    }

    fn hue_of(&self, p: &Palette, def: &MaterialDef, wire: &Wire) -> Color32 {
        let found = def.node(wire.node).and_then(|from| {
            let ports = outputs_of(from);
            let named = ports.iter().find(|port| port.name == wire.output);
            let whole = self.known.widths.get(&from.id).copied().unwrap_or(1);
            Some(gives(def, from, named.or(ports.first())?, whole))
        });
        hue(p, found.unwrap_or(1))
    }

    #[expect(clippy::too_many_arguments, reason = "a node and how it is right now")]
    fn paint_node(
        &self,
        painter: &Painter,
        p: &Palette,
        area: Rect,
        def: &MaterialDef,
        (node, shape): (&Node, &Shape),
        look: Look,
        (wrong, seen): (bool, bool),
    ) {
        let zoom = self.board.zoom();
        let rect = self.board.rect(area, shape.rect);
        let mut painter = painter.clone();
        if !self.known.used.contains(&node.id) && !look.on && !seen {
            // Nothing of it is in the material.
            painter.multiply_opacity(0.55);
        }
        let round = 5.0 * zoom;
        painter.rect_filled(rect, round, p.panel);
        let mut head = rect;
        head.set_height(HEAD * zoom);
        let color = group_color(p, node);
        painter.rect_filled(head, round, color.gamma_multiply(0.28));
        let border = match () {
            () if wrong => Stroke::new(2.0, p.error),
            () if seen && !look.on => Stroke::new(2.0, p.success),
            () => look.border(p),
        };
        painter.rect_stroke(rect, round, border, StrokeKind::Inside);
        self.ring(&painter, p, rect, look);
        let text = 13.0 * zoom;
        let readable = text >= READABLE;
        let small = FontId::new(12.0 * zoom, theme::body().family);
        let inner = painter.with_clip_rect(rect.shrink(3.0 * zoom).intersect(area));
        if readable {
            let font = FontId::new(text, theme::medium());
            let at = head.left_center() + vec2(10.0 * zoom, 0.0);
            inner.text(at, Align2::LEFT_CENTER, words::title(node), font, p.text);
        }
        let sign = match () {
            () if wrong => Some((Icon::Warning, p.error)),
            () if seen => Some((Icon::Visible, p.success)),
            () => None,
        };
        if let Some((icon, color)) = sign {
            let at = head.right_center() - vec2(14.0 * zoom, 0.0);
            let size = Vec2::splat(14.0 * zoom);
            icon.paint(&painter, Rect::from_center_size(at, size), color);
        }
        let line = |row: f32| rect.top() + (HEAD + (row + 0.5) * ROW) * zoom;
        if readable && shape.below {
            let at = pos2(rect.left() + 10.0 * zoom, line(0.0));
            let text = words::below(def, node);
            inner.text(at, Align2::LEFT_CENTER, text, small.clone(), p.text_weak);
        }
        let first = usize::from(shape.below);
        let radius = (4.0 * zoom).max(2.0);
        let whole = self.known.widths.get(&node.id).copied().unwrap_or(1);
        for (row, port) in shape.outputs.iter().enumerate() {
            let y = line((first + row) as f32);
            let at = pos2(rect.right(), y);
            let color = hue(p, gives(def, node, port, whole));
            painter.circle(at, radius, color, Stroke::new(1.0, p.field));
            if readable {
                let at = at - vec2(12.0 * zoom, 0.0);
                inner.text(at, Align2::RIGHT_CENTER, port.title, small.clone(), p.text);
            }
        }
        let first = first + shape.outputs.len();
        for (row, (name, input)) in shape.inputs.iter().enumerate() {
            let y = line((first + row) as f32);
            let at = pos2(rect.left(), y);
            let wire = node.wires.get(name);
            let color = match (wire, input.width) {
                (Some(wire), _) => self.hue_of(p, def, wire),
                (None, Width::Any | Width::One) => hue(p, 1),
                (None, Width::Two) => hue(p, 2),
                (None, Width::Three) => hue(p, 3),
                (None, Width::Four) => hue(p, 4),
            };
            let fill = if wire.is_some() { color } else { p.panel };
            painter.circle(at, radius, fill, Stroke::new((1.5 * zoom).max(1.0), color));
            if !readable {
                continue;
            }
            let title = words::input_title(name, input);
            let at = at + vec2(12.0 * zoom, 0.0);
            let title = inner.text(at, Align2::LEFT_CENTER, title, small.clone(), p.text);
            if wire.is_some() {
                continue;
            }
            let end = pos2(rect.right() - 10.0 * zoom, y);
            let numbers = words::numbers(node, name, input);
            if let (Some(numbers), true) = (numbers, input.color) {
                let size = vec2(26.0, 12.0) * zoom;
                let swatch = Rect::from_center_size(end - vec2(size.x / 2.0, 0.0), size);
                painter.rect_filled(swatch, 2.0 * zoom, words::shade(numbers));
                let line = Stroke::new(1.0, p.border);
                painter.rect_stroke(swatch, 2.0 * zoom, line, StrokeKind::Inside);
                continue;
            }
            let value = match (numbers, input.usual) {
                (Some(numbers), _) => words::list(numbers),
                (None, Usual::Surface(_, words)) => words.to_owned(),
                _ => continue,
            };
            // It begins after the name, whatever is cut off.
            let room = Rect::from_x_y_ranges(title.right() + 6.0 * zoom..=end.x, rect.y_range());
            let inner = inner.with_clip_rect(room.intersect(inner.clip_rect()));
            let galley = inner.layout_no_wrap(value, small.clone(), p.text_weak);
            let left = (end.x - galley.size().x).max(room.left());
            let at = pos2(left, y - galley.size().y / 2.0);
            inner.galley(at, galley, p.text_weak);
        }
    }

    fn paint_drag(&self, painter: &Painter, p: &Palette, area: Rect, at: Pos2, shapes: &[Shape]) {
        match &self.drag {
            Some(Drag::Around { from, .. }) => {
                let around = Rect::from_two_pos(self.board.to_screen(area, *from), at);
                painter.rect_filled(around, 0.0, p.accent.gamma_multiply(0.15));
                let line = Stroke::new(1.0, p.accent);
                painter.rect_stroke(around, 0.0, line, StrokeKind::Inside);
            }
            Some(Drag::Wire { link, from, .. }) => {
                let zoom = self.board.zoom();
                let from = self.board.to_screen(area, *from);
                let points = match link {
                    Link::From(_) => curve(from, at, zoom),
                    Link::To(..) => curve(at, from, zoom),
                };
                painter.add(bezier(points, Stroke::new(2.0, p.accent)));
                let here = self.board.to_board(area, at);
                let mut over = shapes.iter().rev();
                let over = over.find(|s| s.rect.expand(8.0).contains(here));
                let port = over.and_then(|shape| match (link, shape.port_at(here)?) {
                    (Link::From(_), End::Input(name)) => shape.input(&name),
                    (Link::To(..), End::Output(name)) => shape.output(name),
                    _ => None,
                });
                let line = Stroke::new(2.0, p.accent);
                if let Some(port) = port {
                    let at = self.board.to_screen(area, port);
                    painter.circle_stroke(at, (8.0 * zoom).max(5.0), line);
                } else if let Some(shape) = over {
                    let rect = self.board.rect(area, shape.rect);
                    painter.rect_stroke(rect, 4.0, line, StrokeKind::Outside);
                }
            }
            _ => {}
        }
    }
}

fn note_rect(note: &materials::Note) -> Rect {
    Rect::from_min_size(note.at.into(), note.size.into())
}

fn bezier(points: [Pos2; 4], line: Stroke) -> CubicBezierShape {
    CubicBezierShape::from_points_stroke(points, false, Color32::TRANSPARENT, line)
}

/// Puts the free end of a wire onto a node.
fn connect(document: &mut Document, link: &Link, shape: &Shape, at: Pos2, token: u64) {
    let port = shape.port_at(at);
    let id = shape.id;
    let done = nodes(|def| match (link, port) {
        (Link::From(wire), Some(End::Input(name))) => def.connect(wire.clone(), id, &name),
        // Back where it came from, so nothing was meant.
        (Link::From(wire), _) if wire.node == id => Ok(()),
        (Link::To(node, _), _) if *node == id => Ok(()),
        (Link::From(wire), _) => {
            let input = def.node(id).and_then(first_free);
            let input = input.ok_or("it takes nothing")?;
            def.connect(wire.clone(), id, &input)
        }
        (Link::To(node, input), port) => {
            let output = match port {
                Some(End::Output(name)) => name,
                _ => "",
            };
            let wire = Wire {
                node: id,
                output: output.to_owned(),
            };
            def.connect(wire, *node, input)
        }
    });
    document.change("Connect", token, done);
}

const ON_CANVAS: [MenuEntry; 8] = [
    MenuEntry::Command("add_node"),
    MenuEntry::Command("new_parameter"),
    MenuEntry::Command("note"),
    MenuEntry::Separator,
    MenuEntry::Command("paste"),
    MenuEntry::Command("select_all"),
    MenuEntry::Command("arrange"),
    MenuEntry::Command("frame"),
];
const ON_NODE: [MenuEntry; 11] = [
    MenuEntry::Command("look"),
    MenuEntry::Command("make_parameter"),
    MenuEntry::Command("note"),
    MenuEntry::Command("disconnect"),
    MenuEntry::Separator,
    MenuEntry::Command("cut"),
    MenuEntry::Command("copy"),
    MenuEntry::Command("paste"),
    MenuEntry::Command("duplicate"),
    MenuEntry::Separator,
    MenuEntry::Command("delete"),
];
const ON_OUTPUT: [MenuEntry; 3] = [
    MenuEntry::Command("look"),
    MenuEntry::Command("note"),
    MenuEntry::Command("disconnect"),
];
const ON_NOTE: [MenuEntry; 1] = [MenuEntry::Command("delete")];
