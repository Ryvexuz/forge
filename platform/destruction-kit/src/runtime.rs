//! Breakable objects in a physics world. An unbroken object is one body; as
//! bonds break it becomes one body per cluster still joined, and only clusters
//! that reach an anchor stay where they are.
//!
//! Call [`Destruction::update`] after every [`World::step`]. Everything is
//! walked in id order, so the same calls give the same result.

mod follow;
mod state;

pub use follow::{Marks, Told};

use crate::fracture::Bond;
use crate::mass_props::{MassProps, merge_all};
use crate::material::Breakable;
use crate::stress::{Check, Joint, Node, Six};
use crate::support_graph::SupportGraph;
use foundation::mat::Mat3;
use foundation::quat::Quat;
use foundation::transform::Transform;
use foundation::vec::{DVec3, Vec3};
use game_physics::{
    BodySpec, BodyType, ContactEvent, Error, Id, Layer, MassFrame, ReadyShape, Shape, World,
};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ops::Range;
use std::sync::Arc;

/// A contact closing slower than this, in metres per second, is a push, not a
/// blow. Without it the weight of what rests on a new break counts as an impact
/// every time the pieces are rebuilt, and one chip brings a whole wall down.
const IMPACT_SPEED: f32 = 0.5;

/// How still small debris must be to sleep, and for how long. A pile of ten
/// thousand did not fall asleep in ten seconds at the physics world's own
/// values.
const SMALL_SLEEP_SPEED: f32 = 0.2;
const SMALL_SLEEP_AFTER: f32 = 0.3;

/// Faded debris taken from the physics world in one update. All the pieces of
/// one blow come of age together, and taking a thousand at once is a hitch.
const FADED_AT_ONCE: usize = 64;

/// How much debris to keep.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Limits {
    /// Loose bodies at most. Beyond it the smallest, then oldest, go at once.
    pub max_loose: usize,
    /// A loose cluster under this share of its object's volume is debris.
    pub debris_share: f32,
    /// Debris older than this fades out, in seconds. Infinite keeps it.
    pub lifetime: f32,
    /// Debris further than this from the viewer fades out.
    pub distance: f32,
    /// How long fading takes, in seconds.
    pub fade: f32,
    /// A broken-off cluster whose volume is under that of a cube this wide,
    /// in metres, is small debris. A single small piece collides as a box of
    /// its own volume and small debris comes to rest sooner, which is what
    /// lets a large pile fall asleep. 0 turns all of this off.
    pub small_size: f32,
    /// Small debris older than this fades out, in seconds. Infinite keeps it.
    pub small_lifetime: f32,
    /// Puts debris on this layer instead of its material's. A layer matrix
    /// that keeps the layer from colliding with itself makes rubble far
    /// cheaper: small pieces then meet only the world and large chunks.
    pub debris_layer: Option<Layer>,
    /// The same for small debris, which need not stop a character.
    pub small_layer: Option<Layer>,
    /// The most work one update spends on whether standing objects can carry
    /// their weight, counted in joints and pieces passed over. A larger
    /// structure is worked out over several updates. Counted, not timed, so
    /// that every machine breaks the same thing in the same update.
    pub load_work: usize,
    /// The most new bodies one update makes of bodies that have come apart.
    /// What is over it waits whole, still shown and collided with as before,
    /// and comes apart in later updates, so that many walls blown at once do
    /// not all start moving in one step. A loose body of more pieces than this
    /// comes apart in one go, in an update of its own.
    pub release: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_loose: 2000,
            debris_share: 0.02,
            lifetime: 30.0,
            distance: 150.0,
            fade: 1.0,
            small_size: 0.25,
            small_lifetime: 10.0,
            debris_layer: None,
            small_layer: None,
            // 3 to 5 ms on a laptop core of the 2020s.
            load_work: 60_000,
            release: 1000,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cause {
    Impact,
    Blast,
    Script,
    /// It could not carry its own weight.
    Load,
}

/// One bond giving way: where to put dust and small debris.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BreakEvent {
    pub object: u64,
    /// Middle of the face that came apart, in the world.
    pub position: Vec3,
    pub normal: Vec3,
    /// Square metres.
    pub area: f32,
    /// How fast that place was moving, or was blown, in metres per second.
    pub speed: f32,
    pub cause: Cause,
}

/// All that broke in one object in one step, for one sound.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SoundEvent {
    pub object: u64,
    /// Middle of what broke, weighted by area.
    pub position: Vec3,
    /// Newton seconds behind it.
    pub strength: f32,
    pub area: f32,
    pub cause: Cause,
}

/// What to draw for one body.
#[derive(Debug, Clone, PartialEq)]
pub struct ClusterView<'a> {
    pub body: Id,
    pub object: u64,
    /// The first of the object's chunks in it, which tells it from the others.
    pub chunk: usize,
    /// How many chunks are in it. What stands keeps its body while it loses some.
    pub chunks: usize,
    /// The fewest pieces whose meshes together are this cluster.
    pub pieces: &'a [usize],
    /// Turns and moves the pieces' meshes into the world.
    pub transform: Transform,
    pub anchored: bool,
    /// It goes where [`Destruction::guide`] sends it.
    pub guided: bool,
    /// 1 until it fades out.
    pub opacity: f32,
}

struct Object {
    asset: Arc<Breakable>,
    /// Over the pieces that have no children, in order of piece.
    graph: SupportGraph,
    chunks: Vec<usize>,
    bonds: Vec<Bond>,
    /// Bonds on each chunk, with the chunk at the other end.
    links: Vec<Vec<(usize, usize)>>,
    volume: f64,
    /// Pieces without children under each piece.
    leaves: Vec<usize>,
    /// For one that only does what it is told: what it has been told is gone.
    gone: Marks,
    /// How far each chunk gave when its load was last worked out.
    give: Vec<Six>,
    /// If it only does what it is told: the first chunks of the clusters that
    /// are moved from outside.
    guided: Option<BTreeSet<usize>>,
    /// The collision shapes of each piece's hulls, built once per asset.
    shapes: Arc<Vec<Vec<Shape>>>,
}

/// A load check under way.
enum Pending {
    /// The blocks and joints are still being gathered.
    Gathering(Box<Gather>),
    Solving {
        check: Box<Check>,
        /// The bond behind each of its joints.
        bonds: Vec<usize>,
    },
}

/// What a check is made of, gathered a chunk at a time: first every block,
/// then the joints between them.
struct Gather {
    /// Gravity in the object's own space.
    down: DVec3,
    /// The block of each chunk, `usize::MAX` for chunks not in the cluster.
    node_of: Vec<usize>,
    nodes: Vec<Node>,
    joints: Vec<Joint>,
    bonds: Vec<usize>,
    /// Chunks done, over both passes.
    done: usize,
}

struct Cluster {
    object: u64,
    /// Chunks, ascending.
    chunks: Vec<usize>,
    pieces: Vec<usize>,
    anchored: bool,
    /// Moved from outside, as something kinematic.
    guided: bool,
    /// For a standing cluster, which parts of its body are each chunk's.
    standing: Option<BTreeMap<usize, Range<usize>>>,
    mass: MassProps,
    age: f32,
    /// Opacity once fading.
    fading: Option<f32>,
}

#[derive(Clone, Copy)]
struct Blow {
    /// Only this body, or whatever is near.
    body: Option<Id>,
    object: Option<u64>,
    at: Vec3,
    impulse: f32,
    reach: Option<f32>,
    cause: Cause,
}

#[derive(Clone, Copy)]
struct Push {
    at: Vec3,
    radius: f32,
    speed: f32,
}

impl Push {
    /// The velocity of what had `velocity` before the push, and is as heavy as `mass` says at `there`.
    ///
    /// A blast presses on faces, so a flat shard goes the way of its broad side more than away from the
    /// middle. Thrown straight away from there the shards of a wall would press against each other along the
    /// wall, and friction would hold them in it.
    fn throws(&self, mass: &MassProps, there: &Transform, velocity: Vec3) -> Vec3 {
        let out = sub(to_world(there, DVec3::from_array(mass.centroid)), self.at);
        let distance = length(out);
        if distance >= self.radius || distance <= 1e-6 {
            return velocity;
        }
        let way = pressed(mass, there.rotation, scale(out, 1.0 / distance));
        let speed = self.speed * (1.0 - distance / self.radius);
        add(velocity, scale(way, speed))
    }
}

/// Where pressure that comes along `out` moves a box that is as hard to turn as `mass` says: each side
/// takes as much of it as it is large and looks towards it.
fn pressed(mass: &MassProps, turn: Quat, out: Vec3) -> Vec3 {
    let [x, y, z] = mass.principal_moments;
    // Six times the square of each edge, but for the mass.
    let edge = |other: f64, another: f64, own: f64| (other + another - own).max(0.0).sqrt();
    let edges = [edge(y, z, x), edge(z, x, y), edge(x, y, z)];
    let sides = [
        edges[1] * edges[2],
        edges[2] * edges[0],
        edges[0] * edges[1],
    ];
    let mut way = Vec3::ZERO;
    for (i, side) in sides.into_iter().enumerate() {
        let axis = mass.principal_axes.map(|row| row[i] as f32);
        let axis = turn.rotate_vec(Vec3::from_array(axis));
        way += axis * (axis.dot(out) * side as f32);
    }
    way.try_normalize_scaled().unwrap_or(out)
}

/// A bond that broke this step.
struct Broken {
    object: u64,
    bond: usize,
    impulse: f64,
    speed: f32,
    cause: Cause,
}

pub struct Destruction {
    pub limits: Limits,
    objects: BTreeMap<u64, Object>,
    clusters: BTreeMap<Id, Cluster>,
    next: Id,
    viewer: Option<Vec3>,
    blows: Vec<Blow>,
    pushes: Vec<Push>,
    /// Bodies whose bonds have broken and which are not apart yet, each with
    /// the pushes that its pieces are still to get, and the order they go in.
    waiting: BTreeMap<Id, Vec<Push>>,
    order: VecDeque<Id>,
    /// New bodies made of bodies that came apart, since the last update ended.
    released: usize,
    /// Objects of which a body came apart in the last update.
    apart: BTreeSet<u64>,
    /// Bonds broken by name, waiting for the next update.
    cuts: Vec<(u64, usize)>,
    /// Anchored bodies whose joints should be checked against their weight.
    unchecked: BTreeSet<Id>,
    checks: BTreeMap<Id, Pending>,
    breaks: Vec<BreakEvent>,
    sounds: Vec<SoundEvent>,
    removed: Vec<(u64, Id)>,
}

fn single(v: DVec3) -> Vec3 {
    Vec3::new(v.x as f32, v.y as f32, v.z as f32)
}

fn wide(v: Vec3) -> DVec3 {
    DVec3::new(v.x.into(), v.y.into(), v.z.into())
}

impl Gather {
    /// The block for chunk `c`, the `n`th of the cluster.
    fn add_block(&mut self, object: &Object, n: usize, c: usize) {
        self.node_of[c] = n;
        let piece = object.chunks[c];
        let mass = &object.asset.shape.pieces[piece].mass;
        self.nodes.push(Node {
            at: DVec3::from_array(mass.centroid),
            load: self.down * mass.mass,
            fixed: object.asset.is_anchored(piece),
        });
    }

    /// The joints from chunk `c`, block `n`, to those after it.
    fn add_joints(&mut self, object: &Object, n: usize, c: usize) {
        for &(bond, other) in &object.links[c] {
            let m = self.node_of[other];
            if other < c || m == usize::MAX || object.graph.is_broken(bond) {
                continue;
            }
            let shared = &object.bonds[bond];
            let forward = shared.a == object.chunks[c];
            self.joints.push(Joint {
                a: n,
                b: m,
                at: shared.centre,
                normal: if forward {
                    shared.normal
                } else {
                    -shared.normal
                },
                area: shared.area,
            });
            self.bonds.push(bond);
        }
    }
}

impl Limits {
    /// Whether these loose chunks are small debris. An object that is still
    /// whole is not debris, however small.
    fn is_small(&self, object: &Object, chunks: &[usize], mass: &MassProps) -> bool {
        chunks.len() < object.chunks.len()
            && mass.volume < f64::from(self.small_size.max(0.0)).powi(3)
    }
}

/// The size and middle of a box standing for a piece: the box around its hull,
/// shrunk to the piece's own volume so that neighbours do not start inside each
/// other. None if physics would not take so thin a box.
fn box_of(hull: &[Vec3], volume: f64) -> Option<(Vec3, Vec3)> {
    let first = *hull.first()?;
    let (mut low, mut high) = (first, first);
    for p in hull {
        low = Vec3::new(low.x.min(p.x), low.y.min(p.y), low.z.min(p.z));
        high = Vec3::new(high.x.max(p.x), high.y.max(p.y), high.z.max(p.z));
    }
    let around = sub(high, low);
    let shrink = (volume as f32 / (around.x * around.y * around.z))
        .cbrt()
        .min(1.0);
    let size = scale(around, shrink);
    Shape::Box(size)
        .is_usable()
        .then(|| (size, scale(add(low, high), 0.5)))
}

fn add(a: Vec3, b: Vec3) -> Vec3 {
    Vec3::new(a.x + b.x, a.y + b.y, a.z + b.z)
}

fn sub(a: Vec3, b: Vec3) -> Vec3 {
    Vec3::new(a.x - b.x, a.y - b.y, a.z - b.z)
}

fn scale(a: Vec3, s: f32) -> Vec3 {
    Vec3::new(a.x * s, a.y * s, a.z * s)
}

fn length(a: Vec3) -> f32 {
    (a.x * a.x + a.y * a.y + a.z * a.z).sqrt()
}

fn to_world(t: &Transform, local: DVec3) -> Vec3 {
    add(t.translation, t.rotation.rotate_vec(single(local)))
}

fn mass_frame(mass: &MassProps) -> MassFrame {
    let r = mass.principal_axes;
    let column = |j: usize| Vec3::new(r[0][j] as f32, r[1][j] as f32, r[2][j] as f32);
    let [x, y, z] = mass.principal_moments;
    MassFrame {
        centre: single(DVec3::from_array(mass.centroid)),
        moments: Vec3::new(
            (x as f32).max(f32::MIN_POSITIVE),
            (y as f32).max(f32::MIN_POSITIVE),
            (z as f32).max(f32::MIN_POSITIVE),
        ),
        axes: Quat::from_mat3(Mat3 {
            cols: [column(0), column(1), column(2)],
        }),
    }
}

impl Object {
    fn mass(&self, chunks: &[usize]) -> MassProps {
        let pieces = &self.asset.shape.pieces;
        merge_all(chunks.iter().map(|&c| &pieces[self.chunks[c]].mass))
    }

    /// The fewest pieces that together are these chunks.
    fn cover(&self, chunks: &[usize]) -> Vec<usize> {
        let pieces = &self.asset.shape.pieces;
        // Every piece above each chunk, once per chunk under it.
        let mut above = Vec::with_capacity(chunks.len() * 2);
        for &c in chunks {
            let mut at = Some(self.chunks[c]);
            while let Some(piece) = at {
                above.push(piece);
                at = pieces[piece].parent;
            }
        }
        above.sort_unstable();
        let whole: Vec<usize> = above
            .chunk_by(|a, b| a == b)
            .filter(|run| self.leaves[run[0]] == run.len())
            .map(|run| run[0])
            .collect();
        whole
            .iter()
            .copied()
            .filter(|&p| {
                pieces[p]
                    .parent
                    .is_none_or(|parent| whole.binary_search(&parent).is_err())
            })
            .collect()
    }

    /// Splits chunks into the groups that unbroken bonds still join.
    fn groups(&self, chunks: &[usize]) -> Vec<Vec<usize>> {
        // Ours, and not yet in a group.
        let mut open = vec![false; self.chunks.len()];
        for &c in chunks {
            open[c] = true;
        }
        let mut groups = Vec::new();
        for &start in chunks {
            if !std::mem::take(&mut open[start]) {
                continue;
            }
            let mut group = vec![start];
            let mut next = 0;
            while next < group.len() {
                for &(bond, other) in &self.links[group[next]] {
                    if open[other] && !self.graph.is_broken(bond) {
                        open[other] = false;
                        group.push(other);
                    }
                }
                next += 1;
            }
            group.sort_unstable();
            groups.push(group);
        }
        groups
    }

    fn anchored(&self, chunks: &[usize]) -> bool {
        chunks
            .iter()
            .any(|&c| self.asset.is_anchored(self.chunks[c]))
    }
}

/// How a body moved just before it was replaced.
#[derive(Clone, Copy)]
struct Motion {
    transform: Transform,
    velocity: Vec3,
    spin: Vec3,
    centre: Vec3,
}

impl Motion {
    fn at(&self, point: Vec3) -> Vec3 {
        let arm = sub(point, self.centre);
        let w = self.spin;
        add(
            self.velocity,
            Vec3::new(
                w.y * arm.z - w.z * arm.y,
                w.z * arm.x - w.x * arm.z,
                w.x * arm.y - w.y * arm.x,
            ),
        )
    }
}

impl Destruction {
    /// `first_body` begins the ids it gives its bodies, which must not be
    /// used by anything else in the world.
    pub fn new(first_body: Id) -> Self {
        Self {
            limits: Limits::default(),
            objects: BTreeMap::new(),
            clusters: BTreeMap::new(),
            next: first_body,
            viewer: None,
            blows: Vec::new(),
            pushes: Vec::new(),
            waiting: BTreeMap::new(),
            order: VecDeque::new(),
            released: 0,
            apart: BTreeSet::new(),
            cuts: Vec::new(),
            unchecked: BTreeSet::new(),
            checks: BTreeMap::new(),
            breaks: Vec::new(),
            sounds: Vec::new(),
            removed: Vec::new(),
        }
    }

    /// Where debris is judged far from.
    pub fn set_viewer(&mut self, position: Option<Vec3>) {
        self.viewer = position;
    }

    /// Puts an unbroken object into the world.
    pub fn add(
        &mut self,
        world: &mut World,
        object: u64,
        asset: Arc<Breakable>,
        position: Vec3,
        turn: Quat,
    ) -> Result<(), Error> {
        if self.objects.contains_key(&object) {
            return Err(Error::Exists(object));
        }
        let entry = self.prepare(asset)?;
        let all: Vec<usize> = (0..entry.chunks.len()).collect();
        let groups = entry.groups(&all);
        self.objects.insert(object, entry);
        let motion = Motion {
            transform: Transform::new(position, turn, Vec3::ONE),
            velocity: Vec3::ZERO,
            spin: Vec3::ZERO,
            centre: position,
        };
        for group in groups {
            self.spawn(world, object, group, motion, &[])?;
        }
        Ok(())
    }

    /// An object with all its bonds whole. The first of an asset builds its
    /// collision shapes, which takes a few tenths of a second for ten thousand
    /// pieces; load it before play.
    fn prepare(&self, asset: Arc<Breakable>) -> Result<Object, Error> {
        let shapes = match self
            .objects
            .values()
            .find(|o| Arc::ptr_eq(&o.asset, &asset))
        {
            Some(other) => other.shapes.clone(),
            None => {
                let built = |hull: &Vec<Vec3>| {
                    ReadyShape::new(&Shape::ConvexHull(hull.clone())).map(Shape::Ready)
                };
                let pieces = asset.shape.pieces.iter();
                Arc::new(
                    pieces
                        .map(|p| p.hulls.iter().map(built).collect())
                        .collect::<Result<Vec<Vec<_>>, _>>()?,
                )
            }
        };
        let chunks: Vec<usize> = asset.shape.leaves().collect();
        let mut chunk_of = BTreeMap::new();
        for (c, &piece) in chunks.iter().enumerate() {
            chunk_of.insert(piece, c);
        }
        let anchors: Vec<u32> = (0..chunks.len())
            .filter(|&c| asset.is_anchored(chunks[c]))
            .map(|c| c as u32)
            .collect();
        let mut graph = SupportGraph::new(chunks.len(), &anchors)
            .map_err(|_| Error::Invalid("breakable without pieces"))?;
        let mut bonds = Vec::new();
        let mut links = vec![Vec::new(); chunks.len()];
        // Joints of a sliver give way together with those around them, not at every touch.
        let mut sizes: BTreeMap<usize, (f64, f64)> = BTreeMap::new();
        for bond in &asset.shape.bonds {
            let (sum, count) = sizes.entry(bond.level).or_default();
            (*sum, *count) = (*sum + bond.area, *count + 1.0);
        }
        let least = |level: usize| sizes.get(&level).map_or(0.0, |(sum, n)| sum / n * 0.5);
        for bond in &asset.shape.bonds {
            let (Some(&a), Some(&b)) = (chunk_of.get(&bond.a), chunk_of.get(&bond.b)) else {
                continue;
            };
            let area = bond.area.max(least(bond.level));
            let at = graph
                .add_bond(a as u32, b as u32, asset.strength(bond.level), area)
                .map_err(|_| Error::Invalid("bond"))?;
            bonds.push(*bond);
            links[a].push((at, b));
            links[b].push((at, a));
        }
        let volume = chunks
            .iter()
            .map(|&p| asset.shape.pieces[p].mass.volume)
            .sum();
        // Children come after their parents.
        let pieces = &asset.shape.pieces;
        let mut leaves: Vec<usize> = pieces
            .iter()
            .map(|p| usize::from(p.children.is_empty()))
            .collect();
        for i in (0..pieces.len()).rev() {
            if let Some(parent) = pieces[i].parent {
                leaves[parent] += leaves[i];
            }
        }
        Ok(Object {
            gone: Marks::new(chunks.len()),
            leaves,
            give: vec![Six::default(); chunks.len()],
            guided: None,
            shapes,
            asset,
            graph,
            chunks,
            bonds,
            links,
            volume,
        })
    }

    /// Takes an object and all its debris out of the world.
    pub fn remove(&mut self, world: &mut World, object: u64) -> Result<(), Error> {
        self.objects.remove(&object).ok_or(Error::Unknown(object))?;
        let mine: Vec<Id> = self
            .clusters
            .iter()
            .filter(|(_, c)| c.object == object)
            .map(|(&id, _)| id)
            .collect();
        for body in mine {
            self.drop_body(world, body)?;
        }
        Ok(())
    }

    /// Strikes whatever is near `at` with `impulse` newton seconds at the next
    /// update. `reach` overrides the material's.
    pub fn damage(&mut self, at: Vec3, impulse: f32, reach: Option<f32>) {
        self.blows.push(Blow {
            body: None,
            object: None,
            at,
            impulse,
            reach,
            cause: Cause::Script,
        });
    }

    /// Strikes one object at the next update, and nothing else that is near.
    pub fn strike(
        &mut self,
        object: u64,
        at: Vec3,
        impulse: f32,
        reach: Option<f32>,
        cause: Cause,
    ) {
        self.blows.push(Blow {
            body: None,
            object: Some(object),
            at,
            impulse,
            reach,
            cause,
        });
    }

    /// Breaks every bond of an object at the next update.
    pub fn shatter(&mut self, object: u64) -> Result<(), Error> {
        let entry = self.objects.get(&object).ok_or(Error::Unknown(object))?;
        let whole = (0..entry.bonds.len()).filter(|&bond| !entry.graph.is_broken(bond));
        self.cuts.extend(whole.map(|bond| (object, bond)));
        Ok(())
    }

    /// An explosion: damages bonds within `radius`, strongest at the middle,
    /// and throws loose clusters outwards at up to `speed`.
    pub fn blast(&mut self, at: Vec3, radius: f32, impulse: f32, speed: f32) {
        self.blows.push(Blow {
            body: None,
            object: None,
            at,
            impulse,
            reach: Some(radius),
            cause: Cause::Blast,
        });
        self.pushes.push(Push { at, radius, speed });
    }

    /// Breaks every bond of a piece, at any level, at the next update.
    pub fn detach(&mut self, object: u64, piece: usize) -> Result<(), Error> {
        let entry = self.objects.get(&object).ok_or(Error::Unknown(object))?;
        let pieces = &entry.asset.shape.pieces;
        if piece >= pieces.len() {
            return Err(Error::Invalid("piece"));
        }
        let under = |chunk: usize| {
            let mut at = Some(entry.chunks[chunk]);
            while let Some(p) = at {
                if p == piece {
                    return true;
                }
                at = pieces[p].parent;
            }
            false
        };
        for (bond, pair) in entry.bonds.iter().enumerate() {
            let ends = [pair.a, pair.b].map(|p| entry.chunks.binary_search(&p).ok());
            if let [Some(a), Some(b)] = ends
                && under(a) != under(b)
            {
                self.cuts.push((object, bond));
            }
        }
        Ok(())
    }

    /// The bodies of one object, or of all, for drawing. A standing cluster
    /// keeps its body while it is the largest part still standing, so its
    /// pieces can change under the same id.
    pub fn clusters<'a>(&'a self, world: &'a World) -> impl Iterator<Item = ClusterView<'a>> {
        self.clusters.iter().filter_map(|(&body, cluster)| {
            Some(ClusterView {
                body,
                object: cluster.object,
                chunk: cluster.chunks.first().copied().unwrap_or(0),
                chunks: cluster.chunks.len(),
                pieces: &cluster.pieces,
                transform: world.body(body)?.transform,
                anchored: cluster.anchored,
                guided: cluster.guided,
                opacity: cluster.fading.unwrap_or(1.0),
            })
        })
    }

    /// The object a body belongs to.
    pub fn object_of(&self, body: Id) -> Option<u64> {
        self.clusters.get(&body).map(|c| c.object)
    }

    /// How much of the joints of an object has given way, from 0 to 1.
    pub fn broken_share(&self, object: u64) -> Option<f32> {
        let entry = self.objects.get(&object)?;
        let whole = entry.graph.bond_count_alive() as f32;
        Some(1.0 - whole / entry.bonds.len().max(1) as f32)
    }

    /// Mass and centre of mass in object space of a body's cluster.
    pub fn mass_of(&self, body: Id) -> Option<&MassProps> {
        self.clusters.get(&body).map(|c| &c.mass)
    }

    pub fn breaks(&self) -> &[BreakEvent] {
        &self.breaks
    }

    pub fn sounds(&self) -> &[SoundEvent] {
        &self.sounds
    }

    /// Objects and bodies of debris taken away in the last update.
    pub fn removed(&self) -> &[(u64, Id)] {
        &self.removed
    }

    /// How many standing clusters are still to be worked out: whether each can
    /// carry its own weight. See [`Limits::load_work`].
    pub fn checking(&self) -> usize {
        self.unchecked.len()
    }

    /// How many bodies have broken and are still to come apart. See
    /// [`Limits::release`].
    pub fn waiting(&self) -> usize {
        self.waiting.len()
    }

    /// The objects of which a body came apart in the last update, or in a call
    /// to [`Destruction::follow`] since it.
    pub fn came_apart(&self) -> &BTreeSet<u64> {
        &self.apart
    }

    /// Takes in the blows of the last step, breaks what they and gravity
    /// break, and clears away old debris.
    pub fn update(&mut self, world: &mut World, dt: f32) -> Result<(), Error> {
        self.breaks.clear();
        self.sounds.clear();
        self.removed.clear();
        // What a follow since the last update released stays in the list.
        if self.released == 0 {
            self.apart.clear();
        }
        self.collect_impacts(world);

        let mut broken = Vec::new();
        let mut shaken: BTreeSet<Id> = BTreeSet::new();
        self.apply_blows(world, &mut broken, &mut shaken);
        self.apply_cuts(&mut broken, &mut shaken);
        self.check_loads(world, dt, &mut broken, &mut shaken);
        self.report(world, &broken);
        self.queue(world, shaken)?;
        // Before anything comes apart, so that what waits notes the push and
        // what comes out of it now is not pushed twice.
        self.apply_pushes(world)?;
        self.release(world)?;
        self.released = 0;
        self.clear_debris(world, dt)
    }

    fn collect_impacts(&mut self, world: &World) {
        for event in world.events() {
            let ContactEvent::Begin {
                a,
                b,
                sensor: false,
                point,
                impulse,
                closing,
                ..
            } = *event
            else {
                continue;
            };
            for body in [a, b] {
                let Some(cluster) = self.clusters.get(&body) else {
                    continue;
                };
                let object = &self.objects[&cluster.object];
                if object.guided.is_some() {
                    continue;
                }
                let material = &object.asset.material;
                if impulse >= material.threshold && closing >= IMPACT_SPEED {
                    self.blows.push(Blow {
                        body: Some(body),
                        object: Some(cluster.object),
                        at: point,
                        impulse,
                        reach: None,
                        cause: Cause::Impact,
                    });
                }
            }
        }
    }

    fn apply_blows(&mut self, world: &World, broken: &mut Vec<Broken>, shaken: &mut BTreeSet<Id>) {
        for blow in std::mem::take(&mut self.blows) {
            let near: Vec<Id> = match blow.body {
                Some(body) => vec![body],
                None => self.clusters.keys().copied().collect(),
            };
            for body in near {
                let Some(cluster) = self.clusters.get(&body) else {
                    continue;
                };
                if blow.object.is_some_and(|o| o != cluster.object) {
                    continue;
                }
                let (Some(object), Some(state)) =
                    (self.objects.get_mut(&cluster.object), world.body(body))
                else {
                    continue;
                };
                if object.guided.is_some() {
                    continue;
                }
                let reach = f64::from(blow.reach.unwrap_or(object.asset.material.reach));
                let t = state.transform;
                let at = wide(
                    t.rotation
                        .conjugate()
                        .rotate_vec(sub(blow.at, t.translation)),
                );
                let mut hits: Vec<(usize, f64)> = Vec::new();
                for &c in &cluster.chunks {
                    for &(bond, other) in &object.links[c] {
                        // Each bond once, and only those inside this cluster.
                        if other < c || object.graph.is_broken(bond) {
                            continue;
                        }
                        let distance = (object.bonds[bond].centre - at).length();
                        let weight = 1.0 - distance / reach;
                        if weight > 0.0 {
                            hits.push((bond, f64::from(blow.impulse.max(0.0)) * weight));
                        }
                    }
                }
                hits.sort_unstable_by_key(|h| h.0);
                let Ok(gone) = object.graph.apply_damage(&hits) else {
                    continue;
                };
                for bond in gone {
                    // The first of the blows on it.
                    let first = hits.partition_point(|h| h.0 < bond);
                    let impulse = hits.get(first).filter(|h| h.0 == bond).map_or(0.0, |h| h.1);
                    broken.push(Broken {
                        object: cluster.object,
                        bond,
                        impulse,
                        speed: length(state.velocity),
                        cause: blow.cause,
                    });
                    shaken.insert(body);
                }
            }
        }
        for push in &self.pushes {
            for event in broken.iter_mut().filter(|b| b.cause == Cause::Blast) {
                event.speed = event.speed.max(push.speed);
            }
        }
    }

    fn apply_cuts(&mut self, broken: &mut Vec<Broken>, shaken: &mut BTreeSet<Id>) {
        let cuts = std::mem::take(&mut self.cuts);
        let mut touched: BTreeSet<(u64, usize)> = BTreeSet::new();
        for (id, bond) in cuts {
            let Some(object) = self.objects.get_mut(&id) else {
                continue;
            };
            if object.graph.break_bond(bond).is_ok() {
                let pair = &object.bonds[bond];
                if let Ok(chunk) = object.chunks.binary_search(&pair.a) {
                    touched.insert((id, chunk));
                }
                broken.push(Broken {
                    object: id,
                    bond,
                    impulse: 0.0,
                    speed: 0.0,
                    cause: Cause::Script,
                });
            }
        }
        for (&body, cluster) in &self.clusters {
            if cluster
                .chunks
                .iter()
                .any(|&c| touched.contains(&(cluster.object, c)))
            {
                shaken.insert(body);
            }
        }
    }

    /// Forgets a check of a body that has changed, keeping how far it got.
    fn drop_check(&mut self, body: Id) {
        let Some(Pending::Solving { check, .. }) = self.checks.remove(&body) else {
            return;
        };
        let Some(cluster) = self.clusters.get(&body) else {
            return;
        };
        if let Some(object) = self.objects.get_mut(&cluster.object) {
            for (&c, &give) in cluster.chunks.iter().zip(check.give()) {
                object.give[c] = give;
            }
        }
    }

    /// Begins the check of an anchored cluster, or says that it needs none.
    fn begin_check(&self, world: &World, body: Id) -> Option<Pending> {
        let cluster = self.clusters.get(&body)?;
        let object = self.objects.get(&cluster.object)?;
        let state = world.body(body)?;
        let material = &object.asset.material;
        if !(material.tension.is_finite() || material.shear.is_finite()) || !cluster.anchored {
            return None;
        }
        let gravity = world.config().gravity;
        Some(Pending::Gathering(Box::new(Gather {
            down: wide(state.transform.rotation.conjugate().rotate_vec(gravity)),
            node_of: vec![usize::MAX; object.chunks.len()],
            nodes: Vec::with_capacity(cluster.chunks.len()),
            joints: Vec::new(),
            bonds: Vec::new(),
            done: 0,
        })))
    }

    /// Takes a check as far as `work` reaches. True once its stresses are in.
    fn advance(&self, body: Id, pending: &mut Pending, work: &mut usize) -> bool {
        let Some(cluster) = self.clusters.get(&body) else {
            return false;
        };
        let Some(object) = self.objects.get(&cluster.object) else {
            return false;
        };
        let count = cluster.chunks.len();
        if let Pending::Gathering(gather) = pending {
            while gather.done < 2 * count && *work > 0 {
                let n = gather.done % count;
                let c = cluster.chunks[n];
                if gather.done < count {
                    gather.add_block(object, n, c);
                    *work = work.saturating_sub(2);
                } else {
                    gather.add_joints(object, n, c);
                    *work = work.saturating_sub(object.links[c].len());
                }
                gather.done += 1;
            }
            if gather.done < 2 * count {
                return false;
            }
            let material = &object.asset.material;
            let give = cluster.chunks.iter().map(|&c| object.give[c]).collect();
            let check = Check::new(
                std::mem::take(&mut gather.nodes),
                std::mem::take(&mut gather.joints),
                give,
                material.tension.into(),
                material.shear.into(),
            );
            *pending = Pending::Solving {
                check: Box::new(check),
                bonds: std::mem::take(&mut gather.bonds),
            };
        }
        match pending {
            Pending::Solving { check, .. } => check.run(work),
            Pending::Gathering(_) => false,
        }
    }

    /// Breaks the worst overloaded joints of each anchored cluster that has
    /// changed, as far as this update's work reaches. What that overloads in
    /// turn breaks in a later one.
    fn check_loads(
        &mut self,
        world: &World,
        dt: f32,
        broken: &mut Vec<Broken>,
        shaken: &mut BTreeSet<Id>,
    ) {
        // Something broke these this step: check what is left next time.
        for &body in shaken.iter() {
            self.drop_check(body);
        }
        let mut work = self.limits.load_work.max(1);
        // Bodies about to be split take their share of the update.
        if !shaken.is_empty() || !self.waiting.is_empty() {
            work = (work / 4).max(1);
        }
        let waiting: Vec<Id> = self
            .unchecked
            .iter()
            .copied()
            .filter(|body| !shaken.contains(body) && !self.waiting.contains_key(body))
            .collect();
        for body in waiting {
            if work == 0 {
                break;
            }
            let pending = self
                .checks
                .remove(&body)
                .or_else(|| self.begin_check(world, body));
            let Some(mut pending) = pending else {
                self.unchecked.remove(&body);
                continue;
            };
            if !self.advance(body, &mut pending, &mut work) {
                self.checks.insert(body, pending);
                break;
            }
            let Pending::Solving { check, bonds } = pending else {
                continue;
            };
            let Some(cluster) = self.clusters.get(&body) else {
                continue;
            };
            let Some(object) = self.objects.get_mut(&cluster.object) else {
                continue;
            };
            for (&c, &give) in cluster.chunks.iter().zip(check.give()) {
                object.give[c] = give;
            }
            let loads = check.loading();
            let worst = loads.iter().copied().fold(0.0, f64::max);
            if worst <= 1.0 {
                self.unchecked.remove(&body);
                continue;
            }
            let impulse = check.weight() * f64::from(dt);
            for (&bond, &load) in bonds.iter().zip(loads) {
                if load > 1.0 && load >= 0.75 * worst && object.graph.break_bond(bond).is_ok() {
                    broken.push(Broken {
                        object: cluster.object,
                        bond,
                        impulse,
                        speed: 0.0,
                        cause: Cause::Load,
                    });
                    shaken.insert(body);
                }
            }
        }
    }

    fn report(&mut self, world: &World, broken: &[Broken]) {
        // The body each chunk is now part of, for the objects that broke.
        let mut at: BTreeMap<u64, Vec<Option<Id>>> = BTreeMap::new();
        for event in broken {
            if let Some(object) = self.objects.get(&event.object) {
                at.entry(event.object)
                    .or_insert_with(|| vec![None; object.chunks.len()]);
            }
        }
        for (&body, cluster) in &self.clusters {
            if let Some(bodies) = at.get_mut(&cluster.object) {
                for &c in &cluster.chunks {
                    bodies[c] = Some(body);
                }
            }
        }
        let mut sounds: BTreeMap<u64, (Vec3, f32, f32, Cause)> = BTreeMap::new();
        for event in broken {
            let Some(object) = self.objects.get(&event.object) else {
                continue;
            };
            let bond = &object.bonds[event.bond];
            let Some(state) = object
                .chunks
                .binary_search(&bond.a)
                .ok()
                .and_then(|c| at.get(&event.object)?[c])
                .and_then(|body| world.body(body))
            else {
                continue;
            };
            let t = state.transform;
            let position = to_world(&t, bond.centre);
            let area = bond.area as f32;
            self.breaks.push(BreakEvent {
                object: event.object,
                position,
                normal: t.rotation.rotate_vec(single(bond.normal)),
                area,
                speed: event.speed,
                cause: event.cause,
            });
            let sound = sounds
                .entry(event.object)
                .or_insert((Vec3::ZERO, 0.0, 0.0, event.cause));
            sound.0 = add(sound.0, scale(position, area));
            sound.1 += event.impulse as f32;
            sound.2 += area;
        }
        self.sounds.extend(
            sounds
                .into_iter()
                .map(|(object, (sum, strength, area, cause))| SoundEvent {
                    object,
                    position: scale(sum, 1.0 / area.max(f32::MIN_POSITIVE)),
                    strength,
                    area,
                    cause,
                }),
        );
    }

    /// Puts the bodies whose bonds broke in line to come apart, those nearest
    /// to a push first.
    fn queue(&mut self, world: &World, shaken: BTreeSet<Id>) -> Result<(), Error> {
        let mut new: Vec<(f32, Id)> = Vec::new();
        for body in shaken {
            if self.waiting.contains_key(&body) {
                continue;
            }
            let Some(cluster) = self.clusters.get(&body) else {
                continue;
            };
            let Some(object) = self.objects.get(&cluster.object) else {
                continue;
            };
            if object.groups(&cluster.chunks).len() < 2 {
                continue;
            }
            let centre = Self::motion(world, body, cluster)?.centre;
            let near = (self.pushes.iter())
                .map(|push| length(sub(centre, push.at)))
                .fold(f32::INFINITY, f32::min);
            new.push((near, body));
        }
        new.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        for (_, body) in new {
            self.waiting.insert(body, Vec::new());
            self.order.push_back(body);
            // What a check was working out is no longer there.
            self.drop_check(body);
            self.unchecked.remove(&body);
        }
        Ok(())
    }

    /// Takes apart what waits, in turn, as far as this update may.
    fn release(&mut self, world: &mut World) -> Result<(), Error> {
        while let Some(&body) = self.order.front() {
            if !self.split(world, body)? {
                break;
            }
            self.order.pop_front();
            self.waiting.remove(&body);
        }
        Ok(())
    }

    /// Replaces a body whose bonds broke by one per group still joined. Of a
    /// standing one, the largest group that still stands keeps the body, and
    /// only what came off is taken from it. False if some or all of it is left
    /// for a later update.
    fn split(&mut self, world: &mut World, body: Id) -> Result<bool, Error> {
        let room = self.limits.release.max(1).saturating_sub(self.released);
        let Some(cluster) = self.clusters.get(&body) else {
            return Ok(true);
        };
        let Some(object) = self.objects.get(&cluster.object) else {
            return Ok(true);
        };
        let mut groups = object.groups(&cluster.chunks);
        // What only does what it is told is never checked: it would break on its own.
        let led = object.guided.is_some();
        if groups.len() < 2 {
            if cluster.anchored && !led {
                self.unchecked.insert(body);
            }
            return Ok(true);
        }
        let motion = Self::motion(world, body, cluster)?;
        let (id, age) = (cluster.object, cluster.age);
        let keep = cluster.standing.as_ref().and_then(|_| {
            groups
                .iter()
                .enumerate()
                .filter(|(_, g)| object.anchored(g))
                // The first of the largest.
                .max_by_key(|&(i, g)| (g.len(), std::cmp::Reverse(i)))
                .map(|(i, _)| i)
        });
        let new = groups.len() - usize::from(keep.is_some());
        // Only what stands can give up some of its pieces and keep the rest.
        if new > room && (room == 0 || keep.is_none() && self.released > 0) {
            return Ok(false);
        }
        let pushes = self.waiting.get(&body).cloned().unwrap_or_default();
        self.unchecked.remove(&body);
        self.checks.remove(&body);
        self.apart.insert(id);
        let mut whole = true;
        if let Some(keep) = keep {
            let mut kept = groups.remove(keep);
            if new > room {
                // The outermost first: they fly off with nothing in their way.
                let off = |push: &&Push| length(sub(motion.centre, push.at));
                let nearest = pushes.iter().min_by(|a, b| off(a).total_cmp(&off(b)));
                if let Some(push) = nearest {
                    let far = |group: &Vec<usize>| {
                        let piece = &object.asset.shape.pieces[object.chunks[group[0]]];
                        let at = DVec3::from_array(piece.mass.centroid);
                        length(sub(to_world(&motion.transform, at), push.at))
                    };
                    groups.sort_by(|a, b| far(b).total_cmp(&far(a)).then(a[0].cmp(&b[0])));
                }
                kept.extend(groups.split_off(room).into_iter().flatten());
                kept.sort_unstable();
                whole = false;
            }
            let mass = object.mass(&kept);
            let pieces = object.cover(&kept);
            let Some(cluster) = self.clusters.get_mut(&body) else {
                return Ok(true);
            };
            let mut gone = Vec::new();
            if let Some(standing) = &mut cluster.standing {
                for c in groups.iter().flatten() {
                    gone.extend(standing.remove(c).into_iter().flatten());
                }
            }
            (cluster.chunks, cluster.mass, cluster.pieces) = (kept, mass, pieces);
            world.remove_parts(body, &gone)?;
            if whole && !led {
                self.unchecked.insert(body);
            }
        } else {
            world.remove(body)?;
            self.clusters.remove(&body);
        }
        for group in groups {
            self.released += 1;
            let spawned = self.spawn(world, id, group, motion, &pushes)?;
            if let Some(cluster) = self.clusters.get_mut(&spawned) {
                // Its age counts from when it first came loose.
                cluster.age = if cluster.anchored { 0.0 } else { age };
                let told = self.objects.get(&id);
                let first = cluster.chunks.first().copied().unwrap_or(0);
                if told.is_some_and(|object| object.gone.get(first)) {
                    cluster.fading = Some(1.0);
                }
            }
        }
        Ok(whole)
    }

    /// Adds the body for a group of chunks, moving as `from` did there.
    fn spawn(
        &mut self,
        world: &mut World,
        object: u64,
        chunks: Vec<usize>,
        from: Motion,
        pushes: &[Push],
    ) -> Result<Id, Error> {
        let entry = self.objects.get(&object).ok_or(Error::Unknown(object))?;
        let mass = entry.mass(&chunks);
        let pieces = entry.cover(&chunks);
        let anchored = entry.anchored(&chunks);
        let material = &entry.asset.material;
        let first = chunks.first().copied().unwrap_or(0);
        let told = entry.guided.as_ref();
        let guided = !anchored && told.is_some_and(|guided| guided.contains(&first));
        let checked = anchored && told.is_none();
        let debris = !anchored && mass.volume < entry.volume * f64::from(self.limits.debris_share);
        let small = !anchored && self.limits.is_small(entry, &chunks, &mass);
        let mut offset = Vec3::ZERO;
        let mut standing = None;
        let at_rest = |shape: &Shape| (Vec3::ZERO, Quat::IDENTITY, shape.clone());
        let shape = if anchored {
            // Chunk by chunk, so that any of them can be taken away later.
            let mut parts = Vec::with_capacity(chunks.len());
            let mut ranges = BTreeMap::new();
            for &c in &chunks {
                let start = parts.len();
                parts.extend(entry.shapes[entry.chunks[c]].iter().map(at_rest));
                ranges.insert(c, start..parts.len());
            }
            standing = Some(ranges);
            Shape::Compound(parts)
        } else {
            let boxed = match pieces[..] {
                [piece] if small => match &entry.asset.shape.pieces[piece].hulls[..] {
                    [hull] => box_of(hull, mass.volume),
                    _ => None,
                },
                _ => None,
            };
            let mut shapes = pieces.iter().flat_map(|&p| &entry.shapes[p]);
            if let Some((size, middle)) = boxed {
                offset = middle;
                Shape::Box(size)
            } else {
                let first = shapes
                    .next()
                    .ok_or(Error::Invalid("piece without a hull"))?;
                match shapes.next() {
                    None => first.clone(),
                    Some(second) => Shape::Compound(
                        [first, second]
                            .into_iter()
                            .chain(shapes)
                            .map(at_rest)
                            .collect(),
                    ),
                }
            }
        };
        let body_type = if anchored {
            BodyType::Static
        } else if guided {
            BodyType::Kinematic
        } else {
            BodyType::Dynamic {
                mass: mass.mass as f32,
            }
        };
        let mut spec = BodySpec::new(shape, body_type, from.transform.translation);
        spec.transform = from.transform;
        spec.offset = offset;
        if small {
            spec.sleep_speed = SMALL_SLEEP_SPEED;
            spec.sleep_after = SMALL_SLEEP_AFTER;
        }
        spec.friction = material.friction;
        spec.bounce = material.bounce;
        let limits = &self.limits;
        spec.layer = (limits.small_layer.filter(|_| small))
            .or(limits.debris_layer.filter(|_| debris))
            .unwrap_or(material.layer);
        if !anchored && !guided {
            let frame = mass_frame(&mass);
            let centre = to_world(&from.transform, wide(frame.centre));
            spec.mass_frame = Some(frame);
            let start = from.at(centre);
            spec.velocity = (pushes.iter())
                .fold(start, |v, push| push.throws(&mass, &from.transform, v));
            spec.angular_velocity = from.spin;
        }
        let body = self.next;
        if anchored {
            world.add_parts(body, &spec)?;
        } else {
            world.add(body, &spec)?;
        }
        self.next += 1;
        self.clusters.insert(
            body,
            Cluster {
                object,
                chunks,
                pieces,
                anchored,
                guided,
                standing,
                mass,
                age: 0.0,
                fading: None,
            },
        );
        if checked {
            self.unchecked.insert(body);
        }
        Ok(body)
    }

    fn apply_pushes(&mut self, world: &mut World) -> Result<(), Error> {
        for push in std::mem::take(&mut self.pushes) {
            self.push(world, None, &push)?;
        }
        Ok(())
    }

    /// Throws the loose clusters of one object, or of all that are not told what to do.
    /// What waits to come apart is thrown when it does.
    fn push(&mut self, world: &mut World, only: Option<u64>, push: &Push) -> Result<(), Error> {
        for (&body, cluster) in &self.clusters {
            let told = || {
                let object = self.objects.get(&cluster.object);
                object.is_some_and(|object| object.guided.is_some())
            };
            let other = match only {
                Some(only) => cluster.object != only,
                None => told(),
            };
            if other {
                continue;
            }
            if let Some(later) = self.waiting.get_mut(&body) {
                later.push(*push);
                continue;
            }
            if cluster.anchored || cluster.guided {
                continue;
            }
            let Some(state) = world.body(body) else {
                continue;
            };
            let velocity = push.throws(&cluster.mass, &state.transform, state.velocity);
            if velocity != state.velocity {
                world.set_velocity(body, velocity)?;
            }
        }
        Ok(())
    }

    fn drop_body(&mut self, world: &mut World, body: Id) -> Result<(), Error> {
        if let Some(cluster) = self.clusters.remove(&body) {
            world.remove(body)?;
            self.unchecked.remove(&body);
            self.checks.remove(&body);
            if self.waiting.remove(&body).is_some() {
                self.order.retain(|&waits| waits != body);
            }
            self.removed.push((cluster.object, body));
        }
        Ok(())
    }

    fn clear_debris(&mut self, world: &mut World, dt: f32) -> Result<(), Error> {
        let limits = self.limits;
        let mut gone = Vec::new();
        // Loose bodies not already fading: volume, age and id.
        let mut loose: Vec<(f64, f32, Id)> = Vec::new();
        for (&body, cluster) in &mut self.clusters {
            if cluster.anchored {
                continue;
            }
            cluster.age += dt;
            if let Some(opacity) = &mut cluster.fading {
                *opacity = (*opacity - dt / limits.fade.max(dt)).max(0.0);
                if *opacity <= 0.0 && gone.len() < FADED_AT_ONCE {
                    gone.push(body);
                }
                continue;
            }
            let Some(object) = self.objects.get(&cluster.object) else {
                continue;
            };
            if object.guided.is_some() {
                // It goes when it is told to. Until then what is not guided still counts.
                if !cluster.guided {
                    loose.push((cluster.mass.volume, cluster.age, body));
                }
                continue;
            }
            let debris = cluster.mass.volume < object.volume * f64::from(limits.debris_share);
            let small = limits.is_small(object, &cluster.chunks, &cluster.mass);
            let far = self.viewer.is_some_and(|viewer| {
                world.body(body).is_some_and(|state| {
                    let centre =
                        to_world(&state.transform, DVec3::from_array(cluster.mass.centroid));
                    length(sub(centre, viewer)) > limits.distance
                })
            });
            let old = debris && cluster.age > limits.lifetime
                || small && cluster.age > limits.small_lifetime;
            if old || (debris || small) && far {
                cluster.fading = Some(1.0);
            } else {
                loose.push((cluster.mass.volume, cluster.age, body));
            }
        }
        if loose.len() > limits.max_loose {
            loose.sort_by(|a, b| {
                a.0.total_cmp(&b.0)
                    .then(b.1.total_cmp(&a.1))
                    .then(a.2.cmp(&b.2))
            });
            let excess = loose.len() - limits.max_loose;
            gone.extend(loose.iter().take(excess).map(|l| l.2));
        }
        for body in gone {
            self.drop_body(world, body)?;
        }
        Ok(())
    }
}
