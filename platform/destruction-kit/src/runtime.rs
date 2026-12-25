//! Breakable objects in a physics world. An unbroken object is one body; as
//! bonds break it becomes one body per cluster still joined, and only clusters
//! that reach an anchor stay where they are.
//!
//! Call [`Destruction::update`] after every [`World::step`]. Everything is
//! walked in id order, so the same calls give the same result.

use crate::fracture::Bond;
use crate::mass_props::{MassProps, merge};
use crate::material::Breakable;
use crate::stress::{Joint, Node, Six, loading};
use crate::support_graph::SupportGraph;
use foundation::mat::Mat3;
use foundation::quat::Quat;
use foundation::transform::Transform;
use foundation::vec::{DVec3, Vec3};
use game_physics::{BodySpec, BodyType, ContactEvent, Error, Id, Layer, MassFrame, Shape, World};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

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
    /// Puts debris on this layer instead of its material's. A layer matrix
    /// that keeps the layer from colliding with itself makes rubble far
    /// cheaper: small pieces then meet only the world and large chunks.
    pub debris_layer: Option<Layer>,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_loose: 2000,
            debris_share: 0.02,
            lifetime: 30.0,
            distance: 150.0,
            fade: 1.0,
            debris_layer: None,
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
    /// The fewest pieces whose meshes together are this cluster.
    pub pieces: &'a [usize],
    /// Turns and moves the pieces' meshes into the world.
    pub transform: Transform,
    pub anchored: bool,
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
    /// How far each chunk gave when its load was last worked out.
    give: Vec<Six>,
}

struct Cluster {
    object: u64,
    /// Chunks, ascending.
    chunks: Vec<usize>,
    pieces: Vec<usize>,
    anchored: bool,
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
    /// Bonds broken by name, waiting for the next update.
    cuts: Vec<(u64, usize)>,
    /// Anchored bodies whose joints should be checked against their weight.
    unchecked: BTreeSet<Id>,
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
        let mut chunks = chunks.iter();
        let first = chunks.next().map_or(0, |&c| self.chunks[c]);
        chunks.fold(pieces[first].mass, |sum, &c| {
            merge(&sum, &pieces[self.chunks[c]].mass)
        })
    }

    /// The fewest pieces that together are these chunks.
    fn cover(&self, chunks: &[usize]) -> Vec<usize> {
        let pieces = &self.asset.shape.pieces;
        let mut held: BTreeMap<usize, usize> = BTreeMap::new();
        for &c in chunks {
            let mut at = Some(self.chunks[c]);
            while let Some(piece) = at {
                *held.entry(piece).or_default() += 1;
                at = pieces[piece].parent;
            }
        }
        let whole: BTreeSet<usize> = held
            .iter()
            .filter(|&(&piece, &count)| self.leaves[piece] == count)
            .map(|(&piece, _)| piece)
            .collect();
        whole
            .iter()
            .copied()
            .filter(|&p| {
                pieces[p]
                    .parent
                    .is_none_or(|parent| !whole.contains(&parent))
            })
            .collect()
    }

    /// Splits chunks into the groups that unbroken bonds still join.
    fn groups(&self, chunks: &[usize]) -> Vec<Vec<usize>> {
        let mut seen: BTreeSet<usize> = BTreeSet::new();
        let mine: BTreeSet<usize> = chunks.iter().copied().collect();
        let mut groups = Vec::new();
        for &start in chunks {
            if !seen.insert(start) {
                continue;
            }
            let mut group = vec![start];
            let mut next = 0;
            while next < group.len() {
                for &(bond, other) in &self.links[group[next]] {
                    if !self.graph.is_broken(bond) && mine.contains(&other) && seen.insert(other) {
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
            cuts: Vec::new(),
            unchecked: BTreeSet::new(),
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
        for bond in &asset.shape.bonds {
            let (Some(&a), Some(&b)) = (chunk_of.get(&bond.a), chunk_of.get(&bond.b)) else {
                continue;
            };
            let at = graph
                .add_bond(a as u32, b as u32, asset.strength(bond.level), bond.area)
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
        let entry = Object {
            leaves,
            give: vec![Six::default(); chunks.len()],
            asset,
            graph,
            chunks,
            bonds,
            links,
            volume,
        };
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
            self.spawn(world, object, group, motion)?;
        }
        Ok(())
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

    /// The bodies of one object, or of all, for drawing.
    pub fn clusters<'a>(&'a self, world: &'a World) -> impl Iterator<Item = ClusterView<'a>> {
        self.clusters.iter().filter_map(|(&body, cluster)| {
            Some(ClusterView {
                body,
                object: cluster.object,
                pieces: &cluster.pieces,
                transform: world.body(body)?.transform,
                anchored: cluster.anchored,
                opacity: cluster.fading.unwrap_or(1.0),
            })
        })
    }

    /// The object a body belongs to.
    pub fn object_of(&self, body: Id) -> Option<u64> {
        self.clusters.get(&body).map(|c| c.object)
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

    /// Takes in the blows of the last step, breaks what they and gravity
    /// break, and clears away old debris.
    pub fn update(&mut self, world: &mut World, dt: f32) -> Result<(), Error> {
        self.breaks.clear();
        self.sounds.clear();
        self.removed.clear();
        self.collect_impacts(world);

        let mut broken = Vec::new();
        let mut shaken: BTreeSet<Id> = BTreeSet::new();
        self.apply_blows(world, &mut broken, &mut shaken);
        self.apply_cuts(&mut broken, &mut shaken);
        self.check_loads(world, dt, &mut broken, &mut shaken);
        self.report(world, &broken);
        for body in shaken {
            self.split(world, body)?;
        }
        self.apply_pushes(world)?;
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
                ..
            } = *event
            else {
                continue;
            };
            for body in [a, b] {
                let Some(cluster) = self.clusters.get(&body) else {
                    continue;
                };
                let material = &self.objects[&cluster.object].asset.material;
                if impulse >= material.threshold {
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
                    let impulse = hits.iter().find(|h| h.0 == bond).map_or(0.0, |h| h.1);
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

    /// Breaks the worst overloaded joints of each anchored cluster that has
    /// changed. What that overloads in turn breaks in the next step.
    fn check_loads(
        &mut self,
        world: &World,
        dt: f32,
        broken: &mut Vec<Broken>,
        shaken: &mut BTreeSet<Id>,
    ) {
        let gravity = world.config().gravity;
        for body in std::mem::take(&mut self.unchecked) {
            let Some(cluster) = self.clusters.get(&body) else {
                continue;
            };
            let (Some(object), Some(state)) =
                (self.objects.get_mut(&cluster.object), world.body(body))
            else {
                continue;
            };
            let material = &object.asset.material;
            let (tension, shear) = (f64::from(material.tension), f64::from(material.shear));
            if !(tension.is_finite() || shear.is_finite()) || !cluster.anchored {
                continue;
            }
            // Something broke it this step: check what is left next time.
            if shaken.contains(&body) {
                self.unchecked.insert(body);
                continue;
            }
            let down = wide(state.transform.rotation.conjugate().rotate_vec(gravity));
            let mut node_of = BTreeMap::new();
            let nodes: Vec<Node> = cluster
                .chunks
                .iter()
                .enumerate()
                .map(|(n, &c)| {
                    node_of.insert(c, n);
                    let piece = object.chunks[c];
                    let mass = &object.asset.shape.pieces[piece].mass;
                    Node {
                        at: DVec3::from_array(mass.centroid),
                        load: down * mass.mass,
                        fixed: object.asset.is_anchored(piece),
                    }
                })
                .collect();
            let mut joints = Vec::new();
            let mut which = Vec::new();
            for (n, &c) in cluster.chunks.iter().enumerate() {
                for &(bond, other) in &object.links[c] {
                    if other < c || object.graph.is_broken(bond) {
                        continue;
                    }
                    let Some(&m) = node_of.get(&other) else {
                        continue;
                    };
                    let shared = &object.bonds[bond];
                    let forward = shared.a == object.chunks[c];
                    joints.push(Joint {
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
                    which.push(bond);
                }
            }
            let mut give: Vec<Six> = cluster.chunks.iter().map(|&c| object.give[c]).collect();
            let loads = loading(&nodes, &joints, &mut give, tension, shear);
            for (&c, give) in cluster.chunks.iter().zip(give) {
                object.give[c] = give;
            }
            let worst = loads.iter().copied().fold(0.0, f64::max);
            if worst <= 1.0 {
                continue;
            }
            let weight: f64 = nodes.iter().map(|n| n.load.length()).sum();
            for (i, &load) in loads.iter().enumerate() {
                if load > 1.0 && load >= 0.75 * worst && object.graph.break_bond(which[i]).is_ok() {
                    broken.push(Broken {
                        object: cluster.object,
                        bond: which[i],
                        impulse: weight * f64::from(dt),
                        speed: 0.0,
                        cause: Cause::Load,
                    });
                    shaken.insert(body);
                }
            }
            self.unchecked.insert(body);
        }
    }

    fn report(&mut self, world: &World, broken: &[Broken]) {
        // Where each chunk is now, per object.
        let mut at: BTreeMap<(u64, usize), Id> = BTreeMap::new();
        if !broken.is_empty() {
            for (&body, cluster) in &self.clusters {
                for &c in &cluster.chunks {
                    at.insert((cluster.object, c), body);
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
                .and_then(|c| at.get(&(event.object, c)))
                .and_then(|&body| world.body(body))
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

    /// Replaces a body whose bonds broke by one per group still joined.
    fn split(&mut self, world: &mut World, body: Id) -> Result<(), Error> {
        let Some(cluster) = self.clusters.get(&body) else {
            return Ok(());
        };
        let Some(object) = self.objects.get(&cluster.object) else {
            return Ok(());
        };
        let groups = object.groups(&cluster.chunks);
        if groups.len() < 2 {
            return Ok(());
        }
        let state = world.body(body).ok_or(Error::Unknown(body))?;
        let centre = to_world(&state.transform, DVec3::from_array(cluster.mass.centroid));
        let motion = Motion {
            transform: state.transform,
            velocity: state.velocity,
            spin: state.angular_velocity,
            centre,
        };
        let (id, age) = (cluster.object, cluster.age);
        world.remove(body)?;
        self.clusters.remove(&body);
        self.unchecked.remove(&body);
        for group in groups {
            let spawned = self.spawn(world, id, group, motion)?;
            if let Some(cluster) = self.clusters.get_mut(&spawned) {
                // Its age counts from when it first came loose.
                cluster.age = if cluster.anchored { 0.0 } else { age };
            }
        }
        Ok(())
    }

    /// Adds the body for a group of chunks, moving as `from` did there.
    fn spawn(
        &mut self,
        world: &mut World,
        object: u64,
        chunks: Vec<usize>,
        from: Motion,
    ) -> Result<Id, Error> {
        let entry = self.objects.get(&object).ok_or(Error::Unknown(object))?;
        let mass = entry.mass(&chunks);
        let pieces = entry.cover(&chunks);
        let anchored = entry.anchored(&chunks);
        let mut hulls: Vec<&Vec<Vec3>> = pieces
            .iter()
            .flat_map(|&p| &entry.asset.shape.pieces[p].hulls)
            .collect();
        let shape = if hulls.len() == 1 {
            Shape::ConvexHull(hulls.remove(0).clone())
        } else {
            Shape::Compound(
                hulls
                    .into_iter()
                    .map(|h| (Vec3::ZERO, Quat::IDENTITY, Shape::ConvexHull(h.clone())))
                    .collect(),
            )
        };
        let material = &entry.asset.material;
        let body_type = if anchored {
            BodyType::Static
        } else {
            BodyType::Dynamic {
                mass: mass.mass as f32,
            }
        };
        let debris = !anchored && mass.volume < entry.volume * f64::from(self.limits.debris_share);
        let mut spec = BodySpec::new(shape, body_type, from.transform.translation);
        spec.transform = from.transform;
        spec.friction = material.friction;
        spec.bounce = material.bounce;
        spec.layer = self
            .limits
            .debris_layer
            .filter(|_| debris)
            .unwrap_or(material.layer);
        if !anchored {
            let frame = mass_frame(&mass);
            let centre = to_world(&from.transform, wide(frame.centre));
            spec.mass_frame = Some(frame);
            spec.velocity = from.at(centre);
            spec.angular_velocity = from.spin;
        }
        let body = self.next;
        world.add(body, &spec)?;
        self.next += 1;
        self.clusters.insert(
            body,
            Cluster {
                object,
                chunks,
                pieces,
                anchored,
                mass,
                age: 0.0,
                fading: None,
            },
        );
        if anchored {
            self.unchecked.insert(body);
        }
        Ok(body)
    }

    fn apply_pushes(&mut self, world: &mut World) -> Result<(), Error> {
        for push in std::mem::take(&mut self.pushes) {
            for (&body, cluster) in &self.clusters {
                if cluster.anchored {
                    continue;
                }
                let Some(state) = world.body(body) else {
                    continue;
                };
                let centre = to_world(&state.transform, DVec3::from_array(cluster.mass.centroid));
                let out = sub(centre, push.at);
                let distance = length(out);
                if distance >= push.radius || distance <= 1e-6 {
                    continue;
                }
                let speed = push.speed * (1.0 - distance / push.radius);
                let velocity = add(state.velocity, scale(out, speed / distance));
                world.set_velocity(body, velocity)?;
            }
        }
        Ok(())
    }

    fn drop_body(&mut self, world: &mut World, body: Id) -> Result<(), Error> {
        if let Some(cluster) = self.clusters.remove(&body) {
            world.remove(body)?;
            self.unchecked.remove(&body);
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
                *opacity -= dt / limits.fade.max(dt);
                if *opacity <= 0.0 {
                    gone.push(body);
                }
                continue;
            }
            let whole = self.objects.get(&cluster.object).map_or(0.0, |o| o.volume);
            let debris = cluster.mass.volume < whole * f64::from(limits.debris_share);
            let far = self.viewer.is_some_and(|viewer| {
                world.body(body).is_some_and(|state| {
                    let centre =
                        to_world(&state.transform, DVec3::from_array(cluster.mass.centroid));
                    length(sub(centre, viewer)) > limits.distance
                })
            });
            if debris && (cluster.age > limits.lifetime || far) {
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
