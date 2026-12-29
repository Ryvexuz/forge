//! Models on the GPU: their buffers and materials, their poses, and what a frame draws of them.
use super::bounce::{Body, Shape};
use super::figures::{Figures, Rods, Standing};
use super::graphs::{Graphs, Tone, Worn, dress_of};
use super::hiding::{Gate, LIST_BYTES, Lists};
use super::levels::{Level, Sight, choose};
use super::light::View;
use super::loading::{Coming, ModelLoader, Shared};
use super::model::{Part, after, around_both, maps_of, mirrors, moved, stretch, turned_box};
use super::pieces::{Fine, Pieces, Sought};
use super::pipelines::{Faces, GraphKey, Layouts, ModelKey, ModelPipelines, Stage, Task, When};
use super::plants::Stand;
use super::quick::{Mixed, Quick};
use super::renderer::bind;
use super::sizes::{self, Gaze, Laid, Lie, Rates};
use super::texture::half;
use super::timing::Stamps;
use super::{Placed, Rows, Vec3};
use crate::GpuContext;
use bytemuck::{Pod, Zeroable, cast_slice};
use materials::{Average, Sides};
use scene::gltf::{GlbAlphaMode, GlbMaterial};
use std::collections::BTreeSet;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::sync::Arc;
use std::thread::JoinHandle;

type Vec4 = [f32; 4];

/// Names a model that [`super::SceneRenderer::add_model`] has taken. It stays valid until the
/// model is removed, whatever else comes and goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ModelId {
    slot: u32,
    turn: u32,
}

#[cfg(test)]
impl ModelId {
    pub(super) const fn test(slot: u32) -> Self {
        Self { slot, turn: 0 }
    }
}

/// The same bits as in model.wgsl.
pub(super) mod feature {
    pub const RELIEF: u32 = 1;
    pub const TANGENTS: u32 = 2;
    pub const BLENDED: u32 = 4;
    pub const UNLIT: u32 = 8;
    pub const COAT: u32 = 16;
    pub const SHEEN: u32 = 32;
    pub const GRAIN: u32 = 64;
    pub const FILM: u32 = 128;
    pub const THROUGH: u32 = 256;
    pub const LEAF: u32 = 512;
    pub const FLAT: u32 = 1024;
    pub const GRAPH: u32 = 2048;
    pub const METAL_ROUGH: u32 = 4096;
    pub const OCCLUSION: u32 = 8192;
    pub const EMISSIVE: u32 = 16384;
    pub const SPECULAR: u32 = 32768;
    pub const SPECULAR_COLOR: u32 = 65536;
    pub const SMOOTH: u32 = 131_072;
    pub const TWINS: u32 = 262_144;
}

/// Models further away than so many times their radius are as fine everywhere, and so are those with
/// fewer triangles left than this.
const NEARBY: f32 = 1.0;
const FEW_LEFT: usize = 50_000;

/// As in material.wgsl: twelve rows, then two for each of the maps.
pub(super) type PackedFinish = [Vec4; 50];
/// The row of `stand`, and the one of which the third number says whether there are `ends`.
pub(super) const STANDS: usize = 11;
pub(super) const ENDS: usize = 5;

/// As in pose.wgsl.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct Job {
    pub first: u32,
    pub count: u32,
    pub targets: u32,
    pub deltas: u32,
    pub weights: u32,
    pub skinned: u32,
    pub pad: [u32; 58],
}

/// A material and the textures it reads.
pub(super) struct Look {
    pub features: u32,
    pub cut: bool,
    pub blended: bool,
    pub both_sides: bool,
    /// All over, as the glass of a lamp does.
    pub glows: bool,
    pub finish: wgpu::Buffer,
    /// Its pictures, and how to read them.
    pub wears: Vec<Option<Arc<Shared>>>,
    pub ways: Vec<wgpu::Sampler>,
    /// How each of them lies on the model.
    pub lies: Vec<Option<Lie>>,
    pub bound: Bound,
}

/// The pictures of a material as shaders see them.
pub(super) struct Bound {
    /// How often each of them had changed by then.
    pub changed: Vec<u32>,
    pub group: wgpu::BindGroup,
    /// For passes that only draw depth.
    pub holes: Option<wgpu::BindGroup>,
    /// The first ones, for nodes that ask for them.
    pub maps: Vec<(wgpu::TextureView, wgpu::Sampler)>,
}

/// What it takes to bend a model.
pub(super) struct Bending {
    pub skin: wgpu::Buffer,
    pub deltas: wgpu::Buffer,
    pub jobs: wgpu::Buffer,
    /// Vertices of each job.
    pub counts: Vec<u32>,
    pub vertices: u64,
}

/// A model on the graphics card.
pub(super) struct Shelved {
    pub positions: wgpu::Buffer,
    pub frames: wgpu::Buffer,
    pub looks: wgpu::Buffer,
    pub indices: wgpu::Buffer,
    pub parts: Vec<Part>,
    /// Simpler versions, from the finest on.
    pub levels: Vec<Level>,
    /// The pieces of a large one.
    pub fine: Option<Fine>,
    /// For how large its pictures have to be.
    pub laid: Laid,
    /// What bounced light meets. Without it light goes through.
    pub traced: Option<Arc<Body>>,
    /// The same of a figure, roughly.
    pub rods: Rods,
    pub solids: Vec<Range<usize>>,
    pub materials: Vec<Option<Look>>,
    /// Keeps the textures of the materials for other models to find.
    pub pictures: Vec<Arc<Shared>>,
    pub rest: Vec<Rows>,
    /// How many weights a pose has.
    pub weights: usize,
    pub bending: Option<Bending>,
}

/// Neighbours among the parts that passes without colours can draw as one, because they hide what
/// is behind them whatever they are made of. Leaves out what does not hide anything.
pub(super) fn solids(parts: &[Part], materials: &[Option<Look>]) -> Vec<Range<usize>> {
    let look = |part: &Part| materials[part.material].as_ref();
    let mut out: Vec<Range<usize>> = Vec::new();
    for (i, part) in parts.iter().enumerate() {
        let Some(own) = look(part) else { continue };
        let clear = |l: &Look| l.blended || l.features & feature::THROUGH != 0;
        if clear(own) {
            continue;
        }
        let joins = |before: &Part| {
            let (a, b) = (&before.geometry, &part.geometry);
            let same = look(before).is_some_and(|l| {
                let alike = l.both_sides == own.both_sides && l.glows == own.glows;
                alike && a.twins == b.twins && !l.cut && !own.cut && !clear(l)
            });
            same && a.first_index + a.indices == b.first_index
                && before.skinned == part.skinned
                && before.transform == part.transform
                && before.weights == part.weights
                && before.first_weight == part.first_weight
        };
        match out.last_mut() {
            Some(last) if last.end == i && joins(&parts[i - 1]) => last.end = i + 1,
            _ => out.push(i..i + 1),
        }
    }
    out
}

impl Shelved {
    /// These parts of it, as `p` places them.
    fn drawn(
        &self,
        of: u32,
        p: &Placed,
        (posed, version): (Option<u32>, u64),
        was: Option<Moved>,
        range: Range<usize>,
        worn: Option<&Worn>,
    ) -> Option<Drawn> {
        let parts = &self.parts[range.clone()];
        let part = parts.first()?;
        let look = self.materials[part.material].as_ref()?;
        let joints = if p.joints.is_empty() {
            &self.rest
        } else {
            p.joints
        };
        let transform = after(&p.transform, &part.transform);
        let paint = (p.paints.iter()).find(|paint| paint.material as usize == part.material);
        let (tint, glow) = paint.map_or((p.tint, p.glow), |paint| (paint.tint, paint.glow));
        let weights = weights_of(part, p.weights);
        let grow = stretch(&p.transform);
        let mut around = (parts.iter())
            .flat_map(|part| part.spheres_at(joints, weights))
            .map(|(c, r)| (moved(&p.transform, c), r * grow));
        let first = around.next().unwrap_or(([0.0; 3], 0.0));
        let (center, radius) = around.fold(first, join);
        let bends = part.skinned || weights.iter().any(|w| *w != 0.0);
        let half = if bends {
            [radius; 3]
        } else {
            let mut half = [0.0_f32; 3];
            for part in parts {
                let shape = &part.geometry;
                let own = moved(&transform, shape.center);
                let size = turned_box(&transform, shape.half);
                for k in 0..3 {
                    half[k] = half[k].max((own[k] - center[k]).abs() + size[k]);
                }
            }
            half
        };
        // Nodes may move points some way out of where the model is.
        let reach = worn.map_or(0.0, |worn| worn.reach);
        let through = look.features & feature::THROUGH != 0;
        Some(Drawn {
            of,
            slot: p.model.slot,
            part: range.start as u32,
            parts: range.len() as u32,
            first_index: part.geometry.first_index,
            indices: parts.iter().map(|part| part.geometry.indices).sum(),
            posed: posed.filter(|_| bends),
            version: if bends { version } else { 0 },
            placement: Placement {
                transform,
                tint: halves(tint, f32::from(p.takes)),
                glow: told(halves(glow, 0.0), p.chance),
            },
            center,
            radius: radius + reach,
            half: half.map(|half| half + reach),
            still: p.still && posed.is_none() && !worn.is_some_and(|worn| worn.moves),
            glows: look.glows,
            blended: worn.map_or(look.blended && !through, |worn| worn.blended),
            through: through && worn.is_none(),
            smooth: look.features & feature::SMOOTH != 0 && worn.is_none(),
            fine: false,
            key: worn.map_or_else(|| key_of(look, part, mirrors(&transform)), |worn| worn.key),
            dress: worn.map(|worn| worn.place),
            kind: 0,
            stamp: worn.map_or(0, |worn| worn.stamp),
            moved: was.map(|was| Moved {
                transform: after(&was.transform, &part.transform),
                // The others are not in the buffers of poses.
                posed: (was.posed).filter(|_| part.skinned || part.geometry.targets > 0),
            }),
        })
    }

    /// Whether some of it has to be much finer than the rest.
    fn varies(&self, p: &Placed, parts: &[Drawn], level: Option<&Level>, sight: &Sight) -> bool {
        let count = level.map_or_else(
            || {
                self.parts
                    .iter()
                    .map(|part| part.geometry.indices as usize)
                    .sum()
            },
            |level| level.count,
        );
        if self.fine.is_none() || sight.slope().is_none() || count < 3 * FEW_LEFT {
            return false;
        }
        let eye = sight.eye();
        let away = |d: &Drawn| {
            let gap = super::sub(d.center, eye);
            super::dot(gap, gap).sqrt() - d.radius
        };
        let nearest = parts.iter().map(away).fold(f32::INFINITY, f32::min);
        let widest = parts.iter().map(|d| d.radius).fold(0.0, f32::max);
        p.weights.is_empty() && nearest < NEARBY * widest
    }

    /// Which of its versions to draw when this is all of it.
    fn level(&self, p: &Placed, parts: &[Drawn], sight: Option<&Sight>) -> Option<&Level> {
        let sight = sight.filter(|_| !self.levels.is_empty())?;
        let allowed = parts.iter().map(|d| sight.allows((d.center, d.radius)));
        let allowed = allowed.fold(f32::INFINITY, f32::min);
        choose(&self.levels, allowed / stretch(&p.transform).max(1e-9))
    }
}

struct Slot {
    turn: u32,
    model: Option<Shelved>,
}

/// Vertices of a model in one pose.
struct Posed {
    model: ModelId,
    /// Three rows for each joint, then the weights of each part, in fours.
    pose: Vec<Vec4>,
    data: wgpu::Buffer,
    positions: wgpu::Buffer,
    frames: wgpu::Buffer,
    group: wgpu::BindGroup,
    /// Frames since it was last drawn.
    idle: u32,
    changed: bool,
    /// Never the same for two poses.
    version: u64,
}

/// Which version of a model is wanted.
#[derive(Clone, Copy)]
enum Fineness<'a> {
    /// The model itself.
    Whole,
    /// What is good enough for that.
    Seen(&'a Sight<'a>),
    /// One of the simpler ones.
    Version(usize),
}

/// What a model part has for each place it is drawn at.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct Placement {
    transform: Rows,
    /// In half floats. The last of `tint` has the layers of decals that it takes.
    tint: [u16; 4],
    /// The last is how far wind bends it. When that is above zero it gives off no light, and the others
    /// are how high it is, how far above its foot the rows put it, and what tells it from others. Below
    /// zero it is what tells a thing without wind from others.
    glow: [u16; 4],
}

impl Placement {
    /// Whether wind moves it.
    pub(super) const fn bends(&self) -> bool {
        0 < self.glow[3] && self.glow[3] < 0x8000
    }

    pub(super) const fn new(transform: Rows, tint: [u16; 4], glow: [u16; 4]) -> Self {
        Self {
            transform,
            tint,
            glow,
        }
    }

    /// The same for a part that sits elsewhere in the model, when this one is at its foot.
    pub(super) fn within(&self, place: &Rows) -> Self {
        let transform = after(&self.transform, place);
        let mut glow = self.glow;
        if self.bends() {
            glow[1] = half((transform[1][3] - self.transform[1][3]).max(0.0));
        }
        Self {
            transform,
            glow,
            ..*self
        }
    }
}

/// Parts of one placed model that are drawn together.
#[derive(Clone, Copy)]
pub(super) struct Drawn {
    /// Which of the placed models it belongs to.
    pub of: u32,
    slot: u32,
    /// The first of its parts, and how many it has.
    part: u32,
    parts: u32,
    first_index: u32,
    indices: u32,
    posed: Option<u32>,
    /// Of the pose, if it has one.
    version: u64,
    placement: Placement,
    pub center: Vec3,
    pub radius: f32,
    /// Half the size of a box around the center.
    pub half: Vec3,
    pub still: bool,
    glows: bool,
    /// Blended over the rest.
    pub blended: bool,
    /// Lets light through, so it needs a picture of what is behind it.
    pub through: bool,
    /// So smooth that rays look for what it mirrors.
    pub smooth: bool,
    /// As fine as each of its pieces has to be, where [`Pieces`] have a list of them.
    pub fine: bool,
    key: ModelKey,
    /// What [`Graphs::set`] needs, if it is made of nodes.
    dress: Option<(u32, u32)>,
    /// The same for all in a picture that one draw can have together, and ordered like [`What`].
    kind: u32,
    /// What else its shadow depends on, or zero.
    pub stamp: u64,
    /// When it is not where it was in the last picture, or in another pose.
    moved: Option<Moved>,
}

/// How something was in the last picture.
#[derive(Clone, Copy)]
struct Moved {
    transform: Rows,
    posed: Option<u32>,
}

/// What the next picture has to know of a placed model.
struct Known {
    model: ModelId,
    transform: Rows,
    /// Of its pose, or zero.
    version: u64,
}

/// Copies of one part that have moved.
pub(super) struct MovedBatch {
    drawn: u32,
    /// As in [`ModelBatch`].
    list: Option<u32>,
    instances: Range<u32>,
    /// Where the places start that they had before.
    before: u32,
}

/// Which draws come first. What lies behind the ones before it costs the card little.
#[derive(Clone, Copy)]
pub(super) enum Order {
    AsGiven,
    /// Together what is drawn with the same shaders and textures. It is quicker where the depth is there
    /// already, as then nothing is shaded that something else hides.
    Alike,
    /// What is all within the shortest way from a place, so large things come after what stands
    /// before them.
    From(Vec3),
    /// The same from far away in this direction.
    Toward(Vec3),
}

impl Order {
    /// Less for what comes first.
    fn rank(self, d: &Drawn) -> f32 {
        let gap = match self {
            Self::AsGiven | Self::Alike => return 0.0,
            Self::From(eye) => {
                let gap = super::sub(d.center, eye);
                super::dot(gap, gap).sqrt()
            }
            Self::Toward(light) => -super::dot(d.center, light),
        };
        gap + d.radius
    }
}

/// A whole number that is less where `f32::total_cmp` says less.
const fn ordered(value: f32) -> u32 {
    let bits = value.to_bits();
    if bits >> 31 == 0 {
        bits | 1 << 31
    } else {
        !bits
    }
}

pub(super) struct ModelBatch {
    drawn: u32,
    /// Those that are drawn with it, in order.
    others: Vec<u32>,
    /// Which list has its triangles, if one does.
    list: Option<u32>,
    /// Where [`Hiding`](super::hiding::Hiding) says which of its copies are drawn.
    pub gate: Option<Gate>,
    pub instances: Range<u32>,
}

impl ModelBatch {
    pub(super) const fn is_listed(&self) -> bool {
        self.list.is_some()
    }

    /// The parts that it draws.
    pub(super) fn each(&self) -> impl Iterator<Item = u32> {
        std::iter::once(self.drawn).chain(self.others.iter().copied())
    }

    /// Its first index and how many it has.
    pub(super) fn range(&self, all: &[Drawn]) -> (u32, u32) {
        let drawn = &all[self.drawn as usize];
        (drawn.first_index, drawn.indices)
    }
}

/// What batches are drawn from.
#[derive(Clone, Copy)]
pub(super) struct From<'a> {
    pub placements: &'a wgpu::Buffer,
    /// For batches with a gate.
    pub lists: Option<Lists<'a>>,
    /// Only what was wrongly left out of the pass before.
    pub revealed: bool,
}

pub(super) struct Models {
    slots: Vec<Slot>,
    posed: Vec<Posed>,
    subsets: Vec<Subset>,
    poses: u64,
    pub loader: ModelLoader,
    /// What takes the place of a picture next.
    coming: Option<Coming>,
    bend: wgpu::ComputePipeline,
    bend_layout: wgpu::BindGroupLayout,
    tailor: Tailor,
    /// Pipelines that were not needed yet, for the tailor to make when there is nothing else to do.
    owed: BTreeSet<ModelKey>,
    /// There are models or passes since pipelines were last looked through.
    fresh: bool,
    pub graphs: Graphs,
    /// What the last picture showed, by [`Placed::key`], when pictures add up.
    known: Option<Quick<u64, Known>>,
    pieces: Pieces,
    /// Frames since somebody last looked at which sizes of pictures are needed.
    turns: u32,
    /// Whether pictures had only the sizes that are needed in the last frame.
    fits: bool,
    /// How often a model has gone or become another one.
    pub changes: u64,
}

/// The triangles of a model that have some of its materials, for bounced light.
struct Subset {
    model: ModelId,
    materials: Vec<u32>,
    /// Without it they have their own colours, and otherwise one that a dress gives them.
    sides: Option<Sides>,
    body: Option<Arc<Body>>,
    /// Frames since it was last used.
    idle: u32,
}

/// Something that bounced light meets, and what it looks like there.
pub(super) struct Traced {
    pub shape: Arc<Shape>,
    pub transform: Rows,
    pub lamps: Option<Rows>,
    pub tint: Vec3,
    pub glow: Vec3,
}

/// Finds the triangles with these materials, or makes a list of them.
fn subset(
    subsets: &mut Vec<Subset>,
    model: ModelId,
    whole: &Body,
    materials: Vec<u32>,
    sides: Option<Sides>,
) -> Option<Arc<Body>> {
    let same = |p: &&mut Subset| p.model == model && p.sides == sides && p.materials == materials;
    if let Some(known) = subsets.iter_mut().find(same) {
        known.idle = 0;
        return known.body.clone();
    }
    let body = whole.only(|material| materials.contains(&material), sides);
    let body = body.map(Arc::new);
    subsets.push(Subset {
        model,
        materials,
        sides,
        body: body.clone(),
        idle: 0,
    });
    body
}

/// How many of the pipelines that nobody waits for are made at once.
const OWED: usize = 4;

/// Compiles pipelines while pictures go on without them.
#[derive(Default)]
pub(super) struct Tailor(Option<JoinHandle<()>>);

impl Tailor {
    pub(super) fn busy(&self) -> bool {
        self.0.as_ref().is_some_and(|work| !work.is_finished())
    }

    /// Returns whether it does. Without a thread what is there goes on, and somebody asks again.
    pub(super) fn start(&mut self, work: impl FnOnce() + Send + 'static) -> bool {
        self.wait();
        self.0 = threads::spawn_beside("pipelines", work).ok();
        self.0.is_some()
    }

    pub(super) fn wait(&mut self) {
        // One that failed leaves pipelines missing, and those are asked for again.
        if let Some(work) = self.0.take() {
            let _ = work.join();
        }
    }
}

impl Drop for Tailor {
    /// The driver must not be at work when the device goes.
    fn drop(&mut self) {
        self.wait();
    }
}

pub(super) fn halves([r, g, b]: Vec3, w: f32) -> [u16; 4] {
    [r, g, b, w].map(|v| half(v.max(0.0)))
}

/// Puts what tells a thing from others like it where the wind would be: a whole number below zero, as far
/// as half floats have all of them.
fn told(mut glow: [u16; 4], chance: u32) -> [u16; 4] {
    if chance != 0 {
        glow[3] = half(-((chance.wrapping_mul(0x9e37_79b1) >> 21) as f32) - 1.0);
    }
    glow
}

impl ModelBatch {
    /// Copies of one of the parts in a list.
    pub(super) const fn new(drawn: u32, instances: Range<u32>) -> Self {
        Self {
            drawn,
            others: Vec::new(),
            list: None,
            gate: None,
            instances,
        }
    }
}

/// What parts have in common that are drawn at once.
type What = (
    ModelKey,
    (u32, u32, u32, u32),
    Option<u32>,
    Option<(u32, u32)>,
);

/// Numbers what there is among some of the parts, in the order it turns up.
#[derive(Default)]
struct Kinds {
    known: Quick<What, u32>,
    all: Vec<What>,
}

impl Kinds {
    fn number(&mut self, some: &mut [Drawn]) {
        for d in some {
            let next = self.all.len() as u32;
            let what = d.what();
            d.kind = *self.known.entry(what).or_insert(next);
            if d.kind == next {
                self.all.push(what);
            }
        }
    }
}

impl Drawn {
    /// Whether it has holes.
    pub(super) const fn is_cut(&self) -> bool {
        self.key.cut
    }

    const fn what(&self) -> What {
        let triangles = (self.slot, self.part, self.first_index, self.indices);
        (self.key, triangles, self.posed, self.dress)
    }

    pub(super) fn triangles(&self) -> u64 {
        u64::from(self.indices / 3)
    }

    pub(super) const fn slot(&self) -> u32 {
        self.slot
    }

    pub(super) const fn part(&self) -> u32 {
        self.part
    }

    pub(super) const fn transform(&self) -> Rows {
        self.placement.transform
    }

    /// Whether it is in a pose of its own.
    pub(super) const fn is_posed(&self) -> bool {
        self.posed.is_some()
    }

    pub(super) const fn has_moved(&self) -> bool {
        self.moved.is_some()
    }

    /// Has it drawn with the triangles of a simpler version. `count` is how many parts are in it.
    fn simplify(&mut self, level: Option<&Level>, count: usize) {
        if let Some(level) = level {
            let parts = &level.parts[self.part as usize..][..count];
            self.first_index = parts[0].0;
            self.indices = parts.iter().map(|(_, indices)| indices).sum();
        }
    }

    /// The same for passes without colours, to which most of it makes no difference.
    fn bare(&self) -> Self {
        let mut out = *self;
        if self.key.graph.shapes {
            out.key.features &= feature::RELIEF | feature::TANGENTS | feature::TWINS;
        } else {
            out.key.features = 0;
            out.key.graph = GraphKey::default();
            (out.dress, out.stamp) = (None, 0);
        }
        out
    }

    /// Whether it is the glass of a lamp there, or its flame. The light comes out of it, so it throws no
    /// shadow in that.
    pub(super) fn covers(&self, lamp: Vec3) -> bool {
        self.glows && (0..3).all(|k| (lamp[k] - self.center[k]).abs() <= self.half[k])
    }

    /// Names what its shadow looks like. `placed` is the list it came from.
    pub(super) fn sign(&self, placed: &[Placed], hash: &mut impl Hasher) {
        placed[self.of as usize].model.hash(hash);
        (self.part, self.first_index, self.indices, self.version).hash(hash);
        self.stamp.hash(hash);
        hash.write(cast_slice(self.placement.transform.as_flattened()));
    }
}

/// How a placed model is drawn.
struct Stance {
    posed: Option<u32>,
    /// Of the pose, if it has one.
    version: u64,
    moved: Option<Moved>,
    /// Whether what moves has to be known.
    adds_up: bool,
    worn: Vec<Option<Worn>>,
}

/// How many threads share the placed models at most, and fewer than how many are not worth another.
const SHARES: usize = 8;
const SHARE: usize = 128;

/// What one of them makes: every part, what hides things, and the kinds of both.
type Share = (Vec<Drawn>, Vec<Drawn>, Vec<What>);

fn model_of(slots: &[Slot], id: ModelId) -> Option<&Shelved> {
    let slot = slots.get(id.slot as usize)?;
    slot.model.as_ref().filter(|_| slot.turn == id.turn)
}

/// Adds what one of them is made of.
fn shape(
    slots: &[Slot],
    (of, p): (u32, &Placed),
    how: &Stance,
    (fineness, parts, solids): (Fineness, &mut Vec<Drawn>, &mut Vec<Drawn>),
) {
    let Some(model) = model_of(slots, p.model) else {
        return;
    };
    let Stance {
        posed,
        version,
        moved,
        adds_up,
        ref worn,
    } = *how;
    let first = parts.len();
    let all = (0..model.parts.len()).map(|i| {
        let worn = worn.get(i).and_then(Option::as_ref);
        // Nodes move points while the model stands still.
        let here = || Moved {
            transform: p.transform,
            posed,
        };
        let alive = adds_up && worn.is_some_and(|worn| worn.moves);
        let moved = moved.or_else(|| alive.then(here));
        model.drawn(of, p, (posed, version), moved, i..i + 1, worn)
    });
    parts.extend(all.flatten());
    // Nodes that move points count on having all of them.
    let sight = match fineness {
        Fineness::Seen(sight) => Some(sight),
        _ => None,
    };
    let sight = sight.filter(|_| worn.iter().flatten().all(|worn| worn.reach == 0.0));
    let level = match fineness {
        Fineness::Version(i) => model.levels.get(i),
        _ => model.level(p, &parts[first..], sight),
    };
    let fine = sight.is_some_and(|sight| model.varies(p, &parts[first..], level, sight));
    for part in &mut parts[first..] {
        part.simplify(level, 1);
        part.fine = fine && posed.is_none() && !part.blended && !part.through;
    }
    let dressed = worn.iter().any(Option::is_some);
    if dressed {
        // Which of its parts hide things is another matter now.
        let hiding = parts[first..].iter().filter(|d| !d.blended && !d.through);
        solids.extend(hiding.filter(|d| d.indices > 0).map(Drawn::bare));
    }
    let single: Vec<Range<usize>>;
    let ranges = if dressed {
        &[][..]
    } else if fine {
        // Every part has a list of its own.
        let all = model.solids.iter();
        single = all
            .flat_map(|range| range.clone().map(|i| i..i + 1))
            .collect();
        &single
    } else {
        &model.solids[..]
    };
    for range in ranges {
        // Most have one part, which is there already.
        let own = &parts[first..];
        let known = own.binary_search_by_key(&(range.start as u32), |d| d.part);
        let known = known.ok().filter(|_| range.len() == 1).map(|at| own[at]);
        let solid = known.or_else(|| {
            let mut solid = model.drawn(of, p, (posed, version), moved, range.clone(), None)?;
            solid.simplify(level, range.len());
            Some(solid)
        });
        solids.extend(solid.filter(|solid| solid.indices > 0).map(|s| s.bare()));
    }
    // Small parts may be left out altogether.
    if parts[first..].iter().any(|part| part.indices == 0) {
        let own = parts.split_off(first);
        parts.extend(own.into_iter().filter(|part| part.indices > 0));
    }
}

impl Models {
    pub(super) fn new(
        device: &wgpu::Device,
        loader: ModelLoader,
        pose_source: &str,
        pieces_source: &str,
    ) -> Self {
        let module = super::pipelines::trusted(
            device,
            wgpu::ShaderModuleDescriptor {
                label: Some("pose"),
                source: wgpu::ShaderSource::Wgsl(pose_source.into()),
            },
        );
        let storage = |read_only| wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only },
            has_dynamic_offset: false,
            min_binding_size: None,
        };
        let mut types = vec![wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: true,
            min_binding_size: wgpu::BufferSize::new(size_of::<Job>() as u64),
        }];
        types.extend([true, true, true, true, true, false, false].map(storage));
        let bend_layout =
            super::pipelines::layout(device, "pose", wgpu::ShaderStages::COMPUTE, &types);
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("pose"),
            bind_group_layouts: &[Some(&bend_layout)],
            immediate_size: 0,
        });
        let bend = crate::compute_pipeline(
            device,
            &wgpu::ComputePipelineDescriptor {
                label: Some("pose"),
                layout: Some(&layout),
                module: &module,
                entry_point: Some("cs_pose"),
                compilation_options: Default::default(),
                cache: None,
            },
        );
        let pieces = Pieces::new(device, loader.fine_layout.clone(), pieces_source.into());
        Self {
            pieces,
            slots: Vec::new(),
            posed: Vec::new(),
            subsets: Vec::new(),
            poses: 0,
            loader,
            coming: None,
            bend,
            bend_layout,
            tailor: Tailor::default(),
            owed: BTreeSet::new(),
            fresh: false,
            graphs: Graphs::new(),
            known: None,
            turns: 0,
            changes: 0,
            fits: false,
        }
    }

    /// Notes the pipelines of a model, for when it comes into a picture.
    fn expect(&mut self, model: &Shelved) {
        self.fresh = true;
        for part in &model.parts {
            if let Some(look) = &model.materials[part.material] {
                self.owed.insert(key_of(look, part, false));
            }
        }
    }

    pub(super) fn holds(&self, id: ModelId) -> bool {
        self.get(id).is_some()
    }

    fn get(&self, id: ModelId) -> Option<&Shelved> {
        model_of(&self.slots, id)
    }

    /// Says what is wrong with a placement.
    pub(super) fn check(&self, placed: &Placed) -> Result<(), String> {
        let Some(model) = self.get(placed.model) else {
            return Err(format!("{:?} has been removed", placed.model));
        };
        if !placed.transform.iter().flatten().all(|v| v.is_finite()) {
            return Err("a model is placed at a transform that is not finite".into());
        }
        if !placed.joints.is_empty() && placed.joints.len() != model.rest.len() {
            return Err(format!(
                "{} joints for a model with {}",
                placed.joints.len(),
                model.rest.len()
            ));
        }
        let (given, targets) = (placed.weights.len(), model.weights);
        if given != 0 && given != targets {
            return Err(format!("{given} weights for {targets} morph targets"));
        }
        for dress in placed.dresses {
            if !self.graphs.holds(dress.graph) {
                return Err(format!("{:?} has been removed", dress.graph));
            }
            let mut numbers = dress.values.iter().flat_map(|value| value.numbers);
            if !numbers.all(f32::is_finite) {
                return Err("a parameter of a material is not finite".into());
            }
        }
        let pose = placed.joints.as_flattened().as_flattened().iter();
        if !pose.chain(placed.weights).all(|v| v.is_finite()) {
            return Err("a model is given a pose that is not finite".into());
        }
        Ok(())
    }

    pub(super) fn add(&mut self, mut shelved: Shelved) -> ModelId {
        if self.loader.pictures_within().is_none() && self.loader.complete() {
            self.renew();
        }
        // Pictures may have changed while it was on its way.
        for look in shelved.materials.iter_mut().flatten() {
            self.loader.renew(look);
        }
        self.expect(&shelved);
        let free = self.slots.iter().position(|s| s.model.is_none());
        let slot = free.unwrap_or_else(|| {
            self.slots.push(Slot {
                turn: 0,
                model: None,
            });
            self.slots.len() - 1
        });
        self.slots[slot].model = Some(shelved);
        ModelId {
            slot: slot as u32,
            turn: self.slots[slot].turn,
        }
    }

    /// Whether another image would change some pictures to their compressed ones.
    pub(super) fn has_better_pictures(&self) -> bool {
        self.coming.is_some() || self.loader.has_better() || self.turns > 0
    }

    /// Whether the next image sends or shows some of them.
    pub(super) fn brings_better_pictures(&self) -> bool {
        self.coming.is_some() || self.loader.has_ready()
    }

    /// Whether other sizes of them are asked for within the next few images.
    pub(super) const fn asks_for_sizes(&self) -> bool {
        self.turns > 0
    }

    /// Every few frames, asks for the sizes of pictures that can be seen from here, if the loader
    /// keeps only those on the card.
    pub(super) fn look_at(&mut self, placed: &[Placed], stands: &[Stand], gaze: &Gaze) {
        let Some(budget) = self.loader.pictures_within() else {
            if std::mem::take(&mut self.fits) && self.loader.complete() {
                self.renew();
            }
            self.turns = 0;
            return;
        };
        self.fits = true;
        self.turns += 1;
        if self.turns < sizes::TURNS {
            return;
        }
        self.turns = 0;
        let note = |model: &Shelved, seen: &[Rates]| {
            for (look, rates) in model.materials.iter().zip(seen) {
                let Some(look) = look else { continue };
                for (worn, lie) in look.wears.iter().zip(&look.lies) {
                    if let (Some(sizes), Some(lie)) = (worn.as_ref().and_then(|w| w.sizes()), lie) {
                        sizes.see(rates, *lie);
                    }
                }
            }
        };
        for p in placed.iter().filter(|p| p.visible) {
            if let Some(model) = self.get(p.model) {
                note(model, &gaze.placed(&model.laid, model, p));
            }
        }
        for stand in stands {
            for level in stand.levels {
                if let Some(model) = self.get(level.model) {
                    note(
                        model,
                        &gaze.stands(&model.laid, model.materials.len(), stand),
                    );
                }
            }
        }
        self.loader.ask(budget);
    }

    /// Lets a picture that was compressed in the background take the place of what is shown so far.
    fn improve(&mut self) {
        if self.loader.improve(&mut self.coming) {
            self.renew();
        }
    }

    /// Shows pictures as they are now.
    fn renew(&mut self) {
        for model in self.slots.iter_mut().filter_map(|slot| slot.model.as_mut()) {
            for look in model.materials.iter_mut().flatten() {
                self.loader.renew(look);
            }
        }
        self.graphs.unbind();
    }

    pub(super) fn replace(&mut self, id: ModelId, shelved: Shelved) {
        self.changes += 1;
        self.expect(&shelved);
        self.slots[id.slot as usize].model = Some(shelved);
        self.posed.retain(|p| p.model != id);
        self.subsets.retain(|p| p.model != id);
    }

    pub(super) fn remove(&mut self, id: ModelId) {
        if self.holds(id) {
            self.changes += 1;
            let slot = &mut self.slots[id.slot as usize];
            slot.model = None;
            slot.turn += 1;
            self.posed.retain(|p| p.model != id);
            self.subsets.retain(|p| p.model != id);
        }
    }

    /// What bounced light meets of the placed models, each with its tint and glow. What wears a
    /// material of nodes is by itself, all in one colour that can change at any time.
    pub(super) fn met(&mut self, placed: &[Placed]) -> Vec<Traced> {
        self.subsets.retain_mut(|piece| {
            piece.idle += 1;
            piece.idle < 8
        });
        let mut out = Vec::new();
        for p in placed.iter().filter(|p| p.visible) {
            let model = self.slots.get(p.model.slot as usize);
            let model = model.filter(|slot| slot.turn == p.model.turn);
            let Some(model) = model.and_then(|slot| slot.model.as_ref()) else {
                continue;
            };
            let Some(body) = &model.traced else {
                continue;
            };
            let joints = if p.joints.is_empty() {
                &model.rest
            } else {
                p.joints
            };
            let mut put = |body: &Body, tint: Vec3, glow: Vec3| {
                out.extend(body.limbs.iter().map(|limb| {
                    let [exact, transform] = limb.places(&p.transform, joints);
                    Traced {
                        shape: limb.shape.clone(),
                        transform,
                        lamps: limb.hangs.map(|_| exact),
                        tint: std::array::from_fn(|k| tint[k] * p.tint[k]),
                        glow: std::array::from_fn(|k| glow[k] + p.glow[k]),
                    }
                }));
            };
            // Materials that look alike are one piece.
            let mut groups: Vec<(Tone, Vec<u32>)> = Vec::new();
            for material in 0..model.materials.len() as u32 {
                let Some(dress) = dress_of(p.dresses, material) else {
                    continue;
                };
                let own = match self.graphs.shows_own(dress) {
                    true => body.tone(material),
                    false => Average::default(),
                };
                let Some(tone) = self.graphs.tone(dress, own) else {
                    continue;
                };
                let same = |(known, _): &&mut (Tone, Vec<u32>)| {
                    (known.of, known.sides, known.clear) == (tone.of, tone.sides, tone.clear)
                };
                match groups.iter_mut().find(same) {
                    Some((_, materials)) => materials.push(material),
                    None => groups.push((tone, vec![material])),
                }
            }
            if groups.is_empty() {
                put(body, [1.0; 3], [0.0; 3]);
                continue;
            }
            let dressed = |m: &u32| groups.iter().any(|(_, all)| all.contains(m));
            let rest: Vec<u32> = (0..model.materials.len() as u32)
                .filter(|material| !dressed(material))
                .collect();
            if let Some(rest) = subset(&mut self.subsets, p.model, body, rest, None) {
                put(&rest, [1.0; 3], [0.0; 3]);
            }
            for (tone, materials) in groups.into_iter().filter(|(tone, _)| !tone.clear) {
                let sides = Some(tone.sides);
                if let Some(some) = subset(&mut self.subsets, p.model, body, materials, sides) {
                    put(&some, tone.of.color, tone.of.glow);
                }
            }
        }
        out
    }

    /// The placed models that bend, for what they keep bounced light from.
    pub(super) fn figures(&self, view: &View, placed: &[Placed]) -> Figures {
        let standing = placed.iter().filter(|p| p.visible).filter_map(|p| {
            let model = self.get(p.model)?;
            let joints = match p.joints.is_empty() {
                true => &model.rest,
                false => p.joints,
            };
            Some(Standing {
                rods: &model.rods,
                transform: &p.transform,
                joints,
            })
        });
        Figures::around(view, standing)
    }

    /// What bounced light meets of a model.
    pub(super) fn traced(&self, model: ModelId) -> impl Iterator<Item = &Arc<Shape>> {
        let body = self.get(model).and_then(|model| model.traced.as_ref());
        let limbs = body.into_iter().flat_map(|body| &body.limbs);
        limbs.map(|limb| &limb.shape)
    }

    /// How many textures the models have between them.
    pub(super) fn textures(&self) -> usize {
        self.loader.textures()
    }

    /// What the placed models are made of: every part by itself, and then what hides things, with
    /// as many parts as possible in one.
    pub(super) fn gather(
        &mut self,
        ctx: &Arc<GpuContext>,
        placed: &[Placed],
        sight: &Sight,
        waits: bool,
    ) -> (Vec<Drawn>, Vec<Drawn>) {
        self.improve();
        self.graphs.begin(ctx, &self.loader, waits);
        if waits {
            let models = placed.iter().filter(|p| p.visible && !p.dresses.is_empty());
            let models = models.filter_map(|p| Some((p, self.slots.get(p.model.slot as usize)?)));
            let models = models.filter(|(p, slot)| slot.turn == p.model.turn);
            let models = models.filter_map(|(p, slot)| Some((p, slot.model.as_ref()?)));
            self.graphs.make_all(ctx, &self.loader, models);
        }
        // A pose may skip a few frames, such as when two views take turns. Old ones go before any is
        // handed out, because the parts below find theirs by its place in the list.
        self.posed.retain_mut(|posed| {
            posed.idle += 1;
            posed.idle < 8
        });
        let mut looks = Vec::with_capacity(placed.len());
        let mut known = Quick::default();
        if self.known.is_some() {
            known.reserve(placed.len());
        }
        for (of, p) in (0..).zip(placed).filter(|(_, p)| p.visible) {
            let posed = self.pose(ctx, p);
            let version = posed.map_or(0, |i| self.posed[i as usize].version);
            let moved = self.moved(p, version);
            if self.known.is_some() && p.key != 0 {
                let now = Known {
                    model: p.model,
                    transform: p.transform,
                    version,
                };
                known.insert(p.key, now);
            }
            let how = Stance {
                posed,
                version,
                moved,
                adds_up: self.known.is_some(),
                worn: self.worn(ctx, p),
            };
            looks.push((of, p, how));
        }
        if let Some(last) = &mut self.known {
            *last = known;
        }
        self.graphs.end(ctx, &self.loader);
        // A few threads share the rest, each some that lie side by side.
        let slots = &self.slots[..];
        let look = |some: &[(u32, &Placed, Stance)]| -> Share {
            let (mut parts, mut solids) = (Vec::new(), Vec::new());
            for (of, p, how) in some {
                let into = (Fineness::Seen(sight), &mut parts, &mut solids);
                shape(slots, (*of, p), how, into);
            }
            let mut kinds = Kinds::default();
            kinds.number(&mut parts);
            kinds.number(&mut solids);
            (parts, solids, kinds.all)
        };
        let share = looks.len().div_ceil(SHARES).max(SHARE);
        let shares = looks.chunks(share).collect();
        let all = threads::Pool::shared().map(shares, look);
        let mut kinds: Vec<What> = all.iter().flat_map(|share| &share.2).copied().collect();
        kinds.sort_unstable();
        kinds.dedup();
        let count = |of: fn(&Share) -> usize| all.iter().map(of).sum();
        let mut parts = Vec::with_capacity(count(|share| share.0.len()));
        let mut solids = Vec::with_capacity(count(|share| share.1.len()));
        for (some, solid, own) in all {
            let place = |what| kinds.partition_point(|kind| kind < what) as u32;
            let places: Vec<u32> = own.iter().map(place).collect();
            let known = |d: Drawn| Drawn {
                kind: places[d.kind as usize],
                ..d
            };
            parts.extend(some.into_iter().map(known));
            solids.extend(solid.into_iter().map(known));
        }
        (parts, solids)
    }

    /// Remembers from now on what moves, or forgets it.
    pub(super) fn set_follows(&mut self, follows: bool) {
        self.fresh |= follows != self.known.is_some();
        if follows {
            self.known.get_or_insert_default();
        } else {
            self.known = None;
        }
    }

    /// How something was in the last picture, if that was different.
    fn moved(&self, p: &Placed, version: u64) -> Option<Moved> {
        let was = self.known.as_ref()?.get(&p.key)?;
        if was.model != p.model || (was.transform == p.transform && was.version == version) {
            return None;
        }
        let posed = (self.posed.iter()).position(|posed| posed.version == was.version);
        Some(Moved {
            transform: was.transform,
            posed: posed.map(|at| at as u32),
        })
    }

    /// Adds what a model is made of that never moves.
    pub(super) fn plain_shape(
        &mut self,
        ctx: &GpuContext,
        (p, version): (&Placed, Option<usize>),
        parts: &mut Vec<Drawn>,
        solids: &mut Vec<Drawn>,
    ) {
        let posed = self.pose(ctx, p);
        let fineness = version.map_or(Fineness::Whole, Fineness::Version);
        let how = Stance {
            posed,
            version: posed.map_or(0, |i| self.posed[i as usize].version),
            moved: None,
            adds_up: self.known.is_some(),
            worn: self.worn(ctx, p),
        };
        shape(&self.slots, (0, p), &how, (fineness, parts, solids));
    }

    /// The materials made of nodes that it wears, for each of its parts, or none at all.
    fn worn(&mut self, ctx: &GpuContext, p: &Placed) -> Vec<Option<Worn>> {
        let model = model_of(&self.slots, p.model);
        match (p.dresses, model) {
            ([], _) | (_, None) => Vec::new(),
            (_, Some(model)) => self.graphs.wear(ctx, &self.loader, model, p),
        }
    }

    /// How far each simpler version of a model strays from it, in its own units.
    pub(super) fn strays(&self, id: ModelId) -> Vec<f32> {
        let model = self.get(id);
        model.map_or(Vec::new(), |m| m.levels.iter().map(|l| l.error).collect())
    }

    pub(super) fn parts(&self, id: ModelId) -> usize {
        self.get(id).map_or(0, |model| model.parts.len())
    }

    /// Has the pipelines made that draw these batches. [`Self::fit`] has those of the scene.
    pub(super) fn need(
        &self,
        (device, layouts): (&wgpu::Device, &Layouts),
        stage: Stage,
        all: &[Drawn],
        batches: &[ModelBatch],
    ) {
        if stage == Stage::Scene {
            return;
        }
        for batch in batches {
            let key = all[batch.drawn as usize].key;
            self.loader.pipelines().need(device, layouts, stage, key);
        }
    }

    /// The buffers of a model's pose, or `None` when it keeps the shape it was loaded with.
    fn pose(&mut self, ctx: &GpuContext, placed: &Placed) -> Option<u32> {
        let model = self.get(placed.model)?;
        let bending = model.bending.as_ref()?;
        let bends = |p: &Part| p.skinned || weights_of(p, placed.weights).iter().any(|w| *w != 0.0);
        if !model.parts.iter().any(bends) {
            return None;
        }
        let joints = if placed.joints.is_empty() {
            &model.rest
        } else {
            placed.joints
        };
        let mut pose: Vec<Vec4> = joints.as_flattened().to_vec();
        for part in &model.parts {
            let mut weights = weights_of(part, placed.weights).to_vec();
            weights.resize(part.geometry.targets.next_multiple_of(4) as usize, 0.0);
            pose.extend(weights.as_chunks::<4>().0);
        }
        // Copies of a model in one pose share it.
        let same = |p: &Posed| p.model == placed.model && p.pose == pose;
        if let Some(i) = self.posed.iter().position(same) {
            self.posed[i].idle = 0;
            return Some(i as u32);
        }
        // Where things were in the last picture still counts when pictures add up.
        let rests = u32::from(self.known.is_some());
        let free = |p: &Posed| p.model == placed.model && p.idle > rests;
        if let Some(i) = self.posed.iter().position(free) {
            let slot = &mut self.posed[i];
            ctx.queue.write_buffer(&slot.data, 0, cast_slice(&pose));
            (slot.pose, slot.idle, slot.changed) = (pose, 0, true);
            self.poses += 1;
            slot.version = self.poses;
            return Some(i as u32);
        }

        use wgpu::BufferUsages as Usage;
        let buffer = |label, size: u64, usage| {
            ctx.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size,
                usage,
                mapped_at_creation: false,
            })
        };
        let data = buffer(
            "pose",
            pose.len().max(1) as u64 * 16,
            Usage::STORAGE | Usage::COPY_DST,
        );
        ctx.queue.write_buffer(&data, 0, cast_slice(&pose));
        let shaped = Usage::STORAGE | Usage::VERTEX;
        let positions = buffer("posed positions", bending.vertices * 12, shaped);
        let frames = buffer("posed frames", bending.vertices * 8, shaped);
        let group = bind(
            &ctx.device,
            "pose",
            &self.bend_layout,
            &[
                wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &bending.jobs,
                    offset: 0,
                    size: wgpu::BufferSize::new(size_of::<Job>() as u64),
                }),
                model.positions.as_entire_binding(),
                model.frames.as_entire_binding(),
                bending.skin.as_entire_binding(),
                bending.deltas.as_entire_binding(),
                data.as_entire_binding(),
                positions.as_entire_binding(),
                frames.as_entire_binding(),
            ],
        );
        self.poses += 1;
        self.posed.push(Posed {
            version: self.poses,
            model: placed.model,
            pose,
            data,
            positions,
            frames,
            group,
            idle: 0,
            changed: true,
        });
        Some(self.posed.len() as u32 - 1)
    }

    /// Bends the vertices of every pose that is new or has changed.
    pub(super) fn bend(&mut self, encoder: &mut wgpu::CommandEncoder) {
        if !self.posed.iter().any(|p| p.changed) {
            return;
        }
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("pose"),
            timestamp_writes: None,
        });
        pass.set_pipeline(&self.bend);
        for posed in &mut self.posed {
            let slot = &self.slots[posed.model.slot as usize];
            let bending = slot.model.as_ref().and_then(|m| m.bending.as_ref());
            let (true, Some(bending)) = (posed.changed, bending) else {
                continue;
            };
            for (i, count) in bending.counts.iter().enumerate() {
                let at = i as u32 * size_of::<Job>() as u32;
                pass.set_bind_group(0, &posed.group, &[at]);
                pass.dispatch_workgroups(count.div_ceil(64), 1, 1);
            }
            posed.changed = false;
        }
    }

    /// Groups equal parts into instanced draws of `stage`, appending where they are to `stream`. `all`
    /// has to come from [`Models::gather`], which says what is equal.
    /// With `ordered` only neighbours are merged. What has a list of its triangles for `view` is drawn
    /// from that, by itself.
    pub(super) fn batch(
        &mut self,
        (device, layouts): (&wgpu::Device, &Layouts),
        (stage, view): (Stage, Option<usize>),
        all: &[Drawn],
        chosen: impl Iterator<Item = u32>,
        order: Order,
        stream: &mut Vec<Placement>,
    ) -> Vec<ModelBatch> {
        let mut chosen: Vec<u32> = chosen.collect();
        let grouped = !matches!(order, Order::AsGiven);
        if grouped {
            let place = |i: u32| {
                let d = &all[i as usize];
                (
                    (u64::from(d.kind) << 32) | u64::from(ordered(order.rank(d))),
                    i,
                )
            };
            let mut places: Vec<(u64, u32)> = chosen.iter().map(|i| place(*i)).collect();
            places.sort_by_key(|(place, _)| *place);
            chosen.clear();
            chosen.extend(places.iter().map(|(_, i)| *i));
        }
        let mut out: Vec<ModelBatch> = Vec::new();
        for i in chosen {
            let drawn = &all[i as usize];
            let at = stream.len() as u32;
            stream.push(drawn.placement);
            let list = view.and_then(|view| self.pieces.list(view, drawn));
            match out.last_mut() {
                Some(last)
                    if list.is_none()
                        && last.list.is_none()
                        && all[last.drawn as usize].kind == drawn.kind =>
                {
                    last.instances.end = at + 1;
                    last.others.push(i);
                }
                _ => {
                    // Those of the scene come from `fit`.
                    if stage != Stage::Scene {
                        self.loader
                            .pipelines()
                            .need(device, layouts, stage, drawn.key);
                    }
                    out.push(ModelBatch {
                        drawn: i,
                        others: Vec::new(),
                        list,
                        gate: None,
                        instances: at..at + 1,
                    });
                }
            }
        }
        if grouped && !matches!(order, Order::Alike) {
            let rank = |batch: &ModelBatch| order.rank(&all[batch.drawn as usize]);
            out.sort_by(|a, b| rank(a).total_cmp(&rank(b)));
        }
        out
    }

    /// Has the pipelines made that draw a picture which does without some things, and does `others`
    /// beside that. Where a general one is there, it draws until the better one is. Says whether some are
    /// missing, which never happens with `wait`.
    pub(super) fn fit<'a>(
        &mut self,
        (device, layouts): (&wgpu::Device, &Layouts),
        without: u32,
        all: impl Iterator<Item = &'a Drawn> + Clone,
        others: impl Iterator<Item = (When, Task)>,
        wait: bool,
    ) -> bool {
        if wait {
            self.tailor.wait();
        }
        let pipelines = self.loader.pipelines();
        pipelines.set_without(without);
        // With several models a pass would otherwise make one after the other.
        let mut now = Vec::new();
        if std::mem::take(&mut self.fresh) {
            let hiding = |d: &&Drawn| !d.blended && !d.through;
            let moving = self.known.is_some().then_some(Stage::Moved);
            for stage in [Stage::Depth, Stage::Shadow].into_iter().chain(moving) {
                let keys = all.clone().filter(hiding).map(|d| d.key);
                now.extend(pipelines.unmade(stage, keys));
            }
        }
        let missing = pipelines.unmade(Stage::Scene, all.map(|d| pipelines.fitted(d.key)));
        let (missing, later): (Vec<_>, Vec<_>) = (missing.into_iter())
            .partition(|(_, key)| wait || pipelines.like(Stage::Scene, *key).is_none());
        // The general one is for when the picture changes.
        let general = missing.iter().chain(&later).map(|(_, key)| key.general());
        self.owed.extend(general.filter(|_| !wait));
        now.extend(missing);
        let (mut urgent, mut soon, mut idle) = (Vec::new(), Vec::new(), Vec::new());
        for (when, job) in others {
            match when {
                When::Now => urgent.push(job),
                When::Soon if wait => urgent.push(job),
                When::Soon => soon.push(job),
                When::Later => idle.push(job),
            }
        }
        if !now.is_empty() || !urgent.is_empty() {
            threads::scope(|scope| {
                // The ground takes the longest, so that comes first.
                for job in urgent {
                    scope.spawn(job);
                }
                for (stage, key) in now {
                    scope.spawn(move || pipelines.need(device, layouts, stage, key));
                }
            });
        }
        if wait {
            return false;
        }
        let done = later.is_empty() && soon.is_empty();
        if self.tailor.busy() {
            return !done;
        }
        // Few at a time, because whoever leaves waits for them.
        let mut owed = Vec::new();
        while done && idle.is_empty() && owed.len() < OWED {
            let Some(key) = self.owed.pop_first() else {
                break;
            };
            if !pipelines.is_prepared(key) {
                owed.push(key);
            }
        }
        if done {
            soon = idle;
        }
        if later.is_empty() && soon.is_empty() && owed.is_empty() {
            return false;
        }
        let (pipelines, device, layouts) = (pipelines.clone(), device.clone(), layouts.clone());
        self.tailor.start(move || {
            threads::scope(|scope| {
                let (pipelines, device, layouts) = (&pipelines, &device, &layouts);
                for (stage, key) in later {
                    scope.spawn(move || pipelines.need(device, layouts, stage, key));
                }
                for job in soon {
                    scope.spawn(job);
                }
                for key in owed {
                    scope.spawn(move || pipelines.prepare(device, layouts, key));
                }
            });
        });
        !done
    }

    /// Sets everything but the bind groups that all models share.
    pub(super) fn draw(
        &self,
        pass: &mut wgpu::RenderPass,
        stage: Stage,
        all: &[Drawn],
        batches: &[ModelBatch],
        from: From,
    ) {
        let From {
            placements,
            lists,
            revealed,
        } = from;
        pass.set_vertex_buffer(3, placements.slice(..));
        // Each of these costs time here and in the driver, so only what is different is set.
        let (mut with, mut pipeline) = (None, None::<wgpu::RenderPipeline>);
        let (mut shape, mut indexed, mut looks) = (None, None, None);
        // Whether the places are bound from the first one on.
        let mut plain = true;
        for b in batches {
            if revealed && b.list.is_none() && b.gate.is_none() {
                continue;
            }
            let d = &all[b.drawn as usize];
            let Some(model) = &self.slots[d.slot as usize].model else {
                continue;
            };
            let part = &model.parts[d.part as usize];
            let Some(look) = &model.materials[part.material] else {
                continue;
            };
            if with != Some(d.key) {
                let pipelines = self.loader.pipelines();
                let next = pipelines.like(stage, pipelines.fitted(d.key));
                // Not every key makes a difference to every stage.
                if next != pipeline {
                    if let Some(next) = &next {
                        pass.set_pipeline(next);
                    }
                    pipeline = next;
                    // Another one can have other groups.
                    looks = None;
                }
                with = Some(d.key);
            }
            if pipeline.is_none() {
                continue;
            }
            if shape != Some((d.slot, d.posed)) {
                let (positions, frames) = match d.posed {
                    Some(i) => {
                        let posed = &self.posed[i as usize];
                        (&posed.positions, &posed.frames)
                    }
                    None => (&model.positions, &model.frames),
                };
                pass.set_vertex_buffer(0, positions.slice(..));
                pass.set_vertex_buffer(1, frames.slice(..));
                pass.set_vertex_buffer(2, model.looks.slice(..));
                shape = Some((d.slot, d.posed));
            }
            if b.list.is_none() && indexed != Some(d.slot) {
                pass.set_index_buffer(model.indices.slice(..), wgpu::IndexFormat::Uint32);
                indexed = Some(d.slot);
            }
            if looks != Some((d.slot, part.material, d.dress)) {
                // The passes for depth leave out what does not shape it.
                let dress = d.dress.filter(|_| {
                    matches!(stage, Stage::Scene | Stage::Wire | Stage::Glance)
                        || d.key.graph.shapes
                });
                match (stage, &look.bound.holes, dress) {
                    (_, _, Some(dress)) => self.graphs.set(pass, stage, dress),
                    (Stage::Scene | Stage::Wire | Stage::Glance, ..) => {
                        pass.set_bind_group(2, &look.bound.group, &[])
                    }
                    (_, Some(holes), _) => pass.set_bind_group(1, holes, &[]),
                    (_, None, _) => {}
                }
                looks = Some((d.slot, part.material, d.dress));
            }
            if let Some(list) = b.list {
                // Not every card can begin with another instance than the first here.
                let own = u64::from(b.instances.start) * size_of::<Placement>() as u64;
                pass.set_vertex_buffer(3, placements.slice(own..));
                self.pieces.draw(pass, list, revealed);
                // They have indices of their own.
                (indexed, plain) = (None, false);
                continue;
            }
            if let (Some(gate), Some(lists)) = (b.gate, lists) {
                let (mut list, mut first) = (gate.list, gate.first);
                if revealed {
                    list += lists.revealed.list;
                    first += lists.revealed.first;
                }
                let first = u64::from(first) * size_of::<Placement>() as u64;
                pass.set_vertex_buffer(3, lists.shown.slice(first..));
                pass.draw_indexed_indirect(lists.lists, u64::from(list) * LIST_BYTES);
                plain = false;
                continue;
            }
            if !plain {
                pass.set_vertex_buffer(3, placements.slice(..));
                plain = true;
            }
            let indices = d.first_index..d.first_index + d.indices;
            pass.draw_indexed(indices, 0, b.instances.clone());
        }
    }

    /// Where the triangles at each joint of a part are, and names that change when the joint moves. A triangle at
    /// several of them is with each. Nothing for what does not bend, or bends in other ways too.
    pub(super) fn joints(&self, d: &Drawn, placed: &[Placed]) -> Vec<(u64, (Vec3, f32))> {
        let p = &placed[d.of as usize];
        let model = self.slots[d.slot as usize].model.as_ref();
        let parts = model.map_or(&[][..], |model| {
            &model.parts[d.part as usize..][..d.parts as usize]
        });
        let bends =
            |part: &Part| part.skinned && weights_of(part, p.weights).iter().all(|w| *w == 0.0);
        if d.posed.is_none() || d.dress.is_some() || p.joints.is_empty() || !parts.iter().all(bends)
        {
            return Vec::new();
        }
        let grow = stretch(&p.transform);
        let mut whole = Mixed::default();
        (p.model, d.first_index, d.indices, d.stamp).hash(&mut whole);
        whole.write(cast_slice(p.transform.as_flattened()));
        let whole = whole.finish();
        let put = |joint: u32, center: Vec3, radius: f32| {
            let rows = &p.joints[joint as usize];
            let center = moved(&p.transform, moved(rows, center));
            (center, radius * stretch(rows) * grow)
        };
        let mut out = Vec::new();
        for part in parts {
            let mut seams = part.geometry.seams.iter().peekable();
            for &(joint, center, radius) in &part.geometry.joints {
                let mut hash = Mixed::default();
                (whole, out.len()).hash(&mut hash);
                hash.write(cast_slice(p.joints[joint as usize].as_flattened()));
                // What hangs on two joints is somewhere between where each of them would have it.
                let mut ball = put(joint, center, radius);
                while let Some(&([_, other], center, radius)) =
                    seams.next_if(|(joints, ..)| joints[0] == joint)
                {
                    ball = around_both(ball, put(other, center, radius));
                }
                out.push((hash.finish(), ball));
            }
        }
        out
    }

    /// Groups those of the parts that have moved and are in view, and appends where they are and where
    /// they were to `stream`.
    pub(super) fn movers(
        &self,
        (device, layouts): (&wgpu::Device, &Layouts),
        all: &[Drawn],
        chosen: impl Iterator<Item = u32>,
        stream: &mut Vec<Placement>,
    ) -> Vec<MovedBatch> {
        let same = |at: u32| {
            let d = &all[at as usize];
            let before = d.moved.and_then(|was| was.posed);
            // What the picture has from a list has the same triangles here.
            let list = self.pieces.list(0, d);
            (
                (d.key.faces, d.key.graph, d.dress),
                d.slot,
                d.part,
                list,
                d.first_index,
                d.posed,
                before,
            )
        };
        let mut chosen: Vec<u32> = chosen.collect();
        chosen.sort_by_key(|at| same(*at));
        let mut out = Vec::new();
        for run in chosen.chunk_by(|a, b| same(*a) == same(*b)) {
            let key = all[run[0] as usize].key;
            (self.loader.pipelines()).need(device, layouts, Stage::Moved, key);
            let first = stream.len() as u32;
            let run_of = || run.iter().map(|at| &all[*at as usize]);
            stream.extend(run_of().map(|d| d.placement));
            let before = stream.len() as u32;
            stream.extend(run_of().map(|d| {
                let was = d.moved.map_or(d.placement.transform, |was| was.transform);
                Placement::new(was, [0; 4], [0; 4])
            }));
            out.push(MovedBatch {
                drawn: run[0],
                list: self.pieces.list(0, &all[run[0] as usize]),
                instances: first..before,
                before,
            });
        }
        out
    }

    /// The same for copies that only wind moves.
    pub(super) fn swayers(
        &self,
        gpu: (&wgpu::Device, &Layouts),
        all: &[Drawn],
        batches: &[ModelBatch],
    ) -> Vec<MovedBatch> {
        self.need(gpu, Stage::Moved, all, batches);
        let still = |b: &ModelBatch| MovedBatch {
            drawn: b.drawn,
            list: None,
            instances: b.instances.clone(),
            before: b.instances.start,
        };
        batches.iter().map(still).collect()
    }

    /// Draws how far things have come. All they share is bound already.
    pub(super) fn draw_moved(
        &self,
        pass: &mut wgpu::RenderPass,
        all: &[Drawn],
        batches: &[MovedBatch],
        placements: &wgpu::Buffer,
    ) {
        let pipelines = self.loader.pipelines();
        let from =
            |place: u32| placements.slice(u64::from(place) * size_of::<Placement>() as u64..);
        for b in batches {
            let d = &all[b.drawn as usize];
            let model = &self.slots[d.slot as usize].model;
            let (Some(model), Some(pipeline)) = (model, pipelines.get(Stage::Moved, d.key)) else {
                continue;
            };
            let positions = |posed: Option<u32>| match posed {
                Some(i) => self.posed[i as usize].positions.slice(..),
                None => model.positions.slice(..),
            };
            pass.set_pipeline(&pipeline);
            pass.set_vertex_buffer(0, positions(d.posed));
            pass.set_vertex_buffer(1, positions(d.moved.map_or(d.posed, |was| was.posed)));
            // Not every card can begin with another instance than the first in a list.
            let first = b.list.map_or(0, |_| b.instances.start);
            pass.set_vertex_buffer(2, from(first));
            // So that each is next to where it was.
            pass.set_vertex_buffer(3, from(first + b.before - b.instances.start));
            if let Some(dress) = d.dress.filter(|_| d.key.graph.shapes) {
                let frames = d
                    .posed
                    .map_or(&model.frames, |i| &self.posed[i as usize].frames);
                pass.set_vertex_buffer(4, frames.slice(..));
                pass.set_vertex_buffer(5, model.looks.slice(..));
                self.graphs.set(pass, Stage::Moved, dress);
            }
            if let Some(list) = b.list {
                self.pieces.draw(pass, list, false);
                continue;
            }
            pass.set_index_buffer(model.indices.slice(..), wgpu::IndexFormat::Uint32);
            let indices = d.first_index..d.first_index + d.indices;
            pass.draw_indexed(indices, 0, b.instances.clone());
        }
    }

    /// Finds out what the lists of large models have for these views, see [`Pieces::plan`].
    pub(super) fn plan(
        &mut self,
        ctx: &GpuContext,
        sight: &Sight,
        parts: &[Drawn],
        views: &[Sought],
        hiding: (&wgpu::Buffer, bool),
    ) {
        let slots = &self.slots;
        let find = |slot: u32| slots[slot as usize].model.as_ref()?.fine.as_ref();
        self.pieces.plan(ctx, sight, parts, views, hiding, find);
    }

    /// Has the lists written.
    pub(super) fn choose(&self, encoder: &mut wgpu::CommandEncoder, stamps: Stamps) {
        let find = |slot: u32| self.slots[slot as usize].model.as_ref()?.fine.as_ref();
        self.pieces.run(encoder, stamps, find);
    }

    /// Has what the last picture hides and this one does not added to them.
    pub(super) fn reveal(&self, encoder: &mut wgpu::CommandEncoder, stamps: Stamps) {
        let find = |slot: u32| self.slots[slot as usize].model.as_ref()?.fine.as_ref();
        self.pieces.reveal(encoder, stamps, find);
    }

    pub(super) fn submitted(&self) {
        self.pieces.submitted();
    }

    /// How many of the last picture were hidden, as far as is known.
    pub(super) const fn hidden(&self) -> u64 {
        self.pieces.hidden
    }

    /// How many triangles the last picture had from the lists, as far as is known.
    pub(super) const fn chosen(&self) -> u64 {
        self.pieces.triangles
    }

    /// Those of a list are not among them.
    pub(super) fn triangles(all: &[Drawn], batch: &ModelBatch) -> u64 {
        if batch.list.is_some() {
            return 0;
        }
        let count = all[batch.drawn as usize].indices / 3;
        u64::from(count) * batch.instances.len() as u64
    }

    pub(super) const fn pipelines(&self) -> &ModelPipelines {
        self.loader.pipelines()
    }

    pub(super) const fn loader(&self) -> &ModelLoader {
        &self.loader
    }
}

pub(super) fn weights_of<'a>(part: &'a Part, given: &'a [f32]) -> &'a [f32] {
    if given.is_empty() {
        &part.weights
    } else {
        &given[part.first_weight..][..part.geometry.targets as usize]
    }
}

pub(super) fn key_of(look: &Look, part: &Part, mirrored: bool) -> ModelKey {
    let guided = look.features & (feature::RELIEF | feature::GRAIN | feature::COAT) != 0;
    let tangents = if part.geometry.tangents && guided {
        feature::TANGENTS
    } else {
        0
    };
    let twins = if part.geometry.twins {
        feature::TWINS
    } else {
        0
    };
    ModelKey {
        features: look.features | tangents | twins,
        without: 0,
        cut: look.cut,
        faces: Faces {
            both: look.both_sides || part.geometry.twins,
            mirrored,
        },
        graph: GraphKey::default(),
    }
}

/// The smallest sphere around two.
pub(super) fn join((a, ra): (Vec3, f32), (b, rb): (Vec3, f32)) -> (Vec3, f32) {
    let gap = super::sub(b, a);
    let far = super::dot(gap, gap).sqrt();
    if far + rb <= ra {
        return (a, ra);
    }
    if far + ra <= rb {
        return (b, rb);
    }
    let radius = 0.5 * (far + ra + rb);
    let share = (radius - ra) / far;
    (std::array::from_fn(|k| a[k] + gap[k] * share), radius)
}

/// `flat` says that it is on a picture of something that is not.
pub(super) fn pack_finish(m: &GlbMaterial, flat: bool) -> (PackedFinish, u32) {
    let with = |[x, y, z]: Vec3, w: f32| [x, y, z, w];
    let mut features = 0;
    let mut need = |feature: u32, used: bool| {
        if used {
            features |= feature;
        }
    };
    need(feature::RELIEF, m.normal_texture.is_some());
    need(feature::BLENDED, m.alpha_mode == GlbAlphaMode::Blend);
    need(feature::UNLIT, m.unlit);
    need(feature::FLAT, flat);
    let coat = m.clearcoat.unwrap_or_default();
    need(feature::COAT, coat.factor > 0.0);
    let sheen = m.sheen.unwrap_or_default();
    need(feature::SHEEN, sheen.color != [0.0; 3]);
    let grain = m.anisotropy.unwrap_or_default();
    need(feature::GRAIN, grain.strength != 0.0);
    let film = m.iridescence.filter(|f| f.factor > 0.0);
    need(feature::FILM, film.is_some());
    let film = film.map_or([0.0; 4], |f| {
        [f.factor, f.ior, f.thickness[0], f.thickness[1]]
    });
    let through = m.transmission.unwrap_or_default();
    need(feature::THROUGH, through.factor > 0.0);

    let leaf = m.diffuse_transmission.filter(|l| l.factor > 0.0);
    need(feature::LEAF, leaf.is_some());
    let maps = maps_of(m);
    // What light does to it makes no difference to one without any.
    let lit = |map: usize| maps[map].is_some() && !m.unlit;
    need(feature::METAL_ROUGH, lit(1));
    need(feature::OCCLUSION, lit(3) && m.occlusion_strength > 0.0);
    let glows = m.emissive_strength > 0.0 && m.emissive_factor.iter().any(|c| *c > 0.0);
    need(feature::EMISSIVE, maps[4].is_some() && glows);
    need(feature::SPECULAR, lit(5));
    need(feature::SPECULAR_COLOR, lit(6));

    // An index of zero stands for a mirror, whatever the angle.
    let head_on = if m.ior == 0.0 {
        1.0
    } else {
        ((m.ior - 1.0) / (m.ior + 1.0)).powi(2)
    };
    let (factor, tint) = m.specular.map_or((1.0, [1.0; 3]), |s| (s.factor, s.color));
    let absorbed = m.volume.map_or([0.0; 3], |v| {
        let color = v.attenuation_color;
        color.map(|c| -c.clamp(1e-5, 1.0).ln() / v.attenuation_distance.max(1e-6))
    });
    let (sin, cos) = grain.rotation.sin_cos();
    let relief = if coat.normal_texture.is_some() {
        coat.normal_scale
    } else {
        0.0
    };
    let mut out: PackedFinish = [[0.0; 4]; 50];
    out[..11].copy_from_slice(&[
        m.base_color_factor,
        with(
            m.emissive_factor.map(|c| c * m.emissive_strength),
            // Nothing else has holes.
            if m.alpha_mode == GlbAlphaMode::Mask {
                m.alpha_cutoff
            } else {
                0.0
            },
        ),
        [
            m.metallic_factor,
            m.roughness_factor,
            m.normal_scale,
            if m.occlusion_texture.is_some() {
                m.occlusion_strength
            } else {
                0.0
            },
        ],
        with(tint.map(|c| c * head_on), factor),
        with(absorbed, through.factor),
        [
            m.volume.map_or(0.0, |v| v.thickness),
            m.ior.max(1.0),
            0.0,
            0.0,
        ],
        [coat.factor, coat.roughness, relief, 0.0],
        with(sheen.color, sheen.roughness),
        [
            grain.strength,
            cos,
            sin,
            f32::from(u8::from(grain.texture.is_some())),
        ],
        film,
        with(
            leaf.map_or([0.0; 3], |l| l.color),
            leaf.map_or(0.0, |l| l.factor),
        ),
    ]);
    for (i, map) in maps.iter().enumerate() {
        let t = map.map(|m| m.transform).unwrap_or_default();
        let (s, c) = t.rotation.sin_cos();
        let second = f32::from(u8::from(map.is_some_and(|m| m.tex_coord == 1)));
        out[12 + i * 2] = [c * t.scale[0], s * t.scale[1], t.offset[0], second];
        out[13 + i * 2] = [-s * t.scale[0], c * t.scale[1], t.offset[1], 0.0];
    }
    (out, features)
}

#[cfg(test)]
mod tests {
    use super::*;
    use scene::gltf::{GlbTextureInfo, GlbTextureTransform};

    #[test]
    fn joined_spheres_hold_both() {
        let a = ([0.0, 0.0, 0.0], 1.0);
        assert_eq!(join(a, ([4.0, 0.0, 0.0], 1.0)), ([2.0, 0.0, 0.0], 3.0));
        assert_eq!(join(a, ([0.5, 0.0, 0.0], 0.2)), a);
        let large = ([1.0, 0.0, 0.0], 5.0);
        assert_eq!(join(a, large), large);
    }

    #[test]
    fn ordered_numbers_are_in_the_order_of_what_they_stand_for() {
        let all = [
            f32::NEG_INFINITY,
            -8.5,
            -1e-40,
            -0.0,
            0.0,
            1e-40,
            0.5,
            7.0,
            f32::INFINITY,
            f32::NAN,
        ];
        assert!(all.is_sorted_by(|a, b| ordered(*a) < ordered(*b) && a.total_cmp(b).is_lt()));
    }

    #[test]
    fn plain_materials_need_no_extra_features() {
        let (packed, features) = pack_finish(&GlbMaterial::default(), false);
        assert_eq!(features, 0);
        // Four per cent, as every reference renderer has it.
        assert!((packed[3][0] - 0.04).abs() < 1e-6);
        let glass = GlbMaterial {
            transmission: Some(scene::gltf::GlbTransmission {
                factor: 1.0,
                texture: None,
            }),
            ..GlbMaterial::default()
        };
        assert_eq!(pack_finish(&glass, false).1, feature::THROUGH);
        // Only maps that make a difference have to be read.
        let map = Some(GlbTextureInfo {
            index: 0,
            tex_coord: 0,
            transform: GlbTextureTransform::default(),
        });
        let mapped = GlbMaterial {
            metallic_roughness_texture: map,
            emissive_texture: map,
            emissive_factor: [0.0; 3],
            ..GlbMaterial::default()
        };
        assert_eq!(pack_finish(&mapped, false).1, feature::METAL_ROUGH);
        let lit = GlbMaterial {
            emissive_factor: [0.5; 3],
            unlit: true,
            ..mapped
        };
        let features = pack_finish(&lit, false).1;
        assert_eq!(features, feature::UNLIT | feature::EMISSIVE);
    }
}
