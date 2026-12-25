//! The editor for animation graphs, as a panel of Studio.
//!
//! States and transitions are drawn on a canvas, everything else is in lists
//! beside it. A figure follows the graph while it is made, so that every change
//! shows at once. All changes are steps that can be undone, and nothing is
//! written before someone saves.

use std::collections::BTreeSet;
use std::path::Path;

use animation_core::graph_def::{
    ClipDef, CompareOp, ConditionDef, GraphDef, LayerDef, LayerMode, MachineDef, MotionDef,
    ParameterKind, TransitionDef,
};
use animation_core::graph_edit::Part;
use game_script::GraphValue;
use live_link::level_document::AssetKind;
use studio_ui::controls::button::{Button, checkbox_with};
use studio_ui::controls::number::NumberSpec;
use studio_ui::controls::property::{AssetSpec, PropertyGrid};
use studio_ui::egui::WidgetInfo;
use studio_ui::{
    Align2, CentralPanel, Color32, Command, CommandSet, Frame, Icon, Key, Margin, Palette, Panel,
    PointerButton, Pos2, Rect, RichText, Sense, Shortcut, TextureId, Ui, accesskit, pos2, theme,
    vec2,
};

mod canvas;
mod document;
mod figure;
mod inspector;
mod outline;
mod stage;
mod words;

pub use figure::Trial;
pub use stage::FigureStage;

use canvas::Canvas;
use document::Document;
use figure::{EVENT, Library, Now};
use inspector::Work;
use outline::Carried;

/// The ending of graph files.
pub const ENDING: &str = "bsanim";

/// What the properties show.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Chosen {
    #[default]
    Graph,
    States(BTreeSet<String>),
    /// By its place in the machine.
    Transition(usize),
    Parameter(String),
    Clip(String),
    BlendSpace(String),
    Machine(String),
    Layer(String),
}

impl Chosen {
    fn of_states(states: BTreeSet<String>) -> Self {
        if states.is_empty() {
            Self::Graph
        } else {
            Self::States(states)
        }
    }

    fn states(&self) -> Option<&BTreeSet<String>> {
        match self {
            Self::States(states) => Some(states),
            _ => None,
        }
    }

    fn has_state(&self, name: &str) -> bool {
        self.states().is_some_and(|states| states.contains(name))
    }

    /// Choose a state, or with `toggles` add it to the others or take it away.
    fn click(&mut self, name: &str, toggles: bool) {
        let mut states = self
            .states()
            .filter(|_| toggles)
            .cloned()
            .unwrap_or_default();
        if !states.remove(name) {
            states.insert(name.to_owned());
        }
        *self = Self::of_states(states);
    }

    fn part<'a>(&'a self, machine: &'a str) -> Option<Part<'a>> {
        Some(match self {
            Self::Graph | Self::Transition(_) => return None,
            Self::States(states) => Part::State {
                machine,
                name: states.first()?,
            },
            Self::Parameter(name) => Part::Parameter(name),
            Self::Clip(name) => Part::Clip(name),
            Self::BlendSpace(name) => Part::BlendSpace(name),
            Self::Machine(name) => Part::Machine(name),
            Self::Layer(name) => Part::Layer(name),
        })
    }

    fn renamed(&mut self, part: Part<'_>, to: &str) {
        let to = to.to_owned();
        *self = match part {
            Part::Parameter(_) => Self::Parameter(to),
            Part::Clip(_) => Self::Clip(to),
            Part::BlendSpace(_) => Self::BlendSpace(to),
            Part::Machine(_) => Self::Machine(to),
            Part::State { .. } => Self::States([to].into()),
            Part::Layer(_) => Self::Layer(to),
        };
    }
}

/// The first parameter of a kind.
fn first_kind(graph: &GraphDef, wanted: impl Fn(ParameterKind) -> bool) -> Option<String> {
    let mut all = graph.parameters.iter().filter(|p| wanted(p.kind));
    all.next().map(|parameter| parameter.name.clone())
}

/// The values of a parameter that make a difference, with some room.
fn range(graph: &GraphDef, parameter: &str) -> [f64; 2] {
    let mut values = vec![0.0];
    for space in &graph.blend_spaces {
        for (axis, name) in space.axes.iter().enumerate() {
            if name == parameter {
                values.extend(space.samples.iter().filter_map(|s| s.at.get(axis)));
            }
        }
    }
    let tests = graph.machines.iter().flat_map(|m| &m.transitions);
    for test in tests.flat_map(|t| &t.when) {
        let compares = !matches!(
            test.op,
            CompareOp::IsTrue | CompareOp::IsFalse | CompareOp::Triggered
        );
        if test.param == parameter && compares {
            values.push(test.value * 1.5);
        }
    }
    for found in graph.parameters.iter().filter(|p| p.name == parameter) {
        if let ParameterKind::Float { default, .. } = found.kind {
            values.push(default);
        }
    }
    let low = values.iter().copied().fold(f64::INFINITY, f64::min);
    let high = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    if high - low < 1e-6 {
        return [low.min(0.0), low.max(0.0) + 1.0];
    }
    [low, high]
}

/// A graph for a figure with these clips. It begins with the first.
pub fn beginning(clips: &[String]) -> Option<GraphDef> {
    let first = clips.first()?;
    let state = animation_core::graph_def::StateDef {
        name: first.clone(),
        motion: MotionDef::Clip(first.clone()),
        speed: 1.0,
        speed_param: None,
        at: Some([0.0, 0.0]),
    };
    Some(GraphDef {
        clips: (clips.iter())
            .map(|name| ClipDef {
                name: name.clone(),
                file: None,
                clip: None,
                looping: true,
                events: Vec::new(),
                sync_markers: Vec::new(),
            })
            .collect(),
        machines: vec![MachineDef {
            name: "body".to_owned(),
            entry: first.clone(),
            states: vec![state],
            transitions: Vec::new(),
        }],
        layers: vec![LayerDef {
            name: "base".to_owned(),
            machine: "body".to_owned(),
            mode: LayerMode::Override,
            weight: 1.0,
            weight_param: None,
            mask: Vec::new(),
        }],
        ..GraphDef::default()
    })
}

/// Writes a new graph for a figure. An existing file is not replaced.
pub fn create(root: &Path, path: &str, clips: &[String]) -> Result<(), String> {
    let file = root.join(path);
    if file.symlink_metadata().is_ok() {
        return Err(format!("`{path}` is already there"));
    }
    let graph = beginning(clips).ok_or("the model has no clips")?;
    let text = graph.to_json().map_err(|e| document::words(&e))?;
    document::write(&file, &text)
}

/// Seconds between looks at whether another program changed the file.
const LOOK: f64 = 1.0;

/// A graph that is open.
pub struct GraphScreen {
    document: Document,
    library: Library,
    trial: Trial,
    /// The machine on the canvas.
    machine: String,
    chosen: Chosen,
    canvas: Canvas,
    commands: CommandSet,
    /// Size of the picture of the figure.
    pixels: [u32; 2],
    looked: f64,
    /// Another program changed the file, and nobody said yet what to do.
    changed: bool,
}

impl GraphScreen {
    /// `path` starts at the project folder `root`.
    pub fn open(root: &Path, path: &str) -> Result<Self, String> {
        let document = Document::open(root, path)?;
        let graph = document.graph();
        let first = graph.layers.first().map(|layer| layer.machine.clone());
        let new = |id, title: &str| Command::new(id, "Graph", title);
        Ok(Self {
            machine: first.unwrap_or_default(),
            document,
            library: Library::new(root),
            trial: Trial::default(),
            chosen: Chosen::Graph,
            canvas: Canvas::default(),
            commands: CommandSet::new([
                new("add_state", "Add State").icon(Icon::Plus),
                new("select_all", "Select All").shortcut(Shortcut::ctrl(Key::A)),
                new("arrange", "Arrange States").icon(Icon::Grid),
                new("frame", "Show Everything").shortcut(Shortcut::plain(Key::F)),
                new("start_here", "Begin Here").icon(Icon::Flag),
                new("from_any", "Come Here From Any State"),
                new("duplicate", "Duplicate")
                    .icon(Icon::Copy)
                    .shortcut(Shortcut::ctrl(Key::D)),
                new("turn_around", "Turn Around"),
                new("delete", "Delete")
                    .icon(Icon::Trash)
                    .shortcut(Shortcut::plain(Key::Delete)),
            ]),
            pixels: [1, 1],
            looked: 0.0,
            changed: false,
        })
    }

    pub fn path(&self) -> &str {
        self.document.path()
    }

    pub fn graph(&self) -> &GraphDef {
        self.document.graph()
    }

    pub fn chosen(&self) -> &Chosen {
        &self.chosen
    }

    pub fn trial(&self) -> &Trial {
        &self.trial
    }

    /// The model that tries the graph, by its path in the project.
    pub fn try_on(&mut self, figure: Option<String>) {
        self.trial.choose(figure);
    }

    /// Size in pixels that the picture of the figure should have.
    pub fn pixels(&self) -> [u32; 2] {
        self.pixels
    }

    pub fn is_dirty(&self) -> bool {
        self.document.is_dirty()
    }

    pub fn undo_label(&self) -> Option<&str> {
        self.document.undo_label()
    }

    pub fn redo_label(&self) -> Option<&str> {
        self.document.redo_label()
    }

    /// Writes the graph, in place of what is in the file now.
    pub fn save(&mut self) -> Result<(), String> {
        self.document.save()?;
        self.changed = false;
        Ok(())
    }

    /// Files may have changed while another program had the keyboard.
    pub fn refresh(&mut self) {
        self.library.refresh();
        self.looked = 0.0;
    }

    /// The keyboard is on the canvas or on something in it, so that letters
    /// are commands.
    pub fn takes(&self, command: &str) -> bool {
        self.commands.get(command).is_some() || matches!(command, "undo" | "redo" | "save")
    }

    /// Does what a command says. Those of other screens are ignored.
    pub fn command(&mut self, id: &str) {
        let machine = self.machine.clone();
        match id {
            "undo" => self.document.undo(),
            "redo" => self.document.redo(),
            "frame" => self.canvas.show_all(),
            "arrange" => {
                self.document.edit("Arrange", |graph| {
                    if let Some(machine) = graph.machine_mut(&machine) {
                        let places = canvas::arranged(machine);
                        for (state, at) in machine.states.iter_mut().zip(places) {
                            state.at = canvas::to_file(at);
                        }
                    }
                    Ok(())
                });
                self.canvas.show_all();
            }
            "select_all" => {
                let found = self.document.graph().machine(&machine);
                let states = found.into_iter().flat_map(|m| &m.states);
                let all = states.map(|state| state.name.clone()).collect();
                self.chosen = Chosen::of_states(all);
            }
            "add_state" => match outline::first_motion(self.document.graph()) {
                Some(motion) => {
                    let at = self.canvas.place;
                    self.add_state(motion, at);
                }
                None => {
                    self.document.problem =
                        Some("add a clip first, for the state to play".to_owned());
                }
            },
            "start_here" => {
                if let Some(state) = self.one_state() {
                    self.document.edit("Begin Here", |graph| {
                        if let Some(machine) = graph.machine_mut(&machine) {
                            machine.entry = state;
                        }
                        Ok(())
                    });
                }
            }
            "from_any" => self.come_from_any(),
            "turn_around" => {
                if let Chosen::Transition(index) = self.chosen {
                    self.document.edit("Turn Around", |graph| {
                        let machine = graph.machine_mut(&machine);
                        let found = machine.and_then(|m| m.transitions.get_mut(index));
                        if let Some(found) = found
                            && let Some(from) = &mut found.from
                        {
                            std::mem::swap(from, &mut found.to);
                        }
                        Ok(())
                    });
                }
            }
            "duplicate" => self.duplicate(),
            "delete" => self.delete(),
            _ => {}
        }
    }

    /// A transition to the chosen state from all others. It cannot wait for a
    /// clip, so it needs something to test.
    fn come_from_any(&mut self) {
        let (Some(state), name) = (self.one_state(), self.machine.clone()) else {
            return;
        };
        let parameters = &self.document.graph().parameters;
        let switches = |kind| !matches!(kind, ParameterKind::Float { .. });
        let found = parameters.iter().find(|p| switches(p.kind));
        let Some(found) = found.or(parameters.first()) else {
            let why = "add a parameter first, for the transition to test";
            self.document.problem = Some(why.to_owned());
            return;
        };
        let mut new = TransitionDef::new(None, &state);
        new.when = vec![ConditionDef {
            param: found.name.clone(),
            op: words::tests(found.kind)[0].0,
            value: 0.0,
        }];
        let mut index = 0;
        self.document.edit("Add Transition", |graph| {
            if let Some(machine) = graph.machine_mut(&name) {
                index = machine.transitions.len();
                machine.transitions.push(new);
            }
            Ok(())
        });
        self.chosen = Chosen::Transition(index);
    }

    fn one_state(&self) -> Option<String> {
        self.chosen.states()?.first().cloned()
    }

    fn add_state(&mut self, motion: MotionDef, at: Pos2) {
        let Self {
            document,
            machine,
            chosen,
            ..
        } = self;
        canvas::add_state(document, machine, motion, at, chosen);
    }

    fn duplicate(&mut self) {
        let (Some(states), name) = (self.chosen.states().cloned(), self.machine.clone()) else {
            return;
        };
        let mut copies = BTreeSet::new();
        self.document.edit("Duplicate", |graph| {
            if let Some(machine) = graph.machine_mut(&name) {
                canvas::settle(machine);
            }
            for state in &states {
                let like = Part::State {
                    machine: &name,
                    name: state,
                };
                let free = graph.free_name(like);
                let Some(machine) = graph.machine_mut(&name) else {
                    continue;
                };
                let old = machine.states.iter().find(|s| s.name == *state);
                if let Some(mut copy) = old.cloned() {
                    copy.name.clone_from(&free);
                    copy.at = copy.at.map(|[x, y]| [x + 32.0, y + 64.0]);
                    machine.states.push(copy);
                    copies.insert(free);
                }
            }
            Ok(())
        });
        self.chosen = Chosen::of_states(copies);
    }

    fn delete(&mut self) {
        let machine = self.machine.clone();
        let done = match &self.chosen {
            Chosen::Graph => false,
            Chosen::Transition(index) => {
                let index = *index;
                self.document.edit("Delete Transition", |graph| {
                    if let Some(machine) = graph.machine_mut(&machine)
                        && index < machine.transitions.len()
                    {
                        machine.transitions.remove(index);
                    }
                    Ok(())
                })
            }
            Chosen::States(states) => self.document.edit("Delete", |graph| {
                states.iter().try_for_each(|name| {
                    graph.remove(Part::State {
                        machine: &machine,
                        name,
                    })
                })
            }),
            other => {
                let Some(part) = other.part(&machine) else {
                    return;
                };
                self.document.edit("Delete", |graph| graph.remove(part))
            }
        };
        if done {
            self.chosen = Chosen::Graph;
        }
    }

    /// What was chosen may be gone after a step was undone.
    fn check(&mut self) {
        let graph = self.document.graph();
        if graph.machine(&self.machine).is_none() {
            let first = graph.machines.first();
            self.machine = first.map(|m| m.name.clone()).unwrap_or_default();
        }
        if let Chosen::Machine(name) = &self.chosen
            && graph.machine(name).is_some()
        {
            // Opened from the canvas, or renamed.
            self.machine.clone_from(name);
        }
        let machine = graph.machine(&self.machine);
        let there = match &self.chosen {
            Chosen::Transition(at) => machine.is_some_and(|m| *at < m.transitions.len()),
            Chosen::States(states) => states.iter().all(|name| {
                let mut all = machine.into_iter().flat_map(|m| &m.states);
                all.any(|state| state.name == *name)
            }),
            other => other.part(&self.machine).is_none_or(|part| graph.has(part)),
        };
        if !there {
            self.chosen = Chosen::Graph;
        }
    }

    /// Show the editor in all the space of `ui`. `models` are the paths of the
    /// models in the project, and `picture` comes from a [`FigureStage`].
    pub fn show(&mut self, ui: &mut Ui, models: &[String], picture: Option<TextureId>) {
        self.check();
        let ctx = ui.ctx().clone();
        let (time, passed) = ctx.input(|input| (input.time, f64::from(input.stable_dt)));
        if time - self.looked > LOOK {
            self.looked = time;
            self.changed = self.document.changed_outside();
        }
        let now = Now {
            path: self.document.path(),
            revision: self.document.revision(),
        };
        let graph = self.document.graph();
        self.trial.update(&ctx, &mut self.library, graph, now);
        self.trial.advance(&ctx, passed);

        let p = Palette::of(ui);
        let side = || Frame::new().fill(p.panel).inner_margin(Margin::same(4));
        Panel::left("graph parts")
            .frame(side())
            .default_size(236.0)
            .size_range(180.0..=420.0)
            .show(ui, |ui| {
                self.figure(ui, models, picture);
                ui.add_space(theme::space::S);
                let Self {
                    document,
                    trial,
                    machine,
                    chosen,
                    ..
                } = self;
                outline::show(ui, document, trial, machine, chosen);
            });
        Panel::right("graph inspector")
            .frame(side())
            .default_size(270.0)
            .size_range(220.0..=560.0)
            .show(ui, |ui| {
                let mut work = Work {
                    document: &mut self.document,
                    chosen: &mut self.chosen,
                    trial: &mut self.trial,
                    machine: &self.machine,
                    models,
                };
                inspector::show(ui, &mut work);
            });
        self.check();
        let mut picked = None;
        CentralPanel::default()
            .frame(Frame::new().fill(p.field))
            .show(ui, |ui| {
                self.banner(ui);
                let area = ui.available_rect_before_wrap();
                let shown = canvas::Shown {
                    document: &mut self.document,
                    machine: &self.machine,
                    chosen: &mut self.chosen,
                    commands: &mut self.commands,
                    moves: self.trial.animation(),
                };
                picked = self.canvas.show(ui, shown);
                self.dropped(ui, area);
            });
        if let Some(id) = picked {
            self.command(id);
        }
    }

    /// Clips and blend spaces from the list become states.
    fn dropped(&mut self, ui: &Ui, area: Rect) {
        let carried = studio_ui::egui::DragAndDrop::has_payload_of_type::<Carried>(ui.ctx());
        let at = ui.input(|input| input.pointer.latest_pos());
        let Some(at) = at.filter(|at| carried && area.contains(*at)) else {
            return;
        };
        if ui.input(|input| input.pointer.any_released()) {
            let carried = studio_ui::egui::DragAndDrop::take_payload::<Carried>(ui.ctx());
            if let Some(carried) = carried {
                let at = self.canvas.to_canvas(area, at);
                self.add_state(carried.0.clone(), at);
            }
        } else {
            let line = studio_ui::Stroke::new(1.5, Palette::of(ui).accent);
            let ghost = Rect::from_center_size(at, canvas::STATE * self.canvas.zoom());
            let inside = studio_ui::egui::StrokeKind::Inside;
            ui.painter().rect_stroke(ghost, 4.0, line, inside);
        }
    }

    /// What is wrong, over the canvas.
    fn banner(&mut self, ui: &mut Ui) {
        let p = Palette::of(ui);
        let bar = Frame::new()
            .fill(p.bar)
            .inner_margin(Margin::symmetric(8, 4));
        if self.changed {
            bar.show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Another program changed the file.").color(p.warning));
                    if ui.add(Button::new("Read Again")).clicked() {
                        self.document.problem = self.document.reload().err();
                        self.changed = false;
                    }
                    if ui.add(Button::new("Keep Mine")).clicked() {
                        self.document.problem = self.document.save().err();
                        self.changed = false;
                    }
                });
            });
        }
        let text = match &self.trial.problem {
            Some(problem) => Some((problem.as_str(), p.error)),
            None if self.trial.waiting() => Some(("Reading files…", p.text_weak)),
            None if self.trial.figure().is_none() => {
                let hint = "Choose a figure on the left to try the graph.";
                Some((hint, p.text_weak))
            }
            None => None,
        };
        if let Some((text, color)) = text {
            bar.show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new(text).color(color));
            });
        }
    }

    /// The figure that tries the graph, and the values it is given.
    fn figure(&mut self, ui: &mut Ui, models: &[String], picture: Option<TextureId>) {
        let available: Vec<&str> = models.iter().map(String::as_str).collect();
        let mut figure = [self.trial.figure().map(str::to_owned)];
        PropertyGrid::new("Try it").show(ui, |rows| {
            let spec = AssetSpec {
                kind: AssetKind::Model.as_str(),
                icon: Icon::Mesh,
                available: &available,
            };
            if rows.asset("Figure", &mut figure, spec).value_changed() {
                let [figure] = figure;
                self.trial.choose(figure);
            }
        });
        let size = vec2(
            ui.available_width(),
            (ui.available_width() * 0.85).min(300.0),
        );
        let (area, response) = ui.allocate_exact_size(size, Sense::click_and_drag());
        response.widget_info(|| WidgetInfo::labeled(accesskit::Role::Canvas, true, "Figure"));
        let scale = ui.pixels_per_point();
        self.pixels = [area.width(), area.height()].map(|side| (side * scale).round() as u32);
        let by = response.drag_delta();
        let by = [f64::from(by.x), f64::from(by.y)];
        let points = [f64::from(area.width()), f64::from(area.height())];
        let trial = &mut self.trial;
        if response.dragged_by(PointerButton::Middle) {
            trial.camera.pan(by, points);
            trial.changes += 1;
        } else if response.dragged() {
            trial.camera.orbit(by);
            trial.changes += 1;
        }
        if response.double_clicked() {
            trial.look_at_figure();
        }
        if response.contains_pointer() {
            let steps = ui.input_mut(|input| {
                let scroll = std::mem::take(&mut input.smooth_scroll_delta).y;
                f64::from(scroll) / 50.0
            });
            if steps != 0.0 {
                let middle = points.map(|side| side / 2.0);
                trial.camera.zoom(steps, middle, points);
                trial.changes += 1;
            }
        }
        let p = Palette::of(ui);
        let painter = ui.painter().with_clip_rect(area);
        painter.rect_filled(area, 3.0, p.window);
        if let Some(picture) = picture.filter(|_| trial.model().is_some()) {
            let whole = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
            painter.image(picture, area, whole, Color32::WHITE);
        }
        for (line, (name, since)) in trial.events.iter().rev().enumerate() {
            let fade = (1.0 - since / EVENT) as f32;
            let at = area.left_bottom() + vec2(8.0, -6.0 - 16.0 * line as f32);
            let color = p.success.gamma_multiply(fade);
            painter.text(at, Align2::LEFT_BOTTOM, name, theme::body_medium(), color);
        }
        ui.horizontal(|ui| {
            let (icon, name) = if trial.paused {
                (Icon::Play, "Go On")
            } else {
                (Icon::Pause, "Pause Figure")
            };
            if ui.add(Button::icon_only(icon, name)).clicked() {
                trial.paused ^= true;
            }
            if ui
                .add(Button::icon_only(Icon::SkipBack, "Start Over"))
                .clicked()
            {
                trial.restart();
            }
        });
        self.values(ui);
    }

    fn values(&mut self, ui: &mut Ui) {
        let graph = self.document.graph();
        let trial = &mut self.trial;
        PropertyGrid::new("Values").show(ui, |rows| {
            for parameter in &graph.parameters {
                let name = parameter.name.as_str();
                match trial.value(name, parameter.kind) {
                    GraphValue::Number(value) => {
                        let [low, high] = range(graph, name);
                        let spec = NumberSpec::default()
                            .range(low.min(value), high.max(value))
                            .speed((high - low) / 200.0)
                            .decimals(0, 2);
                        let mut values = [value];
                        if rows.slider(name, &mut values, spec, None).value_changed() {
                            trial.set(name, GraphValue::Number(values[0]));
                        }
                    }
                    GraphValue::Switch(value) => {
                        rows.row(name, None, |ui, _, _| {
                            let mut values = [value];
                            let done = checkbox_with(ui, name, &mut values, false);
                            if done.edit.value_changed() {
                                trial.set(name, GraphValue::Switch(values[0]));
                            }
                        });
                    }
                    GraphValue::Trigger => {
                        rows.row(name, None, |ui, _, _| {
                            let text = format!("Set Off {name}");
                            if ui.add(Button::new(&text)).clicked() {
                                trial.set(name, GraphValue::Trigger);
                            }
                        });
                    }
                }
            }
        });
    }
}
