//! Materials made of connected nodes, which things wear in place of those of their model.
//!
//! The crate `materials` turns nodes into a few functions, and [`text`] puts them into the shaders
//! that draw models, so everything else about a surface stays as it is: light, shadows, decals, fog,
//! poses and copies. Shaders take long to compile, so another thread does that, and a thing keeps the
//! look that it had until all of its shaders are there.
use super::bounce::whole;
use super::decoded::PictureFile;
use super::loading::{Changing, ModelLoader};
use super::model::{Part, after, mirrors};
use super::models::{Look, ModelId, Shelved, Tailor, feature, pack_finish};
use super::pipelines::{Faces, GraphKey, GraphModules, ModelKey, Stage, fresh};
use super::renderer::{bind, guarded, texture};
use super::{Placed, renderer::extent};
use crate::GpuContext;
use bytemuck::cast_slice;
use materials::{As, Average, Blend, Compiled, Fault, MAX_ROWS, Sides, Wrap, literal};
use picture_blocks::Kind;
use scene::gltf::{GlbMaterial, GlbSampler, GlbWrap};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Arc, Mutex, PoisonError};
use wgpu::util::{BufferInitDescriptor, DeviceExt};

type Vec4 = [f32; 4];
/// A shader, and which line is the first of the material's.
type Source = (String, usize);

/// Names a material that [`super::SceneRenderer::add_graph`] has taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GraphId {
    slot: u32,
    turn: u32,
}

/// What a thing wears in place of the materials of its model.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Dress<'a> {
    /// On this one of them, or on all that have no dress of their own.
    pub material: Option<u32>,
    pub graph: GraphId,
    /// Parameters that are not as the material has them.
    pub values: &'a [GraphValue],
}

/// What a parameter is on one thing. Things whose values are all the same are drawn together.
#[derive(Clone, Debug, PartialEq)]
pub struct GraphValue {
    pub name: Arc<str>,
    pub numbers: Vec4,
    /// How many of them count. One is for all of a colour.
    pub count: u8,
}

impl GraphValue {
    /// Up to four numbers.
    #[must_use]
    pub fn new(name: &str, numbers: &[f32]) -> Self {
        let mut all = [0.0; 4];
        let count = numbers.len().min(4);
        all[..count].copy_from_slice(&numbers[..count]);
        Self {
            name: name.into(),
            numbers: all,
            count: count as u8,
        }
    }
}

/// How far a material has come.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GraphState {
    /// Its shaders are not there yet, so things look as they did before.
    Compiling,
    Ready,
    /// It has a mistake. What was there before stays.
    Wrong(Fault),
}

/// A picture for a material, on the graphics card. [`ModelLoader::graph_picture`] makes them.
#[derive(Clone)]
pub struct GraphPicture {
    pub(super) picture: Changing,
    /// What it has on the whole.
    mean: Vec4,
}

impl std::fmt::Debug for GraphPicture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GraphPicture").finish_non_exhaustive()
    }
}

/// The names of the maps that a material can fill with its own pictures. Their bindings are the
/// same in model.wgsl and graph_depth.wgsl. Those before them stay with the model.
const FREE: [&str; materials::MAX_PICTURES] = [
    "coat",
    "coat_rough",
    "coat_normal",
    "sheen",
    "sheen_rough",
    "through",
    "thickness",
    "grain",
    "film",
    "film_thickness",
    "leaf",
    "leaf_color",
];
/// Maps of the model that a material may ask for.
pub(super) const OWN_MAPS: usize = 7;
const ROW_STEP: usize = 16;

/// How many rows the shader has room for. An offset into the buffer is a multiple of 256 bytes.
fn rows_of(compiled: &Compiled) -> usize {
    compiled.rows.len().max(1).next_multiple_of(ROW_STEP)
}

pub(super) fn text(compiled: &Compiled, [before, after]: [&str; 2], group: u32) -> Source {
    let mut text = format!(
        "{before}\n@group({group}) @binding(0) var<uniform> values: array<vec4<f32>, {}>;\n\
         const GRAPH_REACH: f32 = {};\n",
        rows_of(compiled),
        literal(compiled.reach.max(1e-4)),
    );
    for (i, _) in compiled.pictures.iter().enumerate() {
        let map = FREE[i];
        text += &format!(
            "fn picture_{i}(uv: vec2<f32>) -> vec4<f32> {{\n    \
                 return textureSampleBias({map}_map, {map}_way, uv, sharper);\n}}\n\
             fn picture_level_{i}(uv: vec2<f32>, level: f32) -> vec4<f32> {{\n    \
                 return textureSampleLevel({map}_map, {map}_way, uv, level);\n}}\n\
             fn picture_wide_{i}(uv: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>) -> vec4<f32> {{\n    \
                 return textureSampleGrad({map}_map, {map}_way, uv, dx * exp2(sharper), dy * exp2(sharper));\n}}\n\
             fn picture_texels_{i}() -> vec2<f32> {{\n    \
                 return vec2<f32>(textureDimensions({map}_map));\n}}\n"
        );
    }
    let first = text.matches('\n').count();
    text += &compiled.text;
    text += after;
    (text, first)
}

/// Says what is wrong with a shader without asking the graphics card, and in which node.
fn check(compiled: &Compiled, (text, first): &Source) -> Result<(), Fault> {
    use wgpu::naga::valid::{Capabilities, ValidationFlags, Validator};
    let node_at = |line: usize| compiled.node_at(line.checked_sub(*first)?);
    let module = wgpu::naga::front::wgsl::parse_str(text).map_err(|error| {
        let line = error.location(text).map(|at| at.line_number as usize);
        Fault {
            node: line.and_then(node_at),
            text: error.message().to_owned(),
        }
    })?;
    let mut validator = Validator::new(ValidationFlags::all(), Capabilities::all());
    let valid = validator.validate(&module).map_err(|error| {
        let mut lines = error
            .spans()
            .map(|(span, _)| span.location(text).line_number);
        let node = lines.find_map(|line| node_at(line as usize));
        // The innermost reason is the one that says something about a node.
        let mut reason: &dyn std::error::Error = error.as_inner();
        while let Some(inner) = reason.source() {
            reason = inner;
        }
        Fault {
            node,
            text: reason.to_string(),
        }
    });
    valid.map(|_| ())
}

/// The same for a material that no renderer has, for whoever edits it. It takes some milliseconds.
pub fn check_graph(compiled: &Compiled) -> Result<(), Fault> {
    let texts = made_of(compiled);
    texts.iter().try_for_each(|text| check(compiled, text))
}

#[derive(Clone, Debug, PartialEq)]
enum Checked {
    Waiting,
    Good,
    Wrong(Fault),
}

/// Shaders for all materials with the same text.
struct Module {
    texts: [Source; 3],
    compiled: Arc<Compiled>,
    state: Checked,
}

/// One state of a material. Another one takes its place while somebody edits it.
struct Version {
    compiled: Arc<Compiled>,
    module: u32,
    pictures: Vec<(Changing, wgpu::Sampler)>,
    means: Vec<Vec4>,
    /// Another one for other pictures.
    serial: u32,
    /// Where its usual values are, in which frame.
    usual: Option<(u64, u32)>,
}

#[derive(Default)]
struct Graph {
    now: Option<Version>,
    next: Option<Version>,
    fault: Option<Fault>,
    /// Whether something was drawn with `next`, or could not be yet.
    came: bool,
    waited: bool,
}

impl Graph {
    /// The state of it that is drawn.
    fn shown(&self) -> Option<&Version> {
        self.now.as_ref()
    }
}

struct Slot {
    turn: u32,
    graph: Option<Graph>,
}

/// The pictures of a material, together with those of the model if it asks for them.
struct Group {
    serial: u32,
    own: Option<(ModelId, u32)>,
    group: wgpu::BindGroup,
    /// Frames since it was last used.
    idle: u32,
}

/// How a part of a model is drawn in a dress.
#[derive(Clone, Copy)]
pub(super) struct Worn {
    pub key: ModelKey,
    /// Which group of pictures, and where its values are.
    pub place: (u32, u32),
    /// Metres that its points can move.
    pub reach: f32,
    /// Its points move without anybody moving it.
    pub moves: bool,
    pub blended: bool,
    /// Never the same for two that cast different shadows.
    pub stamp: u64,
}

type Results = Arc<Mutex<Vec<(u32, Checked)>>>;

pub(super) struct Graphs {
    slots: Vec<Slot>,
    modules: BTreeMap<u32, Module>,
    made: u32,
    serial: u32,
    groups: Vec<Group>,
    /// The values of this frame, and which of them are where.
    rows: Vec<Vec4>,
    places: HashMap<Vec<u32>, u32>,
    /// What light meets, by material and values, and for how many frames nobody asked.
    tones: HashMap<Vec<u32>, (Average, u32)>,
    buffer: Option<(wgpu::Buffer, wgpu::BindGroup)>,
    /// Pipelines that something needs, and those that are there.
    wanted: BTreeSet<ModelKey>,
    ready: BTreeSet<ModelKey>,
    results: Results,
    tailor: Tailor,
    frame: u64,
    waits: bool,
    /// What a material has that asks for nothing of the model.
    plain: Option<Plain>,
}

struct Plain {
    finish: wgpu::Buffer,
    /// Without a bend.
    flat: wgpu::TextureView,
}

fn made_of(compiled: &Compiled) -> [Source; 3] {
    let [scene, depth, single] = super::pipelines::graph_parts().map(|parts| parts.map(fresh));
    [(&scene, 3), (&depth, 2), (&single, 2)].map(|(parts, group)| {
        let [before, after] = parts;
        text(compiled, [before, after], group)
    })
}

/// The stages that have to be there before a part is drawn in a dress.
const fn stages(key: &ModelKey) -> &'static [Stage] {
    if key.features & feature::BLENDED != 0 {
        &[Stage::Scene]
    } else {
        &[Stage::Scene, Stage::Depth, Stage::Shadow]
    }
}

/// The same without those that a picture which waits makes itself, as it knows better ones.
fn awaited(key: &ModelKey, waits: bool) -> impl Iterator<Item = Stage> {
    let all = stages(key).iter().copied();
    all.filter(move |stage| !waits || *stage != Stage::Scene)
}

fn is_made(loader: &ModelLoader, key: &ModelKey, waits: bool) -> bool {
    let pipelines = loader.pipelines();
    awaited(key, waits).all(|stage| pipelines.get(stage, *key).is_some())
}

/// The number of a module, and the shaders for colours and for depth.
type Unmade = (u32, Arc<Compiled>, [Source; 3]);

/// Work for the other thread.
struct Job {
    ctx: Arc<GpuContext>,
    loader: ModelLoader,
    modules: Vec<Unmade>,
    keys: Vec<ModelKey>,
    results: Results,
}

impl Job {
    fn run(self) {
        let Self { ctx, loader, .. } = &self;
        let say = |module, state| {
            let mut results = self.results.lock().unwrap_or_else(PoisonError::into_inner);
            results.push((module, state));
        };
        each_beside(&self.modules, |(id, compiled, texts)| {
            if let Err(fault) = texts.iter().try_for_each(|text| check(compiled, text)) {
                return say(*id, Checked::Wrong(fault));
            }
            let make = |(text, _): &Source| {
                ctx.device
                    .create_shader_module(wgpu::ShaderModuleDescriptor {
                        label: Some("graph"),
                        source: wgpu::ShaderSource::Wgsl(text.as_str().into()),
                    })
            };
            let made = guarded(ctx, || GraphModules {
                model: make(&texts[0]),
                depth: [make(&texts[1]), make(&texts[2])],
            });
            match made {
                Ok(modules) => {
                    loader.pipelines().add_graph(*id, modules);
                    say(*id, Checked::Good);
                }
                Err(error) => say(*id, wrong(&error)),
            }
        });
        each_beside(&self.keys, |key| {
            for stage in stages(key) {
                let made = guarded(ctx, || {
                    (loader.pipelines()).need(&ctx.device, loader.layouts(), *stage, *key);
                });
                if let Err(error) = made {
                    say(key.graph.module, wrong(&error));
                    break;
                }
            }
        });
    }
}
/// Does something with each of them on the threads for loading.
fn each_beside<T: Sync>(all: &[T], work: impl Fn(&T) + Sync) {
    threads::Pool::beside().each(all.len(), |at| work(&all[at]));
}

fn wrong(error: &crate::GpuError) -> Checked {
    Checked::Wrong(Fault {
        node: None,
        text: format!("the graphics card does not take it: {error}"),
    })
}

impl Version {
    /// What sets the pipelines for a part apart.
    fn key(&self, look: &Look, part: &Part, mirrored: bool) -> ModelKey {
        let of = &self.compiled;
        // Nodes say nothing about these.
        let own = feature::SPECULAR | feature::SPECULAR_COLOR;
        let mut features = feature::GRAPH | look.features & own;
        if of.own {
            features |= look.features & feature::RELIEF;
        }
        if part.geometry.tangents && features & feature::RELIEF != 0 {
            features |= feature::TANGENTS;
        }
        if part.geometry.twins {
            features |= feature::TWINS;
        }
        let clear = look.blended || look.features & feature::THROUGH != 0;
        let (cut, blended) = match of.blend {
            Blend::Solid => (false, false),
            Blend::Cut => (true, false),
            Blend::Blended => (false, true),
            Blend::Own => (look.cut, clear),
        };
        if blended {
            features |= feature::BLENDED;
        }
        if of.unlit {
            features |= feature::UNLIT;
        }
        ModelKey {
            features,
            without: 0,
            cut,
            faces: Faces {
                both: part.geometry.twins
                    || match of.sides {
                        Sides::Own => look.both_sides,
                        Sides::Front => false,
                        Sides::Both => true,
                    },
                mirrored,
            },
            graph: GraphKey {
                module: self.module,
                shapes: of.offset || cut,
            },
        }
    }
}

/// The values of a material after somebody changed some.
fn filled(of: &Compiled, values: &[GraphValue]) -> Vec<Vec4> {
    let mut rows = of.rows.clone();
    for value in values {
        let numbers = &value.numbers[..usize::from(value.count).min(4)];
        of.put(&mut rows, &value.name, numbers);
    }
    rows
}

/// What a material has a part of a model wear, if there is something for it.
pub(super) fn dress_of<'a>(dresses: &'a [Dress<'a>], material: u32) -> Option<&'a Dress<'a>> {
    let own = dresses
        .iter()
        .find(|dress| dress.material == Some(material));
    own.or_else(|| dresses.iter().find(|dress| dress.material.is_none()))
}

/// How light that goes around meets a dress.
#[derive(Clone, Copy)]
pub(super) struct Tone {
    pub of: Average,
    pub sides: Sides,
    /// It does not, because it goes through.
    pub clear: bool,
}

impl Graphs {
    pub(super) fn new() -> Self {
        Self {
            slots: Vec::new(),
            modules: BTreeMap::new(),
            // Zero stands for the materials of models.
            made: 0,
            serial: 0,
            groups: Vec::new(),
            rows: Vec::new(),
            places: HashMap::new(),
            tones: HashMap::new(),
            buffer: None,
            wanted: BTreeSet::new(),
            ready: BTreeSet::new(),
            results: Results::default(),
            tailor: Tailor::default(),
            frame: 0,
            waits: false,
            plain: None,
        }
    }

    fn get(&self, id: GraphId) -> Option<&Graph> {
        let slot = self.slots.get(id.slot as usize)?;
        slot.graph.as_ref().filter(|_| slot.turn == id.turn)
    }

    pub(super) fn holds(&self, id: GraphId) -> bool {
        self.get(id).is_some()
    }

    /// `pictures` are for those that `compiled` lists. White or flat is in place of missing ones.
    pub(super) fn add(
        &mut self,
        loader: &ModelLoader,
        compiled: Arc<Compiled>,
        pictures: &[Option<GraphPicture>],
    ) -> GraphId {
        let free = self.slots.iter().position(|s| s.graph.is_none());
        let slot = free.unwrap_or_else(|| {
            self.slots.push(Slot {
                turn: 0,
                graph: None,
            });
            self.slots.len() - 1
        });
        let next = self.version(loader, compiled, pictures);
        self.slots[slot].graph = Some(Graph {
            next: Some(next),
            ..Graph::default()
        });
        GraphId {
            slot: slot as u32,
            turn: self.slots[slot].turn,
        }
    }

    pub(super) fn replace(
        &mut self,
        loader: &ModelLoader,
        id: GraphId,
        compiled: Arc<Compiled>,
        pictures: &[Option<GraphPicture>],
    ) {
        if !self.holds(id) {
            return;
        }
        let version = self.version(loader, compiled, pictures);
        // What the last picture showed goes on showing, also if it was new there.
        if let Some(graph) = &mut self.slots[id.slot as usize].graph
            && graph.came
            && !graph.waited
            && let Some(next) = graph.next.take()
        {
            graph.now = Some(next);
        }
        let ready = {
            let graph = self.get(id);
            let now = graph.and_then(|graph| graph.now.as_ref());
            now.is_some_and(|now| {
                // Pipelines depend on nothing else, so what is there goes on being enough.
                let of = |c: &Compiled| (c.blend, c.sides, c.unlit);
                now.module == version.module && of(&now.compiled) == of(&version.compiled)
            })
        };
        if let Some(graph) = &mut self.slots[id.slot as usize].graph {
            graph.fault = None;
            (graph.came, graph.waited) = (false, false);
            if ready {
                graph.now = Some(version);
                graph.next = None;
            } else {
                graph.next = Some(version);
            }
        }
        self.sweep(loader);
    }

    pub(super) fn remove(&mut self, loader: &ModelLoader, id: GraphId) {
        if self.holds(id) {
            let slot = &mut self.slots[id.slot as usize];
            slot.graph = None;
            slot.turn += 1;
            self.sweep(loader);
        }
    }

    pub(super) fn state(&self, id: GraphId) -> Option<GraphState> {
        let graph = self.get(id)?;
        if let Some(fault) = &graph.fault {
            return Some(GraphState::Wrong(fault.clone()));
        }
        let newest = graph.next.as_ref().or(graph.now.as_ref())?;
        Some(match &self.modules.get(&newest.module)?.state {
            Checked::Waiting => GraphState::Compiling,
            Checked::Wrong(fault) => GraphState::Wrong(fault.clone()),
            Checked::Good => {
                let mut keys = self.wanted.iter();
                match keys.any(|key| key.graph.module == newest.module) {
                    true => GraphState::Compiling,
                    false => GraphState::Ready,
                }
            }
        })
    }

    /// Whether shaders are missing for something that was drawn.
    pub(super) fn busy(&self) -> bool {
        let mut modules = self.modules.values();
        !self.wanted.is_empty() || modules.any(|module| module.state == Checked::Waiting)
    }

    fn version(
        &mut self,
        loader: &ModelLoader,
        compiled: Arc<Compiled>,
        pictures: &[Option<GraphPicture>],
    ) -> Version {
        let texts = made_of(&compiled);
        let known = self.modules.iter().find(|(_, m)| m.texts == texts);
        let module = known.map(|(id, _)| *id).unwrap_or_else(|| {
            self.made += 1;
            let module = Module {
                texts,
                compiled: compiled.clone(),
                state: Checked::Waiting,
            };
            self.modules.insert(self.made, module);
            self.made
        });
        let means = (0..compiled.pictures.len()).map(|i| {
            let given = pictures.get(i).and_then(Option::as_ref);
            given.map_or([1.0; 4], |picture| picture.mean)
        });
        let means = means.collect();
        let plain = self.plain.get_or_insert_with(|| Plain::new(loader));
        let pictures = compiled.pictures.iter().enumerate().map(|(i, of)| {
            let given = pictures.get(i).and_then(Option::as_ref);
            let picture = given.map_or_else(
                || match of.shows {
                    As::Relief => Changing::of(plain.flat.clone()),
                    As::Color | As::Data => Changing::of(loader.white().clone()),
                },
                |given| given.picture.clone(),
            );
            let wrap = match of.wrap {
                Wrap::Repeat => GlbWrap::Repeat,
                Wrap::Mirror => GlbWrap::Mirror,
                Wrap::Clamp => GlbWrap::Clamp,
            };
            let way = loader.sampler(GlbSampler {
                wrap: [wrap; 2],
                ..GlbSampler::default()
            });
            (picture, way)
        });
        self.serial += 1;
        Version {
            pictures: pictures.collect(),
            means,
            compiled,
            module,
            serial: self.serial,
            usual: None,
        }
    }

    /// Forgets the shaders that no material has any more.
    fn sweep(&mut self, loader: &ModelLoader) {
        let graphs = self.slots.iter().filter_map(|slot| slot.graph.as_ref());
        let used: BTreeSet<u32> = graphs
            .flat_map(|graph| [&graph.now, &graph.next])
            .flatten()
            .map(|version| version.module)
            .collect();
        let gone = |module: u32| module != 0 && !used.contains(&module);
        self.modules.retain(|id, _| !gone(*id));
        self.wanted.retain(|key| !gone(key.graph.module));
        self.ready.retain(|key| !gone(key.graph.module));
        loader.pipelines().keep_graphs(&used);
    }

    /// Forgets what is bound, because pictures of materials have changed.
    pub(super) fn unbind(&mut self) {
        self.groups.clear();
    }

    /// Begins a frame. With `waits` everything that is missing gets compiled right away.
    pub(super) fn begin(&mut self, ctx: &Arc<GpuContext>, loader: &ModelLoader, waits: bool) {
        self.waits = waits;
        self.frame += 1;
        self.rows.clear();
        self.places.clear();
        self.groups.retain_mut(|group| {
            group.idle += 1;
            group.idle < 8
        });
        self.tones.retain(|_, (_, idle)| {
            *idle += 1;
            *idle < 8
        });
        if self.slots.is_empty() {
            return;
        }
        if waits {
            self.tailor.wait();
        }
        self.hear();
        let mut swept = false;
        for graph in self.slots.iter_mut().filter_map(|slot| slot.graph.as_mut()) {
            if graph.next.is_some() && graph.came && !graph.waited {
                graph.now = graph.next.take();
                swept = true;
            }
            (graph.came, graph.waited) = (false, false);
        }
        if swept {
            self.sweep(loader);
        }
        if self.tailor.busy() {
            return;
        }
        let modules = self.modules.iter();
        let modules: Vec<_> = modules
            .filter(|(_, module)| module.state == Checked::Waiting)
            .map(|(id, module)| (*id, module.compiled.clone(), module.texts.clone()))
            .collect();
        // Whatever wanted them may be gone by now.
        let ready = &mut self.ready;
        self.wanted.retain(|key| {
            let there = is_made(loader, key, waits);
            if there {
                ready.insert(*key);
            }
            !there
        });
        let keys: Vec<ModelKey> = self.wanted.iter().copied().collect();
        if modules.is_empty() && keys.is_empty() {
            return;
        }
        let job = Job {
            ctx: ctx.clone(),
            loader: loader.clone(),
            modules,
            keys,
            results: self.results.clone(),
        };
        if waits {
            job.run();
            self.hear();
        } else {
            self.tailor.start(move || job.run());
        }
    }

    /// Takes in what the other thread found out.
    fn hear(&mut self) {
        let mut results = self.results.lock().unwrap_or_else(PoisonError::into_inner);
        for (id, state) in results.drain(..) {
            if let Some(module) = self.modules.get_mut(&id) {
                module.state = state;
            }
        }
        drop(results);
        for graph in self.slots.iter_mut().filter_map(|slot| slot.graph.as_mut()) {
            let Some(next) = &graph.next else { continue };
            let module = self.modules.get(&next.module);
            if let Some(Checked::Wrong(fault)) = module.map(|module| &module.state) {
                graph.fault = Some(fault.clone());
            }
        }
        let modules = &self.modules;
        self.wanted.retain(|key| {
            let module = modules.get(&key.graph.module);
            module.is_some_and(|module| module.state == Checked::Good)
        });
    }

    /// Makes the pipelines of all that these wear at the same time, for pictures that wait for them.
    pub(super) fn make_all<'a>(
        &self,
        ctx: &GpuContext,
        loader: &ModelLoader,
        placed: impl Iterator<Item = (&'a Placed<'a>, &'a Shelved)>,
    ) {
        let mut keys = BTreeSet::new();
        for (p, model) in placed {
            for part in &model.parts {
                let dress = dress_of(p.dresses, part.material as u32);
                let graph = dress.and_then(|dress| self.get(dress.graph));
                let version = graph.and_then(|graph| graph.next.as_ref().or(graph.now.as_ref()));
                if let (Some(version), Some(look)) = (version, &model.materials[part.material]) {
                    let mirrored = mirrors(&after(&p.transform, &part.transform));
                    keys.insert(version.key(look, part, mirrored));
                }
            }
        }
        let good = |key: &ModelKey| {
            let module = self.modules.get(&key.graph.module);
            module.is_some_and(|module| module.state == Checked::Good)
        };
        let new = keys
            .iter()
            .filter(|key| !self.ready.contains(key) && good(key));
        let new = new.flat_map(|key| awaited(key, true).map(move |stage| (stage, *key)));
        let new: Vec<_> = new.collect();
        threads::each(new.len(), |at| {
            let (stage, key) = new[at];
            (loader.pipelines()).need(&ctx.device, loader.layouts(), stage, key);
        });
    }

    /// How each part of a model is drawn with what `p` wears. Nothing for parts that go on
    /// looking as they are.
    pub(super) fn wear(
        &mut self,
        ctx: &GpuContext,
        loader: &ModelLoader,
        model: &Shelved,
        p: &Placed,
    ) -> Vec<Option<Worn>> {
        let mut out = Vec::with_capacity(model.parts.len());
        for part in &model.parts {
            let dress = dress_of(p.dresses, part.material as u32);
            let look = model.materials[part.material].as_ref();
            out.push(match (dress, look) {
                (Some(dress), Some(look)) => {
                    let mirrored = mirrors(&after(&p.transform, &part.transform));
                    self.dress(ctx, loader, dress, (p.model, look, part), mirrored)
                }
                _ => None,
            });
        }
        out
    }

    /// Whether a dress shows something of the model's own material.
    pub(super) fn shows_own(&self, dress: &Dress) -> bool {
        let version = self.get(dress.graph).and_then(Graph::shown);
        version.is_some_and(|version| version.compiled.own)
    }

    /// What a dress looks like on the whole, on a material that looks like `own`. Nothing as long
    /// as it does not show.
    pub(super) fn tone(&mut self, dress: &Dress, own: Average) -> Option<Tone> {
        let version = self.get(dress.graph).and_then(Graph::shown)?;
        let of = &version.compiled;
        let rows = filled(of, dress.values);
        let mut name: Vec<u32> = vec![version.serial];
        let own = if of.own { own } else { Average::default() };
        let numbers = rows.as_flattened().iter();
        let numbers = numbers.chain(&own.color).chain(&own.glow);
        name.extend(numbers.map(|v| v.to_bits()));
        let (sides, blend) = (of.sides, of.blend);
        let average = match self.tones.get(&name) {
            Some((average, _)) => *average,
            None => of.average(&rows, &version.means, &own),
        };
        self.tones.insert(name, (average, 0));
        Some(Tone {
            of: average,
            sides,
            clear: blend == Blend::Blended || average.there < 0.5,
        })
    }

    fn dress(
        &mut self,
        ctx: &GpuContext,
        loader: &ModelLoader,
        dress: &Dress,
        (model, look, part): (ModelId, &Look, &Part),
        mirrored: bool,
    ) -> Option<Worn> {
        self.get(dress.graph)?;
        // Out of the list for as long as it takes, because the rest of `self` is needed too.
        let slot = dress.graph.slot as usize;
        let mut graph = self.slots[slot].graph.take()?;
        let next = graph
            .next
            .as_ref()
            .map(|next| next.key(look, part, mirrored));
        let newest = next.is_some_and(|key| self.is_ready(ctx, loader, key));
        graph.came |= newest;
        graph.waited |= !newest && next.is_some();
        let (version, key) = if newest {
            (graph.next.as_mut(), next)
        } else {
            let key = graph.now.as_ref().map(|now| now.key(look, part, mirrored));
            let key = key.filter(|key| self.is_ready(ctx, loader, *key));
            (graph.now.as_mut(), key)
        };
        let worn = version.zip(key).map(|(version, key)| {
            let own = version.compiled.own;
            let own = own.then_some((model, part.material as u32));
            let group = self.group(ctx, loader, version, own, look);
            let row = self.row(version, dress.values);
            let of = &version.compiled;
            let mut stamp = DefaultHasher::new();
            (version.serial, row.1, key).hash(&mut stamp);
            if of.offset_moves {
                self.frame.hash(&mut stamp);
            }
            Worn {
                key,
                place: (group, row.0),
                reach: if of.offset { of.reach } else { 0.0 },
                moves: of.offset_moves,
                blended: key.features & feature::BLENDED != 0,
                stamp: stamp.finish(),
            }
        });
        self.slots[slot].graph = Some(graph);
        worn
    }

    fn is_ready(&mut self, ctx: &GpuContext, loader: &ModelLoader, key: ModelKey) -> bool {
        if self.ready.contains(&key) {
            return true;
        }
        let module = self.modules.get(&key.graph.module);
        if module.is_none_or(|module| module.state != Checked::Good) {
            return false;
        }
        if !is_made(loader, &key, self.waits) {
            if !self.waits {
                self.wanted.insert(key);
                return false;
            }
            for stage in awaited(&key, true) {
                (loader.pipelines()).need(&ctx.device, loader.layouts(), stage, key);
            }
        }
        self.wanted.remove(&key);
        self.ready.insert(key);
        true
    }

    fn group(
        &mut self,
        ctx: &GpuContext,
        loader: &ModelLoader,
        version: &Version,
        own: Option<(ModelId, u32)>,
        look: &Look,
    ) -> u32 {
        let same = |group: &Group| group.serial == version.serial && group.own == own;
        if let Some(at) = self.groups.iter().position(same) {
            self.groups[at].idle = 0;
            return at as u32;
        }
        let plain = self.plain.get_or_insert_with(|| Plain::new(loader));
        let usual = (
            loader.white().clone(),
            loader.sampler(GlbSampler::default()),
        );
        let given = if own.is_some() {
            &look.bound.maps[..]
        } else {
            &[]
        };
        // As they are now. When one of them changes, all groups are made anew.
        let shown = version.pictures.iter().map(|(picture, way)| {
            let view = picture.view().unwrap_or_else(|| usual.0.clone());
            (view, way.clone())
        });
        let shown: Vec<_> = shown.collect();
        let mut maps: Vec<&(wgpu::TextureView, wgpu::Sampler)> = given.iter().collect();
        maps.resize(OWN_MAPS, &usual);
        maps.extend(&shown);
        maps.resize(OWN_MAPS + FREE.len(), &usual);
        let finish = match own {
            Some(_) => &look.finish,
            None => &plain.finish,
        };
        use wgpu::BindingResource::{Sampler, TextureView};
        let mut all = vec![finish.as_entire_binding()];
        all.extend(maps.iter().map(|(view, _)| TextureView(view)));
        all.extend(maps.iter().map(|(_, way)| Sampler(way)));
        self.groups.push(Group {
            serial: version.serial,
            own,
            group: bind(&ctx.device, "graph", &loader.layouts().finish, &all),
            idle: 0,
        });
        self.groups.len() as u32 - 1
    }

    /// Where the values are, in bytes, and a number that is the same for the same values.
    fn row(&mut self, version: &mut Version, values: &[GraphValue]) -> (u32, u64) {
        if let (true, Some((frame, at))) = (values.is_empty(), version.usual)
            && frame == self.frame
        {
            return (at, 0);
        }
        let of = &version.compiled;
        let mut rows = filled(of, values);
        rows.resize(rows_of(of), [0.0; 4]);
        let bits: Vec<u32> = rows.as_flattened().iter().map(|v| v.to_bits()).collect();
        let name = if values.is_empty() {
            0
        } else {
            let mut hash = DefaultHasher::new();
            bits.hash(&mut hash);
            hash.finish()
        };
        let all = &mut self.rows;
        let at = *self.places.entry(bits).or_insert_with(|| {
            let at = size_of_val(&all[..]) as u32;
            all.extend(rows);
            at
        });
        if values.is_empty() {
            version.usual = Some((self.frame, at));
        }
        (at, name)
    }

    /// Sends the values of this frame to the graphics card.
    pub(super) fn end(&mut self, ctx: &GpuContext, loader: &ModelLoader) {
        if self.rows.is_empty() {
            return;
        }
        let window = (MAX_ROWS * size_of::<Vec4>()) as u64;
        let size = size_of_val(&self.rows[..]) as u64 + window;
        if self.buffer.as_ref().is_none_or(|(b, _)| b.size() < size) {
            let buffer = ctx.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("graph values"),
                size: size.next_power_of_two(),
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let part = wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                buffer: &buffer,
                offset: 0,
                size: wgpu::BufferSize::new(window),
            });
            let group = bind(
                &ctx.device,
                "graph values",
                &loader.layouts().values,
                &[part],
            );
            self.buffer = Some((buffer, group));
        }
        if let Some((buffer, _)) = &self.buffer {
            ctx.queue.write_buffer(buffer, 0, cast_slice(&self.rows));
        }
    }

    /// Binds what a dress has. The passes for depth have its pictures one group earlier.
    pub(super) fn set(&self, pass: &mut wgpu::RenderPass, stage: Stage, (group, row): (u32, u32)) {
        let first = match stage {
            Stage::Scene | Stage::Wire | Stage::Glance => 2,
            _ => 1,
        };
        if let Some((_, values)) = &self.buffer {
            pass.set_bind_group(first, &self.groups[group as usize].group, &[]);
            pass.set_bind_group(first + 1, values, &[row]);
        }
    }
}

impl Plain {
    fn new(loader: &ModelLoader) -> Self {
        let ctx = loader.context();
        let (packed, _) = pack_finish(&GlbMaterial::default(), false);
        let finish = ctx.device.create_buffer_init(&BufferInitDescriptor {
            label: Some("graph finish"),
            contents: cast_slice(&packed),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let flat = ctx.device.create_texture_with_data(
            &ctx.queue,
            &texture("flat", extent(1, 1, 1), wgpu::TextureFormat::Rgba8Unorm, 1),
            wgpu::util::TextureDataOrder::LayerMajor,
            &[128, 128, 255, 255],
        );
        Self {
            finish,
            flat: flat.create_view(&Default::default()),
        }
    }
}

impl ModelLoader {
    /// Brings a picture for a material to the graphics card. Colours are in sRGB, while numbers and
    /// reliefs are read as they are. On whatever thread this is, it takes as long as the picture is
    /// large. Models with the same picture share it.
    pub fn graph_picture(
        &self,
        picture: &PictureFile,
        shows: As,
    ) -> Result<GraphPicture, crate::GpuError> {
        let limit = self.context().limits.max_texture_dimension_2d;
        let kind = match shows {
            As::Color => Kind::Color,
            As::Data => Kind::Numbers,
            As::Relief => Kind::Relief,
        };
        let bring = || -> Result<GraphPicture, String> {
            picture.check(limit)?;
            Ok(GraphPicture {
                picture: self.file_now(picture, kind)?,
                mean: whole(picture.few(kind)?, shows == As::Color),
            })
        };
        guarded(self.context(), bring)?.map_err(crate::GpuError::InvalidInput)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use materials::{KINDS, MaterialDef, MaterialFile, OUTPUT, READY_MADE, Value, Width, compile};

    fn checked(def: &MaterialDef, live: bool) -> Result<(), String> {
        let compiled = compile(def, live).map_err(|fault| fault.to_string())?;
        let texts = made_of(&compiled);
        let all = texts.iter().try_for_each(|text| check(&compiled, text));
        all.map_err(|fault| fault.to_string())
    }

    #[test]
    fn every_ready_made_material_is_a_whole_shader() {
        for ready in READY_MADE {
            let Ok(MaterialFile::Nodes(def)) = MaterialFile::from_json(ready.text) else {
                panic!("{}", ready.name);
            };
            for live in [false, true] {
                checked(&def, live).unwrap_or_else(|e| panic!("{} {live}: {e}", ready.name));
            }
        }
    }

    /// Each node with each word of each option, for pixels and for points.
    #[test]
    fn every_node_is_a_whole_shader() {
        for kind in KINDS.iter().filter(|kind| kind.word != OUTPUT) {
            let mut settings: Vec<Vec<(&str, &str)>> = vec![Vec::new()];
            for option in kind.options {
                let words: Vec<&str> = match option.choice {
                    // What it gives has to be what its code says.
                    materials::Choice::Words(words) if kind.word == "code" => vec![words[0].0],
                    materials::Choice::Words(words) => {
                        words.iter().map(|(word, _)| *word).collect()
                    }
                    materials::Choice::Parameter => vec!["much", "tone", "way"],
                    _ => continue,
                };
                let before = std::mem::take(&mut settings);
                for word in words {
                    settings.extend(before.iter().map(|all| {
                        let mut all = all.clone();
                        all.push((option.name, word));
                        all
                    }));
                }
            }
            for set in settings {
                let mut def = MaterialDef::default();
                let parameters = r#"{ "format": "material", "version": 1, "parameters": [
                    { "name": "much", "type": "number" }, { "name": "tone", "type": "color" },
                    { "name": "way", "type": "vector" }] }"#;
                if let Ok(MaterialFile::Nodes(from)) = MaterialFile::from_json(parameters) {
                    def.parameters = from.parameters;
                }
                let id = def.add(kind.word, [0.0; 2]);
                // With what is widest in one input, so that numbers have to become longer.
                let wide = def.add("vector", [0.0; 2]);
                let first = kind.inputs.iter().find(|input| input.width == Width::Any);
                let wire = |node, output: &str| materials::Wire {
                    node,
                    output: output.to_owned(),
                };
                if let Some(first) = first {
                    def.connect(wire(wide, ""), id, first.name).unwrap();
                }
                if let Some(node) = def.node_mut(id) {
                    for (name, word) in &set {
                        let text = Value::Text((*word).to_owned());
                        node.set.insert((*name).to_owned(), text);
                    }
                }
                for port in kind.outputs {
                    for to in ["color", "alpha", "offset"] {
                        if (to == "offset" && !kind.points)
                            || (kind.word == "parameter"
                                && port.name == "alpha"
                                && set[0].1 != "tone")
                        {
                            continue;
                        }
                        let mut def = def.clone();
                        def.blend = Blend::Cut;
                        def.connect(wire(id, port.name), 0, to).unwrap();
                        for live in [false, true] {
                            checked(&def, live).unwrap_or_else(|e| {
                                panic!("{} {set:?} {} to {to}: {e}", kind.word, port.name)
                            });
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn mistakes_in_own_code_name_the_node() {
        let mut def = MaterialDef::default();
        let id = def.add("code", [0.0; 2]);
        let wire = materials::Wire {
            node: id,
            output: String::new(),
        };
        def.connect(wire, 0, "color").unwrap();
        let mut told = |code: &str| {
            let node = def.node_mut(id).unwrap();
            node.set
                .insert("code".to_owned(), Value::Text(code.to_owned()));
            checked(&def, false)
        };
        assert_eq!(told("return x * 2.0;"), Ok(()));
        for wrong in [
            "return y;",
            "return x",
            "return vec2<f32>(x);",
            "let a = 1;",
        ] {
            let error = told(wrong).unwrap_err();
            assert!(error.starts_with("node 1: "), "{wrong}: {error}");
        }
    }
}
