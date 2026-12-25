//! The list of everything in a graph.

use animation_core::graph_def::{
    BlendSpaceDef, ClipDef, GraphDef, LayerDef, LayerMode, MachineDef, MotionDef, ParameterDef,
    ParameterKind, StateDef,
};
use animation_core::graph_edit::Part;
use studio_ui::controls::button::Button;
use studio_ui::controls::property::section_heading;
use studio_ui::egui::{Popup, WidgetInfo};
use studio_ui::{Align2, Icon, Palette, Response, ScrollArea, Sense, Ui, accesskit, theme, vec2};

use crate::canvas::to_file;
use crate::document::Document;
use crate::figure::Trial;
use crate::{Chosen, first_kind};

/// A part of the graph on its way to the canvas, where it becomes a state.
pub struct Carried(pub MotionDef);

/// One line. It says what it is and whether it is chosen.
fn line(ui: &mut Ui, icon: Icon, kind: &str, name: &str, tail: &str, on: bool) -> Response {
    let size = vec2(ui.available_width(), theme::size::CONTROL);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click_and_drag());
    let label = format!("{kind} {name}");
    response.widget_info(|| WidgetInfo::labeled(accesskit::Role::Button, true, &label));
    ui.ctx()
        .accesskit_node_builder(response.id, |node| node.set_selected(on));
    let p = Palette::of(ui);
    let painter = ui.painter().with_clip_rect(rect);
    let ink = if on { p.on_selection } else { p.text };
    if on {
        painter.rect_filled(rect, theme::RADIUS, p.selection);
    } else if response.hovered() {
        painter.rect_filled(rect, theme::RADIUS, p.row_hover);
    }
    if response.has_focus() {
        let ring = studio_ui::Stroke::new(1.0, p.focus);
        let inside = studio_ui::egui::StrokeKind::Inside;
        painter.rect_stroke(rect, theme::RADIUS, ring, inside);
    }
    let middle = rect.left_center();
    let place = studio_ui::Rect::from_center_size(middle + vec2(20.0, 0.0), vec2(14.0, 14.0));
    icon.paint(&painter, place, ink);
    let at = middle + vec2(34.0, 0.0);
    painter.text(at, Align2::LEFT_CENTER, name, theme::body(), ink);
    if !tail.is_empty() {
        let weak = if on { ink } else { p.text_weak };
        let at = rect.right_center() - vec2(6.0, 0.0);
        painter.text(at, Align2::RIGHT_CENTER, tail, theme::small(), weak);
    }
    response
}

/// A heading with a button that adds something. Returns whether the lines
/// below show, and the button.
fn heading(ui: &mut Ui, title: &str, add: &str) -> (bool, Response) {
    let id = ui.scope_id().with(title);
    let mut open = ui.data(|data| data.get_temp(id)).unwrap_or(true);
    let top = ui.cursor().left_top();
    let width = ui.available_width();
    open = section_heading(ui, title, open);
    ui.data_mut(|data| data.insert_temp(id, open));
    let area = studio_ui::Rect::from_min_size(top + vec2(width - 22.0, 2.0), vec2(20.0, 20.0));
    let button = ui.put(area, Button::icon_only(Icon::Plus, add).size(20.0));
    (open, button)
}

pub fn show(
    ui: &mut Ui,
    document: &mut Document,
    trial: &Trial,
    machine: &mut String,
    chosen: &mut Chosen,
) {
    let graph = document.graph().clone();
    ui.spacing_mut().item_spacing.y = 1.0;
    ScrollArea::vertical()
        .id_salt("graph outline")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let on = *chosen == Chosen::Graph;
            if line(ui, Icon::Settings, "Graph", "Figure", "", on).clicked() {
                *chosen = Chosen::Graph;
            }
            machines(ui, document, &graph, machine, chosen);
            layers(ui, document, &graph, machine, chosen);
            parameters(ui, document, &graph, chosen);
            clips(ui, document, trial, &graph, chosen);
            spaces(ui, document, &graph, chosen);
        });
}

fn machines(
    ui: &mut Ui,
    document: &mut Document,
    graph: &GraphDef,
    machine: &mut String,
    chosen: &mut Chosen,
) {
    let (open, button) = heading(ui, "Machines", "Add Machine");
    for found in graph.machines.iter().filter(|_| open) {
        let tail = match found.states.len() {
            1 => "1 state".to_owned(),
            many => format!("{many} states"),
        };
        let on = *chosen == Chosen::Machine(found.name.clone());
        let icon = if found.name == *machine {
            Icon::Visible
        } else {
            Icon::Link
        };
        if line(ui, icon, "Machine", &found.name, &tail, on).clicked() {
            machine.clone_from(&found.name);
            *chosen = Chosen::Machine(found.name.clone());
        }
    }
    if button.clicked() {
        let name = graph.free_name(Part::Machine("machine"));
        if let Some(motion) = first_motion(graph) {
            let new = MachineDef {
                name: name.clone(),
                entry: "start".to_owned(),
                states: vec![StateDef {
                    name: "start".to_owned(),
                    motion,
                    speed: 1.0,
                    speed_param: None,
                    at: to_file(studio_ui::Pos2::ZERO),
                }],
                transitions: Vec::new(),
            };
            document.edit("Add Machine", |graph| {
                graph.machines.push(new);
                Ok(())
            });
            machine.clone_from(&name);
            *chosen = Chosen::Machine(name);
        } else {
            document.problem = Some("add a clip first, for its first state to play".into());
        }
    }
}

/// What a new state plays.
pub fn first_motion(graph: &GraphDef) -> Option<MotionDef> {
    let clip = graph.clips.first();
    clip.map(|clip| MotionDef::Clip(clip.name.clone()))
}

fn layers(
    ui: &mut Ui,
    document: &mut Document,
    graph: &GraphDef,
    machine: &mut String,
    chosen: &mut Chosen,
) {
    let (open, button) = heading(ui, "Layers", "Add Layer");
    for (index, found) in graph.layers.iter().enumerate().filter(|_| open) {
        let tail = match found.mode {
            _ if index == 0 => "below all",
            LayerMode::Override => "replaces",
            LayerMode::Additive(_) => "adds",
        };
        let on = *chosen == Chosen::Layer(found.name.clone());
        if line(ui, Icon::Copy, "Layer", &found.name, tail, on).clicked() {
            machine.clone_from(&found.machine);
            *chosen = Chosen::Layer(found.name.clone());
        }
    }
    if button.clicked() {
        let name = graph.free_name(Part::Layer("layer"));
        let new = LayerDef {
            name: name.clone(),
            machine: machine.clone(),
            mode: LayerMode::Override,
            weight: 1.0,
            weight_param: None,
            mask: Vec::new(),
        };
        document.edit("Add Layer", |graph| {
            graph.layers.push(new);
            Ok(())
        });
        *chosen = Chosen::Layer(name);
    }
}

fn parameters(ui: &mut Ui, document: &mut Document, graph: &GraphDef, chosen: &mut Chosen) {
    let (open, button) = heading(ui, "Parameters", "Add Parameter");
    for found in graph.parameters.iter().filter(|_| open) {
        let tail = match found.kind {
            ParameterKind::Float { .. } => "number",
            ParameterKind::Bool { .. } => "switch",
            ParameterKind::Trigger => "trigger",
        };
        let on = *chosen == Chosen::Parameter(found.name.clone());
        if line(ui, Icon::Keyframe, "Parameter", &found.name, tail, on).clicked() {
            *chosen = Chosen::Parameter(found.name.clone());
        }
    }
    if button.clicked() {
        let name = graph.free_name(Part::Parameter("value"));
        let new = ParameterDef {
            name: name.clone(),
            kind: ParameterKind::Float {
                default: 0.0,
                smoothing_hz: None,
            },
        };
        document.edit("Add Parameter", |graph| {
            graph.parameters.push(new);
            Ok(())
        });
        *chosen = Chosen::Parameter(name);
    }
}

fn clips(
    ui: &mut Ui,
    document: &mut Document,
    trial: &Trial,
    graph: &GraphDef,
    chosen: &mut Chosen,
) {
    let (open, button) = heading(ui, "Clips", "Add Clip");
    for found in graph.clips.iter().filter(|_| open) {
        let length = trial.rig().and_then(|rig| rig.clip_length(&found.name));
        let tail = length.map_or_else(String::new, |length| format!("{length:.2} s"));
        let on = *chosen == Chosen::Clip(found.name.clone());
        let response = line(ui, Icon::Play, "Clip", &found.name, &tail, on);
        if response.clicked() {
            *chosen = Chosen::Clip(found.name.clone());
        }
        carry(&response, MotionDef::Clip(found.name.clone()));
    }
    // Those of the figure's own file that the graph does not have yet.
    let own = trial.model().and_then(|model| model.rig.as_ref());
    let own = own.map_or_else(Vec::new, |rig| rig.clip_names());
    let used = |name: &String| {
        let mut clips = graph.clips.iter().filter(|clip| clip.file.is_none());
        clips.any(|clip| clip.clip.as_ref().unwrap_or(&clip.name) == name)
    };
    let free: Vec<&String> = own.iter().filter(|name| !used(name)).collect();
    let mut wanted = Vec::new();
    Popup::menu(&button).accessible_name("Add Clip").show(|ui| {
        for name in &free {
            if ui.add(Button::new(name)).clicked() {
                wanted.push((*name).clone());
                ui.close();
            }
        }
        if free.len() > 1 && ui.add(Button::new("All of These")).clicked() {
            wanted.extend(free.iter().map(|name| (*name).clone()));
            ui.close();
        }
        if ui.add(Button::new("One From Another File")).clicked() {
            wanted.push("clip".to_owned());
            ui.close();
        }
    });
    if let Some(last) = wanted.last().cloned() {
        let mut name = last.clone();
        document.edit("Add Clip", |graph| {
            for wanted in &wanted {
                name = graph.free_name(Part::Clip(wanted));
                graph.clips.push(ClipDef {
                    clip: (name != *wanted).then(|| wanted.clone()),
                    name: name.clone(),
                    file: None,
                    looping: true,
                    events: Vec::new(),
                    sync_markers: Vec::new(),
                });
            }
            Ok(())
        });
        *chosen = Chosen::Clip(name);
    }
}

fn spaces(ui: &mut Ui, document: &mut Document, graph: &GraphDef, chosen: &mut Chosen) {
    let (open, button) = heading(ui, "Blend Spaces", "Add Blend Space");
    for found in graph.blend_spaces.iter().filter(|_| open) {
        let tail = found.axes.join(", ");
        let on = *chosen == Chosen::BlendSpace(found.name.clone());
        let response = line(ui, Icon::Curve, "Blend space", &found.name, &tail, on);
        if response.clicked() {
            *chosen = Chosen::BlendSpace(found.name.clone());
        }
        carry(&response, MotionDef::BlendSpace(found.name.clone()));
    }
    if button.clicked() {
        let float = first_kind(graph, |kind| matches!(kind, ParameterKind::Float { .. }));
        let Some(axis) = float else {
            document.problem = Some("add a number to the parameters first".into());
            return;
        };
        let name = graph.free_name(Part::BlendSpace("blend"));
        let new = BlendSpaceDef {
            name: name.clone(),
            axes: vec![axis],
            samples: Vec::new(),
        };
        document.edit("Add Blend Space", |graph| {
            graph.blend_spaces.push(new);
            Ok(())
        });
        *chosen = Chosen::BlendSpace(name);
    }
}

fn carry(response: &Response, motion: MotionDef) {
    if response.drag_started() {
        response.dnd_set_drag_payload(Carried(motion));
    }
}
