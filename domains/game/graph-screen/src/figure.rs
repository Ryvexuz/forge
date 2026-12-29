//! A figure that follows the graph while it is made.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use animation_core::graph_def::{ClipDef, GraphDef, ParameterKind};
use asset_db::catalog::resolve_uri;
use foundation::aabb::DAabb3;
use foundation::transform::Transform;
use foundation::vec::{DVec3, Vec3};
use game_runtime::world::{Air, Animation, Model, ReadyGraph, Rig, STEP, ShownPose};
use game_script::GraphValue;
use live_link::level_document::{Sky, Sun};
use preview_stage::{Figure, Scene, View};
use studio_ui::Context;
use viewport_tools::Camera;

/// Models of the project.
pub type Library = studio_ui::loading::Library<Model>;

pub fn read(root: &Path, path: &str) -> Result<Model, String> {
    let bytes = std::fs::read(root.join(path)).map_err(|e| e.to_string())?;
    let folder = path.rsplit_once('/').map_or("", |(folder, _)| folder);
    Model::new(bytes, |uri| {
        let part = resolve_uri(folder, uri)
            .ok_or_else(|| format!("it points outside the project: `{uri}`"))?;
        std::fs::read(root.join(&part)).map_err(|e| format!("`{part}`: {e}"))
    })
}

/// The clips of a graph and how joints are paired: what a rig depends on.
type Clips = (Vec<ClipDef>, BTreeMap<String, String>);

/// The figure, the graph on it, and what someone tries with it.
pub struct Trial {
    /// Path of the model.
    figure: Option<String>,
    model: Option<Arc<Model>>,
    /// With the clips of the graph.
    rig: Option<(Clips, Arc<Rig>)>,
    animation: Option<Animation>,
    /// The graph that was last tried, and the version of the library.
    tried: Option<(GraphDef, u64)>,
    /// Revision of the document that was last looked at, to compare less.
    looked: Option<(u64, u64)>,
    waiting: bool,
    pub problem: Option<String>,
    /// What parameters were set to by hand.
    values: BTreeMap<String, GraphValue>,
    pub paused: bool,
    /// Seconds since the last step.
    left: f64,
    /// Seconds that it goes on without anybody there.
    starts: f64,
    /// Events that just happened, with the seconds since then.
    pub events: Vec<(String, f64)>,
    pub view: View,
}

/// How long an event shows.
pub const EVENT: f64 = 1.0;
/// A slow frame should not make the figure hurry.
const LONGEST: f64 = 0.1;
/// Seconds that a change goes on even if nobody works in Studio, so that the picture shows it.
const START: f64 = 2.0;

impl Default for Trial {
    fn default() -> Self {
        Self {
            figure: None,
            model: None,
            rig: None,
            animation: None,
            tried: None,
            looked: None,
            waiting: false,
            problem: None,
            values: BTreeMap::new(),
            paused: false,
            left: 0.0,
            starts: 0.0,
            events: Vec::new(),
            view: View::default(),
        }
    }
}

impl Trial {
    pub fn figure(&self) -> Option<&str> {
        self.figure.as_deref()
    }

    pub fn choose(&mut self, figure: Option<String>) {
        if figure != self.figure {
            let mut view = View::default();
            view.changes = self.view.changes + 1;
            *self = Self {
                figure,
                values: std::mem::take(&mut self.values),
                paused: self.paused,
                view,
                ..Self::default()
            };
        }
    }

    pub fn model(&self) -> Option<&Arc<Model>> {
        self.model.as_ref()
    }

    /// The figure's own clips, and those the graph takes from other files.
    pub fn rig(&self) -> Option<&Rig> {
        match (&self.rig, &self.model) {
            (Some((_, rig)), _) => Some(rig),
            (None, Some(model)) => model.rig.as_deref(),
            _ => None,
        }
    }

    pub fn animation(&self) -> Option<&Animation> {
        self.animation.as_ref()
    }

    /// The clip that leads in the state that a machine is in, and how many seconds into it that
    /// is. In a search it is what was found.
    pub fn playing(&self, machine: &str) -> Option<(&str, f64)> {
        self.animation.as_ref()?.playing(machine)
    }

    /// The graph that the figure follows, if nothing is wrong with it.
    pub fn tried_graph(&self) -> Option<&GraphDef> {
        let (graph, _) = self.tried.as_ref()?;
        self.problem.is_none().then_some(graph)
    }

    pub fn waiting(&self) -> bool {
        self.waiting
    }

    /// Try the graph again if it, or a file, changed.
    pub fn update(&mut self, ctx: &Context, library: &mut Library, graph: &GraphDef, now: Now<'_>) {
        library.update();
        let looked = (now.revision, library.version());
        if self.looked == Some(looked) {
            return;
        }
        self.looked = Some(looked);
        let mut graph = graph.clone();
        // Where states are drawn makes no difference to the figure.
        let machines = graph.machines.iter_mut();
        for state in machines.flat_map(|machine| &mut machine.states) {
            state.at = None;
        }
        let tried = (graph, library.version());
        if self.tried.as_ref() == Some(&tried) {
            return;
        }
        let done = self.make(ctx, library, &tried.0, now.path);
        // The file may be there with the next version.
        self.waiting = matches!(done, Ok(false));
        self.problem = done.err().map(|problem| {
            // Where it is says more than what sort of error it is.
            let plain = problem.strip_prefix("invalid input: ");
            plain.map(str::to_owned).unwrap_or(problem)
        });
        self.tried = Some(tried);
        self.starts = START;
        self.view.changes += 1;
    }

    /// `false` if a file is still being read.
    fn make(
        &mut self,
        ctx: &Context,
        library: &mut Library,
        graph: &GraphDef,
        path: &str,
    ) -> Result<bool, String> {
        let Some(figure) = &self.figure else {
            return Ok(true);
        };
        let Some(model) = library.get(ctx, figure) else {
            return Ok(false);
        };
        let model = model.map_err(|e| format!("`{figure}`: {e}"))?;
        if !(self.model.as_ref()).is_some_and(|old| Arc::ptr_eq(old, &model)) {
            self.rig = None;
            self.animation = None;
            frame(&mut self.view.camera, &model);
            self.model = Some(model.clone());
        }
        let Some(own) = &model.rig else {
            return Err(format!("nothing in `{figure}` moves"));
        };
        let clips = (graph.clips.clone(), graph.joints.clone());
        if self.rig.as_ref().is_none_or(|(known, _)| *known != clips) {
            let folder = path.rsplit_once('/').map_or("", |(folder, _)| folder);
            let mut reading = false;
            // Ask for all of them before waiting for one.
            for file in graph.clips.iter().filter_map(|clip| clip.file.as_ref()) {
                let from = resolve_uri(folder, file);
                reading |= from.is_some_and(|from| library.get(ctx, &from).is_none());
            }
            if reading {
                return Ok(false);
            }
            let rig = own.with_clips_of(graph, |file| {
                let from = resolve_uri(folder, file)
                    .ok_or_else(|| format!("it points outside the project: `{file}`"))?;
                let model = library.get(ctx, &from).ok_or("it is being read")?;
                let model = model.map_err(|e| format!("`{from}`: {e}"))?;
                let rig = model.rig.clone();
                rig.ok_or_else(|| format!("nothing in `{from}` moves"))
            })?;
            self.rig = Some((clips, Arc::new(rig)));
        }
        let Some((_, rig)) = &self.rig else {
            return Ok(false);
        };
        let ready = ReadyGraph::new(rig.clone(), graph, &model.document)?;
        self.animation = Some(Animation::with_graph(&ready)?);
        for (name, value) in &self.values {
            // Of a parameter that is gone or has another kind now.
            let _ = (self.animation.as_mut()).map(|moves| moves.set(name, *value));
        }
        Ok(true)
    }

    /// Start over, with the values that were set.
    pub fn restart(&mut self) {
        self.looked = None;
        self.tried = None;
        self.events.clear();
    }

    /// What a parameter is now.
    pub fn value(&self, name: &str, kind: ParameterKind) -> GraphValue {
        let set = self.values.get(name).copied();
        match (kind, set) {
            (ParameterKind::Float { .. }, Some(value @ GraphValue::Number(_)))
            | (ParameterKind::Bool { .. }, Some(value @ GraphValue::Switch(_))) => value,
            (ParameterKind::Float { default, .. }, _) => GraphValue::Number(default),
            (ParameterKind::Bool { default }, _) => GraphValue::Switch(default),
            (ParameterKind::Trigger, _) => GraphValue::Trigger,
        }
    }

    pub fn set(&mut self, name: &str, value: GraphValue) {
        if value != GraphValue::Trigger {
            self.values.insert(name.to_owned(), value);
        }
        if let Some(moves) = &mut self.animation {
            // While the graph has a problem, the one before it goes on.
            let _ = moves.set(name, value);
        }
    }

    /// Let time pass, unless the person works in another window: then it stands still.
    pub fn advance(&mut self, ctx: &Context, seconds: f64) {
        let Some(moves) = self.animation.as_mut().filter(|_| !self.paused) else {
            return;
        };
        self.starts -= seconds.min(LONGEST);
        if self.starts <= 0.0 && !studio_ui::in_use(ctx) {
            return;
        }
        for (_, since) in &mut self.events {
            *since += seconds;
        }
        self.events.retain(|(_, since)| *since < EVENT);
        self.left += seconds.min(LONGEST);
        while self.left >= STEP {
            self.left -= STEP;
            if let Err(error) = moves.step(STEP) {
                self.problem = Some(error);
                self.paused = true;
                break;
            }
            // It stands in still air.
            let air = Air {
                gravity: Vec3::new(0.0, -9.81, 0.0),
                wind: Vec3::ZERO,
            };
            moves.swing_loose([Transform::IDENTITY; 2], air, STEP);
            for event in moves.take_events() {
                self.events.retain(|(name, _)| *name != event.name);
                self.events.push((event.name, 0.0));
            }
        }
        self.view.changes += 1;
        ctx.request_repaint();
    }

    pub fn pose(&self) -> Option<ShownPose> {
        let part = (self.left / STEP).clamp(0.0, 1.0);
        Some(self.animation.as_ref()?.shown(part as f32))
    }

    /// What there is to see, once the figure is there.
    pub fn scene(&self) -> Option<Scene<'_>> {
        Some(Scene {
            view: &self.view,
            sky: Sky::default(),
            sun: Some(Sun::default()),
            ground: None,
            figure: Some(Figure {
                model: self.model.as_ref()?,
                pose: self.pose(),
                dresses: Vec::new(),
            }),
            effects: Vec::new(),
            decals: Vec::new(),
            tracks: Vec::new(),
            materials: Vec::new(),
            seconds: 0.0,
            pictures: Vec::new(),
        })
    }

    pub fn look_at_figure(&mut self) {
        if let Some(model) = &self.model {
            frame(&mut self.view.camera, model);
            self.view.changes += 1;
        }
    }
}

/// Where the document that [`Trial::update`] looks at stands.
#[derive(Clone, Copy)]
pub struct Now<'a> {
    pub path: &'a str,
    pub revision: u64,
}

/// Show all of a figure, from its front.
fn frame(camera: &mut Camera, model: &Model) {
    let solid = model.solid.triangles();
    let corners = solid.vertices.iter();
    let bounds = corners.map(|at| DVec3::new(at.x.into(), at.y.into(), at.z.into()));
    let bounds = bounds.fold(DAabb3::EMPTY, |bounds, at| bounds.expand_point(at));
    let (centre, radius) = if bounds.is_empty() {
        (DVec3::new(0.0, 1.0, 0.0), 1.0)
    } else {
        (bounds.center(), (bounds.max - bounds.min).length() / 2.0)
    };
    camera.frame(centre, radius, [1.0, 1.0]);
}
