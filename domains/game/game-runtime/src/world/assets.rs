//! The models that are in memory. Entities share them. In a world that is loaded in parts they are
//! read when somebody comes near what needs them, and freed when nothing has needed them for a while
//! and room is short.

use std::collections::BTreeMap;
use std::sync::Arc;

use animation_core::graph_def::GraphDef;
use foundation::vec::Vec3;
use game_physics::Prepared;
use live_link::level_document::{Animation, LevelDocument, ResolvedEntity, Shape};

use super::breaking::{Recipe, cook};
use super::crew::{Crew, Task};
use super::laid::Laid;
use super::models::{Model, ReadyGraph};
use super::project::{Files, LoadedLevel, clip_files, graph_on, make_graph};

/// Steps for which something stays that was asked for but is not used.
const RECENT: u64 = 120;

/// What an entity needs from files: a model, the shape that others collide with, if this one has the
/// shape of the model, the animation graph that moves it, and the pieces it breaks into.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Need {
    pub model: String,
    pub solid: Option<Vec3>,
    pub graph: Option<String>,
    pub pieces: Option<Recipe>,
}

/// What a group of entities needs. `scale` is the size of an entity in the world.
pub fn needs(group: &[ResolvedEntity], scale: impl Fn(&ResolvedEntity) -> Vec3) -> Vec<Need> {
    let mut out: Vec<Need> = Vec::new();
    for entity in group {
        let model = entity.components.model.iter().map(|model| Need {
            model: model.asset.clone(),
            solid: None,
            graph: match &model.animation {
                Some(Animation::Graph(graph)) => Some(graph.clone()),
                _ => None,
            },
            pieces: Recipe::of(&entity.components, scale(entity)),
        });
        let solid = entity.components.collider.iter();
        let solid = solid.filter_map(|collider| match &collider.shape {
            Shape::Mesh(asset) => Some(Need {
                model: asset.clone(),
                solid: Some(scale(entity)),
                ..Need::default()
            }),
            _ => None,
        });
        for need in model.chain(solid) {
            if !out.contains(&need) {
                out.push(need);
            }
        }
    }
    out
}

#[derive(Debug)]
enum State {
    Loading(Task<Result<Model, String>>),
    Ready(Arc<Model>),
    Failed(String),
}

#[derive(Debug)]
struct Slot {
    state: State,
    /// Entities that have it.
    users: u32,
    bytes: usize,
    /// When somebody last asked for it.
    asked: u64,
    /// Never freed.
    stays: bool,
}

/// By model and the bits of the scale.
type Size = (String, [u32; 3]);

#[derive(Debug)]
enum Solid {
    Building(Task<Result<Prepared, String>>),
    /// With when somebody last asked for it. It is only kept, so that bodies find it.
    Ready(
        #[expect(dead_code, reason = "it is dropped, not read")] Prepared,
        u64,
    ),
    Failed(String),
}

#[derive(Debug)]
enum Graph {
    Building(Task<Result<ReadyGraph, String>>),
    /// With when somebody last asked for it, unless it stays.
    Ready(ReadyGraph, Option<u64>),
    Failed(String),
}

#[derive(Debug)]
pub struct Assets {
    files: Arc<Files>,
    document: Arc<LevelDocument>,
    laid: Arc<Laid>,
    crew: Arc<Crew>,
    models: BTreeMap<String, Slot>,
    solids: BTreeMap<Size, Solid>,
    graph_files: BTreeMap<String, Arc<GraphDef>>,
    /// By the names of the graph and the model.
    graphs: BTreeMap<(String, String), Graph>,
    /// Bytes that may be in memory before what is idle goes.
    limit: usize,
    step: u64,
    /// What is on its way.
    busy: usize,
}

impl Assets {
    /// Starts with what the level brings along, which stays.
    pub fn new(files: Arc<Files>, crew: Arc<Crew>, level: &LoadedLevel) -> Self {
        let document = level.document.clone();
        let limit = document.world.parts.map_or(usize::MAX, |parts| {
            (parts.memory as usize).saturating_mul(1024 * 1024)
        });
        let slot = |model: &Arc<Model>| Slot {
            bytes: model.bytes(),
            state: State::Ready(model.clone()),
            users: 0,
            asked: 0,
            stays: true,
        };
        let models = (level.models.iter()).map(|(name, model)| (name.clone(), slot(model)));
        let graphs = level.graphs.iter();
        let graphs = graphs.map(|(key, ready)| (key.clone(), Graph::Ready(ready.clone(), None)));
        Self {
            files,
            document,
            laid: level.laid.clone(),
            crew,
            models: models.collect(),
            solids: BTreeMap::new(),
            graph_files: level.graph_files.clone(),
            graphs: graphs.collect(),
            limit,
            step: 0,
            busy: 0,
        }
    }

    pub fn model(&self, name: &str) -> Option<&Arc<Model>> {
        match &self.models.get(name)?.state {
            State::Ready(model) => Some(model),
            _ => None,
        }
    }

    pub fn graph(&self, graph: &str, model: &str) -> Option<&ReadyGraph> {
        match self.graphs.get(&(graph.to_owned(), model.to_owned()))? {
            Graph::Ready(ready, _) => Some(ready),
            _ => None,
        }
    }

    /// All models that are there, in the order of their names.
    pub fn models(&self) -> impl Iterator<Item = (&str, &Arc<Model>)> + Clone {
        self.models
            .iter()
            .filter_map(|(name, slot)| match &slot.state {
                State::Ready(model) => Some((name.as_str(), model)),
                _ => None,
            })
    }

    /// Reads what is still to come from other files.
    pub fn set_files(&mut self, files: Arc<Files>) {
        self.files = files;
    }

    /// Whether something is there. If not, it is read, unless too much is on its way already. The
    /// first to ask are the first to get theirs.
    pub fn ready(&mut self, need: &Need) -> Result<bool, String> {
        let mut ready = self.model_ready(need)?;
        if let Some(graph) = need.graph.as_ref().filter(|_| ready) {
            ready = self.graph_ready(graph, &need.model)?;
        }
        if let Some(recipe) = need.pieces.as_ref().filter(|_| ready) {
            ready = self.pieces_ready(recipe, &need.model)?;
        }
        Ok(ready)
    }

    /// Whether the pieces are ready of a model that is there.
    fn pieces_ready(&mut self, recipe: &Recipe, model: &str) -> Result<bool, String> {
        let name = recipe.name(model);
        let pieces = Need {
            model: name.clone(),
            ..Need::default()
        };
        if self.models.contains_key(&name) {
            return self.model_ready(&pieces).map_err(|error| {
                // Players know the model, not what its pieces are called.
                error.replace(&name, model)
            });
        }
        if let Some(whole) = self.model(model).cloned()
            && self.busy < 2 * self.crew.size()
        {
            let (files, document) = (self.files.clone(), self.document.clone());
            let recipe = recipe.clone();
            let task = self.crew.run(move || {
                let picture = recipe.breakable.inside.as_ref();
                let picture = picture.map(|name| files.bytes(&document, name));
                cook(&whole, &recipe, picture.transpose()?)
            });
            self.load(name, task);
        }
        Ok(false)
    }

    /// Whether a graph is ready for a model that is there.
    fn graph_ready(&mut self, graph: &str, model: &str) -> Result<bool, String> {
        let key = (graph.to_owned(), model.to_owned());
        let named = |error: &str| format!("{}: {error}", graph_on(graph, model));
        match self.graphs.get_mut(&key) {
            Some(Graph::Ready(_, asked)) => {
                *asked = asked.map(|_| self.step);
                return Ok(true);
            }
            Some(Graph::Building(_)) => return Ok(false),
            Some(Graph::Failed(error)) => return Err(named(error)),
            None => {}
        }
        let def = self.graph_files.get(graph).cloned();
        let def = def.ok_or_else(|| named("the level has no such graph"))?;
        let files = clip_files(&self.document, graph, &def).map_err(|e| named(&e))?;
        // The files with its clips are models too, which others may need as well.
        let mut all = true;
        for name in files.values() {
            all &= self.model_ready(&Need {
                model: name.clone(),
                ..Need::default()
            })?;
        }
        let Some(on) = self.model(model).cloned().filter(|_| all) else {
            return Ok(false);
        };
        if self.busy < 2 * self.crew.size() {
            let others = files.into_iter();
            let others = others.filter_map(|(file, name)| Some((file, self.model(&name)?.clone())));
            let others: BTreeMap<String, Arc<Model>> = others.collect();
            let make = move || make_graph(&on, &def, |file| others.get(file).cloned());
            self.graphs
                .insert(key, Graph::Building(self.crew.run(make)));
            self.busy += 1;
        }
        Ok(false)
    }

    fn model_ready(&mut self, need: &Need) -> Result<bool, String> {
        let busy = self.busy >= 2 * self.crew.size();
        let named = |error: &String| format!("model `{}`: {error}", need.model);
        let Some(slot) = self.models.get_mut(&need.model) else {
            if !busy {
                self.read(&need.model);
            }
            return Ok(false);
        };
        slot.asked = self.step;
        let model = match &slot.state {
            State::Loading(_) => return Ok(false),
            State::Failed(error) => return Err(named(error)),
            State::Ready(model) => model,
        };
        let Some(scale) = need.solid else {
            return Ok(true);
        };
        let size = (need.model.clone(), scale.to_array().map(f32::to_bits));
        match self.solids.get_mut(&size) {
            Some(Solid::Ready(_, asked)) => {
                *asked = self.step;
                Ok(true)
            }
            Some(Solid::Building(_)) => Ok(false),
            Some(Solid::Failed(error)) => Err(named(error)),
            None => {
                if !busy {
                    let solid = model.solid.clone();
                    let prepare = move || solid.prepare(scale).map_err(|e| e.to_string());
                    let task = self.crew.run(prepare);
                    self.solids.insert(size, Solid::Building(task));
                    self.busy += 1;
                }
                Ok(false)
            }
        }
    }

    /// Like [`Self::ready`], but waits for it.
    pub fn fetch(&mut self, need: &Need) -> Result<(), String> {
        while !self.ready(need)? {
            self.wait();
        }
        Ok(())
    }

    fn read(&mut self, name: &str) {
        let (files, document) = (self.files.clone(), self.document.clone());
        let (laid, wanted) = (self.laid.clone(), name.to_owned());
        let task = (self.crew).run(move || laid.model(&files, &document, &wanted));
        self.load(name.to_owned(), task);
    }

    fn load(&mut self, name: String, task: Task<Result<Model, String>>) {
        let slot = Slot {
            state: State::Loading(task),
            users: 0,
            bytes: 0,
            asked: self.step,
            stays: false,
        };
        self.models.insert(name, slot);
        self.busy += 1;
    }

    /// Takes in what the crew has finished.
    pub fn collect(&mut self) {
        if self.busy == 0 {
            return;
        }
        for slot in self.models.values_mut() {
            if let State::Loading(task) = &slot.state
                && let Some(result) = task.poll()
            {
                slot.arrive(result.and_then(|result| result));
                self.busy -= 1;
            }
        }
        for solid in self.solids.values_mut() {
            if let Solid::Building(task) = solid
                && let Some(result) = task.poll()
            {
                solid.arrive(result.and_then(|result| result), self.step);
                self.busy -= 1;
            }
        }
        for graph in self.graphs.values_mut() {
            if let Graph::Building(task) = graph
                && let Some(result) = task.poll()
            {
                graph.arrive(result.and_then(|result| result), self.step);
                self.busy -= 1;
            }
        }
    }

    /// Waits until everything has arrived that is on its way.
    pub fn wait(&mut self) {
        for slot in self.models.values_mut() {
            let nothing = State::Failed(String::new());
            match std::mem::replace(&mut slot.state, nothing) {
                State::Loading(task) => slot.arrive(task.wait().and_then(|result| result)),
                other => slot.state = other,
            }
        }
        for solid in self.solids.values_mut() {
            let nothing = Solid::Failed(String::new());
            match std::mem::replace(solid, nothing) {
                Solid::Building(task) => {
                    solid.arrive(task.wait().and_then(|result| result), self.step);
                }
                other => *solid = other,
            }
        }
        for graph in self.graphs.values_mut() {
            let nothing = Graph::Failed(String::new());
            match std::mem::replace(graph, nothing) {
                Graph::Building(task) => {
                    graph.arrive(task.wait().and_then(|result| result), self.step);
                }
                other => *graph = other,
            }
        }
        self.busy = 0;
    }

    /// Keeps a model for as long as the level runs.
    pub fn stay(&mut self, name: &str) {
        if let Some(slot) = self.models.get_mut(name) {
            slot.stays = true;
        }
    }

    pub fn hold(&mut self, name: &str) {
        if let Some(slot) = self.models.get_mut(name) {
            slot.users += 1;
        }
    }

    pub fn release(&mut self, name: &str) {
        if let Some(slot) = self.models.get_mut(name) {
            slot.users = slot.users.saturating_sub(1);
            slot.asked = self.step;
        }
    }

    pub fn bytes(&self) -> usize {
        self.models.values().map(|slot| slot.bytes).sum()
    }

    /// A step is over. Frees what nobody uses if there is too much, the longest unused first.
    pub fn end_step(&mut self) {
        self.step += 1;
        let step = self.step;
        // A body keeps its shape itself.
        self.solids.retain(|_, solid| match solid {
            Solid::Ready(_, asked) => *asked + RECENT > step,
            _ => true,
        });
        // The same is true for what moves by a graph.
        self.graphs.retain(|_, graph| match graph {
            Graph::Ready(_, Some(asked)) => *asked + RECENT > step,
            _ => true,
        });
        let mut bytes = self.bytes();
        while bytes > self.limit {
            let idle = self.models.iter().filter(|(_, slot)| {
                let ready = matches!(slot.state, State::Ready(_));
                ready && !slot.stays && slot.users == 0 && slot.asked + RECENT <= step
            });
            let oldest = idle.min_by_key(|(_, slot)| slot.asked);
            let Some(name) = oldest.map(|(name, _)| name.clone()) else {
                break;
            };
            bytes -= self.models.remove(&name).map_or(0, |slot| slot.bytes);
        }
    }
}

impl Slot {
    fn arrive(&mut self, result: Result<Model, String>) {
        self.state = match result {
            Ok(model) => {
                self.bytes = model.bytes();
                State::Ready(Arc::new(model))
            }
            Err(error) => State::Failed(error),
        };
    }
}

impl Solid {
    fn arrive(&mut self, result: Result<Prepared, String>, step: u64) {
        *self = match result {
            Ok(prepared) => Self::Ready(prepared, step),
            Err(error) => Self::Failed(error),
        };
    }
}

impl Graph {
    fn arrive(&mut self, result: Result<ReadyGraph, String>, step: u64) {
        *self = match result {
            Ok(ready) => Self::Ready(ready, Some(step)),
            Err(error) => Self::Failed(error),
        };
    }
}
